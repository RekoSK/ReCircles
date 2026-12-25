//! High-performance file copy, move, trash, and permanent delete operations
//! with lock-free atomic progress reporting and cooperative cancellation.

use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum parallel worker threads for file copy / delete pools.
/// Caps thread count at NVMe saturation point without thrashing spinning disks.
pub(crate) const MAX_WORKERS: usize = 8;

/// Chunk size for in-kernel `copy_file_range` calls (4 MiB):
/// large enough for peak throughput, small enough for responsive progress & cancellation.
#[cfg(target_os = "linux")]
const KERNEL_COPY_CHUNK: usize = 4 * 1024 * 1024;

/// Reusable userspace fallback copy buffer size per worker thread (1 MiB).
const FALLBACK_BUF_SIZE: usize = 1024 * 1024;

/// Number of unlinks per thread before flushing to the shared atomic counter,
/// avoiding cache-line bouncing across CPU cores.
const DELETE_PROGRESS_BATCH: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    Copy,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    Rename,
    MergeOverwrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteKind {
    Trash,
    Permanent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpPhase {
    Scanning = 0,
    Executing = 1,
}

/// Lock-free progress & cancellation state shared between worker threads and the UI.
#[derive(Default)]
pub struct OpProgress {
    phase: AtomicU8,
    total_bytes: AtomicU64,
    done_bytes: AtomicU64,
    total_items: AtomicU64,
    done_items: AtomicU64,
    cancel: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgressSnapshot {
    pub phase: OpPhase,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub cancelled: bool,
}

impl OpProgress {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn set_phase(&self, phase: OpPhase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    pub(crate) fn set_totals(&self, total_bytes: u64, total_items: u64) {
        self.total_bytes.store(total_bytes, Ordering::Relaxed);
        self.total_items.store(total_items, Ordering::Relaxed);
    }

    pub(crate) fn add_done_bytes(&self, bytes: u64) {
        self.done_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn add_done_items(&self, items: u64) {
        self.done_items.fetch_add(items, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let phase = match self.phase.load(Ordering::Acquire) {
            1 => OpPhase::Executing,
            _ => OpPhase::Scanning,
        };
        ProgressSnapshot {
            phase,
            total_bytes: self.total_bytes.load(Ordering::Relaxed),
            done_bytes: self.done_bytes.load(Ordering::Relaxed),
            total_items: self.total_items.load(Ordering::Relaxed),
            done_items: self.done_items.load(Ordering::Relaxed),
            cancelled: self.cancel.load(Ordering::Relaxed),
        }
    }
}

impl ProgressSnapshot {
    /// Returns `(fraction, left_label, right_percent_label)` formatted for the UI progress capsule.
    pub fn display(&self, prefer_bytes: bool) -> (Option<f64>, String, String) {
        if self.phase == OpPhase::Scanning {
            let label = if self.total_items > 0 {
                format!("Scanning {} items…", self.total_items)
            } else {
                "Scanning…".into()
            };
            return (None, label, String::new());
        }
        if prefer_bytes && self.total_bytes > 0 {
            let done = self.done_bytes.min(self.total_bytes);
            let frac = (done as f64 / self.total_bytes as f64).clamp(0.0, 1.0);
            let pct = (frac * 100.0).round() as u32;
            let label = format!(
                "{} / {}",
                format_bytes(done),
                format_bytes(self.total_bytes)
            );
            return (Some(frac), label, format!("{pct}%"));
        }
        if self.total_items > 0 {
            let done = self.done_items.min(self.total_items);
            let frac = (done as f64 / self.total_items as f64).clamp(0.0, 1.0);
            let pct = (frac * 100.0).round() as u32;
            let unit = if self.total_items == 1 { "item" } else { "items" };
            let label = format!("{done} / {} {unit}", self.total_items);
            return (Some(frac), label, format!("{pct}%"));
        }
        (Some(1.0), "Finishing…".into(), "100%".into())
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TIB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Clone, Debug)]
pub struct PastePlan {
    pub valid_sources: Vec<PathBuf>,
    pub dest_dir: PathBuf,
    pub conflicts: Vec<String>,
    pub has_dir_conflict: bool,
    pub skipped_same_dir: usize,
    pub missing_sources: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpOutcome {
    pub completed: usize,
    pub cancelled: bool,
    pub first_error: Option<String>,
    pub error_count: usize,
}

impl OpOutcome {
    pub(crate) fn record_err(&mut self, err: String) {
        if self.first_error.is_none() {
            self.first_error = Some(err);
        }
        self.error_count += 1;
    }
}

fn worker_count(work_items: usize) -> usize {
    if work_items <= 1 {
        return 1;
    }
    let cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    cpus.clamp(2, MAX_WORKERS).min(work_items)
}

/// Validates sources against `dest_dir` and detects name conflicts before starting a transfer.
pub fn inspect_paste(
    kind: TransferKind,
    sources: &[PathBuf],
    dest_dir: &Path,
) -> Result<PastePlan, String> {
    let canon_dest = dest_dir
        .canonicalize()
        .map_err(|err| format!("Destination folder unavailable: {err}"))?;
    if !canon_dest.is_dir() {
        return Err("Destination is not a directory".into());
    }

    let mut valid_sources = Vec::with_capacity(sources.len());
    let mut conflicts = Vec::new();
    let mut has_dir_conflict = false;
    let mut skipped_same_dir = 0usize;
    let mut missing_sources = 0usize;
    let mut claimed_names: HashSet<OsString> = HashSet::with_capacity(sources.len());

    for src in sources {
        let Ok(src_meta) = fs::symlink_metadata(src) else {
            missing_sources += 1;
            continue;
        };
        let Some(name) = src.file_name() else {
            continue;
        };
        if src_meta.is_dir()
            && let Ok(canon_src) = src.canonicalize()
            && (canon_dest == canon_src || canon_dest.starts_with(&canon_src))
        {
            return Err(format!(
                "Cannot {} \"{}\" into itself",
                if kind == TransferKind::Copy {
                    "copy"
                } else {
                    "move"
                },
                name.to_string_lossy()
            ));
        }

        // Moving an item into the exact directory it already lives in is a no-op.
        if kind == TransferKind::Move
            && let Some(parent) = src.parent()
            && parent.canonicalize().ok().as_deref() == Some(canon_dest.as_path())
        {
            skipped_same_dir += 1;
            continue;
        }

        let target = canon_dest.join(name);
        let duplicate_in_batch = !claimed_names.insert(name.to_os_string());
        let target_meta = fs::symlink_metadata(&target).ok();
        if duplicate_in_batch || target_meta.is_some() {
            conflicts.push(name.to_string_lossy().into_owned());
            if src_meta.is_dir() || target_meta.is_some_and(|m| m.is_dir()) {
                has_dir_conflict = true;
            }
        }
        valid_sources.push(src.clone());
    }

    Ok(PastePlan {
        valid_sources,
        dest_dir: canon_dest,
        conflicts,
        has_dir_conflict,
        skipped_same_dir,
        missing_sources,
    })
}

/// Generates a collision-free destination path (`file (copy).ext`, `file (copy 2).ext`, etc.).
pub fn unique_copy_path(
    dest_dir: &Path,
    name: &OsStr,
    is_dir: bool,
    claimed: &mut HashSet<PathBuf>,
) -> PathBuf {
    let direct = dest_dir.join(name);
    if fs::symlink_metadata(&direct).is_err() && !claimed.contains(&direct) {
        claimed.insert(direct.clone());
        return direct;
    }

    let name_str = name.to_string_lossy();
    let (stem, ext) = if is_dir {
        (name_str.as_ref(), "")
    } else {
        split_file_stem_ext(&name_str)
    };

    for n in 1u64.. {
        let candidate_name = if n == 1 {
            if ext.is_empty() {
                format!("{stem} (copy)")
            } else {
                format!("{stem} (copy).{ext}")
            }
        } else if ext.is_empty() {
            format!("{stem} (copy {n})")
        } else {
            format!("{stem} (copy {n}).{ext}")
        };
        let candidate = dest_dir.join(&candidate_name);
        if fs::symlink_metadata(&candidate).is_err() && !claimed.contains(&candidate) {
            claimed.insert(candidate.clone());
            return candidate;
        }
    }
    unreachable!()
}

pub(crate) fn split_file_stem_ext(name: &str) -> (&str, &str) {
    // Dotfiles like `.gitignore` or `.bashrc` keep the leading dot in the stem.
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && dot + 1 < name.len()
    {
        (&name[..dot], &name[dot + 1..])
    } else {
        (name, "")
    }
}

/// Executes a Copy or Move operation with optimal Linux fast paths and lock-free progress.
pub fn execute_paste(
    kind: TransferKind,
    sources: &[PathBuf],
    dest_dir: &Path,
    policy: ConflictPolicy,
    progress: &Arc<OpProgress>,
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    let mut claimed: HashSet<PathBuf> = HashSet::with_capacity(sources.len());
    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(sources.len());

    for src in sources {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        let Ok(meta) = fs::symlink_metadata(src) else {
            continue;
        };
        let Some(name) = src.file_name() else {
            continue;
        };
        let dst = match policy {
            ConflictPolicy::Rename => unique_copy_path(dest_dir, name, meta.is_dir(), &mut claimed),
            ConflictPolicy::MergeOverwrite => {
                let direct = dest_dir.join(name);
                if claimed.insert(direct.clone()) {
                    direct
                } else {
                    unique_copy_path(dest_dir, name, meta.is_dir(), &mut claimed)
                }
            }
        };
        pairs.push((src.clone(), dst));
    }

    if pairs.is_empty() {
        progress.set_phase(OpPhase::Executing);
        return outcome;
    }

    match kind {
        TransferKind::Move => execute_move_pairs(&pairs, policy, progress, &mut outcome),
        TransferKind::Copy => execute_copy_pairs(&pairs, policy, progress, &mut outcome),
    }
    outcome
}

fn execute_move_pairs(
    pairs: &[(PathBuf, PathBuf)],
    policy: ConflictPolicy,
    progress: &Arc<OpProgress>,
    outcome: &mut OpOutcome,
) {
    progress.total_items.store(pairs.len() as u64, Ordering::Relaxed);
    progress.set_phase(OpPhase::Executing);

    let mut cross_device_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (src, dst) in pairs {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return;
        }
        match move_one_same_fs(src, dst, policy, progress) {
            Ok(MoveOneResult::Moved) => {
                outcome.completed += 1;
                progress.done_items.fetch_add(1, Ordering::Relaxed);
            }
            Ok(MoveOneResult::NeedsCrossDevice) => {
                cross_device_pairs.push((src.clone(), dst.clone()));
            }
            Err(err) => {
                outcome.record_err(format!("{}: {err}", src.display()));
                progress.done_items.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    if cross_device_pairs.is_empty() || progress.is_cancelled() {
        outcome.cancelled |= progress.is_cancelled();
        return;
    }

    // Cross-device move: copy in parallel, then delete only sources that copied cleanly.
    progress.set_phase(OpPhase::Scanning);
    progress.done_items.store(0, Ordering::Relaxed);
    progress.total_items.store(0, Ordering::Relaxed);
    progress.done_bytes.store(0, Ordering::Relaxed);
    progress.total_bytes.store(0, Ordering::Relaxed);

    let mut copy_outcome = OpOutcome::default();
    execute_copy_pairs(&cross_device_pairs, policy, progress, &mut copy_outcome);
    if copy_outcome.cancelled || progress.is_cancelled() {
        outcome.cancelled = true;
        return;
    }
    if let Some(err) = copy_outcome.first_error {
        outcome.record_err(err);
        outcome.error_count += copy_outcome.error_count.saturating_sub(1);
        // Safety: do not remove sources when copy encountered errors.
        return;
    }

    let sources_to_delete: Vec<PathBuf> =
        cross_device_pairs.into_iter().map(|(s, _)| s).collect();
    let delete_progress = OpProgress::new();
    let del_outcome = execute_permanent_delete(&sources_to_delete, &delete_progress);
    if let Some(err) = del_outcome.first_error {
        outcome.record_err(err);
    } else {
        outcome.completed += sources_to_delete.len();
    }
}

enum MoveOneResult {
    Moved,
    NeedsCrossDevice,
}

fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn move_one_same_fs(
    src: &Path,
    dst: &Path,
    policy: ConflictPolicy,
    progress: &Arc<OpProgress>,
) -> io::Result<MoveOneResult> {
    if let Ok(dst_meta) = fs::symlink_metadata(dst) {
        let src_meta = fs::symlink_metadata(src)?;
        if same_inode(&src_meta, &dst_meta) && src == dst {
            return Ok(MoveOneResult::Moved);
        }
        if policy == ConflictPolicy::MergeOverwrite && src_meta.is_dir() && dst_meta.is_dir() {
            return merge_move_dir_same_fs(src, dst, progress);
        }
        if src_meta.is_dir() && !dst_meta.is_dir() {
            fs::remove_file(dst)?;
        } else if !src_meta.is_dir() && dst_meta.is_dir() {
            return Err(io::Error::other(format!(
                "Cannot overwrite folder \"{}\" with a file",
                dst.file_name().unwrap_or_default().to_string_lossy()
            )));
        }
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(MoveOneResult::Moved),
        Err(err) if is_cross_device(&err) => Ok(MoveOneResult::NeedsCrossDevice),
        Err(err) => Err(err),
    }
}

/// Recursively merges `src_dir` into an existing `dst_dir` on the same filesystem
/// using O(1) `rename` for every non-conflicting subtree and file.
fn merge_move_dir_same_fs(
    src_dir: &Path,
    dst_dir: &Path,
    progress: &Arc<OpProgress>,
) -> io::Result<MoveOneResult> {
    let mut stack = vec![(src_dir.to_path_buf(), dst_dir.to_path_buf(), false)];
    while let Some((cur_src, cur_dst, cleanup)) = stack.pop() {
        if progress.is_cancelled() {
            return Ok(MoveOneResult::Moved);
        }
        if cleanup {
            fs::remove_dir(&cur_src)?;
            continue;
        }
        stack.push((cur_src.clone(), cur_dst.clone(), true));
        for entry in fs::read_dir(&cur_src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = cur_dst.join(entry.file_name());
            let child_is_dir = entry.file_type()?.is_dir();
            if let Ok(dst_meta) = fs::symlink_metadata(&child_dst) {
                if child_is_dir && dst_meta.is_dir() {
                    stack.push((child_src, child_dst, false));
                    continue;
                }
                if child_is_dir && !dst_meta.is_dir() {
                    fs::remove_file(&child_dst)?;
                } else if !child_is_dir && dst_meta.is_dir() {
                    return Err(io::Error::other(format!(
                        "Cannot overwrite folder \"{}\" with a file",
                        entry.file_name().to_string_lossy()
                    )));
                }
            }
            match fs::rename(&child_src, &child_dst) {
                Ok(()) => {}
                Err(err) if is_cross_device(&err) => return Ok(MoveOneResult::NeedsCrossDevice),
                Err(err) => return Err(err),
            }
        }
    }
    Ok(MoveOneResult::Moved)
}

fn is_cross_device(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::CrossesDevices || err.raw_os_error() == Some(18)
}

struct CopyJob {
    src: PathBuf,
    dst: PathBuf,
    size: u64,
    mode: u32,
}

fn execute_copy_pairs(
    pairs: &[(PathBuf, PathBuf)],
    policy: ConflictPolicy,
    progress: &Arc<OpProgress>,
    outcome: &mut OpOutcome,
) {
    progress.set_phase(OpPhase::Scanning);

    let mut dirs_to_create: Vec<(PathBuf, u32)> = Vec::new();
    let mut symlinks: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut files: Vec<CopyJob> = Vec::new();
    let mut queue: VecDeque<(PathBuf, PathBuf)> = VecDeque::new();
    let mut total_bytes = 0u64;
    let mut total_items = 0u64;

    for (src, dst) in pairs {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return;
        }
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(err) => {
                outcome.record_err(format!("{}: {err}", src.display()));
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            symlinks.push((src.clone(), dst.clone()));
            total_items += 1;
            progress.total_items.store(total_items, Ordering::Relaxed);
        } else if ft.is_dir() {
            dirs_to_create.push((dst.clone(), meta.permissions().mode()));
            queue.push_back((src.clone(), dst.clone()));
            total_items += 1;
            progress.total_items.store(total_items, Ordering::Relaxed);
        } else if ft.is_file() {
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);
            total_items += 1;
            files.push(CopyJob {
                src: src.clone(),
                dst: dst.clone(),
                size,
                mode: meta.permissions().mode(),
            });
            progress.total_bytes.store(total_bytes, Ordering::Relaxed);
            progress.total_items.store(total_items, Ordering::Relaxed);
        }
    }

    // Iterative BFS walk of subdirectories.
    while let Some((src_dir, dst_dir)) = queue.pop_front() {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return;
        }
        let read_dir = match fs::read_dir(&src_dir) {
            Ok(rd) => rd,
            Err(err) => {
                outcome.record_err(format!("{}: {err}", src_dir.display()));
                continue;
            }
        };
        for entry in read_dir {
            if progress.is_cancelled() {
                outcome.cancelled = true;
                return;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(err) => {
                    outcome.record_err(err.to_string());
                    continue;
                }
            };
            let child_src = entry.path();
            let child_dst = dst_dir.join(entry.file_name());
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                symlinks.push((child_src, child_dst));
                total_items += 1;
            } else if ft.is_dir() {
                let mode = fs::symlink_metadata(&child_src)
                    .map_or(0o755, |m| m.permissions().mode());
                dirs_to_create.push((child_dst.clone(), mode));
                queue.push_back((child_src, child_dst));
                total_items += 1;
            } else if ft.is_file() {
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(err) => {
                        outcome.record_err(format!("{}: {err}", child_src.display()));
                        continue;
                    }
                };
                let size = meta.len();
                total_bytes = total_bytes.saturating_add(size);
                total_items += 1;
                files.push(CopyJob {
                    src: child_src,
                    dst: child_dst,
                    size,
                    mode: meta.permissions().mode(),
                });
            }
            if total_items & 63 == 0 {
                progress.total_bytes.store(total_bytes, Ordering::Relaxed);
                progress.total_items.store(total_items, Ordering::Relaxed);
            }
        }
    }

    progress.total_bytes.store(total_bytes, Ordering::Relaxed);
    progress.total_items.store(total_items, Ordering::Relaxed);
    progress.set_phase(OpPhase::Executing);

    // 1. Create directories top-down so parent directories exist before parallel workers start.
    for (dir_path, mode) in &dirs_to_create {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return;
        }
        if let Ok(existing) = fs::symlink_metadata(dir_path) {
            if !existing.is_dir() {
                if policy == ConflictPolicy::MergeOverwrite {
                    if let Err(err) = fs::remove_file(dir_path) {
                        outcome.record_err(format!("{}: {err}", dir_path.display()));
                        progress.done_items.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                } else {
                    outcome.record_err(format!("{}: destination already exists", dir_path.display()));
                    progress.done_items.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            } else {
                progress.done_items.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        match fs::create_dir_all(dir_path) {
            Ok(()) => {
                // Ensure owner rwx while copying children; restore exact mode at end if needed.
                let _ = fs::set_permissions(dir_path, fs::Permissions::from_mode(*mode | 0o700));
            }
            Err(err) => outcome.record_err(format!("{}: {err}", dir_path.display())),
        }
        progress.done_items.fetch_add(1, Ordering::Relaxed);
    }

    // 2. Recreate symlinks without dereferencing.
    for (src, dst) in &symlinks {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return;
        }
        if let Ok(dst_meta) = fs::symlink_metadata(dst) {
            if fs::symlink_metadata(src)
                .is_ok_and(|src_meta| same_inode(&src_meta, &dst_meta))
            {
                progress.done_items.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if policy == ConflictPolicy::MergeOverwrite {
                let _ = fs::remove_file(dst);
            } else {
                outcome.record_err(format!("{}: destination already exists", dst.display()));
                progress.done_items.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        match fs::read_link(src).and_then(|target| std::os::unix::fs::symlink(&target, dst)) {
            Ok(()) => {}
            Err(err) => outcome.record_err(format!("{}: {err}", src.display())),
        }
        progress.done_items.fetch_add(1, Ordering::Relaxed);
    }

    // 3. Copy files in parallel, sorted largest-first (LPT scheduling minimizes tail latency).
    if !files.is_empty() {
        files.sort_unstable_by_key(|f| std::cmp::Reverse(f.size));
        let workers = worker_count(files.len());
        let next_idx = AtomicUsize::new(0);
        let err_state: Mutex<(Option<String>, usize)> = Mutex::new((None, 0));

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let files_ref = &files;
                let next_ref = &next_idx;
                let prog_ref = progress;
                let err_ref = &err_state;
                scope.spawn(move || {
                    let mut fallback_buf: Vec<u8> = Vec::new();
                    loop {
                        if prog_ref.is_cancelled() {
                            break;
                        }
                        let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = files_ref.get(idx) else {
                            break;
                        };
                        match copy_file_fast(job, policy, prog_ref, &mut fallback_buf) {
                            Ok(()) => {
                                prog_ref.done_items.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(err) if err.kind() == io::ErrorKind::Interrupted && prog_ref.is_cancelled() => {
                                break;
                            }
                            Err(err) => {
                                if let Ok(mut guard) = err_ref.lock() {
                                    if guard.0.is_none() {
                                        guard.0 = Some(format!("{}: {err}", job.src.display()));
                                    }
                                    guard.1 += 1;
                                }
                                prog_ref.done_items.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                });
            }
        });

        if let Ok(guard) = err_state.into_inner()
            && let Some(first) = guard.0
        {
            outcome.record_err(first);
            outcome.error_count += guard.1.saturating_sub(1);
        }
    }

    // Restore exact directory permissions bottom-up (for read-only directories).
    for (dir_path, mode) in dirs_to_create.iter().rev() {
        if *mode & 0o700 != 0o700 {
            let _ = fs::set_permissions(dir_path, fs::Permissions::from_mode(*mode));
        }
    }

    if progress.is_cancelled() {
        outcome.cancelled = true;
    } else if outcome.error_count == 0 {
        outcome.completed = pairs.len();
    }
}

fn copy_file_fast(
    job: &CopyJob,
    policy: ConflictPolicy,
    progress: &Arc<OpProgress>,
    fallback_buf: &mut Vec<u8>,
) -> io::Result<()> {
    if let Ok(dst_meta) = fs::symlink_metadata(&job.dst) {
        if let Ok(src_meta) = fs::symlink_metadata(&job.src)
            && same_inode(&src_meta, &dst_meta)
        {
            // Never unlink or truncate when source and destination are the exact same file.
            progress.done_bytes.fetch_add(job.size, Ordering::Relaxed);
            return Ok(());
        }
        if dst_meta.is_dir() {
            return Err(io::Error::other(format!(
                "Cannot overwrite folder \"{}\" with a file",
                job.dst.file_name().unwrap_or_default().to_string_lossy()
            )));
        }
        if policy == ConflictPolicy::MergeOverwrite {
            // Unlink existing file/symlink so we never write through a destination symlink
            // or fail on a read-only destination file.
            fs::remove_file(&job.dst)?;
        }
    }

    let mut src = File::open(&job.src)?;
    let mtime = src.metadata().ok().and_then(|m| m.modified().ok());
    let mut dst = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&job.dst)?;

    let copy_res = copy_contents_fast(&mut src, &mut dst, job.size, progress, fallback_buf);
    if let Err(err) = copy_res {
        drop(dst);
        let _ = fs::remove_file(&job.dst);
        return Err(err);
    }

    let _ = dst.set_permissions(fs::Permissions::from_mode(job.mode));
    if let Some(t) = mtime {
        let _ = dst.set_modified(t);
    }
    Ok(())
}

fn copy_contents_fast(
    src: &mut File,
    dst: &mut File,
    size: u64,
    progress: &Arc<OpProgress>,
    fallback_buf: &mut Vec<u8>,
) -> io::Result<()> {
    if size == 0 {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let src_fd = src.as_raw_fd();
        let dst_fd = dst.as_raw_fd();

        // Tier 1: O(1) zero-copy CoW reflink (Btrfs, XFS, bcachefs).
        if try_ficlone(src_fd, dst_fd) {
            progress.done_bytes.fetch_add(size, Ordering::Relaxed);
            return Ok(());
        }

        // Hint sequential readahead for medium/large files.
        if size >= 256 * 1024 {
            advise_sequential(src_fd);
        }

        // Tier 2: Chunked in-kernel `copy_file_range` (zero userspace copies).
        loop {
            if progress.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
            }
            match copy_file_range_once(src_fd, dst_fd, KERNEL_COPY_CHUNK) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if is_copy_file_range_unsupported(&err) => break,
                Err(err) => return Err(err),
            }
        }
    }

    // Tier 3: Large 1 MiB reusable userspace buffer fallback.
    if fallback_buf.len() < FALLBACK_BUF_SIZE {
        fallback_buf.resize(FALLBACK_BUF_SIZE, 0);
    }
    loop {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        let n = match src.read(fallback_buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        dst.write_all(&fallback_buf[..n])?;
        progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64"
    )
))]
fn try_ficlone(src_fd: std::os::fd::RawFd, dst_fd: std::os::fd::RawFd) -> bool {
    // From <linux/fs.h>: #define FICLONE _IOW(0x94, 9, int)
    const FICLONE: std::ffi::c_ulong = 0x4004_9409;
    // SAFETY: Standard POSIX `ioctl` libc symbol.
    unsafe extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    }
    // SAFETY: `dst_fd` and `src_fd` are valid open file descriptors; FICLONE takes `src_fd` by value.
    unsafe { ioctl(dst_fd, FICLONE, src_fd as std::ffi::c_int) == 0 }
}

#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64"
    ))
))]
fn try_ficlone(_src_fd: std::os::fd::RawFd, _dst_fd: std::os::fd::RawFd) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn advise_sequential(fd: std::os::fd::RawFd) {
    // From <bits/fcntl-linux.h>: #define POSIX_FADV_SEQUENTIAL 2
    const POSIX_FADV_SEQUENTIAL: std::ffi::c_int = 2;
    // SAFETY: Standard POSIX `posix_fadvise` libc symbol.
    unsafe extern "C" {
        fn posix_fadvise(
            fd: std::ffi::c_int,
            offset: i64,
            len: i64,
            advice: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }
    // SAFETY: `fd` is an open file descriptor; `posix_fadvise` is advisory-only.
    unsafe {
        let _ = posix_fadvise(fd, 0, 0, POSIX_FADV_SEQUENTIAL);
    }
}

#[cfg(target_os = "linux")]
fn copy_file_range_once(
    src_fd: std::os::fd::RawFd,
    dst_fd: std::os::fd::RawFd,
    len: usize,
) -> io::Result<usize> {
    // SAFETY: Standard Linux `copy_file_range` libc symbol.
    unsafe extern "C" {
        fn copy_file_range(
            infd: std::ffi::c_int,
            pinoff: *mut i64,
            outfd: std::ffi::c_int,
            poutoff: *mut i64,
            length: usize,
            flags: std::ffi::c_uint,
        ) -> isize;
    }
    // SAFETY: Both descriptors are valid; NULL offsets use and advance current file offsets.
    let res = unsafe {
        copy_file_range(
            src_fd,
            std::ptr::null_mut(),
            dst_fd,
            std::ptr::null_mut(),
            len,
            0,
        )
    };
    if res < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(res as usize)
    }
}

#[cfg(target_os = "linux")]
fn is_copy_file_range_unsupported(err: &io::Error) -> bool {
    // EXDEV (18), EINVAL (22), ENOSYS (38), EOPNOTSUPP (95), EPERM (1), EBADF (9), ETXTBSY (26)
    matches!(
        err.kind(),
        io::ErrorKind::CrossesDevices
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::Unsupported
            | io::ErrorKind::PermissionDenied
    ) || matches!(err.raw_os_error(), Some(1 | 9 | 18 | 22 | 26 | 38 | 95))
}

/// Executes a Delete operation (either Freedesktop Trash or fast parallel permanent deletion).
pub fn execute_delete(
    kind: DeleteKind,
    paths: &[PathBuf],
    progress: &Arc<OpProgress>,
) -> OpOutcome {
    match kind {
        DeleteKind::Permanent => execute_permanent_delete(paths, progress),
        DeleteKind::Trash => execute_trash_delete(paths, None, progress),
    }
}

fn execute_permanent_delete(paths: &[PathBuf], progress: &Arc<OpProgress>) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    progress.set_phase(OpPhase::Scanning);

    let mut files: Vec<PathBuf> = Vec::new();
    let mut dirs_by_depth: Vec<Vec<PathBuf>> = Vec::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    let mut total_items = 0u64;

    for path in paths {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                outcome.record_err(format!("{}: {err}", path.display()));
                continue;
            }
        };
        // Never follow symlinks to directories — unlink the symlink itself.
        if meta.file_type().is_dir() {
            if dirs_by_depth.is_empty() {
                dirs_by_depth.push(Vec::new());
            }
            dirs_by_depth[0].push(path.clone());
            queue.push_back((path.clone(), 0));
        } else {
            files.push(path.clone());
        }
        total_items += 1;
        progress.total_items.store(total_items, Ordering::Relaxed);
    }

    // Ultra-fast iterative scan using `DirEntry::file_type()` (`d_type`, zero extra `stat` calls).
    while let Some((dir, depth)) = queue.pop_front() {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        let read_dir = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) => {
                outcome.record_err(format!("{}: {err}", dir.display()));
                continue;
            }
        };
        let next_depth = depth + 1;
        for entry in read_dir {
            if progress.is_cancelled() {
                outcome.cancelled = true;
                return outcome;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(err) => {
                    outcome.record_err(err.to_string());
                    continue;
                }
            };
            let child = entry.path();
            let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
            if is_dir {
                if dirs_by_depth.len() <= next_depth {
                    dirs_by_depth.resize_with(next_depth + 1, Vec::new);
                }
                dirs_by_depth[next_depth].push(child.clone());
                queue.push_back((child, next_depth));
            } else {
                files.push(child);
            }
            total_items += 1;
            if total_items & 127 == 0 {
                progress.total_items.store(total_items, Ordering::Relaxed);
            }
        }
    }

    progress.total_items.store(total_items, Ordering::Relaxed);
    progress.set_phase(OpPhase::Executing);

    // 1. Parallel lock-free unlink of all files & symlinks with batched progress updates.
    if !files.is_empty() {
        let workers = worker_count(files.len());
        let next_idx = AtomicUsize::new(0);
        let err_state: Mutex<(Option<String>, usize)> = Mutex::new((None, 0));

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let files_ref = &files;
                let next_ref = &next_idx;
                let prog_ref = progress;
                let err_ref = &err_state;
                scope.spawn(move || {
                    let mut batch = 0u64;
                    loop {
                        if batch & 31 == 0 && prog_ref.is_cancelled() {
                            break;
                        }
                        let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = files_ref.get(idx) else {
                            break;
                        };
                        if let Err(err) = fs::remove_file(path)
                            && err.kind() != io::ErrorKind::NotFound
                            && let Ok(mut guard) = err_ref.lock()
                        {
                            if guard.0.is_none() {
                                guard.0 = Some(format!("{}: {err}", path.display()));
                            }
                            guard.1 += 1;
                        }
                        batch += 1;
                        if batch >= DELETE_PROGRESS_BATCH {
                            prog_ref.done_items.fetch_add(batch, Ordering::Relaxed);
                            batch = 0;
                        }
                    }
                    if batch > 0 {
                        prog_ref.done_items.fetch_add(batch, Ordering::Relaxed);
                    }
                });
            }
        });

        if let Ok(guard) = err_state.into_inner()
            && let Some(first) = guard.0
        {
            outcome.record_err(first);
            outcome.error_count += guard.1.saturating_sub(1);
        }
    }

    // 2. Remove directories deepest-first, parallel within each depth level.
    for level in dirs_by_depth.iter().rev() {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        if level.is_empty() {
            continue;
        }
        if level.len() < 16 {
            for dir in level {
                if progress.is_cancelled() {
                    outcome.cancelled = true;
                    return outcome;
                }
                if let Err(err) = fs::remove_dir(dir)
                    && err.kind() != io::ErrorKind::NotFound
                {
                    outcome.record_err(format!("{}: {err}", dir.display()));
                }
                progress.done_items.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let workers = worker_count(level.len());
            let next_idx = AtomicUsize::new(0);
            let err_state: Mutex<(Option<String>, usize)> = Mutex::new((None, 0));
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let next_ref = &next_idx;
                    let prog_ref = progress;
                    let err_ref = &err_state;
                    scope.spawn(move || {
                        let mut batch = 0u64;
                        loop {
                            if batch & 31 == 0 && prog_ref.is_cancelled() {
                                break;
                            }
                            let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                            let Some(dir) = level.get(idx) else {
                                break;
                            };
                            if let Err(err) = fs::remove_dir(dir)
                                && err.kind() != io::ErrorKind::NotFound
                                && let Ok(mut guard) = err_ref.lock()
                            {
                                if guard.0.is_none() {
                                    guard.0 = Some(format!("{}: {err}", dir.display()));
                                }
                                guard.1 += 1;
                            }
                            batch += 1;
                            if batch >= DELETE_PROGRESS_BATCH {
                                prog_ref.done_items.fetch_add(batch, Ordering::Relaxed);
                                batch = 0;
                            }
                        }
                        if batch > 0 {
                            prog_ref.done_items.fetch_add(batch, Ordering::Relaxed);
                        }
                    });
                }
            });
            if let Ok(guard) = err_state.into_inner()
                && let Some(first) = guard.0
            {
                outcome.record_err(first);
                outcome.error_count += guard.1.saturating_sub(1);
            }
        }
    }

    if progress.is_cancelled() {
        outcome.cancelled = true;
    } else if outcome.error_count == 0 {
        outcome.completed = paths.len();
    }
    outcome
}

fn default_trash_root() -> io::Result<PathBuf> {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(data_home).join("Trash"));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".local/share/Trash"))
}

fn percent_encode_trash_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::with_capacity(path.as_os_str().len());
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn trash_deletion_date() -> String {
    glib::DateTime::now_local()
        .ok()
        .and_then(|dt| dt.format("%Y-%m-%dT%H:%M:%S").ok())
        .map_or_else(|| "1970-01-01T00:00:00".into(), |s| s.to_string())
}

fn claim_trash_slot(
    trash_files: &Path,
    trash_info: &Path,
    original_path: &Path,
) -> io::Result<(PathBuf, PathBuf)> {
    let base = original_path
        .file_name()
        .ok_or_else(|| io::Error::other("Invalid file name"))?
        .to_string_lossy();
    let encoded = percent_encode_trash_path(original_path);
    let date = trash_deletion_date();
    let payload = format!("[Trash Info]\nPath={encoded}\nDeletionDate={date}\n");

    for n in 1u64.. {
        let candidate = if n == 1 {
            base.to_string()
        } else {
            format!("{base}.{n}")
        };
        let info_path = trash_info.join(format!("{candidate}.trashinfo"));
        let file_path = trash_files.join(&candidate);
        if fs::symlink_metadata(&file_path).is_ok() {
            continue;
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(mut info_file) => {
                if let Err(err) = info_file.write_all(payload.as_bytes()) {
                    drop(info_file);
                    let _ = fs::remove_file(&info_path);
                    return Err(err);
                }
                return Ok((file_path, info_path));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

/// Moves `paths` into the Freedesktop Trash (`custom_trash_root = None` uses system trash).
pub fn execute_trash_delete(
    paths: &[PathBuf],
    custom_trash_root: Option<&Path>,
    progress: &Arc<OpProgress>,
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    let use_gio_fallback = custom_trash_root.is_none();
    let trash_root = match custom_trash_root {
        Some(dir) => dir.to_path_buf(),
        None => match default_trash_root() {
            Ok(dir) => dir,
            Err(err) => {
                outcome.record_err(err.to_string());
                return outcome;
            }
        },
    };
    let trash_files = trash_root.join("files");
    let trash_info = trash_root.join("info");
    if let Err(err) = fs::create_dir_all(&trash_files).and_then(|()| fs::create_dir_all(&trash_info)) {
        outcome.record_err(format!("Could not prepare Trash directory: {err}"));
        return outcome;
    }
    let trash_dev = fs::metadata(&trash_files).ok().map(|m| m.dev());

    progress.total_items.store(paths.len() as u64, Ordering::Relaxed);
    progress.set_phase(OpPhase::Executing);

    let mut cross_device_items: Vec<PathBuf> = Vec::new();
    for src in paths {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                progress.done_items.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Err(err) => {
                outcome.record_err(format!("{}: {err}", src.display()));
                progress.done_items.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        let same_dev = trash_dev == Some(meta.dev());
        if same_dev {
            match trash_same_fs(src, &trash_files, &trash_info) {
                Ok(()) => outcome.completed += 1,
                Err(err) if is_cross_device(&err) => {
                    cross_device_items.push(src.clone());
                    continue;
                }
                Err(err) => outcome.record_err(format!("{}: {err}", src.display())),
            }
            progress.done_items.fetch_add(1, Ordering::Relaxed);
        } else if use_gio_fallback && gio::File::for_path(src).trash(gio::Cancellable::NONE).is_ok() {
            // Let GIO use mount-local `.Trash-$uid` in O(1) when supported on external volumes.
            outcome.completed += 1;
            progress.done_items.fetch_add(1, Ordering::Relaxed);
        } else {
            cross_device_items.push(src.clone());
        }
    }

    if cross_device_items.is_empty() || progress.is_cancelled() {
        outcome.cancelled |= progress.is_cancelled();
        return outcome;
    }

    // Cross-device fallback into home Trash: fast parallel copy + safe delete.
    let mut pairs: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(cross_device_items.len());
    for src in cross_device_items {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        let abs = absolute_path_without_deref(&src);
        match claim_trash_slot(&trash_files, &trash_info, &abs) {
            Ok((dst_file, info_path)) => pairs.push((src, dst_file, info_path)),
            Err(err) => outcome.record_err(format!("{}: {err}", src.display())),
        }
    }
    if pairs.is_empty() {
        return outcome;
    }

    let copy_pairs: Vec<(PathBuf, PathBuf)> = pairs
        .iter()
        .map(|(s, d, _)| (s.clone(), d.clone()))
        .collect();
    progress.set_phase(OpPhase::Scanning);
    progress.done_items.store(0, Ordering::Relaxed);
    progress.total_items.store(0, Ordering::Relaxed);
    progress.done_bytes.store(0, Ordering::Relaxed);
    progress.total_bytes.store(0, Ordering::Relaxed);

    let mut copy_outcome = OpOutcome::default();
    execute_copy_pairs(
        &copy_pairs,
        ConflictPolicy::MergeOverwrite,
        progress,
        &mut copy_outcome,
    );
    if copy_outcome.cancelled || progress.is_cancelled() || copy_outcome.error_count > 0 {
        for (_, dst_file, info_path) in &pairs {
            let _ = fs::remove_file(info_path);
            if fs::symlink_metadata(dst_file).is_ok_and(|m| m.is_dir()) {
                let _ = fs::remove_dir_all(dst_file);
            } else {
                let _ = fs::remove_file(dst_file);
            }
        }
        outcome.cancelled |= copy_outcome.cancelled || progress.is_cancelled();
        if let Some(err) = copy_outcome.first_error {
            outcome.record_err(err);
        }
        return outcome;
    }

    let sources_to_remove: Vec<PathBuf> = pairs.into_iter().map(|(s, _, _)| s).collect();
    let cleanup_progress = OpProgress::new();
    let del = execute_permanent_delete(&sources_to_remove, &cleanup_progress);
    if let Some(err) = del.first_error {
        outcome.record_err(err);
    } else {
        outcome.completed += sources_to_remove.len();
    }
    outcome
}

fn trash_same_fs(src: &Path, trash_files: &Path, trash_info: &Path) -> io::Result<()> {
    let abs = absolute_path_without_deref(src);
    let (dst_file, info_path) = claim_trash_slot(trash_files, trash_info, &abs)?;
    if let Err(err) = fs::rename(src, &dst_file) {
        let _ = fs::remove_file(&info_path);
        return Err(err);
    }
    Ok(())
}

fn absolute_path_without_deref(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Validates a new basename for `old_path`.
/// Returns `Ok(None)` when the name is unchanged, `Ok(Some(new_path))` when valid,
/// or `Err(reason)` if the name is invalid or already exists in the parent directory.
pub fn validate_rename_name(old_path: &Path, new_name: &str) -> Result<Option<PathBuf>, String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err("Name cannot be empty.".into());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Invalid file name.".into());
    }
    if trimmed.contains(['/', '\0']) {
        return Err("Name cannot contain '/'.".into());
    }
    let parent = old_path
        .parent()
        .ok_or_else(|| "Cannot rename this path.".to_string())?;
    if old_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|current| current == trimmed)
    {
        return Ok(None);
    }
    let target = parent.join(trimmed);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(format!("\"{trimmed}\" already exists."));
    }
    Ok(Some(target))
}

pub fn rename_path(old_path: &Path, new_name: &str) -> Result<Option<PathBuf>, String> {
    let Some(target) = validate_rename_name(old_path, new_name)? else {
        return Ok(None);
    };
    fs::rename(old_path, &target)
        .map_err(|err| format!("Could not rename to \"{}\": {err}", new_name.trim()))?;
    Ok(Some(target))
}

/// Validates a new entry name inside `dir`.
/// Returns `Ok(target_path)` when valid and non-conflicting, or `Err(reason)` otherwise.
pub fn validate_new_entry_name(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Name cannot be empty.".into());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Invalid file name.".into());
    }
    if trimmed.contains(['/', '\0']) {
        return Err("Name cannot contain '/'.".into());
    }
    if !dir.is_dir() {
        return Err("Destination folder unavailable.".into());
    }
    let target = dir.join(trimmed);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(format!("\"{trimmed}\" already exists."));
    }
    Ok(target)
}

pub fn create_dir_entry(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let target = validate_new_entry_name(dir, name)?;
    fs::create_dir(&target)
        .map_err(|err| format!("Could not create folder \"{}\": {err}", name.trim()))?;
    Ok(target)
}

pub fn create_file_entry(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let target = validate_new_entry_name(dir, name)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|err| format!("Could not create file \"{}\": {err}", name.trim()))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "recircles-fileops-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn copy_handles_nested_dirs_hidden_files_symlinks_and_progress() {
        let root = temp_dir("copy");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        fs::create_dir_all(src_dir.join("sub/deep")).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let payload = vec![0xABu8; 512 * 1024];
        fs::write(src_dir.join("big.bin"), &payload).unwrap();
        fs::write(src_dir.join(".hidden"), b"secret").unwrap();
        fs::write(src_dir.join("sub/deep/note.txt"), b"hello world").unwrap();
        std::os::unix::fs::symlink("big.bin", src_dir.join("link.bin")).unwrap();

        let progress = OpProgress::new();
        let outcome = execute_paste(
            TransferKind::Copy,
            std::slice::from_ref(&src_dir),
            &dst_dir,
            ConflictPolicy::Rename,
            &progress,
        );
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert_eq!(outcome.completed, 1);
        assert!(!outcome.cancelled);

        let copied = dst_dir.join("src");
        assert_eq!(fs::read(copied.join("big.bin")).unwrap(), payload);
        assert_eq!(fs::read(copied.join(".hidden")).unwrap(), b"secret");
        assert_eq!(
            fs::read(copied.join("sub/deep/note.txt")).unwrap(),
            b"hello world"
        );
        let link_meta = fs::symlink_metadata(copied.join("link.bin")).unwrap();
        assert!(link_meta.file_type().is_symlink());
        assert_eq!(
            fs::read_link(copied.join("link.bin")).unwrap(),
            PathBuf::from("big.bin")
        );

        let snap = progress.snapshot();
        assert_eq!(snap.phase, OpPhase::Executing);
        assert_eq!(snap.done_bytes, snap.total_bytes);
        assert!(snap.total_bytes >= payload.len() as u64);
        assert_eq!(snap.done_items, snap.total_items);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn conflict_detection_rename_merge_overwrite_and_self_copy_guard() {
        let root = temp_dir("conflicts");
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        let dest = root.join("dest");
        fs::create_dir_all(dir_a.join("folder")).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::create_dir_all(dest.join("folder")).unwrap();

        fs::write(dir_a.join("report.pdf"), b"from_a").unwrap();
        fs::write(dir_a.join(".env"), b"env_a").unwrap();
        fs::write(dir_a.join("folder/new.txt"), b"new").unwrap();
        fs::write(dir_a.join("folder/shared.txt"), b"updated").unwrap();
        fs::write(dir_b.join("report.pdf"), b"from_b").unwrap();

        fs::write(dest.join("report.pdf"), b"existing").unwrap();
        fs::write(dest.join(".env"), b"existing_env").unwrap();
        fs::write(dest.join("folder/old.txt"), b"old").unwrap();
        fs::write(dest.join("folder/shared.txt"), b"stale").unwrap();

        // Guard against copying folder into itself or a child.
        assert!(inspect_paste(TransferKind::Copy, std::slice::from_ref(&dir_a), &dir_a).is_err());
        assert!(
            inspect_paste(
                TransferKind::Copy,
                std::slice::from_ref(&dir_a),
                &dir_a.join("folder"),
            )
            .is_err()
        );

        // Detect existing target conflicts AND duplicate basenames in one batch.
        let plan = inspect_paste(
            TransferKind::Copy,
            &[
                dir_a.join("report.pdf"),
                dir_b.join("report.pdf"),
                dir_a.join(".env"),
                dir_a.join("folder"),
            ],
            &dest,
        )
        .unwrap();
        assert_eq!(plan.conflicts.len(), 4);
        assert!(plan.has_dir_conflict);

        // Policy::Rename preserves existing files and creates distinct `(copy)` / `(copy 2)` names.
        let progress = OpProgress::new();
        let outcome = execute_paste(
            TransferKind::Copy,
            &plan.valid_sources,
            &plan.dest_dir,
            ConflictPolicy::Rename,
            &progress,
        );
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert_eq!(fs::read(dest.join("report.pdf")).unwrap(), b"existing");
        assert_eq!(fs::read(dest.join("report (copy).pdf")).unwrap(), b"from_a");
        assert_eq!(
            fs::read(dest.join("report (copy 2).pdf")).unwrap(),
            b"from_b"
        );
        assert_eq!(fs::read(dest.join(".env (copy)")).unwrap(), b"env_a");
        assert!(dest.join("folder (copy)/new.txt").is_file());

        // Policy::MergeOverwrite merges folder contents and overwrites conflicting files.
        let progress2 = OpProgress::new();
        let merge_outcome = execute_paste(
            TransferKind::Move,
            &[dir_a.join("folder"), dir_a.join("report.pdf")],
            &dest,
            ConflictPolicy::MergeOverwrite,
            &progress2,
        );
        assert_eq!(
            merge_outcome.error_count, 0,
            "{:?}",
            merge_outcome.first_error
        );
        assert!(!dir_a.join("folder").exists());
        assert!(!dir_a.join("report.pdf").exists());
        assert_eq!(fs::read(dest.join("report.pdf")).unwrap(), b"from_a");
        assert_eq!(fs::read(dest.join("folder/old.txt")).unwrap(), b"old");
        assert_eq!(fs::read(dest.join("folder/new.txt")).unwrap(), b"new");
        assert_eq!(fs::read(dest.join("folder/shared.txt")).unwrap(), b"updated");

        // Moving into the exact same directory is skipped as a no-op.
        let noop = inspect_paste(TransferKind::Move, &[dest.join("report.pdf")], &dest).unwrap();
        assert!(noop.valid_sources.is_empty());
        assert_eq!(noop.skipped_same_dir, 1);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permanent_delete_removes_trees_in_parallel_without_following_dir_symlinks() {
        let root = temp_dir("perm-del");
        let target_keep = root.join("keep_me");
        let victim = root.join("victim");
        fs::create_dir_all(&target_keep).unwrap();
        fs::write(target_keep.join("precious.txt"), b"safe").unwrap();

        fs::create_dir_all(victim.join("nested/a/b")).unwrap();
        for i in 0..40 {
            fs::write(victim.join(format!("nested/file_{i}.txt")), b"x").unwrap();
        }
        std::os::unix::fs::symlink(&target_keep, victim.join("link_to_keep")).unwrap();

        let progress = OpProgress::new();
        let outcome = execute_delete(
            DeleteKind::Permanent,
            std::slice::from_ref(&victim),
            &progress,
        );
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert!(!victim.exists());
        // The symlink target directory and its contents must remain untouched.
        assert_eq!(fs::read(target_keep.join("precious.txt")).unwrap(), b"safe");

        let snap = progress.snapshot();
        assert_eq!(snap.done_items, snap.total_items);
        assert!(snap.total_items >= 45);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trash_delete_writes_freedesktop_trashinfo_and_handles_name_collisions() {
        let root = temp_dir("trash");
        let trash_root = root.join("Trash");
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();

        let spaced = work.join("my photo #1.png");
        fs::write(&spaced, b"png-1").unwrap();

        let progress = OpProgress::new();
        let outcome =
            execute_trash_delete(std::slice::from_ref(&spaced), Some(&trash_root), &progress);
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert!(!spaced.exists());
        assert_eq!(
            fs::read(trash_root.join("files/my photo #1.png")).unwrap(),
            b"png-1"
        );
        let info = fs::read_to_string(trash_root.join("info/my photo #1.png.trashinfo")).unwrap();
        assert!(info.starts_with("[Trash Info]\nPath="));
        assert!(info.contains("my%20photo%20%231.png"));
        assert!(info.contains("DeletionDate="));

        // Second file with identical basename gets `.2` suffix in Trash.
        fs::write(&spaced, b"png-2").unwrap();
        let progress2 = OpProgress::new();
        let outcome2 =
            execute_trash_delete(std::slice::from_ref(&spaced), Some(&trash_root), &progress2);
        assert_eq!(outcome2.error_count, 0, "{:?}", outcome2.first_error);
        assert_eq!(
            fs::read(trash_root.join("files/my photo #1.png.2")).unwrap(),
            b"png-2"
        );
        assert!(trash_root.join("info/my photo #1.png.2.trashinfo").is_file());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_stops_copy_cleanly() {
        let root = temp_dir("cancel");
        let src = root.join("src.bin");
        let dst_dir = root.join("dst");
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(&src, b"hello").unwrap();

        let progress = OpProgress::new();
        progress.request_cancel();
        let outcome = execute_paste(
            TransferKind::Copy,
            &[src],
            &dst_dir,
            ConflictPolicy::Rename,
            &progress,
        );
        assert!(outcome.cancelled);
        assert!(!dst_dir.join("src.bin").exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn self_overwrite_copy_never_truncates_or_deletes_source_file() {
        let root = temp_dir("self-overwrite");
        let file = root.join("important.dat");
        fs::write(&file, b"do not lose this data").unwrap();

        let progress = OpProgress::new();
        let outcome = execute_paste(
            TransferKind::Copy,
            std::slice::from_ref(&file),
            &root,
            ConflictPolicy::MergeOverwrite,
            &progress,
        );
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert_eq!(fs::read(&file).unwrap(), b"do not lose this data");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rename_path_validates_names_guards_collisions_and_renames_files_and_dirs() {
        let root = temp_dir("rename");
        let a = root.join("alpha.txt");
        let b = root.join("beta.txt");
        let folder = root.join("old_dir");
        fs::write(&a, b"hello").unwrap();
        fs::write(&b, b"world").unwrap();
        fs::create_dir(&folder).unwrap();

        assert!(validate_rename_name(&a, "").is_err());
        assert!(validate_rename_name(&a, "   ").is_err());
        assert!(validate_rename_name(&a, ".").is_err());
        assert!(validate_rename_name(&a, "..").is_err());
        assert!(validate_rename_name(&a, "sub/file.txt").is_err());
        assert!(validate_rename_name(&a, "beta.txt").is_err());
        assert_eq!(rename_path(&a, "alpha.txt").unwrap(), None);

        let renamed = rename_path(&a, "gamma.txt").unwrap().unwrap();
        assert_eq!(renamed, root.join("gamma.txt"));
        assert!(!a.exists());
        assert_eq!(fs::read(&renamed).unwrap(), b"hello");

        let renamed_dir = rename_path(&folder, "new_dir").unwrap().unwrap();
        assert_eq!(renamed_dir, root.join("new_dir"));
        assert!(renamed_dir.is_dir());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn create_dir_and_file_entry_validate_names_and_guard_collisions() {
        let root = temp_dir("create-entry");
        assert!(validate_new_entry_name(&root, "").is_err());
        assert!(validate_new_entry_name(&root, "   ").is_err());
        assert!(validate_new_entry_name(&root, ".").is_err());
        assert!(validate_new_entry_name(&root, "..").is_err());
        assert!(validate_new_entry_name(&root, "a/b").is_err());
        assert!(validate_new_entry_name(&root.join("missing"), "ok").is_err());

        let folder = create_dir_entry(&root, "projects").unwrap();
        assert_eq!(folder, root.join("projects"));
        assert!(folder.is_dir());
        assert!(validate_new_entry_name(&root, "projects").is_err());

        let dot_folder = create_dir_entry(&root, "v1.0").unwrap();
        assert!(dot_folder.is_dir());

        let file = create_file_entry(&root, "notes.txt").unwrap();
        assert_eq!(file, root.join("notes.txt"));
        assert!(file.is_file());
        assert!(create_file_entry(&root, "notes.txt").is_err());

        let dotfile = create_file_entry(&root, ".gitignore").unwrap();
        assert!(dotfile.is_file());

        fs::remove_dir_all(root).unwrap();
    }
}
