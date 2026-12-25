//! Shared on-disk and Unix-socket protocol between the ReCircles UI and
//! detached background file-operation worker processes.

use crate::archive::{ArchiveFormat, ExtractTarget};
use crate::file_ops::{
    ConflictPolicy, DeleteKind, OpOutcome, OpPhase, ProgressSnapshot, TransferKind,
};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Hidden first CLI argument used to launch a detached file-operation worker.
pub const WORKER_ARG: &str = "--file-op-worker";
pub const SPEC_FILE: &str = "spec.json";
pub const STATE_FILE: &str = "state.json";
pub const CONTROL_SOCK: &str = "control.sock";
pub const CANCEL_REQ_FILE: &str = "cancel.req";
pub const LOG_FILE: &str = "worker.log";

/// Finished operation directories older than 1 hour are pruned on UI startup.
pub const FINISHED_OP_TTL_MS: u64 = 60 * 60 * 1000;
/// Spec-only directories with no state file older than this are treated as stale.
pub const ORPHAN_SPEC_TTL_MS: u64 = 10 * 1000;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpNotifier {
    Janodi,
    Launcher,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpAction {
    Paste {
        transfer: TransferKind,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        policy: ConflictPolicy,
    },
    Delete {
        delete: DeleteKind,
        paths: Vec<PathBuf>,
    },
    Archive {
        format: ArchiveFormat,
        sources: Vec<PathBuf>,
        dest_path: PathBuf,
        #[serde(default)]
        encrypted: bool,
    },
    Extract {
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        target: ExtractTarget,
        #[serde(default)]
        encrypted: bool,
    },
    ExtractMembers {
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        members: Vec<String>,
        #[serde(default)]
        cut: bool,
        #[serde(default)]
        encrypted: bool,
    },
}

impl OpAction {
    pub fn verb_and_suffix(&self) -> (&'static str, &'static str) {
        match self {
            Self::Paste {
                transfer: TransferKind::Copy,
                ..
            } => ("Copied", ""),
            Self::Paste {
                transfer: TransferKind::Move,
                ..
            } => ("Moved", ""),
            Self::Delete {
                delete: DeleteKind::Trash,
                ..
            } => ("Moved", " to Trash"),
            Self::Delete {
                delete: DeleteKind::Permanent,
                ..
            } => ("Deleted", ""),
            Self::Archive { .. } => ("Archived", ""),
            Self::Extract { .. } => ("Extracted", ""),
            Self::ExtractMembers { cut: true, .. } => ("Moved", ""),
            Self::ExtractMembers { cut: false, .. } => ("Extracted", ""),
        }
    }

    pub fn format_outcome_summary(&self, outcome: &OpOutcome) -> String {
        if outcome.cancelled {
            return "Operation cancelled".to_owned();
        }
        if let Some(err) = outcome.first_error.as_deref() {
            return if outcome.error_count > 1 {
                format!("{err} (+{} more errors)", outcome.error_count - 1)
            } else {
                err.to_owned()
            };
        }
        let n = outcome.completed;
        let unit = if n == 1 { "item" } else { "items" };
        if let Self::Archive { dest_path, .. } = self {
            let name = dest_path
                .file_name()
                .unwrap_or(dest_path.as_os_str())
                .to_string_lossy();
            return format!("Archived {n} {unit} to {name}");
        }
        if let Self::Extract { archive_path, .. } = self {
            let name = archive_path
                .file_name()
                .unwrap_or(archive_path.as_os_str())
                .to_string_lossy();
            return format!("Extracted {n} {unit} from {name}");
        }
        if let Self::ExtractMembers {
            archive_path, cut, ..
        } = self
        {
            let name = archive_path
                .file_name()
                .unwrap_or(archive_path.as_os_str())
                .to_string_lossy();
            let verb = if *cut { "Moved" } else { "Extracted" };
            return format!("{verb} {n} {unit} from {name}");
        }
        let (verb, suffix) = self.verb_and_suffix();
        format!("{verb} {n} {unit}{suffix}")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpSpec {
    pub id: String,
    pub title: String,
    pub accent: [f64; 3],
    pub prefer_bytes: bool,
    pub notifier: OpNotifier,
    pub action: OpAction,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpState {
    pub seq: u64,
    pub id: String,
    pub pid: u32,
    pub started_ms: u64,
    pub updated_ms: u64,
    pub title: String,
    pub accent: [f64; 3],
    pub prefer_bytes: bool,
    pub notifier: OpNotifier,
    pub phase: OpPhase,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub cancel_requested: bool,
    pub finished: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<OpOutcome>,
}

impl OpState {
    pub fn initial(spec: &OpSpec, pid: u32, started_ms: u64, notifier: OpNotifier) -> Self {
        Self {
            seq: 0,
            id: spec.id.clone(),
            pid,
            started_ms,
            updated_ms: started_ms,
            title: spec.title.clone(),
            accent: spec.accent,
            prefer_bytes: spec.prefer_bytes,
            notifier,
            phase: OpPhase::Scanning,
            total_bytes: 0,
            done_bytes: 0,
            total_items: 0,
            done_items: 0,
            cancel_requested: false,
            finished: false,
            summary: None,
            outcome: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_snapshot(
        spec: &OpSpec,
        seq: u64,
        pid: u32,
        started_ms: u64,
        updated_ms: u64,
        notifier: OpNotifier,
        snap: &ProgressSnapshot,
        finished: bool,
        summary: Option<String>,
        outcome: Option<OpOutcome>,
    ) -> Self {
        Self {
            seq,
            id: spec.id.clone(),
            pid,
            started_ms,
            updated_ms,
            title: spec.title.clone(),
            accent: spec.accent,
            prefer_bytes: spec.prefer_bytes,
            notifier,
            phase: snap.phase,
            total_bytes: snap.total_bytes,
            done_bytes: snap.done_bytes,
            total_items: snap.total_items,
            done_items: snap.done_items,
            cancel_requested: snap.cancelled || outcome.as_ref().is_some_and(|o| o.cancelled),
            finished,
            summary,
            outcome,
        }
    }

    pub fn progress_snapshot(&self) -> ProgressSnapshot {
        ProgressSnapshot {
            phase: self.phase,
            total_bytes: self.total_bytes,
            done_bytes: self.done_bytes,
            total_items: self.total_items,
            done_items: self.done_items,
            cancelled: self.cancel_requested,
        }
    }

    pub fn display(&self) -> (Option<f64>, String, String) {
        self.progress_snapshot().display(self.prefer_bytes)
    }

    pub fn accent_rgb(&self) -> (f64, f64, f64) {
        (self.accent[0], self.accent[1], self.accent[2])
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Base directory storing per-operation runtime directories (`<runtime>/recircles/ops`).
/// Mirrors `ui::instance_runtime_dir` fallback order.
pub fn ops_root_dir() -> Option<PathBuf> {
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        })
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))?;
    Some(base.join("recircles").join("ops"))
}

pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    publish_json(path, value, false)
}

fn publish_json<T: Serialize>(path: &Path, value: &T, only_if_absent: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp.{}-{seq}", std::process::id()));
    let bytes =
        serde_json::to_vec(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if only_if_absent {
        // The worker can publish progress or even finish before the parent returns
        // from spawn. Never replace that snapshot with the parent's startup state.
        let result = fs::hard_link(&tmp, path);
        let _ = fs::remove_file(&tmp);
        return match result {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        };
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn write_spec(op_dir: &Path, spec: &OpSpec) -> io::Result<()> {
    write_json_atomic(&op_dir.join(SPEC_FILE), spec)
}

pub fn read_spec(op_dir: &Path) -> io::Result<OpSpec> {
    let raw = fs::read(op_dir.join(SPEC_FILE))?;
    serde_json::from_slice(&raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

pub fn publish_initial_state(op_dir: &Path, state: &OpState) -> io::Result<()> {
    publish_json(&op_dir.join(STATE_FILE), state, true)
}

pub fn write_state(op_dir: &Path, state: &OpState) -> io::Result<()> {
    write_json_atomic(&op_dir.join(STATE_FILE), state)
}

pub fn read_state(op_dir: &Path) -> io::Result<OpState> {
    let raw = fs::read(op_dir.join(STATE_FILE))?;
    serde_json::from_slice(&raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Request cancellation via the worker's Unix control socket, falling back to a
/// `cancel.req` marker file if the socket is not yet bound or unavailable.
pub fn request_cancel(op_dir: &Path) {
    let sock_path = op_dir.join(CONTROL_SOCK);
    if let Ok(mut stream) = UnixStream::connect(&sock_path) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        if stream.write_all(b"cancel\n").is_ok() && stream.flush().is_ok() {
            return;
        }
    }
    // Fallback marker checked by the worker at startup and on every progress tick.
    let _ = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(op_dir.join(CANCEL_REQ_FILE));
}

/// Returns `true` if `pid` corresponds to a live, non-zombie Linux process.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let stat_path = format!("/proc/{pid}/stat");
    match fs::read_to_string(&stat_path) {
        Ok(stat) => stat
            .rfind(')')
            .and_then(|idx| stat.get(idx + 2..idx + 3))
            .is_none_or(|state| state != "Z" && state != "X"),
        Err(_) => false,
    }
}

/// Scans `root` for active operations, pruning stale dead-PID directories and
/// finished directories older than `FINISHED_OP_TTL_MS`. Returns the newest live
/// unfinished operation `(dir, state)`.
pub fn scan_ops_dir(root: &Path) -> Option<(PathBuf, OpState)> {
    scan_ops_dir_with(root, now_unix_ms(), is_pid_alive)
}

pub fn scan_ops_dir_with<F>(root: &Path, now_ms: u64, is_alive: F) -> Option<(PathBuf, OpState)>
where
    F: Fn(u32) -> bool,
{
    let entries = fs::read_dir(root).ok()?;
    let mut best: Option<(PathBuf, OpState)> = None;

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        match read_state(&dir) {
            Ok(state) => {
                if state.finished {
                    if now_ms.saturating_sub(state.updated_ms) > FINISHED_OP_TTL_MS {
                        let _ = fs::remove_dir_all(&dir);
                    }
                    continue;
                }
                if !is_alive(state.pid) {
                    let _ = fs::remove_dir_all(&dir);
                    continue;
                }
                let replace = best.as_ref().is_none_or(|(_, cur)| {
                    (state.started_ms, state.seq, state.id.as_str())
                        > (cur.started_ms, cur.seq, cur.id.as_str())
                });
                if replace {
                    best = Some((dir, state));
                }
            }
            Err(_) => {
                // If state.json does not exist yet (or is unreadable), prune only when the
                // directory is older than ORPHAN_SPEC_TTL_MS so a freshly spawned worker is
                // not raced.
                let spec_path = dir.join(SPEC_FILE);
                let age_ms = fs::metadata(&spec_path)
                    .or_else(|_| fs::metadata(&dir))
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| now_ms.saturating_sub(d.as_millis() as u64));
                if age_ms.is_some_and(|age| age > ORPHAN_SPEC_TTL_MS) {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "recircles-proto-{name}-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        create_private_dir(&dir).unwrap();
        dir
    }

    fn sample_spec(id: &str, notifier: OpNotifier) -> OpSpec {
        OpSpec {
            id: id.into(),
            title: "Copying 2 items".into(),
            accent: [0.35, 0.72, 0.96],
            prefer_bytes: true,
            notifier,
            action: OpAction::Paste {
                transfer: TransferKind::Copy,
                sources: vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")],
                dest_dir: PathBuf::from("/tmp/dst"),
                policy: ConflictPolicy::Rename,
            },
        }
    }

    #[test]
    fn spec_and_state_serde_round_trip_and_atomic_write() {
        let dir = temp_dir("roundtrip");
        let spec = sample_spec("op-1", OpNotifier::Janodi);
        write_spec(&dir, &spec).unwrap();
        assert_eq!(read_spec(&dir).unwrap(), spec);

        let snap = ProgressSnapshot {
            phase: OpPhase::Executing,
            total_bytes: 4096,
            done_bytes: 2048,
            total_items: 2,
            done_items: 1,
            cancelled: false,
        };
        let state = OpState::from_snapshot(
            &spec,
            7,
            12345,
            1_000_000,
            1_000_500,
            OpNotifier::Launcher,
            &snap,
            false,
            None,
            None,
        );
        write_state(&dir, &state).unwrap();
        let read_back = read_state(&dir).unwrap();
        assert_eq!(read_back, state);
        assert_eq!(read_back.progress_snapshot(), snap);
        assert_eq!(read_back.display(), snap.display(true));

        // Overwrite state atomically with final outcome and verify no leftover temp files.
        let final_state = OpState::from_snapshot(
            &spec,
            8,
            12345,
            1_000_000,
            1_001_000,
            OpNotifier::Launcher,
            &snap,
            true,
            Some("Copied 2 items".into()),
            Some(OpOutcome {
                completed: 2,
                cancelled: false,
                first_error: None,
                error_count: 0,
            }),
        );
        write_state(&dir, &final_state).unwrap();
        // A fast worker finished before its parent published the startup snapshot.
        publish_initial_state(&dir, &state).unwrap();
        assert_eq!(read_state(&dir).unwrap(), final_state);

        let tmp_files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            tmp_files.is_empty(),
            "atomic write must leave no temp files"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcome_summary_formatting_matches_all_verbs_and_errors() {
        let copy = OpAction::Paste {
            transfer: TransferKind::Copy,
            sources: vec![],
            dest_dir: PathBuf::new(),
            policy: ConflictPolicy::Rename,
        };
        let mv = OpAction::Paste {
            transfer: TransferKind::Move,
            sources: vec![],
            dest_dir: PathBuf::new(),
            policy: ConflictPolicy::MergeOverwrite,
        };
        let trash = OpAction::Delete {
            delete: DeleteKind::Trash,
            paths: vec![],
        };
        let perm = OpAction::Delete {
            delete: DeleteKind::Permanent,
            paths: vec![],
        };
        let archive = OpAction::Archive {
            format: ArchiveFormat::TarGz,
            sources: vec![],
            dest_path: PathBuf::from("/tmp/backup.tar.gz"),
            encrypted: false,
        };

        assert_eq!(
            copy.format_outcome_summary(&OpOutcome {
                completed: 1,
                ..Default::default()
            }),
            "Copied 1 item"
        );
        assert_eq!(
            copy.format_outcome_summary(&OpOutcome {
                completed: 4,
                ..Default::default()
            }),
            "Copied 4 items"
        );
        assert_eq!(
            mv.format_outcome_summary(&OpOutcome {
                completed: 2,
                ..Default::default()
            }),
            "Moved 2 items"
        );
        assert_eq!(
            trash.format_outcome_summary(&OpOutcome {
                completed: 3,
                ..Default::default()
            }),
            "Moved 3 items to Trash"
        );
        assert_eq!(
            perm.format_outcome_summary(&OpOutcome {
                completed: 1,
                ..Default::default()
            }),
            "Deleted 1 item"
        );
        assert_eq!(
            archive.format_outcome_summary(&OpOutcome {
                completed: 3,
                ..Default::default()
            }),
            "Archived 3 items to backup.tar.gz"
        );
        assert_eq!(
            archive.format_outcome_summary(&OpOutcome {
                completed: 1,
                ..Default::default()
            }),
            "Archived 1 item to backup.tar.gz"
        );
        assert_eq!(
            copy.format_outcome_summary(&OpOutcome {
                cancelled: true,
                completed: 2,
                ..Default::default()
            }),
            "Operation cancelled"
        );
        assert_eq!(
            perm.format_outcome_summary(&OpOutcome {
                first_error: Some("Permission denied".into()),
                error_count: 1,
                ..Default::default()
            }),
            "Permission denied"
        );
        assert_eq!(
            perm.format_outcome_summary(&OpOutcome {
                first_error: Some("Permission denied".into()),
                error_count: 3,
                ..Default::default()
            }),
            "Permission denied (+2 more errors)"
        );
    }

    #[test]
    fn scan_ops_dir_cleans_stale_and_expired_and_picks_newest_live() {
        let root = temp_dir("scan");
        let now = 10_000_000_u64;

        let make_state_dir = |name: &str, pid: u32, started: u64, updated: u64, finished: bool| {
            let d = root.join(name);
            create_private_dir(&d).unwrap();
            let spec = sample_spec(name, OpNotifier::Launcher);
            let mut st = OpState::initial(&spec, pid, started, OpNotifier::Launcher);
            st.updated_ms = updated;
            st.finished = finished;
            write_state(&d, &st).unwrap();
            d
        };

        // Dead unfinished worker -> pruned.
        let dead_dir = make_state_dir("dead", 100, now - 5_000, now - 4_000, false);
        // Finished > 1 hour ago -> pruned.
        let old_done_dir = make_state_dir(
            "old-done",
            101,
            now - FINISHED_OP_TTL_MS - 10_000,
            now - FINISHED_OP_TTL_MS - 1_000,
            true,
        );
        // Finished recently -> kept.
        let recent_done_dir = make_state_dir("recent-done", 102, now - 60_000, now - 30_000, true);
        // Two live unfinished workers -> newest wins.
        let older_live_dir = make_state_dir("live-old", 200, now - 20_000, now - 1_000, false);
        let newer_live_dir = make_state_dir("live-new", 201, now - 5_000, now - 500, false);

        let attached = scan_ops_dir_with(&root, now, |pid| pid == 200 || pid == 201);
        let (attached_dir, attached_state) = attached.expect("should attach to newest live op");
        assert_eq!(attached_dir, newer_live_dir);
        assert_eq!(attached_state.id, "live-new");

        assert!(!dead_dir.exists(), "dead-pid op dir should be removed");
        assert!(
            !old_done_dir.exists(),
            "finished op dir older than 1 hour should be removed"
        );
        assert!(
            recent_done_dir.exists(),
            "recent finished op dir should remain until TTL"
        );
        assert!(older_live_dir.exists(), "other live op dir should remain");

        let _ = fs::remove_dir_all(&root);
    }
}
