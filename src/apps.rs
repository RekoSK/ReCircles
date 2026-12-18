use gtk::{gdk, gio, prelude::*};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub icon: String,
}

impl App {
    fn from_desktop(info: gio::DesktopAppInfo) -> Option<Self> {
        if !info.should_show() || info.is_hidden() {
            return None;
        }
        Some(Self {
            id: info.id()?.to_string(),
            name: info.display_name().to_string(),
            icon: info
                .string("Icon")
                .map(|icon| icon.to_string())
                .unwrap_or_default(),
        })
    }

    pub fn launch(&self) -> Result<(), String> {
        let info = gio::DesktopAppInfo::new(&self.id)
            .ok_or_else(|| format!("{} is no longer installed.", self.name))?;
        let context = if gtk::is_initialized_main_thread() {
            gdk::Display::default().and_then(|display| display.app_launch_context())
        } else {
            None
        };
        info.launch(&[], context.as_ref())
            .map_err(|err| format!("Couldn't launch {}. {err}", self.name))
    }
}

pub fn list() -> Result<Vec<App>, String> {
    if let Some(apps) = try_read_cached() {
        return Ok(apps);
    }
    // GIO resolves XDG search paths, user overrides, localized names and desktop visibility.
    let apps: Vec<App> = gio::AppInfo::all()
        .into_iter()
        .filter_map(|info| info.downcast::<gio::DesktopAppInfo>().ok())
        .filter_map(App::from_desktop)
        .collect();
    write_apps_cache(&apps);
    Ok(apps)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AppsDirStamp {
    path: String,
    exists: bool,
    dir_mtime_s: i64,
    dir_mtime_ns: i64,
    dir_ctime_s: i64,
    dir_ctime_ns: i64,
    mime_exists: bool,
    mime_mtime_s: i64,
    mime_mtime_ns: i64,
    mime_ctime_s: i64,
    mime_ctime_ns: i64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AppsDiskCache {
    version: u32,
    env: [Option<String>; 7],
    dirs: Vec<AppsDirStamp>,
    apps: Vec<App>,
}

fn apps_cache_path() -> Option<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(xdg).join("recircles").join("apps-v1.json"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(
        std::path::PathBuf::from(home)
            .join(".cache")
            .join("recircles")
            .join("apps-v1.json"),
    )
}

fn apps_env_stamp() -> [Option<String>; 7] {
    [
        std::env::var("XDG_DATA_HOME").ok(),
        std::env::var("XDG_DATA_DIRS").ok(),
        std::env::var("HOME").ok(),
        std::env::var("LC_ALL").ok(),
        std::env::var("LC_MESSAGES").ok(),
        std::env::var("LANG").ok(),
        std::env::var("XDG_CURRENT_DESKTOP").ok(),
    ]
}

fn collect_apps_dir_stamps() -> Vec<AppsDirStamp> {
    use std::os::unix::fs::MetadataExt;
    let mut dirs = Vec::new();
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".local/share"))
        });
    if let Some(dh) = data_home {
        dirs.push(dh.join("applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    for entry in data_dirs.split(':').filter(|s| !s.is_empty()) {
        let p = std::path::PathBuf::from(entry).join("applications");
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs.into_iter()
        .map(|dir| {
            let (exists, dm, dn, dc, dcn) = match std::fs::metadata(&dir) {
                Ok(m) => (true, m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()),
                Err(_) => (false, 0, 0, 0, 0),
            };
            let mime = dir.join("mimeinfo.cache");
            let (mime_exists, mm, mn, mc, mcn) = match std::fs::metadata(&mime) {
                Ok(m) => (true, m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()),
                Err(_) => (false, 0, 0, 0, 0),
            };
            AppsDirStamp {
                path: dir.to_string_lossy().into_owned(),
                exists,
                dir_mtime_s: dm,
                dir_mtime_ns: dn,
                dir_ctime_s: dc,
                dir_ctime_ns: dcn,
                mime_exists,
                mime_mtime_s: mm,
                mime_mtime_ns: mn,
                mime_ctime_s: mc,
                mime_ctime_ns: mcn,
            }
        })
        .collect()
}

fn dir_stamps_match(cached: &[AppsDirStamp]) -> bool {
    let current = collect_apps_dir_stamps();
    if cached.len() != current.len() {
        return false;
    }
    cached.iter().zip(current.iter()).all(|(a, b)| {
        a.path == b.path
            && a.exists == b.exists
            && a.dir_mtime_s == b.dir_mtime_s
            && a.dir_mtime_ns == b.dir_mtime_ns
            && a.dir_ctime_s == b.dir_ctime_s
            && a.dir_ctime_ns == b.dir_ctime_ns
            && a.mime_exists == b.mime_exists
            && a.mime_mtime_s == b.mime_mtime_s
            && a.mime_mtime_ns == b.mime_mtime_ns
            && a.mime_ctime_s == b.mime_ctime_s
            && a.mime_ctime_ns == b.mime_ctime_ns
    })
}

pub(crate) fn try_read_cached() -> Option<Vec<App>> {
    let path = apps_cache_path()?;
    let bytes = std::fs::read(&path).ok()?;
    let cached: AppsDiskCache = serde_json::from_slice(&bytes).ok()?;
    if cached.version != 1 {
        return None;
    }
    if cached.env != apps_env_stamp() {
        return None;
    }
    if !dir_stamps_match(&cached.dirs) {
        return None;
    }
    Some(cached.apps)
}

fn write_apps_cache(apps: &[App]) {
    let Some(path) = apps_cache_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let payload = AppsDiskCache {
        version: 1,
        env: apps_env_stamp(),
        dirs: collect_apps_dir_stamps(),
        apps: apps.to_vec(),
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let tmp = parent.join(format!(
        "apps-v1.json.tmp.{}",
        std::process::id()
    ));
    if std::fs::write(&tmp, &bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn invalidate_apps_cache() {
    if let Some(path) = apps_cache_path() {
        let _ = std::fs::remove_file(path);
    }
}

pub fn with_aliases(apps: &[App], aliases: &BTreeMap<String, String>) -> Vec<App> {
    apps.iter()
        .map(|app| {
            let mut copy = app.clone();
            if let Some(custom) = aliases.get(&app.id).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                copy.name = custom.to_owned();
            }
            copy
        })
        .collect()
}

fn user_applications_dir() -> Option<PathBuf> {
    if let Some(data_home) = env::var_os("XDG_DATA_HOME").map(PathBuf::from)
        && data_home.is_absolute()
    {
        return Some(data_home.join("applications"));
    }
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share/applications"))
}

fn rewrite_desktop_name(content: &str, new_name: &str) -> Result<String, String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err("App name cannot be empty.".into());
    }
    if trimmed.contains(['\n', '\r', '\0']) {
        return Err("App name cannot contain line breaks.".into());
    }

    let mut out = Vec::new();
    let mut in_desktop_entry = false;
    let mut saw_desktop_entry = false;
    let mut wrote_name = false;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let stripped = line.trim();
        if stripped.starts_with('[') && stripped.ends_with(']') {
            if in_desktop_entry && !wrote_name {
                out.push(format!("Name={trimmed}"));
                wrote_name = true;
            }
            in_desktop_entry = stripped == "[Desktop Entry]";
            if in_desktop_entry {
                saw_desktop_entry = true;
            }
            out.push(line.to_owned());
            continue;
        }
        if in_desktop_entry && let Some((key, _)) = line.split_once('=') {
            let key_trimmed = key.trim();
            if key_trimmed == "Name" {
                if !wrote_name {
                    out.push(format!("Name={trimmed}"));
                    wrote_name = true;
                }
                continue;
            }
            // Strip localized `Name[...]=` in [Desktop Entry] so display_name() shows the new name.
            if key_trimmed.starts_with("Name[") && key_trimmed.ends_with(']') {
                continue;
            }
        }
        out.push(line.to_owned());
    }

    if !saw_desktop_entry {
        return Err("Invalid .desktop file (missing [Desktop Entry]).".into());
    }
    if in_desktop_entry && !wrote_name {
        out.push(format!("Name={trimmed}"));
    }

    let mut result = out.join("\n");
    result.push('\n');
    Ok(result)
}

fn write_desktop_override_in(
    source_path: &Path,
    dest_dir: &Path,
    app_id: &str,
    new_name: &str,
) -> Result<PathBuf, String> {
    if app_id.is_empty()
        || app_id.contains(['/', '\\', '\0'])
        || app_id == "."
        || app_id == ".."
    {
        return Err(format!("Invalid desktop app ID: {app_id:?}"));
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Could not create {}: {e}", dest_dir.display()))?;
    let dest_path = dest_dir.join(app_id);
    let read_from = if dest_path.is_file() {
        dest_path.as_path()
    } else {
        source_path
    };
    let content = fs::read_to_string(read_from)
        .map_err(|e| format!("Could not read {}: {e}", read_from.display()))?;
    let updated = rewrite_desktop_name(&content, new_name)?;

    let tmp_path = dest_dir.join(format!(".{app_id}.recircles.{}.tmp", std::process::id()));
    fs::write(&tmp_path, updated)
        .map_err(|e| format!("Could not write {}: {e}", tmp_path.display()))?;
    fs::rename(&tmp_path, &dest_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Could not update {}: {e}", dest_path.display())
    })?;
    Ok(dest_path)
}

pub fn rename_desktop_override(app_id: &str, new_name: &str) -> Result<(), String> {
    let info = gio::DesktopAppInfo::new(app_id)
        .ok_or_else(|| format!("Could not find desktop entry for {app_id}."))?;
    let source = info
        .filename()
        .ok_or_else(|| format!("Could not locate .desktop file for {app_id}."))?;
    let dest_dir = user_applications_dir()
        .ok_or_else(|| "Could not determine ~/.local/share/applications directory.".to_string())?;
    write_desktop_override_in(&source, &dest_dir, app_id, new_name)?;
    invalidate_apps_cache();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_visibility_name_and_icon() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("recircles-apps-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("test.desktop");
        let entry =
            "[Desktop Entry]\nType=Application\nExec=/bin/true\nName=My App\nIcon=my-icon\n";
        fs::write(&file, entry).unwrap();
        let app = App::from_desktop(gio::DesktopAppInfo::from_filename(&file).unwrap()).unwrap();
        assert_eq!(app.name, "My App");
        assert_eq!(app.icon, "my-icon");
        assert_eq!(app.id, "test.desktop");
        fs::write(&file, format!("{entry}NoDisplay=true\n")).unwrap();
        assert!(App::from_desktop(gio::DesktopAppInfo::from_filename(&file).unwrap()).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn with_aliases_overrides_matching_ids_and_ignores_blank_values() {
        let apps = vec![
            App {
                id: "firefox.desktop".into(),
                name: "Firefox".into(),
                icon: "firefox".into(),
            },
            App {
                id: "kitty.desktop".into(),
                name: "kitty".into(),
                icon: "kitty".into(),
            },
        ];
        let mut aliases = BTreeMap::new();
        aliases.insert("firefox.desktop".into(), "Browser".into());
        aliases.insert("kitty.desktop".into(), "   ".into());

        let aliased = with_aliases(&apps, &aliases);
        assert_eq!(aliased[0].name, "Browser");
        assert_eq!(aliased[1].name, "kitty");
    }

    #[test]
    fn desktop_override_rewrites_entry_name_strips_localized_and_preserves_actions() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "recircles-desktop-rename-{}-{nonce}",
            std::process::id()
        ));
        let sys_dir = root.join("sys");
        let user_dir = root.join("user");
        fs::create_dir_all(&sys_dir).unwrap();
        let src = sys_dir.join("demo.desktop");
        fs::write(
            &src,
            "[Desktop Entry]\nType=Application\nExec=/bin/true\nName=Original\nName[sk]=Pôvodný\nName[en_US]=Original US\nIcon=demo\n\n[Desktop Action new-window]\nName=New Window\nExec=/bin/true --new\n",
        )
        .unwrap();

        let written = write_desktop_override_in(&src, &user_dir, "demo.desktop", "My Custom App")
            .unwrap();
        let text = fs::read_to_string(&written).unwrap();
        assert!(text.contains("Name=My Custom App\n"));
        assert!(!text.contains("Name[sk]="));
        assert!(!text.contains("Name[en_US]="));
        assert!(text.contains("[Desktop Action new-window]\nName=New Window\n"));

        let parsed =
            App::from_desktop(gio::DesktopAppInfo::from_filename(&written).unwrap()).unwrap();
        assert_eq!(parsed.name, "My Custom App");

        fs::remove_dir_all(root).unwrap();
    }
}
