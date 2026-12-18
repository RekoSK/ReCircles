//! Detached background file-operation worker process.
//!
//! Invoked via the hidden CLI mode `recircles --file-op-worker <op_dir>` before
//! any GTK/GDK display initialization. Reads `spec.json`, exposes `control.sock`,
//! periodically writes `state.json` atomically, optionally drives a JANODI
//! progress notification, and executes the copy/move/trash/delete operation.

use crate::file_op_notifier::FileOpNotifier;
use crate::file_op_protocol::{
    self, CANCEL_REQ_FILE, CONTROL_SOCK, OpAction, OpNotifier, OpState, now_unix_ms, read_spec,
    write_state,
};
use crate::file_ops::{self, OpOutcome, OpProgress};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const PROGRESS_WRITE_INTERVAL: Duration = Duration::from_millis(120);
const CONTROL_READ_TIMEOUT: Duration = Duration::from_millis(200);

fn encode_notifier(notifier: OpNotifier) -> u8 {
    match notifier {
        OpNotifier::Janodi => 1,
        OpNotifier::Launcher => 0,
    }
}

fn decode_notifier(raw: u8) -> OpNotifier {
    if raw == 1 {
        OpNotifier::Janodi
    } else {
        OpNotifier::Launcher
    }
}

struct ControlServer {
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ControlServer {
    fn start(op_dir: &Path, progress: Arc<OpProgress>) -> Option<Self> {
        let sock_path = op_dir.join(CONTROL_SOCK);
        let _ = fs::remove_file(&sock_path);
        let listener = match UnixListener::bind(&sock_path) {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!(
                    "ReCircles worker: could not bind control socket {}: {err}",
                    sock_path.display()
                );
                return None;
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let _ = listener.set_nonblocking(true);
        let handle = thread::Builder::new()
            .name("recircles-op-ctl".into())
            .spawn(move || {
                loop {
                    if stop_thread.load(Ordering::Acquire) {
                        break;
                    }
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_read_timeout(Some(CONTROL_READ_TIMEOUT));
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                                if line.trim() == "cancel" {
                                    progress.request_cancel();
                                }
                                line.clear();
                                if stop_thread.load(Ordering::Acquire) {
                                    break;
                                }
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => thread::sleep(Duration::from_millis(20)),
                    }
                }
            })
            .ok()?;

        Some(Self {
            sock_path,
            stop,
            handle: Some(handle),
        })
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Entrypoint for `recircles --file-op-worker <op_dir>`.
pub fn run_worker_cli(op_dir: &Path) -> ExitCode {
    match run_worker(op_dir) {
        Ok(_) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ReCircles worker: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the file operation described by `<op_dir>/spec.json`, updating
/// `<op_dir>/state.json` until completion.
pub fn run_worker(op_dir: &Path) -> Result<OpOutcome, String> {
    let spec =
        read_spec(op_dir).map_err(|err| format!("Could not read {}: {err}", op_dir.display()))?;
    let progress = OpProgress::new();
    let cancel_req_path = op_dir.join(CANCEL_REQ_FILE);
    if cancel_req_path.exists() {
        progress.request_cancel();
    }

    let mut control = ControlServer::start(op_dir, progress.clone());

    let pid = std::process::id();
    let started_ms = now_unix_ms();

    let initial_notifier = match spec.notifier {
        OpNotifier::Janodi => FileOpNotifier::start(spec.title.clone(), progress.clone()),
        OpNotifier::Launcher => None,
    };
    let effective_notifier = Arc::new(AtomicU8::new(encode_notifier(
        if initial_notifier.is_some() {
            OpNotifier::Janodi
        } else {
            OpNotifier::Launcher
        },
    )));
    let notifier_slot = Arc::new(Mutex::new(initial_notifier));

    let initial_state = OpState::from_snapshot(
        &spec,
        0,
        pid,
        started_ms,
        started_ms,
        decode_notifier(effective_notifier.load(Ordering::Acquire)),
        &progress.snapshot(),
        false,
        None,
        None,
    );
    if let Err(err) = write_state(op_dir, &initial_state) {
        eprintln!("ReCircles worker: failed writing initial state: {err}");
    }

    let seq = Arc::new(AtomicU64::new(1));
    let done_signal = Arc::new((Mutex::new(false), Condvar::new()));

    let prog_thread = {
        let op_dir = op_dir.to_path_buf();
        let spec = spec.clone();
        let progress = progress.clone();
        let effective_notifier = effective_notifier.clone();
        let notifier_slot = notifier_slot.clone();
        let seq = seq.clone();
        let done_signal = done_signal.clone();
        let cancel_req = cancel_req_path.clone();

        thread::Builder::new()
            .name("recircles-op-prog".into())
            .spawn(move || {
                let (lock, cvar) = &*done_signal;
                let mut done = lock.lock().unwrap();
                loop {
                    let (guard, _) = cvar.wait_timeout(done, PROGRESS_WRITE_INTERVAL).unwrap();
                    done = guard;
                    if *done {
                        break;
                    }
                    drop(done);

                    if !progress.is_cancelled() && cancel_req.exists() {
                        progress.request_cancel();
                    }
                    let snap = progress.snapshot();
                    {
                        let mut guard = notifier_slot.lock().unwrap();
                        if let Some(notifier) = guard.as_mut()
                            && !notifier.update(&snap, spec.prefer_bytes)
                        {
                            effective_notifier
                                .store(encode_notifier(OpNotifier::Launcher), Ordering::Release);
                            *guard = None;
                        }
                    }
                    let next_seq = seq.fetch_add(1, Ordering::AcqRel);
                    let cur_notifier = decode_notifier(effective_notifier.load(Ordering::Acquire));
                    let state = OpState::from_snapshot(
                        &spec,
                        next_seq,
                        pid,
                        started_ms,
                        now_unix_ms(),
                        cur_notifier,
                        &snap,
                        false,
                        None,
                        None,
                    );
                    if let Err(err) = write_state(&op_dir, &state) {
                        eprintln!("ReCircles worker: failed writing progress state: {err}");
                    }

                    done = lock.lock().unwrap();
                    if *done {
                        break;
                    }
                }
            })
            .ok()
    };

    let outcome = match &spec.action {
        OpAction::Paste {
            transfer,
            sources,
            dest_dir,
            policy,
        } => file_ops::execute_paste(*transfer, sources, dest_dir, *policy, &progress),
        OpAction::Delete { delete, paths } => file_ops::execute_delete(*delete, paths, &progress),
    };

    {
        let (lock, cvar) = &*done_signal;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
    if let Some(handle) = prog_thread {
        let _ = handle.join();
    }

    let summary = spec.action.format_outcome_summary(&outcome);

    let final_seq = seq.fetch_add(1, Ordering::AcqRel);
    let final_notifier = decode_notifier(effective_notifier.load(Ordering::Acquire));
    let final_state = OpState::from_snapshot(
        &spec,
        final_seq,
        pid,
        started_ms,
        now_unix_ms(),
        final_notifier,
        &progress.snapshot(),
        true,
        Some(summary.clone()),
        Some(outcome.clone()),
    );
    if let Err(err) = write_state(op_dir, &final_state) {
        eprintln!("ReCircles worker: failed writing final state: {err}");
    }

    if let Some(notifier) = notifier_slot.lock().unwrap().take() {
        notifier.finish(&summary);
    }

    if let Some(mut ctl) = control.take() {
        ctl.shutdown();
    }
    let _ = fs::remove_file(&cancel_req_path);
    // Ensure control socket is removed even if shutdown already unlinked it.
    let _ = fs::remove_file(op_dir.join(file_op_protocol::CONTROL_SOCK));

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_op_protocol::{
        OpSpec, create_private_dir, read_state, request_cancel, write_spec,
    };
    use crate::file_ops::{ConflictPolicy, DeleteKind, TransferKind};
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "recircles-worker-{name}-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        create_private_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn worker_executes_copy_and_delete_and_writes_final_state() {
        let root = temp_dir("copy-del");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        let op_copy_dir = root.join("op-copy");
        let op_del_dir = root.join("op-del");
        create_private_dir(&src_dir).unwrap();
        create_private_dir(&dst_dir).unwrap();
        create_private_dir(&op_copy_dir).unwrap();
        create_private_dir(&op_del_dir).unwrap();

        let f1 = src_dir.join("alpha.txt");
        let f2 = src_dir.join("beta.txt");
        fs::write(&f1, b"hello world").unwrap();
        fs::write(&f2, b"second file").unwrap();

        let copy_spec = OpSpec {
            id: "test-copy".into(),
            title: "Copying 2 items".into(),
            accent: [0.3, 0.7, 0.9],
            prefer_bytes: true,
            notifier: OpNotifier::Launcher,
            action: OpAction::Paste {
                transfer: TransferKind::Copy,
                sources: vec![f1.clone(), f2.clone()],
                dest_dir: dst_dir.clone(),
                policy: ConflictPolicy::Rename,
            },
        };
        write_spec(&op_copy_dir, &copy_spec).unwrap();

        let copy_outcome = run_worker(&op_copy_dir).unwrap();
        assert_eq!(copy_outcome.completed, 2);
        assert!(!copy_outcome.cancelled);
        assert_eq!(copy_outcome.error_count, 0);
        assert_eq!(fs::read(dst_dir.join("alpha.txt")).unwrap(), b"hello world");
        assert_eq!(fs::read(dst_dir.join("beta.txt")).unwrap(), b"second file");

        let final_state = read_state(&op_copy_dir).unwrap();
        assert!(final_state.finished);
        assert!(final_state.seq >= 1);
        assert_eq!(final_state.summary.as_deref(), Some("Copied 2 items"));
        assert_eq!(final_state.outcome, Some(copy_outcome));
        assert!(!op_copy_dir.join(CONTROL_SOCK).exists());

        // Now permanently delete the copied files via the worker.
        let del_spec = OpSpec {
            id: "test-del".into(),
            title: "Deleting 2 items".into(),
            accent: [0.9, 0.3, 0.3],
            prefer_bytes: false,
            notifier: OpNotifier::Launcher,
            action: OpAction::Delete {
                delete: DeleteKind::Permanent,
                paths: vec![dst_dir.join("alpha.txt"), dst_dir.join("beta.txt")],
            },
        };
        write_spec(&op_del_dir, &del_spec).unwrap();

        let del_outcome = run_worker(&op_del_dir).unwrap();
        assert_eq!(del_outcome.completed, 2);
        assert!(!del_outcome.cancelled);
        assert!(!dst_dir.join("alpha.txt").exists());
        assert!(!dst_dir.join("beta.txt").exists());

        let del_state = read_state(&op_del_dir).unwrap();
        assert!(del_state.finished);
        assert_eq!(del_state.summary.as_deref(), Some("Deleted 2 items"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn control_socket_ignores_unknown_lines_and_cancels_progress() {
        let dir = temp_dir("ctl");
        let progress = OpProgress::new();
        let mut server = ControlServer::start(&dir, progress.clone()).expect("control server");
        assert!(!progress.is_cancelled());

        // Unknown command is ignored.
        {
            let mut stream = UnixStream::connect(dir.join(CONTROL_SOCK)).unwrap();
            stream.write_all(b"noop\n").unwrap();
            stream.flush().unwrap();
        }
        thread::sleep(Duration::from_millis(30));
        assert!(!progress.is_cancelled());

        // Valid cancel command sets OpProgress::is_cancelled().
        request_cancel(&dir);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !progress.is_cancelled() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            progress.is_cancelled(),
            "cancel over control.sock must cancel progress"
        );

        server.shutdown();
        assert!(!dir.join(CONTROL_SOCK).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_socket_shutdown_returns_even_if_socket_file_is_gone() {
        let dir = temp_dir("ctl-gone");
        let progress = OpProgress::new();
        let mut server = ControlServer::start(&dir, progress).expect("control server");
        // A launcher may consume and delete the operation directory before the worker
        // shuts down; shutdown must not block waiting for a connection that can never come.
        fs::remove_file(dir.join(CONTROL_SOCK)).unwrap();
        let started = Instant::now();
        server.shutdown();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "control server shutdown must not hang"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_honors_cancel_request_and_writes_cancelled_outcome() {
        let root = temp_dir("cancel-op");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        let op_dir = root.join("op");
        create_private_dir(&src_dir).unwrap();
        create_private_dir(&dst_dir).unwrap();
        create_private_dir(&op_dir).unwrap();

        let mut sources = Vec::new();
        for i in 0..8 {
            let p = src_dir.join(format!("file-{i}.bin"));
            fs::write(&p, vec![0xABu8; 4096]).unwrap();
            sources.push(p);
        }

        let spec = OpSpec {
            id: "test-cancel".into(),
            title: "Copying 8 items".into(),
            accent: [0.3, 0.7, 0.9],
            prefer_bytes: true,
            notifier: OpNotifier::Launcher,
            action: OpAction::Paste {
                transfer: TransferKind::Copy,
                sources,
                dest_dir: dst_dir.clone(),
                policy: ConflictPolicy::Rename,
            },
        };
        write_spec(&op_dir, &spec).unwrap();
        // Pre-request cancel via protocol helper (falls back to cancel.req before socket binds).
        request_cancel(&op_dir);

        let outcome = run_worker(&op_dir).unwrap();
        assert!(outcome.cancelled);
        let state = read_state(&op_dir).unwrap();
        assert!(state.finished);
        assert!(state.cancel_requested);
        assert_eq!(state.summary.as_deref(), Some("Operation cancelled"));
        assert!(!op_dir.join(CANCEL_REQ_FILE).exists());

        let _ = fs::remove_dir_all(&root);
    }
}
