//! High-performance `.tar.gz`, `.zip`, and `.7z` archive creation with lock-free
//! progress reporting, symlink dereferencing, optional AES-256 encryption, and
//! cooperative cancellation.
//!
//! - `.tar.gz`: POSIX.1-2001 ustar + PAX extended headers fed into a
//!   multi-threaded RFC 1952 gzip encoder (`zlib-rs` SIMD deflate per block).
//! - `.zip`: ZIP64-capable archive with UTF-8 paths, Unix permissions,
//!   extended timestamps, smart `Stored` bypass for already-compressed files,
//!   optional WinZip AE-2 (AES-256 + PBKDF2-HMAC-SHA1 + HMAC-SHA1-80) encryption,
//!   parallel multi-core deflate/encryption for small/medium files, and
//!   streaming I/O for large files.
//! - `.7z`: Pure-Rust multi-threaded LZMA2 archive with optional AES-256
//!   content and header encryption (`sevenz-rust2`).

use crate::file_ops::{MAX_WORKERS, OpOutcome, OpPhase, OpProgress, split_file_stem_ext};
use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use flate2::{Compression, write::DeflateEncoder, write::GzEncoder};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use serde::{Deserialize, Serialize};
use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{Archive, ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderMethod, NtTime, Password};
use sha1::Sha1;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::UNIX_EPOCH;
use zeroize::Zeroizing;

/// Uncompressed tar block size dispatched to each parallel gzip worker (512 KiB).
const GZIP_BLOCK_SIZE: usize = 512 * 1024;

/// I/O chunk size for reading files and reporting live byte progress (256 KiB).
const IO_CHUNK_SIZE: usize = 256 * 1024;

/// Files up to this size are read and deflated in parallel for `.zip` archives.
const ZIP_PARALLEL_MAX_FILE_SIZE: u64 = 4 * 1024 * 1024;

/// Reserve ZIP64 fields in streaming local headers above this uncompressed size
/// so deflate expansion can never overflow the 32-bit header slots.
const ZIP64_STREAM_THRESHOLD: u64 = (u32::MAX as u64) - (64 * 1024 * 1024);

const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_METHOD_AES: u16 = 99;
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_VERSION_MADE_BY_UNIX: u16 = (3 << 8) | 45;
const ZIP_AES_EXTRA_ID: u16 = 0x9901;
const ZIP_AES_VENDOR_AE2: u16 = 2;
const ZIP_AES_STRENGTH_256: u8 = 3;
const ZIP_AES_SALT_LEN: usize = 16;
const ZIP_AES_AUTH_LEN: usize = 10;
const ZIP_AES_PBKDF2_ROUNDS: u32 = 1000;

static TMP_ARCHIVE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    TarGz,
    Zip,
    #[serde(rename = "7z")]
    SevenZ,
}

impl ArchiveFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::TarGz => ".tar.gz",
            Self::Zip => ".zip",
            Self::SevenZ => ".7z",
        }
    }

    pub fn supports_encryption(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZ)
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if name.ends_with(".zip") {
            Some(Self::Zip)
        } else if name.ends_with(".7z") {
            Some(Self::SevenZ)
        } else {
            None
        }
    }

    /// Returns the archive's base name with its format extension stripped.
    pub fn folder_stem(self, path: &Path) -> String {
        let raw = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lower = raw.to_ascii_lowercase();
        let strip_len = match self {
            Self::TarGz if lower.ends_with(".tar.gz") => 7,
            Self::TarGz if lower.ends_with(".tgz") => 4,
            Self::Zip if lower.ends_with(".zip") => 4,
            Self::SevenZ if lower.ends_with(".7z") => 3,
            _ => 0,
        };
        let stem = raw[..raw.len().saturating_sub(strip_len)].trim();
        if stem.is_empty() || stem == "." || stem == ".." {
            "extracted".to_owned()
        } else {
            stem.to_owned()
        }
    }

    /// Appends the format's extension unless the user already typed it.
    pub fn normalize_filename(self, raw: &str) -> String {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        let has_ext = match self {
            Self::TarGz => lower.ends_with(".tar.gz") || lower.ends_with(".tgz"),
            Self::Zip => lower.ends_with(".zip"),
            Self::SevenZ => lower.ends_with(".7z"),
        };
        if has_ext {
            trimmed.to_owned()
        } else {
            format!("{trimmed}{}", self.extension())
        }
    }

    fn is_bare_extension(self, trimmed: &str) -> bool {
        let lower = trimmed.to_ascii_lowercase();
        match self {
            Self::TarGz => lower == ".tar.gz" || lower == ".tgz",
            Self::Zip => lower == ".zip",
            Self::SevenZ => lower == ".7z",
        }
    }
}

/// Validates a user-typed archive name inside `dest_dir`, applying extension
/// normalization and checking for invalid characters or existing collisions.
pub fn validate_archive_name(
    dest_dir: &Path,
    raw_name: &str,
    format: ArchiveFormat,
) -> Result<PathBuf, String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || format.is_bare_extension(trimmed) {
        return Err("Name cannot be empty.".into());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Invalid file name.".into());
    }
    if trimmed.contains(['/', '\0']) {
        return Err("Name cannot contain '/'.".into());
    }
    if !dest_dir.is_dir() {
        return Err("Destination folder unavailable.".into());
    }
    let final_name = format.normalize_filename(trimmed);
    let target = dest_dir.join(&final_name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(format!("\"{final_name}\" already exists."));
    }
    Ok(target)
}

/// Validates selected sources against `dest_dir` before opening the archive prompt.
pub fn inspect_archive(
    sources: &[PathBuf],
    dest_dir: &Path,
) -> Result<(Vec<PathBuf>, PathBuf), String> {
    let canon_dest = dest_dir
        .canonicalize()
        .map_err(|err| format!("Destination folder unavailable: {err}"))?;
    if !canon_dest.is_dir() {
        return Err("Destination is not a directory".into());
    }

    let mut valid_sources = Vec::with_capacity(sources.len());
    for src in sources {
        let Some(name) = src.file_name() else {
            continue;
        };
        let meta = match fs::metadata(src) {
            Ok(m) => m,
            Err(_) if fs::symlink_metadata(src).is_ok() => {
                return Err(format!(
                    "Cannot follow broken symlink \"{}\"",
                    name.to_string_lossy()
                ));
            }
            Err(_) => continue,
        };
        if meta.is_dir()
            && let Ok(canon_src) = src.canonicalize()
            && (canon_dest == canon_src || canon_dest.starts_with(&canon_src))
        {
            return Err(format!(
                "Cannot archive \"{}\" into itself",
                name.to_string_lossy()
            ));
        }
        valid_sources.push(src.clone());
    }

    if valid_sources.is_empty() {
        return Err("Selected files no longer exist".into());
    }
    Ok((valid_sources, canon_dest))
}

#[derive(Clone, Debug)]
struct ArchiveDir {
    archive_path: String,
    mode: u32,
    mtime: i64,
}

#[derive(Clone, Debug)]
struct ArchiveFile {
    src_path: PathBuf,
    archive_path: String,
    size: u64,
    mode: u32,
    mtime: i64,
}

struct ScannedEntries {
    dirs: Vec<ArchiveDir>,
    files: Vec<ArchiveFile>,
}

struct TempFileGuard {
    path: PathBuf,
    keep: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }

    fn commit(&mut self, dest_path: &Path) -> io::Result<()> {
        if fs::symlink_metadata(dest_path).is_ok() {
            let name = dest_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("\"{name}\" already exists"),
            ));
        }
        match fs::hard_link(&self.path, dest_path) {
            Ok(()) => {
                let _ = fs::remove_file(&self.path);
                self.keep = true;
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
            Err(_) => {
                // Fallback for filesystems without hard links (e.g. FAT32/exFAT).
                if fs::symlink_metadata(dest_path).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Destination already exists",
                    ));
                }
                fs::rename(&self.path, dest_path)?;
                self.keep = true;
                Ok(())
            }
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn cpu_worker_count() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(2, MAX_WORKERS)
}

fn metadata_mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).ok(),
            Err(err) => i64::try_from(err.duration().as_secs()).ok().map(|s| -s),
        })
        .unwrap_or(0)
}

/// Allocates a unique top-level archive entry name, deduplicating collisions
/// from multi-folder selections (`name (copy).ext`, `name (copy 2).ext`, ...).
fn unique_root_name(name: &str, is_dir: bool, claimed: &mut HashSet<String>) -> String {
    if claimed.insert(name.to_owned()) {
        return name.to_owned();
    }
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        split_file_stem_ext(name)
    };
    for n in 1u64.. {
        let candidate = if n == 1 {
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
        if claimed.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

fn scan_archive_sources(
    sources: &[PathBuf],
    exclude_dev_ino: Option<(u64, u64)>,
    progress: &Arc<OpProgress>,
    outcome: &mut OpOutcome,
) -> ScannedEntries {
    progress.set_phase(OpPhase::Scanning);

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut claimed_roots: HashSet<String> = HashSet::with_capacity(sources.len());
    let mut total_bytes = 0u64;
    let mut total_items = 0u64;

    for src in sources {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            return ScannedEntries { dirs, files };
        }
        let Some(raw_name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let meta = match fs::metadata(src) {
            Ok(m) => m,
            Err(err) => {
                outcome.record_err(format!("{}: {err}", src.display()));
                continue;
            }
        };

        if meta.is_dir() {
            let root_name = unique_root_name(&raw_name, true, &mut claimed_roots);
            let mut ancestors = HashSet::new();
            scan_dir_dfs(
                src,
                &root_name,
                &meta,
                exclude_dev_ino,
                &mut ancestors,
                &mut dirs,
                &mut files,
                &mut total_bytes,
                &mut total_items,
                progress,
                outcome,
            );
        } else if meta.is_file() {
            if exclude_dev_ino == Some((meta.dev(), meta.ino())) {
                continue;
            }
            let root_name = unique_root_name(&raw_name, false, &mut claimed_roots);
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);
            total_items += 1;
            files.push(ArchiveFile {
                src_path: src.clone(),
                archive_path: root_name,
                size,
                mode: meta.permissions().mode(),
                mtime: metadata_mtime_secs(&meta),
            });
            progress.set_totals(total_bytes, total_items);
        }
    }

    progress.set_totals(total_bytes, total_items);
    ScannedEntries { dirs, files }
}

#[allow(clippy::too_many_arguments)]
fn scan_dir_dfs(
    src_dir: &Path,
    archive_dir: &str,
    dir_meta: &fs::Metadata,
    exclude_dev_ino: Option<(u64, u64)>,
    ancestors: &mut HashSet<(u64, u64)>,
    dirs: &mut Vec<ArchiveDir>,
    files: &mut Vec<ArchiveFile>,
    total_bytes: &mut u64,
    total_items: &mut u64,
    progress: &Arc<OpProgress>,
    outcome: &mut OpOutcome,
) {
    if progress.is_cancelled() {
        outcome.cancelled = true;
        return;
    }

    let dev_ino = (dir_meta.dev(), dir_meta.ino());
    if !ancestors.insert(dev_ino) {
        // Symlink loop pointing to an active ancestor directory: skip safely.
        return;
    }

    dirs.push(ArchiveDir {
        archive_path: archive_dir.to_owned(),
        mode: dir_meta.permissions().mode(),
        mtime: metadata_mtime_secs(dir_meta),
    });
    *total_items += 1;
    if *total_items & 63 == 0 {
        progress.set_totals(*total_bytes, *total_items);
    }

    let read_dir = match fs::read_dir(src_dir) {
        Ok(rd) => rd,
        Err(err) => {
            outcome.record_err(format!("{}: {err}", src_dir.display()));
            ancestors.remove(&dev_ino);
            return;
        }
    };

    let mut children: Vec<(String, PathBuf)> = Vec::new();
    for entry in read_dir {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            ancestors.remove(&dev_ino);
            return;
        }
        match entry {
            Ok(e) => {
                let path = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                children.push((name, path));
            }
            Err(err) => outcome.record_err(err.to_string()),
        }
    }
    children.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    for (name, child_path) in children {
        if progress.is_cancelled() {
            outcome.cancelled = true;
            break;
        }
        let meta = match fs::metadata(&child_path) {
            Ok(m) => m,
            Err(err) => {
                outcome.record_err(format!("{}: {err}", child_path.display()));
                continue;
            }
        };
        if exclude_dev_ino == Some((meta.dev(), meta.ino())) {
            continue;
        }
        let child_archive = format!("{archive_dir}/{name}");
        if meta.is_dir() {
            scan_dir_dfs(
                &child_path,
                &child_archive,
                &meta,
                exclude_dev_ino,
                ancestors,
                dirs,
                files,
                total_bytes,
                total_items,
                progress,
                outcome,
            );
        } else if meta.is_file() {
            let size = meta.len();
            *total_bytes = total_bytes.saturating_add(size);
            *total_items += 1;
            files.push(ArchiveFile {
                src_path: child_path,
                archive_path: child_archive,
                size,
                mode: meta.permissions().mode(),
                mtime: metadata_mtime_secs(&meta),
            });
            if *total_items & 63 == 0 {
                progress.set_totals(*total_bytes, *total_items);
            }
        }
    }

    ancestors.remove(&dev_ino);
}

fn create_temp_archive_file(dest_path: &Path, mode: u32) -> io::Result<(File, TempFileGuard)> {
    let parent = dest_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Archive path has no parent"))?;
    let base = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    let seq = TMP_ARCHIVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{base}.tmp.{}-{seq}", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp_path)?;
    Ok((file, TempFileGuard::new(tmp_path)))
}

/// Executes an archive creation operation into `dest_path` using an atomic
/// temporary file and lock-free byte/item progress reporting.
pub fn execute_archive(
    format: ArchiveFormat,
    sources: &[PathBuf],
    dest_path: &Path,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    if progress.is_cancelled() {
        outcome.cancelled = true;
        return outcome;
    }

    if let Some(pw) = password {
        if !format.supports_encryption() {
            outcome.record_err(format!("Encryption is not supported for {}", format.extension()));
            return outcome;
        }
        if pw.is_empty() {
            outcome.record_err("Archive password cannot be empty".into());
            return outcome;
        }
    }

    if fs::symlink_metadata(dest_path).is_ok() {
        let name = dest_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        outcome.record_err(format!("\"{name}\" already exists"));
        return outcome;
    }

    let (file, mut guard) = match create_temp_archive_file(dest_path, 0o644) {
        Ok(pair) => pair,
        Err(err) => {
            outcome.record_err(format!("Could not create archive: {err}"));
            return outcome;
        }
    };

    let exclude_dev_ino = file.metadata().ok().map(|m| (m.dev(), m.ino()));
    let scanned = scan_archive_sources(sources, exclude_dev_ino, progress, &mut outcome);
    if outcome.cancelled || progress.is_cancelled() {
        outcome.cancelled = true;
        return outcome;
    }
    if scanned.dirs.is_empty() && scanned.files.is_empty() {
        if outcome.error_count == 0 {
            outcome.record_err("Nothing to archive".into());
        }
        return outcome;
    }

    progress.set_phase(OpPhase::Executing);

    let write_result = match format {
        ArchiveFormat::TarGz => write_tar_gz_parallel(file, &scanned, progress),
        ArchiveFormat::Zip => write_zip_parallel(file, &scanned, password, progress),
        ArchiveFormat::SevenZ => write_sevenz(file, &scanned, password, progress),
    };

    if let Err(err) = write_result {
        if progress.is_cancelled() || err.kind() == io::ErrorKind::Interrupted {
            outcome.cancelled = true;
            return outcome;
        }
        outcome.record_err(err.to_string());
        return outcome;
    }

    if progress.is_cancelled() {
        outcome.cancelled = true;
        return outcome;
    }

    if outcome.error_count == 0 {
        if let Err(err) = guard.commit(dest_path) {
            outcome.record_err(format!("Could not finalize archive: {err}"));
        } else {
            outcome.completed = sources.len();
        }
    }

    outcome
}

// ---------------------------------------------------------------------------
// Parallel `.tar.gz` (POSIX ustar + PAX extended headers + multi-member gzip)
// ---------------------------------------------------------------------------

struct BlockDispatcher {
    tx: Option<mpsc::SyncSender<(u64, Vec<u8>)>>,
    abort: Arc<AtomicBool>,
    progress: Arc<OpProgress>,
    buf: Vec<u8>,
    seq: u64,
}

impl BlockDispatcher {
    fn new(
        tx: mpsc::SyncSender<(u64, Vec<u8>)>,
        abort: Arc<AtomicBool>,
        progress: Arc<OpProgress>,
    ) -> Self {
        Self {
            tx: Some(tx),
            abort,
            progress,
            buf: Vec::with_capacity(GZIP_BLOCK_SIZE),
            seq: 0,
        }
    }

    fn dispatch_block(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if self.progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if self.abort.load(Ordering::Acquire) {
            return Err(io::Error::other("gzip writer aborted"));
        }
        let block = std::mem::replace(&mut self.buf, Vec::with_capacity(GZIP_BLOCK_SIZE));
        let seq = self.seq;
        self.seq += 1;
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::other("dispatcher closed"));
        };
        tx.send((seq, block))
            .map_err(|_| io::Error::other("gzip worker channel closed"))
    }

    fn finish(mut self) -> io::Result<()> {
        self.dispatch_block()?;
        self.tx.take();
        Ok(())
    }
}

impl Write for BlockDispatcher {
    fn write(&mut self, mut src: &[u8]) -> io::Result<usize> {
        let total = src.len();
        while !src.is_empty() {
            if self.progress.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let space = GZIP_BLOCK_SIZE - self.buf.len();
            let take = space.min(src.len());
            self.buf.extend_from_slice(&src[..take]);
            src = &src[take..];
            if self.buf.len() >= GZIP_BLOCK_SIZE {
                self.dispatch_block()?;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.dispatch_block()
    }
}

fn write_tar_gz_parallel(
    file: File,
    scanned: &ScannedEntries,
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let workers = cpu_worker_count();
    let abort = Arc::new(AtomicBool::new(false));
    let (work_tx, work_rx) = mpsc::sync_channel::<(u64, Vec<u8>)>(workers * 2);
    let (res_tx, res_rx) = mpsc::sync_channel::<io::Result<(u64, Vec<u8>)>>(workers * 2);
    let shared_work_rx = Arc::new(Mutex::new(work_rx));

    let writer_err: Mutex<Option<io::Error>> = Mutex::new(None);
    let producer_res: io::Result<()> = std::thread::scope(|scope| {
        // Ordered output writer thread.
        let abort_w = abort.clone();
        let prog_w = progress.clone();
        let err_slot = &writer_err;
        scope.spawn(move || {
            let mut out = BufWriter::with_capacity(IO_CHUNK_SIZE, file);
            let mut pending: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            let mut next_seq = 0u64;

            while let Ok(item) = res_rx.recv() {
                if prog_w.is_cancelled() || abort_w.load(Ordering::Acquire) {
                    break;
                }
                let (seq, compressed) = match item {
                    Ok(pair) => pair,
                    Err(err) => {
                        abort_w.store(true, Ordering::Release);
                        if let Ok(mut g) = err_slot.lock()
                            && g.is_none()
                        {
                            *g = Some(err);
                        }
                        break;
                    }
                };
                pending.insert(seq, compressed);
                while let Some(chunk) = pending.remove(&next_seq) {
                    if let Err(err) = out.write_all(&chunk) {
                        abort_w.store(true, Ordering::Release);
                        if let Ok(mut g) = err_slot.lock()
                            && g.is_none()
                        {
                            *g = Some(err);
                        }
                        return;
                    }
                    next_seq += 1;
                }
            }

            if !prog_w.is_cancelled()
                && !abort_w.load(Ordering::Acquire)
                && let Err(err) = out.flush()
            {
                abort_w.store(true, Ordering::Release);
                if let Ok(mut g) = err_slot.lock()
                    && g.is_none()
                {
                    *g = Some(err);
                }
            }
        });

        // Parallel gzip compression workers (each block becomes a valid RFC 1952 gzip member).
        for _ in 0..workers {
            let rx = shared_work_rx.clone();
            let tx = res_tx.clone();
            let abort_c = abort.clone();
            let prog_c = progress.clone();
            scope.spawn(move || {
                loop {
                    if prog_c.is_cancelled() || abort_c.load(Ordering::Acquire) {
                        break;
                    }
                    let next = {
                        let Ok(guard) = rx.lock() else { break };
                        guard.recv()
                    };
                    let Ok((seq, block)) = next else {
                        break;
                    };
                    if prog_c.is_cancelled() || abort_c.load(Ordering::Acquire) {
                        break;
                    }
                    let mut encoder =
                        GzEncoder::new(Vec::with_capacity(block.len() / 2 + 64), Compression::fast());
                    let encoded = encoder
                        .write_all(&block)
                        .and_then(|()| encoder.finish())
                        .map(|bytes| (seq, bytes));
                    if tx.send(encoded).is_err() {
                        abort_c.store(true, Ordering::Release);
                        break;
                    }
                }
            });
        }
        // Drop the extra sender clones held on the main thread so `res_rx` closes once all
        // workers finish and `work_rx` drops if all workers abort early.
        drop(res_tx);
        drop(shared_work_rx);

        // Main thread produces the POSIX tar stream directly into the parallel block dispatcher.
        let mut dispatcher = BlockDispatcher::new(work_tx, abort.clone(), progress.clone());
        let res = write_tar_stream(&mut dispatcher, scanned, progress);
        match res {
            Ok(()) => dispatcher.finish(),
            Err(err) => {
                abort.store(true, Ordering::Release);
                drop(dispatcher);
                Err(err)
            }
        }
    });

    if progress.is_cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if let Some(err) = writer_err.into_inner().ok().flatten() {
        return Err(err);
    }
    producer_res
}

fn write_tar_stream<W: Write>(
    out: &mut W,
    scanned: &ScannedEntries,
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let mut read_buf = vec![0u8; IO_CHUNK_SIZE];

    for dir in &scanned.dirs {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let dir_path = if dir.archive_path.ends_with('/') {
            dir.archive_path.clone()
        } else {
            format!("{}/", dir.archive_path)
        };
        write_tar_entry_header(out, &dir_path, dir.mode, 0, dir.mtime, b'5')?;
        progress.add_done_items(1);
    }

    for entry in &scanned.files {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut src = File::open(&entry.src_path).map_err(|err| {
            io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
        })?;
        let actual_size = src
            .metadata()
            .map(|m| m.len())
            .unwrap_or(entry.size);

        write_tar_entry_header(
            out,
            &entry.archive_path,
            entry.mode,
            actual_size,
            entry.mtime,
            b'0',
        )?;

        let mut remaining = actual_size;
        while remaining > 0 {
            if progress.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let want = (remaining as usize).min(read_buf.len());
            let n = src.read(&mut read_buf[..want]).map_err(|err| {
                io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
            })?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{}: file shrank while archiving", entry.src_path.display()),
                ));
            }
            out.write_all(&read_buf[..n])?;
            remaining -= n as u64;
            progress.add_done_bytes(n as u64);
        }

        let rem = (actual_size % 512) as usize;
        if rem != 0 {
            let pad = [0u8; 512];
            out.write_all(&pad[..512 - rem])?;
        }
        progress.add_done_items(1);
    }

    // Two 512-byte zero blocks mark end-of-archive.
    out.write_all(&[0u8; 1024])?;
    Ok(())
}

fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let rest_len = 1 + key.len() + 1 + value.len() + 1; // " key=value\n"
    let mut total = rest_len + 1;
    loop {
        let digits = decimal_digits(total);
        if digits + rest_len == total {
            break;
        }
        total = digits + rest_len;
    }
    let mut rec = Vec::with_capacity(total);
    let _ = writeln!(&mut rec, "{total} {key}={value}");
    debug_assert_eq!(rec.len(), total);
    rec
}

fn decimal_digits(mut n: usize) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

fn ascii_safe_truncated(path: &str, max_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len().min(max_len));
    for b in path.bytes() {
        if out.len() >= max_len {
            break;
        }
        out.push(if b.is_ascii() && b != 0 { b } else { b'_' });
    }
    out
}

fn write_octal(dst: &mut [u8], val: u64) {
    let digits = dst.len() - 1;
    let mut v = val;
    for i in (0..digits).rev() {
        dst[i] = b'0' + (v & 7) as u8;
        v >>= 3;
    }
    dst[digits] = 0;
}

fn build_ustar_header(
    name_bytes: &[u8],
    mode: u32,
    size: u64,
    mtime: u64,
    typeflag: u8,
) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    let n = name_bytes.len().min(100);
    hdr[..n].copy_from_slice(&name_bytes[..n]);
    write_octal(&mut hdr[100..108], u64::from(mode & 0o7777));
    write_octal(&mut hdr[108..116], 0); // uid
    write_octal(&mut hdr[116..124], 0); // gid
    write_octal(&mut hdr[124..136], size.min(0o77_777_777_777));
    write_octal(&mut hdr[136..148], mtime.min(0o77_777_777_777));
    hdr[148..156].fill(b' ');
    hdr[156] = typeflag;
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");

    let chksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let mut chk_buf = [0u8; 8];
    write_octal(&mut chk_buf[..7], u64::from(chksum));
    chk_buf[7] = b' ';
    hdr[148..156].copy_from_slice(&chk_buf);
    hdr
}

fn write_tar_entry_header<W: Write>(
    out: &mut W,
    path: &str,
    mode: u32,
    size: u64,
    mtime: i64,
    typeflag: u8,
) -> io::Result<()> {
    let needs_pax_path = path.len() > 100 || !path.is_ascii();
    let needs_pax_size = size > 0o77_777_777_777;
    let needs_pax_mtime = !(0..=0o77_777_777_777).contains(&mtime);

    if needs_pax_path || needs_pax_size || needs_pax_mtime {
        let mut pax = Vec::new();
        if needs_pax_path {
            pax.extend_from_slice(&pax_record("path", path));
        }
        if needs_pax_size {
            pax.extend_from_slice(&pax_record("size", &size.to_string()));
        }
        if needs_pax_mtime {
            pax.extend_from_slice(&pax_record("mtime", &mtime.to_string()));
        }
        let mut pax_name = b"PaxHeaders.0/".to_vec();
        pax_name.extend_from_slice(&ascii_safe_truncated(path, 86));
        let pax_hdr = build_ustar_header(&pax_name, 0o644, pax.len() as u64, 0, b'x');
        out.write_all(&pax_hdr)?;
        out.write_all(&pax)?;
        let rem = pax.len() % 512;
        if rem != 0 {
            let pad = [0u8; 512];
            out.write_all(&pad[..512 - rem])?;
        }
    }

    let fallback_name = if needs_pax_path {
        ascii_safe_truncated(path, 100)
    } else {
        path.as_bytes().to_vec()
    };
    let ustar_size = if needs_pax_size { 0 } else { size };
    let ustar_mtime = if needs_pax_mtime { 0 } else { mtime as u64 };
    let hdr = build_ustar_header(&fallback_name, mode, ustar_size, ustar_mtime, typeflag);
    out.write_all(&hdr)
}

// ---------------------------------------------------------------------------
// Parallel ZIP64 Writer (SIMD zlib-rs + crc32fast + smart Stored bypass)
// ---------------------------------------------------------------------------

struct CentralDirEntry {
    name: String,
    method: u16,
    aes_actual_method: Option<u16>,
    dos_time: u16,
    dos_date: u16,
    mtime: i64,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    external_attrs: u32,
}

struct PreparedZipEntry {
    name: String,
    method: u16,
    aes_actual_method: Option<u16>,
    mode: u32,
    mtime: i64,
    crc32: u32,
    uncompressed_size: u64,
    data: Vec<u8>,
}

/// Streaming WinZip AE-2 (AES-256 + little-endian 128-bit CTR + PBKDF2-HMAC-SHA1
/// + HMAC-SHA1-80) writer.
struct WinZipAesWriter<W: Write> {
    inner: W,
    cipher: Aes256,
    hmac: Hmac<Sha1>,
    counter: u128,
    keystream: Zeroizing<[u8; 16]>,
    keystream_pos: usize,
}

impl<W: Write> WinZipAesWriter<W> {
    fn new(mut inner: W, password: &str) -> io::Result<Self> {
        let mut salt = [0u8; ZIP_AES_SALT_LEN];
        getrandom::fill(&mut salt).map_err(|err| {
            io::Error::other(format!("Could not generate encryption salt: {err}"))
        })?;

        let mut derived = Zeroizing::new([0u8; 66]);
        pbkdf2_hmac::<Sha1>(
            password.as_bytes(),
            &salt,
            ZIP_AES_PBKDF2_ROUNDS,
            &mut *derived,
        );

        let cipher = Aes256::new_from_slice(&derived[0..32])
            .map_err(|_| io::Error::other("Invalid AES-256 key length"))?;
        let hmac = <Hmac<Sha1> as Mac>::new_from_slice(&derived[32..64])
            .map_err(|_| io::Error::other("Invalid HMAC key length"))?;
        let pw_verify = [derived[64], derived[65]];

        inner.write_all(&salt)?;
        inner.write_all(&pw_verify)?;

        Ok(Self {
            inner,
            cipher,
            hmac,
            counter: 1,
            keystream: Zeroizing::new([0u8; 16]),
            keystream_pos: 16,
        })
    }

    fn refill_keystream(&mut self) {
        let mut block = aes::Block::from(self.counter.to_le_bytes());
        self.cipher.encrypt_block(&mut block);
        self.keystream.copy_from_slice(&block);
        self.counter = self.counter.wrapping_add(1);
        self.keystream_pos = 0;
    }

    fn finish(mut self) -> io::Result<W> {
        let tag = self.hmac.finalize().into_bytes();
        self.inner.write_all(&tag[..ZIP_AES_AUTH_LEN])?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for WinZipAesWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut out = [0u8; 4096];
        let mut offset = 0;
        while offset < buf.len() {
            let chunk_len = (buf.len() - offset).min(out.len());
            for (dst, &src) in out[..chunk_len]
                .iter_mut()
                .zip(&buf[offset..offset + chunk_len])
            {
                if self.keystream_pos >= 16 {
                    self.refill_keystream();
                }
                *dst = src ^ self.keystream[self.keystream_pos];
                self.keystream_pos += 1;
            }
            self.hmac.update(&out[..chunk_len]);
            self.inner.write_all(&out[..chunk_len])?;
            offset += chunk_len;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn push_aes_extra(buf: &mut Vec<u8>, actual_method: u16) {
    buf.extend_from_slice(&ZIP_AES_EXTRA_ID.to_le_bytes());
    buf.extend_from_slice(&7u16.to_le_bytes());
    buf.extend_from_slice(&ZIP_AES_VENDOR_AE2.to_le_bytes());
    buf.extend_from_slice(b"AE");
    buf.push(ZIP_AES_STRENGTH_256);
    buf.extend_from_slice(&actual_method.to_le_bytes());
}

fn is_precompressed_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "webp"
            | "avif"
            | "gif"
            | "heic"
            | "heif"
            | "mp4"
            | "m4v"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "mp3"
            | "m4a"
            | "aac"
            | "ogg"
            | "opus"
            | "flac"
            | "zip"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "zst"
            | "7z"
            | "rar"
            | "br"
            | "lz4"
            | "woff2"
            | "apk"
            | "jar"
            | "docx"
            | "xlsx"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "deb"
            | "rpm"
            | "appimage"
    )
}

/// Converts Unix timestamp seconds to MS-DOS `(time, date)` fields.
fn unix_to_dos_datetime(unix_secs: i64) -> (u16, u16) {
    // Howard Hinnant civil-from-days conversion (UTC).
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400) as u32;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = y + i64::from(m <= 2);

    if year < 1980 {
        return (0, (1 << 5) | 1); // 1980-01-01 00:00:00
    }
    let clamped_year = (year - 1980).min(127) as u16;
    let hour = (secs_of_day / 3600) as u16;
    let minute = ((secs_of_day % 3600) / 60) as u16;
    let second = ((secs_of_day % 60) / 2) as u16;
    let dos_time = (hour << 11) | (minute << 5) | second;
    let dos_date = (clamped_year << 9) | ((m as u16) << 5) | (d as u16);
    (dos_time, dos_date)
}

fn push_ext_timestamp_extra(buf: &mut Vec<u8>, mtime: i64) {
    if let Ok(ts) = i32::try_from(mtime) {
        buf.extend_from_slice(&0x5455u16.to_le_bytes()); // Info-ZIP Extended Timestamp
        buf.extend_from_slice(&5u16.to_le_bytes()); // 1 flag byte + 4-byte mtime
        buf.push(0x01); // mtime present
        buf.extend_from_slice(&ts.to_le_bytes());
    }
}

#[allow(clippy::too_many_arguments)]
fn write_local_file_header<W: Write>(
    out: &mut W,
    name: &str,
    method: u16,
    aes_actual_method: Option<u16>,
    dos_time: u16,
    dos_date: u16,
    mtime: i64,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    force_zip64: bool,
) -> io::Result<u64> {
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Archive path too long for ZIP"))?;
    let use_zip64 = force_zip64 || comp_size >= u64::from(u32::MAX) || uncomp_size >= u64::from(u32::MAX);

    let mut extra = Vec::with_capacity(44);
    if use_zip64 {
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&uncomp_size.to_le_bytes());
        extra.extend_from_slice(&comp_size.to_le_bytes());
    }
    push_ext_timestamp_extra(&mut extra, mtime);
    if let Some(actual) = aes_actual_method {
        push_aes_extra(&mut extra, actual);
    }

    let version_needed: u16 = if aes_actual_method.is_some() {
        51
    } else if use_zip64 {
        45
    } else {
        20
    };
    let flags = if aes_actual_method.is_some() {
        ZIP_FLAG_UTF8 | ZIP_FLAG_ENCRYPTED
    } else {
        ZIP_FLAG_UTF8
    };
    let header_method = if aes_actual_method.is_some() {
        ZIP_METHOD_AES
    } else {
        method
    };
    let header_crc32 = if aes_actual_method.is_some() { 0 } else { crc32 };
    let comp_u32 = if use_zip64 { u32::MAX } else { comp_size as u32 };
    let uncomp_u32 = if use_zip64 { u32::MAX } else { uncomp_size as u32 };

    let mut hdr = [0u8; 30];
    hdr[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
    hdr[4..6].copy_from_slice(&version_needed.to_le_bytes());
    hdr[6..8].copy_from_slice(&flags.to_le_bytes());
    hdr[8..10].copy_from_slice(&header_method.to_le_bytes());
    hdr[10..12].copy_from_slice(&dos_time.to_le_bytes());
    hdr[12..14].copy_from_slice(&dos_date.to_le_bytes());
    hdr[14..18].copy_from_slice(&header_crc32.to_le_bytes());
    hdr[18..22].copy_from_slice(&comp_u32.to_le_bytes());
    hdr[22..26].copy_from_slice(&uncomp_u32.to_le_bytes());
    hdr[26..28].copy_from_slice(&name_len.to_le_bytes());
    hdr[28..30].copy_from_slice(&(extra.len() as u16).to_le_bytes());

    out.write_all(&hdr)?;
    out.write_all(name_bytes)?;
    out.write_all(&extra)?;
    Ok(30 + name_bytes.len() as u64 + extra.len() as u64)
}

fn prepare_small_zip_entry(
    entry: &ArchiveFile,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<PreparedZipEntry> {
    let mut src = File::open(&entry.src_path).map_err(|err| {
        io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
    })?;
    let mut raw = Vec::with_capacity(entry.size.min(ZIP_PARALLEL_MAX_FILE_SIZE) as usize);
    let mut chunk = [0u8; IO_CHUNK_SIZE];
    let mut hasher = crc32fast::Hasher::new();

    loop {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = src.read(&mut chunk).map_err(|err| {
            io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
        raw.extend_from_slice(&chunk[..n]);
        progress.add_done_bytes(n as u64);
    }

    let uncompressed_size = raw.len() as u64;
    let crc32 = hasher.finalize();

    let (actual_method, payload) = if uncompressed_size == 0 || is_precompressed_extension(&entry.src_path) {
        (ZIP_METHOD_STORED, raw)
    } else {
        let mut encoder = DeflateEncoder::new(Vec::with_capacity(raw.len() / 2), Compression::fast());
        encoder.write_all(&raw)?;
        let deflated = encoder.finish()?;
        if deflated.len() < raw.len() {
            (ZIP_METHOD_DEFLATE, deflated)
        } else {
            (ZIP_METHOD_STORED, raw)
        }
    };

    if let Some(pw) = password {
        let mut enc_buf = Vec::with_capacity(payload.len() + ZIP_AES_SALT_LEN + 2 + ZIP_AES_AUTH_LEN);
        let mut aes = WinZipAesWriter::new(&mut enc_buf, pw)?;
        aes.write_all(&payload)?;
        aes.finish()?;
        Ok(PreparedZipEntry {
            name: entry.archive_path.clone(),
            method: ZIP_METHOD_AES,
            aes_actual_method: Some(actual_method),
            mode: entry.mode,
            mtime: entry.mtime,
            crc32: 0,
            uncompressed_size,
            data: enc_buf,
        })
    } else {
        Ok(PreparedZipEntry {
            name: entry.archive_path.clone(),
            method: actual_method,
            aes_actual_method: None,
            mode: entry.mode,
            mtime: entry.mtime,
            crc32,
            uncompressed_size,
            data: payload,
        })
    }
}

fn write_zip_parallel(
    file: File,
    scanned: &ScannedEntries,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(IO_CHUNK_SIZE, file);
    let mut offset = 0u64;
    let mut cd_entries: Vec<CentralDirEntry> =
        Vec::with_capacity(scanned.dirs.len() + scanned.files.len());

    // 1. Write directory entries up front.
    for dir in &scanned.dirs {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let name = if dir.archive_path.ends_with('/') {
            dir.archive_path.clone()
        } else {
            format!("{}/", dir.archive_path)
        };
        let (dos_time, dos_date) = unix_to_dos_datetime(dir.mtime);
        let local_offset = offset;
        let written = write_local_file_header(
            &mut out,
            &name,
            ZIP_METHOD_STORED,
            None,
            dos_time,
            dos_date,
            dir.mtime,
            0,
            0,
            0,
            false,
        )?;
        offset += written;
        cd_entries.push(CentralDirEntry {
            name,
            method: ZIP_METHOD_STORED,
            aes_actual_method: None,
            dos_time,
            dos_date,
            mtime: dir.mtime,
            crc32: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            local_header_offset: local_offset,
            external_attrs: (((dir.mode & 0o7777) | 0o040_000) << 16) | 0x10,
        });
        progress.add_done_items(1);
    }

    let (small_files, large_files): (Vec<&ArchiveFile>, Vec<&ArchiveFile>) = scanned
        .files
        .iter()
        .partition(|f| f.size <= ZIP_PARALLEL_MAX_FILE_SIZE);

    // 2. Compress (and optionally encrypt) small/medium files across CPU workers.
    if !small_files.is_empty() {
        let workers = cpu_worker_count().min(small_files.len());
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let abort = Arc::new(AtomicBool::new(false));
        let (res_tx, res_rx) = mpsc::sync_channel::<io::Result<PreparedZipEntry>>(workers * 2);

        let parallel_res: io::Result<()> = std::thread::scope(|scope| {
            for _ in 0..workers {
                let files_ref = &small_files;
                let idx_ref = &next_idx;
                let tx = res_tx.clone();
                let abort_c = abort.clone();
                let prog_c = progress.clone();
                scope.spawn(move || {
                    loop {
                        if prog_c.is_cancelled() || abort_c.load(Ordering::Acquire) {
                            break;
                        }
                        let idx = idx_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(&entry) = files_ref.get(idx) else {
                            break;
                        };
                        let prepared = prepare_small_zip_entry(entry, password, &prog_c);
                        let failed = prepared.is_err();
                        if tx.send(prepared).is_err() || failed {
                            abort_c.store(true, Ordering::Release);
                            break;
                        }
                    }
                });
            }
            drop(res_tx);

            while let Ok(item) = res_rx.recv() {
                if progress.is_cancelled() {
                    abort.store(true, Ordering::Release);
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let entry = match item {
                    Ok(e) => e,
                    Err(err) => {
                        abort.store(true, Ordering::Release);
                        return Err(err);
                    }
                };
                let (dos_time, dos_date) = unix_to_dos_datetime(entry.mtime);
                let local_offset = offset;
                let comp_size = entry.data.len() as u64;
                let hdr_len = write_local_file_header(
                    &mut out,
                    &entry.name,
                    entry.method,
                    entry.aes_actual_method,
                    dos_time,
                    dos_date,
                    entry.mtime,
                    entry.crc32,
                    comp_size,
                    entry.uncompressed_size,
                    false,
                )?;
                out.write_all(&entry.data)?;
                offset += hdr_len + comp_size;
                cd_entries.push(CentralDirEntry {
                    name: entry.name,
                    method: entry.method,
                    aes_actual_method: entry.aes_actual_method,
                    dos_time,
                    dos_date,
                    mtime: entry.mtime,
                    crc32: entry.crc32,
                    compressed_size: comp_size,
                    uncompressed_size: entry.uncompressed_size,
                    local_header_offset: local_offset,
                    external_attrs: ((entry.mode & 0o7777) | 0o100_000) << 16,
                });
                progress.add_done_items(1);
            }
            Ok(())
        });
        parallel_res?;
    }

    // 3. Stream large files directly with constant memory and live byte progress.
    if !large_files.is_empty() {
        let mut read_buf = vec![0u8; IO_CHUNK_SIZE];
        for entry in large_files {
            if progress.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            let mut src = File::open(&entry.src_path).map_err(|err| {
                io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
            })?;
            let actual_hint = src.metadata().map(|m| m.len()).unwrap_or(entry.size);
            let use_stored = is_precompressed_extension(&entry.src_path);
            let actual_method = if use_stored {
                ZIP_METHOD_STORED
            } else {
                ZIP_METHOD_DEFLATE
            };
            let aes_actual_method = password.map(|_| actual_method);
            let header_method = if aes_actual_method.is_some() {
                ZIP_METHOD_AES
            } else {
                actual_method
            };
            let force_zip64 = actual_hint >= ZIP64_STREAM_THRESHOLD;
            let (dos_time, dos_date) = unix_to_dos_datetime(entry.mtime);
            let local_offset = offset;
            let hdr_len = write_local_file_header(
                &mut out,
                &entry.archive_path,
                header_method,
                aes_actual_method,
                dos_time,
                dos_date,
                entry.mtime,
                0,
                0,
                0,
                force_zip64,
            )?;
            let data_start = local_offset + hdr_len;

            let mut hasher = crc32fast::Hasher::new();
            let mut uncomp_size = 0u64;

            if let Some(pw) = password {
                if use_stored {
                    let mut aes = WinZipAesWriter::new(&mut out, pw)?;
                    loop {
                        if progress.is_cancelled() {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                        }
                        let n = src.read(&mut read_buf).map_err(|err| {
                            io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
                        })?;
                        if n == 0 {
                            break;
                        }
                        aes.write_all(&read_buf[..n])?;
                        uncomp_size += n as u64;
                        progress.add_done_bytes(n as u64);
                    }
                    aes.finish()?;
                } else {
                    let aes = WinZipAesWriter::new(&mut out, pw)?;
                    let mut encoder = DeflateEncoder::new(aes, Compression::fast());
                    loop {
                        if progress.is_cancelled() {
                            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                        }
                        let n = src.read(&mut read_buf).map_err(|err| {
                            io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
                        })?;
                        if n == 0 {
                            break;
                        }
                        encoder.write_all(&read_buf[..n])?;
                        uncomp_size += n as u64;
                        progress.add_done_bytes(n as u64);
                    }
                    let aes = encoder.finish()?;
                    aes.finish()?;
                }
            } else if use_stored {
                loop {
                    if progress.is_cancelled() {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                    }
                    let n = src.read(&mut read_buf).map_err(|err| {
                        io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
                    })?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&read_buf[..n]);
                    out.write_all(&read_buf[..n])?;
                    uncomp_size += n as u64;
                    progress.add_done_bytes(n as u64);
                }
            } else {
                let mut encoder = DeflateEncoder::new(&mut out, Compression::fast());
                loop {
                    if progress.is_cancelled() {
                        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                    }
                    let n = src.read(&mut read_buf).map_err(|err| {
                        io::Error::new(err.kind(), format!("{}: {err}", entry.src_path.display()))
                    })?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&read_buf[..n]);
                    encoder.write_all(&read_buf[..n])?;
                    uncomp_size += n as u64;
                    progress.add_done_bytes(n as u64);
                }
                encoder.finish()?;
            }

            out.flush()?;
            let end_pos = out.stream_position()?;
            let comp_size = end_pos.saturating_sub(data_start);
            let crc32 = if aes_actual_method.is_some() {
                0
            } else {
                hasher.finalize()
            };

            if !force_zip64
                && (comp_size >= u64::from(u32::MAX) || uncomp_size >= u64::from(u32::MAX))
            {
                return Err(io::Error::other(format!(
                    "{}: file grew past 4 GiB while archiving",
                    entry.src_path.display()
                )));
            }

            // Patch exact CRC32 and sizes directly into the Local File Header.
            out.seek(SeekFrom::Start(local_offset + 14))?;
            out.write_all(&crc32.to_le_bytes())?;
            if force_zip64 {
                out.write_all(&u32::MAX.to_le_bytes())?;
                out.write_all(&u32::MAX.to_le_bytes())?;
                let z64_values_offset = local_offset + 30 + entry.archive_path.len() as u64 + 4;
                out.seek(SeekFrom::Start(z64_values_offset))?;
                out.write_all(&uncomp_size.to_le_bytes())?;
                out.write_all(&comp_size.to_le_bytes())?;
            } else {
                out.write_all(&(comp_size as u32).to_le_bytes())?;
                out.write_all(&(uncomp_size as u32).to_le_bytes())?;
            }
            out.seek(SeekFrom::Start(end_pos))?;
            offset = end_pos;

            cd_entries.push(CentralDirEntry {
                name: entry.archive_path.clone(),
                method: header_method,
                aes_actual_method,
                dos_time,
                dos_date,
                mtime: entry.mtime,
                crc32,
                compressed_size: comp_size,
                uncompressed_size: uncomp_size,
                local_header_offset: local_offset,
                external_attrs: ((entry.mode & 0o7777) | 0o100_000) << 16,
            });
            progress.add_done_items(1);
        }
    }

    // 4. Write Central Directory + ZIP64 EOCD (when needed) + standard EOCD.
    let cd_offset = offset;
    let mut cd_size = 0u64;
    for entry in &cd_entries {
        let name_bytes = entry.name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let need_uncomp64 = entry.uncompressed_size >= u64::from(u32::MAX);
        let need_comp64 = entry.compressed_size >= u64::from(u32::MAX);
        let need_off64 = entry.local_header_offset >= u64::from(u32::MAX);
        let need_z64 = need_uncomp64 || need_comp64 || need_off64;

        let mut extra = Vec::with_capacity(52);
        if need_z64 {
            let mut z64_data = Vec::with_capacity(24);
            if need_uncomp64 {
                z64_data.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            }
            if need_comp64 {
                z64_data.extend_from_slice(&entry.compressed_size.to_le_bytes());
            }
            if need_off64 {
                z64_data.extend_from_slice(&entry.local_header_offset.to_le_bytes());
            }
            extra.extend_from_slice(&0x0001u16.to_le_bytes());
            extra.extend_from_slice(&(z64_data.len() as u16).to_le_bytes());
            extra.extend_from_slice(&z64_data);
        }
        push_ext_timestamp_extra(&mut extra, entry.mtime);
        if let Some(actual) = entry.aes_actual_method {
            push_aes_extra(&mut extra, actual);
        }

        let version_needed: u16 = if entry.aes_actual_method.is_some() {
            51
        } else if need_z64 {
            45
        } else {
            20
        };
        let flags = if entry.aes_actual_method.is_some() {
            ZIP_FLAG_UTF8 | ZIP_FLAG_ENCRYPTED
        } else {
            ZIP_FLAG_UTF8
        };
        let comp_u32 = if need_comp64 {
            u32::MAX
        } else {
            entry.compressed_size as u32
        };
        let uncomp_u32 = if need_uncomp64 {
            u32::MAX
        } else {
            entry.uncompressed_size as u32
        };
        let off_u32 = if need_off64 {
            u32::MAX
        } else {
            entry.local_header_offset as u32
        };

        let mut hdr = [0u8; 46];
        hdr[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
        hdr[4..6].copy_from_slice(&ZIP_VERSION_MADE_BY_UNIX.to_le_bytes());
        hdr[6..8].copy_from_slice(&version_needed.to_le_bytes());
        hdr[8..10].copy_from_slice(&flags.to_le_bytes());
        hdr[10..12].copy_from_slice(&entry.method.to_le_bytes());
        hdr[12..14].copy_from_slice(&entry.dos_time.to_le_bytes());
        hdr[14..16].copy_from_slice(&entry.dos_date.to_le_bytes());
        hdr[16..20].copy_from_slice(&entry.crc32.to_le_bytes());
        hdr[20..24].copy_from_slice(&comp_u32.to_le_bytes());
        hdr[24..28].copy_from_slice(&uncomp_u32.to_le_bytes());
        hdr[28..30].copy_from_slice(&name_len.to_le_bytes());
        hdr[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        hdr[38..42].copy_from_slice(&entry.external_attrs.to_le_bytes());
        hdr[42..46].copy_from_slice(&off_u32.to_le_bytes());

        out.write_all(&hdr)?;
        out.write_all(name_bytes)?;
        out.write_all(&extra)?;
        cd_size += 46 + name_bytes.len() as u64 + extra.len() as u64;
    }

    let entry_count = cd_entries.len() as u64;
    let need_z64_eocd = entry_count >= u64::from(u16::MAX)
        || cd_size >= u64::from(u32::MAX)
        || cd_offset >= u64::from(u32::MAX);

    if need_z64_eocd {
        let z64_eocd_offset = cd_offset + cd_size;
        let mut z64_eocd = [0u8; 56];
        z64_eocd[0..4].copy_from_slice(&0x0606_4b50u32.to_le_bytes());
        z64_eocd[4..12].copy_from_slice(&44u64.to_le_bytes());
        z64_eocd[12..14].copy_from_slice(&ZIP_VERSION_MADE_BY_UNIX.to_le_bytes());
        z64_eocd[14..16].copy_from_slice(&45u16.to_le_bytes());
        z64_eocd[24..32].copy_from_slice(&entry_count.to_le_bytes());
        z64_eocd[32..40].copy_from_slice(&entry_count.to_le_bytes());
        z64_eocd[40..48].copy_from_slice(&cd_size.to_le_bytes());
        z64_eocd[48..56].copy_from_slice(&cd_offset.to_le_bytes());
        out.write_all(&z64_eocd)?;

        let mut locator = [0u8; 20];
        locator[0..4].copy_from_slice(&0x0706_4b50u32.to_le_bytes());
        locator[8..16].copy_from_slice(&z64_eocd_offset.to_le_bytes());
        locator[16..20].copy_from_slice(&1u32.to_le_bytes());
        out.write_all(&locator)?;
    }

    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
    let count_u16 = entry_count.min(u64::from(u16::MAX)) as u16;
    let cd_size_u32 = cd_size.min(u64::from(u32::MAX)) as u32;
    let cd_off_u32 = cd_offset.min(u64::from(u32::MAX)) as u32;
    eocd[8..10].copy_from_slice(&count_u16.to_le_bytes());
    eocd[10..12].copy_from_slice(&count_u16.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size_u32.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_off_u32.to_le_bytes());
    out.write_all(&eocd)?;
    out.flush()
}

// ---------------------------------------------------------------------------
// Pure-Rust `.7z` Writer (Multi-threaded LZMA2 + optional AES-256)
// ---------------------------------------------------------------------------

struct ProgressRead<R> {
    inner: R,
    progress: Arc<OpProgress>,
}

impl<R: Read> Read for ProgressRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.progress.add_done_bytes(n as u64);
        }
        Ok(n)
    }
}

fn unix_secs_to_nt_time(unix_secs: i64) -> Option<NtTime> {
    const FILE_TIMES_PER_SEC: u64 = 10_000_000;
    const UNIX_EPOCH_NT: u64 = 134_774 * 86_400 * FILE_TIMES_PER_SEC;
    let secs = u64::try_from(unix_secs).ok()?;
    let offset = secs.checked_mul(FILE_TIMES_PER_SEC)?;
    Some(NtTime::new(UNIX_EPOCH_NT.checked_add(offset)?))
}

fn sevenz_err_to_io(err: sevenz_rust2::Error) -> io::Error {
    match err {
        sevenz_rust2::Error::Io(io_err, _) => io_err,
        other => io::Error::other(other.to_string()),
    }
}

fn write_sevenz(
    file: File,
    scanned: &ScannedEntries,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let mut writer = ArchiveWriter::new(BufWriter::with_capacity(IO_CHUNK_SIZE, file))
        .map_err(sevenz_err_to_io)?;

    let lzma2 = Lzma2Options::from_level_mt(5, cpu_worker_count() as u32, 0);
    if let Some(pw) = password {
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(pw)).into(),
            lzma2.into(),
        ]);
        writer.set_encrypt_header(true);
    } else {
        writer.set_content_methods(vec![lzma2.into()]);
    }

    for dir in &scanned.dirs {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut entry = ArchiveEntry::new_directory(&dir.archive_path);
        if let Some(nt) = unix_secs_to_nt_time(dir.mtime) {
            entry.has_last_modified_date = true;
            entry.last_modified_date = nt;
        }
        writer
            .push_archive_entry::<std::io::Empty>(entry, None)
            .map_err(sevenz_err_to_io)?;
        progress.add_done_items(1);
    }

    for file_entry in &scanned.files {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let src = File::open(&file_entry.src_path).map_err(|err| {
            io::Error::new(err.kind(), format!("{}: {err}", file_entry.src_path.display()))
        })?;
        let mut entry = ArchiveEntry::new_file(&file_entry.archive_path);
        if let Some(nt) = unix_secs_to_nt_time(file_entry.mtime) {
            entry.has_last_modified_date = true;
            entry.last_modified_date = nt;
        }
        let reader = ProgressRead {
            inner: src,
            progress: progress.clone(),
        };
        writer
            .push_archive_entry(entry, Some(reader))
            .map_err(sevenz_err_to_io)?;
        progress.add_done_items(1);
    }

    if progress.is_cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }

    let mut out = writer.finish()?;
    out.flush()
}

// ---------------------------------------------------------------------------
// Archive Extraction (`.tar.gz`, `.zip` w/ AES + ZipCrypto, `.7z` w/ AES-256)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractTarget {
    Subfolder,
    Here,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractInspection {
    pub format: ArchiveFormat,
    pub archive_path: PathBuf,
    pub dest_dir: PathBuf,
    pub folder_stem: String,
    pub encrypted: bool,
    pub encrypted_headers: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveTreeEntry {
    /// Sanitized relative path inside the archive (`/`-separated, no leading/trailing `/`).
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Validates an archive path and inspects its header to determine whether a
/// password is required before extracting or listing.
pub fn inspect_extract(archive_path: &Path) -> Result<ExtractInspection, String> {
    let format = ArchiveFormat::from_path(archive_path)
        .ok_or_else(|| "Unsupported archive format".to_owned())?;
    let canon = archive_path
        .canonicalize()
        .map_err(|err| format!("Archive unavailable: {err}"))?;
    let meta = fs::metadata(&canon).map_err(|err| format!("Cannot read archive: {err}"))?;
    if !meta.is_file() {
        return Err("Selected archive is not a file".into());
    }
    let dest_dir = canon
        .parent()
        .ok_or_else(|| "Archive folder unavailable".to_owned())?
        .to_path_buf();
    let folder_stem = format.folder_stem(&canon);

    let (encrypted, encrypted_headers) = match format {
        ArchiveFormat::TarGz => (false, false),
        ArchiveFormat::Zip => {
            let mut f = File::open(&canon).map_err(|err| format!("Cannot open archive: {err}"))?;
            let entries = read_zip_central_directory(&mut f)
                .map_err(|err| format!("Invalid ZIP archive: {err}"))?;
            (entries.iter().any(|e| !e.is_dir && e.is_encrypted()), false)
        }
        ArchiveFormat::SevenZ => match Archive::open(&canon) {
            Ok(arc) => (sevenz_has_encrypted_blocks(&arc), false),
            Err(sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_)) => {
                (true, true)
            }
            Err(err) => return Err(format!("Invalid 7z archive: {err}")),
        },
    };

    Ok(ExtractInspection {
        format,
        archive_path: canon,
        dest_dir,
        folder_stem,
        encrypted,
        encrypted_headers,
    })
}

/// Lists all sanitized files and folders inside an archive, synthesizing any
/// missing intermediate parent folders so virtual browsing always has a complete tree.
pub fn list_archive_entries(
    format: ArchiveFormat,
    archive_path: &Path,
    password: Option<&str>,
) -> Result<Vec<ArchiveTreeEntry>, String> {
    let mut map: BTreeMap<String, ArchiveTreeEntry> = BTreeMap::new();
    let mut record = |raw: &str, is_dir: bool, size: u64| {
        let Some(rel) = sanitize_archive_rel_path(raw) else {
            return;
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        if norm.is_empty() {
            return;
        }
        // Synthesize missing parent folders so every file is reachable by browsing.
        let mut prefix = String::new();
        let parts: Vec<&str> = norm.split('/').collect();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            map.entry(prefix.clone()).or_insert_with(|| ArchiveTreeEntry {
                path: prefix.clone(),
                is_dir: true,
                size: 0,
            });
        }
        map.entry(norm.clone())
            .and_modify(|existing| {
                if !is_dir {
                    existing.is_dir = false;
                    existing.size = size;
                }
            })
            .or_insert(ArchiveTreeEntry {
                path: norm,
                is_dir,
                size,
            });
    };

    match format {
        ArchiveFormat::TarGz => {
            let file =
                File::open(archive_path).map_err(|err| format!("Cannot open archive: {err}"))?;
            let mut tar = TarReader::new(MultiGzDecoder::new(BufReader::with_capacity(
                IO_CHUNK_SIZE,
                file,
            )));
            let mut scratch = vec![0u8; IO_CHUNK_SIZE];
            let invalid = |err: io::Error| format!("Invalid tar.gz archive: {err}");
            while let Some(entry) = tar.next_entry().map_err(invalid)? {
                match entry.kind {
                    b'5' => record(&entry.path, true, 0),
                    b'0' | b'1' | b'2' => record(&entry.path, false, entry.size),
                    _ => {}
                }
                skip_exact(&mut tar.inner, entry.size + entry.padding(), &mut scratch)
                    .map_err(invalid)?;
            }
        }
        ArchiveFormat::Zip => {
            let mut f =
                File::open(archive_path).map_err(|err| format!("Cannot open archive: {err}"))?;
            let entries = read_zip_central_directory(&mut f)
                .map_err(|err| format!("Invalid ZIP archive: {err}"))?;
            for entry in entries {
                record(&entry.name, entry.is_dir, entry.uncomp_size);
            }
        }
        ArchiveFormat::SevenZ => {
            let pw = match password {
                Some(p) if !p.is_empty() => Password::new(p),
                _ => Password::empty(),
            };
            let arc = Archive::open_with_password(archive_path, &pw).map_err(|err| match err {
                sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
                    "Incorrect password.".to_owned()
                }
                other => format!("Cannot open 7z archive: {other}"),
            })?;
            for entry in &arc.files {
                if entry.is_anti_item() {
                    continue;
                }
                record(entry.name(), entry.is_directory(), entry.size());
            }
        }
    }

    Ok(map.into_values().collect())
}

/// Returns the immediate children of `subdir` (`""` for archive root) sorted
/// folders-first then alphabetically, optionally filtered by substring `query`.
pub fn children_at_subdir(
    entries: &[ArchiveTreeEntry],
    subdir: &str,
    query: &str,
) -> Vec<ArchiveTreeEntry> {
    let prefix = subdir.trim_matches('/');
    let needle = query.trim().to_ascii_lowercase();
    let mut out: Vec<ArchiveTreeEntry> = entries
        .iter()
        .filter(|entry| {
            let rel = if prefix.is_empty() {
                entry.path.as_str()
            } else {
                let Some(rest) = entry.path.strip_prefix(prefix) else {
                    return false;
                };
                let Some(rest) = rest.strip_prefix('/') else {
                    return false;
                };
                rest
            };
            if rel.is_empty() || rel.contains('/') {
                return false;
            }
            needle.is_empty() || rel.to_ascii_lowercase().contains(&needle)
        })
        .cloned()
        .collect();
    out.sort_unstable_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()))
    });
    out
}

fn normalize_selected_member(raw: &str) -> Option<String> {
    let rel = sanitize_archive_rel_path(raw)?;
    let norm = rel.to_string_lossy().replace('\\', "/");
    let trimmed = norm.trim_matches('/');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Matches an archive entry path against a list of selected member paths and
/// returns its remapped relative destination path (so copying `a/b/file.txt`
/// places `file.txt` directly in `dest_dir`, and copying folder `a/b` places
/// `b/...` inside `dest_dir`).
fn remap_selected_member_path(entry_norm: &str, selected: &[String]) -> Option<PathBuf> {
    for sel in selected {
        if entry_norm == sel {
            let leaf = sel.rsplit('/').next().unwrap_or(sel);
            return sanitize_archive_rel_path(leaf);
        }
        if let Some(rest) = entry_norm.strip_prefix(sel)
            && let Some(rest) = rest.strip_prefix('/')
        {
            let leaf = sel.rsplit('/').next().unwrap_or(sel);
            return sanitize_archive_rel_path(&format!("{leaf}/{rest}"));
        }
    }
    None
}

fn entry_matches_selected(entry_norm: &str, selected: &[String]) -> bool {
    selected.iter().any(|sel| {
        entry_norm == sel
            || entry_norm
                .strip_prefix(sel)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Extracts only `selected_members` (files or folders inside the archive) into
/// `dest_dir`. When `cut` is true, atomically repacks the archive without the
/// extracted members after extraction succeeds.
pub fn execute_extract_selected(
    format: ArchiveFormat,
    archive_path: &Path,
    dest_dir: &Path,
    selected_members: &[String],
    cut: bool,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    if progress.is_cancelled() {
        outcome.cancelled = true;
        return outcome;
    }
    if !dest_dir.is_dir() {
        outcome.record_err("Destination folder unavailable".into());
        return outcome;
    }
    let selected: Vec<String> = selected_members
        .iter()
        .filter_map(|m| normalize_selected_member(m))
        .collect();
    if selected.is_empty() {
        outcome.record_err("No archive items selected".into());
        return outcome;
    }
    let canon_root = match dest_dir.canonicalize() {
        Ok(c) => c,
        Err(err) => {
            outcome.record_err(format!("Destination folder unavailable: {err}"));
            return outcome;
        }
    };

    progress.set_phase(OpPhase::Scanning);

    let extract_res = match format {
        ArchiveFormat::TarGz => {
            extract_tar_gz(archive_path, &canon_root, Some(&selected), progress)
        }
        ArchiveFormat::Zip => {
            extract_zip_selected(archive_path, &canon_root, &selected, password, progress)
                .map(|n| (n, 0))
        }
        ArchiveFormat::SevenZ => {
            extract_sevenz_selected(archive_path, &canon_root, &selected, password, progress)
                .map(|n| (n, 0))
        }
    };

    let (extracted, skipped) = match extract_res {
        Ok(n) => n,
        Err(err) => {
            if progress.is_cancelled() || err.kind() == io::ErrorKind::Interrupted {
                outcome.cancelled = true;
            } else {
                outcome.record_err(err.to_string());
            }
            return outcome;
        }
    };

    if progress.is_cancelled() {
        outcome.cancelled = true;
        return outcome;
    }

    if skipped > 0 {
        let mut msg = skipped_items_message(skipped);
        if cut {
            // Removing members that were not extracted would destroy them.
            msg.push_str(". The archive was left unchanged");
        }
        outcome.completed = extracted;
        outcome.record_err(msg);
        return outcome;
    }

    if cut {
        let repack_res = match format {
            ArchiveFormat::TarGz => repack_tar_gz_excluding(archive_path, &selected, progress),
            ArchiveFormat::Zip => repack_zip_excluding(archive_path, &selected, progress),
            ArchiveFormat::SevenZ => {
                repack_sevenz_excluding(archive_path, &selected, password, progress)
            }
        };
        if let Err(err) = repack_res {
            if progress.is_cancelled() || err.kind() == io::ErrorKind::Interrupted {
                outcome.cancelled = true;
            } else {
                outcome.record_err(format!("Extracted files, but could not update archive: {err}"));
            }
            return outcome;
        }
    }

    outcome.completed = if extracted == 0 {
        selected.len()
    } else {
        extracted
    };
    outcome
}

/// Fast password verification before launching a detached extraction worker,
/// allowing inline error feedback inside the password prompt.
pub fn verify_extract_password(
    format: ArchiveFormat,
    archive_path: &Path,
    password: &str,
) -> Result<(), String> {
    if password.is_empty() {
        return Err("Enter a password to continue.".into());
    }
    match format {
        ArchiveFormat::TarGz => Ok(()),
        ArchiveFormat::Zip => {
            let mut f =
                File::open(archive_path).map_err(|err| format!("Cannot open archive: {err}"))?;
            let entries = read_zip_central_directory(&mut f)
                .map_err(|err| format!("Invalid ZIP archive: {err}"))?;
            let Some(entry) = entries.iter().find(|e| !e.is_dir && e.is_encrypted()) else {
                return Ok(());
            };
            verify_zip_entry_password(&mut f, entry, password)
        }
        ArchiveFormat::SevenZ => verify_sevenz_password(archive_path, password),
    }
}

/// Extracts `archive_path` into `dest_dir` (either directly or inside a fresh
/// unique subfolder) with Zip Slip protection, live progress, and cancellation.
pub fn execute_extract(
    format: ArchiveFormat,
    archive_path: &Path,
    dest_dir: &Path,
    target: ExtractTarget,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    if progress.is_cancelled() {
        outcome.cancelled = true;
        return outcome;
    }
    if !dest_dir.is_dir() {
        outcome.record_err("Destination folder unavailable".into());
        return outcome;
    }

    let (extract_root, created_subfolder) = match target {
        ExtractTarget::Subfolder => {
            let stem = format.folder_stem(archive_path);
            match allocate_extract_subfolder(dest_dir, &stem) {
                Ok(dir) => (dir, true),
                Err(err) => {
                    outcome.record_err(format!("Could not create extraction folder: {err}"));
                    return outcome;
                }
            }
        }
        ExtractTarget::Here => (dest_dir.to_path_buf(), false),
    };

    let canon_root = match extract_root.canonicalize() {
        Ok(c) => c,
        Err(err) => {
            if created_subfolder {
                let _ = fs::remove_dir_all(&extract_root);
            }
            outcome.record_err(format!("Extraction destination unavailable: {err}"));
            return outcome;
        }
    };

    progress.set_phase(OpPhase::Scanning);

    let res = match format {
        ArchiveFormat::TarGz => extract_tar_gz(archive_path, &canon_root, None, progress),
        ArchiveFormat::Zip => {
            extract_zip(archive_path, &canon_root, password, progress).map(|n| (n, 0))
        }
        ArchiveFormat::SevenZ => {
            extract_sevenz(archive_path, &canon_root, password, progress).map(|n| (n, 0))
        }
    };

    match res {
        Ok((extracted_count, skipped)) => {
            if progress.is_cancelled() {
                if created_subfolder {
                    let _ = fs::remove_dir_all(&canon_root);
                }
                outcome.cancelled = true;
            } else {
                outcome.completed = extracted_count;
                if skipped > 0 {
                    outcome.record_err(skipped_items_message(skipped));
                }
            }
        }
        Err(err) => {
            if progress.is_cancelled() || err.kind() == io::ErrorKind::Interrupted {
                if created_subfolder {
                    let _ = fs::remove_dir_all(&canon_root);
                }
                outcome.cancelled = true;
            } else {
                if created_subfolder {
                    let _ = fs::remove_dir_all(&canon_root);
                }
                outcome.record_err(err.to_string());
            }
        }
    }

    outcome
}

fn skipped_items_message(skipped: usize) -> String {
    let unit = if skipped == 1 { "item" } else { "items" };
    format!("Skipped {skipped} unsupported {unit} or links outside the folder")
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Sanitizes an archive member path, rejecting absolute prefixes, NUL bytes,
/// and any `..` traversal components (Zip Slip protection).
fn sanitize_archive_rel_path(raw: &str) -> Option<PathBuf> {
    if raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn allocate_extract_subfolder(parent_dir: &Path, stem: &str) -> io::Result<PathBuf> {
    let first = parent_dir.join(stem);
    match fs::create_dir(&first) {
        Ok(()) => return Ok(first),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    for n in 2u64..100_000 {
        let candidate = parent_dir.join(format!("{stem} ({n})"));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not allocate unique extraction folder",
    ))
}

/// Ensures every directory component between `canon_root` and `rel_dir` exists
/// as a real directory (never traversing symlinks).
fn ensure_safe_dir(canon_root: &Path, rel_dir: &Path) -> io::Result<PathBuf> {
    let mut cur = canon_root.to_path_buf();
    for comp in rel_dir.components() {
        let Component::Normal(part) = comp else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unsafe path inside archive",
            ));
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Refusing to traverse symlink during extraction",
                    ));
                }
                if !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} exists and is not a folder", cur.display()),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cur)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(cur)
}

/// Creates a new output file safely inside `canon_root`, appending `(copy)` if
/// a file already exists so existing user files are never overwritten.
fn create_safe_extract_file(
    canon_root: &Path,
    rel_path: &Path,
    unix_mode: Option<u32>,
) -> io::Result<(File, PathBuf)> {
    // Preserve regular execute bit if present, stripping setuid/setgid/sticky.
    let mode = unix_mode.map(|m| (m & 0o777) | 0o600).unwrap_or(0o644);
    create_at_free_path(canon_root, rel_path, |path| {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)
    })
}

/// Runs `create` on the first unused path for `rel_path` inside `canon_root`.
/// `create` must fail with `AlreadyExists` instead of replacing anything.
fn create_at_free_path<T>(
    canon_root: &Path,
    rel_path: &Path,
    create: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<(T, PathBuf)> {
    let parent_rel = rel_path.parent().unwrap_or_else(|| Path::new(""));
    let parent_dir = ensure_safe_dir(canon_root, parent_rel)?;
    let file_name = rel_path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid archive entry name"))?
        .to_string_lossy();
    let (stem, ext) = split_file_stem_ext(&file_name);
    let dot_ext = if ext.is_empty() {
        String::new()
    } else {
        format!(".{ext}")
    };
    for n in 0u64..100_000 {
        let candidate = parent_dir.join(match n {
            0 => file_name.to_string(),
            1 => format!("{stem} (copy){dot_ext}"),
            _ => format!("{stem} (copy {n}){dot_ext}"),
        });
        match create(&candidate) {
            Ok(created) => return Ok((created, candidate)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not allocate unique extracted file name",
    ))
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(false);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Unexpected end of archive",
                ));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

fn parse_tar_octal(field: &[u8]) -> Option<u64> {
    if field.first().copied() == Some(0x80) {
        // GNU base-256 positive integer encoding.
        let mut val = 0u64;
        for &b in &field[1..] {
            val = val.checked_shl(8)?.checked_add(u64::from(b))?;
        }
        return Some(val);
    }
    let s = std::str::from_utf8(field).ok()?;
    let trimmed = s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(trimmed, 8).ok()
}

fn parse_tar_str(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

#[derive(Default)]
struct PaxRecords {
    path: Option<String>,
    link: Option<String>,
    size: Option<u64>,
    sparse: bool,
}

fn parse_pax_records(data: &[u8]) -> PaxRecords {
    let mut records = PaxRecords::default();
    let mut pos = 0;
    while pos < data.len() {
        let Some(sp_rel) = data[pos..].iter().position(|&b| b == b' ') else {
            break;
        };
        let Ok(len_str) = std::str::from_utf8(&data[pos..pos + sp_rel]) else {
            break;
        };
        let Ok(rec_len) = len_str.parse::<usize>() else {
            break;
        };
        if rec_len <= sp_rel || rec_len > data.len() - pos {
            break;
        }
        let body = &data[pos + sp_rel + 1..pos + rec_len];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Some(eq) = body.iter().position(|&b| b == b'=') {
            let key = &body[..eq];
            let val = std::str::from_utf8(&body[eq + 1..]).ok();
            match key {
                b"path" => records.path = val.map(str::to_owned).or(records.path),
                b"linkpath" => records.link = val.map(str::to_owned).or(records.link),
                b"size" => records.size = val.and_then(|s| s.parse().ok()).or(records.size),
                _ if key.starts_with(b"GNU.sparse.") => records.sparse = true,
                _ => {}
            }
        }
        pos += rec_len;
    }
    records
}

struct TarEntry {
    /// Tar type flag, with the old spellings of files and folders normalized.
    kind: u8,
    path: String,
    link: String,
    /// Bytes of member data that follow the header, excluding padding.
    size: u64,
    mode: Option<u32>,
    /// Every header block of this member, exactly as stored in the archive.
    raw: Vec<u8>,
}

impl TarEntry {
    fn padding(&self) -> u64 {
        (512 - (self.size % 512)) % 512
    }
}

/// Reads tar members one at a time. The caller must consume each member's data
/// and padding from `inner` before asking for the next one.
struct TarReader<R: Read> {
    inner: R,
    raw: Vec<u8>,
    pax: PaxRecords,
    gnu_path: Option<String>,
    gnu_link: Option<String>,
}

impl<R: Read> TarReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            raw: Vec::new(),
            pax: PaxRecords::default(),
            gnu_path: None,
            gnu_link: None,
        }
    }

    fn next_entry(&mut self) -> io::Result<Option<TarEntry>> {
        let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg.to_owned());
        let mut hdr = [0u8; 512];
        while read_exact_or_eof(&mut self.inner, &mut hdr)? {
            if hdr.iter().all(|&b| b == 0) {
                continue;
            }
            let size =
                parse_tar_octal(&hdr[124..136]).ok_or_else(|| invalid("Invalid tar entry size"))?;
            let flag = hdr[156];

            if matches!(flag, b'x' | b'L' | b'K') {
                let len = usize::try_from(size)
                    .ok()
                    .filter(|&n| n <= 1024 * 1024)
                    .ok_or_else(|| invalid("Tar extended header too large"))?;
                let mut data = vec![0u8; len.next_multiple_of(512)];
                self.inner.read_exact(&mut data)?;
                self.raw.extend_from_slice(&hdr);
                self.raw.extend_from_slice(&data);
                match flag {
                    b'x' => self.pax = parse_pax_records(&data[..len]),
                    b'L' => self.gnu_path = Some(parse_tar_str(&data[..len])),
                    _ => self.gnu_link = Some(parse_tar_str(&data[..len])),
                }
                continue;
            }
            if flag == b'g' {
                // Applies to the whole archive, so it stands on its own.
                return Ok(Some(TarEntry {
                    kind: flag,
                    path: String::new(),
                    link: String::new(),
                    size,
                    mode: None,
                    raw: hdr.to_vec(),
                }));
            }

            let mut raw = std::mem::take(&mut self.raw);
            raw.extend_from_slice(&hdr);
            if flag == b'S' {
                // Old GNU sparse files can continue their map in extra header blocks.
                let mut more = hdr[482] != 0;
                while more {
                    let mut block = [0u8; 512];
                    self.inner.read_exact(&mut block)?;
                    raw.extend_from_slice(&block);
                    more = block[504] != 0;
                }
            }

            let pax = std::mem::take(&mut self.pax);
            let gnu_path = self.gnu_path.take();
            let gnu_link = self.gnu_link.take();
            let path = pax.path.or(gnu_path).unwrap_or_else(|| {
                let name = parse_tar_str(&hdr[0..100]);
                // Only POSIX ustar headers have a prefix. GNU stores other data there.
                let prefix = if &hdr[257..263] == b"ustar\0" {
                    parse_tar_str(&hdr[345..500])
                } else {
                    String::new()
                };
                if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                }
            });
            let link = pax
                .link
                .or(gnu_link)
                .unwrap_or_else(|| parse_tar_str(&hdr[157..257]));
            let kind = match flag {
                _ if pax.sparse => b'S',
                b'0' | b'7' | 0 if path.ends_with('/') => b'5',
                b'0' | b'7' | 0 => b'0',
                other => other,
            };
            return Ok(Some(TarEntry {
                // Links carry no data, whatever their size field says.
                size: if matches!(kind, b'1' | b'2') {
                    0
                } else {
                    pax.size.unwrap_or(size)
                },
                kind,
                path,
                link,
                mode: parse_tar_octal(&hdr[100..108]).map(|m| m as u32),
                raw,
            }));
        }
        Ok(None)
    }
}

fn skip_exact<R: Read>(reader: &mut R, mut remaining: u64, buf: &mut [u8]) -> io::Result<()> {
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Unexpected end of tar stream",
            ));
        }
        remaining -= n as u64;
    }
    Ok(())
}

fn open_tar_gz(
    archive_path: &Path,
    progress: &Arc<OpProgress>,
) -> io::Result<TarReader<MultiGzDecoder<ProgressRead<BufReader<File>>>>> {
    Ok(TarReader::new(MultiGzDecoder::new(ProgressRead {
        inner: BufReader::with_capacity(IO_CHUNK_SIZE, File::open(archive_path)?),
        progress: progress.clone(),
    })))
}

/// Writes the data of the current regular file entry to a new file.
fn extract_tar_file<R: Read>(
    tar: &mut TarReader<R>,
    entry: &TarEntry,
    canon_root: &Path,
    rel: &Path,
    progress: &Arc<OpProgress>,
    io_buf: &mut [u8],
) -> io::Result<PathBuf> {
    let (mut out_file, out_path) = create_safe_extract_file(canon_root, rel, entry.mode)?;
    let write_res = copy_tar_data(&mut tar.inner, &mut out_file, entry.size, progress, io_buf);
    if let Err(err) = write_res {
        drop(out_file);
        let _ = fs::remove_file(&out_path);
        return Err(err);
    }
    skip_exact(&mut tar.inner, entry.padding(), io_buf)?;
    Ok(out_path)
}

fn copy_tar_data<R: Read, W: Write>(
    tar: &mut R,
    out: &mut W,
    mut remaining: u64,
    progress: &Arc<OpProgress>,
    io_buf: &mut [u8],
) -> io::Result<()> {
    while remaining > 0 {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let want = remaining.min(io_buf.len() as u64) as usize;
        let n = tar.read(&mut io_buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Unexpected end of tar entry",
            ));
        }
        out.write_all(&io_buf[..n])?;
        remaining -= n as u64;
    }
    out.flush()
}

/// Whether a symlink at `rel` with this target stays inside the extraction root.
fn symlink_stays_inside(rel: &Path, target: &str) -> bool {
    let mut depth = rel.components().count().saturating_sub(1);
    for comp in Path::new(target).components() {
        match comp {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    !target.is_empty() && !target.contains('\0')
}

/// Hard-links `src` at `dest`, or copies it where hard links are unavailable.
fn link_or_copy(src: &Path, dest: &Path) -> io::Result<()> {
    match fs::hard_link(src, dest) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => {
            let mut input = File::open(src)?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(input.metadata()?.permissions().mode() & 0o777)
                .open(dest)?;
            io::copy(&mut input, &mut output).map(|_| ()).inspect_err(|_| {
                let _ = fs::remove_file(dest);
            })
        }
        result => result,
    }
}

/// Extracts the whole archive, or only `selected` members. Returns how many
/// members were extracted and how many could not be.
fn extract_tar_gz(
    archive_path: &Path,
    canon_root: &Path,
    selected: Option<&[String]>,
    progress: &Arc<OpProgress>,
) -> io::Result<(usize, usize)> {
    progress.set_totals(fs::metadata(archive_path).map(|m| m.len()).unwrap_or(0), 0);
    progress.set_phase(OpPhase::Executing);

    let mut tar = open_tar_gz(archive_path, progress)?;
    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];
    let mut extracted = 0usize;
    let mut skipped = 0usize;
    let mut written: HashMap<String, PathBuf> = HashMap::new();
    let mut hardlinks: Vec<(String, PathBuf)> = Vec::new();
    let mut symlinks: Vec<(String, PathBuf)> = Vec::new();

    while let Some(entry) = tar.next_entry()? {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let norm = normalize_selected_member(&entry.path);
        let rel = norm.as_deref().and_then(|norm| match selected {
            Some(selected) => remap_selected_member_path(norm, selected),
            None => Some(PathBuf::from(norm)),
        });
        if let (Some(norm), Some(rel)) = (norm, rel) {
            match entry.kind {
                b'0' => {
                    let out_path = extract_tar_file(
                        &mut tar,
                        &entry,
                        canon_root,
                        &rel,
                        progress,
                        &mut io_buf,
                    )?;
                    written.insert(norm, out_path);
                    extracted += 1;
                    progress.add_done_items(1);
                    continue;
                }
                b'5' => {
                    ensure_safe_dir(canon_root, &rel)?;
                    extracted += 1;
                    progress.add_done_items(1);
                }
                b'1' => match normalize_selected_member(&entry.link) {
                    Some(target) => hardlinks.push((target, rel)),
                    None => skipped += 1,
                },
                b'2' if symlink_stays_inside(&rel, &entry.link) => {
                    symlinks.push((entry.link.clone(), rel));
                }
                // Links leading outside, sparse files, FIFOs and device nodes.
                _ => skipped += 1,
            }
        }
        skip_exact(&mut tar.inner, entry.size + entry.padding(), &mut io_buf)?;
    }
    drop(tar);

    // A selected hard link can refer to a member that was not selected, so read
    // the data of those members in a second pass.
    let mut missing: HashMap<&str, &Path> = HashMap::new();
    for (target, rel) in &hardlinks {
        if !written.contains_key(target) {
            missing.entry(target).or_insert(rel);
        }
    }
    let mut from_second_pass: HashSet<&Path> = HashSet::new();
    if !missing.is_empty() {
        let mut tar = TarReader::new(MultiGzDecoder::new(BufReader::with_capacity(
            IO_CHUNK_SIZE,
            File::open(archive_path)?,
        )));
        while !missing.is_empty()
            && let Some(entry) = tar.next_entry()?
        {
            if progress.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            if entry.kind == b'0'
                && let Some(norm) = normalize_selected_member(&entry.path)
                && let Some(rel) = missing.remove(norm.as_str())
            {
                let out_path =
                    extract_tar_file(&mut tar, &entry, canon_root, rel, progress, &mut io_buf)?;
                written.insert(norm, out_path);
                from_second_pass.insert(rel);
                extracted += 1;
                progress.add_done_items(1);
            } else {
                skip_exact(&mut tar.inner, entry.size + entry.padding(), &mut io_buf)?;
            }
        }
    }
    for (target, rel) in &hardlinks {
        if from_second_pass.contains(rel.as_path()) {
            continue;
        }
        let Some(src) = written.get(target) else {
            skipped += 1;
            continue;
        };
        create_at_free_path(canon_root, rel, |path| link_or_copy(src, path))?;
        extracted += 1;
        progress.add_done_items(1);
    }

    // Symlinks come last so that nothing is ever written through them.
    let mut created = Vec::with_capacity(symlinks.len());
    for (target, rel) in &symlinks {
        let ((), path) =
            create_at_free_path(canon_root, rel, |path| std::os::unix::fs::symlink(target, path))?;
        created.push(path);
    }
    for path in created {
        // Links that chain through other links can still lead outside.
        if path.canonicalize().is_ok_and(|real| !real.starts_with(canon_root)) {
            fs::remove_file(&path)?;
            skipped += 1;
        } else {
            extracted += 1;
            progress.add_done_items(1);
        }
    }

    Ok((extracted, skipped))
}

// --- ZIP Reader (ZIP64 + WinZip AES-128/192/256 + PKWARE ZipCrypto) ---

#[derive(Clone, Debug)]
struct ZipCdInfo {
    name: String,
    made_by: u16,
    flags: u16,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    local_header_offset: u64,
    ext_attrs: u32,
    extra_no_z64: Vec<u8>,
    unix_mode: Option<u32>,
    is_dir: bool,
    aes: Option<ZipAesInfo>,
}

#[derive(Clone, Copy, Debug)]
struct ZipAesInfo {
    vendor_version: u16,
    strength: u8,
    actual_method: u16,
}

impl ZipCdInfo {
    fn is_encrypted(&self) -> bool {
        (self.flags & ZIP_FLAG_ENCRYPTED) != 0 || self.method == ZIP_METHOD_AES
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn read_zip_central_directory<R: Read + Seek>(reader: &mut R) -> io::Result<Vec<ZipCdInfo>> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    if file_len < 22 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "File is too small to be a ZIP archive",
        ));
    }
    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    reader.read_exact(&mut tail)?;

    let eocd_rel = (0..=tail_len - 22)
        .rev()
        .find(|&i| read_u32_le(&tail, i) == 0x0605_4b50)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ZIP EOCD signature not found"))?;
    let eocd = &tail[eocd_rel..eocd_rel + 22];
    let mut entry_count = u64::from(read_u16_le(eocd, 10));
    let mut cd_size = u64::from(read_u32_le(eocd, 12));
    let mut cd_offset = u64::from(read_u32_le(eocd, 16));

    // Check for ZIP64 End of Central Directory Locator right before EOCD.
    let eocd_abs = tail_start + eocd_rel as u64;
    if eocd_abs >= 20 {
        let mut loc = [0u8; 20];
        reader.seek(SeekFrom::Start(eocd_abs - 20))?;
        reader.read_exact(&mut loc)?;
        if read_u32_le(&loc, 0) == 0x0706_4b50 {
            let z64_off = read_u64_le(&loc, 8);
            if z64_off + 56 <= file_len {
                let mut z64 = [0u8; 56];
                reader.seek(SeekFrom::Start(z64_off))?;
                reader.read_exact(&mut z64)?;
                if read_u32_le(&z64, 0) == 0x0606_4b50 {
                    entry_count = read_u64_le(&z64, 32);
                    cd_size = read_u64_le(&z64, 40);
                    cd_offset = read_u64_le(&z64, 48);
                }
            }
        }
    }

    if cd_offset.saturating_add(cd_size) > file_len || cd_size > 256 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid ZIP central directory bounds",
        ));
    }

    reader.seek(SeekFrom::Start(cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    reader.read_exact(&mut cd_buf)?;

    let mut entries = Vec::with_capacity(entry_count.min(65_536) as usize);
    let mut pos = 0usize;
    while pos + 46 <= cd_buf.len() {
        if read_u32_le(&cd_buf, pos) != 0x0201_4b50 {
            break;
        }
        let made_by = read_u16_le(&cd_buf, pos + 4);
        let flags = read_u16_le(&cd_buf, pos + 8);
        let method = read_u16_le(&cd_buf, pos + 10);
        let dos_time = read_u16_le(&cd_buf, pos + 12);
        let dos_date = read_u16_le(&cd_buf, pos + 14);
        let crc32 = read_u32_le(&cd_buf, pos + 16);
        let mut comp_size = u64::from(read_u32_le(&cd_buf, pos + 20));
        let mut uncomp_size = u64::from(read_u32_le(&cd_buf, pos + 24));
        let name_len = usize::from(read_u16_le(&cd_buf, pos + 28));
        let extra_len = usize::from(read_u16_le(&cd_buf, pos + 30));
        let comment_len = usize::from(read_u16_le(&cd_buf, pos + 32));
        let ext_attrs = read_u32_le(&cd_buf, pos + 38);
        let mut local_offset = u64::from(read_u32_le(&cd_buf, pos + 42));

        let next_pos = pos + 46 + name_len + extra_len + comment_len;
        if next_pos > cd_buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Truncated ZIP central directory entry",
            ));
        }

        let name = String::from_utf8_lossy(&cd_buf[pos + 46..pos + 46 + name_len]).into_owned();
        let extra = &cd_buf[pos + 46 + name_len..pos + 46 + name_len + extra_len];

        let mut aes = None;
        let mut extra_no_z64 = Vec::with_capacity(extra.len());
        let mut epos = 0usize;
        while epos + 4 <= extra.len() {
            let tag = read_u16_le(extra, epos);
            let len = usize::from(read_u16_le(extra, epos + 2));
            let field_start = epos;
            epos += 4;
            if epos + len > extra.len() {
                break;
            }
            let payload = &extra[epos..epos + len];
            if tag == 0x0001 {
                let mut zpos = 0usize;
                if uncomp_size == u64::from(u32::MAX) && zpos + 8 <= payload.len() {
                    uncomp_size = read_u64_le(payload, zpos);
                    zpos += 8;
                }
                if comp_size == u64::from(u32::MAX) && zpos + 8 <= payload.len() {
                    comp_size = read_u64_le(payload, zpos);
                    zpos += 8;
                }
                if local_offset == u64::from(u32::MAX) && zpos + 8 <= payload.len() {
                    local_offset = read_u64_le(payload, zpos);
                }
            } else {
                if tag == ZIP_AES_EXTRA_ID && payload.len() >= 7 && &payload[2..4] == b"AE" {
                    aes = Some(ZipAesInfo {
                        vendor_version: read_u16_le(payload, 0),
                        strength: payload[4],
                        actual_method: read_u16_le(payload, 5),
                    });
                }
                extra_no_z64.extend_from_slice(&extra[field_start..epos + len]);
            }
            epos += len;
        }

        let unix_mode = if (made_by >> 8) == 3 {
            let mode = ext_attrs >> 16;
            (mode != 0).then_some(mode)
        } else {
            None
        };
        let is_symlink = unix_mode.is_some_and(|m| (m & 0o170_000) == 0o120_000);
        let is_dir = name.ends_with('/')
            || unix_mode.is_some_and(|m| (m & 0o170_000) == 0o040_000);

        if !is_symlink {
            entries.push(ZipCdInfo {
                name,
                made_by,
                flags,
                method,
                dos_time,
                dos_date,
                crc32,
                comp_size,
                uncomp_size,
                local_header_offset: local_offset,
                ext_attrs,
                extra_no_z64,
                unix_mode,
                is_dir,
                aes,
            });
        }

        pos = next_pos;
    }

    Ok(entries)
}

fn zip_local_data_offset<R: Read + Seek>(reader: &mut R, local_offset: u64) -> io::Result<u64> {
    reader.seek(SeekFrom::Start(local_offset))?;
    let mut lfh = [0u8; 30];
    reader.read_exact(&mut lfh)?;
    if read_u32_le(&lfh, 0) != 0x0403_4b50 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid ZIP local file header",
        ));
    }
    let name_len = u64::from(read_u16_le(&lfh, 26));
    let extra_len = u64::from(read_u16_le(&lfh, 28));
    Ok(local_offset + 30 + name_len + extra_len)
}

enum AesCipherKind {
    Aes128(Aes128),
    Aes192(Aes192),
    Aes256(Aes256),
}

impl AesCipherKind {
    fn encrypt_block(&self, block: &mut aes::Block) {
        match self {
            Self::Aes128(c) => c.encrypt_block(block),
            Self::Aes192(c) => c.encrypt_block(block),
            Self::Aes256(c) => c.encrypt_block(block),
        }
    }
}

fn aes_strength_params(strength: u8) -> io::Result<(usize, usize)> {
    match strength {
        1 => Ok((8, 16)),  // AES-128
        2 => Ok((12, 24)), // AES-192
        3 => Ok((16, 32)), // AES-256
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Unsupported WinZip AES strength ({strength})"),
        )),
    }
}

struct WinZipAesDecryptReader<R: Read> {
    inner: R,
    remaining: u64,
    cipher: AesCipherKind,
    hmac: Hmac<Sha1>,
    counter: u128,
    keystream: Zeroizing<[u8; 16]>,
    keystream_pos: usize,
}

impl<R: Read> WinZipAesDecryptReader<R> {
    fn new(
        mut inner: R,
        comp_size: u64,
        strength: u8,
        password: &str,
    ) -> io::Result<Self> {
        let (salt_len, key_len) = aes_strength_params(strength)?;
        let overhead = (salt_len + 2 + ZIP_AES_AUTH_LEN) as u64;
        if comp_size < overhead {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Truncated WinZip AES payload",
            ));
        }

        let mut salt = vec![0u8; salt_len];
        inner.read_exact(&mut salt)?;
        let mut pw_verify = [0u8; 2];
        inner.read_exact(&mut pw_verify)?;

        let mut derived = Zeroizing::new(vec![0u8; key_len * 2 + 2]);
        pbkdf2_hmac::<Sha1>(
            password.as_bytes(),
            &salt,
            ZIP_AES_PBKDF2_ROUNDS,
            &mut derived,
        );

        if !ct_eq(&derived[key_len * 2..key_len * 2 + 2], &pw_verify) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Incorrect password.",
            ));
        }

        let cipher = match key_len {
            16 => AesCipherKind::Aes128(
                Aes128::new_from_slice(&derived[..16])
                    .map_err(|_| io::Error::other("Invalid AES-128 key"))?,
            ),
            24 => AesCipherKind::Aes192(
                Aes192::new_from_slice(&derived[..24])
                    .map_err(|_| io::Error::other("Invalid AES-192 key"))?,
            ),
            32 => AesCipherKind::Aes256(
                Aes256::new_from_slice(&derived[..32])
                    .map_err(|_| io::Error::other("Invalid AES-256 key"))?,
            ),
            _ => unreachable!(),
        };
        let hmac = <Hmac<Sha1> as Mac>::new_from_slice(&derived[key_len..key_len * 2])
            .map_err(|_| io::Error::other("Invalid HMAC key"))?;

        Ok(Self {
            inner,
            remaining: comp_size - overhead,
            cipher,
            hmac,
            counter: 1,
            keystream: Zeroizing::new([0u8; 16]),
            keystream_pos: 16,
        })
    }

    fn refill_keystream(&mut self) {
        let mut block = aes::Block::from(self.counter.to_le_bytes());
        self.cipher.encrypt_block(&mut block);
        self.keystream.copy_from_slice(&block);
        self.counter = self.counter.wrapping_add(1);
        self.keystream_pos = 0;
    }

    fn verify_trailing_mac(mut self) -> io::Result<()> {
        // Drain any trailing bytes (e.g. if DeflateDecoder stopped early) so HMAC covers full ciphertext.
        let mut scratch = [0u8; 4096];
        while self.remaining > 0 {
            let want = self.remaining.min(scratch.len() as u64) as usize;
            let n = self.inner.read(&mut scratch[..want])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Truncated AES stream",
                ));
            }
            self.hmac.update(&scratch[..n]);
            self.remaining -= n as u64;
        }
        let mut expected = [0u8; ZIP_AES_AUTH_LEN];
        self.inner.read_exact(&mut expected)?;
        let tag = self.hmac.finalize().into_bytes();
        if !ct_eq(&tag[..ZIP_AES_AUTH_LEN], &expected) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Incorrect password or corrupted archive data.",
            ));
        }
        Ok(())
    }
}

impl<R: Read> Read for WinZipAesDecryptReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = self.remaining.min(buf.len() as u64) as usize;
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated WinZip AES entry",
            ));
        }
        self.remaining -= n as u64;
        self.hmac.update(&buf[..n]);
        for byte in &mut buf[..n] {
            if self.keystream_pos >= 16 {
                self.refill_keystream();
            }
            *byte ^= self.keystream[self.keystream_pos];
            self.keystream_pos += 1;
        }
        Ok(n)
    }
}

/// Traditional PKWARE ZipCrypto stream decryptor (for compatibility with
/// archives created by `zip -e` / Info-ZIP).
struct ZipCryptoReader<R: Read> {
    inner: R,
    remaining: u64,
    keys: [u32; 3],
}

static CRC32_TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
    let mut table = [0u32; 256];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if (c & 1) != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        table[i as usize] = c;
    }
    table
});

impl<R: Read> ZipCryptoReader<R> {
    fn crc32_byte(crc: u32, byte: u8) -> u32 {
        (crc >> 8) ^ CRC32_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize]
    }

    fn update_keys(keys: &mut [u32; 3], byte: u8) {
        keys[0] = Self::crc32_byte(keys[0], byte);
        keys[1] = keys[1]
            .wrapping_add(keys[0] & 0xFF)
            .wrapping_mul(134_775_813)
            .wrapping_add(1);
        keys[2] = Self::crc32_byte(keys[2], (keys[1] >> 24) as u8);
    }

    fn decrypt_byte(keys: &[u32; 3]) -> u8 {
        let temp = (keys[2] | 2) as u16;
        ((temp.wrapping_mul(temp ^ 1)) >> 8) as u8
    }

    fn new(mut inner: R, entry: &ZipCdInfo, password: &str) -> io::Result<Self> {
        if entry.comp_size < 12 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Truncated ZipCrypto header",
            ));
        }
        let mut keys = [0x1234_5678u32, 0x2345_6789u32, 0x3456_7890u32];
        for &b in password.as_bytes() {
            Self::update_keys(&mut keys, b);
        }
        let mut enc_hdr = [0u8; 12];
        inner.read_exact(&mut enc_hdr)?;
        let mut last = 0u8;
        for b in enc_hdr {
            let p = b ^ Self::decrypt_byte(&keys);
            Self::update_keys(&mut keys, p);
            last = p;
        }
        let check = if (entry.flags & 0x0008) != 0 {
            (entry.dos_time >> 8) as u8
        } else {
            (entry.crc32 >> 24) as u8
        };
        if last != check {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Incorrect password.",
            ));
        }
        Ok(Self {
            inner,
            remaining: entry.comp_size - 12,
            keys,
        })
    }
}

impl<R: Read> Read for ZipCryptoReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = self.remaining.min(buf.len() as u64) as usize;
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated ZipCrypto stream",
            ));
        }
        self.remaining -= n as u64;
        for b in &mut buf[..n] {
            let p = *b ^ Self::decrypt_byte(&self.keys);
            Self::update_keys(&mut self.keys, p);
            *b = p;
        }
        Ok(n)
    }
}

fn verify_zip_entry_password(
    file: &mut File,
    entry: &ZipCdInfo,
    password: &str,
) -> Result<(), String> {
    let data_offset = zip_local_data_offset(file, entry.local_header_offset)
        .map_err(|err| format!("Invalid ZIP entry: {err}"))?;
    file.seek(SeekFrom::Start(data_offset))
        .map_err(|err| format!("Cannot read ZIP entry: {err}"))?;

    if let Some(aes) = entry.aes {
        let reader = WinZipAesDecryptReader::new(file, entry.comp_size, aes.strength, password)
            .map_err(|err| err.to_string())?;
        // For small/medium entries also verify the full 10-byte HMAC right away.
        if entry.comp_size <= ZIP_PARALLEL_MAX_FILE_SIZE {
            reader.verify_trailing_mac().map_err(|err| err.to_string())?;
        }
        Ok(())
    } else if entry.is_encrypted() {
        let _reader = ZipCryptoReader::new(file, entry, password).map_err(|err| err.to_string())?;
        Ok(())
    } else {
        Ok(())
    }
}

fn copy_stream_with_progress<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    progress: &Arc<OpProgress>,
    check_crc: bool,
    buf: &mut [u8],
) -> io::Result<u32> {
    let mut hasher = crc32fast::Hasher::new();
    loop {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = reader.read(buf)?;
        if n == 0 {
            break;
        }
        if check_crc {
            hasher.update(&buf[..n]);
        }
        writer.write_all(&buf[..n])?;
        progress.add_done_bytes(n as u64);
    }
    writer.flush()?;
    Ok(hasher.finalize())
}

fn extract_zip(
    archive_path: &Path,
    canon_root: &Path,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<usize> {
    let mut file = File::open(archive_path)?;
    let entries = read_zip_central_directory(&mut file)?;

    let total_bytes: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.uncomp_size).sum();
    let total_items = entries.len() as u64;
    progress.set_totals(total_bytes, total_items);
    progress.set_phase(OpPhase::Executing);

    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];
    let mut extracted = 0usize;

    for entry in &entries {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let Some(rel) = sanitize_archive_rel_path(&entry.name) else {
            progress.add_done_items(1);
            continue;
        };
        if entry.is_dir {
            ensure_safe_dir(canon_root, &rel)?;
            extracted += 1;
            progress.add_done_items(1);
            continue;
        }

        let data_offset = zip_local_data_offset(&mut file, entry.local_header_offset)?;
        file.seek(SeekFrom::Start(data_offset))?;

        let (out_file, out_path) = create_safe_extract_file(canon_root, &rel, entry.unix_mode)?;
        let mut writer = BufWriter::with_capacity(IO_CHUNK_SIZE, out_file);

        let entry_res: io::Result<()> = (|| {
            if let Some(aes) = entry.aes {
                let pw = password.filter(|p| !p.is_empty()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::PermissionDenied, "Archive requires a password")
                })?;
                let check_crc = aes.vendor_version == 1;
                let mut aes_reader =
                    WinZipAesDecryptReader::new(&mut file, entry.comp_size, aes.strength, pw)?;
                let crc = match aes.actual_method {
                    ZIP_METHOD_STORED => copy_stream_with_progress(
                        &mut aes_reader,
                        &mut writer,
                        progress,
                        check_crc,
                        &mut io_buf,
                    )?,
                    ZIP_METHOD_DEFLATE => {
                        let mut dec = DeflateDecoder::new(&mut aes_reader);
                        copy_stream_with_progress(
                            &mut dec,
                            &mut writer,
                            progress,
                            check_crc,
                            &mut io_buf,
                        )?
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("Unsupported ZIP compression method ({other})"),
                        ));
                    }
                };
                aes_reader.verify_trailing_mac()?;
                if check_crc && crc != entry.crc32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("CRC mismatch extracting {}", entry.name),
                    ));
                }
                Ok(())
            } else if entry.is_encrypted() {
                let pw = password.filter(|p| !p.is_empty()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::PermissionDenied, "Archive requires a password")
                })?;
                let mut crypto_reader = ZipCryptoReader::new(&mut file, entry, pw)?;
                let crc = match entry.method {
                    ZIP_METHOD_STORED => copy_stream_with_progress(
                        &mut crypto_reader,
                        &mut writer,
                        progress,
                        true,
                        &mut io_buf,
                    )?,
                    ZIP_METHOD_DEFLATE => {
                        let mut dec = DeflateDecoder::new(&mut crypto_reader);
                        copy_stream_with_progress(
                            &mut dec,
                            &mut writer,
                            progress,
                            true,
                            &mut io_buf,
                        )?
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("Unsupported ZIP compression method ({other})"),
                        ));
                    }
                };
                if crc != entry.crc32 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Incorrect password or corrupted archive data.",
                    ));
                }
                Ok(())
            } else {
                let mut bounded = (&mut file).take(entry.comp_size);
                let crc = match entry.method {
                    ZIP_METHOD_STORED => copy_stream_with_progress(
                        &mut bounded,
                        &mut writer,
                        progress,
                        true,
                        &mut io_buf,
                    )?,
                    ZIP_METHOD_DEFLATE => {
                        let mut dec = DeflateDecoder::new(&mut bounded);
                        copy_stream_with_progress(
                            &mut dec,
                            &mut writer,
                            progress,
                            true,
                            &mut io_buf,
                        )?
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("Unsupported ZIP compression method ({other})"),
                        ));
                    }
                };
                if crc != entry.crc32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("CRC mismatch extracting {}", entry.name),
                    ));
                }
                Ok(())
            }
        })();

        if let Err(err) = entry_res {
            drop(writer);
            let _ = fs::remove_file(&out_path);
            return Err(err);
        }

        extracted += 1;
        progress.add_done_items(1);
    }

    Ok(extracted)
}

// --- 7z Reader (Pure Rust via sevenz-rust2) ---

fn sevenz_has_encrypted_blocks(archive: &Archive) -> bool {
    archive.blocks.iter().any(|block| {
        block
            .coders
            .iter()
            .any(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
    })
}

fn verify_sevenz_password(archive_path: &Path, password: &str) -> Result<(), String> {
    let mut reader = ArchiveReader::open(archive_path, Password::new(password)).map_err(|err| {
        match err {
            sevenz_rust2::Error::PasswordRequired
            | sevenz_rust2::Error::MaybeBadPassword(_)
            | sevenz_rust2::Error::ChecksumVerificationFailed
            | sevenz_rust2::Error::NextHeaderCrcMismatch
            | sevenz_rust2::Error::BadTerminatedHeader(_) => "Incorrect password.".to_owned(),
            other => format!("Cannot open 7z archive: {other}"),
        }
    })?;

    // If headers were unencrypted but file streams are encrypted, test-read the first stream.
    let mut checked_stream = false;
    let check_res = reader.for_each_entries(|entry, stream| {
        if entry.is_directory() || !entry.has_stream() || entry.size() == 0 {
            return Ok(true);
        }
        checked_stream = true;
        let mut buf = [0u8; 64];
        let _ = stream.read(&mut buf)?;
        Ok(false)
    });
    if let Err(err) = check_res {
        return Err(match err {
            sevenz_rust2::Error::PasswordRequired
            | sevenz_rust2::Error::MaybeBadPassword(_)
            | sevenz_rust2::Error::ChecksumVerificationFailed => "Incorrect password.".to_owned(),
            other => format!("Incorrect password or corrupted archive: {other}"),
        });
    }
    let _ = checked_stream;
    Ok(())
}

fn extract_sevenz(
    archive_path: &Path,
    canon_root: &Path,
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<usize> {
    let pw = match password {
        Some(p) if !p.is_empty() => Password::new(p),
        _ => Password::empty(),
    };
    let mut reader = ArchiveReader::open(archive_path, pw).map_err(|err| match err {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
            io::Error::new(io::ErrorKind::PermissionDenied, "Incorrect password.")
        }
        other => sevenz_err_to_io(other),
    })?;
    reader.set_thread_count(cpu_worker_count() as u32);

    let total_bytes: u64 = reader
        .archive()
        .files
        .iter()
        .filter(|f| !f.is_directory() && !f.is_anti_item())
        .map(ArchiveEntry::size)
        .sum();
    let total_items = reader
        .archive()
        .files
        .iter()
        .filter(|f| !f.is_anti_item())
        .count() as u64;
    progress.set_totals(total_bytes, total_items);
    progress.set_phase(OpPhase::Executing);

    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];
    let mut extracted = 0usize;

    let res = reader.for_each_entries(|entry, stream| {
        if progress.is_cancelled() {
            return Err(sevenz_rust2::Error::Io(
                io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
                "cancelled".into(),
            ));
        }
        if entry.is_anti_item() {
            return Ok(true);
        }
        let Some(rel) = sanitize_archive_rel_path(entry.name()) else {
            progress.add_done_items(1);
            return Ok(true);
        };
        if entry.is_directory() {
            ensure_safe_dir(canon_root, &rel)
                .map_err(|e| sevenz_rust2::Error::Io(e, "mkdir".into()))?;
            extracted += 1;
            progress.add_done_items(1);
            return Ok(true);
        }

        let (out_file, out_path) = create_safe_extract_file(canon_root, &rel, None)
            .map_err(|e| sevenz_rust2::Error::Io(e, "create".into()))?;
        let mut writer = BufWriter::with_capacity(IO_CHUNK_SIZE, out_file);
        let write_res: io::Result<()> = (|| {
            loop {
                if progress.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let n = stream.read(&mut io_buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&io_buf[..n])?;
                progress.add_done_bytes(n as u64);
            }
            writer.flush()
        })();
        if let Err(err) = write_res {
            drop(writer);
            let _ = fs::remove_file(&out_path);
            return Err(sevenz_rust2::Error::Io(err, "extract".into()));
        }

        extracted += 1;
        progress.add_done_items(1);
        Ok(true)
    });

    match res {
        Ok(()) => Ok(extracted),
        Err(sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_)) => {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Incorrect password.",
            ))
        }
        Err(other) => Err(sevenz_err_to_io(other)),
    }
}

// --- Selective Extraction (Copy) & Atomic Repack (Cut) ---

fn extract_zip_selected(
    archive_path: &Path,
    canon_root: &Path,
    selected: &[String],
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<usize> {
    let mut file = File::open(archive_path)?;
    let entries = read_zip_central_directory(&mut file)?;

    let matched: Vec<(&ZipCdInfo, PathBuf)> = entries
        .iter()
        .filter_map(|e| {
            let norm = normalize_selected_member(&e.name)?;
            let rel = remap_selected_member_path(&norm, selected)?;
            Some((e, rel))
        })
        .collect();

    let total_bytes: u64 = matched
        .iter()
        .filter(|(e, _)| !e.is_dir)
        .map(|(e, _)| e.uncomp_size)
        .sum();
    progress.set_totals(total_bytes, matched.len() as u64);
    progress.set_phase(OpPhase::Executing);

    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];
    let mut extracted = 0usize;

    for (entry, rel) in matched {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if entry.is_dir {
            ensure_safe_dir(canon_root, &rel)?;
            extracted += 1;
            progress.add_done_items(1);
            continue;
        }

        let data_offset = zip_local_data_offset(&mut file, entry.local_header_offset)?;
        file.seek(SeekFrom::Start(data_offset))?;

        let (out_file, out_path) = create_safe_extract_file(canon_root, &rel, entry.unix_mode)?;
        let mut writer = BufWriter::with_capacity(IO_CHUNK_SIZE, out_file);

        let entry_res: io::Result<()> = (|| {
            if let Some(aes) = entry.aes {
                let pw = password.filter(|p| !p.is_empty()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::PermissionDenied, "Archive requires a password")
                })?;
                let check_crc = aes.vendor_version == 1;
                let mut aes_reader =
                    WinZipAesDecryptReader::new(&mut file, entry.comp_size, aes.strength, pw)?;
                let crc = match aes.actual_method {
                    ZIP_METHOD_STORED => copy_stream_with_progress(
                        &mut aes_reader,
                        &mut writer,
                        progress,
                        check_crc,
                        &mut io_buf,
                    )?,
                    ZIP_METHOD_DEFLATE => {
                        let mut dec = DeflateDecoder::new(&mut aes_reader);
                        copy_stream_with_progress(
                            &mut dec,
                            &mut writer,
                            progress,
                            check_crc,
                            &mut io_buf,
                        )?
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("Unsupported ZIP compression method ({other})"),
                        ));
                    }
                };
                aes_reader.verify_trailing_mac()?;
                if check_crc && crc != entry.crc32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("CRC mismatch extracting {}", entry.name),
                    ));
                }
                Ok(())
            } else if entry.is_encrypted() {
                let pw = password.filter(|p| !p.is_empty()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::PermissionDenied, "Archive requires a password")
                })?;
                let mut crypto_reader = ZipCryptoReader::new(&mut file, entry, pw)?;
                let crc = match entry.method {
                    ZIP_METHOD_STORED => copy_stream_with_progress(
                        &mut crypto_reader,
                        &mut writer,
                        progress,
                        true,
                        &mut io_buf,
                    )?,
                    ZIP_METHOD_DEFLATE => {
                        let mut dec = DeflateDecoder::new(&mut crypto_reader);
                        copy_stream_with_progress(
                            &mut dec,
                            &mut writer,
                            progress,
                            true,
                            &mut io_buf,
                        )?
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("Unsupported ZIP compression method ({other})"),
                        ));
                    }
                };
                if crc != entry.crc32 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Incorrect password or corrupted archive data.",
                    ));
                }
                Ok(())
            } else {
                let mut bounded = (&mut file).take(entry.comp_size);
                let crc = match entry.method {
                    ZIP_METHOD_STORED => copy_stream_with_progress(
                        &mut bounded,
                        &mut writer,
                        progress,
                        true,
                        &mut io_buf,
                    )?,
                    ZIP_METHOD_DEFLATE => {
                        let mut dec = DeflateDecoder::new(&mut bounded);
                        copy_stream_with_progress(
                            &mut dec,
                            &mut writer,
                            progress,
                            true,
                            &mut io_buf,
                        )?
                    }
                    other => {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("Unsupported ZIP compression method ({other})"),
                        ));
                    }
                };
                if crc != entry.crc32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("CRC mismatch extracting {}", entry.name),
                    ));
                }
                Ok(())
            }
        })();

        if let Err(err) = entry_res {
            drop(writer);
            let _ = fs::remove_file(&out_path);
            return Err(err);
        }
        extracted += 1;
        progress.add_done_items(1);
    }

    Ok(extracted)
}

fn extract_sevenz_selected(
    archive_path: &Path,
    canon_root: &Path,
    selected: &[String],
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<usize> {
    let pw = match password {
        Some(p) if !p.is_empty() => Password::new(p),
        _ => Password::empty(),
    };
    let mut reader = ArchiveReader::open(archive_path, pw).map_err(|err| match err {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
            io::Error::new(io::ErrorKind::PermissionDenied, "Incorrect password.")
        }
        other => sevenz_err_to_io(other),
    })?;
    reader.set_thread_count(cpu_worker_count() as u32);

    let (total_bytes, total_items) = reader.archive().files.iter().fold((0u64, 0u64), |acc, f| {
        if f.is_anti_item() {
            return acc;
        }
        let matches = normalize_selected_member(f.name())
            .is_some_and(|n| entry_matches_selected(&n, selected));
        if matches {
            let bytes = if f.is_directory() { 0 } else { f.size() };
            (acc.0.saturating_add(bytes), acc.1 + 1)
        } else {
            acc
        }
    });
    progress.set_totals(total_bytes, total_items);
    progress.set_phase(OpPhase::Executing);

    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];
    let mut extracted = 0usize;

    let res = reader.for_each_entries(|entry, stream| {
        if progress.is_cancelled() {
            return Err(sevenz_rust2::Error::Io(
                io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
                "cancelled".into(),
            ));
        }
        if entry.is_anti_item() {
            return Ok(true);
        }
        let mapped = normalize_selected_member(entry.name())
            .and_then(|n| remap_selected_member_path(&n, selected));
        let Some(rel) = mapped else {
            // Drain stream for solid blocks so subsequent matched entries decode cleanly.
            loop {
                let n = stream.read(&mut io_buf)?;
                if n == 0 {
                    break;
                }
            }
            return Ok(true);
        };
        if entry.is_directory() {
            ensure_safe_dir(canon_root, &rel)
                .map_err(|e| sevenz_rust2::Error::Io(e, "mkdir".into()))?;
            extracted += 1;
            progress.add_done_items(1);
            return Ok(true);
        }

        let (out_file, out_path) = create_safe_extract_file(canon_root, &rel, None)
            .map_err(|e| sevenz_rust2::Error::Io(e, "create".into()))?;
        let mut writer = BufWriter::with_capacity(IO_CHUNK_SIZE, out_file);
        let write_res: io::Result<()> = (|| {
            loop {
                if progress.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let n = stream.read(&mut io_buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&io_buf[..n])?;
                progress.add_done_bytes(n as u64);
            }
            writer.flush()
        })();
        if let Err(err) = write_res {
            drop(writer);
            let _ = fs::remove_file(&out_path);
            return Err(sevenz_rust2::Error::Io(err, "extract".into()));
        }
        extracted += 1;
        progress.add_done_items(1);
        Ok(true)
    });

    match res {
        Ok(()) => Ok(extracted),
        Err(sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_)) => {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Incorrect password.",
            ))
        }
        Err(other) => Err(sevenz_err_to_io(other)),
    }
}

/// Creates the temporary file for a rewritten archive with the permissions of
/// the original, so a private archive never becomes readable by others.
fn create_repack_file(archive_path: &Path) -> io::Result<(File, TempFileGuard)> {
    let permissions = fs::metadata(archive_path)?.permissions();
    let (file, guard) = create_temp_archive_file(archive_path, 0o600)?;
    file.set_permissions(permissions)?;
    Ok((file, guard))
}

fn replace_archive_atomically(mut guard: TempFileGuard, archive_path: &Path) -> io::Result<()> {
    fs::rename(&guard.path, archive_path)?;
    guard.keep = true;
    Ok(())
}

/// Rebuilds a `.zip` atomically omitting `excluded`, copying untouched raw
/// compressed/AES-encrypted entry streams without recompression.
fn repack_zip_excluding(
    archive_path: &Path,
    excluded: &[String],
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let mut src = File::open(archive_path)?;
    let entries = read_zip_central_directory(&mut src)?;
    let kept: Vec<ZipCdInfo> = entries
        .into_iter()
        .filter(|e| {
            normalize_selected_member(&e.name)
                .map(|n| !entry_matches_selected(&n, excluded))
                .unwrap_or(true)
        })
        .collect();

    let (tmp_file, guard) = create_repack_file(archive_path)?;
    let mut out = BufWriter::with_capacity(IO_CHUNK_SIZE, tmp_file);
    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];
    let mut offset = 0u64;
    let mut new_cd: Vec<(ZipCdInfo, u64)> = Vec::with_capacity(kept.len());

    for entry in kept {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let name_bytes = entry.name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ZIP entry name too long"))?;
        let use_zip64 =
            entry.comp_size >= u64::from(u32::MAX) || entry.uncomp_size >= u64::from(u32::MAX);

        let mut extra = Vec::with_capacity(entry.extra_no_z64.len() + 20);
        if use_zip64 {
            extra.extend_from_slice(&0x0001u16.to_le_bytes());
            extra.extend_from_slice(&16u16.to_le_bytes());
            extra.extend_from_slice(&entry.uncomp_size.to_le_bytes());
            extra.extend_from_slice(&entry.comp_size.to_le_bytes());
        }
        extra.extend_from_slice(&entry.extra_no_z64);

        let version_needed: u16 = if entry.aes.is_some() {
            51
        } else if use_zip64 {
            45
        } else {
            20
        };
        // Clear bit 3 (data descriptor) because exact sizes & CRC are written directly in LFH.
        let clean_flags = entry.flags & !0x0008;
        let comp_u32 = if use_zip64 {
            u32::MAX
        } else {
            entry.comp_size as u32
        };
        let uncomp_u32 = if use_zip64 {
            u32::MAX
        } else {
            entry.uncomp_size as u32
        };

        let mut lfh = [0u8; 30];
        lfh[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
        lfh[4..6].copy_from_slice(&version_needed.to_le_bytes());
        lfh[6..8].copy_from_slice(&clean_flags.to_le_bytes());
        lfh[8..10].copy_from_slice(&entry.method.to_le_bytes());
        lfh[10..12].copy_from_slice(&entry.dos_time.to_le_bytes());
        lfh[12..14].copy_from_slice(&entry.dos_date.to_le_bytes());
        lfh[14..18].copy_from_slice(&entry.crc32.to_le_bytes());
        lfh[18..22].copy_from_slice(&comp_u32.to_le_bytes());
        lfh[22..26].copy_from_slice(&uncomp_u32.to_le_bytes());
        lfh[26..28].copy_from_slice(&name_len.to_le_bytes());
        lfh[28..30].copy_from_slice(&(extra.len() as u16).to_le_bytes());

        let new_local_off = offset;
        out.write_all(&lfh)?;
        out.write_all(name_bytes)?;
        out.write_all(&extra)?;
        offset += 30 + name_bytes.len() as u64 + extra.len() as u64;

        if entry.comp_size > 0 {
            let data_off = zip_local_data_offset(&mut src, entry.local_header_offset)?;
            src.seek(SeekFrom::Start(data_off))?;
            let mut rem = entry.comp_size;
            while rem > 0 {
                if progress.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let want = rem.min(io_buf.len() as u64) as usize;
                let n = src.read(&mut io_buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Truncated ZIP entry while repacking",
                    ));
                }
                out.write_all(&io_buf[..n])?;
                rem -= n as u64;
            }
            offset += entry.comp_size;
        }
        new_cd.push((entry, new_local_off));
    }

    let cd_offset = offset;
    let mut cd_size = 0u64;
    for (entry, local_off) in &new_cd {
        let name_bytes = entry.name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let need_uncomp64 = entry.uncomp_size >= u64::from(u32::MAX);
        let need_comp64 = entry.comp_size >= u64::from(u32::MAX);
        let need_off64 = *local_off >= u64::from(u32::MAX);
        let need_z64 = need_uncomp64 || need_comp64 || need_off64;

        let mut extra = Vec::with_capacity(entry.extra_no_z64.len() + 28);
        if need_z64 {
            let mut z64_data = Vec::with_capacity(24);
            if need_uncomp64 {
                z64_data.extend_from_slice(&entry.uncomp_size.to_le_bytes());
            }
            if need_comp64 {
                z64_data.extend_from_slice(&entry.comp_size.to_le_bytes());
            }
            if need_off64 {
                z64_data.extend_from_slice(&local_off.to_le_bytes());
            }
            extra.extend_from_slice(&0x0001u16.to_le_bytes());
            extra.extend_from_slice(&(z64_data.len() as u16).to_le_bytes());
            extra.extend_from_slice(&z64_data);
        }
        extra.extend_from_slice(&entry.extra_no_z64);

        let version_needed: u16 = if entry.aes.is_some() {
            51
        } else if need_z64 {
            45
        } else {
            20
        };
        let clean_flags = entry.flags & !0x0008;
        let comp_u32 = if need_comp64 {
            u32::MAX
        } else {
            entry.comp_size as u32
        };
        let uncomp_u32 = if need_uncomp64 {
            u32::MAX
        } else {
            entry.uncomp_size as u32
        };
        let off_u32 = if need_off64 {
            u32::MAX
        } else {
            *local_off as u32
        };

        let mut hdr = [0u8; 46];
        hdr[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
        hdr[4..6].copy_from_slice(&entry.made_by.to_le_bytes());
        hdr[6..8].copy_from_slice(&version_needed.to_le_bytes());
        hdr[8..10].copy_from_slice(&clean_flags.to_le_bytes());
        hdr[10..12].copy_from_slice(&entry.method.to_le_bytes());
        hdr[12..14].copy_from_slice(&entry.dos_time.to_le_bytes());
        hdr[14..16].copy_from_slice(&entry.dos_date.to_le_bytes());
        hdr[16..20].copy_from_slice(&entry.crc32.to_le_bytes());
        hdr[20..24].copy_from_slice(&comp_u32.to_le_bytes());
        hdr[24..28].copy_from_slice(&uncomp_u32.to_le_bytes());
        hdr[28..30].copy_from_slice(&name_len.to_le_bytes());
        hdr[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        hdr[38..42].copy_from_slice(&entry.ext_attrs.to_le_bytes());
        hdr[42..46].copy_from_slice(&off_u32.to_le_bytes());

        out.write_all(&hdr)?;
        out.write_all(name_bytes)?;
        out.write_all(&extra)?;
        cd_size += 46 + name_bytes.len() as u64 + extra.len() as u64;
    }

    let entry_count = new_cd.len() as u64;
    let need_z64_eocd = entry_count >= u64::from(u16::MAX)
        || cd_size >= u64::from(u32::MAX)
        || cd_offset >= u64::from(u32::MAX);
    if need_z64_eocd {
        let z64_eocd_offset = cd_offset + cd_size;
        let mut z64_eocd = [0u8; 56];
        z64_eocd[0..4].copy_from_slice(&0x0606_4b50u32.to_le_bytes());
        z64_eocd[4..12].copy_from_slice(&44u64.to_le_bytes());
        z64_eocd[12..14].copy_from_slice(&ZIP_VERSION_MADE_BY_UNIX.to_le_bytes());
        z64_eocd[14..16].copy_from_slice(&45u16.to_le_bytes());
        z64_eocd[24..32].copy_from_slice(&entry_count.to_le_bytes());
        z64_eocd[32..40].copy_from_slice(&entry_count.to_le_bytes());
        z64_eocd[40..48].copy_from_slice(&cd_size.to_le_bytes());
        z64_eocd[48..56].copy_from_slice(&cd_offset.to_le_bytes());
        out.write_all(&z64_eocd)?;

        let mut locator = [0u8; 20];
        locator[0..4].copy_from_slice(&0x0706_4b50u32.to_le_bytes());
        locator[8..16].copy_from_slice(&z64_eocd_offset.to_le_bytes());
        locator[16..20].copy_from_slice(&1u32.to_le_bytes());
        out.write_all(&locator)?;
    }

    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
    let count_u16 = entry_count.min(u64::from(u16::MAX)) as u16;
    let cd_size_u32 = cd_size.min(u64::from(u32::MAX)) as u32;
    let cd_off_u32 = cd_offset.min(u64::from(u32::MAX)) as u32;
    eocd[8..10].copy_from_slice(&count_u16.to_le_bytes());
    eocd[10..12].copy_from_slice(&count_u16.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size_u32.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_off_u32.to_le_bytes());
    out.write_all(&eocd)?;
    out.flush()?;
    drop(out);
    drop(src);

    replace_archive_atomically(guard, archive_path)
}

/// Rebuilds a `.tar.gz` atomically omitting `excluded`. Every other member is
/// copied byte for byte, so links, owners and extended headers are preserved.
fn repack_tar_gz_excluding(
    archive_path: &Path,
    excluded: &[String],
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let is_excluded = |path: &str| {
        normalize_selected_member(path).is_some_and(|n| entry_matches_selected(&n, excluded))
    };
    let src_file = File::open(archive_path)?;
    let mut tar = TarReader::new(MultiGzDecoder::new(BufReader::with_capacity(
        IO_CHUNK_SIZE,
        src_file,
    )));

    let (tmp_file, guard) = create_repack_file(archive_path)?;
    let mut gz = GzEncoder::new(
        BufWriter::with_capacity(IO_CHUNK_SIZE, tmp_file),
        Compression::fast(),
    );
    let mut io_buf = vec![0u8; IO_CHUNK_SIZE];

    while let Some(entry) = tar.next_entry()? {
        if progress.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let stored = entry.size + entry.padding();
        if is_excluded(&entry.path) {
            skip_exact(&mut tar.inner, stored, &mut io_buf)?;
            continue;
        }
        if entry.kind == b'1' && is_excluded(&entry.link) {
            // The link has no data of its own, so removing its target would lose it.
            return Err(io::Error::other(format!(
                "\"{}\" in the archive depends on a moved file",
                entry.path
            )));
        }
        gz.write_all(&entry.raw)?;
        copy_tar_data(&mut tar.inner, &mut gz, stored, progress, &mut io_buf)?;
    }

    gz.write_all(&[0u8; 1024])?;
    let mut inner = gz.finish()?;
    inner.flush()?;
    drop(inner);
    drop(tar);

    replace_archive_atomically(guard, archive_path)
}

fn repack_sevenz_excluding(
    archive_path: &Path,
    excluded: &[String],
    password: Option<&str>,
    progress: &Arc<OpProgress>,
) -> io::Result<()> {
    let pw = match password {
        Some(p) if !p.is_empty() => Password::new(p),
        _ => Password::empty(),
    };
    let mut reader = ArchiveReader::open(archive_path, pw).map_err(sevenz_err_to_io)?;
    reader.set_thread_count(cpu_worker_count() as u32);

    let (tmp_file, guard) = create_repack_file(archive_path)?;
    let mut writer = ArchiveWriter::new(BufWriter::with_capacity(IO_CHUNK_SIZE, tmp_file))
        .map_err(sevenz_err_to_io)?;
    let lzma2 = Lzma2Options::from_level_mt(5, cpu_worker_count() as u32, 0);
    if let Some(p) = password.filter(|s| !s.is_empty()) {
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(p)).into(),
            lzma2.into(),
        ]);
        writer.set_encrypt_header(true);
    } else {
        writer.set_content_methods(vec![lzma2.into()]);
    }

    // The attributes also hold Unix permissions and mark symlinks.
    let copy_metadata = |kept: ArchiveEntry, entry: &ArchiveEntry| ArchiveEntry {
        has_creation_date: entry.has_creation_date,
        creation_date: entry.creation_date,
        has_last_modified_date: entry.has_last_modified_date,
        last_modified_date: entry.last_modified_date,
        has_access_date: entry.has_access_date,
        access_date: entry.access_date,
        has_windows_attributes: entry.has_windows_attributes,
        windows_attributes: entry.windows_attributes,
        ..kept
    };
    let mut scratch = vec![0u8; IO_CHUNK_SIZE];
    let res = reader.for_each_entries(|entry, stream| {
        if progress.is_cancelled() {
            return Err(sevenz_rust2::Error::Io(
                io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
                "cancelled".into(),
            ));
        }
        if entry.is_anti_item() {
            return Ok(true);
        }
        let is_excluded = normalize_selected_member(entry.name())
            .is_some_and(|n| entry_matches_selected(&n, excluded));
        if is_excluded {
            loop {
                let n = stream.read(&mut scratch)?;
                if n == 0 {
                    break;
                }
            }
            return Ok(true);
        }
        if entry.is_directory() {
            let kept = copy_metadata(ArchiveEntry::new_directory(entry.name()), entry);
            writer.push_archive_entry::<io::Empty>(kept, None)?;
        } else {
            let kept = copy_metadata(ArchiveEntry::new_file(entry.name()), entry);
            writer.push_archive_entry(kept, Some(stream))?;
        }
        Ok(true)
    });
    res.map_err(sevenz_err_to_io)?;
    drop(reader);

    let mut out = writer.finish()?;
    out.flush()?;
    drop(out);

    replace_archive_atomically(guard, archive_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_ARCHIVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "recircles-archive-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validate_archive_name_normalizes_extensions_and_guards_collisions() {
        let root = temp_dir("validate");
        fs::write(root.join("taken.tar.gz"), b"x").unwrap();
        fs::write(root.join("taken.zip"), b"x").unwrap();
        fs::write(root.join("taken.7z"), b"x").unwrap();

        assert!(!ArchiveFormat::TarGz.supports_encryption());
        assert!(ArchiveFormat::Zip.supports_encryption());
        assert!(ArchiveFormat::SevenZ.supports_encryption());

        assert!(validate_archive_name(&root, "", ArchiveFormat::TarGz).is_err());
        assert!(validate_archive_name(&root, "   ", ArchiveFormat::Zip).is_err());
        assert!(validate_archive_name(&root, ".tar.gz", ArchiveFormat::TarGz).is_err());
        assert!(validate_archive_name(&root, ".tgz", ArchiveFormat::TarGz).is_err());
        assert!(validate_archive_name(&root, ".zip", ArchiveFormat::Zip).is_err());
        assert!(validate_archive_name(&root, ".7z", ArchiveFormat::SevenZ).is_err());
        assert!(validate_archive_name(&root, ".", ArchiveFormat::Zip).is_err());
        assert!(validate_archive_name(&root, "..", ArchiveFormat::TarGz).is_err());
        assert!(validate_archive_name(&root, "a/b", ArchiveFormat::Zip).is_err());
        assert!(validate_archive_name(&root, "taken", ArchiveFormat::TarGz).is_err());
        assert!(validate_archive_name(&root, "taken.tar.gz", ArchiveFormat::TarGz).is_err());
        assert!(validate_archive_name(&root, "taken", ArchiveFormat::Zip).is_err());
        assert!(validate_archive_name(&root, "taken.zip", ArchiveFormat::Zip).is_err());
        assert!(validate_archive_name(&root, "taken", ArchiveFormat::SevenZ).is_err());
        assert!(validate_archive_name(&root, "taken.7z", ArchiveFormat::SevenZ).is_err());

        assert_eq!(
            validate_archive_name(&root, "backup", ArchiveFormat::TarGz).unwrap(),
            root.join("backup.tar.gz")
        );
        assert_eq!(
            validate_archive_name(&root, "backup.tar.gz", ArchiveFormat::TarGz).unwrap(),
            root.join("backup.tar.gz")
        );
        assert_eq!(
            validate_archive_name(&root, "backup.tgz", ArchiveFormat::TarGz).unwrap(),
            root.join("backup.tgz")
        );
        assert_eq!(
            validate_archive_name(&root, "backup", ArchiveFormat::Zip).unwrap(),
            root.join("backup.zip")
        );
        assert_eq!(
            validate_archive_name(&root, "backup.zip", ArchiveFormat::Zip).unwrap(),
            root.join("backup.zip")
        );
        assert_eq!(
            validate_archive_name(&root, "backup.ZIP", ArchiveFormat::Zip).unwrap(),
            root.join("backup.ZIP")
        );
        assert_eq!(
            validate_archive_name(&root, "backup", ArchiveFormat::SevenZ).unwrap(),
            root.join("backup.7z")
        );
        assert_eq!(
            validate_archive_name(&root, "backup.7z", ArchiveFormat::SevenZ).unwrap(),
            root.join("backup.7z")
        );
        assert_eq!(
            validate_archive_name(&root, "backup.7Z", ArchiveFormat::SevenZ).unwrap(),
            root.join("backup.7Z")
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inspect_archive_rejects_self_inclusion_and_broken_symlinks() {
        let root = temp_dir("inspect");
        let sub = root.join("folder/nested");
        fs::create_dir_all(&sub).unwrap();
        let broken = root.join("broken_link");
        std::os::unix::fs::symlink(root.join("nonexistent"), &broken).unwrap();

        let err = inspect_archive(&[root.join("folder")], &sub).unwrap_err();
        assert!(err.contains("into itself"), "{err}");

        let err = inspect_archive(&[broken], &root).unwrap_err();
        assert!(err.contains("broken symlink"), "{err}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tar_gz_roundtrips_nested_unicode_long_paths_symlinks_dedupe_and_large_blocks() {
        let root = temp_dir("targz");
        let dir_a = root.join("dir_a");
        let dir_b = root.join("dir_b");
        let out_dir = root.join("out");
        let extract_dir = root.join("extracted");
        fs::create_dir_all(dir_a.join("nested/deep")).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::create_dir_all(&extract_dir).unwrap();

        // Multi-block payload (> 1.2 MiB) so parallel gzip workers compress multiple blocks.
        let big_payload: Vec<u8> = (0..1_300_000usize)
            .map(|i| ((i * 31 + i / 257) & 0xFF) as u8)
            .collect();
        fs::write(dir_a.join("big.bin"), &big_payload).unwrap();
        fs::write(dir_a.join("notes.txt"), b"from A").unwrap();
        fs::write(dir_b.join("notes.txt"), b"from B").unwrap();
        fs::write(dir_a.join("nested/poznámky.txt"), "Ahoj Andrej!".as_bytes()).unwrap();

        let long_name = format!("{}.txt", "x".repeat(130));
        fs::write(dir_a.join("nested/deep").join(&long_name), b"long path ok").unwrap();

        // Symlink to file + symlink loop to parent dir.
        let target_file = root.join("linked_source.txt");
        fs::write(&target_file, b"dereferenced target").unwrap();
        std::os::unix::fs::symlink(&target_file, dir_a.join("nested/link.txt")).unwrap();
        std::os::unix::fs::symlink(&dir_a, dir_a.join("nested/self_loop")).unwrap();

        let archive_path = out_dir.join("bundle.tar.gz");
        let progress = OpProgress::new();
        let sources = vec![
            dir_a.join("notes.txt"),
            dir_b.join("notes.txt"),
            dir_a.join("big.bin"),
            dir_a.join("nested"),
        ];
        let outcome = execute_archive(ArchiveFormat::TarGz, &sources, &archive_path, None, &progress);
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert!(!outcome.cancelled);
        assert_eq!(outcome.completed, 4);
        assert!(archive_path.is_file());

        let snap = progress.snapshot();
        assert_eq!(snap.phase, OpPhase::Executing);
        assert_eq!(snap.done_bytes, snap.total_bytes);
        assert!(snap.total_bytes >= big_payload.len() as u64);

        // Verify with real system `tar -xzf`.
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&extract_dir)
            .status()
            .expect("tar binary should be available");
        assert!(status.success(), "tar -xzf failed");

        assert_eq!(fs::read(extract_dir.join("notes.txt")).unwrap(), b"from A");
        assert_eq!(
            fs::read(extract_dir.join("notes (copy).txt")).unwrap(),
            b"from B"
        );
        assert_eq!(fs::read(extract_dir.join("big.bin")).unwrap(), big_payload);
        assert_eq!(
            fs::read(extract_dir.join("nested/poznámky.txt")).unwrap(),
            "Ahoj Andrej!".as_bytes()
        );
        assert_eq!(
            fs::read(extract_dir.join("nested/deep").join(&long_name)).unwrap(),
            b"long path ok"
        );
        // Symlink was dereferenced into a regular file.
        let extracted_link = extract_dir.join("nested/link.txt");
        assert!(!fs::symlink_metadata(&extracted_link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&extracted_link).unwrap(), b"dereferenced target");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn zip_roundtrips_small_large_precompressed_unicode_dedupe_and_symlinks() {
        let root = temp_dir("zip");
        let dir_a = root.join("dir_a");
        let dir_b = root.join("dir_b");
        let out_dir = root.join("out");
        let extract_dir = root.join("extracted");
        fs::create_dir_all(dir_a.join("empty_sub")).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::create_dir_all(&extract_dir).unwrap();

        // Large file (> ZIP_PARALLEL_MAX_FILE_SIZE = 4 MiB) exercises streaming path & header patching.
        let large_payload: Vec<u8> = (0..4_500_000usize)
            .map(|i| b"ReCircles fast zip stream!\n"[i % 27])
            .collect();
        fs::write(dir_a.join("large.log"), &large_payload).unwrap();
        // Pre-compressed file exercises Stored fast path.
        let png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
        fs::write(dir_a.join("photo.png"), &png_bytes).unwrap();
        fs::write(dir_a.join("poznámky.txt"), "Text s diakritikou".as_bytes()).unwrap();
        fs::write(dir_a.join("dup.txt"), b"first").unwrap();
        fs::write(dir_b.join("dup.txt"), b"second").unwrap();
        let target = root.join("target.txt");
        fs::write(&target, b"followed in zip").unwrap();
        std::os::unix::fs::symlink(&target, dir_a.join("linked.txt")).unwrap();

        let archive_path = out_dir.join("pack.zip");
        let progress = OpProgress::new();
        let sources = vec![
            dir_a.join("large.log"),
            dir_a.join("photo.png"),
            dir_a.join("poznámky.txt"),
            dir_a.join("dup.txt"),
            dir_b.join("dup.txt"),
            dir_a.join("linked.txt"),
            dir_a.join("empty_sub"),
        ];
        let outcome = execute_archive(ArchiveFormat::Zip, &sources, &archive_path, None, &progress);
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert!(!outcome.cancelled);
        assert_eq!(outcome.completed, 7);

        let snap = progress.snapshot();
        assert_eq!(snap.done_bytes, snap.total_bytes);
        assert!(snap.total_bytes >= large_payload.len() as u64);

        // Extract with bsdtar (handles UTF-8 and ZIP64 cleanly).
        let status = Command::new("bsdtar")
            .arg("-xf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&extract_dir)
            .status()
            .expect("bsdtar binary should be available");
        assert!(status.success(), "bsdtar -xf failed");

        assert_eq!(fs::read(extract_dir.join("large.log")).unwrap(), large_payload);
        assert_eq!(fs::read(extract_dir.join("photo.png")).unwrap(), png_bytes);
        assert_eq!(
            fs::read(extract_dir.join("poznámky.txt")).unwrap(),
            "Text s diakritikou".as_bytes()
        );
        assert_eq!(fs::read(extract_dir.join("dup.txt")).unwrap(), b"first");
        assert_eq!(
            fs::read(extract_dir.join("dup (copy).txt")).unwrap(),
            b"second"
        );
        assert_eq!(
            fs::read(extract_dir.join("linked.txt")).unwrap(),
            b"followed in zip"
        );
        assert!(extract_dir.join("empty_sub").is_dir());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelling_archive_removes_temp_file_and_leaves_no_output() {
        let root = temp_dir("cancel");
        let src = root.join("file.txt");
        fs::write(&src, b"hello").unwrap();
        let archive_path = root.join("out.tar.gz");

        let progress = OpProgress::new();
        progress.request_cancel();
        let outcome = execute_archive(ArchiveFormat::TarGz, &[src], &archive_path, None, &progress);
        assert!(outcome.cancelled);
        assert!(!archive_path.exists());

        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "temp file must be cleaned up on cancel");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn encrypted_zip_roundtrips_small_large_precompressed_and_rejects_wrong_password() {
        let root = temp_dir("zip-enc");
        let src_dir = root.join("src");
        let out_dir = root.join("out");
        let extract_dir = root.join("extracted");
        let wrong_dir = root.join("wrong");
        fs::create_dir_all(src_dir.join("sub")).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::create_dir_all(&extract_dir).unwrap();
        fs::create_dir_all(&wrong_dir).unwrap();

        let large_payload: Vec<u8> = (0..4_300_000usize)
            .map(|i| b"Encrypted ZIP AES-256 stream!\n"[i % 30])
            .collect();
        fs::write(src_dir.join("large.log"), &large_payload).unwrap();
        let png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 9, 8, 7, 6];
        fs::write(src_dir.join("photo.png"), &png_bytes).unwrap();
        fs::write(src_dir.join("sub/poznámky.txt"), "Tajné dáta!".as_bytes()).unwrap();

        let archive_path = out_dir.join("secret.zip");
        let progress = OpProgress::new();
        let outcome = execute_archive(
            ArchiveFormat::Zip,
            &[
                src_dir.join("large.log"),
                src_dir.join("photo.png"),
                src_dir.join("sub"),
            ],
            &archive_path,
            Some("hunter2-test-pw"),
            &progress,
        );
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert!(!outcome.cancelled);
        assert_eq!(outcome.completed, 3);

        // Wrong password must fail extraction.
        let bad = Command::new("7z")
            .args(["x", "-y", "-pwrong-pw"])
            .arg(format!("-o{}", wrong_dir.display()))
            .arg(&archive_path)
            .output()
            .expect("7z binary should be available");
        assert!(!bad.status.success(), "7z should reject wrong ZIP password");

        // Correct password must extract byte-for-byte identically.
        let ok = Command::new("7z")
            .args(["x", "-y", "-phunter2-test-pw"])
            .arg(format!("-o{}", extract_dir.display()))
            .arg(&archive_path)
            .output()
            .expect("7z binary should be available");
        assert!(
            ok.status.success(),
            "7z failed to extract encrypted zip: {}",
            String::from_utf8_lossy(&ok.stderr)
        );

        assert_eq!(fs::read(extract_dir.join("large.log")).unwrap(), large_payload);
        assert_eq!(fs::read(extract_dir.join("photo.png")).unwrap(), png_bytes);
        assert_eq!(
            fs::read(extract_dir.join("sub/poznámky.txt")).unwrap(),
            "Tajné dáta!".as_bytes()
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sevenz_roundtrips_plain_and_encrypted_with_header_encryption() {
        let root = temp_dir("sevenz");
        let src_dir = root.join("src");
        let out_dir = root.join("out");
        let plain_ext = root.join("plain_ext");
        let enc_ext = root.join("enc_ext");
        let bad_ext = root.join("bad_ext");
        fs::create_dir_all(src_dir.join("nested")).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::create_dir_all(&plain_ext).unwrap();
        fs::create_dir_all(&enc_ext).unwrap();
        fs::create_dir_all(&bad_ext).unwrap();

        let data: Vec<u8> = (0..120_000usize).map(|i| ((i * 17) & 0xFF) as u8).collect();
        fs::write(src_dir.join("blob.bin"), &data).unwrap();
        fs::write(src_dir.join("nested/poznámky.txt"), "7z funguje!".as_bytes()).unwrap();

        // Plain .7z
        let plain_path = out_dir.join("plain.7z");
        let progress = OpProgress::new();
        let outcome = execute_archive(
            ArchiveFormat::SevenZ,
            &[src_dir.join("blob.bin"), src_dir.join("nested")],
            &plain_path,
            None,
            &progress,
        );
        assert_eq!(outcome.error_count, 0, "{:?}", outcome.first_error);
        assert_eq!(outcome.completed, 2);

        let ok = Command::new("7z")
            .args(["x", "-y"])
            .arg(format!("-o{}", plain_ext.display()))
            .arg(&plain_path)
            .output()
            .expect("7z binary should be available");
        assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
        assert_eq!(fs::read(plain_ext.join("blob.bin")).unwrap(), data);
        assert_eq!(
            fs::read(plain_ext.join("nested/poznámky.txt")).unwrap(),
            "7z funguje!".as_bytes()
        );

        // Encrypted .7z (AES-256 + encrypted headers)
        let enc_path = out_dir.join("secret.7z");
        let progress_enc = OpProgress::new();
        let outcome_enc = execute_archive(
            ArchiveFormat::SevenZ,
            &[src_dir.join("blob.bin"), src_dir.join("nested")],
            &enc_path,
            Some("sevenz-secret-42"),
            &progress_enc,
        );
        assert_eq!(outcome_enc.error_count, 0, "{:?}", outcome_enc.first_error);
        assert_eq!(outcome_enc.completed, 2);

        // Wrong password must fail even listing/extracting.
        let bad = Command::new("7z")
            .args(["x", "-y", "-pwrong-pass"])
            .arg(format!("-o{}", bad_ext.display()))
            .arg(&enc_path)
            .output()
            .expect("7z binary should be available");
        assert!(!bad.status.success(), "7z must reject wrong password");

        // Correct password must extract identically.
        let ok_enc = Command::new("7z")
            .args(["x", "-y", "-psevenz-secret-42"])
            .arg(format!("-o{}", enc_ext.display()))
            .arg(&enc_path)
            .output()
            .expect("7z binary should be available");
        assert!(
            ok_enc.status.success(),
            "{}",
            String::from_utf8_lossy(&ok_enc.stderr)
        );
        assert_eq!(fs::read(enc_ext.join("blob.bin")).unwrap(), data);
        assert_eq!(
            fs::read(enc_ext.join("nested/poznámky.txt")).unwrap(),
            "7z funguje!".as_bytes()
        );

        // Reject encryption on .tar.gz and empty passwords.
        let rejected_tar = execute_archive(
            ArchiveFormat::TarGz,
            &[src_dir.join("blob.bin")],
            &out_dir.join("nope.tar.gz"),
            Some("pw"),
            &OpProgress::new(),
        );
        assert_eq!(rejected_tar.error_count, 1);
        assert!(!out_dir.join("nope.tar.gz").exists());

        let rejected_empty = execute_archive(
            ArchiveFormat::Zip,
            &[src_dir.join("blob.bin")],
            &out_dir.join("empty_pw.zip"),
            Some(""),
            &OpProgress::new(),
        );
        assert_eq!(rejected_empty.error_count, 1);
        assert!(!out_dir.join("empty_pw.zip").exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sanitize_archive_rel_path_blocks_zip_slip_and_normalizes_separators() {
        assert_eq!(sanitize_archive_rel_path("../evil.txt"), None);
        assert_eq!(sanitize_archive_rel_path("a/../../evil.txt"), None);
        assert_eq!(sanitize_archive_rel_path("a\\..\\..\\evil.txt"), None);
        assert_eq!(sanitize_archive_rel_path("bad\0name"), None);
        assert_eq!(sanitize_archive_rel_path("/"), None);
        assert_eq!(sanitize_archive_rel_path("."), None);
        assert_eq!(
            sanitize_archive_rel_path("/leading/dir/file.txt"),
            Some(PathBuf::from("leading/dir/file.txt"))
        );
        assert_eq!(
            sanitize_archive_rel_path("win\\sub\\note.txt"),
            Some(PathBuf::from("win/sub/note.txt"))
        );
    }

    #[test]
    fn extract_roundtrips_targz_plain_and_encrypted_zip_and_7z_and_preserves_existing() {
        let root = temp_dir("extract-all");
        let src_dir = root.join("src");
        let out_dir = root.join("out");
        fs::create_dir_all(src_dir.join("nested")).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let payload = b"ReCircles dearchive test payload!\n".repeat(4000);
        fs::write(src_dir.join("hello.txt"), &payload).unwrap();
        fs::write(src_dir.join("nested/poznámky.txt"), "Obsah archívu".as_bytes()).unwrap();

        // 1. Create & extract .tar.gz into subfolder + verify collision-safe Extract Here.
        let tgz = out_dir.join("bundle.tar.gz");
        let arc = execute_archive(
            ArchiveFormat::TarGz,
            &[src_dir.join("hello.txt"), src_dir.join("nested")],
            &tgz,
            None,
            &OpProgress::new(),
        );
        assert_eq!(arc.error_count, 0, "{:?}", arc.first_error);

        let info = inspect_extract(&tgz).unwrap();
        assert_eq!(info.format, ArchiveFormat::TarGz);
        assert!(!info.encrypted);
        assert_eq!(info.folder_stem, "bundle");

        let ext = execute_extract(
            ArchiveFormat::TarGz,
            &tgz,
            &out_dir,
            ExtractTarget::Subfolder,
            None,
            &OpProgress::new(),
        );
        assert_eq!(ext.error_count, 0, "{:?}", ext.first_error);
        assert_eq!(fs::read(out_dir.join("bundle/hello.txt")).unwrap(), payload);
        assert_eq!(
            fs::read(out_dir.join("bundle/nested/poznámky.txt")).unwrap(),
            "Obsah archívu".as_bytes()
        );

        // Extract Here preserves an existing file via `(copy)` suffix.
        let here_dir = root.join("here");
        fs::create_dir_all(&here_dir).unwrap();
        fs::write(here_dir.join("hello.txt"), b"original user file").unwrap();
        let ext_here = execute_extract(
            ArchiveFormat::TarGz,
            &tgz,
            &here_dir,
            ExtractTarget::Here,
            None,
            &OpProgress::new(),
        );
        assert_eq!(ext_here.error_count, 0, "{:?}", ext_here.first_error);
        assert_eq!(
            fs::read(here_dir.join("hello.txt")).unwrap(),
            b"original user file"
        );
        assert_eq!(
            fs::read(here_dir.join("hello (copy).txt")).unwrap(),
            payload
        );

        // 2. Encrypted .zip (WinZip AES-256) inspect + password verify + extract.
        let enc_zip = out_dir.join("vault.zip");
        let zip_arc = execute_archive(
            ArchiveFormat::Zip,
            &[src_dir.join("hello.txt"), src_dir.join("nested")],
            &enc_zip,
            Some("zip-pass-123"),
            &OpProgress::new(),
        );
        assert_eq!(zip_arc.error_count, 0, "{:?}", zip_arc.first_error);

        let zip_info = inspect_extract(&enc_zip).unwrap();
        assert_eq!(zip_info.format, ArchiveFormat::Zip);
        assert!(zip_info.encrypted);
        assert!(verify_extract_password(ArchiveFormat::Zip, &enc_zip, "wrong").is_err());
        assert!(verify_extract_password(ArchiveFormat::Zip, &enc_zip, "zip-pass-123").is_ok());

        let zip_ext = execute_extract(
            ArchiveFormat::Zip,
            &enc_zip,
            &out_dir,
            ExtractTarget::Subfolder,
            Some("zip-pass-123"),
            &OpProgress::new(),
        );
        assert_eq!(zip_ext.error_count, 0, "{:?}", zip_ext.first_error);
        assert_eq!(fs::read(out_dir.join("vault/hello.txt")).unwrap(), payload);
        assert_eq!(
            fs::read(out_dir.join("vault/nested/poznámky.txt")).unwrap(),
            "Obsah archívu".as_bytes()
        );

        // 3. Encrypted .7z (AES-256 + encrypted headers) inspect + verify + extract.
        let enc_7z = out_dir.join("secret.7z");
        let sz_arc = execute_archive(
            ArchiveFormat::SevenZ,
            &[src_dir.join("hello.txt"), src_dir.join("nested")],
            &enc_7z,
            Some("7z-pass-456"),
            &OpProgress::new(),
        );
        assert_eq!(sz_arc.error_count, 0, "{:?}", sz_arc.first_error);

        let sz_info = inspect_extract(&enc_7z).unwrap();
        assert_eq!(sz_info.format, ArchiveFormat::SevenZ);
        assert!(sz_info.encrypted);
        assert!(verify_extract_password(ArchiveFormat::SevenZ, &enc_7z, "wrong").is_err());
        assert!(verify_extract_password(ArchiveFormat::SevenZ, &enc_7z, "7z-pass-456").is_ok());

        let sz_ext = execute_extract(
            ArchiveFormat::SevenZ,
            &enc_7z,
            &out_dir,
            ExtractTarget::Subfolder,
            Some("7z-pass-456"),
            &OpProgress::new(),
        );
        assert_eq!(sz_ext.error_count, 0, "{:?}", sz_ext.first_error);
        assert_eq!(fs::read(out_dir.join("secret/hello.txt")).unwrap(), payload);
        assert_eq!(
            fs::read(out_dir.join("secret/nested/poznámky.txt")).unwrap(),
            "Obsah archívu".as_bytes()
        );

        // 4. Cancelling subfolder extraction leaves no leftover folder behind.
        let cancel_dir = root.join("cancel_dst");
        fs::create_dir_all(&cancel_dir).unwrap();
        let prog = OpProgress::new();
        prog.request_cancel();
        let cancelled = execute_extract(
            ArchiveFormat::TarGz,
            &tgz,
            &cancel_dir,
            ExtractTarget::Subfolder,
            None,
            &prog,
        );
        assert!(cancelled.cancelled);
        assert!(!cancel_dir.join("bundle").exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn list_copy_and_cut_members_work_across_targz_encrypted_zip_and_encrypted_7z() {
        let root = temp_dir("browse-copy-cut");
        let src = root.join("src");
        let out = root.join("out");
        fs::create_dir_all(src.join("docs/sub")).unwrap();
        fs::create_dir_all(&out).unwrap();

        fs::write(src.join("keep.txt"), b"stay in archive").unwrap();
        fs::write(src.join("docs/readme.md"), b"hello docs").unwrap();
        fs::write(src.join("docs/sub/deep.txt"), b"deep content").unwrap();

        let cases: &[(&str, ArchiveFormat, Option<&str>)] = &[
            ("pack.tar.gz", ArchiveFormat::TarGz, None),
            ("pack.zip", ArchiveFormat::Zip, Some("zip-secret")),
            ("pack.7z", ArchiveFormat::SevenZ, Some("7z-secret")),
        ];

        for &(filename, format, pw) in cases {
            let arc_path = out.join(filename);
            let created = execute_archive(
                format,
                &[src.join("keep.txt"), src.join("docs")],
                &arc_path,
                pw,
                &OpProgress::new(),
            );
            assert_eq!(created.error_count, 0, "{filename}: {:?}", created.first_error);

            // Listing: ZIP lists without password; 7z with encrypted headers needs password.
            let info = inspect_extract(&arc_path).unwrap();
            assert_eq!(info.encrypted, pw.is_some(), "{filename}");
            assert_eq!(
                info.encrypted_headers,
                format == ArchiveFormat::SevenZ && pw.is_some(),
                "{filename}"
            );
            let list_pw = if info.encrypted_headers { pw } else { None };
            let tree = list_archive_entries(format, &arc_path, list_pw).unwrap();
            let root_kids = children_at_subdir(&tree, "", "");
            assert_eq!(
                root_kids.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
                vec!["docs", "keep.txt"],
                "{filename}"
            );
            assert!(root_kids[0].is_dir);
            let docs_kids = children_at_subdir(&tree, "docs", "");
            assert_eq!(
                docs_kids.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
                vec!["docs/sub", "docs/readme.md"],
                "{filename}"
            );

            // Copy a nested file out: lands directly at dest/deep.txt and keeps archive intact.
            let copy_dst = root.join(format!("copy_{filename}"));
            fs::create_dir_all(&copy_dst).unwrap();
            let copied = execute_extract_selected(
                format,
                &arc_path,
                &copy_dst,
                &["docs/sub/deep.txt".into()],
                false,
                pw,
                &OpProgress::new(),
            );
            assert_eq!(copied.error_count, 0, "{filename}: {:?}", copied.first_error);
            assert_eq!(fs::read(copy_dst.join("deep.txt")).unwrap(), b"deep content");
            let after_copy = list_archive_entries(format, &arc_path, pw).unwrap();
            assert!(after_copy.iter().any(|e| e.path == "docs/sub/deep.txt"));

            // Cut the whole `docs` folder out: lands at dest/docs/... and is removed from archive.
            let cut_dst = root.join(format!("cut_{filename}"));
            fs::create_dir_all(&cut_dst).unwrap();
            let cut_res = execute_extract_selected(
                format,
                &arc_path,
                &cut_dst,
                &["docs".into()],
                true,
                pw,
                &OpProgress::new(),
            );
            assert_eq!(cut_res.error_count, 0, "{filename}: {:?}", cut_res.first_error);
            assert_eq!(fs::read(cut_dst.join("docs/readme.md")).unwrap(), b"hello docs");
            assert_eq!(
                fs::read(cut_dst.join("docs/sub/deep.txt")).unwrap(),
                b"deep content"
            );

            // Verify `docs` is gone and `keep.txt` still extracts cleanly with the same password.
            let after_cut = list_archive_entries(format, &arc_path, pw).unwrap();
            assert_eq!(
                after_cut.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
                vec!["keep.txt"],
                "{filename}"
            );
            let verify_dst = root.join(format!("verify_{filename}"));
            fs::create_dir_all(&verify_dst).unwrap();
            let verify_ext = execute_extract(
                format,
                &arc_path,
                &verify_dst,
                ExtractTarget::Here,
                pw,
                &OpProgress::new(),
            );
            assert_eq!(
                verify_ext.error_count, 0,
                "{filename}: {:?}",
                verify_ext.first_error
            );
            assert_eq!(
                fs::read(verify_dst.join("keep.txt")).unwrap(),
                b"stay in archive"
            );
            assert!(!verify_dst.join("docs").exists());
        }

        fs::remove_dir_all(root).unwrap();
    }

    fn system_tar(args: &[&str]) -> String {
        let out = std::process::Command::new("tar").args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn linked_tar_gz(root: &Path, format: &str) -> PathBuf {
        let app = root.join("src/app");
        fs::create_dir_all(app.join("sub")).unwrap();
        fs::write(app.join("a-real.txt"), b"shared").unwrap();
        fs::hard_link(app.join("a-real.txt"), app.join("b-hard.txt")).unwrap();
        fs::write(app.join("move-me.txt"), b"moved").unwrap();
        fs::write(app.join("n".repeat(140)), b"long name").unwrap();
        std::os::unix::fs::symlink("../a-real.txt", app.join("sub/link")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", app.join("outside")).unwrap();
        let arc = root.join("linked.tar.gz");
        system_tar(&[
            &format!("--format={format}"),
            "--sort=name",
            "-C",
            root.join("src").to_str().unwrap(),
            "-czf",
            arc.to_str().unwrap(),
            "app",
        ]);
        fs::set_permissions(&arc, fs::Permissions::from_mode(0o600)).unwrap();
        arc
    }

    #[test]
    fn cutting_from_tar_gz_keeps_every_other_member_and_permissions() {
        for format in ["gnu", "pax"] {
            let root = temp_dir("cut-links");
            let arc = linked_tar_gz(&root, format);
            let out = root.join("out");
            fs::create_dir_all(&out).unwrap();
            let before = system_tar(&["-tvzf", arc.to_str().unwrap()]);
            let cut = |member: &str| {
                execute_extract_selected(
                    ArchiveFormat::TarGz,
                    &arc,
                    &out,
                    &[member.into()],
                    true,
                    None,
                    &OpProgress::new(),
                )
            };

            let moved = cut("app/move-me.txt");
            assert_eq!(moved.error_count, 0, "{:?}", moved.first_error);
            let after = system_tar(&["-tvzf", arc.to_str().unwrap()]);
            let expected: Vec<&str> = before
                .lines()
                .filter(|l| !l.ends_with("app/move-me.txt"))
                .collect();
            assert_eq!(after.lines().collect::<Vec<_>>(), expected, "{format}");
            assert_eq!(fs::metadata(&arc).unwrap().permissions().mode() & 0o777, 0o600);

            // The hard link needs this file's data, and this link points outside.
            for member in ["app/a-real.txt", "app/outside"] {
                let refused = cut(member);
                assert_eq!(refused.error_count, 1, "{format} {member}");
                assert_eq!(system_tar(&["-tvzf", arc.to_str().unwrap()]), after);
            }

            // Moving only the hard link still yields its contents.
            let moved = cut("app/b-hard.txt");
            assert_eq!(moved.error_count, 0, "{:?}", moved.first_error);
            assert_eq!(fs::read(out.join("b-hard.txt")).unwrap(), b"shared");
            assert!(system_tar(&["-tzf", arc.to_str().unwrap()]).contains("app/a-real.txt"));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn extracting_tar_gz_restores_safe_links_and_reports_the_rest() {
        let root = temp_dir("extract-links");
        let arc = linked_tar_gz(&root, "pax");
        let listed = list_archive_entries(ArchiveFormat::TarGz, &arc, None).unwrap();
        assert!(listed.iter().any(|e| e.path == "app/sub/link" && !e.is_dir));

        let result = execute_extract(
            ArchiveFormat::TarGz,
            &arc,
            &root,
            ExtractTarget::Subfolder,
            None,
            &OpProgress::new(),
        );
        assert_eq!(result.error_count, 1);
        assert!(result.first_error.unwrap().starts_with("Skipped 1 "));
        let app = root.join("linked/app");
        assert_eq!(fs::read(app.join("b-hard.txt")).unwrap(), b"shared");
        assert_eq!(fs::read_link(app.join("sub/link")).unwrap(), Path::new("../a-real.txt"));
        assert_eq!(fs::read(app.join("sub/link")).unwrap(), b"shared");
        assert!(fs::symlink_metadata(app.join("outside")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn chained_symlinks_cannot_lead_outside_the_extraction_folder() {
        assert!(symlink_stays_inside(Path::new("a/b"), "../c"));
        assert!(!symlink_stays_inside(Path::new("a/b"), "../../c"));
        assert!(!symlink_stays_inside(Path::new("a"), "/etc"));

        let root = temp_dir("chained-links");
        let src = root.join("src");
        fs::create_dir_all(src.join("a/b/c")).unwrap();
        std::os::unix::fs::symlink("../../..", src.join("a/b/c/up")).unwrap();
        std::os::unix::fs::symlink("a/b/c/up/..", src.join("escape")).unwrap();
        let arc = root.join("chain.tar.gz");
        system_tar(&[
            "-C",
            src.to_str().unwrap(),
            "-czf",
            arc.to_str().unwrap(),
            "a",
            "escape",
        ]);
        let result = execute_extract(
            ArchiveFormat::TarGz,
            &arc,
            &root,
            ExtractTarget::Subfolder,
            None,
            &OpProgress::new(),
        );
        assert_eq!(result.error_count, 1);
        assert!(fs::symlink_metadata(root.join("chain/a/b/c/up")).is_ok());
        assert!(fs::symlink_metadata(root.join("chain/escape")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cutting_from_zip_and_7z_keeps_permissions_and_7z_attributes() {
        let root = temp_dir("cut-metadata");
        let src = root.join("src");
        let out = root.join("out");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        fs::write(src.join("move.txt"), b"move").unwrap();

        let zip = root.join("a.zip");
        let made = execute_archive(
            ArchiveFormat::Zip,
            &[src.join("keep.txt"), src.join("move.txt")],
            &zip,
            None,
            &OpProgress::new(),
        );
        assert_eq!(made.error_count, 0);
        let sevenz = root.join("a.7z");
        let mut writer = ArchiveWriter::new(File::create(&sevenz).unwrap()).unwrap();
        for name in ["keep.txt", "move.txt"] {
            let mut entry = ArchiveEntry::new_file(name);
            entry.has_windows_attributes = true;
            entry.windows_attributes = (0o100755 << 16) | 0x8020;
            writer
                .push_archive_entry(entry, Some(name.as_bytes()))
                .unwrap();
        }
        writer.finish().unwrap();

        for (format, arc) in [(ArchiveFormat::Zip, &zip), (ArchiveFormat::SevenZ, &sevenz)] {
            fs::set_permissions(arc, fs::Permissions::from_mode(0o600)).unwrap();
            let moved = execute_extract_selected(
                format,
                arc,
                &out,
                &["move.txt".into()],
                true,
                None,
                &OpProgress::new(),
            );
            assert_eq!(moved.error_count, 0, "{:?}", moved.first_error);
            assert_eq!(fs::metadata(arc).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let kept = Archive::open(&sevenz).unwrap().files;
        assert_eq!(kept.len(), 1);
        assert!(kept[0].has_windows_attributes);
        assert_eq!(kept[0].windows_attributes, (0o100755 << 16) | 0x8020);
        fs::remove_dir_all(root).unwrap();
    }
}
