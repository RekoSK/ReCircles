//! Discovery and mounting of connected USB drives and hard-drive partitions.
//!
//! Uses `lsblk --bytes --json` so both mounted and unmounted physical storage
//! volumes are discovered without requiring GVFS, while filtering out OS/root,
//! EFI, swap, recovery, loop, and zram devices.
use crate::file_ops::format_bytes;
use serde::{Deserialize, Deserializer};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum DriveKind {
    Usb,
    HardDrive,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriveEntry {
    /// Block device path, e.g. `/dev/sdb1` or `/dev/nvme0n1p2`.
    pub device: PathBuf,
    /// User-facing label (volume label, mount folder, partition label, model, or size).
    pub label: String,
    /// Mounted filesystem path if currently mounted, e.g. `/run/media/reko/USB`.
    pub mountpoint: Option<PathBuf>,
    /// Partition/volume size in bytes, if reported.
    pub size_bytes: u64,
    /// Filesystem type if reported (e.g. `ext4`, `ntfs`, `exfat`, `vfat`).
    pub fstype: Option<String>,
    /// USB/removable storage vs internal/external hard drive or SSD.
    pub kind: DriveKind,
    /// True if removable or hotplug (USB sticks, SD cards, external enclosures).
    pub removable: bool,
}

impl DriveEntry {
    pub fn is_mounted(&self) -> bool {
        self.mountpoint.is_some()
    }

    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if let Some(mount) = &self.mountpoint {
            parts.push(mount.to_string_lossy().into_owned());
            if self.size_bytes > 0 {
                parts.push(format_bytes(self.size_bytes));
            }
            parts.push("Right-click to unmount".into());
        } else {
            if self.size_bytes > 0 {
                parts.push(format_bytes(self.size_bytes));
            }
            if let Some(fs) = self.fstype.as_deref().filter(|s| !s.is_empty()) {
                parts.push(fs.to_uppercase());
            }
            parts.push("Click to mount".into());
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Deserialize)]
struct LsblkOutput {
    #[serde(default)]
    blockdevices: Vec<LsblkDevice>,
}

#[derive(Debug, Deserialize)]
struct LsblkDevice {
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    partlabel: Option<String>,
    #[serde(default)]
    mountpoint: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default, deserialize_with = "de_flex_bool")]
    rm: bool,
    #[serde(default, deserialize_with = "de_flex_bool")]
    hotplug: bool,
    #[serde(default)]
    tran: Option<String>,
    #[serde(default, rename = "type")]
    dev_type: Option<String>,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(default, deserialize_with = "de_flex_u64")]
    size: u64,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    parttype: Option<String>,
    #[serde(default)]
    children: Vec<LsblkDevice>,
}

fn de_flex_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum FlexBool {
        Bool(bool),
        Int(u64),
        Str(String),
        Null,
    }
    Ok(match Option::<FlexBool>::deserialize(deserializer)? {
        Some(FlexBool::Bool(b)) => b,
        Some(FlexBool::Int(n)) => n != 0,
        Some(FlexBool::Str(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true"),
        Some(FlexBool::Null) | None => false,
    })
}

fn de_flex_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum FlexU64 {
        Int(u64),
        Str(String),
        Null,
    }
    Ok(match Option::<FlexU64>::deserialize(deserializer)? {
        Some(FlexU64::Int(n)) => n,
        Some(FlexU64::Str(s)) => s.trim().parse().unwrap_or(0),
        Some(FlexU64::Null) | None => 0,
    })
}

#[derive(Clone, Default)]
struct InheritedDisk {
    tran: Option<String>,
    model: Option<String>,
    rm: bool,
    hotplug: bool,
}

fn clean_opt(s: Option<&str>) -> Option<String> {
    let trimmed = s?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_virtual_disk(dev: &LsblkDevice) -> bool {
    let ty = dev.dev_type.as_deref().unwrap_or("");
    if matches!(ty, "loop" | "zram") {
        return true;
    }
    dev.name.starts_with("loop")
        || dev.name.starts_with("zram")
        || dev.name.starts_with("ram")
        || dev.name.starts_with("nbd")
        || dev.name.starts_with("fd")
}

fn is_system_mountpoint(mp: &str) -> bool {
    if mp == "[SWAP]" {
        return true;
    }
    if matches!(
        mp,
        "/"
            | "/boot"
            | "/boot/efi"
            | "/efi"
            | "/home"
            | "/var"
            | "/usr"
            | "/etc"
            | "/opt"
            | "/srv"
            | "/tmp"
            | "/nix"
            | "/snap"
            | "/.snapshots"
            | "/run"
            | "/run/lock"
            | "/run/shm"
    ) {
        return true;
    }
    const SYSTEM_PREFIXES: &[&str] = &[
        "/boot/",
        "/efi/",
        "/var/",
        "/usr/",
        "/etc/",
        "/sys/",
        "/proc/",
        "/dev/",
        "/snap/",
        "/nix/",
    ];
    SYSTEM_PREFIXES.iter().any(|prefix| mp.starts_with(prefix))
}

fn is_container_or_non_user_fstype(fs: &str) -> bool {
    matches!(
        fs.to_ascii_lowercase().as_str(),
        "swap"
            | "lvm2_member"
            | "linux_raid_member"
            | "crypto_luks"
            | "bitlocker"
            | "zfs_member"
            | "bcache"
            | "dm_snapshot_cow"
            | "squashfs"
    )
}

fn is_system_parttype(parttype: &str) -> bool {
    let normalized = parttype.trim().to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        // GPT: EFI System Partition
        "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
        // GPT: BIOS boot partition
        | "21686148-6449-6e6f-744e-656564454649"
        // GPT: Microsoft Reserved (MSR)
        | "e3c9e316-0b5c-4db8-817d-f92df00215ae"
        // GPT: Windows Recovery Environment
        | "de94bba4-06d1-4d40-a16a-bfd50179d6ac"
        // GPT: Linux swap
        | "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f"
        // GPT: Linux extended boot (/boot)
        | "bc13c2ff-59e6-4262-a352-b275fd6f7172"
        // MBR: EFI, Linux swap, Windows Recovery
        | "0xef"
        | "0x82"
        | "0x27"
    )
}

fn is_reserved_label(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "efi"
            | "esp"
            | "efi system partition"
            | "microsoft reserved partition"
            | "system reserved"
            | "recovery"
            | "winre"
            | "winre_drv"
    )
}

fn is_generic_partlabel(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "basic data partition"
            | "microsoft basic data"
            | "linux filesystem"
            | "linux data"
            | "primary"
            | "data"
            | "main data partition"
    )
}

fn collect_mountpoints(dev: &LsblkDevice) -> Vec<String> {
    let mut out = Vec::new();
    for mp in dev.mountpoints.iter().flatten() {
        let trimmed = mp.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    if let Some(mp) = dev.mountpoint.as_deref().map(str::trim)
        && !mp.is_empty()
        && !out.iter().any(|existing| existing == mp)
    {
        out.push(mp.to_owned());
    }
    out
}

fn pick_best_mountpoint(mountpoints: &[String]) -> Option<PathBuf> {
    mountpoints
        .iter()
        .find(|mp| mp.starts_with("/run/media/") || mp.starts_with("/media/") || mp.starts_with("/mnt/"))
        .or_else(|| mountpoints.first())
        .map(PathBuf::from)
}

fn pick_label(
    dev: &LsblkDevice,
    mountpoint: Option<&Path>,
    model: Option<&str>,
    kind: DriveKind,
) -> String {
    if let Some(label) = clean_opt(dev.label.as_deref()) {
        return label;
    }
    if let Some(mp) = mountpoint
        && let Some(name) = mp.file_name().and_then(|n| n.to_str())
        && !name.trim().is_empty()
    {
        return name.trim().to_owned();
    }
    if let Some(partlabel) = clean_opt(dev.partlabel.as_deref())
        && !is_generic_partlabel(&partlabel)
    {
        return partlabel;
    }
    if let Some(model) = model
        && !model.is_empty()
    {
        return model.to_owned();
    }
    if dev.size > 0 {
        let prefix = match kind {
            DriveKind::Usb => "USB",
            DriveKind::HardDrive => "Drive",
        };
        return format!("{prefix} {}", format_bytes(dev.size));
    }
    dev.name.clone()
}

fn collect_device(dev: &LsblkDevice, parent: &InheritedDisk, out: &mut Vec<DriveEntry>) {
    if is_virtual_disk(dev) {
        return;
    }
    let inherited = InheritedDisk {
        tran: clean_opt(dev.tran.as_deref()).or_else(|| parent.tran.clone()),
        model: clean_opt(dev.model.as_deref()).or_else(|| parent.model.clone()),
        rm: dev.rm || parent.rm,
        hotplug: dev.hotplug || parent.hotplug,
    };

    if !dev.children.is_empty() {
        for child in &dev.children {
            collect_device(child, &inherited, out);
        }
        return;
    }

    let mountpoints = collect_mountpoints(dev);
    if mountpoints.iter().any(|mp| is_system_mountpoint(mp)) {
        return;
    }

    let fstype = clean_opt(dev.fstype.as_deref());
    if let Some(fs) = fstype.as_deref()
        && is_container_or_non_user_fstype(fs)
    {
        return;
    }

    let mountpoint = pick_best_mountpoint(&mountpoints);
    // Skip empty/unformatted partitions or optical trays with no media.
    if fstype.is_none() && mountpoint.is_none() {
        return;
    }

    if let Some(pt) = dev.parttype.as_deref()
        && is_system_parttype(pt)
    {
        return;
    }

    let tran_lower = inherited
        .tran
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let removable = inherited.rm
        || inherited.hotplug
        || matches!(tran_lower.as_str(), "usb" | "mmc" | "firewire");
    let kind = if removable {
        DriveKind::Usb
    } else {
        DriveKind::HardDrive
    };

    // Hide non-removable reserved/EFI/recovery volumes that aren't explicitly mounted by the user.
    if !removable && mountpoint.is_none() {
        if dev.label.as_deref().is_some_and(is_reserved_label)
            || dev.partlabel.as_deref().is_some_and(is_reserved_label)
        {
            return;
        }
        // Small unmounted FAT/vfat partitions on internal disks are almost always EFI/ESP/boot.
        const SMALL_INTERNAL_FAT_MAX: u64 = 1200 * 1024 * 1024;
        if fstype
            .as_deref()
            .is_some_and(|fs| fs.eq_ignore_ascii_case("vfat") || fs.eq_ignore_ascii_case("fat32"))
            && dev.size > 0
            && dev.size <= SMALL_INTERNAL_FAT_MAX
        {
            return;
        }
    }

    let device = dev
        .path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/dev/{}", dev.name)));
    let label = pick_label(dev, mountpoint.as_deref(), inherited.model.as_deref(), kind);

    out.push(DriveEntry {
        device,
        label,
        mountpoint,
        size_bytes: dev.size,
        fstype,
        kind,
        removable,
    });
}

pub fn parse_lsblk_json(json: &str) -> Result<Vec<DriveEntry>, String> {
    let parsed: LsblkOutput =
        serde_json::from_str(json).map_err(|err| format!("Could not parse lsblk output: {err}"))?;
    let mut entries = Vec::new();
    let root = InheritedDisk::default();
    for dev in &parsed.blockdevices {
        collect_device(dev, &root, &mut entries);
    }

    // Deduplicate by device path just in case.
    let mut seen = HashSet::new();
    entries.retain(|d| seen.insert(d.device.clone()));

    // USB/removable first, then mounted before unmounted, then alphabetical.
    entries.sort_by(|a, b| {
        let kind_rank = |k: DriveKind| match k {
            DriveKind::Usb => 0u8,
            DriveKind::HardDrive => 1u8,
        };
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then_with(|| (!a.is_mounted()).cmp(&(!b.is_mounted())))
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.device.cmp(&b.device))
    });
    Ok(entries)
}

pub fn list() -> Vec<DriveEntry> {
    let Ok(output) = Command::new("lsblk")
        .args([
            "-b",
            "-J",
            "-o",
            "NAME,PATH,LABEL,PARTLABEL,MOUNTPOINT,MOUNTPOINTS,RM,HOTPLUG,TRAN,TYPE,FSTYPE,SIZE,MODEL,PARTTYPE",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(text) = String::from_utf8(output.stdout) else {
        return Vec::new();
    };
    parse_lsblk_json(&text).unwrap_or_default()
}

fn parse_udisksctl_mountpoint(stdout: &str) -> Option<PathBuf> {
    for line in stdout.lines() {
        if let Some((_, rest)) = line.split_once(" at ") {
            let trimmed = rest.trim().trim_end_matches('.');
            if !trimmed.is_empty() && trimmed.starts_with('/') {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn lookup_mountpoint(device: &Path) -> Option<PathBuf> {
    let output = Command::new("lsblk")
        .args(["-n", "-o", "MOUNTPOINT"])
        .arg(device)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    text.lines()
        .map(str::trim)
        .find(|line| line.starts_with('/'))
        .map(PathBuf::from)
}

fn clean_udisks_error(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if let Some((_, tail)) = trimmed.rsplit_once(": ") {
        let tail = tail.trim();
        if !tail.is_empty() {
            return tail.to_owned();
        }
    }
    if trimmed.is_empty() {
        "Drive operation failed".into()
    } else {
        trimmed.lines().next().unwrap_or(trimmed).to_owned()
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum MountError {
    NeedsAuth,
    Message(String),
}

/// Attempts to mount `device` via `udisksctl` (falling back to `gio mount`).
/// When `allow_interactive` is `false`, passes `--no-user-interaction` and returns
/// `MountError::NeedsAuth` if polkit requires an interactive password prompt.
pub fn mount(device: &Path, allow_interactive: bool) -> Result<PathBuf, MountError> {
    let mut cmd = Command::new("udisksctl");
    cmd.arg("mount");
    if !allow_interactive {
        cmd.arg("--no-user-interaction");
    }
    cmd.arg("-b").arg(device);

    match cmd.output() {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(path) = parse_udisksctl_mountpoint(&stdout) {
                return Ok(path);
            }
            lookup_mountpoint(device)
                .ok_or_else(|| MountError::Message("Mounted, but could not find mount path".into()))
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !allow_interactive
                && (stderr.contains("NotAuthorizedCanObtain")
                    || stderr.contains("NotAuthorized")
                    || stderr.contains("polkit"))
            {
                return Err(MountError::NeedsAuth);
            }
            // If already mounted concurrently, just return its mountpoint.
            if stderr.contains("AlreadyMounted")
                && let Some(path) = lookup_mountpoint(device)
            {
                return Ok(path);
            }
            Err(MountError::Message(clean_udisks_error(&stderr)))
        }
        Err(_) => {
            // Fallback to `gio mount -d <device>` when `udisksctl` is absent.
            let output = Command::new("gio")
                .args(["mount", "-d"])
                .arg(device)
                .output()
                .map_err(|_| {
                    MountError::Message("Install udisks2 (udisksctl) to mount drives".into())
                })?;
            if output.status.success() {
                lookup_mountpoint(device).ok_or_else(|| {
                    MountError::Message("Mounted, but could not find mount path".into())
                })
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(MountError::Message(clean_udisks_error(&stderr)))
            }
        }
    }
}

pub fn unmount(device: &Path, mountpoint: &Path) -> Result<(), String> {
    match Command::new("udisksctl")
        .args(["unmount", "-b"])
        .arg(device)
        .output()
    {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(clean_udisks_error(&String::from_utf8_lossy(&output.stderr))),
        Err(_) => {
            let output = Command::new("gio")
                .args(["mount", "-u"])
                .arg(mountpoint)
                .output()
                .map_err(|_| "Install udisks2 (udisksctl) to unmount drives".to_string())?;
            if output.status.success() {
                Ok(())
            } else {
                Err(clean_udisks_error(&String::from_utf8_lossy(&output.stderr)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_usb_and_hard_drives_while_filtering_os_efi_swap_and_virtual_devices() {
        let sample = r#"{
            "blockdevices": [
                {
                    "name": "zram0",
                    "path": "/dev/zram0",
                    "mountpoint": "[SWAP]",
                    "mountpoints": ["[SWAP]"],
                    "rm": false,
                    "hotplug": false,
                    "tran": null,
                    "type": "disk",
                    "fstype": "swap",
                    "size": 4294967296
                },
                {
                    "name": "loop0",
                    "path": "/dev/loop0",
                    "mountpoints": ["/snap/core"],
                    "rm": false,
                    "hotplug": false,
                    "type": "loop",
                    "fstype": "squashfs",
                    "size": 67108864
                },
                {
                    "name": "nvme1n1",
                    "path": "/dev/nvme1n1",
                    "rm": false,
                    "hotplug": false,
                    "tran": "nvme",
                    "type": "disk",
                    "model": "Arch System SSD",
                    "size": 512110190592,
                    "children": [
                        {
                            "name": "nvme1n1p1",
                            "path": "/dev/nvme1n1p1",
                            "label": "EFI",
                            "mountpoints": ["/boot"],
                            "rm": false,
                            "hotplug": false,
                            "type": "part",
                            "fstype": "vfat",
                            "parttype": "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
                            "size": 1073741824
                        },
                        {
                            "name": "nvme1n1p2",
                            "path": "/dev/nvme1n1p2",
                            "mountpoints": ["/", "/home", "/var/log"],
                            "rm": false,
                            "hotplug": false,
                            "type": "part",
                            "fstype": "btrfs",
                            "size": 511033999360
                        }
                    ]
                },
                {
                    "name": "nvme0n1",
                    "path": "/dev/nvme0n1",
                    "rm": false,
                    "hotplug": false,
                    "tran": "nvme",
                    "type": "disk",
                    "model": "Verbatim Vi3000   ",
                    "size": 256060514304,
                    "children": [
                        {
                            "name": "nvme0n1p1",
                            "path": "/dev/nvme0n1p1",
                            "partlabel": "Microsoft reserved partition",
                            "mountpoints": [null],
                            "rm": false,
                            "hotplug": false,
                            "type": "part",
                            "fstype": null,
                            "parttype": "e3c9e316-0b5c-4db8-817d-f92df00215ae",
                            "size": 16777216
                        },
                        {
                            "name": "nvme0n1p2",
                            "path": "/dev/nvme0n1p2",
                            "label": "Windows",
                            "partlabel": "Basic data partition",
                            "mountpoints": [null],
                            "rm": false,
                            "hotplug": false,
                            "type": "part",
                            "fstype": "ntfs",
                            "size": 255269535744
                        },
                        {
                            "name": "nvme0n1p3",
                            "path": "/dev/nvme0n1p3",
                            "mountpoints": [null],
                            "rm": false,
                            "hotplug": false,
                            "type": "part",
                            "fstype": "ntfs",
                            "parttype": "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
                            "size": 771751936
                        }
                    ]
                },
                {
                    "name": "sda",
                    "path": "/dev/sda",
                    "rm": true,
                    "hotplug": true,
                    "tran": "usb",
                    "type": "disk",
                    "model": "SanDisk Ultra",
                    "size": 32000000000,
                    "children": [
                        {
                            "name": "sda1",
                            "path": "/dev/sda1",
                            "label": "MY_USB",
                            "mountpoints": ["/run/media/reko/MY_USB"],
                            "rm": true,
                            "hotplug": true,
                            "type": "part",
                            "fstype": "exfat",
                            "size": 31998000000
                        }
                    ]
                },
                {
                    "name": "sdb",
                    "path": "/dev/sdb",
                    "rm": false,
                    "hotplug": false,
                    "tran": "sata",
                    "type": "disk",
                    "model": "WD Blue 2TB",
                    "size": 2000398934016,
                    "children": [
                        {
                            "name": "sdb1",
                            "path": "/dev/sdb1",
                            "label": null,
                            "mountpoints": ["/mnt/games"],
                            "rm": false,
                            "hotplug": false,
                            "type": "part",
                            "fstype": "ext4",
                            "size": 2000397885440
                        }
                    ]
                }
            ]
        }"#;

        let drives = parse_lsblk_json(sample).unwrap();
        assert_eq!(drives.len(), 3);

        // USB first, then mounted HDD, then unmounted HDD.
        assert_eq!(drives[0].label, "MY_USB");
        assert_eq!(drives[0].kind, DriveKind::Usb);
        assert!(drives[0].removable);
        assert_eq!(
            drives[0].mountpoint.as_deref(),
            Some(Path::new("/run/media/reko/MY_USB"))
        );

        assert_eq!(drives[1].label, "games");
        assert_eq!(drives[1].kind, DriveKind::HardDrive);
        assert!(!drives[1].removable);
        assert_eq!(drives[1].mountpoint.as_deref(), Some(Path::new("/mnt/games")));

        assert_eq!(drives[2].label, "Windows");
        assert_eq!(drives[2].kind, DriveKind::HardDrive);
        assert!(!drives[2].is_mounted());
        assert_eq!(drives[2].device, Path::new("/dev/nvme0n1p2"));
    }

    #[test]
    fn handles_whole_disk_usb_and_unlocked_luks_children() {
        let sample = r#"{
            "blockdevices": [
                {
                    "name": "sdc",
                    "path": "/dev/sdc",
                    "label": null,
                    "mountpoints": [null],
                    "rm": "1",
                    "hotplug": "1",
                    "tran": "usb",
                    "type": "disk",
                    "fstype": "vfat",
                    "size": "16000000000",
                    "model": "Kingston DataTraveler"
                },
                {
                    "name": "sdd",
                    "path": "/dev/sdd",
                    "rm": false,
                    "hotplug": true,
                    "tran": "usb",
                    "type": "disk",
                    "model": "Samsung T7",
                    "size": 1000204886016,
                    "children": [
                        {
                            "name": "sdd1",
                            "path": "/dev/sdd1",
                            "type": "part",
                            "fstype": "crypto_LUKS",
                            "size": 1000203091968,
                            "children": [
                                {
                                    "name": "luks-backup",
                                    "path": "/dev/mapper/luks-backup",
                                    "label": "Backup",
                                    "mountpoints": ["/run/media/reko/Backup"],
                                    "type": "crypt",
                                    "fstype": "ext4",
                                    "size": 1000186314752
                                }
                            ]
                        }
                    ]
                }
            ]
        }"#;

        let drives = parse_lsblk_json(sample).unwrap();
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].label, "Backup");
        assert_eq!(drives[0].kind, DriveKind::Usb);
        assert!(drives[0].is_mounted());
        assert_eq!(drives[1].label, "Kingston DataTraveler");
        assert_eq!(drives[1].kind, DriveKind::Usb);
        assert!(!drives[1].is_mounted());
    }

    #[test]
    fn parses_udisksctl_mount_output_and_errors() {
        assert_eq!(
            parse_udisksctl_mountpoint("Mounted /dev/sdb1 at /run/media/reko/My USB.\n"),
            Some(PathBuf::from("/run/media/reko/My USB"))
        );
        assert_eq!(
            clean_udisks_error(
                "Error mounting /dev/nvme0n1p2: GDBus.Error:org.freedesktop.UDisks2.Error.NotAuthorized: Not authorized to perform operation"
            ),
            "Not authorized to perform operation"
        );
    }
}
