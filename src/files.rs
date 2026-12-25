use crate::config::{FileSort, FilesConfig, MAX_FAVORITE_FILES, MAX_LAST_OPENED};
use crate::history::History;
use crate::menu::PAGE_SIZE;
use gtk::{gdk, gio, prelude::*};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_home: bool,
    pub completion: Option<String>,
}

impl FileEntry {
    pub fn label(&self) -> String {
        if self.is_home {
            return "Home".into();
        }
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

fn resolve_query_path(query: &str) -> io::Result<PathBuf> {
    let input = Path::new(query);
    if input.is_absolute() {
        Ok(input.to_owned())
    } else {
        let home = env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
        Ok(PathBuf::from(home).join(input.strip_prefix("~").unwrap_or(input)))
    }
}

pub fn current_folder(query: &str) -> io::Result<Option<FileEntry>> {
    if query.is_empty() {
        return Ok(None);
    }
    let path = resolve_query_path(query)?;
    let directory = if path.is_dir() || query.ends_with('/') {
        path
    } else {
        path.parent()
            .ok_or_else(|| io::Error::other("No parent directory"))?
            .to_path_buf()
    };
    let directory = directory.canonicalize()?;
    if !directory.is_dir() {
        return Err(io::Error::other("Not a directory"));
    }
    Ok(Some(FileEntry {
        path: directory,
        is_dir: true,
        is_home: false,
        completion: None,
    }))
}

pub fn is_home_path(path: &Path) -> bool {
    let Some(home) = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
    else {
        return false;
    };
    if path == home {
        return true;
    }
    match (home.canonicalize().ok(), path.canonicalize().ok()) {
        (Some(h), Some(p)) => h == p,
        _ => false,
    }
}

fn dir_entry(path: PathBuf, is_home: bool) -> FileEntry {
    let completion = path
        .to_str()
        .map(|path| format!("{}/", path.trim_end_matches('/')));
    FileEntry {
        path,
        is_dir: true,
        is_home,
        completion,
    }
}

fn file_entry(path: PathBuf) -> FileEntry {
    let completion = path.to_str().map(str::to_owned);
    FileEntry {
        path,
        is_dir: false,
        is_home: false,
        completion,
    }
}

/// The favorites that still exist, in their saved order.
pub fn favorites(config: &FilesConfig) -> Vec<FileEntry> {
    config
        .favorites
        .iter()
        .take(MAX_FAVORITE_FILES)
        .filter_map(|raw| {
            let path = PathBuf::from(raw);
            let meta = fs::metadata(&path).ok()?;
            if meta.is_dir() {
                Some(dir_entry(path, false))
            } else {
                meta.is_file().then(|| file_entry(path))
            }
        })
        .collect()
}

/// Whether the folder `query` shows is `folder`. Compares names only, without reading the disk.
pub fn query_shows_folder(query: &str, folder: &Path) -> bool {
    if query.is_empty() {
        return false;
    }
    let Ok(path) = resolve_query_path(query) else {
        return false;
    };
    path == folder || (!query.ends_with('/') && path.parent() == Some(folder))
}

pub fn entries(query: &str, history: &History, config: &FilesConfig) -> io::Result<Vec<FileEntry>> {
    let last_opened = usize::from(config.last_opened.min(MAX_LAST_OPENED));
    if query.is_empty() {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_dir());
        let mut result = Vec::with_capacity(PAGE_SIZE);
        let mut seen_raw: BTreeSet<PathBuf> = BTreeSet::new();
        let mut seen_canon: BTreeSet<PathBuf> = BTreeSet::new();

        if let Some(home) = home {
            if let Ok(canon) = home.canonicalize() {
                seen_canon.insert(canon);
            }
            seen_raw.insert(home.clone());
            result.push(dir_entry(home, true));
        }

        // Favorites have their own place beside the menu, so recent folders skip them.
        for raw in &config.favorites {
            let path = PathBuf::from(raw);
            if let Ok(canon) = path.canonicalize() {
                seen_canon.insert(canon);
            }
            seen_raw.insert(path);
        }

        let remaining = PAGE_SIZE.saturating_sub(result.len());
        if remaining > 0 {
            let mut by_dir: BTreeMap<&Path, (u64, u64)> = BTreeMap::new();
            for (p, count) in history.path_counts() {
                let dir = if p.is_dir() {
                    p
                } else if p.is_file() {
                    let Some(parent) = p.parent().filter(|parent| parent.is_dir()) else {
                        continue;
                    };
                    parent
                } else {
                    continue;
                };
                if seen_raw.contains(dir)
                    || dir
                        .canonicalize()
                        .ok()
                        .is_some_and(|c| seen_canon.contains(&c))
                {
                    continue;
                }
                let recency = history.path_recency(p);
                let entry = by_dir.entry(dir).or_insert((0, 0));
                entry.0 = entry.0.max(recency);
                entry.1 = entry.1.saturating_add(count);
            }
            let mut items: Vec<_> = by_dir.into_iter().collect();
            items.sort_unstable_by_key(|&(path, (recency, count))| {
                (Reverse(recency), Reverse(count), path)
            });
            result.extend(
                items
                    .into_iter()
                    .take(remaining)
                    .map(|(path, _)| dir_entry(path.to_owned(), false)),
            );
        }
        return Ok(result);
    }

    let path = resolve_query_path(query)?;

    // A fully typed directory displays its children immediately. A partial final
    // component filters the parent listing. Preserve all literal whitespace.
    let (directory, prefix, completion_base) = if path.is_dir() || query.ends_with('/') {
        let base = if query.ends_with('/') {
            query.to_owned()
        } else {
            format!("{query}/")
        };
        (path.as_path(), String::new(), base)
    } else {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("No parent directory"))?;
        let prefix = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let base = query.rfind('/').map_or("", |i| &query[..=i]);
        (parent, prefix, base.to_owned())
    };
    let directory = directory.canonicalize()?;

    struct DirCandidate {
        entry: FileEntry,
        is_dir: bool,
        recency: u64,
        count: u64,
        mtime: SystemTime,
        size: u64,
        ext: String,
        label: String,
        filename: OsString,
    }

    let needs_meta = matches!(
        config.sort,
        FileSort::Size | FileSort::ModifiedNewest | FileSort::ModifiedOldest
    );
    let needs_ext = matches!(config.sort, FileSort::Type);
    let mut recent = Vec::new();
    let mut rest = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let filename = entry.file_name();
        let label = filename.to_string_lossy().to_lowercase();
        if (label.starts_with('.') && !prefix.starts_with('.')) || !label.starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        let ft = entry.file_type().ok();
        let (is_dir, mtime, size) = if let Some(ft) = ft
            && !ft.is_symlink()
        {
            let is_dir = ft.is_dir();
            if !is_dir && !ft.is_file() {
                continue;
            }
            if needs_meta {
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                (
                    is_dir,
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    if is_dir { 0 } else { metadata.len() },
                )
            } else {
                (is_dir, SystemTime::UNIX_EPOCH, 0)
            }
        } else {
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            let is_dir = metadata.is_dir();
            if !is_dir && !metadata.is_file() {
                continue;
            }
            (
                is_dir,
                if needs_meta {
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)
                } else {
                    SystemTime::UNIX_EPOCH
                },
                if needs_meta && !is_dir {
                    metadata.len()
                } else {
                    0
                },
            )
        };
        let recency = history.path_recency(&path);
        let count = history.path_count(&path);
        let ext = if needs_ext && !is_dir {
            path.extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let completion = filename.to_str().map(|name| {
            let slash = if is_dir { "/" } else { "" };
            format!("{completion_base}{name}{slash}")
        });
        let candidate = DirCandidate {
            entry: FileEntry {
                path,
                is_dir,
                is_home: false,
                completion,
            },
            is_dir,
            recency,
            count,
            mtime,
            size,
            ext,
            label,
            filename,
        };
        if last_opened > 0 && (recency > 0 || count > 0) {
            recent.push(candidate);
        } else {
            rest.push(candidate);
        }
    }

    recent.sort_unstable_by(|a, b| {
        b.recency
            .cmp(&a.recency)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.filename.cmp(&b.filename))
    });
    if recent.len() > last_opened {
        rest.extend(recent.drain(last_opened..));
    }

    rest.sort_unstable_by(|a, b| {
        let dir_ord = if config.folders_first {
            (!a.is_dir).cmp(&(!b.is_dir))
        } else {
            std::cmp::Ordering::Equal
        };
        match config.sort {
            FileSort::AlphabetAsc => dir_ord
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.filename.cmp(&b.filename)),
            FileSort::AlphabetDesc => dir_ord
                .then_with(|| b.label.cmp(&a.label))
                .then_with(|| b.filename.cmp(&a.filename)),
            FileSort::Type => dir_ord
                .then_with(|| a.ext.is_empty().cmp(&b.ext.is_empty()))
                .then_with(|| a.ext.cmp(&b.ext))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.filename.cmp(&b.filename)),
            FileSort::Size => dir_ord
                .then_with(|| b.size.cmp(&a.size))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.filename.cmp(&b.filename)),
            FileSort::ModifiedNewest => dir_ord
                .then_with(|| b.mtime.cmp(&a.mtime))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.filename.cmp(&b.filename)),
            FileSort::ModifiedOldest => dir_ord
                .then_with(|| a.mtime.cmp(&b.mtime))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.filename.cmp(&b.filename)),
        }
    });

    Ok(recent
        .into_iter()
        .chain(rest)
        .map(|candidate| candidate.entry)
        .collect())
}

/// Returns the query string for the parent folder of `query`, or `None` if already at root/empty.
pub fn parent_query(query: &str) -> Option<String> {
    let trimmed = query.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        let home = env::var_os("HOME")?;
        let parent = Path::new(&home).parent()?;
        let s = parent.to_str()?;
        return Some(if s == "/" {
            "/".into()
        } else {
            format!("{s}/")
        });
    }
    let parent = Path::new(trimmed).parent()?;
    if parent.as_os_str().is_empty() {
        return Some("~/".into());
    }
    let s = parent.to_str()?;
    Some(if s == "/" {
        "/".into()
    } else {
        format!("{s}/")
    })
}

fn choose_app(file: &gio::File, context: Option<&gdk::AppLaunchContext>) -> io::Result<bool> {
    let chooser = gtk::AppChooserDialog::new(None::<&gtk::Window>, gtk::DialogFlags::MODAL, file);
    let use_as_default = gtk::CheckButton::with_label("Use as default for this file type");
    use_as_default.set_margin_start(12);
    use_as_default.set_margin_end(12);
    use_as_default.set_margin_bottom(8);
    chooser
        .content_area()
        .pack_start(&use_as_default, false, false, 0);
    use_as_default.show();
    let response = chooser.run();
    let selected = chooser.app_info();
    let content_type = chooser.content_type();
    let persist = use_as_default.is_active();
    chooser.close();
    if response != gtk::ResponseType::Ok {
        return Ok(false);
    }
    let app =
        selected.ok_or_else(|| io::Error::other("Select an application to open this file"))?;
    app.launch(std::slice::from_ref(file), context)
        .map_err(io::Error::other)?;
    if persist {
        let ty =
            content_type.ok_or_else(|| io::Error::other("Could not determine the file type"))?;
        app.set_as_default_for_type(&ty).map_err(io::Error::other)?;
    }
    Ok(true)
}

pub fn open(entry: &FileEntry, secondary: bool, history: &mut History) -> io::Result<()> {
    let file = gio::File::for_path(&entry.path);
    let context = gdk::Display::default().and_then(|display| display.app_launch_context());
    if let Some(ctx) = &context {
        ctx.set_timestamp(gtk::current_event_time());
    }
    if secondary {
        if !choose_app(&file, context.as_ref())? {
            return Ok(());
        }
    } else {
        gio::AppInfo::launch_default_for_uri(&file.uri(), context.as_ref())
            .map_err(io::Error::other)?;
    }
    // The launch succeeded even if the state directory has since become unwritable.
    if let Err(err) = history.record_path(&entry.path) {
        eprintln!("ReCircles: could not save file usage: {err}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_paths_folder_priority_and_usage_survive_restarts() {
        let base = env::temp_dir().join(format!("recircles-files-{}", std::process::id()));
        let root = base.join("Downloads and photos");
        fs::create_dir_all(&root).unwrap();
        let mut history = History::from_dir(base.join("state")).unwrap();
        let cfg = FilesConfig::default();
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .map(|path| dir_entry(path, true));
        let initial = entries("", &history, &cfg).unwrap();
        assert_eq!(initial, home.iter().cloned().collect::<Vec<_>>());
        for i in 0..10 {
            let file = fs::File::create(root.join(format!("file {i}"))).unwrap();
            let modified = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(i + 1);
            file.set_modified(modified).unwrap();
        }
        for name in ["old albums", "new albums"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        history.record_path(&root.join("old albums")).unwrap();
        history.record_path(&root.join("file 2")).unwrap();
        let matches = entries(base.join("Downloads and").to_str().unwrap(), &history, &cfg).unwrap();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].is_dir);
        let completed_path = matches[0].completion.as_deref().unwrap();
        let items = entries(completed_path, &history, &cfg).unwrap();
        assert_eq!(items.len(), 12);
        // Most recently opened file/folder appear at the top, followed by remaining folders then files.
        assert_eq!(items[0].label(), "file 2");
        assert_eq!(items[1].label(), "old albums");
        assert_eq!(items[2].label(), "new albums");
        assert_eq!(items[3].label(), "file 9");
        assert_eq!(items[4].label(), "file 8");
        assert_eq!(items[11].label(), "file 0");
        let filtered = entries(root.join("old ").to_str().unwrap(), &history, &cfg).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].label(), "old albums");
        assert_eq!(
            filtered[0].completion.as_deref(),
            Some(format!("{}/old albums/", root.display()).as_str())
        );
        let completed_file = format!("{}/file 2", root.display());
        assert_eq!(
            items[0].completion.as_deref(),
            Some(completed_file.as_str())
        );
        let empty = entries(root.join("old albums").to_str().unwrap(), &history, &cfg).unwrap();
        assert!(empty.is_empty());
        let history = History::from_dir(base.join("state")).unwrap();
        let mut expected: Vec<_> = home.into_iter().collect();
        // file 2 was opened inside `root` after `old albums`, so `root` appears first, then `old albums`.
        expected.push(dir_entry(root.clone(), false));
        expected.extend(filtered);
        assert_eq!(entries("", &history, &cfg).unwrap(), expected);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn sort_modes_and_last_opened_limit_control_directory_and_root_order() {
        let base = env::temp_dir().join(format!("recircles-files-sort-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("dir");
        fs::create_dir_all(&root).unwrap();
        let mut history = History::from_dir(base.join("state")).unwrap();

        let dir_a = root.join("alpha_dir");
        let dir_z = root.join("zeta_dir");
        fs::create_dir(&dir_a).unwrap();
        fs::create_dir(&dir_z).unwrap();
        fs::File::open(&dir_a)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10))
            .unwrap();
        fs::File::open(&dir_z)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(50))
            .unwrap();

        let specs = [
            ("charlie.txt", 10u64, 30u64),
            ("alpha.rs", 300u64, 10u64),
            ("bravo.json", 100u64, 50u64),
            ("notes", 50u64, 40u64),
        ];
        for (name, len, secs) in specs {
            let path = root.join(name);
            fs::write(&path, vec![b'x'; len as usize]).unwrap();
            let f = fs::File::open(&path).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .unwrap();
        }
        // Record 3 opened items in order: dir_z, alpha.rs, charlie.txt (charlie.txt is most recent).
        history.record_path(&dir_z).unwrap();
        history.record_path(&root.join("alpha.rs")).unwrap();
        history.record_path(&root.join("charlie.txt")).unwrap();

        let dir_query = format!("{}/", root.display());
        let labels = |sort: FileSort, folders_first: bool, last_opened: u8| -> Vec<String> {
            entries(
                &dir_query,
                &history,
                &FilesConfig {
                    sort,
                    folders_first,
                    last_opened,
                    ..Default::default()
                },
            )
            .unwrap()
            .into_iter()
            .map(|e| e.label())
            .collect()
        };

        assert_eq!(
            labels(FileSort::AlphabetAsc, true, 0),
            vec!["alpha_dir", "zeta_dir", "alpha.rs", "bravo.json", "charlie.txt", "notes"]
        );
        assert_eq!(
            labels(FileSort::AlphabetDesc, true, 0),
            vec!["zeta_dir", "alpha_dir", "notes", "charlie.txt", "bravo.json", "alpha.rs"]
        );
        assert_eq!(
            labels(FileSort::Type, true, 0),
            vec!["alpha_dir", "zeta_dir", "bravo.json", "alpha.rs", "charlie.txt", "notes"]
        );
        assert_eq!(
            labels(FileSort::Size, true, 0),
            vec!["alpha_dir", "zeta_dir", "alpha.rs", "bravo.json", "notes", "charlie.txt"]
        );
        assert_eq!(
            labels(FileSort::ModifiedNewest, true, 0),
            vec!["zeta_dir", "alpha_dir", "bravo.json", "notes", "charlie.txt", "alpha.rs"]
        );
        assert_eq!(
            labels(FileSort::ModifiedOldest, true, 0),
            vec!["alpha_dir", "zeta_dir", "alpha.rs", "charlie.txt", "notes", "bravo.json"]
        );

        // When folders_first is disabled, folders and files are mixed according to the sort mode.
        assert_eq!(
            labels(FileSort::AlphabetAsc, false, 0),
            vec!["alpha.rs", "alpha_dir", "bravo.json", "charlie.txt", "notes", "zeta_dir"]
        );
        assert_eq!(
            labels(FileSort::AlphabetDesc, false, 0),
            vec!["zeta_dir", "notes", "charlie.txt", "bravo.json", "alpha_dir", "alpha.rs"]
        );
        assert_eq!(
            labels(FileSort::Type, false, 0),
            vec!["bravo.json", "alpha.rs", "charlie.txt", "alpha_dir", "notes", "zeta_dir"]
        );
        assert_eq!(
            labels(FileSort::Size, false, 0),
            vec!["alpha.rs", "bravo.json", "notes", "charlie.txt", "alpha_dir", "zeta_dir"]
        );
        assert_eq!(
            labels(FileSort::ModifiedNewest, false, 0),
            vec!["bravo.json", "zeta_dir", "notes", "charlie.txt", "alpha.rs", "alpha_dir"]
        );
        assert_eq!(
            labels(FileSort::ModifiedOldest, false, 0),
            vec!["alpha.rs", "alpha_dir", "charlie.txt", "notes", "bravo.json", "zeta_dir"]
        );

        // Pin only the 2 most recently opened items at the top; the 3rd opened (zeta_dir) stays sorted.
        assert_eq!(
            labels(FileSort::AlphabetAsc, true, 2),
            vec!["charlie.txt", "alpha.rs", "alpha_dir", "zeta_dir", "bravo.json", "notes"]
        );
        assert_eq!(
            labels(FileSort::AlphabetAsc, false, 2),
            vec!["charlie.txt", "alpha.rs", "alpha_dir", "bravo.json", "notes", "zeta_dir"]
        );

        // Root "Recent folders" screen always shows recent folders (including parent folders of
        // opened files) regardless of last_opened.
        let root_zero = entries(
            "",
            &history,
            &FilesConfig {
                sort: FileSort::AlphabetAsc,
                last_opened: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let expected_home_count = usize::from(
            env::var_os("HOME")
                .map(PathBuf::from)
                .is_some_and(|p| p.is_dir()),
        );
        // `root` ("dir") appears before `zeta_dir` because charlie.txt/alpha.rs were opened inside it more recently.
        assert_eq!(root_zero.len(), expected_home_count + 2);
        let root_labels: Vec<_> = root_zero[expected_home_count..]
            .iter()
            .map(FileEntry::label)
            .collect();
        assert_eq!(root_labels, vec!["dir", "zeta_dir"]);

        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn frequent_folders_caps_at_eight_entries_with_home_first() {
        let base = env::temp_dir().join(format!("recircles-frequent-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let mut history = History::from_dir(base.join("state")).unwrap();
        if let Some(home) = env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_dir()) {
            for _ in 0..20 {
                history.record_path(&home).unwrap();
            }
        }
        for i in 0..10 {
            let dir = base.join(format!("dir-{i:02}"));
            fs::create_dir(&dir).unwrap();
            for _ in 0..=i {
                history.record_path(&dir).unwrap();
            }
        }
        for last_opened in [0, 3, MAX_LAST_OPENED] {
            let frequent = entries(
                "",
                &history,
                &FilesConfig {
                    last_opened,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(frequent.len(), 8);
            if let Some(home) = env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_dir()) {
                assert_eq!(frequent[0], dir_entry(home, true));
                assert_eq!(frequent[0].label(), "Home");
                assert_eq!(frequent[1].label(), "dir-09");
                assert_eq!(frequent[7].label(), "dir-03");
            } else {
                assert_eq!(frequent[0].label(), "dir-09");
                assert_eq!(frequent[7].label(), "dir-02");
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn parent_query_steps_up_to_parent_folder() {
        assert_eq!(parent_query(""), None);
        assert_eq!(parent_query("/"), None);
        assert_eq!(
            parent_query("/home/example/Downloads/").as_deref(),
            Some("/home/example/")
        );
        assert_eq!(
            parent_query("/home/example/Down").as_deref(),
            Some("/home/example/")
        );
        assert_eq!(parent_query("/home/").as_deref(), Some("/"));
        assert_eq!(
            parent_query("~/Documents/Projects/").as_deref(),
            Some("~/Documents/")
        );
        assert_eq!(parent_query("~/Documents/").as_deref(), Some("~/"));
        assert_eq!(parent_query("Downloads/").as_deref(), Some("~/"));
    }

    #[test]
    fn current_folder_resolves_open_directory_and_partial_filter() {
        let base = env::temp_dir().join(format!("recircles-current-folder-{}", std::process::id()));
        let sub = base.join("Albums");
        fs::create_dir_all(&sub).unwrap();
        let file = base.join("notes.txt");
        fs::File::create(&file).unwrap();
        let canon_base = base.canonicalize().unwrap();
        let canon_sub = sub.canonicalize().unwrap();

        assert_eq!(current_folder("").unwrap(), None);
        assert_eq!(
            current_folder(&format!("{}/", base.display())).unwrap().unwrap().path,
            canon_base
        );
        assert_eq!(
            current_folder(sub.to_str().unwrap()).unwrap().unwrap().path,
            canon_sub
        );
        assert_eq!(
            current_folder(&format!("{}/Alb", base.display())).unwrap().unwrap().path,
            canon_base
        );
        assert_eq!(
            current_folder(file.to_str().unwrap()).unwrap().unwrap().path,
            canon_base
        );
        assert!(current_folder(&format!("{}/", file.display())).is_err());

        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn favorites_have_their_own_list_and_leave_the_first_ring_to_recent_folders() {
        let base = env::temp_dir().join(format!("recircles-favorites-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let mut history = History::from_dir(base.join("state")).unwrap();
        let mut dirs = Vec::new();
        for i in 0..9 {
            let dir = base.join(format!("folder-{i:02}"));
            fs::create_dir(&dir).unwrap();
            history.record_path(&dir).unwrap();
            dirs.push(dir);
        }
        let file = base.join("notes.txt");
        fs::write(&file, "hello").unwrap();
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let mut cfg = FilesConfig {
            favorites: vec![
                text(&dirs[1]),
                text(&file),
                text(&base.join("does-not-exist")),
                text(&dirs[4]),
            ],
            ..Default::default()
        };
        cfg.validate();

        // Saved order, without the missing path.
        let shown = favorites(&cfg);
        let labels: Vec<_> = shown.iter().map(FileEntry::label).collect();
        assert_eq!(labels, ["folder-01", "notes.txt", "folder-04"]);
        assert!(shown[0].is_dir && !shown[1].is_dir);

        let recent: Vec<_> = entries("", &history, &cfg)
            .unwrap()
            .into_iter()
            .filter(|entry| !entry.is_home)
            .map(|entry| entry.label())
            .collect();
        assert_eq!(
            recent,
            ["folder-08", "folder-07", "folder-06", "folder-05", "folder-03", "folder-02", "folder-00"]
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_favorite_is_current_while_its_own_folder_is_shown() {
        let folder = Path::new("/srv/media");
        assert!(query_shows_folder("/srv/media/", folder));
        assert!(query_shows_folder("/srv/media", folder));
        assert!(query_shows_folder("/srv/media/hol", folder));
        assert!(!query_shows_folder("/srv/media/holiday/", folder));
        assert!(!query_shows_folder("/srv/", folder));
        assert!(!query_shows_folder("", folder));
    }
}
