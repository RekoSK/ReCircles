//! UI-side host for detached background file operations.
//!
//! Spawns the worker process in its own process group, attaches to any active
//! worker on launcher startup, polls atomic `state.json` snapshots, and sends
//! cancellation requests over `control.sock`.

use crate::file_op_protocol::{
    LOG_FILE, OpNotifier, OpSpec, OpState, WORKER_ARG, create_private_dir, is_pid_alive,
    now_unix_ms, ops_root_dir, publish_initial_state, read_spec, read_state, request_cancel,
    scan_ops_dir, write_spec,
};
use crate::ring::Rgb;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

static OP_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Grace period after launching before a missing `state.json` with a dead PID
/// is treated as a crashed worker.
const STARTUP_GRACE_MS: u64 = 500;

pub fn generate_op_id() -> String {
    let ts = now_unix_ms();
    let pid = std::process::id();
    let seq = OP_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{ts}-{pid}-{seq}")
}

pub struct ActiveFileOp {
    pub dir: PathBuf,
    pub title: String,
    pub accent: Rgb,
    pub notifier: OpNotifier,
    pub state: OpState,
    pub cancelling: bool,
    created_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PollResult {
    Unchanged,
    Updated {
        notifier_changed: bool,
    },
    Finished {
        summary: String,
        notifier: OpNotifier,
    },
    Lost {
        summary: String,
        notifier: OpNotifier,
    },
}

impl ActiveFileOp {
    fn from_attached(dir: PathBuf, state: OpState) -> Self {
        Self {
            dir,
            title: state.title.clone(),
            accent: state.accent_rgb(),
            notifier: state.notifier,
            cancelling: state.cancel_requested,
            created_ms: state.started_ms,
            state,
        }
    }

    pub fn shows_bubble(&self) -> bool {
        self.notifier == OpNotifier::Launcher
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancelling || self.state.cancel_requested
    }

    pub fn progress_display(&self) -> (Option<f64>, String, String) {
        self.state.display()
    }

    pub fn request_cancel(&mut self) {
        self.cancelling = true;
        request_cancel(&self.dir);
    }

    pub fn poll(&mut self) -> PollResult {
        match read_state(&self.dir) {
            Ok(state) => {
                if state.finished {
                    return self.finished_result(state);
                }
                if state.pid > 0 && !is_pid_alive(state.pid) {
                    // Re-read once in case the worker wrote final state right before exiting.
                    if let Ok(latest) = read_state(&self.dir)
                        && latest.finished
                    {
                        return self.finished_result(latest);
                    }
                    let notifier = state.notifier;
                    let _ = fs::remove_dir_all(&self.dir);
                    return PollResult::Lost {
                        summary: "File operation interrupted".to_owned(),
                        notifier,
                    };
                }
                let notifier_changed = state.notifier != self.notifier;
                let changed = notifier_changed
                    || state.seq != self.state.seq
                    || state.cancel_requested != self.state.cancel_requested
                    || state.phase != self.state.phase
                    || state.done_bytes != self.state.done_bytes
                    || state.done_items != self.state.done_items;
                if !changed {
                    return PollResult::Unchanged;
                }
                self.notifier = state.notifier;
                self.cancelling |= state.cancel_requested;
                self.state = state;
                PollResult::Updated { notifier_changed }
            }
            Err(_) => {
                // Transient read/parse error or worker still starting up.
                if self.state.pid > 0
                    && !is_pid_alive(self.state.pid)
                    && now_unix_ms().saturating_sub(self.created_ms) > STARTUP_GRACE_MS
                {
                    if let Ok(latest) = read_state(&self.dir)
                        && latest.finished
                    {
                        return self.finished_result(latest);
                    }
                    let notifier = self.notifier;
                    let _ = fs::remove_dir_all(&self.dir);
                    return PollResult::Lost {
                        summary: "File operation failed to start".to_owned(),
                        notifier,
                    };
                }
                PollResult::Unchanged
            }
        }
    }

    fn finished_result(&self, state: OpState) -> PollResult {
        let outcome = state.outcome.clone().unwrap_or_default();
        let notifier = state.notifier;
        let summary = state
            .summary
            .clone()
            .or_else(|| {
                read_spec(&self.dir)
                    .ok()
                    .map(|spec| spec.action.format_outcome_summary(&outcome))
            })
            .unwrap_or_else(|| {
                if outcome.cancelled {
                    "Operation cancelled".to_owned()
                } else if let Some(err) = outcome.first_error.as_deref() {
                    if outcome.error_count > 1 {
                        format!("{err} (+{} more errors)", outcome.error_count - 1)
                    } else {
                        err.to_owned()
                    }
                } else {
                    "Operation finished".to_owned()
                }
            });
        // Other launcher instances may still be polling. The runtime-directory
        // scan prunes terminal snapshots after FINISHED_OP_TTL_MS.
        PollResult::Finished { summary, notifier }
    }
}

/// Scans the runtime ops directory and attaches to the newest live unfinished operation.
pub fn attach_active_operation() -> Option<ActiveFileOp> {
    let root = ops_root_dir()?;
    let (dir, state) = scan_ops_dir(&root)?;
    Some(ActiveFileOp::from_attached(dir, state))
}

/// Writes `spec.json` (never including `secret`) and spawns a detached worker
/// process, passing `secret` over an anonymous `stdin` pipe that is closed
/// immediately after delivery.
pub fn spawn_operation_with_secret(
    spec: &OpSpec,
    secret: Option<&str>,
) -> Result<ActiveFileOp, String> {
    let root =
        ops_root_dir().ok_or_else(|| "Could not determine runtime ops directory".to_owned())?;
    spawn_operation_in_with_secret(&root, spec, secret)
}

pub fn spawn_operation_in_with_secret(
    root: &Path,
    spec: &OpSpec,
    secret: Option<&str>,
) -> Result<ActiveFileOp, String> {
    create_private_dir(root).map_err(|err| format!("Could not create ops directory: {err}"))?;
    let op_dir = root.join(&spec.id);
    create_private_dir(&op_dir)
        .map_err(|err| format!("Could not create operation directory: {err}"))?;

    if let Err(err) = write_spec(&op_dir, spec) {
        let _ = fs::remove_dir_all(&op_dir);
        return Err(format!("Could not write operation spec: {err}"));
    }

    let log_path = op_dir.join(LOG_FILE);
    let log_out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|err| {
            let _ = fs::remove_dir_all(&op_dir);
            format!("Could not open worker log: {err}")
        })?;
    let log_err = log_out.try_clone().map_err(|err| {
        let _ = fs::remove_dir_all(&op_dir);
        format!("Could not clone worker log fd: {err}")
    })?;

    let exe = std::env::current_exe().map_err(|err| {
        let _ = fs::remove_dir_all(&op_dir);
        format!("Could not locate recircles executable: {err}")
    })?;

    let mut cmd = Command::new(exe);
    cmd.arg(WORKER_ARG)
        .arg(&op_dir)
        .stdin(if secret.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = fs::remove_dir_all(&op_dir);
            return Err(format!("Could not launch background worker: {err}"));
        }
    };

    if let Some(secret_text) = secret {
        let write_res = match child.stdin.take() {
            Some(mut stdin) => stdin
                .write_all(secret_text.as_bytes())
                .and_then(|()| stdin.flush()),
            None => Err(std::io::Error::other("worker stdin pipe unavailable")),
        };
        if let Err(err) = write_res {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&op_dir);
            return Err(format!("Could not deliver archive password to worker: {err}"));
        }
    }

    let pid = child.id();
    let started_ms = now_unix_ms();

    // Reap the worker if it exits while this UI process is still alive; if the UI
    // exits first, the detached worker is reparented and keeps running uninterrupted.
    let _ = thread::Builder::new()
        .name("recircles-op-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });

    let initial_state = OpState::initial(spec, pid, started_ms, spec.notifier);
    // Publish the initial snapshot immediately so a launcher restarting within the
    // worker's first progress tick can still discover and attach to this operation.
    if let Err(err) = publish_initial_state(&op_dir, &initial_state) {
        eprintln!("ReCircles: failed writing initial operation state: {err}");
    }
    Ok(ActiveFileOp {
        dir: op_dir,
        title: spec.title.clone(),
        accent: (spec.accent[0], spec.accent[1], spec.accent[2]),
        notifier: spec.notifier,
        state: initial_state,
        cancelling: false,
        created_ms: started_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_op_protocol::{OpAction, write_state};
    use crate::file_ops::{ConflictPolicy, OpOutcome, OpPhase, ProgressSnapshot, TransferKind};

    #[test]
    fn poll_tracks_notifier_downgrade_and_completion_for_each_launcher() {
        let dir = std::env::temp_dir().join(format!("recircles-host-poll-{}", generate_op_id()));
        create_private_dir(&dir).unwrap();
        let pid = std::process::id();
        let started = now_unix_ms();
        let spec = OpSpec {
            id: "poll-test".into(),
            title: "Copying 2 items".into(),
            accent: [0.3, 0.7, 0.9],
            prefer_bytes: true,
            notifier: OpNotifier::Janodi,
            action: OpAction::Paste {
                transfer: TransferKind::Copy,
                sources: vec![],
                dest_dir: PathBuf::from("/tmp"),
                policy: ConflictPolicy::Rename,
            },
        };
        write_spec(&dir, &spec).unwrap();
        let initial = OpState::initial(&spec, pid, started, OpNotifier::Janodi);
        write_state(&dir, &initial).unwrap();

        let mut other_launcher = ActiveFileOp::from_attached(dir.clone(), initial.clone());
        let mut op = ActiveFileOp::from_attached(dir.clone(), initial);
        assert!(!op.shows_bubble());
        assert_eq!(op.poll(), PollResult::Unchanged);

        // Simulate worker downgrading from Janodi to Launcher on Notify failure.
        let snap = ProgressSnapshot {
            phase: OpPhase::Executing,
            total_bytes: 1000,
            done_bytes: 500,
            total_items: 2,
            done_items: 1,
            cancelled: false,
        };
        let downgraded = OpState::from_snapshot(
            &spec,
            1,
            pid,
            started,
            now_unix_ms(),
            OpNotifier::Launcher,
            &snap,
            false,
            None,
            None,
        );
        write_state(&dir, &downgraded).unwrap();
        assert_eq!(
            op.poll(),
            PollResult::Updated {
                notifier_changed: true
            }
        );
        assert!(op.shows_bubble());
        assert_eq!(op.progress_display().2, "50%");

        // Simulate worker finishing.
        let finished = OpState::from_snapshot(
            &spec,
            2,
            pid,
            started,
            now_unix_ms(),
            OpNotifier::Launcher,
            &snap,
            true,
            Some("Copied 2 items".into()),
            Some(OpOutcome {
                completed: 2,
                ..Default::default()
            }),
        );
        write_state(&dir, &finished).unwrap();
        assert_eq!(
            op.poll(),
            PollResult::Finished {
                summary: "Copied 2 items".into(),
                notifier: OpNotifier::Launcher,
            }
        );
        assert_eq!(other_launcher.poll(), op.poll());
        fs::remove_dir_all(dir).unwrap();
    }
}
