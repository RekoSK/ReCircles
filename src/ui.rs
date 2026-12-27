use crate::{
    apps,
    archive::{self, ArchiveFormat, ArchiveTreeEntry, ExtractTarget},
    bluetooth::{self, BluetoothAction, BluetoothState, BluetoothView, PairPrompt},
    clipboard::{self, ClipboardEntry, ClipboardItem},
    config::{self, AppConfig, CompiledKeybinds, ConfigStore, StartTarget},
    drives::{self, DriveEntry, DriveKind, MountError},
    file_op_host::{self, ActiveFileOp, PollResult},
    file_op_protocol::{OpAction, OpNotifier, OpSpec},
    file_ops::{self, ConflictPolicy, DeleteKind, TransferKind},
    files,
    history::History,
    glass::GlassTarget,
    island_morph::{IslandMorphChannel, IslandMorphConfig, MorphRect},
    menu::{
        self, FilePromptAction, FilePromptItem, Menu, Mode, NotificationPromptAction,
        NotificationPromptItem, Target,
    },
    motion::Motion,
    notifications,
    ring::{self, FileMark, Geometry, Palette},
    settings::{
        self, AppearanceToggle, ColorField, KeybindField, SettingsAction, SettingsView, SliderField,
    },
    wifi::{self, WifiAction, WifiState, WifiView},
    windows,
};
use reko_lib::wayland_blur::Blur;
use zeroize::Zeroizing;
use gtk::{
    cairo,
    gdk::{self, keys::constants as key},
    gio, glib,
    prelude::*,
};
use gtk_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    env,
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::Duration,
};

fn build_drive_chips(
    drives: &[DriveEntry],
    hovered: Option<usize>,
    pressed: Option<(usize, u32)>,
) -> Vec<ring::DriveChip<'_>> {
    drives
        .iter()
        .enumerate()
        .map(|(i, d)| ring::DriveChip {
            label: d.label.as_str(),
            icon: match d.kind {
                DriveKind::Usb => ring::Icon::UsbDrive,
                DriveKind::HardDrive => ring::Icon::HardDrive,
            },
            mounted: d.is_mounted(),
            hovered: hovered == Some(i),
            pressed: pressed.is_some_and(|(idx, _)| idx == i),
        })
        .collect()
}

fn build_favorite_chips<'a>(
    favorites: &'a [files::FileEntry],
    labels: &'a [String],
    query: &str,
    hovered: Option<usize>,
    pressed: Option<usize>,
) -> Vec<ring::FavoriteChip<'a>> {
    favorites
        .iter()
        .zip(labels)
        .enumerate()
        .map(|(i, (entry, label))| ring::FavoriteChip {
            label,
            icon: Target::File(entry.clone()).icon(),
            active: entry.is_dir && files::query_shows_folder(query, &entry.path),
            hovered: hovered == Some(i),
            pressed: pressed == Some(i),
        })
        .collect()
}

struct InstanceGuard {
    socket_path: PathBuf,
    replaced: Rc<Cell<bool>>,
    source_active: Rc<Cell<bool>>,
    source_id: Option<glib::SourceId>,
    _listener: UnixListener,
}

impl InstanceGuard {
    fn acquire<F>(on_replaced: F) -> Option<Self>
    where
        F: Fn() + 'static,
    {
        let dir = instance_runtime_dir()?;
        let guard = Self::acquire_in(&dir, on_replaced).ok()?;
        Some(guard)
    }

    fn acquire_in<F>(dir: &Path, on_replaced: F) -> io::Result<Self>
    where
        F: Fn() + 'static,
    {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let lock_path = dir.join("instance.lock");
        let socket_path = dir.join("instance.sock");

        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)?;
        lock.lock()?;

        Self::dismiss_existing(&socket_path);
        match fs::remove_file(&socket_path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }

        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        let accept_listener = listener.try_clone()?;

        let replaced = Rc::new(Cell::new(false));
        let replaced_flag = replaced.clone();
        let source_active = Rc::new(Cell::new(true));
        let active_flag = source_active.clone();
        let source_id = glib::unix_fd_add_local(
            listener.as_raw_fd(),
            glib::IOCondition::IN,
            move |_, _| match accept_listener.accept() {
                Ok(_) => {
                    replaced_flag.set(true);
                    active_flag.set(false);
                    on_replaced();
                    glib::ControlFlow::Break
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => glib::ControlFlow::Continue,
                Err(_) => {
                    active_flag.set(false);
                    glib::ControlFlow::Break
                }
            },
        );

        drop(lock);
        Ok(Self {
            socket_path,
            replaced,
            source_active,
            source_id: Some(source_id),
            _listener: listener,
        })
    }

    fn dismiss_existing(socket_path: &Path) {
        let Ok(mut stream) = UnixStream::connect(socket_path) else {
            return;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
        let _ = stream.write_all(b"quit");
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if let Some(id) = self.source_id.take()
            && self.source_active.get()
        {
            id.remove();
        }
        if !self.replaced.get() {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

fn instance_runtime_dir() -> Option<PathBuf> {
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        })
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))?;
    Some(base.join("recircles"))
}

fn quit_now() {
    for window in gtk::Window::list_toplevels() {
        window.hide();
        if let Ok(dialog) = window.downcast::<gtk::Dialog>() {
            dialog.response(gtk::ResponseType::Cancel);
        }
    }
    if let Some(display) = gdk::Display::default() {
        display.sync();
    }
    if gtk::main_level() > 0 {
        gtk::main_quit();
    }
}

fn icon_paths_cache_path() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("recircles").join("icon-paths-v1.json"));
    }
    let home = env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".cache")
            .join("recircles")
            .join("icon-paths-v1.json"),
    )
}

fn load_icon_path_cache() -> HashMap<String, String> {
    let Some(path) = icon_paths_cache_path() else {
        return HashMap::new();
    };
    let Ok(bytes) = fs::read(&path) else {
        return HashMap::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_icon_path_cache(mut map: HashMap<String, String>) {
    let Some(path) = icon_paths_cache_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    if map.len() > 512 {
        let extra = map.len() - 512;
        let keys: Vec<String> = map.keys().take(extra).cloned().collect();
        for k in keys {
            map.remove(&k);
        }
    }
    let Ok(bytes) = serde_json::to_vec(&map) else {
        return;
    };
    let tmp = parent.join(format!("icon-paths-v1.json.tmp.{}", std::process::id()));
    if fs::write(&tmp, &bytes).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

pub fn run(
    store: ConfigStore,
    config: AppConfig,
    start: Option<StartTarget>,
    morph: Option<IslandMorphConfig>,
    pick_files: bool,
) -> Result<(), String> {
    let palette = config.colors.to_palette()?;
    let keybinds = config.keybinds.compile()?;
    let want_pointer = morph.is_none();
    let want_janodi =
        start.is_none() || matches!(start, Some(StartTarget::Builtin(Mode::Notifications)));
    let want_apps = matches!(start, Some(StartTarget::Builtin(Mode::Apps)));
    let preload = std::thread::spawn(move || {
        std::thread::scope(|scope| {
            let history = scope.spawn(|| {
                History::load().map_err(|e| format!("Could not read usage history: {e}"))
            });
            let pointer_pos =
                want_pointer.then(|| scope.spawn(crate::pointer::hyprland_position));
            let janodi_running =
                want_janodi.then(|| scope.spawn(notifications::is_janodi_running));
            let apps = want_apps.then(|| scope.spawn(apps::try_read_cached));
            let icon_paths = scope.spawn(load_icon_path_cache);
            (
                history
                    .join()
                    .unwrap_or_else(|_| Err("Startup history worker panicked".into())),
                pointer_pos.and_then(|h| h.join().ok().flatten()),
                janodi_running.is_some_and(|h| h.join().unwrap_or(false)),
                apps.and_then(|h| h.join().ok().flatten()),
                icon_paths.join().unwrap_or_default(),
            )
        })
    });

    gdk::set_allowed_backends("wayland");
    glib::set_application_name("ReCircles");
    gtk::init().map_err(|_| {
        "Could not connect to a Wayland display. Run recircles from your Wayland session."
            .to_string()
    })?;
    Blur::prewarm();
    // ReCircles renders its own custom caret and keeps the GTK Entry invisible
    // (opacity 0). Disable GTK's cursor-blink timer so it never wakes the frame
    // clock or invalidates (0, 0) every 600 ms.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_cursor_blink(false);
    }
    if !gtk_layer_shell::is_supported() {
        return Err("This compositor does not advertise the Wayland layer-shell protocol.".into());
    }
    let display = gdk::Display::default().ok_or("No Wayland display")?;
    let monitors: Vec<_> = (0..display.n_monitors())
        .filter_map(|i| display.monitor(i))
        .collect();
    if monitors.is_empty() {
        return Err("No connected outputs".into());
    }
    let instance_guard = Rc::new(RefCell::new(InstanceGuard::acquire(quit_now)));
    let (history_res, pointer_pos, janodi_running, preloaded_apps, icon_path_cache) = preload
        .join()
        .map_err(|_| "Startup preload worker panicked".to_string())?;
    let history = history_res?;

    if let Some(morph_cfg) = morph
        && let Some(channel) = IslandMorphChannel::connect(&morph_cfg.socket_path)
    {
        let monitor = monitors
            .iter()
            .find(|m| {
                let rect = m.geometry();
                let lx = morph_cfg.from_global.cx - f64::from(rect.x());
                let ly = morph_cfg.from_global.cy - f64::from(rect.y());
                (0.0..f64::from(rect.width())).contains(&lx)
                    && (0.0..f64::from(rect.height())).contains(&ly)
            })
            .unwrap_or(&monitors[0]);
        let rect = monitor.geometry();
        let from_local = morph_cfg.from_global.to_local(rect.x(), rect.y());
        let return_pill_local = morph_cfg.return_pill_global.to_local(rect.x(), rect.y());
        let session = IslandMorphSession {
            from_local,
            return_pill_local: Cell::new(return_pill_local),
            animate_override: morph_cfg.animate,
            channel: RefCell::new(channel),
            hide_scheduled: Cell::new(false),
            pending_close_pill: Cell::new(None),
            handoff_clear_exit: Cell::new(false),
            exit_scheduled: Cell::new(false),
        };
        let picker = Picker::new(
            monitor,
            history,
            store,
            config,
            palette,
            keybinds,
            start,
            pick_files,
            janodi_running,
            preloaded_apps,
            icon_path_cache,
            instance_guard.clone(),
            Some(session),
        );
        picker.place((from_local.cx, from_local.cy));
        picker.current_window().show_all();
        gtk::main();
        return Ok(());
    }

    if let Some((x, y)) = pointer_pos {
        for monitor in &monitors {
            let rect = monitor.geometry();
            let local = (x - f64::from(rect.x()), y - f64::from(rect.y()));
            if (0.0..f64::from(rect.width())).contains(&local.0)
                && (0.0..f64::from(rect.height())).contains(&local.1)
            {
                let picker = Picker::new(
                    monitor,
                    history,
                    store,
                    config,
                    palette,
                    keybinds,
                    start,
                    pick_files,
                    janodi_running,
                    preloaded_apps,
                    icon_path_cache,
                    instance_guard.clone(),
                    None,
                );
                picker.place(local);
                picker.current_window().show_all();
                gtk::main();
                return Ok(());
            }
        }
    }

    let surfaces: Vec<_> = monitors
        .iter()
        .map(|monitor| {
            Picker::new(
                monitor,
                history.clone(),
                store.clone(),
                config.clone(),
                palette,
                keybinds.clone(),
                start.clone(),
                pick_files,
                janodi_running,
                preloaded_apps.clone(),
                icon_path_cache.clone(),
                instance_guard.clone(),
                None,
            )
        })
        .collect();
    // Wayland gives us the pointer position in surface coordinates on enter. Map
    // transparent surfaces on each output and keep only the one under the cursor.
    let active = Rc::new(Cell::new(None));
    for (i, picker) in surfaces.iter().enumerate() {
        let peers = surfaces.clone();
        let active = active.clone();
        picker.area.connect_enter_notify_event(move |_, event| {
            if active.get().is_none() {
                active.set(Some(i));
                for (n, peer) in peers.iter().enumerate() {
                    if n != i {
                        peer.current_window().hide();
                    }
                }
                peers[i].place(event.position());
            }
            glib::Propagation::Proceed
        });
    }
    for (i, picker) in surfaces.iter().enumerate() {
        if active.get().is_none_or(|chosen| chosen == i) {
            picker.current_window().show_all();
        }
    }
    // Keyboard-only seats have no pointer-enter event.
    let fallback = surfaces.clone();
    glib::timeout_add_local_once(Duration::from_millis(250), move || {
        if active.get().is_none() {
            active.set(Some(0));
            for p in &fallback[1..] {
                p.current_window().hide();
            }
            let p = &fallback[0];
            p.place((
                p.area.allocated_width() as f64 / 2.,
                p.area.allocated_height() as f64 / 2.,
            ));
        }
    });
    gtk::main();
    Ok(())
}

#[derive(Default)]
struct ScrollPager {
    accum: f64,
}

impl ScrollPager {
    fn reset(&mut self) {
        self.accum = 0.0;
    }

    fn smooth(&mut self, dx: f64, dy: f64, is_stop: bool, touchpad: bool) -> isize {
        if is_stop {
            self.reset();
            return 0;
        }
        let delta = if dy.abs() >= dx.abs() { dy } else { dx };
        if delta == 0.0 {
            return 0;
        }
        if self.accum != 0.0 && self.accum.signum() != delta.signum() {
            self.accum = 0.0;
        }
        self.accum += delta;
        let threshold = if touchpad { 3.0 } else { 1.0 };
        if self.accum.abs() >= threshold {
            let step = self.accum.signum() as isize;
            self.accum = 0.0;
            step
        } else {
            0
        }
    }
}

enum CustomLevel {
    Root,
    Submenu(String),
    InlineList(config::SubmenuConfig),
    InlineCircle(config::SubmenuConfig),
}

struct ActiveCustomMenu {
    name: String,
    config: config::MenuConfig,
    /// Submenu navigation stack within this menu.
    stack: Vec<CustomLevel>,
}

impl ActiveCustomMenu {
    fn new(name: String, config: config::MenuConfig) -> Self {
        Self {
            name,
            config,
            stack: vec![CustomLevel::Root],
        }
    }

    fn current_title(&self) -> &str {
        match self.stack.last() {
            None | Some(CustomLevel::Root) => self.config.display_title(&self.name),
            Some(CustomLevel::Submenu(key)) => self
                .config
                .submenus
                .get(key)
                .map_or(key.as_str(), |sub| sub.display_title(key)),
            Some(CustomLevel::InlineList(sub)) | Some(CustomLevel::InlineCircle(sub)) => {
                sub.display_title(&self.name)
            }
        }
    }

    fn current_layout(&self) -> config::MenuLayout {
        match self.stack.last() {
            None | Some(CustomLevel::Root) => self.config.layout,
            Some(CustomLevel::Submenu(key)) => self
                .config
                .submenus
                .get(key)
                .map_or(config::MenuLayout::Ring, |sub| sub.layout),
            Some(CustomLevel::InlineList(sub)) | Some(CustomLevel::InlineCircle(sub)) => {
                sub.layout
            }
        }
    }

    fn current_level_key(&self) -> String {
        let depth = self.stack.len();
        match self.stack.last() {
            None | Some(CustomLevel::Root) => format!("{}:root", self.name),
            Some(CustomLevel::Submenu(key)) => format!("{}:sub:{depth}:{key}", self.name),
            Some(CustomLevel::InlineList(sub)) => {
                format!("{}:list:{depth}:{}", self.name, sub.display_title(&self.name))
            }
            Some(CustomLevel::InlineCircle(sub)) => {
                format!(
                    "{}:circle:{depth}:{}",
                    self.name,
                    sub.display_title(&self.name)
                )
            }
        }
    }

    fn current_circle_config(&self) -> Option<crate::circle::CircleConfig> {
        if self.current_layout() != config::MenuLayout::Circle {
            return None;
        }
        match self.stack.last() {
            None | Some(CustomLevel::Root) => Some(self.config.circle.clone()),
            Some(CustomLevel::Submenu(key)) => {
                self.config.submenus.get(key).map(|sub| sub.circle.clone())
            }
            Some(CustomLevel::InlineCircle(sub)) => Some(sub.circle.clone()),
            Some(CustomLevel::InlineList(_)) => None,
        }
    }

    fn current_prompt(&self) -> Option<&str> {
        match self.stack.last() {
            None | Some(CustomLevel::Root) => self.config.prompt.as_deref(),
            Some(CustomLevel::Submenu(key)) => self
                .config
                .submenus
                .get(key)
                .and_then(|sub| sub.prompt.as_deref()),
            Some(CustomLevel::InlineList(sub)) | Some(CustomLevel::InlineCircle(sub)) => {
                sub.prompt.as_deref()
            }
        }
        .filter(|s| !s.trim().is_empty())
    }

    fn current_items(&self) -> Vec<config::MenuItem> {
        match self.stack.last() {
            None | Some(CustomLevel::Root) => self.config.resolved_items(),
            Some(CustomLevel::Submenu(key)) => self
                .config
                .submenus
                .get(key)
                .map_or_else(Vec::new, config::SubmenuConfig::resolved_items),
            Some(CustomLevel::InlineList(sub)) => sub.resolved_items(),
            Some(CustomLevel::InlineCircle(_)) => Vec::new(),
        }
    }

    fn current_input_action(
        &self,
    ) -> Option<(
        config::InputPromptConfig,
        Option<String>,
        Option<String>,
        bool,
        Option<bool>,
    )> {
        if self.current_layout() != config::MenuLayout::Input {
            return None;
        }
        match self.stack.last() {
            None | Some(CustomLevel::Root) => Some((
                self.config.input_prompt(&self.name),
                self.config.command.clone(),
                self.config.submenu.clone(),
                self.config.reload,
                Some(self.config.loading_animation),
            )),
            Some(CustomLevel::Submenu(key)) => {
                let sub = self.config.submenus.get(key)?;
                Some((
                    sub.input_prompt(key),
                    sub.command.clone(),
                    sub.submenu.clone(),
                    sub.reload,
                    sub.loading_animation,
                ))
            }
            Some(CustomLevel::InlineList(_)) | Some(CustomLevel::InlineCircle(_)) => None,
        }
    }

    fn current_on_open(&self) -> Option<&str> {
        match self.stack.last() {
            None | Some(CustomLevel::Root) => self.config.on_open.as_deref(),
            Some(CustomLevel::Submenu(key)) => self
                .config
                .submenus
                .get(key)
                .and_then(|sub| sub.on_open.as_deref()),
            Some(CustomLevel::InlineList(sub)) | Some(CustomLevel::InlineCircle(sub)) => {
                sub.on_open.as_deref()
            }
        }
    }

    fn current_loading_animation(&self) -> bool {
        match self.stack.last() {
            None | Some(CustomLevel::Root) => self.config.loading_animation,
            Some(CustomLevel::Submenu(key)) => self
                .config
                .submenus
                .get(key)
                .and_then(|sub| sub.loading_animation)
                .unwrap_or(self.config.loading_animation),
            Some(CustomLevel::InlineList(sub)) | Some(CustomLevel::InlineCircle(sub)) => sub
                .loading_animation
                .unwrap_or(self.config.loading_animation),
        }
    }

    fn submenu_refresh_info(&self, key: &str) -> Result<(Option<String>, bool), String> {
        let Some(sub) = self.config.submenus.get(key) else {
            return Err(format!("Unknown submenu {key:?}."));
        };
        let spin = sub
            .loading_animation
            .unwrap_or(self.config.loading_animation);
        Ok((sub.on_open.clone(), spin))
    }

    fn push_submenu(&mut self, key: String) -> Result<(), String> {
        if !self.config.submenus.contains_key(&key) {
            return Err(format!("Unknown submenu {key:?}."));
        }
        self.stack.push(CustomLevel::Submenu(key));
        Ok(())
    }

    fn push_inline_list(&mut self, sub: config::SubmenuConfig) {
        self.stack.push(CustomLevel::InlineList(sub));
    }

    fn push_inline_circle(&mut self, sub: config::SubmenuConfig) {
        self.stack.push(CustomLevel::InlineCircle(sub));
    }

    fn pop_submenu(&mut self) -> bool {
        if self.stack.len() > 1 {
            self.stack.pop();
            true
        } else {
            false
        }
    }
}

enum InputCallback {
    BluetoothAlias,
    BluetoothPin {
        reply: mpsc::Sender<Option<String>>,
    },
    WifiPassword {
        ssid: String,
        saved_uuid: Option<String>,
    },
    WifiHiddenSsid,
    WifiHiddenPassword {
        ssid: String,
    },
    CustomAction {
        command: Option<String>,
        submenu: Option<String>,
        reload: bool,
        loading_animation: Option<bool>,
        pop_on_exit: bool,
    },
    SettingsColorHex(ColorField),
    SettingsKeybind(KeybindField),
    SettingsMainMenuLabel(usize),
    SettingsMainMenuIcon(usize),
    RenameFile {
        path: PathBuf,
    },
    CreateFileEntry {
        dir: PathBuf,
    },
    CreateArchive {
        format: ArchiveFormat,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        encrypted: bool,
    },
    CreateArchivePassword {
        format: ArchiveFormat,
        sources: Vec<PathBuf>,
        dest_path: PathBuf,
    },
    ExtractArchivePassword {
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        target: ExtractTarget,
    },
    OpenArchivePassword {
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        folder_stem: String,
        encrypted: bool,
    },
    ExtractMembersPassword {
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        members: Vec<String>,
        cut: bool,
    },
    RenameApp {
        id: String,
        original_name: String,
        mode: config::AppRenameMode,
    },
}

struct ActiveInputPrompt {
    title: String,
    placeholder: String,
    text: String,
    error: Option<String>,
    password: bool,
    reveal_password: bool,
    allow_empty: bool,
    selected_button: Option<usize>,
    pressed_button: Option<usize>,
    saved_query: String,
    color: Option<ring::explorer::ColorPickerState>,
    callback: InputCallback,
}

impl ActiveInputPrompt {
    fn clear_sensitive(&mut self) {
        if self.password {
            wipe_string(&mut self.text);
            self.reveal_password = false;
        }
    }

    fn finish_and_clear_sensitive(mut self) -> (String, InputCallback, bool) {
        let was_password = self.password;
        self.clear_sensitive();
        (self.saved_query, self.callback, was_password)
    }

    fn transition_to_hidden_password(&mut self, ssid: String) {
        self.title = format!("{ssid} Password");
        self.text.clear();
        self.error = None;
        self.password = true;
        self.reveal_password = false;
        self.allow_empty = true;
        self.selected_button = None;
        self.pressed_button = None;
        self.callback = InputCallback::WifiHiddenPassword { ssid };
    }

    fn transition_to_archive_password(
        &mut self,
        format: ArchiveFormat,
        sources: Vec<PathBuf>,
        dest_path: PathBuf,
    ) {
        self.title = "Archive Password".into();
        self.placeholder = "Archive password…".into();
        self.text.clear();
        self.error = None;
        self.password = true;
        self.reveal_password = false;
        self.allow_empty = false;
        self.selected_button = None;
        self.pressed_button = None;
        self.callback = InputCallback::CreateArchivePassword {
            format,
            sources,
            dest_path,
        };
    }

    fn to_input_state(
        &self,
        cursor: usize,
        selection: Option<(usize, usize)>,
        shortcuts: bool,
        accent: ring::Rgb,
    ) -> ring::explorer::InputState {
        let char_count = self.text.chars().count();
        ring::explorer::InputState {
            title: self.title.clone(),
            placeholder: self.placeholder.clone(),
            text: self.text.clone(),
            error: self.error.clone(),
            password: self.password,
            reveal_password: self.reveal_password,
            cursor: cursor.min(char_count),
            selection: selection.map(|(s, e)| (s.min(char_count), e.min(char_count))),
            selected_button: self.selected_button,
            pressed_button: self.pressed_button,
            shortcuts,
            accent,
            color: self.color,
        }
    }
}

fn sanitize_input_snapshot(mut state: ring::explorer::InputState) -> ring::explorer::InputState {
    if state.password {
        let char_count = state.text.chars().count();
        wipe_string(&mut state.text);
        state.text = "•".repeat(char_count);
        state.reveal_password = false;
        state.cursor = state.cursor.min(char_count);
        state.selection = state
            .selection
            .map(|(s, e)| (s.min(char_count), e.min(char_count)));
    }
    state
}

fn wipe_string(s: &mut String) {
    // SAFETY: writing zero bytes preserves valid UTF-8 and we immediately clear the string.
    unsafe {
        for byte in s.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

enum CustomRefreshTarget {
    /// Enter a custom menu after its `on_open` command finishes (keeps the previous screen visible).
    Enter,
    /// Push a submenu after its refresh commands finish (keeps the parent screen visible).
    Submenu(String),
    /// Swap the reloaded config into the currently active custom menu/submenu.
    Current,
}

#[derive(Clone, Copy)]
enum ColorDrag {
    Sv,
    Hue,
}

struct ActiveArchiveView {
    format: ArchiveFormat,
    archive_path: PathBuf,
    dest_dir: PathBuf,
    folder_stem: String,
    encrypted: bool,
    password: Option<Zeroizing<String>>,
    entries: Vec<ArchiveTreeEntry>,
    subdir: String,
    saved_query: String,
}

impl ActiveArchiveView {
    fn archive_name(&self) -> String {
        self.archive_path
            .file_name()
            .unwrap_or(self.archive_path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }

    fn title(&self) -> String {
        let name = self.archive_name();
        if self.subdir.is_empty() {
            name
        } else {
            format!("{name}/{}", self.subdir)
        }
    }

    fn items(&self, query: &str) -> Vec<Target> {
        archive::children_at_subdir(&self.entries, &self.subdir, query)
            .into_iter()
            .map(|entry| {
                Target::File(files::FileEntry {
                    path: PathBuf::from(entry.path),
                    is_dir: entry.is_dir,
                    is_home: false,
                    completion: None,
                })
            })
            .collect()
    }

    fn step_up_subdir(&mut self) -> bool {
        if self.subdir.is_empty() {
            return false;
        }
        if let Some(pos) = self.subdir.rfind('/') {
            self.subdir.truncate(pos);
        } else {
            self.subdir.clear();
        }
        true
    }
}

struct ArchiveSelection {
    op: FileMark,
    format: ArchiveFormat,
    archive_path: PathBuf,
    encrypted: bool,
    password: Option<Zeroizing<String>>,
    members: Vec<String>,
    set: HashSet<String>,
}

impl ArchiveSelection {
    fn new_for_view(view: &ActiveArchiveView, op: FileMark) -> Self {
        Self {
            op,
            format: view.format,
            archive_path: view.archive_path.clone(),
            encrypted: view.encrypted,
            password: view.password.clone(),
            members: Vec::new(),
            set: HashSet::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    fn is_animated(&self) -> bool {
        !self.members.is_empty() && self.op.is_animated()
    }

    fn mark_for(&self, archive_path: &Path, member: &Path) -> Option<FileMark> {
        if self.archive_path != archive_path {
            return None;
        }
        let key = member.to_string_lossy();
        self.set.contains(key.as_ref()).then_some(self.op)
    }

    fn badge(&self) -> Option<(FileMark, String)> {
        let n = self.members.len();
        if n == 0 {
            return None;
        }
        let label = match self.op {
            FileMark::Copy => format!("Copy {n}"),
            FileMark::Cut => format!("Move {n}"),
            FileMark::Selected => format!("Selected {n}"),
            FileMark::Delete | FileMark::Favorite => return None,
        };
        Some((self.op, label))
    }

    fn idle_hint(&self) -> Option<String> {
        let n = self.members.len();
        if n == 0 {
            return None;
        }
        let unit = if n == 1 { "item" } else { "items" };
        let text = match self.op {
            FileMark::Copy => format!("Ready to copy {n} {unit} from archive · Paste in a folder"),
            FileMark::Cut => format!("Ready to move {n} {unit} from archive · Paste in a folder"),
            FileMark::Selected => format!("{n} {unit} selected · Ctrl+C copy or Ctrl+X cut"),
            FileMark::Delete | FileMark::Favorite => return None,
        };
        Some(text)
    }

    fn stage_member(&mut self, op: FileMark, member: String) -> usize {
        if self.op == FileMark::Selected && !self.members.is_empty() {
            self.op = op;
            if self.set.insert(member.clone()) {
                self.members.push(member);
            }
            return self.members.len();
        }
        if self.op == op {
            if self.set.insert(member.clone()) {
                self.members.push(member);
            }
            return self.members.len();
        }
        if self.set.contains(&member) {
            self.op = op;
            return self.members.len();
        }
        self.members.clear();
        self.set.clear();
        self.op = op;
        self.set.insert(member.clone());
        self.members.push(member);
        1
    }

    fn toggle_member(&mut self, member: String) -> usize {
        if self.set.remove(&member) {
            self.members.retain(|m| m != &member);
            self.members.len()
        } else {
            self.stage_member(self.op, member)
        }
    }

    fn convert_selected(&mut self, op: FileMark) -> Option<usize> {
        if self.op == FileMark::Selected && !self.members.is_empty() {
            self.op = op;
            Some(self.members.len())
        } else {
            None
        }
    }

    fn select_all(&mut self, members: Vec<String>) -> usize {
        if members.is_empty() {
            return 0;
        }
        let keep_op = matches!(self.op, FileMark::Copy | FileMark::Cut) && !self.members.is_empty();
        if !keep_op {
            self.op = FileMark::Selected;
        }
        self.members.clear();
        self.set.clear();
        for m in members {
            if self.set.insert(m.clone()) {
                self.members.push(m);
            }
        }
        self.members.len()
    }
}

#[derive(Default)]
struct FileSelection {
    op: Option<FileMark>,
    paths: Vec<PathBuf>,
    set: HashSet<PathBuf>,
}

impl FileSelection {
    fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    fn clear(&mut self) -> bool {
        let had = !self.paths.is_empty();
        self.op = None;
        self.paths.clear();
        self.set.clear();
        had
    }

    fn mark_for(&self, path: &Path) -> Option<FileMark> {
        let op = self.op?;
        self.set.contains(path).then_some(op)
    }

    fn is_animated(&self) -> bool {
        !self.paths.is_empty() && self.op.is_some_and(FileMark::is_animated)
    }

    fn badge(&self) -> Option<(FileMark, String)> {
        let op = self.op?;
        let n = self.paths.len();
        if n == 0 {
            return None;
        }
        let label = match op {
            FileMark::Copy => format!("Copy {n}"),
            FileMark::Cut => format!("Move {n}"),
            FileMark::Delete => format!("Delete {n}"),
            FileMark::Selected => format!("Selected {n}"),
            FileMark::Favorite => return None,
        };
        Some((op, label))
    }

    fn idle_hint(&self) -> Option<String> {
        let op = self.op?;
        let n = self.paths.len();
        if n == 0 {
            return None;
        }
        let unit = if n == 1 { "item" } else { "items" };
        let text = match op {
            FileMark::Copy => format!("Ready to copy {n} {unit} · Paste or unselect"),
            FileMark::Cut => format!("Ready to move {n} {unit} · Paste or unselect"),
            FileMark::Delete => format!("{n} {unit} marked for delete · Press Delete"),
            FileMark::Selected => format!("{n} {unit} selected · Copy, move, delete, or archive"),
            FileMark::Favorite => return None,
        };
        Some(text)
    }

    fn stage_item(&mut self, op: FileMark, path: PathBuf) -> usize {
        if self.op == Some(FileMark::Selected) && !self.paths.is_empty() {
            self.op = Some(op);
            if self.set.insert(path.clone()) {
                self.paths.push(path);
            }
            return self.paths.len();
        }
        if self.op == Some(op) {
            if self.set.insert(path.clone()) {
                self.paths.push(path);
            }
            return self.paths.len();
        }
        if self.set.contains(&path) {
            self.op = Some(op);
            return self.paths.len();
        }
        self.paths.clear();
        self.set.clear();
        self.op = Some(op);
        self.set.insert(path.clone());
        self.paths.push(path);
        1
    }

    fn convert_selected(&mut self, op: FileMark) -> Option<usize> {
        if self.op == Some(FileMark::Selected) && !self.paths.is_empty() {
            self.op = Some(op);
            Some(self.paths.len())
        } else {
            None
        }
    }

    fn toggle_item(&mut self, path: PathBuf) -> usize {
        if self.set.remove(&path) {
            self.paths.retain(|selected| selected != &path);
            if self.paths.is_empty() {
                self.op = None;
            }
            self.paths.len()
        } else {
            self.stage_item(self.op.unwrap_or(FileMark::Selected), path)
        }
    }

    fn select_all(&mut self, entries: Vec<PathBuf>) -> usize {
        if entries.is_empty() {
            return 0;
        }
        let keep_op = matches!(
            self.op,
            Some(FileMark::Copy | FileMark::Cut | FileMark::Delete)
        ) && !self.paths.is_empty();
        if !keep_op {
            self.paths.clear();
            self.set.clear();
            self.op = Some(FileMark::Selected);
        }
        for path in entries {
            if self.set.insert(path.clone()) {
                self.paths.push(path);
            }
        }
        self.paths.len()
    }

    fn replace_path(&mut self, old: &Path, new: PathBuf) {
        if self.set.remove(old) {
            self.set.insert(new.clone());
            for path in &mut self.paths {
                if path == old {
                    *path = new.clone();
                }
            }
        }
    }
}

#[derive(Default)]
struct NotificationSelection {
    ids: Vec<u32>,
    set: HashSet<u32>,
}

impl NotificationSelection {
    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn clear(&mut self) -> bool {
        let had = !self.ids.is_empty();
        self.ids.clear();
        self.set.clear();
        had
    }

    fn mark_for(&self, id: u32) -> Option<FileMark> {
        self.set.contains(&id).then_some(FileMark::Delete)
    }

    fn toggle(&mut self, id: u32) -> (bool, usize) {
        if self.set.remove(&id) {
            self.ids.retain(|&existing| existing != id);
            (false, self.ids.len())
        } else {
            self.set.insert(id);
            self.ids.push(id);
            (true, self.ids.len())
        }
    }

    fn select_all(&mut self, ids: Vec<u32>) -> usize {
        for id in ids {
            if self.set.insert(id) {
                self.ids.push(id);
            }
        }
        self.ids.len()
    }

    fn retain_existing(&mut self, items: &[notifications::NotificationItem]) {
        if self.ids.is_empty() {
            return;
        }
        let existing: HashSet<u32> = items.iter().map(|i| i.id).collect();
        self.ids.retain(|id| existing.contains(id));
        self.set.retain(|id| existing.contains(id));
    }

    fn remove_ids(&mut self, removed: &[u32]) {
        if removed.is_empty() || self.ids.is_empty() {
            return;
        }
        for id in removed {
            self.set.remove(id);
        }
        self.ids.retain(|id| self.set.contains(id));
    }

    fn badge(&self) -> Option<(FileMark, String)> {
        let n = self.ids.len();
        if n == 0 {
            None
        } else {
            Some((FileMark::Delete, format!("Delete {n}")))
        }
    }

    fn idle_hint(&self) -> Option<String> {
        let n = self.ids.len();
        if n == 0 {
            return None;
        }
        let unit = if n == 1 {
            "notification"
        } else {
            "notifications"
        };
        Some(format!("{n} {unit} marked for delete · Press Delete"))
    }
}

struct ActiveNotificationPrompt {
    ids: Vec<u32>,
    saved_query: String,
}

enum ClipboardEdit {
    Delete(Vec<String>),
}

struct ActiveClipboardPrompt {
    edit: ClipboardEdit,
    saved_query: String,
}

impl ActiveClipboardPrompt {
    fn content(&self) -> (&'static str, String, Vec<Target>) {
        let (title, message, confirm) = match &self.edit {
            ClipboardEdit::Delete(ids) => {
                let count = ids.len();
                (
                    "Are you sure?",
                    format!("Delete {count} clipboard entries?"),
                    ClipboardEntry::ConfirmDelete {
                        label: format!("Delete {count} entries"),
                    },
                )
            }
        };
        let choices = vec![
            Target::Clipboard(confirm),
            Target::Clipboard(ClipboardEntry::CancelDelete),
        ];
        (title, message, choices)
    }
}

fn clipboard_target_id(target: &Target) -> Option<&str> {
    match target {
        Target::Clipboard(ClipboardEntry::Item(item)) => Some(&item.id),
        _ => None,
    }
}

impl ActiveNotificationPrompt {
    fn title(&self) -> String {
        "Are you sure?".into()
    }

    fn idle_message(&self) -> String {
        let n = self.ids.len();
        let unit = if n == 1 {
            "notification"
        } else {
            "notifications"
        };
        format!("Delete {n} {unit}?")
    }

    fn items(&self) -> Vec<Target> {
        let n = self.ids.len();
        let unit = if n == 1 {
            "notification"
        } else {
            "notifications"
        };
        vec![
            Target::NotificationPrompt(NotificationPromptItem {
                label: format!("Delete {n} {unit}"),
                detail: format!("Permanently remove {n} {unit} from JANODI"),
                icon: ring::Icon::Forget,
                action: NotificationPromptAction::ConfirmDelete,
            }),
            Target::NotificationPrompt(NotificationPromptItem {
                label: "Cancel".into(),
                detail: "Keep selected notifications".into(),
                icon: ring::Icon::ToggleOff,
                action: NotificationPromptAction::CancelDelete,
            }),
        ]
    }
}

enum ActiveFilePrompt {
    ConfirmDelete {
        paths: Vec<PathBuf>,
        saved_query: String,
    },
    PasteConflict {
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        conflicts: Vec<String>,
        has_dir_conflict: bool,
        saved_query: String,
    },
    CreateEntryKind {
        dir: PathBuf,
        name: String,
        saved_query: String,
    },
    ArchiveFormat {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        saved_query: String,
    },
    ArchiveEncryption {
        format: ArchiveFormat,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        saved_query: String,
    },
    ExtractArchive {
        format: ArchiveFormat,
        file: files::FileEntry,
        dest_dir: PathBuf,
        folder_stem: String,
        encrypted: bool,
        encrypted_headers: bool,
        saved_query: String,
    },
    ExtractArchiveItem {
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        folder_stem: String,
        encrypted: bool,
        password: Option<Zeroizing<String>>,
        member_path: String,
        member_label: String,
        archive_saved_query: String,
        saved_query: String,
    },
}

impl ActiveFilePrompt {
    fn saved_query(&self) -> &str {
        match self {
            Self::ConfirmDelete { saved_query, .. }
            | Self::PasteConflict { saved_query, .. }
            | Self::CreateEntryKind { saved_query, .. }
            | Self::ArchiveFormat { saved_query, .. }
            | Self::ArchiveEncryption { saved_query, .. }
            | Self::ExtractArchive { saved_query, .. }
            | Self::ExtractArchiveItem { saved_query, .. } => saved_query,
        }
    }

    fn title(&self) -> String {
        match self {
            Self::ConfirmDelete { paths, .. } => {
                if paths.len() == 1 {
                    let name = paths[0]
                        .file_name()
                        .unwrap_or(paths[0].as_os_str())
                        .to_string_lossy();
                    format!("Delete \"{name}\"?")
                } else {
                    format!("Delete {} items?", paths.len())
                }
            }
            Self::PasteConflict { conflicts, .. } => {
                if conflicts.len() == 1 {
                    format!("\"{}\" already exists", conflicts[0])
                } else {
                    format!("{} items already exist", conflicts.len())
                }
            }
            Self::CreateEntryKind { name, .. } => format!("Create \"{name}\" as…"),
            Self::ArchiveFormat { sources, .. } => {
                if sources.len() == 1 {
                    let name = sources[0]
                        .file_name()
                        .unwrap_or(sources[0].as_os_str())
                        .to_string_lossy();
                    format!("Archive \"{name}\"")
                } else {
                    format!("Archive {} items", sources.len())
                }
            }
            Self::ArchiveEncryption { format, .. } => {
                format!("Encrypt Archive ({})?", format.extension())
            }
            Self::ExtractArchive { file, .. } => format!("Extract \"{}\"", file.label()),
            Self::ExtractArchiveItem { member_label, .. } => {
                format!("Extract \"{member_label}\"?")
            }
        }
    }

    fn idle_message(&self) -> String {
        match self {
            Self::ConfirmDelete { .. } => "Choose how to remove the selected files".into(),
            Self::PasteConflict { .. } => "Choose how to resolve existing items".into(),
            Self::CreateEntryKind { .. } => "Choose whether to create a file or a folder".into(),
            Self::ArchiveFormat { .. } => "Choose an archive format".into(),
            Self::ArchiveEncryption { .. } => "Choose whether to encrypt the archive".into(),
            Self::ExtractArchive { encrypted, .. } => {
                if *encrypted {
                    "Password-protected · Choose how to extract or open".into()
                } else {
                    "Choose how to extract or browse this archive".into()
                }
            }
            Self::ExtractArchiveItem { .. } => "Extract this file or the full archive".into(),
        }
    }

    fn items(&self) -> Vec<Target> {
        match self {
            Self::ConfirmDelete { .. } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: "Move to Trash".into(),
                    detail: "Move to system trash (recoverable)".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::TrashDelete,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Delete Permanently".into(),
                    detail: "Remove permanently from disk".into(),
                    icon: ring::Icon::Forget,
                    action: FilePromptAction::PermanentDelete,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Keep selected files".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelDelete,
                }),
            ],
            Self::PasteConflict {
                has_dir_conflict, ..
            } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: "Rename (keep both)".into(),
                    detail: "Keep both (append copy suffix)".into(),
                    icon: ring::Icon::ToggleOn,
                    action: FilePromptAction::RenamePaste,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: if *has_dir_conflict {
                        "Merge / Overwrite".into()
                    } else {
                        "Overwrite".into()
                    },
                    detail: if *has_dir_conflict {
                        "Merge folders and replace existing files".into()
                    } else {
                        "Replace existing files".into()
                    },
                    icon: ring::Icon::Forget,
                    action: FilePromptAction::MergeOverwritePaste,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Stop paste operation".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelPaste,
                }),
            ],
            Self::CreateEntryKind { name, .. } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: "Create File".into(),
                    detail: format!("Create empty file \"{name}\""),
                    icon: ring::Icon::File,
                    action: FilePromptAction::CreateFile,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Create Folder".into(),
                    detail: format!("Create folder \"{name}\""),
                    icon: ring::Icon::Folder,
                    action: FilePromptAction::CreateFolder,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Do not create anything".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelCreate,
                }),
            ],
            Self::ArchiveFormat { .. } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: "tar.gz".into(),
                    detail: "Create a gzip-compressed .tar.gz archive".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::ArchiveTarGz,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "zip".into(),
                    detail: "Create a compressed .zip archive".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::ArchiveZip,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "7z".into(),
                    detail: "Create a compressed .7z archive".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::ArchiveSevenZ,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Do not create an archive".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelArchive,
                }),
            ],
            Self::ArchiveEncryption { .. } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: "No Encryption".into(),
                    detail: "Create an unencrypted archive".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::ArchiveNoEncryption,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Encrypt with Password".into(),
                    detail: "Protect the archive with a password".into(),
                    icon: ring::Icon::WifiLocked,
                    action: FilePromptAction::ArchiveEncrypt,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Do not create an archive".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelArchiveEncryption,
                }),
            ],
            Self::ExtractArchive { folder_stem, .. } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: format!("Extract to \"{folder_stem}/\""),
                    detail: format!("Extract contents into new folder \"{folder_stem}\""),
                    icon: ring::Icon::Folder,
                    action: FilePromptAction::ExtractSubfolder,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Extract Here".into(),
                    detail: "Extract directly into this folder".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::ExtractHere,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Open".into(),
                    detail: "Browse files inside this archive before extracting".into(),
                    icon: ring::Icon::Submenu,
                    action: FilePromptAction::OpenArchive,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Do not extract this archive".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelExtract,
                }),
            ],
            Self::ExtractArchiveItem {
                folder_stem,
                member_label,
                ..
            } => vec![
                Target::FilePrompt(FilePromptItem {
                    label: format!("Extract \"{member_label}\""),
                    detail: "Extract only this file next to the archive".into(),
                    icon: ring::Icon::File,
                    action: FilePromptAction::ExtractSelectedItem,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: format!("Extract Archive to \"{folder_stem}/\""),
                    detail: format!("Extract full archive into new folder \"{folder_stem}\""),
                    icon: ring::Icon::Folder,
                    action: FilePromptAction::ExtractSubfolder,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Extract Archive Here".into(),
                    detail: "Extract full archive directly into the archive's folder".into(),
                    icon: ring::Icon::Files,
                    action: FilePromptAction::ExtractHere,
                }),
                Target::FilePrompt(FilePromptItem {
                    label: "Cancel".into(),
                    detail: "Keep browsing this archive".into(),
                    icon: ring::Icon::ToggleOff,
                    action: FilePromptAction::CancelExtract,
                }),
            ],
        }
    }
}

const DND_TARGET_URI_LIST: u32 = 0;
const DND_TARGET_GNOME_COPIED: u32 = 1;
const DND_TARGET_TEXT: u32 = 2;

struct PendingFileDrag {
    start: (f64, f64),
    paths: Vec<PathBuf>,
    label: String,
    icon: ring::Icon,
    press_event: gdk::Event,
}

struct ActiveFileDrag {
    paths: Vec<PathBuf>,
    label: String,
    delivered: bool,
    failed: bool,
    hid_overlay: bool,
}

fn drag_paths_for_file(selection: &FileSelection, clicked: &Path) -> Vec<PathBuf> {
    if !selection.is_empty() && selection.set.contains(clicked) {
        selection.paths.clone()
    } else {
        vec![clicked.to_path_buf()]
    }
}

fn paths_to_file_uris(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| gio::File::for_path(p).uri().to_string())
        .collect()
}

fn gnome_copied_files_payload(uris: &[String], is_move: bool) -> String {
    let mut out = String::from(if is_move { "cut" } else { "copy" });
    for uri in uris {
        out.push('\n');
        out.push_str(uri);
    }
    out
}

fn plain_text_paths_payload(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

struct IslandMorphSession {
    from_local: MorphRect,
    return_pill_local: Cell<MorphRect>,
    animate_override: bool,
    channel: RefCell<IslandMorphChannel>,
    hide_scheduled: Cell<bool>,
    pending_close_pill: Cell<Option<MorphRect>>,
    handoff_clear_exit: Cell<bool>,
    exit_scheduled: Cell<bool>,
}

struct Picker {
    pick_files: bool,
    /// The picker is on its way out and no longer takes input.
    closing: Cell<bool>,
    window: RefCell<gtk::Window>,
    overlay: gtk::Overlay,
    monitor: gdk::Monitor,
    blur: Rc<RefCell<Option<Option<Blur>>>>,
    last_blur_rects: RefCell<Option<Vec<cairo::RectangleInt>>>,
    instance_guard: Rc<RefCell<Option<InstanceGuard>>>,
    island_morph: Option<IslandMorphSession>,
    windowed: Cell<bool>,
    area: gtk::DrawingArea,
    input: gtk::Entry,
    composing: Cell<bool>,
    programmatic_input: Cell<bool>,
    typing_in_search: Cell<bool>,
    back_stack: RefCell<Vec<String>>,
    anchor: Cell<Option<(f64, f64)>>,
    store: ConfigStore,
    config: RefCell<AppConfig>,
    palette: Cell<Palette>,
    keybinds: RefCell<CompiledKeybinds>,
    start: Option<StartTarget>,
    standalone: bool,
    custom_menu: RefCell<Option<ActiveCustomMenu>>,
    custom_loading: Cell<bool>,
    custom_loading_spin: Cell<bool>,
    custom_request_id: Cell<u64>,
    input_prompt: RefCell<Option<ActiveInputPrompt>>,
    last_input_state: RefCell<Option<ring::explorer::InputState>>,
    slider: RefCell<Option<ring::explorer::SliderState>>,
    slider_original_value: Cell<Option<u8>>,
    last_slider_state: RefCell<Option<ring::explorer::SliderState>>,
    circle_view: RefCell<Option<ring::circle::CircleViewState>>,
    circle_level_key: RefCell<Option<String>>,
    last_circle_state: RefCell<Option<ring::circle::CircleViewState>>,
    circle_images: RefCell<HashMap<String, Option<gtk::gdk_pixbuf::Pixbuf>>>,
    show_help: Cell<bool>,
    menu: RefCell<Menu>,
    history: RefCell<History>,
    apps: RefCell<Option<Vec<apps::App>>>,
    windows: RefCell<Option<Vec<windows::Window>>>,
    wifi_state: RefCell<Option<WifiState>>,
    wifi_stack: RefCell<Vec<WifiView>>,
    bt_state: RefCell<Option<BluetoothState>>,
    bt_stack: RefCell<Vec<BluetoothView>>,
    janodi_running: Cell<bool>,
    janodi_watcher: RefCell<Option<notifications::JanodiWatcher>>,
    notification_items: RefCell<Option<Vec<notifications::NotificationItem>>>,
    notification_selection: RefCell<NotificationSelection>,
    notification_prompt: RefCell<Option<ActiveNotificationPrompt>>,
    open_notification: RefCell<Option<notifications::NotificationItem>>,
    notification_icons: RefCell<HashMap<String, Option<gtk::gdk_pixbuf::Pixbuf>>>,
    notif_reload_scheduled: Cell<bool>,
    pending_notif_notice: RefCell<Option<String>>,
    clipboard_items: RefCell<Option<Vec<ClipboardItem>>>,
    clipboard_selection: RefCell<HashSet<String>>,
    clipboard_loading: Cell<bool>,
    clipboard_prompt: RefCell<Option<ActiveClipboardPrompt>>,
    clipboard_thumbs: RefCell<HashMap<String, Option<gtk::gdk_pixbuf::Pixbuf>>>,
    settings_stack: RefCell<Vec<SettingsView>>,
    key_capture: Cell<Option<KeybindField>>,
    network_loading: Cell<bool>,
    busy_message: RefCell<Option<String>>,
    foreground_task_active: Cell<bool>,
    foreground_loading: Cell<Option<&'static str>>,
    close_after_foreground_task: Cell<bool>,
    op_gen: Cell<u64>,
    icons: RefCell<HashMap<String, Option<gtk::gdk_pixbuf::Pixbuf>>>,
    icon_theme_name: String,
    icon_path_cache: RefCell<HashMap<String, String>>,
    pending_icons: RefCell<Vec<(String, i32)>>,
    icon_loader_scheduled: Cell<bool>,
    provider_error: RefCell<Option<String>>,
    file_worker: Cell<bool>,
    drives: RefCell<Vec<DriveEntry>>,
    drives_gen: Cell<u64>,
    hovered_drive: Cell<Option<usize>>,
    /// Favorites that exist, and the saved paths they were read from.
    favorites: RefCell<Vec<files::FileEntry>>,
    favorites_source: RefCell<Vec<String>>,
    favorites_gen: Cell<u64>,
    hovered_favorite: Cell<Option<usize>>,
    pressed_favorite: Cell<Option<usize>>,
    pressed_drive: Cell<Option<(usize, u32)>>,
    volume_monitor: RefCell<Option<gio::VolumeMonitor>>,
    file_selection: RefCell<FileSelection>,
    archive_view: RefCell<Option<ActiveArchiveView>>,
    archive_selection: RefCell<Option<ArchiveSelection>>,
    file_prompt: RefCell<Option<ActiveFilePrompt>>,
    file_op: RefCell<Option<ActiveFileOp>>,
    file_op_poll_gen: Cell<u64>,
    progress_view: Cell<bool>,
    bubble_rect: Cell<Option<(f64, f64, f64, f64)>>,
    suppress_release_button: Cell<Option<u32>>,
    pending_file_notice: RefCell<Option<String>>,
    pending_file_drag: RefCell<Option<PendingFileDrag>>,
    active_file_drag: RefCell<Option<ActiveFileDrag>>,
    drag_overlay_hidden: Cell<bool>,
    motion: RefCell<Motion>,
    loading_accent: Cell<Option<ring::Rgb>>,
    scroll: RefCell<ScrollPager>,
    thumb_grab: Cell<Option<f64>>,
    color_drag: Cell<Option<ColorDrag>>,
    ticking: Cell<bool>,
    tick_gen: Cell<u64>,
    painted_bounds: Cell<Option<cairo::RectangleInt>>,
    hover_position: Cell<Option<(f64, f64)>>,
    animate: Cell<bool>,
    animation_3d: Cell<bool>,
    high_contrast: Cell<bool>,
    solid: Cell<bool>,
    translucency: Cell<u8>,
    blur_enabled: Cell<bool>,
    ui_scale: Cell<f64>,
}

struct AppearanceFlags {
    animate: bool,
    animation_3d: bool,
    high_contrast: bool,
    solid: bool,
    translucency: u8,
    blur_enabled: bool,
    ui_scale: f64,
}

fn compute_appearance_flags(appearance: &config::AppearanceConfig) -> AppearanceFlags {
    let settings = gtk::Settings::default();
    let animate = appearance.animations
        && settings
            .as_ref()
            .is_none_or(|s| s.is_gtk_enable_animations())
        && std::env::var_os("RECIRCLES_REDUCED_MOTION").is_none();
    let animation_3d = appearance.animation_3d;
    let high_contrast = appearance.high_contrast
        || settings
            .and_then(|s| s.gtk_theme_name())
            .is_some_and(|s| s.to_ascii_lowercase().contains("highcontrast"));
    let solid = appearance.translucency == 0
        || high_contrast
        || std::env::var_os("RECIRCLES_REDUCED_TRANSPARENCY").is_some();
    let translucency = if solid { 0 } else { appearance.translucency.min(100) };
    let blur_enabled = appearance.blur && !solid;
    let ui_scale = if appearance.scale.is_finite() {
        appearance.scale.clamp(0.6, 2.0)
    } else {
        1.0
    };
    AppearanceFlags {
        animate,
        animation_3d,
        high_contrast,
        solid,
        translucency,
        blur_enabled,
        ui_scale,
    }
}

#[derive(Default)]
struct WifiTaskOptions {
    rescan_after: bool,
    pop_view_on_success: bool,
    pop_to_root_on_success: bool,
}

struct SavedConfig {
    config: AppConfig,
    palette: Palette,
    keybinds: CompiledKeybinds,
}

impl SavedConfig {
    fn write(store: &ConfigStore, config: AppConfig) -> Result<Self, String> {
        let palette = config.colors.to_palette()?;
        let keybinds = config.keybinds.compile()?;
        store.save_config(&config)?;
        Ok(Self {
            config,
            palette,
            keybinds,
        })
    }
}

impl Picker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        monitor: &gdk::Monitor,
        history: History,
        store: ConfigStore,
        config: AppConfig,
        palette: Palette,
        keybinds: CompiledKeybinds,
        start: Option<StartTarget>,
        pick_files: bool,
        janodi_running: bool,
        preloaded_apps: Option<Vec<apps::App>>,
        icon_path_cache: HashMap<String, String>,
        instance_guard: Rc<RefCell<Option<InstanceGuard>>>,
        island_morph: Option<IslandMorphSession>,
    ) -> Rc<Self> {
        glib::set_prgname(Some("recircles"));
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("ReCircles");
        window.set_app_paintable(true);
        window.set_decorated(false);
        if let Some(visual) = gtk::prelude::WidgetExt::screen(&window).and_then(|s| s.rgba_visual())
        {
            window.set_visual(Some(&visual));
        }
        window.init_layer_shell();
        window.set_namespace("recircles");
        window.set_layer(Layer::Overlay);
        window.set_monitor(monitor);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::None);
        for edge in [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left] {
            window.set_anchor(edge, true);
        }

        let area = gtk::DrawingArea::new();
        if let Some(a) = area.accessible() {
            a.set_name("ReCircles Launcher");
        }
        area.add_events(
            gdk::EventMask::ENTER_NOTIFY_MASK
                | gdk::EventMask::LEAVE_NOTIFY_MASK
                | gdk::EventMask::POINTER_MOTION_MASK
                | gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::SCROLL_MASK
                | gdk::EventMask::SMOOTH_SCROLL_MASK,
        );
        let overlay = gtk::Overlay::new();
        overlay.add(&area);
        // Let GTK handle input methods, composed characters, clipboard and text
        // editing. The ring draws this entry's text in its own material.
        let input = gtk::Entry::new();
        input.set_width_chars(1);
        input.set_opacity(0.);
        input.set_halign(gtk::Align::Start);
        input.set_valign(gtk::Align::Start);
        if let Some(a) = input.accessible() {
            a.set_name("Search ReCircles");
        }
        overlay.add_overlay(&input);
        overlay.set_overlay_pass_through(&input, true);
        window.add(&overlay);

        let icon_theme_name = gtk::Settings::default()
            .and_then(|s| s.gtk_icon_theme_name())
            .map(|g| g.to_string())
            .unwrap_or_default();
        ring::set_font_family(&config.appearance.font);
        let flags = compute_appearance_flags(&config.appearance);
        let home_targets = store.home_targets(&config, janodi_running);
        let menu = Menu::home_with(home_targets, config.appearance.overflow_layout);
        let standalone = start.is_some();
        let picker = Rc::new(Self {
            closing: Cell::new(false),
            window: RefCell::new(window),
            overlay,
            monitor: monitor.clone(),
            blur: Rc::new(RefCell::new(None)),
            last_blur_rects: RefCell::new(None),
            instance_guard,
            island_morph,
            windowed: Cell::new(false),
            area,
            input,
            composing: Cell::new(false),
            programmatic_input: Cell::new(false),
            typing_in_search: Cell::new(false),
            back_stack: RefCell::new(Vec::new()),
            anchor: Cell::new(None),
            store,
            config: RefCell::new(config),
            palette: Cell::new(palette),
            keybinds: RefCell::new(keybinds),
            start,
            standalone,
            custom_menu: RefCell::new(None),
            custom_loading: Cell::new(false),
            custom_loading_spin: Cell::new(false),
            custom_request_id: Cell::new(0),
            input_prompt: RefCell::new(None),
            last_input_state: RefCell::new(None),
            slider: RefCell::new(None),
            slider_original_value: Cell::new(None),
            last_slider_state: RefCell::new(None),
            circle_view: RefCell::new(None),
            circle_level_key: RefCell::new(None),
            last_circle_state: RefCell::new(None),
            circle_images: RefCell::new(HashMap::new()),
            show_help: Cell::new(false),
            menu: RefCell::new(menu),
            history: RefCell::new(history),
            apps: RefCell::new(preloaded_apps),
            windows: RefCell::new(None),
            wifi_state: RefCell::new(None),
            wifi_stack: RefCell::new(Vec::new()),
            bt_state: RefCell::new(None),
            bt_stack: RefCell::new(Vec::new()),
            janodi_running: Cell::new(janodi_running),
            janodi_watcher: RefCell::new(None),
            notification_items: RefCell::new(None),
            notification_selection: RefCell::new(NotificationSelection::default()),
            notification_prompt: RefCell::new(None),
            open_notification: RefCell::new(None),
            notification_icons: RefCell::new(HashMap::new()),
            notif_reload_scheduled: Cell::new(false),
            pending_notif_notice: RefCell::new(None),
            clipboard_items: RefCell::new(None),
            clipboard_selection: RefCell::new(HashSet::new()),
            clipboard_loading: Cell::new(false),
            clipboard_prompt: RefCell::new(None),
            clipboard_thumbs: RefCell::new(HashMap::new()),
            settings_stack: RefCell::new(Vec::new()),
            key_capture: Cell::new(None),
            network_loading: Cell::new(false),
            busy_message: RefCell::new(None),
            foreground_task_active: Cell::new(false),
            foreground_loading: Cell::new(None),
            close_after_foreground_task: Cell::new(false),
            op_gen: Cell::new(0),
            icons: RefCell::new(HashMap::new()),
            icon_theme_name,
            icon_path_cache: RefCell::new(icon_path_cache),
            pending_icons: RefCell::new(Vec::new()),
            icon_loader_scheduled: Cell::new(false),
            provider_error: RefCell::new(None),
            file_worker: Cell::new(false),
            drives: RefCell::new(Vec::new()),
            drives_gen: Cell::new(0),
            hovered_drive: Cell::new(None),
            favorites: RefCell::new(Vec::new()),
            favorites_source: RefCell::new(Vec::new()),
            favorites_gen: Cell::new(0),
            hovered_favorite: Cell::new(None),
            pressed_favorite: Cell::new(None),
            pressed_drive: Cell::new(None),
            volume_monitor: RefCell::new(None),
            pick_files,
            file_selection: RefCell::new(FileSelection::default()),
            archive_view: RefCell::new(None),
            archive_selection: RefCell::new(None),
            file_prompt: RefCell::new(None),
            file_op: RefCell::new(None),
            file_op_poll_gen: Cell::new(0),
            progress_view: Cell::new(false),
            bubble_rect: Cell::new(None),
            suppress_release_button: Cell::new(None),
            pending_file_notice: RefCell::new(None),
            pending_file_drag: RefCell::new(None),
            active_file_drag: RefCell::new(None),
            drag_overlay_hidden: Cell::new(false),
            motion: RefCell::new(Motion::with_plain_progress(flags.high_contrast)),
            loading_accent: Cell::new(None),
            scroll: RefCell::new(ScrollPager::default()),
            thumb_grab: Cell::new(None),
            color_drag: Cell::new(None),
            ticking: Cell::new(false),
            tick_gen: Cell::new(0),
            painted_bounds: Cell::new(None),
            hover_position: Cell::new(None),
            animate: Cell::new(flags.animate),
            animation_3d: Cell::new(flags.animation_3d),
            high_contrast: Cell::new(flags.high_contrast),
            solid: Cell::new(flags.solid),
            translucency: Cell::new(flags.translucency),
            blur_enabled: Cell::new(flags.blur_enabled),
            ui_scale: Cell::new(flags.ui_scale),
        });
        picker.connect();
        picker
    }

    fn current_window(&self) -> gtk::Window {
        self.window.borrow().clone()
    }

    fn active_ui_scale(&self) -> f64 {
        if self.windowed.get() {
            1.0
        } else {
            self.ui_scale.get()
        }
    }

    fn sync_menu_windowed(&self, menu: &mut Menu) {
        if self.windowed.get() {
            menu.set_windowed(true);
            let w = self.area.allocated_width();
            let h = self.area.allocated_height();
            let size = if w > 1 && h > 1 {
                (f64::from(w), f64::from(h))
            } else {
                (
                    self.window_default_w(menu),
                    ring::explorer::WINDOW_DEFAULT_H,
                )
            };
            let (cols, rows) = ring::explorer::windowed_grid_dimensions_with_bubble(
                size,
                1.0,
                ring::Room {
                    bubble: self.shows_launcher_bubble(),
                    favorites: self.shows_favorites_with_menu(menu),
                },
            );
            menu.set_grid_dimensions(cols, rows);
        }
    }

    /// A new floating window is as wide as the grid and its favorites.
    fn window_default_w(&self, menu: &Menu) -> f64 {
        ring::explorer::WINDOW_DEFAULT_W
            + if self.shows_favorites_with_menu(menu) { ring::explorer::SIDEBAR } else { 0.0 }
    }

    fn sync_windowed_grid_dimensions(&self) {
        if !self.windowed.get() {
            return;
        }
        let mut menu = self.menu.borrow_mut();
        self.sync_menu_windowed(&mut menu);
    }

    fn progress_view_active(&self) -> bool {
        self.progress_view.get() && self.file_op.borrow().is_some()
    }

    fn shows_launcher_bubble(&self) -> bool {
        !self.progress_view_active()
            && self
                .file_op
                .borrow()
                .as_ref()
                .is_some_and(ActiveFileOp::shows_bubble)
    }

    fn shows_launcher_progress(&self) -> bool {
        self.progress_view_active() || self.shows_launcher_bubble()
    }

    fn hit_bubble(&self, (x, y): (f64, f64)) -> bool {
        if !self.shows_launcher_bubble() {
            return false;
        }
        let Some((bx, by, bw, bh)) = self.bubble_rect.get() else {
            return false;
        };
        x >= bx && x <= bx + bw && y >= by && y <= by + bh
    }

    fn open_progress_view(self: &Rc<Self>) {
        if self.file_op.borrow().is_none() || self.progress_view.get() {
            return;
        }
        self.progress_view.set(true);
        self.bubble_rect.set(None);
        self.hover_position.set(None);
        self.hovered_drive.set(None);
        self.pressed_drive.set(None);
        self.hovered_favorite.set(None);
        self.pressed_favorite.set(None);
        self.thumb_grab.set(None);
        self.color_drag.set(None);
        self.pending_file_drag.replace(None);
        {
            let mut menu = self.menu.borrow_mut();
            menu.selected = None;
            menu.pressed = None;
        }
        self.painted_bounds.set(None);
        self.sync_windowed_grid_dimensions();
        self.refresh();
    }

    fn close_progress_view(self: &Rc<Self>) {
        if !self.progress_view.replace(false) {
            return;
        }
        self.hover_position.set(None);
        self.painted_bounds.set(None);
        self.sync_windowed_grid_dimensions();
        self.refresh();
    }

    fn cancel_file_op(self: &Rc<Self>) {
        let cancelled = {
            let mut guard = self.file_op.borrow_mut();
            if let Some(op) = guard.as_mut() {
                op.request_cancel();
                true
            } else {
                false
            }
        };
        if cancelled {
            self.queue_dirty();
        }
    }

    fn attach_existing_file_op(self: &Rc<Self>) {
        if self.file_op.borrow().is_some() {
            return;
        }
        if let Some(op) = file_op_host::attach_active_operation() {
            let shows_bubble = op.shows_bubble();
            self.file_op.replace(Some(op));
            self.spawn_file_op_poll_timer();
            if shows_bubble {
                self.sync_windowed_grid_dimensions();
            }
        }
    }

    fn update_window_title(&self) {
        if !self.windowed.get() {
            return;
        }
        let title = self.menu.borrow().title().to_owned();
        let win_title = if title.is_empty() {
            "ReCircles".to_owned()
        } else {
            format!("ReCircles — {title}")
        };
        let win = self.current_window();
        if win.title().as_deref() != Some(win_title.as_str()) {
            win.set_title(&win_title);
        }
    }

    fn begin_window_move(&self, event: &gdk::EventButton) {
        if !self.windowed.get() {
            return;
        }
        let (rx, ry) = event.root();
        self.current_window().begin_move_drag(
            event.button() as i32,
            rx as i32,
            ry as i32,
            event.time(),
        );
    }

    fn connect_window_signals(self: &Rc<Self>, win: &gtk::Window) {
        let p = self.clone();
        win.connect_unmap(move |w| {
            if *p.window.borrow() == *w {
                p.drop_blur();
                p.painted_bounds.set(None);
            }
        });
        let p = self.clone();
        // GTK3 on Wayland emits `map` (not X11's `map-event`) once `wl_surface` exists.
        win.connect_map(move |w| {
            if *p.window.borrow() == *w {
                if p.blur_enabled.get() {
                    let mut binding = p.blur.borrow_mut();
                    if binding.is_none()
                        && let Some(effect) = Blur::attach_nonblocking(w)
                    {
                        *binding = Some(Some(effect));
                    }
                }
            }
        });
        let p = self.clone();
        win.connect_key_press_event(move |_, event| p.key(event));
        let p = self.clone();
        win.connect_focus_in_event(move |w, _| {
            if *p.window.borrow() == *w && p.windowed.get() {
                p.input.grab_focus();
            }
            glib::Propagation::Proceed
        });
        let p = self.clone();
        win.connect_delete_event(move |w, _| {
            if *p.window.borrow() == *w {
                p.request_close();
            }
            glib::Propagation::Stop
        });
    }

    fn is_closing(&self) -> bool {
        self.closing.get()
    }

    fn has_active_island_morph_session(&self) -> bool {
        !self.windowed.get() && self.island_morph.is_some()
    }

    fn viewport_size(&self) -> (f64, f64) {
        let w = self.area.allocated_width();
        let h = self.area.allocated_height();
        let mon = self.monitor.geometry();
        let sized = if self.windowed.get() {
            w > 1 && h > 1
        } else {
            covers_screen((w, h), (mon.width(), mon.height()))
        };
        if sized {
            (f64::from(w), f64::from(h))
        } else {
            (
                f64::from(mon.width().max(320)),
                f64::from(mon.height().max(320)),
            )
        }
    }

    /// Where the glass will be once the current layout has come to rest.
    fn resting_glass(&self) -> Option<GlassTarget> {
        let size = self.viewport_size();
        if self.motion.borrow().resting_layout().panel() > 0.5
            && let Some(bounds) = self.box_bounds_for_size(size, true)
        {
            return Some(bounds.glass_target());
        }
        let geometry = self.geometry_for_size(size)?;
        Some(ring::ring_target(&geometry, &self.motion.borrow()))
    }

    /// Point the glass at the current layout. Returns whether it moves.
    fn guide_glass(&self) -> bool {
        if self.windowed.get() {
            self.motion.borrow_mut().finish_glass();
            return false;
        }
        let Some(target) = self.resting_glass() else {
            return false;
        };
        // The loading ring moves by itself. The glass only keeps its place until it is flat again.
        let animate = self.animate.get() && self.motion.borrow().loading_pose().is_none();
        self.motion.borrow_mut().guide_glass(target, animate)
    }

    fn release_overlay_input_grab(&self) {
        let win = self.current_window();
        win.set_keyboard_mode(KeyboardMode::None);
        let empty = cairo::Region::create();
        win.input_shape_combine_region(Some(&empty));
        if let Some(gdk_win) = win.window() {
            gdk_win.input_shape_combine_region(&empty, 0, 0);
        }
    }

    fn restore_overlay_input_grab(&self) {
        let win = self.current_window();
        win.input_shape_combine_region(None);
        if let Some(gdk_win) = win.window() {
            let full = cairo::Region::create_rectangle(&cairo::RectangleInt::new(
                0,
                0,
                win.allocated_width().max(1),
                win.allocated_height().max(1),
            ));
            gdk_win.input_shape_combine_region(&full, 0, 0);
        }
        win.set_keyboard_mode(KeyboardMode::Exclusive);
        self.input.grab_focus();
    }

    fn drop_blur(&self) {
        self.blur.borrow_mut().take();
        self.last_blur_rects.borrow_mut().take();
    }

    fn clear_blur_effect(&self) {
        if let Some(Some(effect)) = self.blur.borrow_mut().as_mut() {
            effect.clear();
        }
        self.last_blur_rects.borrow_mut().take();
    }

    fn clear_active_password_prompt(&self) {
        let mut cleared_password = false;
        if let Some(prev) = self.input_prompt.borrow_mut().as_mut()
            && prev.password
        {
            prev.clear_sensitive();
            cleared_password = true;
        }
        if cleared_password {
            self.clear_sensitive_entry();
            self.sync_input_snapshot();
        }
        if let Some(view) = self.archive_view.borrow_mut().as_mut() {
            view.password = None;
        }
        if let Some(sel) = self.archive_selection.borrow_mut().as_mut() {
            sel.password = None;
        }
    }

    fn hide_and_quit_now(&self) {
        self.clear_active_password_prompt();
        self.clear_blur_effect();
        self.current_window().hide();
        if let Some(display) = gdk::Display::default() {
            display.sync();
        }
        if gtk::main_level() > 0 {
            gtk::main_quit();
        }
    }

    fn finish_close(self: &Rc<Self>) {
        if let Some(morph) = self.island_morph.as_ref() {
            morph.channel.borrow_mut().notify_reveal_and_wait();
            if self.current_window().is_mapped()
                && !self.drag_overlay_hidden.get()
                && !morph.handoff_clear_exit.replace(true)
            {
                // Commit one 100%-transparent frame with an empty Wayland blur region before
                // unmapping so Hyprland never composites or layer-animates an unblurred dark
                // buffer after `ext_background_effect_surface_v1` is torn down on unmap.
                self.painted_bounds.set(None);
                self.area.queue_draw();
                let picker = self.clone();
                glib::timeout_add_local_once(Duration::from_millis(60), move || {
                    if let Some(morph) = picker.island_morph.as_ref()
                        && !morph.exit_scheduled.replace(true)
                    {
                        picker.hide_and_quit_now();
                    }
                });
                return;
            }
        }
        self.hide_and_quit_now();
    }

    fn request_close(self: &Rc<Self>) {
        if self.foreground_task_active.get() {
            self.close_after_foreground_task.set(true);
            return;
        }
        if self.windowed.get() {
            self.clear_active_password_prompt();
            gtk::main_quit();
            return;
        }
        if self.closing.replace(true) {
            return;
        }

        // Release focus & pointer immediately so the desktop responds at 0ms while closing.
        self.release_overlay_input_grab();
        self.hover_position.set(None);
        self.thumb_grab.set(None);
        self.color_drag.set(None);
        self.pending_file_drag.replace(None);
        self.show_help.set(false);
        self.menu.borrow_mut().pressed = None;

        // Clean up any open Bluetooth PIN waiter, sensitive password input, or live unsaved slider value without jumping layout.
        if let Some(prev) = self.input_prompt.borrow_mut().as_mut()
            && let InputCallback::BluetoothPin { reply } = &prev.callback
        {
            let _ = reply.send(None);
        }
        self.clear_active_password_prompt();
        if let Some(orig) = self.slider_original_value.take()
            && let Some(field) = self.slider.borrow().as_ref().map(|s| s.field)
        {
            self.apply_slider_live(field, orig);
        }

        let mon_rect = self.monitor.geometry();
        let pill = self.island_morph.as_ref().map(|morph| {
            let pill = morph
                .channel
                .borrow_mut()
                .request_closing()
                .map(|g| g.to_local(mon_rect.x(), mon_rect.y()))
                .unwrap_or_else(|| morph.return_pill_local.get());
            morph.return_pill_local.set(pill);
            pill
        });

        let spinning = self.motion.borrow().loading_pose().is_some();
        let animate = self.animate.get()
            && self.island_morph.as_ref().is_none_or(|m| m.animate_override)
            && !self.drag_overlay_hidden.get()
            && self.current_window().is_mapped();
        // Without ReIsland waiting for its glass, the loading ring just leaves.
        if !animate || (spinning && pill.is_none()) {
            self.finish_close();
            return;
        }
        if spinning && let Some(morph) = self.island_morph.as_ref() {
            morph.pending_close_pill.set(pill);
            self.motion.borrow_mut().begin_fast_flatten_for_close(true);
            self.redraw(true);
            return;
        }
        if !self.close_glass(pill) {
            self.finish_close();
        }
    }

    /// Start the closing motion. Returns whether there is any glass to close.
    fn close_glass(self: &Rc<Self>, pill: Option<MorphRect>) -> bool {
        let Some(resting) = self.resting_glass() else {
            return false;
        };
        self.motion.borrow_mut().close(resting, pill, true);
        self.redraw(true);
        true
    }

    fn enter_windowed_mode(self: &Rc<Self>) {
        if self.windowed.get() || self.is_closing() {
            return;
        }
        self.motion.borrow_mut().finish_glass();
        // Release the single-instance lock so future radial launcher invocations
        // do not close this independent floating window.
        self.instance_guard.borrow_mut().take();
        // Release the ReIsland morph handoff so ReIsland restores its pill
        // immediately instead of staying hidden while this floating window is open.
        if let Some(morph) = self.island_morph.as_ref() {
            morph.channel.borrow_mut().disconnect();
        }
        self.pending_file_drag.replace(None);
        self.thumb_grab.set(None);
        self.color_drag.set(None);
        self.hover_position.set(None);
        self.menu.borrow_mut().pressed = None;

        // Floating window view always uses 100% UI scale regardless of overlay scale setting.
        let win_w = self.window_default_w(&self.menu.borrow()).round() as i32;
        let win_h = ring::explorer::WINDOW_DEFAULT_H.round() as i32;
        let min_w = ring::explorer::WINDOW_MIN_W.round() as i32;
        let min_h = ring::explorer::WINDOW_MIN_H.round() as i32;

        let mon_rect = self.monitor.geometry();
        let (ax, ay) = self.anchor.get().unwrap_or((
            f64::from(mon_rect.width()) * 0.5,
            f64::from(mon_rect.height()) * 0.5,
        ));
        let max_lx = f64::from(mon_rect.width() - win_w - 8).max(8.0);
        let max_ly = f64::from(mon_rect.height() - win_h - 8).max(8.0);
        let local_x = (ax - f64::from(win_w) * 0.5).clamp(8.0, max_lx);
        let local_y = (ay - f64::from(win_h) * 0.5).clamp(8.0, max_ly);
        let target_x = mon_rect.x() + local_x.round() as i32;
        let target_y = mon_rect.y() + local_y.round() as i32;

        // Invalidate any frame-clock tick callback attached to the old window.
        self.tick_gen.set(self.tick_gen.get().wrapping_add(1));
        self.ticking.set(false);
        // Release Wayland blur cleanly before destroying the old wl_surface.
        self.drop_blur();

        self.windowed.set(true);
        if (self.ui_scale.get() - 1.0).abs() > 1e-4 {
            self.icons.borrow_mut().clear();
            self.pending_icons.borrow_mut().clear();
            self.clipboard_thumbs.borrow_mut().clear();
            self.notification_icons.borrow_mut().clear();
            self.circle_images.borrow_mut().clear();
        }
        let has_query = if let Some(pr) = self.input_prompt.borrow().as_ref() {
            !pr.saved_query.is_empty()
        } else {
            !self.menu.borrow().query.is_empty()
        };
        {
            let mut menu = self.menu.borrow_mut();
            let (cols, rows) = ring::explorer::windowed_grid_dimensions_with_bubble(
                (f64::from(win_w), f64::from(win_h)),
                1.0,
                ring::Room {
                    bubble: self.shows_launcher_bubble(),
                    favorites: self.shows_favorites_with_menu(&menu),
                },
            );
            menu.set_windowed(true);
            menu.set_grid_dimensions(cols, rows);
        }
        {
            let animate = self.animate.get();
            let mut motion = self.motion.borrow_mut();
            motion.set_windowed(true, animate);
            motion.set_query_bar(has_query, false);
        }

        let new_window = gtk::Window::new(gtk::WindowType::Toplevel);
        new_window.set_title("ReCircles");
        new_window.set_app_paintable(true);
        new_window.set_decorated(false);
        // Map initially with fixed min==max size so tiling Wayland compositors
        // auto-float it on frame 1; unlock resizing once mapped and floating.
        new_window.set_resizable(false);
        new_window.set_default_size(win_w, win_h);
        new_window.set_size_request(win_w, win_h);
        if let Some(visual) =
            gtk::prelude::WidgetExt::screen(&new_window).and_then(|s| s.rgba_visual())
        {
            new_window.set_visual(Some(&visual));
        }

        let old_window = self.window.replace(new_window.clone());
        old_window.remove(&self.overlay);
        new_window.add(&self.overlay);
        self.connect_window_signals(&new_window);
        self.update_window_title();

        old_window.hide();
        // SAFETY: `self.overlay` was already removed from `old_window` and
        // `self.window` now points to `new_window`, so no live children remain.
        unsafe {
            old_window.destroy();
        }

        self.painted_bounds.set(None);
        new_window.show_all();
        self.input.grab_focus();
        if let Some(display) = gdk::Display::default() {
            display.sync();
        }

        // Wait until Hyprland registers the mapped window and confirms floating=true,
        // then unlock resizing so the window remains freely resizable afterward.
        let pid = std::process::id();
        let unlock_win = new_window.downgrade();
        let unlock_resize = move || {
            if let Some(win) = unlock_win.upgrade() {
                win.set_size_request(min_w, min_h);
                win.set_resizable(true);
                win.resize(win_w, win_h);
            }
        };
        let attempts = Cell::new(0u8);
        glib::timeout_add_local(Duration::from_millis(15), move || {
            let tries = attempts.get().saturating_add(1);
            attempts.set(tries);
            let use_toggle = tries >= 4;
            match crate::pointer::hyprland_float_window(
                pid, target_x, target_y, win_w, win_h, use_toggle,
            ) {
                crate::pointer::HyprlandFloatResult::Ok => {
                    unlock_resize();
                    glib::ControlFlow::Break
                }
                crate::pointer::HyprlandFloatResult::Unavailable => {
                    // On non-Hyprland compositors, give the initial min==max commit a moment
                    // to register floating before unlocking user resizing.
                    if tries >= 8 {
                        unlock_resize();
                        glib::ControlFlow::Break
                    } else {
                        glib::ControlFlow::Continue
                    }
                }
                crate::pointer::HyprlandFloatResult::NotReady if tries < 60 => {
                    glib::ControlFlow::Continue
                }
                crate::pointer::HyprlandFloatResult::NotReady => {
                    unlock_resize();
                    glib::ControlFlow::Break
                }
            }
        });

        self.refresh();
    }

    fn start_file_drag(self: &Rc<Self>, pending: PendingFileDrag, pos: (f64, f64)) {
        self.menu.borrow_mut().pressed = None;
        self.hover_position.set(None);
        let targets = gtk::TargetList::new(&[
            gtk::TargetEntry::new(
                "text/uri-list",
                gtk::TargetFlags::empty(),
                DND_TARGET_URI_LIST,
            ),
            gtk::TargetEntry::new(
                "x-special/gnome-copied-files",
                gtk::TargetFlags::empty(),
                DND_TARGET_GNOME_COPIED,
            ),
        ]);
        targets.add_text_targets(DND_TARGET_TEXT);
        let actions = gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK;
        let hid_overlay = !self.windowed.get();
        let count = pending.paths.len();
        let icon = pending.icon;
        let label = pending.label.clone();
        self.active_file_drag.replace(Some(ActiveFileDrag {
            paths: pending.paths,
            label: pending.label,
            delivered: false,
            failed: false,
            hid_overlay,
        }));
        let Some(ctx) = self.area.drag_begin_with_coordinates(
            &targets,
            actions,
            1,
            Some(&pending.press_event),
            pos.0.round() as i32,
            pos.1.round() as i32,
        ) else {
            self.active_file_drag.replace(None);
            self.refresh();
            return;
        };
        if let Some(surface) = ring::render_file_drag_icon(
            &self.palette.get(),
            icon,
            &label,
            count,
            self.high_contrast.get(),
            self.area.scale_factor(),
        ) {
            ctx.drag_set_icon_surface(&surface);
        } else {
            ctx.drag_set_icon_default();
        }
        if hid_overlay {
            // Keep the origin wl_surface mapped so Wayland's wl_data_source stays alive,
            // while making the fullscreen layer surface transparent and click-through so
            // target windows underneath receive the drop directly.
            let win = self.current_window();
            win.set_keyboard_mode(KeyboardMode::None);
            let empty = cairo::Region::create();
            win.input_shape_combine_region(Some(&empty));
            if let Some(gdk_win) = win.window() {
                gdk_win.input_shape_combine_region(&empty, 0, 0);
            }
            self.drag_overlay_hidden.set(true);
            self.painted_bounds.set(None);
            self.area.queue_draw();
            if let Some(display) = gdk::Display::default() {
                display.flush();
            }
        }
    }

    fn sync_appearance_flags(&self, appearance: &config::AppearanceConfig) {
        ring::set_font_family(&appearance.font);
        let flags = compute_appearance_flags(appearance);
        self.animate.set(flags.animate);
        self.animation_3d.set(flags.animation_3d);
        let visual_changed = self.high_contrast.replace(flags.high_contrast) != flags.high_contrast
            || self.solid.replace(flags.solid) != flags.solid;
        self.motion.borrow_mut().plain_progress = flags.high_contrast;
        self.translucency.set(flags.translucency);
        self.blur_enabled.set(flags.blur_enabled);
        let scale_changed = (self.ui_scale.replace(flags.ui_scale) - flags.ui_scale).abs() > 1e-4;
        if scale_changed && !self.windowed.get() {
            self.icons.borrow_mut().clear();
            self.pending_icons.borrow_mut().clear();
            self.clipboard_thumbs.borrow_mut().clear();
            self.notification_icons.borrow_mut().clear();
            self.circle_images.borrow_mut().clear();
        }
        if scale_changed || visual_changed {
            self.painted_bounds.set(None);
        }
    }

    fn apply_saved_config(&self, saved: SavedConfig) {
        let SavedConfig {
            config: new_config,
            palette,
            keybinds,
        } = saved;
        let overflow_layout = new_config.appearance.overflow_layout;
        self.sync_appearance_flags(&new_config.appearance);
        self.config.replace(new_config);
        self.palette.set(palette);
        self.keybinds.replace(keybinds);
        let mut menu = self.menu.borrow_mut();
        menu.set_overflow_layout(overflow_layout);
        self.sync_menu_windowed(&mut menu);
        drop(menu);
        if self.windowed.get() {
            self.current_window().set_size_request(
                ring::explorer::WINDOW_MIN_W.round() as i32,
                ring::explorer::WINDOW_MIN_H.round() as i32,
            );
        }
        self.painted_bounds.set(None);
    }

    fn icon_pixel_size(&self) -> i32 {
        let eff_scale =
            f64::from(self.area.scale_factor().max(1)) * self.active_ui_scale().max(1.0);
        (64.0 * eff_scale).ceil() as i32
    }

    fn insert_icon(&self, name: &str, pixbuf: Option<gtk::gdk_pixbuf::Pixbuf>) {
        let mut icons = self.icons.borrow_mut();
        if icons.len() >= 128 && !icons.contains_key(name) {
            icons.clear();
        }
        icons.insert(name.to_owned(), pixbuf);
    }

    fn load_icon_uncached(
        &self,
        name: &str,
        size: i32,
    ) -> (Option<gtk::gdk_pixbuf::Pixbuf>, bool) {
        let path = if let Some(rest) = name.strip_prefix("~/") {
            env::var_os("HOME").map(|home| PathBuf::from(home).join(rest))
        } else {
            let p = Path::new(name);
            p.is_absolute().then(|| p.to_path_buf())
        };
        if let Some(path) = path {
            let loaded = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, size, size, true).ok();
            return (loaded, false);
        }

        let key = format!("{}|{}|{}", self.icon_theme_name, size, name);
        let cached_path = self.icon_path_cache.borrow().get(&key).cloned();
        if let Some(p) = cached_path
            && Path::new(&p).is_file()
        {
            return (
                gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(p, size, size, true).ok(),
                false,
            );
        }

        let mut dirty = false;
        let loaded = gtk::IconTheme::default().and_then(|theme| {
            let info = theme.lookup_icon(name, size, gtk::IconLookupFlags::FORCE_SIZE)?;
            if let Some(filename) = info.filename() {
                let path_str = filename.to_string_lossy();
                if !path_str.ends_with("-symbolic.svg") {
                    let mut cache = self.icon_path_cache.borrow_mut();
                    if cache.len() >= 512 && !cache.contains_key(&key) {
                        cache.clear();
                    }
                    cache.insert(key, path_str.into_owned());
                    dirty = true;
                }
            }
            info.load_icon().ok()
        });
        (loaded, dirty)
    }

    fn load_icon(&self, name: &str) -> Option<gtk::gdk_pixbuf::Pixbuf> {
        if let Some(cached) = self.icons.borrow().get(name) {
            return cached.clone();
        }
        let size = self.icon_pixel_size();
        let (loaded, dirty) = self.load_icon_uncached(name, size);
        self.insert_icon(name, loaded.clone());
        if dirty {
            let snapshot = self.icon_path_cache.borrow().clone();
            gio::spawn_blocking(move || save_icon_path_cache(snapshot));
        }
        loaded
    }

    fn schedule_icon_loader(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(p) = weak.upgrade() else {
                return;
            };
            let batch: Vec<(String, i32)> = {
                let mut pending = p.pending_icons.borrow_mut();
                let take = pending.len().min(12);
                pending.drain(..take).collect()
            };
            let mut any_loaded = false;
            let mut any_dirty = false;
            for (name, size) in batch {
                let (loaded, dirty) = p.load_icon_uncached(&name, size);
                if loaded.is_some() {
                    any_loaded = true;
                }
                any_dirty |= dirty;
                p.insert_icon(&name, loaded);
            }
            if any_dirty {
                let snapshot = p.icon_path_cache.borrow().clone();
                gio::spawn_blocking(move || save_icon_path_cache(snapshot));
            }
            if !p.pending_icons.borrow().is_empty() {
                p.schedule_icon_loader();
            } else {
                p.icon_loader_scheduled.set(false);
            }
            if any_loaded {
                p.refresh();
            }
        });
    }

    fn load_icon_async(self: &Rc<Self>, name: &str) -> Option<gtk::gdk_pixbuf::Pixbuf> {
        if let Some(cached) = self.icons.borrow().get(name) {
            return cached.clone();
        }
        let size = self.icon_pixel_size();
        self.insert_icon(name, None);
        self.pending_icons.borrow_mut().push((name.to_owned(), size));
        if !self.icon_loader_scheduled.replace(true) {
            self.schedule_icon_loader();
        }
        None
    }

    fn load_circle_image(&self, src: &str) -> Option<gtk::gdk_pixbuf::Pixbuf> {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(cached) = self.circle_images.borrow().get(trimmed) {
            return cached.clone();
        }
        let eff_scale =
            f64::from(self.area.scale_factor().max(1)) * self.active_ui_scale().max(1.0);
        let max_px = (320.0 * eff_scale).ceil() as i32;
        let path = crate::circle::resolve_asset_path(self.store.dir(), trimmed);
        let loaded = if path.is_file() {
            gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(&path, max_px, max_px, true).ok()
        } else {
            let icon_px = (64.0 * eff_scale).ceil() as i32;
            gtk::IconTheme::default()
                .and_then(|theme| {
                    theme
                        .load_icon(trimmed, icon_px, gtk::IconLookupFlags::FORCE_SIZE)
                        .ok()
                })
                .flatten()
        };
        {
            let mut cache = self.circle_images.borrow_mut();
            if cache.len() >= 64 {
                cache.clear();
            }
            cache.insert(trimmed.to_owned(), loaded.clone());
        }
        loaded
    }

    fn sync_circle_snapshot(&self) {
        if let Some(cv) = self.circle_view.borrow().clone() {
            self.last_circle_state.replace(Some(cv));
        }
    }

    fn place(self: &Rc<Self>, position: (f64, f64)) {
        let island = self.island_morph.as_ref();
        if self.animate.get() && island.is_none_or(|morph| morph.animate_override) {
            self.motion.borrow_mut().open(island.map(|morph| morph.from_local));
        }
        self.anchor.set(Some(position));
        if !self.windowed.get() {
            self.current_window()
                .set_keyboard_mode(KeyboardMode::Exclusive);
        }
        self.input.grab_focus();
        let weak_op = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(p) = weak_op.upgrade() {
                let had_op = p.file_op.borrow().is_some();
                p.attach_existing_file_op();
                if !had_op && p.file_op.borrow().is_some() {
                    p.refresh();
                }
            }
        });
        if let Some(start) = self.start.clone() {
            match start {
                StartTarget::Builtin(mode) => self.enter(mode),
                StartTarget::Custom { name, config } => self.enter_custom_loaded(name, config),
            }
        } else {
            self.refresh();
        }
    }

    fn insert_clipboard_thumb(&self, id: String, pixbuf: Option<gtk::gdk_pixbuf::Pixbuf>) {
        let mut thumbs = self.clipboard_thumbs.borrow_mut();
        if thumbs.len() >= 64 && !thumbs.contains_key(&id) {
            thumbs.clear();
        }
        thumbs.insert(id, pixbuf);
    }

    fn load_clipboard_thumb(self: &Rc<Self>, id: &str) -> Option<gtk::gdk_pixbuf::Pixbuf> {
        if let Some(cached) = self.clipboard_thumbs.borrow().get(id) {
            return cached.clone();
        }
        // Mark pending so we spawn only one decode worker per image entry.
        self.insert_clipboard_thumb(id.to_owned(), None);
        let id_owned = id.to_owned();
        let eff_scale =
            f64::from(self.area.scale_factor().max(1)) * self.active_ui_scale().max(1.0);
        let max_px = (96.0 * eff_scale).ceil() as i32;
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let decode_id = id_owned.clone();
            let bytes = gio::spawn_blocking(move || clipboard::decode_bytes(&decode_id).ok())
                .await
                .ok()
                .flatten();
            let pixbuf = bytes
                .as_deref()
                .and_then(|raw| clipboard::thumbnail_from_bytes(raw, max_px));
            p.insert_clipboard_thumb(id_owned, pixbuf);
            if p.menu.borrow().mode == Mode::Clipboard {
                p.refresh();
            }
        });
        None
    }

    fn load_notification_icon(
        &self,
        item: &notifications::NotificationItem,
    ) -> Option<gtk::gdk_pixbuf::Pixbuf> {
        let eff_scale =
            f64::from(self.area.scale_factor().max(1)) * self.active_ui_scale().max(1.0);
        let size = (64.0 * eff_scale).ceil() as i32;
        if let Some(path) = item
            .icon_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let key = format!("path:{path}");
            if let Some(cached) = self.notification_icons.borrow().get(&key) {
                if cached.is_some() {
                    return cached.clone();
                }
            } else {
                let loaded = notifications::load_icon_from_path(path, size);
                let mut cache = self.notification_icons.borrow_mut();
                if cache.len() >= 128 {
                    cache.clear();
                }
                cache.insert(key, loaded.clone());
                if loaded.is_some() {
                    return loaded;
                }
            }
        }
        if !item.app_icon.trim().is_empty()
            && let Some(pb) = self.load_icon(item.app_icon.trim())
        {
            return Some(pb);
        }
        if let Some(entry) = item
            .desktop_entry
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            let key = format!("desktop:{entry}");
            if let Some(cached) = self.notification_icons.borrow().get(&key) {
                return cached.clone();
            }
            let loaded = notifications::load_desktop_icon(entry, size);
            let mut cache = self.notification_icons.borrow_mut();
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(key, loaded.clone());
            return loaded;
        }
        None
    }

    fn refresh(self: &Rc<Self>) {
        // The favorites take columns from a floating window's grid as they come and go.
        if self.windowed.get()
            && let Ok(mut menu) = self.menu.try_borrow_mut()
        {
            self.sync_menu_windowed(&mut menu);
        }
        let has_prompt = self.input_prompt.borrow().is_some();
        let has_slider = self.slider.borrow().is_some();
        let has_input = has_prompt || has_slider;
        let selected_btn = self
            .input_prompt
            .borrow()
            .as_ref()
            .and_then(|pr| pr.selected_button)
            .or_else(|| self.slider.borrow().as_ref().and_then(|s| s.selected_button));
        let menu = self.menu.borrow();
        let selection = self.file_selection.borrow();
        let archive_view_ref = self.archive_view.borrow();
        let archive_sel_ref = self.archive_selection.borrow();
        let notif_selection = self.notification_selection.borrow();
        let clipboard_selection = self.clipboard_selection.borrow();
        let cfg = self.config.borrow();
        let palette = self.palette.get();
        let foreground_loading = self.foreground_loading.get().is_some();
        let visible = if foreground_loading {
            &[]
        } else {
            menu.visible()
        };
        let items = visible
            .iter()
            .map(|target| ring::Item {
                label: target.label(),
                icon: target.icon(),
                pixbuf: match target {
                    Target::App(app) if !app.icon.is_empty() => self.load_icon_async(&app.icon),
                    Target::HomeEntry(entry) if !entry.icon.is_empty() => {
                        self.load_icon_async(&entry.icon)
                    }
                    Target::CustomItem(item) if !item.icon.is_empty() => {
                        self.load_icon_async(&item.icon)
                    }
                    Target::Bluetooth(item) if !item.theme_icon.is_empty() => {
                        self.load_icon_async(&item.theme_icon)
                    }
                    Target::Notification(item) => self.load_notification_icon(item),
                    Target::Clipboard(item) => {
                        item.image_id().and_then(|id| self.load_clipboard_thumb(id))
                    }
                    Target::Settings(item) if !item.theme_icon.is_empty() => {
                        self.load_icon_async(&item.theme_icon)
                    }
                    _ => None,
                },
                monochrome_icon: match target {
                    Target::CustomItem(item) => item.monochrome_icon,
                    _ => false,
                },
                accent: match target {
                    Target::CustomItem(item) => item
                        .accent
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|spec| {
                            crate::circle::ColorSpec(spec.to_owned())
                                .resolve_rgb(&palette, palette.accent_custom)
                        }),
                    _ => None,
                },
                active: target.is_active(),
                mark: match target {
                    Target::File(file) => {
                        if let Some(view) = archive_view_ref.as_ref() {
                            archive_sel_ref
                                .as_ref()
                                .and_then(|sel| sel.mark_for(&view.archive_path, &file.path))
                        } else {
                            selection.mark_for(&file.path).or_else(|| {
                                (!file.is_home && cfg.files.is_favorite(&file.path))
                                    .then_some(FileMark::Favorite)
                            })
                        }
                    }
                    Target::App(app) => cfg
                        .apps
                        .is_favorite(&app.id)
                        .then_some(FileMark::Favorite),
                    Target::Notification(item) => notif_selection.mark_for(item.id),
                    Target::Clipboard(ClipboardEntry::Item(item)) => clipboard_selection
                        .contains(&item.id)
                        .then_some(FileMark::Delete),
                    _ => None,
                },
            })
            .collect();
        drop(cfg);
        let mode = menu.mode;
        let has_file_prompt = mode == Mode::Files && self.file_prompt.borrow().is_some();
        let has_notif_prompt =
            mode == Mode::Notifications && self.notification_prompt.borrow().is_some();
        let progress_view = self.progress_view_active();
        let shows_progress_ui = self.shows_launcher_progress();
        let staging_animated = (mode == Mode::Files
            && !has_input
            && !has_file_prompt
            && !progress_view
            && (selection.is_animated()
                || archive_sel_ref.as_ref().is_some_and(ArchiveSelection::is_animated)))
            || (mode == Mode::Notifications
                && !has_input
                && !has_notif_prompt
                && !progress_view
                && self.open_notification.borrow().is_none()
                && !notif_selection.is_empty())
            || (mode == Mode::Clipboard
                && self.clipboard_prompt.borrow().is_none()
                && !clipboard_selection.is_empty());
        drop(selection);
        drop(archive_view_ref);
        drop(archive_sel_ref);
        drop(notif_selection);
        let windowed = self.windowed.get();
        let has_query = if let Some(pr) = self.input_prompt.borrow().as_ref() {
            !pr.saved_query.is_empty()
        } else {
            !menu.query.is_empty()
        };
        let effective_input = !progress_view && has_input;
        let loading = progress_view || (!has_input && self.is_loading(mode));
        let loading_3d = loading && self.animation_3d.get();
        let loading_2d = loading && !self.animation_3d.get();
        let has_circle = !effective_input && !loading && self.circle_view.borrow().is_some();
        let circle_diameter = self
            .circle_view
            .borrow()
            .as_ref()
            .map_or(crate::circle::DEFAULT_CIRCLE_DIAMETER, ring::circle::CircleViewState::diameter);
        let list_active = !windowed
            && !effective_input
            && !has_circle
            && menu.uses_list()
            && !loading
            && (!menu.entries.is_empty() || !menu.query.is_empty());
        let favorites_shown =
            self.shows_favorites_with_menu(&menu) && (windowed || !loading);
        let list_rows = menu.visible().len().max(1);
        let box_active = if windowed {
            !effective_input && !has_circle
        } else {
            !effective_input && !has_circle && !list_active && menu.uses_box() && !loading
        };
        let empty = !windowed
            && !effective_input
            && !has_circle
            && !list_active
            && !box_active
            && !loading
            && !self.is_catalog_pending(mode)
            && menu.entries.is_empty();
        let items = if progress_view { Vec::new() } else { items };
        let selected = menu.selected.filter(|_| {
            !progress_view
                && !foreground_loading
                && !effective_input
                && !has_circle
                && !self.file_search_pending(mode)
        });
        drop(menu);
        self.update_window_title();
        let accent = if progress_view
            && let Some(op) = self.file_op.borrow().as_ref()
        {
            Some(op.accent)
        } else if has_file_prompt || has_notif_prompt {
            None
        } else {
            Some(self.mode_accent(mode))
        };
        self.loading_accent.set(accent);
        if has_prompt {
            self.sync_input_snapshot();
        }
        if has_slider {
            self.sync_slider_snapshot();
        }
        if has_circle {
            self.sync_circle_snapshot();
        }
        let slider_animating = !progress_view
            && self
                .slider
                .borrow()
                .as_ref()
                .is_some_and(ring::explorer::SliderState::is_animating);
        let circle_animating = has_circle
            && self
                .circle_view
                .borrow()
                .as_ref()
                .is_some_and(ring::circle::CircleViewState::is_animating);
        let progress_frac = if shows_progress_ui {
            self.file_op
                .borrow()
                .as_ref()
                .map(|op| op.progress_display().0)
        } else {
            None
        };
        let catalog_pending = !windowed
            && !effective_input
            && !has_circle
            && !loading
            && self.is_catalog_pending(mode);
        let mut moving = {
            let mut motion = self.motion.borrow_mut();
            motion.hold_ring_closed(catalog_pending);
            if effective_input {
                motion.set_input(true);
                motion.select_input_button(selected_btn);
            } else if has_circle {
                motion.set_circle(true, circle_diameter);
            } else {
                if list_active {
                    motion.set_list(true, list_rows);
                } else {
                    motion.set_box(box_active);
                    motion.set_list(false, 1);
                }
                motion.set_input(false);
                motion.set_circle(false, circle_diameter);
            }
            motion.skip_ring_while_opening();
            let animate = self.animate.get();
            let query_moving = motion.set_query_bar(has_query, animate);
            let favorites_moving = motion.set_favorites(favorites_shown, animate) && animate;
            let progress_moving = match progress_frac {
                Some(frac) => motion.set_progress(true, frac, animate),
                None => motion.set_progress(false, None, animate),
            };
            motion.set_loading(loading_3d, animate)
                | motion.set_empty(empty || loading_2d, loading_2d, animate)
                | motion.set_staging(staging_animated, animate)
                | query_moving
                | favorites_moving
                | progress_moving
                | motion.update(items, selected, animate)
                | (slider_animating && animate)
                | (circle_animating && animate)
        };
        moving |= self.guide_glass();
        self.redraw(moving);
    }

    fn current_input_state(&self) -> Option<ring::explorer::InputState> {
        let prompt = self.input_prompt.borrow();
        let pr = prompt.as_ref()?;
        let char_count = pr.text.chars().count();
        let raw_pos = self.input.position();
        let cursor = if raw_pos < 0 {
            char_count
        } else {
            (raw_pos as usize).min(char_count)
        };
        let selection = self
            .input
            .selection_bounds()
            .map(|(s, e)| ((s.max(0) as usize).min(char_count), (e.max(0) as usize).min(char_count)));
        Some(pr.to_input_state(
            cursor,
            selection,
            self.keybinds.borrow().number_shortcuts,
            self.mode_accent(self.menu.borrow().mode),
        ))
    }

    fn sync_input_snapshot(&self) {
        if let Some(state) = self.current_input_state() {
            self.last_input_state
                .replace(Some(sanitize_input_snapshot(state)));
        }
    }

    fn sync_slider_snapshot(&self) {
        if let Some(s) = self.slider.borrow().clone() {
            self.last_slider_state.replace(Some(s));
        }
    }

    fn open_slider(self: &Rc<Self>, field: SliderField) {
        self.last_input_state.replace(None);
        let current = field.get(&self.config.borrow());
        let shortcuts = self.keybinds.borrow().number_shortcuts;
        let palette = self.palette.get();
        let accent = match field {
            SliderField::FilesRecent => palette.accent_files,
            SliderField::AppsRecent => palette.accent_apps,
            SliderField::Translucency => palette.accent_custom,
        };
        self.slider_original_value.set(Some(current));
        self.slider.replace(Some(ring::explorer::SliderState::new(
            field, current, shortcuts, accent,
        )));
        self.hover_position.set(None);
        self.thumb_grab.set(None);
        self.color_drag.set(None);
        self.sync_slider_snapshot();
        self.refresh();
    }

    fn apply_slider_live(&self, field: SliderField, value: u8) {
        {
            let mut cfg = self.config.borrow_mut();
            field.set(&mut cfg, value);
        }
        if field.is_appearance() {
            let appearance = self.config.borrow().appearance.clone();
            self.sync_appearance_flags(&appearance);
        }
        self.sync_slider_snapshot();
    }

    fn save_slider(self: &Rc<Self>) {
        let Some(s) = self.slider.borrow_mut().take() else {
            return;
        };
        self.slider_original_value.set(None);
        let val = s.value;
        let field = s.field;
        let formatted = field.format_value(val);
        self.mutate_settings_config(
            |cfg| field.set(cfg, val),
            format!("{} saved ({formatted})", field.label()),
        );
    }

    fn cancel_slider(self: &Rc<Self>) {
        let Some(s) = self.slider.borrow_mut().take() else {
            return;
        };
        if let Some(orig) = self.slider_original_value.take() {
            self.apply_slider_live(s.field, orig);
        }
        self.refresh();
    }

    fn damage_rect(&self) -> Option<cairo::RectangleInt> {
        let base = if let Some(bounds) = self.box_bounds() {
            bounds.damage_rect()
        } else {
            self.geometry()?.damage_rect(&self.motion.borrow())
        };
        let raw = match self.motion.borrow().glass_pose() {
            // Captions and the progress bubble lie outside the glass.
            Some(pose) if !pose.closing || pose.content_alpha > 0.004 || pose.caption_alpha > 0.004 => {
                union_rect(pose.damage_rect(), base)
            }
            Some(pose) => pose.damage_rect(),
            None => base,
        };
        clamp_rect(
            raw,
            self.area.allocated_width(),
            self.area.allocated_height(),
        )
    }

    fn queue_dirty(&self) {
        let w = self.area.allocated_width();
        let h = self.area.allocated_height();
        if w <= 0 || h <= 0 {
            self.area.queue_draw();
            return;
        }
        match (self.painted_bounds.get(), self.damage_rect()) {
            (Some(prev), Some(curr)) => {
                if let Some(dirty) = clamp_rect(union_rect(prev, curr), w, h) {
                    self.area
                        .queue_draw_area(dirty.x(), dirty.y(), dirty.width(), dirty.height());
                }
            }
            _ => self.area.queue_draw(),
        }
    }

    fn redraw(self: &Rc<Self>, moving: bool) {
        self.queue_dirty();
        if moving && !self.ticking.replace(true) {
            let p = self.clone();
            let previous = Cell::new(None);
            let started = glib::monotonic_time();
            let tick_gen = self.tick_gen.get();
            let mapped_at_start = self.current_window().is_mapped();
            self.area.add_tick_callback(move |_, clock| {
                if p.tick_gen.get() != tick_gen {
                    return glib::ControlFlow::Break;
                }
                if mapped_at_start && !p.current_window().is_visible() {
                    p.ticking.set(false);
                    return glib::ControlFlow::Break;
                }
                let now = clock.frame_time();
                let refresh_us = clock
                    .current_timings()
                    .and_then(|timings| timings.refresh_interval())
                    .map_or(0, |interval| interval.get() as i64);
                let dt = tick_dt(&previous, now, started, mapped_at_start, refresh_us);
                if p.shows_launcher_progress()
                    && let Some(op) = p.file_op.borrow().as_ref()
                {
                    let frac = op.progress_display().0;
                    let _ = p.motion.borrow_mut().set_progress(true, frac, p.animate.get());
                }
                let mut moving = p.motion.borrow_mut().advance(dt);
                moving |= p.guide_glass();
                if let Some(morph) = p.island_morph.as_ref()
                    && let Some(pill) = morph.pending_close_pill.get()
                    && p.motion.borrow().loading_pose().is_none()
                {
                    morph.pending_close_pill.set(None);
                    if !p.close_glass(Some(pill)) {
                        p.ticking.set(false);
                        p.finish_close();
                        return glib::ControlFlow::Break;
                    }
                    moving = true;
                }
                if p.motion.borrow().glass_closed() {
                    p.ticking.set(false);
                    p.finish_close();
                    return glib::ControlFlow::Break;
                }
                if p.shows_launcher_progress() && p.animate.get() {
                    moving = true;
                }
                let mut slider_stepped = false;
                if let Some(s) = p.slider.borrow_mut().as_mut() {
                    let reduced = !p.animate.get();
                    slider_stepped = s.step(dt, reduced);
                    moving |= slider_stepped;
                }
                let mut circle_stepped = false;
                if p.input_prompt.borrow().is_none()
                    && p.slider.borrow().is_none()
                    && let Some(cv) = p.circle_view.borrow_mut().as_mut()
                {
                    let reduced = !p.animate.get();
                    circle_stepped = cv.step(dt, reduced);
                    moving |= circle_stepped;
                }
                if let Some(position) = p.hover_position.get() {
                    if p.slider.borrow().is_some() {
                        let bounds = p.box_bounds();
                        let hit_track = bounds.is_some_and(|b| b.hit_slider_track(position));
                        let hit_btn = bounds.and_then(|b| b.hit_input_button(position));
                        let mut slider = p.slider.borrow_mut();
                        if let Some(s) = slider.as_mut() {
                            if s.hovered != hit_track {
                                s.hovered = hit_track;
                                moving = true;
                                slider_stepped = true;
                            }
                            if !s.dragging && s.selected_button != hit_btn {
                                s.selected_button = hit_btn;
                                moving |= p.motion.borrow_mut().select_input_button(hit_btn);
                                slider_stepped = true;
                            }
                        }
                    } else if p.input_prompt.borrow().is_some() {
                        let hit_btn = p.box_bounds().and_then(|b| b.hit_input_button(position));
                        let mut prompt = p.input_prompt.borrow_mut();
                        if let Some(pr) = prompt.as_mut()
                            && pr.selected_button != hit_btn
                        {
                            pr.selected_button = hit_btn;
                            moving |= p.motion.borrow_mut().select_input_button(hit_btn);
                        }
                    } else if p.circle_view.borrow().is_some() {
                        if let Some(bounds) = p.box_bounds() {
                            let reduced = !p.animate.get();
                            let mut cv_guard = p.circle_view.borrow_mut();
                            if let Some(cv) = cv_guard.as_mut()
                                && cv.dragging_arc.is_none()
                            {
                                let hit_btn = cv.hit_button(bounds, position);
                                if cv.set_selected_button(hit_btn, reduced) {
                                    moving |= !reduced;
                                    circle_stepped = true;
                                }
                            }
                        }
                    } else {
                        let hit = p.hit(position);
                        let mut menu = p.menu.borrow_mut();
                        if menu.selected != hit && !p.file_search_pending(menu.mode) {
                            menu.selected = hit;
                            moving |= p.motion.borrow_mut().select(hit);
                        }
                    }
                }
                if slider_stepped && p.slider.borrow().is_some() {
                    p.sync_slider_snapshot();
                }
                if circle_stepped && p.circle_view.borrow().is_some() {
                    p.sync_circle_snapshot();
                }
                p.queue_dirty();
                if moving {
                    glib::ControlFlow::Continue
                } else {
                    p.ticking.set(false);
                    glib::ControlFlow::Break
                }
            });
        }
    }

    fn geometry(&self) -> Option<Geometry> {
        self.geometry_for_size((
            self.area.allocated_width() as f64,
            self.area.allocated_height() as f64,
        ))
    }

    fn geometry_for_size(&self, (w, h): (f64, f64)) -> Option<Geometry> {
        let (x, y) = if self.windowed.get() {
            (w * 0.5, h * 0.5)
        } else {
            self.anchor.get()?
        };
        Some(Geometry::new_scaled_with_bubble(
            w,
            h,
            x,
            y,
            self.active_ui_scale(),
            self.picker_room(),
        ))
    }

    fn box_bounds(&self) -> Option<ring::explorer::Bounds> {
        let size = (
            self.area.allocated_width() as f64,
            self.area.allocated_height() as f64,
        );
        self.box_bounds_for_size(size, false)
    }

    /// Bounds of the panel as it is on screen, or as it will be `at_rest`.
    fn box_bounds_for_size(
        &self,
        size: (f64, f64),
        at_rest: bool,
    ) -> Option<ring::explorer::Bounds> {
        let menu = self.menu.borrow();
        let motion = self.motion.borrow();
        let has_bubble = self.shows_launcher_bubble();
        if self.windowed.get() {
            let size = (size.0.max(1.0), size.1.max(1.0));
            let has_query = if let Some(pr) = self.input_prompt.borrow().as_ref() {
                !pr.saved_query.is_empty()
            } else {
                !menu.query.is_empty()
            };
            return Some(ring::explorer::Bounds::new_windowed_with_bubble(
                size,
                has_query,
                &motion,
                1.0,
                has_bubble,
            ));
        }
        if motion.loading_pose().is_some() || self.progress_view_active() {
            return None;
        }
        let has_prompt = self.input_prompt.borrow().is_some();
        let has_slider = self.slider.borrow().is_some();
        let has_input = has_prompt || has_slider;
        let has_circle = !has_input && self.circle_view.borrow().is_some();
        let uses_list =
            !has_circle && menu.uses_list() && (!menu.entries.is_empty() || !menu.query.is_empty());
        if !at_rest
            && !has_input
            && !has_circle
            && !menu.uses_box()
            && !uses_list
            && motion.panel_mix() <= 0.001
        {
            return None;
        }
        let has_query = if let Some(pr) = self.input_prompt.borrow().as_ref() {
            !pr.saved_query.is_empty()
        } else {
            !menu.query.is_empty()
        };
        let is_slider = has_slider
            || (!has_prompt
                && self.last_input_state.borrow().is_none()
                && self.last_slider_state.borrow().is_some());
        let is_color_picker = !is_slider
            && self.input_prompt.borrow().as_ref().map_or_else(
                || {
                    self.last_input_state
                        .borrow()
                        .as_ref()
                        .is_some_and(|s| s.color.is_some())
                },
                |pr| pr.color.is_some(),
            );
        let anchor = self.anchor.get()?;
        let input_h = if is_color_picker {
            ring::explorer::COLOR_INPUT_H
        } else if is_slider {
            ring::explorer::SLIDER_INPUT_H
        } else {
            ring::explorer::INPUT_H
        };
        let bounds = if at_rest {
            ring::explorer::Bounds::at_rest
        } else {
            ring::explorer::Bounds::new_scaled_with_options
        };
        Some(bounds(
            size,
            anchor,
            has_query,
            &motion,
            input_h,
            self.ui_scale.get(),
            self.picker_room(),
        ))
    }

    fn pointer_angle(&self, (x, y): (f64, f64)) -> Option<f64> {
        self.geometry()?.angle(x, y)
    }

    fn hit(&self, position: (f64, f64)) -> Option<usize> {
        if self.input_prompt.borrow().is_some()
            || self.slider.borrow().is_some()
            || self.circle_view.borrow().is_some()
        {
            return None;
        }
        let (uses_list, uses_box, total) = {
            let menu = self.menu.borrow();
            let uses_list =
                menu.uses_list() && (!menu.entries.is_empty() || !menu.query.is_empty());
            (uses_list, menu.uses_box(), menu.entries.len())
        };
        let (box_mix, list_mix) = {
            let motion = self.motion.borrow();
            (motion.box_mix(), motion.list_mix())
        };
        if uses_list || (uses_box && list_mix > box_mix) {
            return self
                .box_bounds()?
                .hit_list(position, total, &self.motion.borrow());
        }
        if uses_box {
            return self.box_bounds()?.hit(position, &self.motion.borrow());
        }
        if (box_mix > 0.12 || list_mix > 0.12)
            && let Some(bounds) = self.box_bounds()
        {
            let motion = self.motion.borrow();
            if list_mix > box_mix {
                return bounds.hit_list(position, total, &motion);
            }
            return bounds.hit(position, &motion);
        }
        self.motion.borrow().hit(self.pointer_angle(position)?)
    }

    fn shows_drives_with_menu(&self, menu: &Menu) -> bool {
        !self.windowed.get()
            && menu.mode == Mode::Files
            && menu.query.is_empty()
            && !menu.uses_box()
            && !menu.uses_list()
            && self.file_prompt.borrow().is_none()
            && !self.progress_view_active()
            && self.input_prompt.borrow().is_none()
            && self.slider.borrow().is_none()
            && self.circle_view.borrow().is_none()
    }

    /// The ring keeps its place whichever menu is open, so it leaves room for favorites
    /// whenever there are any.
    fn picker_room(&self) -> ring::Room {
        ring::Room {
            bubble: self.shows_launcher_bubble(),
            favorites: !self.config.borrow().files.favorites.is_empty(),
        }
    }

    fn shows_favorites_with_menu(&self, menu: &Menu) -> bool {
        menu.mode == Mode::Files
            && !self.favorites.borrow().is_empty()
            && !menu.uses_list()
            && self.file_prompt.borrow().is_none()
            && self.archive_view.borrow().is_none()
            && !self.progress_view_active()
            && self.input_prompt.borrow().is_none()
            && self.slider.borrow().is_none()
            && self.circle_view.borrow().is_none()
    }

    fn favorite_labels(&self) -> Vec<String> {
        self.favorites.borrow().iter().map(files::FileEntry::label).collect()
    }

    fn hit_favorite(&self, position: (f64, f64)) -> Option<usize> {
        if !self.shows_favorites_with_menu(&self.menu.borrow()) {
            return None;
        }
        let motion = self.motion.borrow();
        if motion.layout().favorites < 0.5 || motion.loading_pose().is_some() {
            return None;
        }
        let favorites = self.favorites.borrow();
        if let Some(bounds) = self.box_bounds() {
            return bounds.hit_favorite(position, favorites.len());
        }
        let labels = self.favorite_labels();
        let chips = build_favorite_chips(&favorites, &labels, "", None, None);
        self.geometry()?.hit_favorite(position, &chips)
    }

    /// Read the favorites again when they changed, or always with `force`.
    fn reload_favorites(self: &Rc<Self>, force: bool) {
        let config = self.config.borrow().files.clone();
        if !force && *self.favorites_source.borrow() == config.favorites {
            return;
        }
        self.favorites_source.replace(config.favorites.clone());
        let rev = self.favorites_gen.get().wrapping_add(1);
        self.favorites_gen.set(rev);
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let list = gio::spawn_blocking(move || files::favorites(&config))
                .await
                .expect("favorites worker");
            if p.favorites_gen.get() != rev || *p.favorites.borrow() == list {
                return;
            }
            p.favorites.replace(list);
            p.hovered_favorite.set(None);
            p.pressed_favorite.set(None);
            p.refresh();
            if p.menu.borrow().mode == Mode::Files
                && let Some(position) = p.hover_position.get()
            {
                p.hover(Some(position));
            }
        });
    }

    fn open_favorite(self: &Rc<Self>, index: usize) {
        if self.busy_message.borrow().is_some() || self.foreground_loading.get().is_some() {
            return;
        }
        let Some(entry) = self.favorites.borrow().get(index).cloned() else {
            return;
        };
        if entry.is_dir {
            if let Some(path) = &entry.completion {
                // The menu may change shape under a resting pointer.
                self.hovered_favorite.set(None);
                self.open_folder_path(path);
            }
            return;
        }
        if self.pick_files {
            let mut paths = self.file_selection.borrow().paths.clone();
            if !paths.contains(&entry.path) {
                paths.push(entry.path);
            }
            self.finish_file_choice(&paths);
            return;
        }
        if archive::ArchiveFormat::from_path(&entry.path).is_some() {
            self.handle_file_extract(entry);
            return;
        }
        self.launch_and_quit(|| {
            files::open(&entry, false, &mut self.history.borrow_mut()).map_err(|e| e.to_string())
        });
    }

    fn open_folder_path(self: &Rc<Self>, path: &str) {
        if self.input.text().as_str() == path {
            self.typing_in_search.set(false);
            self.filter();
        } else {
            let current = self.input.text();
            self.push_back(current.as_str());
            self.motion.borrow_mut().kick_nav(1.0, self.animate.get());
            self.set_input(path);
        }
    }

    fn hit_drive(&self, position: (f64, f64)) -> Option<usize> {
        let menu = self.menu.borrow();
        if !self.shows_drives_with_menu(&menu) {
            return None;
        }
        drop(menu);
        let motion = self.motion.borrow();
        if motion.panel_mix() > 0.05 {
            return None;
        }
        let drives = self.drives.borrow();
        if drives.is_empty() {
            return None;
        }
        let chips = build_drive_chips(&drives, None, None);
        self.geometry()?
            .hit_drive(position.0, position.1, &motion, &chips)
    }

    fn ensure_volume_monitor(self: &Rc<Self>) {
        if self.volume_monitor.borrow().is_some() {
            return;
        }
        let monitor = gio::VolumeMonitor::get();
        let make_cb = || {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(p) = weak.upgrade()
                    && p.menu.borrow().mode == Mode::Files
                {
                    p.reload_drives();
                }
            }
        };
        let cb = make_cb();
        monitor.connect_mount_added(move |_, _| cb());
        let cb = make_cb();
        monitor.connect_mount_removed(move |_, _| cb());
        let cb = make_cb();
        monitor.connect_volume_added(move |_, _| cb());
        let cb = make_cb();
        monitor.connect_volume_removed(move |_, _| cb());
        let cb = make_cb();
        monitor.connect_drive_connected(move |_, _| cb());
        let cb = make_cb();
        monitor.connect_drive_disconnected(move |_, _| cb());
        self.volume_monitor.replace(Some(monitor));
    }

    fn reload_drives(self: &Rc<Self>) {
        self.ensure_volume_monitor();
        let rev = self.drives_gen.get().wrapping_add(1);
        self.drives_gen.set(rev);
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let list = gio::spawn_blocking(drives::list)
                .await
                .expect("drives worker");
            if p.drives_gen.get() != rev {
                return;
            }
            let changed = *p.drives.borrow() != list;
            if changed {
                p.drives.replace(list);
                let len = p.drives.borrow().len();
                if p.hovered_drive.get().is_some_and(|i| i >= len) {
                    p.hovered_drive.set(None);
                }
                if p.pressed_drive.get().is_some_and(|(i, _)| i >= len) {
                    p.pressed_drive.set(None);
                }
                if p.menu.borrow().mode == Mode::Files && p.menu.borrow().query.is_empty() {
                    if let Some(pos) = p.hover_position.get() {
                        p.hover(Some(pos));
                    }
                    p.queue_dirty();
                }
            }
        });
    }

    fn open_drive_mountpoint(self: &Rc<Self>, mountpoint: &Path) {
        let path = format!("{}/", mountpoint.to_string_lossy().trim_end_matches('/'));
        let current = self.input.text();
        self.push_back(current.as_str());
        self.hovered_drive.set(None);
        self.pressed_drive.set(None);
        self.motion.borrow_mut().kick_nav(1.0, self.animate.get());
        self.set_input(&path);
    }

    fn activate_drive(self: &Rc<Self>, idx: usize, secondary: bool) {
        if self.busy_message.borrow().is_some() {
            return;
        }
        let Some(drive) = self.drives.borrow().get(idx).cloned() else {
            return;
        };
        if secondary {
            let Some(mountpoint) = drive.mountpoint.clone() else {
                return;
            };
            let op_id = self.op_gen.get().wrapping_add(1);
            self.op_gen.set(op_id);
            self.hovered_drive.set(None);
            self.pressed_drive.set(None);
            self.set_busy(Some(format!("Unmounting {}…", drive.label)));
            let label = drive.label.clone();
            let device = drive.device.clone();
            let p = self.clone();
            glib::MainContext::default().spawn_local(async move {
                let res = gio::spawn_blocking(move || drives::unmount(&device, &mountpoint))
                    .await
                    .expect("drive unmount worker");
                if p.op_gen.get() != op_id {
                    return;
                }
                p.set_busy(None);
                match res {
                    Ok(()) => {
                        p.reload_drives();
                        p.show_notice(format!("Unmounted {label}"));
                    }
                    Err(err) => p.error(err),
                }
            });
            return;
        }

        if let Some(mountpoint) = drive.mountpoint.as_deref() {
            self.open_drive_mountpoint(mountpoint);
            return;
        }

        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        self.hovered_drive.set(None);
        self.pressed_drive.set(None);
        self.set_busy(Some(format!("Mounting {}…", drive.label)));
        let device = drive.device.clone();
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let dev_first = device.clone();
            let first = gio::spawn_blocking(move || drives::mount(&dev_first, false))
                .await
                .expect("drive mount worker");
            if p.op_gen.get() != op_id {
                return;
            }
            let outcome = match first {
                Err(MountError::NeedsAuth) => {
                    let hid_overlay = !p.windowed.get();
                    if hid_overlay {
                        let win = p.current_window();
                        win.hide();
                        if let Some(display) = gdk::Display::default() {
                            display.sync();
                        }
                    }
                    let dev_auth = device.clone();
                    let res = gio::spawn_blocking(move || drives::mount(&dev_auth, true))
                        .await
                        .expect("drive interactive mount worker");
                    if hid_overlay {
                        let win = p.current_window();
                        win.show();
                        p.input.grab_focus();
                        p.queue_dirty();
                    }
                    res
                }
                other => other,
            };
            if p.op_gen.get() != op_id {
                return;
            }
            p.set_busy(None);
            match outcome {
                Ok(mountpoint) => {
                    p.reload_drives();
                    if p.menu.borrow().mode == Mode::Files && p.menu.borrow().query.is_empty() {
                        p.open_drive_mountpoint(&mountpoint);
                    }
                }
                Err(MountError::NeedsAuth) => {
                    p.error("Authentication required to mount drive".into())
                }
                Err(MountError::Message(err)) => p.error(err),
            }
        });
    }

    fn dismiss_at(&self, position: (f64, f64)) -> bool {
        if self.windowed.get() {
            return false;
        }
        if let Some(bounds) = self.box_bounds() {
            return !bounds.contains(position);
        }
        if self.hit_drive(position).is_some() || self.hit_favorite(position).is_some() {
            return false;
        }
        self.pointer_angle(position).is_none()
            || (self.menu.borrow().visible().is_empty()
                && self.motion.borrow().sectors().next().is_none())
    }

    fn hover(self: &Rc<Self>, position: Option<(f64, f64)>) {
        let previous = self.hover_position.replace(position);
        if position.is_none() && previous.is_none() {
            return;
        }
        if self.slider.borrow().is_some() {
            let bounds = self.box_bounds();
            let hit_track = position.is_some_and(|pos| bounds.is_some_and(|b| b.hit_slider_track(pos)));
            let hit_btn = position.and_then(|pos| bounds?.hit_input_button(pos));
            let (changed, btn_changed) = {
                let mut slider = self.slider.borrow_mut();
                if let Some(s) = slider.as_mut() {
                    let h_changed = s.hovered != hit_track;
                    s.hovered = hit_track;
                    let b_changed = !s.dragging && s.selected_button != hit_btn;
                    if b_changed {
                        s.selected_button = hit_btn;
                    }
                    (h_changed || b_changed, b_changed)
                } else {
                    (false, false)
                }
            };
            if !changed {
                return;
            }
            self.sync_slider_snapshot();
            let animate = self.animate.get();
            let mut moving = animate;
            if btn_changed {
                let mut motion = self.motion.borrow_mut();
                moving |= motion.select_input_button(hit_btn) && animate;
                if !animate {
                    motion.advance(10.0);
                }
            }
            if !animate
                && let Some(s) = self.slider.borrow_mut().as_mut()
            {
                s.step(10.0, true);
            }
            self.redraw(moving);
            return;
        }
        if self.input_prompt.borrow().is_some() {
            let hit_btn = position.and_then(|pos| self.box_bounds()?.hit_input_button(pos));
            let changed = {
                let mut prompt = self.input_prompt.borrow_mut();
                if let Some(pr) = prompt.as_mut()
                    && pr.selected_button != hit_btn
                {
                    pr.selected_button = hit_btn;
                    true
                } else {
                    false
                }
            };
            if !changed {
                return;
            }
            self.sync_input_snapshot();
            let mut motion = self.motion.borrow_mut();
            let moving = motion.select_input_button(hit_btn);
            let animate = self.animate.get();
            if !animate {
                motion.advance(10.0);
            }
            drop(motion);
            self.redraw(moving && animate);
            return;
        }
        if self.circle_view.borrow().is_some() {
            let bounds = self.box_bounds();
            let reduced = !self.animate.get();
            let changed = {
                let mut cv_guard = self.circle_view.borrow_mut();
                if let Some(cv) = cv_guard.as_mut() {
                    let hit_btn = position.and_then(|pos| bounds.and_then(|b| cv.hit_button(b, pos)));
                    cv.set_selected_button(hit_btn, reduced)
                } else {
                    false
                }
            };
            if !changed {
                return;
            }
            self.sync_circle_snapshot();
            self.redraw(!reduced);
            return;
        }
        let drive_hit = position.and_then(|pos| self.hit_drive(pos));
        let prev_drive = self.hovered_drive.replace(drive_hit);
        let favorite_hit = position.and_then(|pos| self.hit_favorite(pos));
        let prev_favorite = self.hovered_favorite.replace(favorite_hit);
        let chip_changed = prev_drive != drive_hit || prev_favorite != favorite_hit;
        let selected = if drive_hit.is_some() || favorite_hit.is_some() {
            None
        } else {
            position.and_then(|pos| self.hit(pos))
        };
        let mut menu = self.menu.borrow_mut();
        if !chip_changed && menu.selected == selected {
            return;
        }
        menu.selected = selected;
        if (selected.is_some() || drive_hit.is_some() || favorite_hit.is_some())
            && matches!(
                menu.mode,
                Mode::Files | Mode::Wifi | Mode::Bluetooth | Mode::Notifications | Mode::Settings
            )
            && self.provider_error.borrow().is_none()
        {
            menu.message.clear();
        }
        let focus = selected.filter(|_| !self.file_search_pending(menu.mode));
        drop(menu);
        let mut motion = self.motion.borrow_mut();
        let moving = motion.select(focus);
        let animate = self.animate.get();
        if !animate {
            motion.advance(10.0);
        }
        drop(motion);
        self.redraw(moving && animate);
    }

    fn drag_thumb(self: &Rc<Self>, position: (f64, f64), grab: f64) {
        if let Some(bounds) = self.box_bounds() {
            let mut menu = self.menu.borrow_mut();
            let before = menu.first_visible;
            if menu.uses_list() {
                let first = bounds.dragged_list_first(position, grab, menu.entries.len());
                menu.scroll_list_to(first);
            } else {
                let first = bounds.dragged_first(position, grab, menu.entries.len());
                menu.scroll_box_to(first);
            }
            let changed = menu.first_visible != before;
            drop(menu);
            if changed {
                self.refresh();
            }
        }
    }

    fn set_input(&self, text: &str) {
        self.programmatic_input.set(true);
        self.typing_in_search.set(false);
        self.input.set_text(text);
        self.input.set_position(-1);
        self.programmatic_input.set(false);
    }

    fn set_input_password_mode(&self, password: bool) {
        self.input.set_visibility(!password);
        self.input.set_input_purpose(if password {
            gtk::InputPurpose::Password
        } else {
            gtk::InputPurpose::FreeForm
        });
    }

    fn clear_sensitive_entry(&self) {
        self.set_input("");
        self.set_input_password_mode(false);
    }

    fn push_back(&self, query: &str) {
        let mut stack = self.back_stack.borrow_mut();
        if stack.last().map(String::as_str) != Some(query) {
            stack.push(query.to_owned());
        }
    }

    fn can_suggest(&self, query: &str) -> bool {
        !self.composing.get()
            && self.input.position() as usize == query.chars().count()
            && self.input.selection_bounds().is_none()
    }

    fn file_search_pending(&self, mode: Mode) -> bool {
        mode == Mode::Files && self.file_worker.get()
    }

    fn is_loading(&self, mode: Mode) -> bool {
        if self.progress_view_active() || self.foreground_loading.get().is_some() {
            return true;
        }
        if self.provider_error.borrow().is_some() {
            return false;
        }
        match mode {
            Mode::Files => false,
            Mode::Wifi => self.wifi_state.borrow().is_none() || self.network_loading.get(),
            Mode::Bluetooth => self.bt_state.borrow().is_none() || self.network_loading.get(),
            Mode::Custom => self.custom_loading.get() && self.custom_loading_spin.get(),
            _ => false,
        }
    }

    fn is_catalog_pending(&self, mode: Mode) -> bool {
        if self.provider_error.borrow().is_some() {
            return false;
        }
        match mode {
            Mode::Home | Mode::Settings => false,
            Mode::Files => self.file_worker.get(),
            Mode::Apps => self.apps.borrow().is_none(),
            Mode::Windows => self.windows.borrow().is_none(),
            Mode::Wifi => self.wifi_state.borrow().is_none() || self.network_loading.get(),
            Mode::Bluetooth => self.bt_state.borrow().is_none() || self.network_loading.get(),
            Mode::Notifications => self.notification_items.borrow().is_none(),
            Mode::Clipboard => self.clipboard_items.borrow().is_none(),
            Mode::Custom => self.custom_loading.get(),
        }
    }

    fn mode_accent(&self, mode: Mode) -> ring::Rgb {
        let palette = self.palette.get();
        match mode {
            Mode::Files => palette.accent_files,
            Mode::Apps => palette.accent_apps,
            Mode::Windows => palette.accent_windows,
            Mode::Wifi => palette.accent_wifi,
            Mode::Bluetooth => palette.accent_bluetooth,
            Mode::Notifications => palette.accent_notifications,
            Mode::Clipboard => palette.accent_clipboard,
            Mode::Home | Mode::Custom | Mode::Settings => palette.accent_custom,
        }
    }

    fn connect(self: &Rc<Self>) {
        // GTK can give a remapped window a new wl_surface. Bind the effect
        // once mapped (falling back to the first painted frame) and release it on unmap.
        let initial_window = self.current_window();
        self.connect_window_signals(&initial_window);
        let size_alloc = Cell::new((0, 0));
        let p = self.clone();
        self.area.connect_size_allocate(move |_, alloc| {
            let size = (alloc.width(), alloc.height());
            if size_alloc.replace(size) != size {
                p.painted_bounds.set(None);
                if p.windowed.get() && size.0 > 1 && size.1 > 1 {
                    let (cols, rows) = ring::explorer::windowed_grid_dimensions_with_bubble(
                        (f64::from(size.0), f64::from(size.1)),
                        1.0,
                        ring::Room {
                            bubble: p.shows_launcher_bubble(),
                            favorites: p.shows_favorites_with_menu(&p.menu.borrow()),
                        },
                    );
                    let changed = p.menu.borrow_mut().set_grid_dimensions(cols, rows);
                    if changed {
                        p.refresh();
                    }
                }
            }
        });
        let p = self.clone();
        self.area.connect_draw(move |_, cr| {
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_rgba(0., 0., 0., 0.);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
            if p.island_morph
                .as_ref()
                .is_some_and(|m| m.handoff_clear_exit.get())
            {
                p.clear_blur_effect();
                p.painted_bounds.set(None);
                if let Some(morph) = p.island_morph.as_ref()
                    && !morph.exit_scheduled.replace(true)
                {
                    let picker = p.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(display) = gdk::Display::default() {
                            display.flush();
                        }
                        picker.hide_and_quit_now();
                    });
                }
                return glib::Propagation::Stop;
            }
            let mon = p.monitor.geometry();
            let size = (p.area.allocated_width(), p.area.allocated_height());
            let placeholder =
                !p.windowed.get() && !covers_screen(size, (mon.width(), mon.height()));
            if placeholder || p.drag_overlay_hidden.get() {
                p.clear_blur_effect();
                p.painted_bounds.set(None);
                return glib::Propagation::Stop;
            }
            if let Some(g) = p.geometry() {
                if !p.windowed.get()
                    && let Some(morph) = p.island_morph.as_ref()
                    && !morph.hide_scheduled.replace(true)
                {
                    // Notify ReIsland right after GTK finishes committing frame 0
                    // so ReIsland never disappears before ReCircles covers its rect.
                    let picker_for_hide = p.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(display) = gdk::Display::default() {
                            display.flush();
                        }
                        if let Some(morph) = picker_for_hide.island_morph.as_ref() {
                            morph.channel.borrow_mut().notify_hide();
                        }
                    });
                }
                let bounds = p.box_bounds();
                let current_rect = p.damage_rect();
                let clip_rects = clip_rects_from_context(cr);
                // Skip unrelated partial exposes (such as the invisible Entry
                // at (0, 0)) that do not touch the picker at all.
                if !p.show_help.get()
                    && let (Some(painted), Some(curr), Some(rects)) =
                        (p.painted_bounds.get(), current_rect, clip_rects.as_deref())
                    && !clip_rects_intersect(rects, curr)
                    && !clip_rects_intersect(rects, painted)
                {
                    return glib::Propagation::Stop;
                }
                p.bubble_rect.set(None);
                let translucency = p.translucency.get();
                let blur_wanted = p.blur_enabled.get();
                let mut binding = p.blur.borrow_mut();
                match (blur_wanted, binding.as_ref()) {
                    (false, Some(Some(_))) | (true, Some(None)) => {
                        *binding = None;
                        p.last_blur_rects.borrow_mut().take();
                    }
                    _ => {}
                }
                let current_win = p.current_window();
                let effect = binding
                    .get_or_insert_with(|| {
                        if !blur_wanted {
                            None
                        } else {
                            Blur::attach_nonblocking(&current_win)
                        }
                    })
                    .as_mut();
                let blur_available = effect.as_deref().is_some_and(Blur::available);
                let menu = p.menu.borrow();
                let pending = p.file_search_pending(menu.mode);
                let loading = p.is_loading(menu.mode);
                let progress_view = p.progress_view_active();
                let hide_entries = progress_view || p.foreground_loading.get().is_some();
                let shows_progress_ui = p.shows_launcher_progress();
                let palette = p.palette.get();
                let motion_borrow = p.motion.borrow();
                let file_op_info = if shows_progress_ui {
                    p.file_op.borrow().as_ref().map(|op| {
                        let (_, raw_label, percent) = op.progress_display();
                        let cancelling = op.is_cancelling();
                        let label = if cancelling {
                            "Cancelling…".to_owned()
                        } else {
                            raw_label
                        };
                        let status = if cancelling {
                            "Cancelling…".to_owned()
                        } else if p.windowed.get() {
                            "Esc to close".to_owned()
                        } else {
                            "Esc or click outside to close".to_owned()
                        };
                        (op.title.clone(), op.accent, label, percent, status)
                    })
                } else {
                    None
                };
                let staging_badge_owned = if menu.mode == Mode::Files
                    && !progress_view
                    && p.file_prompt.borrow().is_none()
                {
                    p.file_selection.borrow().badge().or_else(|| {
                        p.archive_selection
                            .borrow()
                            .as_ref()
                            .and_then(ArchiveSelection::badge)
                    })
                } else if menu.mode == Mode::Notifications
                    && !progress_view
                    && p.notification_prompt.borrow().is_none()
                    && p.open_notification.borrow().is_none()
                {
                    p.notification_selection.borrow().badge()
                } else if menu.mode == Mode::Clipboard && p.clipboard_prompt.borrow().is_none() {
                    let count = p.clipboard_selection.borrow().len();
                    (count > 0).then(|| (FileMark::Delete, format!("Delete {count}")))
                } else {
                    None
                };
                let drives_borrow = p.drives.borrow();
                let show_drives = p.shows_drives_with_menu(&menu) && !drives_borrow.is_empty();
                let drive_chips = if show_drives {
                    build_drive_chips(
                        &drives_borrow,
                        p.hovered_drive.get(),
                        p.pressed_drive.get(),
                    )
                } else {
                    Vec::new()
                };
                let hovered_drive_detail = show_drives
                    .then(|| p.hovered_drive.get().and_then(|i| drives_borrow.get(i)))
                    .flatten()
                    .map(DriveEntry::detail);
                let favorites_borrow = p.favorites.borrow();
                let favorite_labels = p.favorite_labels();
                let favorites_live = p.shows_favorites_with_menu(&menu);
                let favorite_chips = build_favorite_chips(
                    &favorites_borrow,
                    &favorite_labels,
                    &menu.query,
                    p.hovered_favorite.get().filter(|_| favorites_live),
                    p.pressed_favorite.get().filter(|_| favorites_live),
                );
                let hovered_favorite_path = p
                    .hovered_favorite
                    .get()
                    .filter(|_| favorites_live)
                    .and_then(|i| favorites_borrow.get(i))
                    .map(|entry| entry.path.to_string_lossy().into_owned());
                let status_text = if let Some(field) = p.key_capture.get() {
                    format!(
                        "Press a key combination for {}… (Esc to cancel)",
                        field.label()
                    )
                } else if progress_view
                    && let Some((_, _, _, _, ref op_status)) = file_op_info
                {
                    op_status.clone()
                } else if let Some(status) = p.foreground_loading.get() {
                    status.to_owned()
                } else if let Some(busy) = p.busy_message.borrow().as_ref() {
                    busy.clone()
                } else if pending || loading {
                    String::new()
                } else if let Some(detail) = hovered_drive_detail {
                    detail
                } else if let Some(path) = hovered_favorite_path.filter(|_| menu.message.is_empty()) {
                    path
                } else if p.pick_files && menu.message.is_empty() {
                    format!("{} selected · Ctrl+S / right-click to select · Ctrl+A for all · Enter to send", p.file_selection.borrow().paths.len())
                } else if menu.mode == Mode::Files
                    && menu.message.is_empty()
                    && menu.selected.is_none()
                    && p.file_prompt.borrow().is_none()
                    && let Some(hint) = p.file_selection.borrow().idle_hint().or_else(|| {
                        p.archive_selection
                            .borrow()
                            .as_ref()
                            .and_then(ArchiveSelection::idle_hint)
                    })
                {
                    hint
                } else if menu.mode == Mode::Notifications
                    && menu.message.is_empty()
                    && menu.selected.is_none()
                    && p.notification_prompt.borrow().is_none()
                    && p.open_notification.borrow().is_none()
                    && let Some(hint) = p.notification_selection.borrow().idle_hint()
                {
                    hint
                } else {
                    menu.status()
                };
                let title_str = if progress_view {
                    file_op_info
                        .as_ref()
                        .map_or(menu.title(), |(t, ..)| t.as_str())
                } else {
                    menu.title()
                };
                let query_str = if progress_view {
                    ""
                } else {
                    menu.query.as_str()
                };
                let view = ring::View {
                    motion: &motion_borrow,
                    palette: &palette,
                    count: if hide_entries { 0 } else { menu.visible().len() },
                    pressed: menu
                        .pressed
                        .filter(|_| !pending && !hide_entries)
                        .map(|(i, _)| i),
                    title: title_str,
                    query: query_str,
                    suggestion: if !hide_entries
                        && !pending
                        && p.can_suggest(&menu.query)
                    {
                        menu.suggestion().map_or("", |(_, suffix)| suffix)
                    } else {
                        ""
                    },
                    status: &status_text,
                    page: (!hide_entries && menu.pages() > 1)
                        .then(|| (menu.page() + 1, menu.pages())),
                    high_contrast: p.high_contrast.get(),
                    solid: p.solid.get(),
                    translucency,
                    blur: blur_wanted,
                    blur_available,
                    loading_accent: p
                        .loading_accent
                        .get()
                        .or_else(|| {
                            (p.file_prompt.borrow().is_none()
                                && p.notification_prompt.borrow().is_none())
                            .then(|| p.mode_accent(menu.mode))
                        }),
                    focus_item_accent: !progress_view && menu.mode == Mode::Home,
                    staging_badge: staging_badge_owned
                        .as_ref()
                        .map(|(mark, label)| ring::StagingBadge {
                            mark: *mark,
                            label: label.as_str(),
                        }),
                    progress: file_op_info.as_ref().map(
                        |(op_title, accent, label, percent, _)| ring::ProgressBar {
                            title: op_title.as_str(),
                            silk: motion_borrow.progress_silk(),
                            label: label.as_str(),
                            percent: percent.as_str(),
                            accent: *accent,
                            full_view: progress_view,
                            bubble_rect: Some(&p.bubble_rect),
                        },
                    ),
                    drives: &drive_chips,
                    favorites: ring::Favorites {
                        chips: &favorite_chips,
                        room: g.favorite_room(),
                    },
                };
                let draw_bounds_content = |cr: &cairo::Context,
                                           bounds: ring::explorer::Bounds|
                 -> Result<cairo::Region, cairo::Error> {
                    let motion_ref = p.motion.borrow();
                    let has_prompt = p.input_prompt.borrow().is_some();
                    let has_slider = p.slider.borrow().is_some();
                    let has_input = has_prompt || has_slider;
                    let has_snapshot = p.last_input_state.borrow().is_some()
                        || p.last_slider_state.borrow().is_some();
                    let has_circle = !has_input && p.circle_view.borrow().is_some();
                    let has_circle_snapshot = p.last_circle_state.borrow().is_some();
                    let uses_list = !has_circle
                        && menu.uses_list()
                        && (!menu.entries.is_empty() || !menu.query.is_empty());
                    let draw_as_input = has_input
                        || (!menu.uses_box()
                            && !uses_list
                            && !has_circle
                            && motion_ref.input_mix() > 0.001
                            && motion_ref.input_mix() >= motion_ref.circle_mix()
                            && has_snapshot)
                        || (motion_ref.input_mix()
                            > motion_ref
                                .box_mix()
                                .max(motion_ref.list_mix())
                                .max(motion_ref.circle_mix())
                            && has_snapshot);
                    let draw_as_circle = !draw_as_input
                        && (has_circle
                            || (!menu.uses_box()
                                && !uses_list
                                && motion_ref.circle_mix() > 0.001
                                && has_circle_snapshot)
                            || (motion_ref.circle_mix()
                                > motion_ref.box_mix().max(motion_ref.list_mix())
                                && has_circle_snapshot));
                    let draw_as_list = !p.windowed.get()
                        && !draw_as_input
                        && !draw_as_circle
                        && (uses_list || motion_ref.list_mix() > motion_ref.box_mix());
                    drop(motion_ref);
                    if progress_view && p.windowed.get() {
                        ring::explorer::draw(
                            cr,
                            bounds,
                            &view,
                            &ring::explorer::GridState {
                                first: 0,
                                total: 0,
                                selected: None,
                                shortcuts: false,
                                dragging_thumb: false,
                            },
                        )
                    } else if draw_as_input {
                        if has_slider
                            || (!has_prompt
                                && p.last_input_state.borrow().is_none()
                                && p.last_slider_state.borrow().is_some())
                        {
                            let state = p
                                .slider
                                .borrow()
                                .clone()
                                .or_else(|| p.last_slider_state.borrow().clone())
                                .unwrap();
                            ring::explorer::draw_slider(cr, bounds, &view, &state)
                        } else {
                            let state = p
                                .current_input_state()
                                .or_else(|| p.last_input_state.borrow().clone())
                                .unwrap();
                            ring::explorer::draw_input(cr, bounds, &view, &state)
                        }
                    } else if draw_as_circle {
                        let help_key = p.config.borrow().keybinds.help_key_label();
                        if has_circle {
                            let mut guard = p.circle_view.borrow_mut();
                            if let Some(state) = guard.as_mut() {
                                ring::circle::draw_circle(
                                    cr,
                                    bounds,
                                    &view,
                                    state,
                                    help_key.as_deref(),
                                )
                            } else {
                                Ok(cairo::Region::create())
                            }
                        } else {
                            let mut guard = p.last_circle_state.borrow_mut();
                            if let Some(state) = guard.as_mut() {
                                ring::circle::draw_circle(
                                    cr,
                                    bounds,
                                    &view,
                                    state,
                                    help_key.as_deref(),
                                )
                            } else {
                                Ok(cairo::Region::create())
                            }
                        }
                    } else if draw_as_list {
                        ring::explorer::draw_list(
                            cr,
                            bounds,
                            &view,
                            &ring::explorer::ListState {
                                first: menu.first_visible,
                                total: menu.entries.len(),
                                selected: menu.selected.filter(|_| !pending),
                                dragging_thumb: p.thumb_grab.get().is_some(),
                            },
                        )
                    } else {
                        ring::explorer::draw(
                            cr,
                            bounds,
                            &view,
                            &ring::explorer::GridState {
                                first: menu.first_visible,
                                total: menu.entries.len(),
                                selected: menu.selected.filter(|_| !pending),
                                shortcuts: p.keybinds.borrow().number_shortcuts,
                                dragging_thumb: p.thumb_grab.get().is_some(),
                            },
                        )
                    }
                };
                let result = ring::draw_picker(
                    cr,
                    &g,
                    &view,
                    p.area.allocated_width(),
                    current_rect,
                    bounds,
                    &draw_bounds_content,
                );
                let region = result.unwrap_or_else(|err| {
                    eprintln!("ReCircles could not draw the picker: {err}");
                    cairo::Region::create()
                });
                if p.show_help.get() {
                    let viewport = (
                        p.area.allocated_width() as f64,
                        p.area.allocated_height() as f64,
                    );
                    if p.windowed.get() {
                        cr.set_source_rgba(0.0, 0.0, 0.0, 0.28);
                        cr.rectangle(0.0, 0.0, viewport.0, viewport.1);
                        let _ = cr.fill();
                    }
                    if let Ok(help_region) = ring::draw_help_overlay(
                        cr,
                        &g,
                        viewport,
                        &view,
                        &p.config.borrow().keybinds,
                    ) {
                        let _ = region.union(&help_region);
                    }
                }
                let full_surface = cairo::RectangleInt::new(
                    0,
                    0,
                    p.area.allocated_width().max(0),
                    p.area.allocated_height().max(0),
                );
                if let Some(effect) = effect {
                    let _ = region.intersect_rectangle(&full_surface);
                    let n = region.num_rectangles();
                    let mut rects = Vec::with_capacity(n.max(0) as usize);
                    for i in 0..n {
                        rects.push(region.rectangle(i));
                    }
                    let mut prev = p.last_blur_rects.borrow_mut();
                    if prev.as_deref() != Some(rects.as_slice()) {
                        effect.update_rectangles(&rects);
                        *prev = Some(rects);
                    }
                } else {
                    p.last_blur_rects.borrow_mut().take();
                }
                if p.show_help.get() {
                    p.painted_bounds.set(Some(full_surface));
                } else {
                    p.painted_bounds.set(next_painted_bounds(
                        p.painted_bounds.get(),
                        current_rect,
                        clip_rects.as_deref(),
                        full_surface,
                    ));
                }
            } else {
                p.painted_bounds.set(None);
            }
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_motion_notify_event(move |_, event| {
            if p.is_closing() || p.progress_view_active() || p.foreground_task_active.get() {
                return glib::Propagation::Stop;
            }
            if p.slider.borrow().as_ref().is_some_and(|s| s.dragging) {
                if let Some(bounds) = p.box_bounds() {
                    let reduced = !p.animate.get();
                    let update = {
                        let mut slider = p.slider.borrow_mut();
                        if let Some(s) = slider.as_mut() {
                            let (val, exact, overshoot) =
                                bounds.slider_drag_value(event.position(), s.field, s.grab_offset_x);
                            s.set_dragged(val, exact, overshoot, reduced);
                            Some((s.field, val))
                        } else {
                            None
                        }
                    };
                    if let Some((field, val)) = update {
                        p.apply_slider_live(field, val);
                        p.queue_dirty();
                    }
                }
                return glib::Propagation::Stop;
            }
            if let Some(drag) = p.color_drag.get() {
                if let Some(bounds) = p.box_bounds() {
                    match drag {
                        ColorDrag::Sv => {
                            let (s, v) = bounds.color_sv_at(event.position());
                            p.set_color_sv(s, v);
                        }
                        ColorDrag::Hue => {
                            let h = bounds.color_hue_at(event.position());
                            p.set_color_hue(h);
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            if let Some(grab) = p.thumb_grab.get() {
                p.drag_thumb(event.position(), grab);
                return glib::Propagation::Stop;
            }
            if p.input_prompt.borrow().is_none()
                && p.slider.borrow().is_none()
                && let Some(grab) = p
                    .circle_view
                    .borrow()
                    .as_ref()
                    .and_then(|cv| cv.dragging_arc)
            {
                if let Some(bounds) = p.box_bounds() {
                    if let Some(cv) = p.circle_view.borrow_mut().as_mut() {
                        cv.drag_arc_to(bounds, event.position(), grab, true);
                    }
                    p.sync_circle_snapshot();
                    p.queue_dirty();
                }
                return glib::Propagation::Stop;
            }
            if p.pending_file_drag.borrow().is_some() {
                if !event.state().contains(gdk::ModifierType::BUTTON1_MASK) {
                    p.pending_file_drag.replace(None);
                } else {
                    let pos = event.position();
                    let start = p
                        .pending_file_drag
                        .borrow()
                        .as_ref()
                        .map(|d| d.start);
                    if let Some(start) = start
                        && p.area.drag_check_threshold(
                            start.0.round() as i32,
                            start.1.round() as i32,
                            pos.0.round() as i32,
                            pos.1.round() as i32,
                        )
                        && let Some(pending) = p.pending_file_drag.borrow_mut().take()
                    {
                        p.start_file_drag(pending, pos);
                        return glib::Propagation::Stop;
                    }
                }
            }
            p.hover(Some(event.position()));
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_leave_notify_event(move |_, _| {
            if !p.foreground_task_active.get() {
                p.hover(None);
            }
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_button_press_event(move |_, event| {
            if p.is_closing() || p.foreground_task_active.get() {
                return glib::Propagation::Stop;
            }
            p.pending_file_drag.replace(None);
            if p.show_help.get() {
                p.show_help.set(false);
                p.painted_bounds.set(None);
                p.queue_dirty();
                return glib::Propagation::Stop;
            }
            if p.hit_bubble(event.position()) {
                p.suppress_release_button.set(Some(event.button()));
                match event.button() {
                    1 => p.open_progress_view(),
                    3 => p.cancel_file_op(),
                    _ => {}
                }
                return glib::Propagation::Stop;
            }
            if p.progress_view_active() {
                if event.button() == 1 {
                    if p.windowed.get() {
                        p.begin_window_move(event);
                    } else {
                        let bounds = p.painted_bounds.get().or_else(|| p.damage_rect());
                        if bounds.is_none_or(|rect| !point_in_rect(event.position(), rect)) {
                            p.close_progress_view();
                            p.suppress_release_button.set(Some(event.button()));
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            if p.slider.borrow().is_some() {
                if event.button() == 1
                    && let Some(bounds) = p.box_bounds()
                {
                    if bounds.hit_slider_track(event.position()) {
                        let reduced = !p.animate.get();
                        let update = {
                            let mut slider = p.slider.borrow_mut();
                            if let Some(s) = slider.as_mut() {
                                let grab_offset = bounds.slider_grab_offset(
                                    event.position(),
                                    s.field,
                                    s.visual_value,
                                );
                                s.dragging = true;
                                s.hovered = true;
                                s.grab_offset_x = grab_offset;
                                s.selected_button = None;
                                s.pressed_button = None;
                                let (val, exact, overshoot) = bounds.slider_drag_value(
                                    event.position(),
                                    s.field,
                                    grab_offset,
                                );
                                s.set_dragged(val, exact, overshoot, reduced);
                                Some((s.field, val))
                            } else {
                                None
                            }
                        };
                        p.motion.borrow_mut().select_input_button(None);
                        if let Some((field, val)) = update {
                            p.apply_slider_live(field, val);
                            p.redraw(p.animate.get());
                        }
                        return glib::Propagation::Stop;
                    }
                    let hit_btn = bounds.hit_input_button(event.position());
                    if hit_btn.is_none() && p.windowed.get() {
                        p.begin_window_move(event);
                        return glib::Propagation::Stop;
                    }
                    if let Some(s) = p.slider.borrow_mut().as_mut() {
                        s.selected_button = hit_btn;
                        s.pressed_button = hit_btn;
                    }
                    p.refresh();
                }
                return glib::Propagation::Stop;
            }
            if p.input_prompt.borrow().is_some() {
                if event.button() == 1 {
                    let is_password = p
                        .input_prompt
                        .borrow()
                        .as_ref()
                        .is_some_and(|pr| pr.password && pr.color.is_none());
                    if is_password
                        && p.box_bounds()
                            .is_some_and(|b| b.hit_input_eye(event.position()))
                    {
                        if let Some(pr) = p.input_prompt.borrow_mut().as_mut() {
                            pr.reveal_password = !pr.reveal_password;
                        }
                        p.sync_input_snapshot();
                        p.queue_dirty();
                        p.input.grab_focus();
                        return glib::Propagation::Stop;
                    }
                    let is_color = p
                        .input_prompt
                        .borrow()
                        .as_ref()
                        .is_some_and(|pr| pr.color.is_some());
                    if is_color
                        && let Some(bounds) = p.box_bounds()
                    {
                        if let Some((s, v)) = bounds.hit_color_sv(event.position()) {
                            p.color_drag.set(Some(ColorDrag::Sv));
                            p.set_color_sv(s, v);
                            p.input.grab_focus();
                            return glib::Propagation::Stop;
                        }
                        if let Some(h) = bounds.hit_color_hue(event.position()) {
                            p.color_drag.set(Some(ColorDrag::Hue));
                            p.set_color_hue(h);
                            p.input.grab_focus();
                            return glib::Propagation::Stop;
                        }
                    }
                    let hit_btn = p
                        .box_bounds()
                        .and_then(|b| b.hit_input_button(event.position()));
                    if hit_btn.is_none()
                        && p.windowed.get()
                        && event.position().1 <= 46.0 * p.active_ui_scale()
                    {
                        p.begin_window_move(event);
                        return glib::Propagation::Stop;
                    }
                    let mut prompt = p.input_prompt.borrow_mut();
                    if let Some(pr) = prompt.as_mut() {
                        pr.selected_button = hit_btn;
                        pr.pressed_button = hit_btn;
                    }
                    drop(prompt);
                    p.input.grab_focus();
                    p.refresh();
                }
                return glib::Propagation::Stop;
            }
            if p.circle_view.borrow().is_some() {
                if let Some(bounds) = p.box_bounds() {
                    if event.button() == 1 {
                        let grab = p
                            .circle_view
                            .borrow()
                            .as_ref()
                            .and_then(|cv| cv.grab_arc_scrollbar(bounds, event.position()));
                        if let Some(grab) = grab {
                            if let Some(cv) = p.circle_view.borrow_mut().as_mut() {
                                cv.dragging_arc = Some(grab);
                                cv.drag_arc_to(bounds, event.position(), grab, true);
                            }
                            p.hover_position.set(None);
                            p.sync_circle_snapshot();
                            p.queue_dirty();
                            return glib::Propagation::Stop;
                        }
                    }
                    if matches!(event.button(), 1 | 3) {
                        let reduced = !p.animate.get();
                        let mut hit_btn = None;
                        if let Some(cv) = p.circle_view.borrow_mut().as_mut() {
                            hit_btn = cv.hit_button(bounds, event.position());
                            cv.set_selected_button(hit_btn, reduced);
                            cv.pressed_button = hit_btn;
                        }
                        let hit_help = event.button() == 1
                            && hit_btn.is_none()
                            && {
                                let help_key = p.config.borrow().keybinds.help_key_label();
                                p.circle_view.borrow().as_ref().is_some_and(|cv| {
                                    ring::circle::hit_help_hint(
                                        bounds,
                                        cv,
                                        event.position(),
                                        help_key.as_deref(),
                                    )
                                })
                            };
                        if event.button() == 1 && hit_btn.is_none() && !hit_help && p.windowed.get() {
                            p.begin_window_move(event);
                            return glib::Propagation::Stop;
                        }
                        p.sync_circle_snapshot();
                        p.refresh();
                    }
                }
                return glib::Propagation::Stop;
            }
            if event.button() == 1
                && let Some(bounds) = p.box_bounds()
            {
                let menu = p.menu.borrow();
                let grab = if menu.uses_list() {
                    bounds.grab_list_thumb(event.position(), menu.first_visible, menu.entries.len())
                } else {
                    bounds.grab_thumb(event.position(), menu.first_visible, menu.entries.len())
                };
                drop(menu);
                if let Some(grab) = grab {
                    p.thumb_grab.set(Some(grab));
                    p.hover_position.set(None);
                    p.drag_thumb(event.position(), grab);
                    p.queue_dirty();
                    return glib::Propagation::Stop;
                }
            }
            if matches!(event.button(), 1 | 3) {
                if let Some(drive_idx) = p.hit_drive(event.position()) {
                    p.hovered_drive.set(Some(drive_idx));
                    p.pressed_drive.set(Some((drive_idx, event.button())));
                    let mut m = p.menu.borrow_mut();
                    m.selected = None;
                    m.pressed = None;
                    drop(m);
                    p.refresh();
                    return glib::Propagation::Stop;
                }
                p.pressed_drive.set(None);
                let favorite = p.hit_favorite(event.position()).filter(|_| event.button() == 1);
                p.pressed_favorite.set(favorite);
                if favorite.is_some() {
                    p.hovered_favorite.set(favorite);
                    let mut m = p.menu.borrow_mut();
                    m.selected = None;
                    m.pressed = None;
                    drop(m);
                    p.refresh();
                    return glib::Propagation::Stop;
                }
                let hit = p.hit(event.position());
                if event.button() == 1 && hit.is_none() && p.windowed.get() {
                    p.begin_window_move(event);
                    return glib::Propagation::Stop;
                }
                if event.button() == 1
                    && let Some(i) = hit
                    && p.file_prompt.borrow().is_none()
                    && p.archive_view.borrow().is_none()
                {
                    let drag_info = {
                        let menu = p.menu.borrow();
                        if menu.mode == Mode::Files
                            && let Some(Target::File(entry)) = menu.visible().get(i)
                        {
                            let paths = drag_paths_for_file(&p.file_selection.borrow(), &entry.path);
                            Some((paths, entry.label(), Target::File(entry.clone()).icon()))
                        } else {
                            None
                        }
                    };
                    if let Some((paths, label, icon)) = drag_info {
                        p.pending_file_drag.replace(Some(PendingFileDrag {
                            start: event.position(),
                            paths,
                            label,
                            icon,
                            press_event: (**event).clone(),
                        }));
                    }
                }
                let mut m = p.menu.borrow_mut();
                m.selected = hit;
                m.pressed = hit.map(|i| (i, event.button()));
                drop(m);
                p.refresh();
            }
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_button_release_event(move |_, event| {
            if p.is_closing() {
                return glib::Propagation::Stop;
            }
            if p.foreground_task_active.get() {
                if event.button() == 1 && p.dismiss_at(event.position()) {
                    p.request_close();
                }
                return glib::Propagation::Stop;
            }
            p.pending_file_drag.replace(None);
            if p.active_file_drag.borrow().is_some() {
                return glib::Propagation::Stop;
            }
            if p.suppress_release_button.get() == Some(event.button()) {
                p.suppress_release_button.set(None);
                return glib::Propagation::Stop;
            }
            if p.progress_view_active() {
                return glib::Propagation::Stop;
            }
            if p.slider.borrow().is_some() {
                let was_dragging = p.slider.borrow().as_ref().is_some_and(|s| s.dragging);
                if was_dragging {
                    let reduced = !p.animate.get();
                    let hovered = p
                        .box_bounds()
                        .is_some_and(|b| b.hit_slider_track(event.position()));
                    if let Some(s) = p.slider.borrow_mut().as_mut() {
                        s.hovered = hovered;
                        s.end_drag(reduced);
                    }
                    p.sync_slider_snapshot();
                    p.redraw(!reduced);
                    return glib::Propagation::Stop;
                }
                if event.button() == 1 {
                    let hit_btn = p
                        .box_bounds()
                        .and_then(|b| b.hit_input_button(event.position()));
                    let pressed_btn = p
                        .slider
                        .borrow_mut()
                        .as_mut()
                        .and_then(|s| s.pressed_button.take());
                    if let Some(btn) = pressed_btn {
                        if hit_btn == Some(btn) {
                            if btn == 0 {
                                p.save_slider();
                            } else {
                                p.cancel_slider();
                            }
                        } else {
                            p.refresh();
                        }
                    } else if p.dismiss_at(event.position()) {
                        if !p.windowed.get() {
                            p.request_close();
                        } else {
                            p.cancel_slider();
                            gtk::main_quit();
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            if p.input_prompt.borrow().is_some() {
                if event.button() == 1 {
                    if p.color_drag.take().is_some() {
                        p.sync_input_snapshot();
                        p.queue_dirty();
                        return glib::Propagation::Stop;
                    }
                    let hit_btn = p
                        .box_bounds()
                        .and_then(|b| b.hit_input_button(event.position()));
                    let pressed_btn = p
                        .input_prompt
                        .borrow_mut()
                        .as_mut()
                        .and_then(|pr| pr.pressed_button.take());
                    if let Some(btn) = pressed_btn {
                        if hit_btn == Some(btn) {
                            if btn == 0 {
                                p.submit_input_prompt();
                            } else {
                                p.cancel_input_prompt();
                            }
                        } else {
                            p.refresh();
                        }
                    } else if p.dismiss_at(event.position()) {
                        if !p.windowed.get() {
                            p.request_close();
                        } else {
                            p.cancel_input_prompt();
                            gtk::main_quit();
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            if p.circle_view.borrow().is_some() {
                let was_arc = p
                    .circle_view
                    .borrow_mut()
                    .as_mut()
                    .and_then(|cv| cv.dragging_arc.take())
                    .is_some();
                if was_arc {
                    p.sync_circle_snapshot();
                    p.queue_dirty();
                    return glib::Propagation::Stop;
                }
                if matches!(event.button(), 1 | 3) {
                    let hit_btn = p.box_bounds().and_then(|b| {
                        p.circle_view
                            .borrow()
                            .as_ref()
                            .and_then(|cv| cv.hit_button(b, event.position()))
                    });
                    let pressed_btn = p
                        .circle_view
                        .borrow_mut()
                        .as_mut()
                        .and_then(|cv| cv.pressed_button.take());
                    p.sync_circle_snapshot();
                    if let Some(btn) = pressed_btn {
                        if hit_btn == Some(btn) {
                            p.activate_circle_button(btn, event.button() == 3);
                        } else {
                            p.refresh();
                        }
                    } else if event.button() == 1
                        && p.box_bounds().is_some_and(|b| {
                            let help_key = p.config.borrow().keybinds.help_key_label();
                            p.circle_view.borrow().as_ref().is_some_and(|cv| {
                                ring::circle::hit_help_hint(
                                    b,
                                    cv,
                                    event.position(),
                                    help_key.as_deref(),
                                )
                            })
                        })
                    {
                        p.show_help.set(true);
                        p.painted_bounds.set(None);
                        p.queue_dirty();
                    } else if event.button() == 1 && p.dismiss_at(event.position()) {
                        p.request_close();
                    }
                }
                return glib::Propagation::Stop;
            }
            if event.button() == 1 && p.thumb_grab.take().is_some() {
                p.queue_dirty();
                return glib::Propagation::Stop;
            }
            if let Some((drive_idx, btn)) = p.pressed_drive.take() {
                let hit_drive = p.hit_drive(event.position());
                p.refresh();
                if btn == event.button() && hit_drive == Some(drive_idx) {
                    p.activate_drive(drive_idx, btn == 3);
                }
                return glib::Propagation::Stop;
            }
            if event.button() == 1
                && let Some(index) = p.pressed_favorite.take()
            {
                let hit = p.hit_favorite(event.position());
                p.refresh();
                if hit == Some(index) {
                    p.open_favorite(index);
                }
                return glib::Propagation::Stop;
            }
            let hit = p.hit(event.position());
            let pressed = p.menu.borrow_mut().pressed.take();
            if pressed.is_some() {
                p.refresh();
            }
            if let Some(i) = hit {
                if pressed == Some((i, event.button())) {
                    p.activate(i, event.button() == 3);
                }
            } else if pressed.is_none()
                && event.button() == 1
                && p.dismiss_at(event.position())
            {
                p.request_close();
            }
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_scroll_event(move |_, event| {
            if p.is_closing() || p.progress_view_active() || p.foreground_task_active.get() {
                return glib::Propagation::Stop;
            }
            if p.slider.borrow().is_some() {
                let dir: i16 = match event.direction() {
                    gdk::ScrollDirection::Up | gdk::ScrollDirection::Right => 1,
                    gdk::ScrollDirection::Down | gdk::ScrollDirection::Left => -1,
                    gdk::ScrollDirection::Smooth => {
                        let (_, dy) = event.delta();
                        if dy < -0.05 {
                            1
                        } else if dy > 0.05 {
                            -1
                        } else {
                            0
                        }
                    }
                    _ => 0,
                };
                if dir != 0 {
                    let reduced = !p.animate.get();
                    let shift = event.state().contains(gdk::ModifierType::SHIFT_MASK);
                    let update = {
                        let mut slider = p.slider.borrow_mut();
                        if let Some(s) = slider.as_mut()
                            && s.step_by(dir * s.field.step_scroll(shift), reduced)
                        {
                            Some((s.field, s.value))
                        } else {
                            None
                        }
                    };
                    if let Some((field, val)) = update {
                        p.apply_slider_live(field, val);
                        p.redraw(!reduced);
                    }
                }
                return glib::Propagation::Stop;
            }
            if p.input_prompt.borrow().is_some() {
                let is_color = p
                    .input_prompt
                    .borrow()
                    .as_ref()
                    .is_some_and(|pr| pr.color.is_some());
                if is_color {
                    let dir = match event.direction() {
                        gdk::ScrollDirection::Up | gdk::ScrollDirection::Right => 1.0,
                        gdk::ScrollDirection::Down | gdk::ScrollDirection::Left => -1.0,
                        gdk::ScrollDirection::Smooth => {
                            let (_, dy) = event.delta();
                            if dy < 0.0 { 1.0 } else if dy > 0.0 { -1.0 } else { 0.0 }
                        }
                        _ => 0.0,
                    };
                    if dir != 0.0 {
                        let step = if event.state().contains(gdk::ModifierType::SHIFT_MASK) {
                            24.0
                        } else {
                            6.0
                        };
                        let cur_h = p
                            .input_prompt
                            .borrow()
                            .as_ref()
                            .and_then(|pr| pr.color.map(|cp| cp.h))
                            .unwrap_or(0.0);
                        p.set_color_hue((cur_h + dir * step).rem_euclid(360.0));
                    }
                }
                return glib::Propagation::Stop;
            }
            if p.circle_view.borrow().is_some() {
                let delta_px = match event.direction() {
                    gdk::ScrollDirection::Up => -56.0,
                    gdk::ScrollDirection::Down => 56.0,
                    gdk::ScrollDirection::Smooth => {
                        let (_, dy) = event.delta();
                        dy * 42.0
                    }
                    _ => 0.0,
                };
                if delta_px.abs() > 0.1 {
                    let reduced = !p.animate.get();
                    let changed = p
                        .circle_view
                        .borrow_mut()
                        .as_mut()
                        .is_some_and(|cv| cv.scroll_by(delta_px, reduced));
                    if changed {
                        p.hover_position.set(Some(event.position()));
                        p.sync_circle_snapshot();
                        p.redraw(!reduced);
                    }
                }
                return glib::Propagation::Stop;
            }
            let step = match event.direction() {
                gdk::ScrollDirection::Up | gdk::ScrollDirection::Left => {
                    p.scroll.borrow_mut().reset();
                    -1
                }
                gdk::ScrollDirection::Down | gdk::ScrollDirection::Right => {
                    p.scroll.borrow_mut().reset();
                    1
                }
                gdk::ScrollDirection::Smooth => {
                    let (dx, dy) = event.delta();
                    let touchpad = event
                        .source_device()
                        .is_some_and(|d| d.source() == gdk::InputSource::Touchpad);
                    p.scroll
                        .borrow_mut()
                        .smooth(dx, dy, event.is_stop(), touchpad)
                }
                _ => 0,
            };
            if step != 0 && !p.file_search_pending(p.menu.borrow().mode) {
                p.hover_position.set(Some(event.position()));
                let mut menu = p.menu.borrow_mut();
                let before = menu.first_visible;
                if menu.uses_list() {
                    let first = before.saturating_add_signed(step);
                    menu.scroll_list_to(first);
                } else if menu.uses_box() {
                    let cols = menu.grid_cols() as isize;
                    let first = before.saturating_add_signed(step * cols);
                    menu.scroll_box_to(first);
                } else {
                    menu.turn_page(step);
                }
                let changed = menu.first_visible != before;
                drop(menu);
                if changed {
                    p.refresh();
                    if !p.animate.get() {
                        let hit = p.hit(event.position());
                        p.menu.borrow_mut().selected = hit;
                        p.refresh();
                    }
                }
            }
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_drag_data_get(move |_, context, data, info, _| {
            let mut guard = p.active_file_drag.borrow_mut();
            let Some(drag) = guard.as_mut() else {
                return;
            };
            drag.delivered = true;
            let uris = paths_to_file_uris(&drag.paths);
            match info {
                DND_TARGET_URI_LIST => {
                    let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
                    data.set_uris(&refs);
                }
                DND_TARGET_GNOME_COPIED => {
                    let payload = gnome_copied_files_payload(
                        &uris,
                        context.selected_action() == gdk::DragAction::MOVE,
                    );
                    data.set(&data.target(), 8, payload.as_bytes());
                }
                DND_TARGET_TEXT => {
                    let text = plain_text_paths_payload(&drag.paths);
                    data.set_text(&text);
                }
                _ => {
                    let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
                    data.set_uris(&refs);
                }
            }
        });
        let p = self.clone();
        self.area.connect_drag_failed(move |_, _, _| {
            if let Some(drag) = p.active_file_drag.borrow_mut().as_mut() {
                drag.failed = true;
            }
            glib::Propagation::Stop
        });
        let p = self.clone();
        self.area.connect_drag_end(move |_, context| {
            let Some(drag) = p.active_file_drag.borrow_mut().take() else {
                return;
            };
            let succeeded =
                !drag.failed && (drag.delivered || !context.selected_action().is_empty());
            if drag.hid_overlay && !p.windowed.get() {
                if succeeded {
                    p.request_close();
                    return;
                }
                p.drag_overlay_hidden.set(false);
                let win = p.current_window();
                win.input_shape_combine_region(None);
                if let Some(gdk_win) = win.window() {
                    let full = cairo::Region::create_rectangle(&cairo::RectangleInt::new(
                        0,
                        0,
                        win.allocated_width().max(1),
                        win.allocated_height().max(1),
                    ));
                    gdk_win.input_shape_combine_region(&full, 0, 0);
                }
                win.set_keyboard_mode(KeyboardMode::Exclusive);
                p.input.grab_focus();
                p.painted_bounds.set(None);
                p.refresh();
                return;
            }
            if p.windowed.get() {
                if succeeded {
                    let count = drag.paths.len();
                    let notice = if count == 1 {
                        format!("Dragged \"{}\"", drag.label)
                    } else {
                        format!("Dragged {count} items")
                    };
                    if p.menu.borrow().mode == Mode::Files {
                        p.pending_file_notice.replace(Some(notice));
                        p.filter();
                    } else {
                        p.show_notice(notice);
                    }
                } else {
                    p.refresh();
                }
                p.input.grab_focus();
            }
        });
        let p = self.clone();
        self.input.connect_changed(move |entry| {
            let text = entry.text();
            let programmatic = p.programmatic_input.replace(false);
            if p.progress_view_active()
                || p.file_prompt.borrow().is_some()
                || p.notification_prompt.borrow().is_some()
                || p.clipboard_prompt.borrow().is_some()
                || (p.input_prompt.borrow().is_none() && p.circle_view.borrow().is_some())
            {
                return;
            }
            if p.input_prompt.borrow().is_some() {
                let mut prompt = p.input_prompt.borrow_mut();
                if let Some(pr) = prompt.as_mut() {
                    if pr.text == text.as_str() {
                        return;
                    }
                    if pr.password {
                        wipe_string(&mut pr.text);
                    }
                    pr.text = text.into();
                    pr.error = None;
                    if let Some(cp) = pr.color.as_mut()
                        && let Some((r, g, b)) = config::parse_hex_rgb_u8(&pr.text)
                    {
                        let next = ring::explorer::ColorPickerState::from_rgb(r, g, b);
                        if next.s > 1e-4 {
                            cp.h = next.h;
                        }
                        cp.s = next.s;
                        cp.v = next.v;
                    }
                }
                drop(prompt);
                p.sync_input_snapshot();
                p.queue_dirty();
                return;
            }
            let was_typing = p.typing_in_search.replace(!programmatic && !text.is_empty());
            {
                let mut menu = p.menu.borrow_mut();
                if menu.mode == Mode::Home || menu.query == text.as_str() {
                    return;
                }
                if !programmatic && !text.is_empty() && !was_typing {
                    p.push_back(&menu.query);
                }
                menu.query = text.into();
            }
            p.filter();
        });
        let p = self.clone();
        self.input.connect_cursor_position_notify(move |_| {
            if p.input_prompt.borrow().is_some() {
                p.sync_input_snapshot();
                p.queue_dirty();
            } else if !p.menu.borrow().query.is_empty() {
                p.queue_dirty();
            }
        });
        let p = self.clone();
        self.input.connect_selection_bound_notify(move |_| {
            if p.input_prompt.borrow().is_some() {
                p.sync_input_snapshot();
                p.queue_dirty();
            } else if !p.menu.borrow().query.is_empty() {
                p.queue_dirty();
            }
        });
        let p = self.clone();
        self.input.connect_preedit_changed(move |_, text| {
            p.composing.set(!text.is_empty());
            p.refresh();
        });

        let weak_init = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(p) = weak_init.upgrade() else {
                return;
            };
            let weak_hist = Rc::downgrade(&p);
            let weak_run = Rc::downgrade(&p);
            let watcher = notifications::JanodiWatcher::connect(
                move |_| {
                    if let Some(p) = weak_hist.upgrade()
                        && p.menu.borrow().mode == Mode::Notifications
                        && p.notification_prompt.borrow().is_none()
                    {
                        p.schedule_notifications_reload();
                    }
                },
                move |running| {
                    if let Some(p) = weak_run.upgrade()
                        && p.janodi_running.replace(running) != running
                    {
                        let mode = p.menu.borrow().mode;
                        if mode == Mode::Home {
                            let targets = p.store.home_targets(&p.config.borrow(), running);
                            p.menu.borrow_mut().results(targets);
                            p.refresh();
                        } else if mode == Mode::Notifications {
                            if running {
                                p.provider_error.take();
                                p.reload_notifications();
                            } else {
                                p.notification_items.replace(None);
                                p.notification_selection.borrow_mut().clear();
                                p.notification_prompt.replace(None);
                                p.open_notification.replace(None);
                                p.circle_view.replace(None);
                                p.circle_level_key.replace(None);
                                p.provider_failed("JANODI is not running".to_owned());
                            }
                        }
                    }
                },
            );
            p.janodi_watcher.replace(watcher);
            if !(p.start.is_none()
                || matches!(p.start, Some(StartTarget::Builtin(Mode::Notifications))))
            {
                let weak_chk = Rc::downgrade(&p);
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(running) =
                        gio::spawn_blocking(notifications::is_janodi_running).await
                        && let Some(p) = weak_chk.upgrade()
                        && p.janodi_running.replace(running) != running
                        && p.menu.borrow().mode == Mode::Home
                    {
                        let targets = p.store.home_targets(&p.config.borrow(), running);
                        p.menu.borrow_mut().results(targets);
                        p.refresh();
                    }
                });
            }
        });
    }

    fn key(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        use gdk::ModifierType as Mod;
        if self.is_closing() || self.foreground_task_active.get() {
            return glib::Propagation::Stop;
        }
        self.hover_position.set(None);
        if let Some(field) = self.key_capture.get() {
            return self.handle_key_capture(field, event);
        }
        if self.progress_view_active() {
            let kb = self.keybinds.borrow().clone();
            if kb.back.matches(event) || event.keyval() == key::Escape {
                self.close_progress_view();
            }
            return glib::Propagation::Stop;
        }
        if !self.windowed.get()
            && !self.composing.get()
            && self.keybinds.borrow().float_window.matches(event)
        {
            self.enter_windowed_mode();
            return glib::Propagation::Stop;
        }
        if self.slider.borrow().is_some() {
            return self.key_in_slider(event);
        }
        if self.input_prompt.borrow().is_some() {
            return self.key_in_input_prompt(event);
        }
        if self.file_prompt.borrow().is_some() {
            return self.key_in_file_prompt(event);
        }
        if self.notification_prompt.borrow().is_some() {
            return self.key_in_notification_prompt(event);
        }
        if self.clipboard_prompt.borrow().is_some() {
            let cancel = |p: &Rc<Self>| p.finish_clipboard_prompt(false);
            return self.key_in_prompt_menu(event, cancel, cancel);
        }
        let pressed = event.keyval();
        let state = event.state();
        let kb = self.keybinds.borrow().clone();
        // Toggle or dismiss Help overlay (F1 anytime; '?' when not actively typing a query)
        let help_matched = kb.help.matches(event);
        let is_plain_question = pressed == key::question && !state.contains(Mod::CONTROL_MASK);
        if help_matched && (!is_plain_question || self.menu.borrow().query.is_empty()) {
            let next = !self.show_help.get();
            self.show_help.set(next);
            self.painted_bounds.set(None);
            self.queue_dirty();
            return glib::Propagation::Stop;
        }
        if self.show_help.get() {
            if kb.back.matches(event) || pressed == key::Escape {
                self.show_help.set(false);
                self.painted_bounds.set(None);
                self.queue_dirty();
                return glib::Propagation::Stop;
            }
            self.show_help.set(false);
            self.painted_bounds.set(None);
            self.queue_dirty();
            return glib::Propagation::Stop;
        }
        if self.circle_view.borrow().is_some() {
            return self.key_in_circle(event);
        }
        // Ctrl+BackSpace deletes the last word/path segment backward in search
        if pressed == key::BackSpace
            && state.contains(Mod::CONTROL_MASK)
            && !self.composing.get()
        {
            let cur = self.menu.borrow().query.clone();
            if !cur.is_empty() {
                let trimmed = cur.trim_end_matches(['/', ' ']);
                let next = match trimmed.rfind(['/', ' ']) {
                    Some(pos) => cur[..=pos].to_owned(),
                    None => String::new(),
                };
                self.set_input(&next);
                return glib::Propagation::Stop;
            }
        }
        let accept_completion = kb.accept_completion.matches(event);
        let undo_completion = kb.undo_completion.matches(event);
        let tab = matches!(pressed, key::Tab | key::ISO_Left_Tab);
        if self.composing.get() && (tab || accept_completion || undo_completion) {
            return glib::Propagation::Proceed;
        }
        let (mode, prev_query, completed) = {
            let mut menu = self.menu.borrow_mut();
            let prev_query = menu.query.clone();
            let completed = if self.file_search_pending(menu.mode) {
                None
            } else if accept_completion && self.can_suggest(&menu.query) {
                let index = menu.suggestion().map(|(index, _)| index);
                index.and_then(|index| menu.accept_completion(index))
            } else {
                None
            };
            if !event.is_modifier() {
                menu.end_completion();
            }
            (menu.mode, prev_query, completed)
        };
        if let Some(text) = completed {
            // Capture the pre-completion query for Esc/Back and refilter results to match the completed text.
            if text != prev_query {
                self.push_back(&prev_query);
            }
            self.set_input(&text);
            self.filter();
            if mode != Mode::Files {
                let mut menu = self.menu.borrow_mut();
                if !menu.visible().is_empty() && menu.selected.is_none() {
                    menu.selected = Some(0);
                }
                drop(menu);
                self.refresh();
            }
            return glib::Propagation::Stop;
        }
        let query = prev_query;
        if undo_completion && self.can_suggest(&query) {
            if mode == Mode::Files {
                if let Some(parent) = files::parent_query(&query) {
                    self.push_back(&query);
                    self.set_input(&parent);
                    return glib::Propagation::Stop;
                }
            } else if mode != Mode::Home && !self.file_search_pending(mode) {
                let restored = self.menu.borrow_mut().undo_completion();
                if let Some(text) = restored {
                    if self.back_stack.borrow().last().map(String::as_str) == Some(text.as_str()) {
                        self.back_stack.borrow_mut().pop();
                    }
                    self.set_input(&text);
                    self.typing_in_search.set(!text.is_empty());
                    self.filter();
                    return glib::Propagation::Stop;
                }
            }
        }
        if kb.number_shortcuts
            && !state.intersects(Mod::SUPER_MASK | Mod::META_MASK)
            && let Some(index) = number_key(event)
        {
            let ctrl = state.contains(Mod::CONTROL_MASK);
            let alt = state.contains(Mod::MOD1_MASK);
            let shift = state.contains(Mod::SHIFT_MASK);
            let plain_number = !shift || number_from_keyval(pressed).is_some();
            if mode == Mode::Files && alt && shift && !ctrl {
                if self.shows_favorites_with_menu(&self.menu.borrow()) {
                    self.open_favorite(index);
                }
                return glib::Propagation::Stop;
            }
            if ctrl
                || alt
                || (plain_number
                    && !self.composing.get()
                    && (mode == Mode::Home || !self.typing_in_search.get()))
            {
                if !self.file_search_pending(mode) {
                    let valid = {
                        let mut menu = self.menu.borrow_mut();
                        if index < menu.visible().len() {
                            menu.selected = Some(index);
                            menu.pressed = None;
                            true
                        } else {
                            false
                        }
                    };
                    if valid {
                        if ctrl {
                            self.activate(index, shift);
                        }
                        self.refresh();
                    }
                }
                return glib::Propagation::Stop;
            }
        }
        if kb.home.matches(event) {
            if mode == Mode::Home || self.standalone {
                if !self.windowed.get() {
                    self.request_close();
                }
            } else {
                self.enter(Mode::Home);
            }
        } else if kb.back.matches(event) {
            if mode == Mode::Home {
                if !self.windowed.get() {
                    self.request_close();
                }
            } else {
                self.step_back(mode, &query);
            }
        } else if kb.open_current_folder.matches(event) {
            if mode == Mode::Files {
                self.open_current_folder(&query);
            }
        } else if kb.secondary_activate.matches(event) {
            let i = self.menu.borrow().selected.unwrap_or(0);
            self.activate(i, true);
        } else if kb.activate.matches(event) {
            let i = self.menu.borrow().selected.unwrap_or(0);
            if self.pick_files && !self.file_selection.borrow().paths.is_empty() {
                self.finish_file_choice(&self.file_selection.borrow().paths);
            } else {
                self.activate(i, false);
            }
        } else if kb.page_previous.matches(event) {
            if !self.file_search_pending(mode) {
                self.menu.borrow_mut().turn_page(-1);
            }
        } else if kb.page_next.matches(event) {
            if !self.file_search_pending(mode) {
                self.menu.borrow_mut().turn_page(1);
            }
        } else if kb.previous.matches(event) {
            self.hovered_drive.set(None);
            self.hovered_favorite.set(None);
            self.menu.borrow_mut().step(-1);
        } else if kb.next.matches(event) {
            self.hovered_drive.set(None);
            self.hovered_favorite.set(None);
            self.menu.borrow_mut().step(1);
        } else if mode == Mode::Files && kb.file_copy_path.matches(event) {
            self.copy_current_folder_path(&query);
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_paste_path.matches(event) {
            self.handle_file_paste_path(query);
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_copy.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_stage(Some(FileMark::Copy));
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_cut.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_stage(Some(FileMark::Cut));
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_paste.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_paste(&query);
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_select.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_stage(None);
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_select_all.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_select_all(&query);
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_clear_selection.matches(event) {
            self.handle_file_clear_selection();
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_mark_delete.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_stage(Some(FileMark::Delete));
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_delete.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_delete(&query);
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_archive.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_archive(&query);
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Files && kb.file_new.matches(event) {
            if !self.file_search_pending(mode) {
                self.handle_file_new(&query);
            }
            return glib::Propagation::Stop;
        } else if mode == Mode::Notifications && kb.file_select_all.matches(event) {
            self.handle_notification_select_all();
            return glib::Propagation::Stop;
        } else if mode == Mode::Notifications && kb.file_clear_selection.matches(event) {
            self.handle_notification_clear_selection();
            return glib::Propagation::Stop;
        } else if mode == Mode::Notifications
            && (kb.file_mark_delete.matches(event) || kb.file_select.matches(event))
        {
            self.handle_notification_mark_delete();
            return glib::Propagation::Stop;
        } else if mode == Mode::Notifications && kb.file_delete.matches(event) {
            self.handle_notification_delete(&query);
            return glib::Propagation::Stop;
        } else if mode == Mode::Clipboard && self.handle_clipboard_shortcut(event, &kb) {
            return glib::Propagation::Stop;
        } else if (mode == Mode::Files || mode == Mode::Apps) && kb.rename.matches(event) {
            if mode == Mode::Files {
                if !self.file_search_pending(mode) {
                    self.handle_rename_file();
                }
            } else {
                self.handle_rename_app();
            }
            return glib::Propagation::Stop;
        } else if (mode == Mode::Files || mode == Mode::Apps) && kb.favorite.matches(event) {
            if mode == Mode::Files {
                if !self.file_search_pending(mode) {
                    self.handle_toggle_favorite_file();
                }
            } else {
                self.handle_toggle_favorite_app();
            }
            return glib::Propagation::Stop;
        } else if kb.clear_query.matches(event) {
            if !query.is_empty() {
                self.push_back(&query);
            }
            self.set_input("");
        } else if mode == Mode::Home {
            return glib::Propagation::Stop;
        } else {
            return glib::Propagation::Proceed;
        }
        self.refresh();
        glib::Propagation::Stop
    }

    fn key_in_circle(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        let kb = self.keybinds.borrow().clone();
        let pressed = event.keyval();
        let state = event.state();
        let reduced = !self.animate.get();

        if kb.home.matches(event) {
            if self.standalone && !self.windowed.get() {
                self.request_close();
                return glib::Propagation::Stop;
            }
            self.open_notification.replace(None);
            self.circle_view.replace(None);
            self.circle_level_key.replace(None);
            if !self.standalone {
                self.enter(Mode::Home);
            }
            return glib::Propagation::Stop;
        }
        if kb.back.matches(event) || pressed == key::Escape {
            if self.menu.borrow().mode == Mode::Notifications
                && self.open_notification.borrow_mut().take().is_some()
            {
                self.circle_view.replace(None);
                self.circle_level_key.replace(None);
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.filter();
                return glib::Propagation::Stop;
            }
            self.step_back(Mode::Custom, "");
            return glib::Propagation::Stop;
        }
        if kb.secondary_activate.matches(event) {
            let selected = self
                .circle_view
                .borrow()
                .as_ref()
                .and_then(|cv| cv.selected_button);
            if let Some(idx) = selected {
                self.activate_circle_button(idx, true);
            }
            return glib::Propagation::Stop;
        }
        if kb.activate.matches(event)
            || matches!(pressed, key::Return | key::KP_Enter | key::space)
        {
            let selected = self
                .circle_view
                .borrow()
                .as_ref()
                .and_then(|cv| cv.selected_button);
            if let Some(idx) = selected {
                self.activate_circle_button(idx, false);
            }
            return glib::Propagation::Stop;
        }
        if matches!(pressed, key::Tab | key::Right | key::KP_Right)
            && !state.contains(gdk::ModifierType::SHIFT_MASK)
        {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| cv.cycle_button(1, reduced));
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if pressed == key::ISO_Left_Tab
            || matches!(pressed, key::Left | key::KP_Left)
            || (pressed == key::Tab && state.contains(gdk::ModifierType::SHIFT_MASK))
        {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| cv.cycle_button(-1, reduced));
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if matches!(pressed, key::Up | key::KP_Up) {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| cv.scroll_by(-48.0, reduced));
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if matches!(pressed, key::Down | key::KP_Down) {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| cv.scroll_by(48.0, reduced));
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if kb.page_previous.matches(event) || matches!(pressed, key::Page_Up | key::KP_Page_Up) {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| {
                    let step = (cv.viewport_h * 0.82).max(80.0);
                    cv.scroll_by(-step, reduced)
                });
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if kb.page_next.matches(event) || matches!(pressed, key::Page_Down | key::KP_Page_Down) {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| {
                    let step = (cv.viewport_h * 0.82).max(80.0);
                    cv.scroll_by(step, reduced)
                });
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if matches!(pressed, key::Home | key::KP_Home) {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| cv.scroll_to(0.0, reduced));
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if matches!(pressed, key::End | key::KP_End) {
            let changed = self
                .circle_view
                .borrow_mut()
                .as_mut()
                .is_some_and(|cv| cv.scroll_to(cv.max_scroll, reduced));
            if changed {
                self.sync_circle_snapshot();
                self.redraw(!reduced);
            }
            return glib::Propagation::Stop;
        }
        if kb.number_shortcuts
            && !state.contains(gdk::ModifierType::CONTROL_MASK)
            && !state.contains(gdk::ModifierType::MOD1_MASK)
            && !state.contains(gdk::ModifierType::SUPER_MASK)
            && let Some(ch) = pressed.to_unicode()
            && let Some(digit) = ch.to_digit(10)
            && (1..=9).contains(&digit)
        {
            let idx = (digit - 1) as usize;
            let exists = self
                .circle_view
                .borrow()
                .as_ref()
                .is_some_and(|cv| idx < cv.buttons.len());
            if exists {
                self.activate_circle_button(idx, false);
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Stop
    }

    fn activate_circle_button(self: &Rc<Self>, idx: usize, secondary: bool) {
        if self.custom_loading.get() {
            return;
        }
        let target = self
            .circle_view
            .borrow()
            .as_ref()
            .and_then(|cv| cv.buttons.get(idx))
            .and_then(|btn| {
                btn.action(secondary)
                    .cloned()
                    .map(|act| (btn.label.clone(), act))
            });
        if let Some((label, action)) = target {
            self.dispatch_custom_action(&label, &action);
        } else {
            self.refresh();
        }
    }

    fn key_in_slider(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        use gdk::ModifierType as Mod;
        let pressed = event.keyval();
        let state = event.state();
        let kb = self.keybinds.borrow().clone();
        let shift = state.contains(Mod::SHIFT_MASK);
        let ctrl_or_alt = state.contains(Mod::CONTROL_MASK) || state.contains(Mod::MOD1_MASK);

        if kb.home.matches(event) {
            if self.standalone && !self.windowed.get() {
                self.request_close();
            } else {
                self.cancel_slider();
                if !self.standalone {
                    self.enter(Mode::Home);
                }
            }
            return glib::Propagation::Stop;
        }

        if kb.number_shortcuts
            && !state.intersects(Mod::SUPER_MASK | Mod::META_MASK)
            && ctrl_or_alt
            && let Some(index) = number_key(event)
        {
            match index {
                0 => self.save_slider(),
                1 => self.cancel_slider(),
                _ => {}
            }
            return glib::Propagation::Stop;
        }

        let selected_btn = self.slider.borrow().as_ref().and_then(|s| s.selected_button);
        if kb.back.matches(event)
            || pressed == key::Escape
            || ((kb.activate.matches(event) || matches!(pressed, key::Return | key::KP_Enter))
                && selected_btn == Some(1))
        {
            self.cancel_slider();
            return glib::Propagation::Stop;
        }
        if kb.activate.matches(event) || matches!(pressed, key::Return | key::KP_Enter) {
            self.save_slider();
            return glib::Propagation::Stop;
        }

        if matches!(
            pressed,
            key::Tab | key::ISO_Left_Tab | key::Up | key::Down | key::KP_Up | key::KP_Down
        ) {
            let reverse = matches!(pressed, key::ISO_Left_Tab | key::Up | key::KP_Up)
                || (pressed == key::Tab && shift);
            let next_btn = match (selected_btn, reverse) {
                (None, false) => Some(0),
                (Some(0), false) => Some(1),
                (Some(1), false) => None,
                (None, true) => Some(1),
                (Some(1), true) => Some(0),
                (Some(0), true) => None,
                _ => None,
            };
            if let Some(s) = self.slider.borrow_mut().as_mut() {
                s.selected_button = next_btn;
            }
            self.sync_slider_snapshot();
            let animate = self.animate.get();
            let mut motion = self.motion.borrow_mut();
            let moving = motion.select_input_button(next_btn) && animate;
            if !animate {
                motion.advance(10.0);
            }
            drop(motion);
            self.redraw(moving);
            return glib::Propagation::Stop;
        }

        let reduced = !self.animate.get();
        let update = {
            let mut slider = self.slider.borrow_mut();
            if let Some(s) = slider.as_mut() {
                let small = s.field.step_small();
                let large = s.field.step_large();
                let min_val = s.field.min();
                let max_val = s.field.max();
                let changed = match pressed {
                    key::Left | key::KP_Left => s.step_by(if shift { -large } else { -small }, reduced),
                    key::Right | key::KP_Right => s.step_by(if shift { large } else { small }, reduced),
                    key::Page_Down | key::KP_Page_Down => s.step_by(-large, reduced),
                    key::Page_Up | key::KP_Page_Up => s.step_by(large, reduced),
                    key::Home | key::KP_Home if s.value != min_val => {
                        s.set_stepped(min_val, reduced);
                        true
                    }
                    key::End | key::KP_End if s.value != max_val => {
                        s.set_stepped(max_val, reduced);
                        true
                    }
                    _ => false,
                };
                changed.then_some((s.field, s.value))
            } else {
                None
            }
        };
        if let Some((field, val)) = update {
            self.apply_slider_live(field, val);
            self.redraw(!reduced);
        }
        glib::Propagation::Stop
    }

    fn key_in_input_prompt(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        use gdk::ModifierType as Mod;
        let state = event.state();
        let kb = self.keybinds.borrow().clone();
        if self.composing.get() {
            return glib::Propagation::Proceed;
        }
        // In string input mode, Ctrl+1 / Alt+1 triggers Done (1) and Ctrl+2 / Alt+2
        // triggers Cancel (2), leaving plain digits 1 and 2 free to be typed directly.
        if kb.number_shortcuts
            && !state.intersects(Mod::SUPER_MASK | Mod::META_MASK)
            && (state.contains(Mod::CONTROL_MASK) || state.contains(Mod::MOD1_MASK))
            && let Some(index) = number_key(event)
        {
            match index {
                0 => {
                    self.submit_input_prompt();
                    return glib::Propagation::Stop;
                }
                1 => {
                    self.cancel_input_prompt();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        if kb.home.matches(event) {
            if self.standalone && !self.windowed.get() {
                self.request_close();
            } else {
                self.cancel_input_prompt();
                if !self.standalone {
                    self.enter(Mode::Home);
                }
            }
            return glib::Propagation::Stop;
        }
        if kb.back.matches(event) {
            self.cancel_input_prompt();
            return glib::Propagation::Stop;
        }
        if kb.activate.matches(event) {
            let selected_btn = self
                .input_prompt
                .borrow()
                .as_ref()
                .and_then(|pr| pr.selected_button);
            if selected_btn == Some(1) {
                self.cancel_input_prompt();
            } else {
                self.submit_input_prompt();
            }
            return glib::Propagation::Stop;
        }
        if kb.clear_query.matches(event) {
            self.set_input("");
            return glib::Propagation::Stop;
        }
        let pressed = event.keyval();
        if matches!(pressed, key::Tab | key::ISO_Left_Tab) || kb.next.matches(event) || kb.previous.matches(event) {
            let reverse = pressed == key::ISO_Left_Tab
                || state.contains(Mod::SHIFT_MASK)
                || (kb.previous.matches(event) && !kb.next.matches(event));
            let next_btn = {
                let mut prompt = self.input_prompt.borrow_mut();
                let Some(pr) = prompt.as_mut() else {
                    return glib::Propagation::Stop;
                };
                pr.selected_button = match (pr.selected_button, reverse) {
                    (None, false) => Some(0),
                    (Some(0), false) => Some(1),
                    (Some(1), false) => None,
                    (None, true) => Some(1),
                    (Some(1), true) => Some(0),
                    (Some(0), true) => None,
                    _ => None,
                };
                pr.selected_button
            };
            self.sync_input_snapshot();
            let moving = self.motion.borrow_mut().select_input_button(next_btn);
            let animate = self.animate.get();
            if !animate {
                self.motion.borrow_mut().advance(10.0);
            }
            self.redraw(moving && animate);
            return glib::Propagation::Stop;
        }
        if !event.is_modifier() {
            let cleared = {
                let mut prompt = self.input_prompt.borrow_mut();
                if let Some(pr) = prompt.as_mut()
                    && pr.selected_button.is_some()
                {
                    pr.selected_button = None;
                    true
                } else {
                    false
                }
            };
            if cleared {
                let _ = self.motion.borrow_mut().select_input_button(None);
            }
        }
        glib::Propagation::Proceed
    }

    fn discard_input_prompt(&self) {
        // Release the RefCell borrow before changing the GTK entry. Its changed
        // signal can synchronously read the prompt again.
        let Some(prev) = self.input_prompt.borrow_mut().take() else {
            return;
        };
        let (_, callback, was_password) = prev.finish_and_clear_sensitive();
        if was_password {
            self.clear_sensitive_entry();
        }
        if let InputCallback::BluetoothPin { reply } = callback {
            let _ = reply.send(None);
        }
    }

    fn open_input_prompt(
        self: &Rc<Self>,
        cfg: config::InputPromptConfig,
        callback: InputCallback,
    ) {
        self.discard_input_prompt();
        let saved_query = {
            let mut menu = self.menu.borrow_mut();
            menu.selected = None;
            menu.pressed = None;
            menu.query.clone()
        };
        let fallback_title = self.menu.borrow().title().to_owned();
        let title = cfg
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(fallback_title);
        let default_text = cfg.default.unwrap_or_default();
        let placeholder = cfg.placeholder.unwrap_or_default();
        self.last_slider_state.replace(None);
        self.hover_position.set(None);
        self.thumb_grab.set(None);
        self.color_drag.set(None);
        if let Some(a) = self.input.accessible() {
            a.set_name(&title);
        }
        self.set_input_password_mode(cfg.password);
        self.input_prompt.replace(Some(ActiveInputPrompt {
            title,
            placeholder,
            text: default_text.clone(),
            error: None,
            password: cfg.password,
            reveal_password: false,
            allow_empty: cfg.allow_empty,
            selected_button: None,
            pressed_button: None,
            saved_query,
            color: None,
            callback,
        }));
        self.set_input(&default_text);
        self.refresh();
    }

    fn open_color_picker(self: &Rc<Self>, field: ColorField) {
        let current_hex = field.get(&self.config.borrow().colors).to_owned();
        let (r, g, b) = config::parse_hex_rgb_u8(&current_hex).unwrap_or((128, 128, 128));
        let normalized = config::format_hex_rgb(r, g, b);
        self.open_input_prompt(
            config::InputPromptConfig {
                title: Some(field.label().to_owned()),
                default: Some(normalized),
                ..Default::default()
            },
            InputCallback::SettingsColorHex(field),
        );
        if let Some(pr) = self.input_prompt.borrow_mut().as_mut() {
            pr.color = Some(ring::explorer::ColorPickerState::from_rgb(r, g, b));
        }
        self.sync_input_snapshot();
        self.refresh();
    }

    fn set_color_sv(&self, s: f64, v: f64) {
        let hex = {
            let mut guard = self.input_prompt.borrow_mut();
            let Some(pr) = guard.as_mut() else {
                return;
            };
            let Some(cp) = pr.color.as_mut() else {
                return;
            };
            cp.s = s.clamp(0.0, 1.0);
            cp.v = v.clamp(0.0, 1.0);
            let (r, g, b) = cp.to_rgb();
            let hex = config::format_hex_rgb(r, g, b);
            pr.text = hex.clone();
            pr.error = None;
            hex
        };
        self.set_input(&hex);
        self.sync_input_snapshot();
        self.queue_dirty();
    }

    fn set_color_hue(&self, h: f64) {
        let hex = {
            let mut guard = self.input_prompt.borrow_mut();
            let Some(pr) = guard.as_mut() else {
                return;
            };
            let Some(cp) = pr.color.as_mut() else {
                return;
            };
            cp.h = h.rem_euclid(360.0);
            let (r, g, b) = cp.to_rgb();
            let hex = config::format_hex_rgb(r, g, b);
            pr.text = hex.clone();
            pr.error = None;
            hex
        };
        self.set_input(&hex);
        self.sync_input_snapshot();
        self.queue_dirty();
    }

    fn cancel_input_prompt(self: &Rc<Self>) {
        self.color_drag.set(None);
        self.sync_input_snapshot();
        let Some(active) = self.input_prompt.borrow_mut().take() else {
            return;
        };
        let (saved_query, callback, was_password) = active.finish_and_clear_sensitive();
        if let Some(a) = self.input.accessible() {
            a.set_name("Search ReCircles");
        }
        if was_password {
            self.clear_sensitive_entry();
        }
        self.menu.borrow_mut().query = saved_query.clone();
        self.set_input(&saved_query);
        match callback {
            InputCallback::BluetoothPin { reply } => {
                let _ = reply.send(None);
                self.refresh();
            }
            InputCallback::CustomAction {
                pop_on_exit: true, ..
            } => {
                self.step_back(Mode::Custom, "");
                self.refresh();
            }
            InputCallback::CreateArchive { .. }
            | InputCallback::CreateArchivePassword { .. }
            | InputCallback::ExtractArchivePassword { .. }
            | InputCallback::OpenArchivePassword { .. }
            | InputCallback::ExtractMembersPassword { .. } => {
                self.restore_files_query(&saved_query);
            }
            _ => {
                self.refresh();
            }
        }
    }

    fn submit_input_prompt(self: &Rc<Self>) {
        let check = {
            let mut guard = self.input_prompt.borrow_mut();
            let Some(pr) = guard.as_mut() else {
                return;
            };
            let value = if pr.password {
                pr.text.clone()
            } else {
                pr.text.trim().to_owned()
            };
            if !pr.allow_empty && value.is_empty() {
                pr.error = Some("Enter a value to continue".into());
                Err(())
            } else if let InputCallback::SettingsColorHex(field) = pr.callback
                && let Err(err) = config::parse_hex_color(&value, field.label())
            {
                pr.error = Some(err);
                Err(())
            } else if let InputCallback::SettingsKeybind(field) = pr.callback {
                let trimmed = value.trim();
                let mut next = self.config.borrow().clone();
                let list = &mut field.get_mut(&mut next.keybinds).0;
                if list
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(trimmed))
                {
                    pr.error = Some(format!(
                        "{trimmed} is already bound to {}",
                        field.label()
                    ));
                    Err(())
                } else {
                    list.push(trimmed.to_owned());
                    match next.keybinds.compile() {
                        Ok(_) => {
                            pr.error = None;
                            Ok(Some(value))
                        }
                        Err(err) => {
                            pr.error = Some(err);
                            Err(())
                        }
                    }
                }
            } else if let InputCallback::RenameFile { ref path } = pr.callback {
                match file_ops::validate_rename_name(path, &value) {
                    Ok(_) => {
                        pr.error = None;
                        Ok(Some(value))
                    }
                    Err(err) => {
                        pr.error = Some(err);
                        Err(())
                    }
                }
            } else if let InputCallback::CreateFileEntry { ref dir } = pr.callback {
                match file_ops::validate_new_entry_name(dir, &value) {
                    Ok(_) => {
                        pr.error = None;
                        Ok(Some(value))
                    }
                    Err(err) => {
                        pr.error = Some(err);
                        Err(())
                    }
                }
            } else if let InputCallback::CreateArchive {
                format,
                ref mut sources,
                ref dest_dir,
                encrypted,
            } = pr.callback
            {
                match archive::validate_archive_name(dest_dir, &value, format) {
                    Ok(dest_path) if encrypted => {
                        let taken_sources = std::mem::take(sources);
                        pr.transition_to_archive_password(format, taken_sources, dest_path);
                        Ok(None)
                    }
                    Ok(_) => {
                        pr.error = None;
                        Ok(Some(value))
                    }
                    Err(err) => {
                        pr.error = Some(err);
                        Err(())
                    }
                }
            } else if let InputCallback::ExtractArchivePassword {
                format,
                ref archive_path,
                ..
            }
            | InputCallback::OpenArchivePassword {
                format,
                ref archive_path,
                ..
            }
            | InputCallback::ExtractMembersPassword {
                format,
                ref archive_path,
                ..
            } = pr.callback
            {
                match archive::verify_extract_password(format, archive_path, &value) {
                    Ok(()) => {
                        pr.error = None;
                        Ok(Some(value))
                    }
                    Err(err) => {
                        pr.error = Some(err);
                        Err(())
                    }
                }
            } else if matches!(pr.callback, InputCallback::RenameApp { .. })
                && value.contains(['\n', '\r', '\0'])
            {
                pr.error = Some("App name cannot contain line breaks.".into());
                Err(())
            } else if matches!(pr.callback, InputCallback::WifiHiddenSsid) {
                pr.transition_to_hidden_password(value);
                Ok(None)
            } else {
                pr.error = None;
                Ok(Some(value))
            }
        };
        let mut value = match check {
            Err(()) => {
                self.sync_input_snapshot();
                self.queue_dirty();
                return;
            }
            Ok(None) => {
                if let Some(a) = self.input.accessible()
                    && let Some(pr) = self.input_prompt.borrow().as_ref()
                {
                    a.set_name(&pr.title);
                }
                self.set_input_password_mode(true);
                self.set_input("");
                self.sync_input_snapshot();
                self.refresh();
                return;
            }
            Ok(Some(val)) => val,
        };

        self.color_drag.set(None);
        self.sync_input_snapshot();
        let Some(active) = self.input_prompt.borrow_mut().take() else {
            wipe_string(&mut value);
            return;
        };
        let (saved_query, callback, was_password) = active.finish_and_clear_sensitive();
        if let Some(a) = self.input.accessible() {
            a.set_name("Search ReCircles");
        }
        if was_password {
            self.clear_sensitive_entry();
        }
        self.menu.borrow_mut().query = saved_query.clone();
        self.set_input(&saved_query);

        match callback {
            InputCallback::BluetoothAlias => {
                self.refresh();
                let notice = format!("Adapter renamed to {value}");
                self.run_bt_task(
                    "Updating adapter name…".into(),
                    notice,
                    false,
                    false,
                    move || bluetooth::set_alias(&value),
                );
            }
            InputCallback::BluetoothPin { reply } => {
                let _ = reply.send(Some(value));
                self.refresh();
            }
            InputCallback::WifiPassword { ssid, saved_uuid } => {
                let notice = format!("Connected to {ssid}");
                self.run_wifi_task(
                    format!("Connecting to {ssid}…"),
                    notice,
                    WifiTaskOptions::default(),
                    move || {
                        let mut password = value;
                        let result =
                            wifi::connect_with_password(&ssid, saved_uuid.as_deref(), &password);
                        wipe_string(&mut password);
                        result
                    },
                );
            }
            InputCallback::WifiHiddenPassword { ssid } => {
                let notice = format!("Connected to {ssid}");
                let mut pw = (!value.is_empty()).then_some(value);
                self.run_wifi_task(
                    format!("Connecting to {ssid}…"),
                    notice,
                    WifiTaskOptions {
                        pop_to_root_on_success: true,
                        ..Default::default()
                    },
                    move || {
                        let result = wifi::connect_hidden(&ssid, pw.as_deref());
                        if let Some(secret) = pw.as_mut() {
                            wipe_string(secret);
                        }
                        result
                    },
                );
            }
            InputCallback::CustomAction {
                command,
                submenu,
                reload,
                loading_animation,
                pop_on_exit,
            } => {
                if pop_on_exit && submenu.is_none() {
                    let mut guard = self.custom_menu.borrow_mut();
                    if let Some(cm) = guard.as_mut() {
                        cm.pop_submenu();
                    }
                }
                self.refresh();
                self.execute_custom_action(
                    command,
                    submenu,
                    reload,
                    loading_animation,
                    Some(value),
                );
            }
            InputCallback::SettingsColorHex(field) => {
                if let Err(err) = config::parse_hex_color(&value, field.label()) {
                    self.show_notice(err);
                    return;
                }
                let normalized = if value.starts_with('#') {
                    value.to_ascii_lowercase()
                } else {
                    format!("#{}", value.to_ascii_lowercase())
                };
                self.mutate_settings_config(
                    |cfg| {
                        field.set(&mut cfg.colors, normalized.clone());
                        cfg.colors.theme = None;
                    },
                    format!("{} set to {normalized}", field.label()),
                );
            }
            InputCallback::SettingsKeybind(field) => {
                self.add_keybind_spec(field, value);
            }
            InputCallback::SettingsMainMenuLabel(index) => {
                let label = (!value.is_empty()).then_some(value);
                let msg = match &label {
                    Some(text) => format!("Label set to {text}"),
                    None => "Label reset to default".into(),
                };
                self.mutate_settings_config(
                    |cfg| {
                        if let Some(entry) = cfg.main_menu.get_mut(index) {
                            entry.label = label.clone();
                        }
                    },
                    msg,
                );
            }
            InputCallback::SettingsMainMenuIcon(index) => {
                let icon = (!value.is_empty()).then_some(value);
                let msg = match &icon {
                    Some(text) => format!("Icon set to {text}"),
                    None => "Icon reset to default".into(),
                };
                self.mutate_settings_config(
                    |cfg| {
                        if let Some(entry) = cfg.main_menu.get_mut(index) {
                            entry.icon = icon.clone();
                        }
                    },
                    msg,
                );
            }
            InputCallback::RenameFile { path } => match file_ops::rename_path(&path, &value) {
                Ok(Some(new_path)) => {
                    self.file_selection
                        .borrow_mut()
                        .replace_path(&path, new_path.clone());
                    let mut next = self.config.borrow().clone();
                    if next.files.replace_favorite_path(&path, &new_path) {
                        let store = self.store.clone();
                        self.run_foreground_task(
                            "Saving favorites…",
                            move || {
                                store.save_config(&next)?;
                                Ok(next)
                            },
                            move |p, result| {
                                let notice = match result {
                                    Ok(next) => {
                                        p.config.replace(next);
                                        format!("Renamed to {value}")
                                    }
                                    Err(err) => format!(
                                        "Renamed to {value}, but could not update favorites: {err}"
                                    ),
                                };
                                p.pending_file_notice.replace(Some(notice));
                                p.filter();
                            },
                        );
                        return;
                    }
                    self.pending_file_notice
                        .replace(Some(format!("Renamed to {value}")));
                    self.filter();
                }
                Ok(None) => {
                    self.refresh();
                }
                Err(err) => {
                    self.refresh();
                    self.error(err);
                }
            },
            InputCallback::CreateFileEntry { dir } => {
                if value.contains('.') {
                    self.open_file_prompt(ActiveFilePrompt::CreateEntryKind {
                        dir,
                        name: value,
                        saved_query,
                    });
                } else {
                    match file_ops::create_dir_entry(&dir, &value) {
                        Ok(_) => {
                            self.pending_file_notice
                                .replace(Some(format!("Created folder {value}")));
                            self.filter();
                        }
                        Err(err) => {
                            self.refresh();
                            self.error(err);
                        }
                    }
                }
            }
            InputCallback::CreateArchive {
                format,
                sources,
                dest_dir,
                ..
            } => match archive::validate_archive_name(&dest_dir, &value, format) {
                Ok(dest_path) => {
                    self.start_file_archive(format, sources, dest_path, None, saved_query);
                }
                Err(err) => {
                    self.pending_file_notice.replace(Some(err));
                    self.restore_files_query(&saved_query);
                }
            },
            InputCallback::CreateArchivePassword {
                format,
                sources,
                dest_path,
            } => {
                self.start_file_archive(format, sources, dest_path, Some(&value), saved_query);
                wipe_string(&mut value);
            }
            InputCallback::ExtractArchivePassword {
                format,
                archive_path,
                dest_dir,
                target,
            } => {
                self.start_file_extract(
                    format,
                    archive_path,
                    dest_dir,
                    target,
                    Some(&value),
                    saved_query,
                );
                wipe_string(&mut value);
            }
            InputCallback::OpenArchivePassword {
                format,
                archive_path,
                dest_dir,
                folder_stem,
                encrypted,
            } => {
                let pw = Zeroizing::new(std::mem::take(&mut value));
                self.open_archive_view(
                    format,
                    archive_path,
                    dest_dir,
                    folder_stem,
                    encrypted,
                    Some(pw),
                    saved_query,
                );
            }
            InputCallback::ExtractMembersPassword {
                format,
                archive_path,
                dest_dir,
                members,
                cut,
            } => {
                self.start_file_extract_members(
                    format,
                    archive_path,
                    dest_dir,
                    members,
                    cut,
                    Some(&value),
                    saved_query,
                );
                wipe_string(&mut value);
            }
            InputCallback::RenameApp {
                id,
                original_name,
                mode,
            } => match mode {
                config::AppRenameMode::Alias => {
                    let alias = (!value.is_empty() && value != original_name).then_some(value);
                    let notice = match &alias {
                        Some(name) => format!("Renamed app to {name}"),
                        None => format!("Reset app name to {original_name}"),
                    };
                    let mut next = self.config.borrow().clone();
                    if let Some(name) = alias {
                        next.apps.aliases.insert(id, name);
                    } else {
                        next.apps.aliases.remove(&id);
                    }
                    self.save_settings_config(next, notice, |_| {});
                }
                config::AppRenameMode::DesktopOverride => {
                    let store = self.store.clone();
                    let mut next = self.config.borrow().clone();
                    self.run_foreground_task(
                        "Renaming application…",
                        move || {
                            apps::rename_desktop_override(&id, &value)?;
                            let reloaded = apps::list()?;
                            // Clear an alias that would hide the desktop override.
                            let saved = if next.apps.aliases.remove(&id).is_some() {
                                SavedConfig::write(&store, next).ok()
                            } else {
                                None
                            };
                            Ok((reloaded, saved, format!("Renamed app to {value}")))
                        },
                        |p, result| match result {
                            Ok((reloaded, saved, notice)) => {
                                if let Some(saved) = saved {
                                    p.apply_saved_config(saved);
                                }
                                p.apps.replace(Some(reloaded));
                                p.filter();
                                p.show_notice(notice);
                            }
                            Err(err) => {
                                p.refresh();
                                p.error(err);
                            }
                        },
                    );
                }
            },
            InputCallback::WifiHiddenSsid => unreachable!(),
        }
    }

    fn execute_custom_action(
        self: &Rc<Self>,
        command: Option<String>,
        submenu: Option<String>,
        reload: bool,
        loading_animation: Option<bool>,
        input_value: Option<String>,
    ) {
        let pre_cmd = command.map(|cmd| config::expand_command_input(&cmd, input_value.as_deref()));
        if let Some(sub) = submenu {
            self.open_custom_submenu(sub, pre_cmd, loading_animation, input_value);
            return;
        }
        if reload {
            self.reload_custom_menu(pre_cmd, loading_animation, input_value);
            return;
        }
        if let Some(cmd) = pre_cmd {
            if self.windowed.get() {
                if let Err(message) = config::run_command_with_input(&cmd, input_value.as_deref()) {
                    self.error(message);
                }
                return;
            }
            if self.has_active_island_morph_session() {
                self.release_overlay_input_grab();
                if let Some(display) = gdk::Display::default() {
                    display.sync();
                }
                match config::run_command_with_input(&cmd, input_value.as_deref()) {
                    Ok(()) => self.request_close(),
                    Err(message) => {
                        self.restore_overlay_input_grab();
                        self.error(message);
                    }
                }
                return;
            }
            let win = self.current_window();
            win.hide();
            if let Some(display) = gdk::Display::default() {
                display.sync();
            }
            match config::run_command_with_input(&cmd, input_value.as_deref()) {
                Ok(()) => gtk::main_quit(),
                Err(message) => {
                    self.error(message);
                    win.show();
                    self.input.grab_focus();
                }
            }
        }
    }

    fn step_back(self: &Rc<Self>, mode: Mode, query: &str) {
        if mode == Mode::Files && self.archive_view.borrow().is_some() {
            if !query.is_empty() {
                self.set_input("");
                return;
            }
            let stepped_up = {
                let mut guard = self.archive_view.borrow_mut();
                guard.as_mut().is_some_and(ActiveArchiveView::step_up_subdir)
            };
            if stepped_up {
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.motion.borrow_mut().kick_nav(-1.0, self.animate.get());
                self.filter();
                return;
            }
            if let Some(view) = self.archive_view.borrow_mut().take() {
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.motion.borrow_mut().kick_nav(-1.0, self.animate.get());
                self.restore_files_query(&view.saved_query);
                return;
            }
        }
        if mode != Mode::Files
            && !self.file_search_pending(mode)
            && let Some(text) = self.menu.borrow_mut().undo_completion()
        {
            if self.back_stack.borrow().last().map(String::as_str) == Some(text.as_str()) {
                self.back_stack.borrow_mut().pop();
            }
            self.set_input(&text);
            self.typing_in_search.set(!text.is_empty());
            return;
        }
        let prev = self.back_stack.borrow_mut().pop();
        if let Some(prev) = prev {
            if prev != query {
                self.motion.borrow_mut().kick_nav(-1.0, self.animate.get());
                self.set_input(&prev);
            }
            return;
        }
        if mode == Mode::Wifi {
            let popped = {
                let mut stack = self.wifi_stack.borrow_mut();
                if stack.len() > 1 {
                    stack.pop();
                    true
                } else {
                    false
                }
            };
            if popped {
                self.op_gen.set(self.op_gen.get().wrapping_add(1));
                self.network_loading.set(false);
                self.busy_message.replace(None);
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.back_stack.borrow_mut().clear();
                self.menu.borrow_mut().query.clear();
                self.set_input("");
                self.filter();
                return;
            }
        }
        if mode == Mode::Bluetooth {
            let popped = {
                let mut stack = self.bt_stack.borrow_mut();
                if stack.len() > 1 {
                    stack.pop();
                    true
                } else {
                    false
                }
            };
            if popped {
                self.op_gen.set(self.op_gen.get().wrapping_add(1));
                self.network_loading.set(false);
                self.busy_message.replace(None);
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.back_stack.borrow_mut().clear();
                self.menu.borrow_mut().query.clear();
                self.set_input("");
                self.filter();
                return;
            }
        }
        if mode == Mode::Settings {
            self.key_capture.set(None);
            if self.pop_settings_view() {
                return;
            }
        }
        if mode == Mode::Custom {
            let popped_title = {
                let mut active = self.custom_menu.borrow_mut();
                active.as_mut().and_then(|menu| {
                    menu.pop_submenu()
                        .then(|| menu.current_title().to_owned())
                })
            };
            if let Some(title) = popped_title {
                self.custom_request_id
                    .set(self.custom_request_id.get().wrapping_add(1));
                self.custom_loading.set(false);
                self.custom_loading_spin.set(false);
                self.provider_error.take();
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.back_stack.borrow_mut().clear();
                {
                    let mut menu = self.menu.borrow_mut();
                    menu.title = title;
                    menu.query.clear();
                }
                self.set_input("");
                self.filter();
                return;
            }
        }
        if self.standalone {
            if !self.windowed.get() {
                self.request_close();
            }
        } else {
            self.enter(Mode::Home);
        }
    }

    fn enter_custom(self: &Rc<Self>, name: &str) {
        match self.store.load_menu(name) {
            Ok(config) => self.enter_custom_loaded(name.to_owned(), config),
            Err(err) => self.error(err),
        }
    }

    fn apply_custom_menu(self: &Rc<Self>, name: String, config: config::MenuConfig) {
        let active = ActiveCustomMenu::new(name, config);
        let title = active.current_title().to_owned();
        let layout = active.current_layout();
        self.custom_request_id
            .set(self.custom_request_id.get().wrapping_add(1));
        self.custom_loading.set(false);
        self.custom_loading_spin.set(false);
        self.network_loading.set(false);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.provider_error.take();
        self.custom_menu.replace(Some(active));
        {
            let mut menu =
                Menu::home_with(Vec::new(), self.config.borrow().appearance.overflow_layout);
            self.sync_menu_windowed(&mut menu);
            *self.menu.borrow_mut() = menu;
        }
        self.motion.borrow_mut().kick_nav(1.0, self.animate.get());
        self.back_stack.borrow_mut().clear();
        self.set_input("");
        {
            let mut menu = self.menu.borrow_mut();
            menu.mode = Mode::Custom;
            menu.layout = layout;
            menu.title = title;
        }
    }

    fn enter_custom_loaded(self: &Rc<Self>, name: String, config: config::MenuConfig) {
        let on_open = config.on_open.clone();
        let spin = config.loading_animation;
        if !spin
            && !self.standalone
            && let Some(cmd) = on_open
        {
            // Keep the previous screen visible until `on_open` finishes.
            self.run_custom_refresh(name, vec![cmd], None, false, CustomRefreshTarget::Enter);
            return;
        }
        self.apply_custom_menu(name.clone(), config);
        if let Some(cmd) = on_open {
            self.custom_loading.set(true);
            self.custom_loading_spin.set(spin);
            if !spin {
                self.filter();
            }
            self.run_custom_refresh(name, vec![cmd], None, spin, CustomRefreshTarget::Current);
        } else {
            self.filter();
        }
    }

    fn open_custom_submenu(
        self: &Rc<Self>,
        key: String,
        pre_command: Option<String>,
        action_spin: Option<bool>,
        input_value: Option<String>,
    ) {
        let peek = {
            let guard = self.custom_menu.borrow();
            let Some(active) = guard.as_ref() else {
                return;
            };
            active.submenu_refresh_info(&key).map(|(on_open, sub_spin)| {
                (
                    active.name.clone(),
                    on_open,
                    action_spin.unwrap_or(sub_spin),
                )
            })
        };
        let (name, on_open, spin) = match peek {
            Ok(data) => data,
            Err(err) => {
                self.error(err);
                return;
            }
        };
        let mut commands = Vec::new();
        if let Some(cmd) = pre_command {
            commands.push(cmd);
        }
        if let Some(cmd) = on_open {
            commands.push(cmd);
        }
        if !commands.is_empty() && !spin {
            // Keep the parent screen visible until the refresh commands finish.
            self.run_custom_refresh(
                name,
                commands,
                input_value,
                false,
                CustomRefreshTarget::Submenu(key),
            );
            return;
        }
        let next_title = {
            let mut guard = self.custom_menu.borrow_mut();
            let Some(active) = guard.as_mut() else {
                return;
            };
            match active.push_submenu(key) {
                Ok(()) => active.current_title().to_owned(),
                Err(err) => {
                    drop(guard);
                    self.error(err);
                    return;
                }
            }
        };
        self.custom_request_id
            .set(self.custom_request_id.get().wrapping_add(1));
        self.custom_loading.set(false);
        self.custom_loading_spin.set(false);
        self.provider_error.take();
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        {
            let mut menu = self.menu.borrow_mut();
            menu.title = next_title;
            menu.query.clear();
        }
        self.set_input("");
        if !commands.is_empty() {
            self.run_custom_refresh(
                name,
                commands,
                input_value,
                spin,
                CustomRefreshTarget::Current,
            );
        } else {
            self.filter();
        }
    }

    fn open_inline_custom_list(self: &Rc<Self>, sub: config::SubmenuConfig) {
        let next_title = {
            let mut guard = self.custom_menu.borrow_mut();
            let Some(active) = guard.as_mut() else {
                return;
            };
            active.push_inline_list(sub);
            active.current_title().to_owned()
        };
        self.custom_request_id
            .set(self.custom_request_id.get().wrapping_add(1));
        self.custom_loading.set(false);
        self.custom_loading_spin.set(false);
        self.provider_error.take();
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        {
            let mut menu = self.menu.borrow_mut();
            menu.title = next_title;
            menu.query.clear();
        }
        self.set_input("");
        self.filter();
    }

    fn open_inline_custom_circle(self: &Rc<Self>, sub: config::SubmenuConfig) {
        let next_title = {
            let mut guard = self.custom_menu.borrow_mut();
            let Some(active) = guard.as_mut() else {
                return;
            };
            active.push_inline_circle(sub);
            active.current_title().to_owned()
        };
        self.custom_request_id
            .set(self.custom_request_id.get().wrapping_add(1));
        self.custom_loading.set(false);
        self.custom_loading_spin.set(false);
        self.provider_error.take();
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        {
            let mut menu = self.menu.borrow_mut();
            menu.title = next_title;
            menu.query.clear();
        }
        self.set_input("");
        self.filter();
    }

    fn dispatch_custom_action(self: &Rc<Self>, label: &str, action: &config::Action) {
        if let Some(prompt_cfg) = action.input_prompt(label) {
            self.open_input_prompt(
                prompt_cfg,
                InputCallback::CustomAction {
                    command: action.as_command().map(str::to_owned),
                    submenu: action.as_submenu().map(str::to_owned),
                    reload: action.reloads(),
                    loading_animation: action.loading_animation(),
                    pop_on_exit: false,
                },
            );
            return;
        }
        if let Some(inline_sub) = action.inline_list_submenu(label) {
            self.open_inline_custom_list(inline_sub);
            return;
        }
        if let Some(inline_circle) = action.inline_circle_submenu(label) {
            self.open_inline_custom_circle(inline_circle);
            return;
        }
        self.execute_custom_action(
            action.as_command().map(str::to_owned),
            action.as_submenu().map(str::to_owned),
            action.reloads(),
            action.loading_animation(),
            Some(label.to_owned()),
        );
    }

    fn reload_custom_menu(
        self: &Rc<Self>,
        pre_command: Option<String>,
        action_spin: Option<bool>,
        input_value: Option<String>,
    ) {
        let current = {
            let guard = self.custom_menu.borrow();
            let Some(active) = guard.as_ref() else {
                return;
            };
            (
                active.name.clone(),
                active.current_on_open().map(str::to_owned),
                action_spin.unwrap_or_else(|| active.current_loading_animation()),
            )
        };
        let (name, on_open, spin) = current;
        if spin {
            self.hover_position.set(None);
            self.scroll.borrow_mut().reset();
            self.back_stack.borrow_mut().clear();
            self.menu.borrow_mut().query.clear();
            self.set_input("");
        }
        let mut commands = Vec::new();
        if let Some(cmd) = pre_command {
            commands.push(cmd);
        }
        if let Some(cmd) = on_open {
            commands.push(cmd);
        }
        self.run_custom_refresh(
            name,
            commands,
            input_value,
            spin,
            CustomRefreshTarget::Current,
        );
    }

    fn run_custom_refresh(
        self: &Rc<Self>,
        name: String,
        commands: Vec<String>,
        input_value: Option<String>,
        spin: bool,
        target: CustomRefreshTarget,
    ) {
        let req_id = self.custom_request_id.get().wrapping_add(1);
        self.custom_request_id.set(req_id);
        self.custom_loading.set(true);
        self.custom_loading_spin.set(spin);
        self.provider_error.take();
        if spin {
            self.filter();
        }
        let store = self.store.clone();
        let p = self.clone();
        let load_name = name.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                for cmd in commands {
                    config::run_command_wait_with_input(&cmd, input_value.as_deref())?;
                }
                store.load_menu(&load_name)
            })
            .await
            .expect("custom menu worker");
            if p.custom_request_id.get() != req_id
                || (!matches!(target, CustomRefreshTarget::Enter)
                    && p.menu.borrow().mode != Mode::Custom)
            {
                return;
            }
            p.custom_loading.set(false);
            p.custom_loading_spin.set(false);
            match result {
                Ok(reloaded) => match target {
                    CustomRefreshTarget::Enter => {
                        p.apply_custom_menu(name, reloaded);
                        p.filter();
                    }
                    CustomRefreshTarget::Submenu(key) => {
                        let next_title = {
                            let mut guard = p.custom_menu.borrow_mut();
                            let Some(active) = guard.as_mut() else {
                                return;
                            };
                            active.config = reloaded;
                            match active.push_submenu(key) {
                                Ok(()) => active.current_title().to_owned(),
                                Err(err) => {
                                    drop(guard);
                                    p.error(err);
                                    return;
                                }
                            }
                        };
                        p.hover_position.set(None);
                        p.scroll.borrow_mut().reset();
                        p.back_stack.borrow_mut().clear();
                        {
                            let mut menu = p.menu.borrow_mut();
                            menu.title = next_title;
                            menu.query.clear();
                        }
                        p.set_input("");
                        p.filter();
                    }
                    CustomRefreshTarget::Current => {
                        let title = {
                            let mut guard = p.custom_menu.borrow_mut();
                            let Some(active) = guard.as_mut() else {
                                return;
                            };
                            active.config = reloaded;
                            active.current_title().to_owned()
                        };
                        p.hover_position.set(None);
                        p.scroll.borrow_mut().reset();
                        p.menu.borrow_mut().title = title;
                        p.filter();
                    }
                },
                Err(err) => p.provider_failed(err),
            }
        });
    }

    fn enter(self: &Rc<Self>, mode: Mode) {
        self.discard_input_prompt();
        self.custom_request_id
            .set(self.custom_request_id.get().wrapping_add(1));
        self.custom_loading.set(false);
        self.custom_loading_spin.set(false);
        self.op_gen.set(self.op_gen.get().wrapping_add(1));
        self.network_loading.set(false);
        self.busy_message.replace(None);
        self.wifi_stack.borrow_mut().clear();
        self.bt_stack.borrow_mut().clear();
        self.settings_stack.borrow_mut().clear();
        self.notification_selection.borrow_mut().clear();
        self.notification_prompt.replace(None);
        self.open_notification.replace(None);
        self.notif_reload_scheduled.set(false);
        self.pending_notif_notice.replace(None);
        self.clipboard_selection.borrow_mut().clear();
        self.clipboard_prompt.replace(None);
        self.file_selection.borrow_mut().clear();
        self.archive_view.replace(None);
        self.archive_selection.replace(None);
        self.file_prompt.replace(None);
        self.hovered_drive.set(None);
        self.pressed_drive.set(None);
        self.hovered_favorite.set(None);
        self.pressed_favorite.set(None);
        self.progress_view.set(false);
        self.pending_file_notice.replace(None);
        self.slider.replace(None);
        self.slider_original_value.set(None);
        self.circle_view.replace(None);
        self.circle_level_key.replace(None);
        self.show_help.set(false);
        self.key_capture.set(None);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.provider_error.take();
        self.custom_menu.replace(None);
        {
            let cfg = self.config.borrow();
            let mut menu = Menu::home_with(
                self.store.home_targets(&cfg, self.janodi_running.get()),
                cfg.appearance.overflow_layout,
            );
            self.sync_menu_windowed(&mut menu);
            *self.menu.borrow_mut() = menu;
        }
        self.motion.borrow_mut().kick_nav(
            if mode == Mode::Home { -1.0 } else { 1.0 },
            self.animate.get(),
        );
        self.back_stack.borrow_mut().clear();
        self.set_input("");
        self.menu.borrow_mut().mode = mode;
        if mode != Mode::Home {
            self.menu.borrow_mut().results(Vec::new());
            match mode {
                Mode::Wifi => {
                    self.wifi_stack.borrow_mut().push(WifiView::Root);
                    self.wifi_state.replace(None);
                }
                Mode::Bluetooth => {
                    self.bt_stack.borrow_mut().push(BluetoothView::Root);
                    self.bt_state.replace(None);
                }
                Mode::Notifications => {
                    self.notification_items.replace(None);
                }
                Mode::Clipboard => {
                    self.clipboard_items.replace(None);
                }
                Mode::Settings => {
                    self.settings_stack.borrow_mut().push(SettingsView::Root);
                }
                _ => (),
            }
            self.filter();
            match mode {
                Mode::Apps if self.apps.borrow().is_none() => {
                    let p = self.clone();
                    glib::MainContext::default().spawn_local(async move {
                        match gio::spawn_blocking(apps::list)
                            .await
                            .expect("application worker")
                        {
                            Ok(apps) => {
                                p.apps.replace(Some(apps));
                                if p.menu.borrow().mode == Mode::Apps {
                                    p.filter();
                                }
                            }
                            Err(err) if p.menu.borrow().mode == Mode::Apps => {
                                p.provider_failed(err)
                            }
                            _ => (),
                        }
                    });
                }
                Mode::Windows => {
                    let p = self.clone();
                    glib::MainContext::default().spawn_local(async move {
                        let result = gio::spawn_blocking(windows::list)
                            .await
                            .expect("window worker");
                        if p.menu.borrow().mode != Mode::Windows {
                            return;
                        }
                        match result {
                            Ok(windows) => {
                                p.windows.replace(Some(windows));
                                p.filter();
                            }
                            Err(err) => p.provider_failed(err),
                        }
                    });
                }
                Mode::Wifi => {
                    let op_id = self.op_gen.get();
                    let p = self.clone();
                    glib::MainContext::default().spawn_local(async move {
                        let result = gio::spawn_blocking(|| wifi::load_state(false))
                            .await
                            .expect("wifi worker");
                        if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Wifi {
                            return;
                        }
                        match result {
                            Ok(state) => {
                                p.wifi_state.replace(Some(state));
                                p.filter();
                            }
                            Err(err) => p.provider_failed(err),
                        }
                    });
                }
                Mode::Bluetooth => {
                    let op_id = self.op_gen.get();
                    let p = self.clone();
                    glib::MainContext::default().spawn_local(async move {
                        let result = gio::spawn_blocking(bluetooth::load_state)
                            .await
                            .expect("bluetooth worker");
                        if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Bluetooth {
                            return;
                        }
                        match result {
                            Ok(state) => {
                                p.bt_state.replace(Some(state));
                                p.filter();
                            }
                            Err(err) => p.provider_failed(err),
                        }
                    });
                }
                Mode::Notifications => {
                    self.reload_notifications();
                }
                Mode::Clipboard => {
                    self.load_clipboard(None);
                }
                _ => (),
            }
        } else {
            self.windows.replace(None);
            self.wifi_state.replace(None);
            self.bt_state.replace(None);
            self.notification_items.replace(None);
            self.notification_icons.borrow_mut().clear();
            self.clipboard_items.replace(None);
        }
        self.refresh();
    }

    fn reload_notifications(self: &Rc<Self>) {
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(notifications::list)
                .await
                .expect("notifications worker");
            if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Notifications {
                return;
            }
            match result {
                Ok(items) => {
                    p.provider_error.take();
                    p.notification_selection
                        .borrow_mut()
                        .retain_existing(&items);
                    let had_open = p.open_notification.borrow().is_some();
                    if had_open {
                        let updated_open = p.open_notification.borrow().as_ref().and_then(|open| {
                            items.iter().find(|item| item.id == open.id).cloned()
                        });
                        if updated_open.is_none() {
                            p.circle_view.replace(None);
                            p.circle_level_key.replace(None);
                        }
                        p.open_notification.replace(updated_open);
                    }
                    p.notification_items.replace(Some(items));
                    p.filter();
                }
                Err(err) => {
                    p.notification_items.replace(None);
                    p.open_notification.replace(None);
                    p.circle_view.replace(None);
                    p.circle_level_key.replace(None);
                    p.provider_failed(err);
                }
            }
        });
    }

    fn schedule_notifications_reload(self: &Rc<Self>) {
        if self.notif_reload_scheduled.replace(true) {
            return;
        }
        let p = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(50), move || {
            p.notif_reload_scheduled.set(false);
            if p.menu.borrow().mode == Mode::Notifications
                && p.notification_prompt.borrow().is_none()
            {
                p.reload_notifications();
            }
        });
    }

    fn load_clipboard(self: &Rc<Self>, edit: Option<ClipboardEdit>) {
        if self.clipboard_loading.replace(true) {
            return;
        }
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let (notice, result) = gio::spawn_blocking(move || {
                let notice = match edit {
                    Some(ClipboardEdit::Delete(ids)) => {
                        let count = ids.len();
                        Some(match clipboard::delete_entries(&ids) {
                            Ok(()) if count == 1 => "Deleted clipboard entry".into(),
                            Ok(()) => format!("Deleted {count} clipboard entries"),
                            Err(err) => err,
                        })
                    }
                    None => None,
                };
                (notice, clipboard::list())
            })
            .await
            .expect("clipboard worker");
            p.clipboard_loading.set(false);
            if p.menu.borrow().mode != Mode::Clipboard {
                return;
            }
            match result {
                Ok(items) => {
                    p.provider_error.take();
                    let existing: HashSet<&str> =
                        items.iter().map(|item| item.id.as_str()).collect();
                    p.clipboard_selection
                        .borrow_mut()
                        .retain(|id| existing.contains(id.as_str()));
                    p.clipboard_items.replace(Some(items));
                    p.filter();
                    if let Some(notice) = notice {
                        p.show_notice(notice);
                    }
                }
                Err(err) => {
                    p.clipboard_items.replace(None);
                    p.filter();
                    p.provider_failed(err);
                }
            }
        });
    }

    fn handle_clipboard_shortcut(
        self: &Rc<Self>,
        event: &gdk::EventKey,
        kb: &CompiledKeybinds,
    ) -> bool {
        let select_all = kb.file_select_all.matches(event);
        let clear_selection = kb.file_clear_selection.matches(event);
        let toggle_selection = kb.file_mark_delete.matches(event) || kb.file_select.matches(event);
        let delete = kb.file_delete.matches(event);
        if !(select_all || clear_selection || toggle_selection || delete) {
            return false;
        }
        if self.clipboard_loading.get() || self.clipboard_items.borrow().is_none() {
            return true;
        }

        let focused_id = || {
            let menu = self.menu.borrow();
            menu.selected
                .and_then(|index| menu.visible().get(index))
                .and_then(clipboard_target_id)
                .map(str::to_owned)
        };
        if select_all {
            let ids: HashSet<String> = self
                .menu
                .borrow()
                .entries
                .iter()
                .filter_map(clipboard_target_id)
                .map(str::to_owned)
                .collect();
            if ids.is_empty() {
                self.show_notice("No clipboard entries to select".into());
                return true;
            }
            self.clipboard_selection.replace(ids);
        } else if clear_selection {
            self.clipboard_selection.borrow_mut().clear();
        } else if toggle_selection {
            let Some(id) = focused_id() else {
                self.show_notice("Select a clipboard entry first".into());
                return true;
            };
            let mut selection = self.clipboard_selection.borrow_mut();
            if !selection.remove(&id) {
                selection.insert(id);
            }
        } else {
            let mut ids: Vec<String> = self.clipboard_selection.borrow().iter().cloned().collect();
            if ids.is_empty() {
                let Some(id) = focused_id() else {
                    self.show_notice("Select a clipboard entry first".into());
                    return true;
                };
                ids.push(id);
            }
            if ids.len() > 1 {
                self.open_clipboard_prompt(ClipboardEdit::Delete(ids));
            } else {
                self.load_clipboard(Some(ClipboardEdit::Delete(ids)));
            }
            return true;
        }
        self.menu.borrow_mut().message.clear();
        self.refresh();
        true
    }

    fn open_clipboard_prompt(self: &Rc<Self>, edit: ClipboardEdit) {
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.thumb_grab.set(None);
        let saved_query = std::mem::take(&mut self.menu.borrow_mut().query);
        self.clipboard_prompt
            .replace(Some(ActiveClipboardPrompt { edit, saved_query }));
        self.set_input("");
        self.filter();
    }

    fn finish_clipboard_prompt(self: &Rc<Self>, confirm: bool) {
        let Some(prompt) = self.clipboard_prompt.borrow_mut().take() else {
            return;
        };
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.menu.borrow_mut().query.clone_from(&prompt.saved_query);
        self.set_input(&prompt.saved_query);
        self.filter();
        if confirm {
            self.load_clipboard(Some(prompt.edit));
        }
    }

    fn filter(self: &Rc<Self>) {
        let mode = self.menu.borrow().mode;
        let query = self.menu.borrow().query.clone();
        let mut custom_title: Option<String> = None;
        let mut idle_message = String::new();
        let mut settings_layout = config::MenuLayout::Ring;
        let mut file_prompt_mode = false;
        let mut notif_prompt_mode = false;
        let mut clipboard_prompt_mode = false;
        let mut notif_circle_mode = false;
        let entries = match mode {
            Mode::Home => return,
            Mode::Apps => {
                let apps_cfg = self.config.borrow().apps.clone();
                self.apps.borrow().as_ref().map(|a| {
                    if apps_cfg.aliases.is_empty() {
                        menu::app_matches(
                            a,
                            &query,
                            &self.history.borrow(),
                            apps_cfg.last_opened,
                            &apps_cfg.favorites,
                        )
                    } else {
                        let aliased = apps::with_aliases(a, &apps_cfg.aliases);
                        menu::app_matches(
                            &aliased,
                            &query,
                            &self.history.borrow(),
                            apps_cfg.last_opened,
                            &apps_cfg.favorites,
                        )
                    }
                })
            }
            Mode::Windows => self
                .windows
                .borrow()
                .as_ref()
                .map(|w| menu::window_matches(w, &query)),
            Mode::Wifi => {
                let view = self
                    .wifi_stack
                    .borrow()
                    .last()
                    .cloned()
                    .unwrap_or(WifiView::Root);
                custom_title = Some(view.title());
                if self.network_loading.get() {
                    None
                } else {
                    self.wifi_state.borrow().as_ref().map(|state| {
                        idle_message = wifi::idle_status(state, &view);
                        let items = wifi::build_items(state, &view);
                        menu::wifi_matches(&items, &query)
                    })
                }
            }
            Mode::Bluetooth => {
                let view = self
                    .bt_stack
                    .borrow()
                    .last()
                    .cloned()
                    .unwrap_or(BluetoothView::Root);
                custom_title = Some(view.title());
                if self.network_loading.get() {
                    None
                } else {
                    self.bt_state.borrow().as_ref().map(|state| {
                        idle_message = bluetooth::idle_status(state, &view);
                        let items = bluetooth::build_items(state, &view);
                        menu::bluetooth_matches(&items, &query)
                    })
                }
            }
            Mode::Notifications => {
                if let Some(prompt) = self.notification_prompt.borrow().as_ref() {
                    notif_prompt_mode = true;
                    custom_title = Some(prompt.title());
                    idle_message = prompt.idle_message();
                    self.circle_view.replace(None);
                    self.circle_level_key.replace(None);
                    Some(prompt.items())
                } else if let Some(item) = self.open_notification.borrow().clone() {
                    notif_circle_mode = true;
                    custom_title = Some(item.display_label());
                    let icon = self.load_notification_icon(&item);
                    let shortcuts = self.keybinds.borrow().number_shortcuts;
                    let accent = if item.critical {
                        self.palette.get().accent_windows
                    } else {
                        self.mode_accent(Mode::Notifications)
                    };
                    let mut next_state =
                        notifications::build_circle_view(&item, icon, accent, shortcuts);
                    let palette = self.palette.get();
                    if let Some(bounds) = self.box_bounds() {
                        next_state.ensure_layout_for_bounds(bounds, &palette);
                    } else {
                        next_state.ensure_layout(next_state.diameter(), &palette);
                    }
                    let level_key = format!("notif:{}:{}", item.id, item.revision);
                    let same_level =
                        self.circle_level_key.borrow().as_deref() == Some(level_key.as_str());
                    if same_level
                        && let Some(prev) = self.circle_view.borrow().as_ref()
                    {
                        next_state.scroll_y = prev.scroll_y.clamp(0.0, next_state.max_scroll);
                        next_state.scroll_goal =
                            prev.scroll_goal.clamp(0.0, next_state.max_scroll);
                    }
                    self.circle_level_key.replace(Some(level_key));
                    self.circle_view.replace(Some(next_state));
                    self.sync_circle_snapshot();
                    Some(Vec::new())
                } else {
                    self.circle_view.replace(None);
                    self.circle_level_key.replace(None);
                    custom_title = Some("Notifications".into());
                    self.notification_items
                        .borrow()
                        .as_ref()
                        .map(|items| menu::notification_matches(items, &query))
                }
            }
            Mode::Clipboard => {
                if let Some(prompt) = self.clipboard_prompt.borrow().as_ref() {
                    clipboard_prompt_mode = true;
                    let (title, message, choices) = prompt.content();
                    custom_title = Some(title.into());
                    idle_message = message;
                    Some(choices)
                } else {
                    custom_title = Some("Clipboard".into());
                    self.clipboard_items.borrow().as_ref().map(|items| {
                        let entries: Vec<ClipboardEntry> =
                            items.iter().cloned().map(ClipboardEntry::Item).collect();
                        menu::clipboard_matches(&entries, &query)
                    })
                }
            }
            Mode::Settings => {
                let view = self
                    .settings_stack
                    .borrow()
                    .last()
                    .cloned()
                    .unwrap_or(SettingsView::Root);
                let cfg = self.config.borrow();
                custom_title = Some(view.title(&cfg));
                idle_message = settings::idle_status(&cfg, &view);
                settings_layout = view.layout();
                let items = settings::build_items(&cfg, &self.store, &view);
                Some(menu::settings_matches(&items, &query))
            }
            Mode::Custom if self.custom_loading.get() && self.custom_loading_spin.get() => {
                self.circle_view.replace(None);
                self.circle_level_key.replace(None);
                None
            }
            Mode::Custom => {
                let custom_state = self.custom_menu.borrow().as_ref().map(|active| {
                    (
                        active.current_title().to_owned(),
                        active.current_layout(),
                        active.current_prompt().map(str::to_owned),
                        active.current_items(),
                        active.current_input_action(),
                        active.current_circle_config(),
                        active.current_level_key(),
                    )
                });
                if let Some((
                    title,
                    layout,
                    prompt,
                    items,
                    input_action,
                    circle_cfg,
                    level_key,
                )) = custom_state
                {
                    custom_title = Some(title.clone());
                    if let Some(prompt_msg) = prompt {
                        idle_message = prompt_msg;
                    }
                    self.menu.borrow_mut().layout = layout;
                    if let Some((prompt_cfg, command, submenu, reload, loading_animation)) =
                        input_action
                    {
                        self.circle_view.replace(None);
                        self.circle_level_key.replace(None);
                        self.open_input_prompt(
                            prompt_cfg,
                            InputCallback::CustomAction {
                                command,
                                submenu,
                                reload,
                                loading_animation,
                                pop_on_exit: true,
                            },
                        );
                        return;
                    }
                    if let Some(cfg) = circle_cfg {
                        let expanded = cfg.expand_blocks(self.store.dir());
                        let mut img_sources = Vec::new();
                        for blk in &expanded {
                            blk.collect_images(&mut img_sources);
                        }
                        let mut images = HashMap::new();
                        for src in img_sources {
                            images
                                .entry(src.clone())
                                .or_insert_with(|| self.load_circle_image(&src));
                        }
                        let shortcuts = self.keybinds.borrow().number_shortcuts;
                        let accent = self.mode_accent(Mode::Custom);
                        let mut next_state = ring::circle::CircleViewState::new(
                            title,
                            cfg,
                            expanded,
                            images,
                            shortcuts,
                            accent,
                        );
                        let palette = self.palette.get();
                        if let Some(bounds) = self.box_bounds() {
                            next_state.ensure_layout_for_bounds(bounds, &palette);
                        } else {
                            next_state.ensure_layout(next_state.diameter(), &palette);
                        }
                        let same_level = self
                            .circle_level_key
                            .borrow()
                            .as_deref()
                            == Some(level_key.as_str());
                        if same_level
                            && let Some(prev) = self.circle_view.borrow().as_ref()
                        {
                            next_state.scroll_y = prev.scroll_y.clamp(0.0, next_state.max_scroll);
                            next_state.scroll_goal =
                                prev.scroll_goal.clamp(0.0, next_state.max_scroll);
                            next_state.set_selected_button(prev.selected_button, true);
                        }
                        self.circle_level_key.replace(Some(level_key));
                        self.circle_view.replace(Some(next_state));
                        self.sync_circle_snapshot();
                        Some(Vec::new())
                    } else {
                        self.circle_view.replace(None);
                        self.circle_level_key.replace(None);
                        Some(menu::custom_matches(&items, &query))
                    }
                } else {
                    self.circle_view.replace(None);
                    self.circle_level_key.replace(None);
                    None
                }
            }
            Mode::Files => {
                if let Some(prompt) = self.file_prompt.borrow().as_ref() {
                    file_prompt_mode = true;
                    custom_title = Some(prompt.title());
                    idle_message = prompt.idle_message();
                    Some(prompt.items())
                } else if let Some(view) = self.archive_view.borrow().as_ref() {
                    custom_title = Some(view.title());
                    idle_message = format!(
                        "Inside {} · Click file to extract · Ctrl+C/X copy/cut · Esc back",
                        view.archive_name()
                    );
                    Some(view.items(&query))
                } else {
                    None
                }
            }
        };
        let archive_view_mode = mode == Mode::Files
            && !file_prompt_mode
            && self.archive_view.borrow().is_some();
        if mode != Mode::Custom && mode != Mode::Notifications {
            self.circle_view.replace(None);
            self.circle_level_key.replace(None);
        }
        let prompt_mode = file_prompt_mode || notif_prompt_mode || clipboard_prompt_mode;
        if mode == Mode::Settings {
            self.menu.borrow_mut().layout = settings_layout;
        } else if prompt_mode {
            self.menu.borrow_mut().layout = config::MenuLayout::List;
        } else if notif_circle_mode {
            self.menu.borrow_mut().layout = config::MenuLayout::Circle;
        } else if mode != Mode::Custom {
            self.menu.borrow_mut().layout = config::MenuLayout::Ring;
        }
        let mut menu = self.menu.borrow_mut();
        if let Some(title) = custom_title {
            menu.title = title;
        } else if mode == Mode::Files {
            menu.title.clear();
        }
        menu.idle_message = idle_message;
        if mode == Mode::Files && !file_prompt_mode && !archive_view_mode {
            // Keep drawing the previous results until the directory worker has the next set.
            menu.selected = None;
            menu.pressed = None;
            menu.message.clear();
            menu.end_completion();
        } else if let Some(entries) = entries {
            menu.results(entries);
            if prompt_mode && !menu.entries.is_empty() {
                menu.selected = Some(0);
            }
            if mode == Mode::Files
                && archive_view_mode
                && let Some(notice) = self.pending_file_notice.borrow_mut().take()
            {
                menu.message = notice;
            }
            if mode == Mode::Notifications
                && !notif_prompt_mode
                && !notif_circle_mode
                && let Some(notice) = self.pending_notif_notice.borrow_mut().take()
            {
                menu.message = notice;
            }
        } else {
            menu.results(Vec::new());
            menu.message = self.provider_error.borrow().clone().unwrap_or_default();
        }
        drop(menu);
        let reload_recent_drives =
            mode == Mode::Files && query.is_empty() && !file_prompt_mode && !archive_view_mode;
        if !reload_recent_drives {
            self.hovered_drive.set(None);
            self.pressed_drive.set(None);
        }
        if mode == Mode::Files {
            self.reload_favorites(query.is_empty());
        }
        let start_file_worker = mode == Mode::Files
            && !file_prompt_mode
            && !archive_view_mode
            && !self.file_worker.replace(true);
        self.refresh();
        if reload_recent_drives {
            self.reload_drives();
        }
        if start_file_worker {
            let p = self.clone();
            glib::MainContext::default().spawn_local(async move {
                // Coalesce keystrokes while a slow directory is being read.
                while p.menu.borrow().mode == Mode::Files
                    && p.file_prompt.borrow().is_none()
                    && p.archive_view.borrow().is_none()
                {
                    let current = p.menu.borrow().query.clone();
                    let query = current.clone();
                    let history = p.history.borrow().clone();
                    let files_cfg = p.config.borrow().files.clone();
                    let result =
                        gio::spawn_blocking(move || files::entries(&query, &history, &files_cfg))
                            .await
                            .expect("directory worker");
                    if p.menu.borrow().mode != Mode::Files
                        || p.file_prompt.borrow().is_some()
                        || p.archive_view.borrow().is_some()
                    {
                        break;
                    }
                    if p.menu.borrow().query != current {
                        continue;
                    }
                    match result {
                        Ok(entries) => {
                            let mut menu = p.menu.borrow_mut();
                            menu.results(entries.into_iter().map(Target::File).collect());
                            if let Some(notice) = p.pending_file_notice.borrow_mut().take() {
                                menu.message = notice;
                            }
                        }
                        Err(err) => {
                            p.menu.borrow_mut().results(Vec::new());
                            p.error(err.to_string());
                        }
                    }
                    break;
                }
                p.file_worker.set(false);
                p.refresh();
            });
        }
    }

    fn provider_failed(self: &Rc<Self>, message: String) {
        self.provider_error.replace(Some(message.clone()));
        self.error(message);
        self.refresh();
    }

    fn error(&self, message: String) {
        eprintln!("ReCircles: {message}");
        self.menu.borrow_mut().message = message;
        self.queue_dirty();
    }

    fn launch_and_quit(self: &Rc<Self>, launch: impl FnOnce() -> Result<(), String>) {
        if self.windowed.get() {
            if let Err(message) = launch() {
                self.error(message);
            }
            return;
        }
        if self.has_active_island_morph_session() {
            self.release_overlay_input_grab();
            if let Some(display) = gdk::Display::default() {
                display.sync();
            }
            match launch() {
                Ok(()) => self.request_close(),
                Err(message) => {
                    self.restore_overlay_input_grab();
                    self.error(message);
                }
            }
            return;
        }
        let win = self.current_window();
        win.hide();
        if let Some(display) = gdk::Display::default() {
            display.sync();
        }
        match launch() {
            Ok(()) => gtk::main_quit(),
            Err(message) => {
                self.error(message);
                win.show();
                self.input.grab_focus();
            }
        }
    }

    fn open_current_folder(self: &Rc<Self>, query: &str) {
        match files::current_folder(query) {
            Ok(Some(entry)) => self.launch_and_quit(|| {
                files::open(&entry, false, &mut self.history.borrow_mut())
                    .map_err(|e| e.to_string())
            }),
            Ok(None) => {}
            Err(err) => self.error(err.to_string()),
        }
    }

    fn copy_current_folder_path(&self, query: &str) {
        let folder = match files::current_folder(query) {
            Ok(Some(folder)) => folder,
            Ok(None) => {
                self.show_notice("Open a folder first".into());
                return;
            }
            Err(err) => {
                self.error(err.to_string());
                return;
            }
        };
        let Some(path) = folder.path.to_str() else {
            self.error("This folder's path cannot be copied as text".into());
            return;
        };
        match clipboard::copy_text(path) {
            Ok(()) => self.show_notice("Current folder path copied to clipboard".into()),
            Err(err) => self.error(err),
        }
    }

    fn key_in_prompt_menu(
        self: &Rc<Self>,
        event: &gdk::EventKey,
        on_home: impl FnOnce(&Rc<Self>),
        on_back: impl FnOnce(&Rc<Self>),
    ) -> glib::Propagation {
        use gdk::ModifierType as Mod;
        let pressed = event.keyval();
        let state = event.state();
        let kb = self.keybinds.borrow().clone();

        if kb.home.matches(event) {
            if self.standalone && !self.windowed.get() {
                self.request_close();
            } else {
                on_home(self);
                if !self.standalone {
                    self.enter(Mode::Home);
                }
            }
            return glib::Propagation::Stop;
        }
        if kb.back.matches(event) || pressed == key::Escape {
            on_back(self);
            return glib::Propagation::Stop;
        }
        if kb.number_shortcuts
            && !state.intersects(Mod::SUPER_MASK | Mod::META_MASK)
            && let Some(index) = number_key(event)
        {
            let ctrl = state.contains(Mod::CONTROL_MASK);
            let valid = {
                let mut menu = self.menu.borrow_mut();
                if index < menu.visible().len() {
                    menu.selected = Some(index);
                    menu.pressed = None;
                    true
                } else {
                    false
                }
            };
            if valid {
                if ctrl {
                    self.activate(index, false);
                } else {
                    self.refresh();
                }
            }
            return glib::Propagation::Stop;
        }
        if kb.activate.matches(event) || matches!(pressed, key::Return | key::KP_Enter) {
            let i = self.menu.borrow().selected.unwrap_or(0);
            self.activate(i, false);
            return glib::Propagation::Stop;
        }
        if kb.previous.matches(event) || matches!(pressed, key::Up | key::KP_Up) {
            self.menu.borrow_mut().step(-1);
            self.refresh();
            return glib::Propagation::Stop;
        }
        if kb.next.matches(event) || matches!(pressed, key::Down | key::KP_Down) {
            self.menu.borrow_mut().step(1);
            self.refresh();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Stop
    }

    fn key_in_file_prompt(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        self.key_in_prompt_menu(
            event,
            |p| {
                p.file_prompt.replace(None);
            },
            |p| p.close_file_prompt(),
        )
    }

    fn key_in_notification_prompt(self: &Rc<Self>, event: &gdk::EventKey) -> glib::Propagation {
        self.key_in_prompt_menu(
            event,
            |p| {
                p.notification_prompt.replace(None);
            },
            |p| p.close_notification_prompt(),
        )
    }

    fn handle_notification_mark_delete(self: &Rc<Self>) {
        let target = {
            let menu = self.menu.borrow();
            menu.selected.and_then(|i| menu.visible().get(i)).cloned()
        };
        let Some(Target::Notification(item)) = target else {
            self.show_notice("Point at or select a notification first".into());
            return;
        };
        let (marked, total) = self.notification_selection.borrow_mut().toggle(item.id);
        let unit = if total == 1 {
            "notification"
        } else {
            "notifications"
        };
        let msg = if total == 0 {
            "Selection cleared".into()
        } else if marked {
            format!("Marked {total} {unit} for delete")
        } else {
            format!("Unmarked · {total} {unit} marked for delete")
        };
        self.menu.borrow_mut().message = msg;
        self.refresh();
    }

    fn handle_notification_select_all(self: &Rc<Self>) {
        let ids: Vec<u32> = {
            let menu = self.menu.borrow();
            menu.entries
                .iter()
                .filter_map(|target| match target {
                    Target::Notification(item) => Some(item.id),
                    _ => None,
                })
                .collect()
        };
        if ids.is_empty() {
            self.show_notice("No notifications to select".into());
            return;
        }
        let n = self.notification_selection.borrow_mut().select_all(ids);
        let unit = if n == 1 {
            "notification"
        } else {
            "notifications"
        };
        self.menu.borrow_mut().message = format!("Marked {n} {unit} for delete");
        self.refresh();
    }

    fn handle_notification_clear_selection(self: &Rc<Self>) {
        if self.notification_selection.borrow_mut().clear() {
            self.menu.borrow_mut().message = "Selection cleared".into();
            self.refresh();
        }
    }

    fn handle_notification_delete(self: &Rc<Self>, query: &str) {
        let ids = {
            let sel = self.notification_selection.borrow();
            if !sel.is_empty() {
                sel.ids.clone()
            } else {
                drop(sel);
                let focused = {
                    let menu = self.menu.borrow();
                    menu.selected.and_then(|i| menu.visible().get(i)).cloned()
                };
                match focused {
                    Some(Target::Notification(item)) => vec![item.id],
                    _ => {
                        self.show_notice("Select notifications to delete first".into());
                        return;
                    }
                }
            }
        };
        if ids.len() == 1 {
            self.execute_notification_delete(ids, None);
        } else {
            self.open_notification_prompt(ActiveNotificationPrompt {
                ids,
                saved_query: query.to_owned(),
            });
        }
    }

    fn open_notification_prompt(self: &Rc<Self>, prompt: ActiveNotificationPrompt) {
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.thumb_grab.set(None);
        self.notification_prompt.replace(Some(prompt));
        self.menu.borrow_mut().query.clear();
        self.set_input("");
        self.filter();
    }

    fn close_notification_prompt(self: &Rc<Self>) {
        let Some(prompt) = self.notification_prompt.borrow_mut().take() else {
            return;
        };
        self.restore_notifications_query(&prompt.saved_query);
    }

    fn restore_notifications_query(self: &Rc<Self>, saved_query: &str) {
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        {
            let mut menu = self.menu.borrow_mut();
            menu.title.clear();
            menu.query = saved_query.to_owned();
        }
        self.set_input(saved_query);
        self.filter();
    }

    fn handle_notification_prompt_action(self: &Rc<Self>, action: NotificationPromptAction) {
        let Some(prompt) = self.notification_prompt.borrow_mut().take() else {
            return;
        };
        match action {
            NotificationPromptAction::CancelDelete => {
                self.restore_notifications_query(&prompt.saved_query);
            }
            NotificationPromptAction::ConfirmDelete => {
                self.execute_notification_delete(prompt.ids, Some(prompt.saved_query));
            }
        }
    }

    fn execute_notification_delete(
        self: &Rc<Self>,
        ids: Vec<u32>,
        saved_query: Option<String>,
    ) {
        self.notification_selection.borrow_mut().remove_ids(&ids);
        if let Some(q) = saved_query.as_deref() {
            self.restore_notifications_query(q);
        }
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        let total = ids.len();
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let (removed, err) = gio::spawn_blocking(move || notifications::remove_many(&ids))
                .await
                .expect("notification delete worker");
            if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Notifications {
                return;
            }
            let notice = if let Some(err) = err {
                err
            } else if removed == 0 {
                "Notification already dismissed".to_owned()
            } else if removed == 1 && total == 1 {
                "Deleted notification".to_owned()
            } else {
                let unit = if removed == 1 {
                    "notification"
                } else {
                    "notifications"
                };
                format!("Deleted {removed} {unit}")
            };
            p.pending_notif_notice.replace(Some(notice));
            p.reload_notifications();
        });
    }

    fn handle_file_paste_path(self: &Rc<Self>, query: String) {
        let op_id = self.op_gen.get();
        let panel = Rc::downgrade(self);
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).request_text(move |_, text| {
            let Some(p) = panel.upgrade() else {
                return;
            };
            {
                let menu = p.menu.borrow();
                if p.op_gen.get() != op_id
                    || menu.mode != Mode::Files
                    || menu.query != query
                    || p.is_closing()
                    || p.file_prompt.borrow().is_some()
                    || p.input_prompt.borrow().is_some()
                    || p.progress_view_active()
                {
                    return;
                }
            }
            let Some(path) = text.filter(|text| Path::new(text).is_absolute()) else {
                p.show_notice("Clipboard does not contain a full path".into());
                return;
            };
            if path != query {
                p.push_back(&query);
                p.set_input(path);
            }
        });
    }

    fn handle_file_stage(self: &Rc<Self>, action: Option<FileMark>) {
        if self.archive_view.borrow().is_some() {
            if matches!(action, Some(FileMark::Delete)) {
                self.show_notice("Use Ctrl+X to cut items out of an archive".into());
                return;
            }
            if let Some(op) = action {
                let converted = self
                    .archive_selection
                    .borrow_mut()
                    .as_mut()
                    .and_then(|sel| sel.convert_selected(op));
                if let Some(n) = converted {
                    self.show_file_selection_message(op, n);
                    return;
                }
            }
            let target = {
                let menu = self.menu.borrow();
                menu.selected.and_then(|i| menu.visible().get(i)).cloned()
            };
            let Some(Target::File(entry)) = target else {
                self.show_notice("Point at or select a file or folder first".into());
                return;
            };
            let member = entry.path.to_string_lossy().into_owned();
            self.file_selection.borrow_mut().clear();
            let (op, n) = {
                let view_guard = self.archive_view.borrow();
                let Some(view) = view_guard.as_ref() else {
                    return;
                };
                let mut sel_guard = self.archive_selection.borrow_mut();
                let same_archive = sel_guard
                    .as_ref()
                    .is_some_and(|s| s.archive_path == view.archive_path);
                if !same_archive {
                    *sel_guard = Some(ArchiveSelection::new_for_view(
                        view,
                        action.unwrap_or(FileMark::Selected),
                    ));
                }
                let sel = sel_guard.as_mut().unwrap();
                let n = match action {
                    Some(op) => sel.stage_member(op, member),
                    None => sel.toggle_member(member),
                };
                let op = sel.op;
                if sel.is_empty() {
                    *sel_guard = None;
                }
                (op, n)
            };
            self.show_file_selection_message(op, n);
            return;
        }

        if let Some(op) = action {
            let converted = self.file_selection.borrow_mut().convert_selected(op);
            if let Some(n) = converted {
                self.show_file_selection_message(op, n);
                return;
            }
        }

        let target = {
            let menu = self.menu.borrow();
            menu.selected.and_then(|i| menu.visible().get(i)).cloned()
        };
        let Some(Target::File(entry)) = target else {
            self.show_notice("Point at or select a file first".into());
            return;
        };
        if self.pick_files && entry.is_dir {
            self.show_notice("Open a folder to select its files".into());
            return;
        }
        if entry.is_home {
            self.show_notice("Open a folder before staging Home".into());
            return;
        }
        self.archive_selection.replace(None);
        let (op, n) = {
            let mut sel = self.file_selection.borrow_mut();
            let n = match action {
                Some(op) => sel.stage_item(op, entry.path),
                None => sel.toggle_item(entry.path),
            };
            (sel.op.unwrap_or(FileMark::Selected), n)
        };
        self.show_file_selection_message(op, n);
    }

    fn handle_file_select_all(self: &Rc<Self>, query: &str) {
        if self.archive_view.borrow().is_some() {
            let members: Vec<String> = {
                let menu = self.menu.borrow();
                menu.entries
                    .iter()
                    .filter_map(|target| match target {
                        Target::File(f) => Some(f.path.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect()
            };
            if members.is_empty() {
                self.show_notice("Archive folder is empty".into());
                return;
            }
            self.file_selection.borrow_mut().clear();
            let (op, n) = {
                let view_guard = self.archive_view.borrow();
                let Some(view) = view_guard.as_ref() else {
                    return;
                };
                let mut sel_guard = self.archive_selection.borrow_mut();
                let same_archive = sel_guard
                    .as_ref()
                    .is_some_and(|s| s.archive_path == view.archive_path);
                if !same_archive {
                    *sel_guard = Some(ArchiveSelection::new_for_view(view, FileMark::Selected));
                }
                let sel = sel_guard.as_mut().unwrap();
                let n = sel.select_all(members);
                (sel.op, n)
            };
            self.show_file_selection_message(op, n);
            return;
        }

        if query.is_empty() && !self.pick_files {
            self.show_notice("Open a folder to select all files".into());
            return;
        }
        let paths: Vec<PathBuf> = {
            let menu = self.menu.borrow();
            menu.entries
                .iter()
                .filter_map(|target| match target {
                    Target::File(f) if !f.is_home && (!self.pick_files || !f.is_dir) => {
                        Some(f.path.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        if paths.is_empty() {
            self.show_notice("Folder is empty".into());
            return;
        }
        self.archive_selection.replace(None);
        let (op, n) = {
            let mut sel = self.file_selection.borrow_mut();
            let n = sel.select_all(paths);
            (sel.op.unwrap_or(FileMark::Selected), n)
        };
        self.show_file_selection_message(op, n);
    }

    fn show_file_selection_message(self: &Rc<Self>, op: FileMark, n: usize) {
        let unit = if n == 1 { "item" } else { "items" };
        let msg = match op {
            _ if n == 0 => "Selection cleared".into(),
            FileMark::Copy => format!("Ready to copy {n} {unit}"),
            FileMark::Cut => format!("Ready to move {n} {unit}"),
            FileMark::Delete => format!("Marked {n} {unit} for delete"),
            FileMark::Selected => format!("Selected {n} {unit}"),
            FileMark::Favorite => String::new(),
        };
        self.menu.borrow_mut().message = msg;
        self.refresh();
    }

    fn handle_file_new(self: &Rc<Self>, query: &str) {
        if self.archive_view.borrow().is_some() {
            self.show_notice("Exit the archive before creating new items".into());
            return;
        }
        let dir = match files::current_folder(query) {
            Ok(Some(entry)) => entry.path,
            Ok(None) => {
                self.show_notice("Open a folder before creating a new item".into());
                return;
            }
            Err(err) => {
                self.error(err.to_string());
                return;
            }
        };
        self.open_input_prompt(
            config::InputPromptConfig {
                title: Some("New Folder / File".into()),
                placeholder: Some("Name…".into()),
                default: None,
                allow_empty: false,
                ..Default::default()
            },
            InputCallback::CreateFileEntry { dir },
        );
    }

    fn handle_rename_file(self: &Rc<Self>) {
        if self.archive_view.borrow().is_some() {
            self.show_notice("Exit the archive before renaming files".into());
            return;
        }
        let target = {
            let menu = self.menu.borrow();
            menu.selected.and_then(|i| menu.visible().get(i)).cloned()
        };
        let Some(Target::File(entry)) = target else {
            self.show_notice("Point at or select a file or folder first".into());
            return;
        };
        if entry.is_home {
            self.show_notice("Open a folder before renaming Home".into());
            return;
        }
        let Some(current_name) = entry.path.file_name().map(|n| n.to_string_lossy().into_owned())
        else {
            self.show_notice("Cannot rename this item".into());
            return;
        };
        let select_end = rename_selection_end(&current_name, entry.is_dir);
        let title = if entry.is_dir {
            "Rename Folder"
        } else {
            "Rename File"
        };
        self.open_input_prompt(
            config::InputPromptConfig {
                title: Some(title.into()),
                placeholder: Some("New name…".into()),
                default: Some(current_name),
                allow_empty: false,
                ..Default::default()
            },
            InputCallback::RenameFile { path: entry.path },
        );
        self.input.select_region(0, select_end);
        self.sync_input_snapshot();
        self.queue_dirty();
    }

    fn handle_rename_app(self: &Rc<Self>) {
        let target = {
            let menu = self.menu.borrow();
            menu.selected.and_then(|i| menu.visible().get(i)).cloned()
        };
        let Some(Target::App(app)) = target else {
            self.show_notice("Point at or select an app first".into());
            return;
        };
        let rename_mode = self.config.borrow().apps.rename_mode;
        let original_name = self
            .apps
            .borrow()
            .as_ref()
            .and_then(|list| list.iter().find(|a| a.id == app.id).map(|a| a.name.clone()))
            .unwrap_or_else(|| app.name.clone());
        let (title, placeholder, allow_empty) = match rename_mode {
            config::AppRenameMode::Alias => (
                "Rename App (empty = default)".to_owned(),
                format!("Default: {original_name}"),
                true,
            ),
            config::AppRenameMode::DesktopOverride => (
                "Rename App (.desktop)".to_owned(),
                "New app name…".to_owned(),
                false,
            ),
        };
        self.open_input_prompt(
            config::InputPromptConfig {
                title: Some(title),
                placeholder: Some(placeholder),
                default: Some(app.name),
                allow_empty,
                ..Default::default()
            },
            InputCallback::RenameApp {
                id: app.id,
                original_name,
                mode: rename_mode,
            },
        );
        self.input.select_region(0, -1);
        self.sync_input_snapshot();
        self.queue_dirty();
    }

    fn handle_toggle_favorite_file(self: &Rc<Self>) {
        if self.archive_view.borrow().is_some() {
            self.show_notice("Exit the archive before starring files".into());
            return;
        }
        let (target, at_root) = {
            let menu = self.menu.borrow();
            let favorite = self
                .hovered_favorite
                .get()
                .filter(|_| self.shows_favorites_with_menu(&menu))
                .and_then(|i| self.favorites.borrow().get(i).cloned())
                .map(Target::File);
            (
                favorite.or_else(|| menu.selected.and_then(|i| menu.visible().get(i)).cloned()),
                menu.query.is_empty(),
            )
        };
        let Some(Target::File(entry)) = target else {
            self.show_notice("Point at or select a file or folder first".into());
            return;
        };
        let store = self.store.clone();
        let mut next = self.config.borrow().clone();
        self.run_foreground_task(
            "Saving favorites…",
            move || {
                if entry.is_home || files::is_home_path(&entry.path) {
                    return Err("Home is already pinned first".into());
                }
                let key = config::normalize_favorite_path(&entry.path)
                    .ok_or("Cannot favorite this path")?;
                let favorites = &mut next.files.favorites;
                let existing_pos = favorites.iter().position(|fav| fav == &key).or_else(|| {
                    let canon = entry.path.canonicalize().ok()?;
                    favorites
                        .iter()
                        .position(|fav| Path::new(fav).canonicalize().ok().as_ref() == Some(&canon))
                });
                let label = entry.label();
                let notice = if let Some(pos) = existing_pos {
                    favorites.remove(pos);
                    format!("Removed {label} from favorites")
                } else {
                    if favorites.len() >= config::MAX_FAVORITE_FILES {
                        favorites.retain(|fav| Path::new(fav).exists());
                    }
                    if favorites.len() >= config::MAX_FAVORITE_FILES {
                        return Err(format!(
                            "You can have at most {} favorite folders/files",
                            config::MAX_FAVORITE_FILES
                        ));
                    }
                    favorites.push(key);
                    format!("Added {label} to favorites")
                };
                store.save_config(&next)?;
                Ok((next, notice))
            },
            move |p, result| match result {
                Ok((next, notice)) => {
                    p.config.replace(next);
                    if at_root {
                        p.pending_file_notice.replace(Some(notice));
                        p.filter();
                    } else {
                        p.reload_favorites(false);
                        p.refresh();
                        p.show_notice(notice);
                    }
                }
                Err(err) => {
                    p.refresh();
                    p.show_notice(err);
                }
            },
        );
    }

    fn handle_toggle_favorite_app(self: &Rc<Self>) {
        let target = {
            let menu = self.menu.borrow();
            menu.selected.and_then(|i| menu.visible().get(i)).cloned()
        };
        let Some(Target::App(app)) = target else {
            self.show_notice("Point at or select an app first".into());
            return;
        };
        let mut next = self.config.borrow().clone();
        let notice = if let Some(pos) = next.apps.favorites.iter().position(|id| id == &app.id) {
            next.apps.favorites.remove(pos);
            format!("Removed {} from favorites", app.name)
        } else {
            next.apps.favorites.push(app.id);
            format!("Added {} to favorites", app.name)
        };
        let store = self.store.clone();
        self.run_foreground_task(
            "Saving favorites…",
            move || {
                store.save_config(&next)?;
                Ok(next)
            },
            move |p, result| match result {
                Ok(next) => {
                    p.config.replace(next);
                    p.filter();
                    p.show_notice(notice);
                }
                Err(err) => {
                    p.refresh();
                    p.error(err);
                }
            },
        );
    }

    fn handle_file_clear_selection(self: &Rc<Self>) {
        let cleared_files = self.file_selection.borrow_mut().clear();
        let cleared_archive = self.archive_selection.borrow_mut().take().is_some();
        if cleared_files || cleared_archive {
            self.menu.borrow_mut().message = "Selection cleared".into();
            self.refresh();
        }
    }

    fn handle_file_delete(self: &Rc<Self>, query: &str) {
        if self.archive_view.borrow().is_some() {
            self.show_notice("Use Ctrl+X to cut items out of an archive".into());
            return;
        }
        if let Some(notice) = self.file_op_busy_notice() {
            self.show_notice(notice);
            return;
        }
        let paths = {
            let sel = self.file_selection.borrow();
            match sel.op {
                Some(FileMark::Delete | FileMark::Selected) if !sel.is_empty() => sel.paths.clone(),
                Some(FileMark::Copy | FileMark::Cut) if !sel.is_empty() => {
                    drop(sel);
                    self.show_notice(
                        "Mark files for deletion first, or unselect staged copy/move".into(),
                    );
                    return;
                }
                _ => {
                    drop(sel);
                    let focused = {
                        let menu = self.menu.borrow();
                        menu.selected.and_then(|i| menu.visible().get(i)).cloned()
                    };
                    match focused {
                        Some(Target::File(entry)) if !entry.is_home => vec![entry.path],
                        Some(Target::File(_)) => {
                            self.show_notice("Open a folder before deleting files".into());
                            return;
                        }
                        _ => {
                            self.show_notice("Select files to delete first".into());
                            return;
                        }
                    }
                }
            }
        };
        self.open_file_prompt(ActiveFilePrompt::ConfirmDelete {
            paths,
            saved_query: query.to_owned(),
        });
    }

    fn handle_file_archive(self: &Rc<Self>, query: &str) {
        if self.archive_view.borrow().is_some() {
            self.show_notice("Exit the archive before creating a new archive".into());
            return;
        }
        if let Some(notice) = self.file_op_busy_notice() {
            self.show_notice(notice);
            return;
        }
        let dest_dir = match files::current_folder(query) {
            Ok(Some(entry)) => entry.path,
            Ok(None) => {
                self.show_notice("Open a folder before archiving".into());
                return;
            }
            Err(err) => {
                self.error(err.to_string());
                return;
            }
        };

        let sources = {
            let sel = self.file_selection.borrow();
            match sel.op {
                Some(FileMark::Selected) if !sel.is_empty() => sel.paths.clone(),
                Some(FileMark::Copy | FileMark::Cut | FileMark::Delete) if !sel.is_empty() => {
                    drop(sel);
                    self.show_notice(
                        "Unselect staged copy, move, or delete items before archiving".into(),
                    );
                    return;
                }
                _ => {
                    drop(sel);
                    let focused = {
                        let menu = self.menu.borrow();
                        menu.selected.and_then(|i| menu.visible().get(i)).cloned()
                    };
                    match focused {
                        Some(Target::File(entry)) if !entry.is_home => vec![entry.path],
                        Some(Target::File(_)) => {
                            self.show_notice("Open a folder before archiving Home".into());
                            return;
                        }
                        _ => {
                            self.show_notice("Point at or select files to archive first".into());
                            return;
                        }
                    }
                }
            }
        };

        let saved_query = query.to_owned();
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let inspect =
                gio::spawn_blocking(move || archive::inspect_archive(&sources, &dest_dir))
                    .await
                    .expect("archive inspect worker");
            if p.op_gen.get() != op_id
                || p.menu.borrow().mode != Mode::Files
                || p.file_prompt.borrow().is_some()
                || p.input_prompt.borrow().is_some()
            {
                return;
            }
            if let Some(notice) = p.file_op_busy_notice() {
                p.show_notice(notice);
                return;
            }
            match inspect {
                Err(err) => p.error(err),
                Ok((valid_sources, canon_dest)) => {
                    p.open_file_prompt(ActiveFilePrompt::ArchiveFormat {
                        sources: valid_sources,
                        dest_dir: canon_dest,
                        saved_query,
                    });
                }
            }
        });
    }

    fn handle_file_extract(self: &Rc<Self>, file: files::FileEntry) {
        if let Some(notice) = self.file_op_busy_notice() {
            self.show_notice(notice);
            return;
        }
        let saved_query = self.input.text().to_string();
        let path = file.path.clone();
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let inspect = gio::spawn_blocking(move || archive::inspect_extract(&path))
                .await
                .expect("extract inspect worker");
            if p.op_gen.get() != op_id
                || p.menu.borrow().mode != Mode::Files
                || p.file_prompt.borrow().is_some()
                || p.input_prompt.borrow().is_some()
            {
                return;
            }
            if let Some(notice) = p.file_op_busy_notice() {
                p.show_notice(notice);
                return;
            }
            match inspect {
                Err(err) => p.error(err),
                Ok(info) => {
                    let mut entry = file;
                    entry.path = info.archive_path;
                    p.open_file_prompt(ActiveFilePrompt::ExtractArchive {
                        format: info.format,
                        file: entry,
                        dest_dir: info.dest_dir,
                        folder_stem: info.folder_stem,
                        encrypted: info.encrypted,
                        encrypted_headers: info.encrypted_headers,
                        saved_query,
                    });
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn open_archive_view(
        self: &Rc<Self>,
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        folder_stem: String,
        encrypted: bool,
        password: Option<Zeroizing<String>>,
        saved_query: String,
    ) {
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        let path_for_worker = archive_path.clone();
        let pw_for_worker = password.clone();
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let listed = gio::spawn_blocking(move || {
                archive::list_archive_entries(format, &path_for_worker, pw_for_worker.as_deref().map(String::as_str))
            })
            .await
            .expect("archive list worker");
            if p.op_gen.get() != op_id
                || p.menu.borrow().mode != Mode::Files
                || p.file_prompt.borrow().is_some()
                || p.input_prompt.borrow().is_some()
            {
                return;
            }
            match listed {
                Err(err) => {
                    p.restore_files_query(&saved_query);
                    p.error(err);
                }
                Ok(entries) => {
                    p.hover_position.set(None);
                    p.scroll.borrow_mut().reset();
                    p.motion.borrow_mut().kick_nav(1.0, p.animate.get());
                    p.archive_view.replace(Some(ActiveArchiveView {
                        format,
                        archive_path,
                        dest_dir,
                        folder_stem,
                        encrypted,
                        password,
                        entries,
                        subdir: String::new(),
                        saved_query,
                    }));
                    p.menu.borrow_mut().query.clear();
                    p.set_input("");
                    p.filter();
                }
            }
        });
    }

    fn handle_file_paste(self: &Rc<Self>, query: &str) {
        if self.archive_view.borrow().is_some() {
            self.show_notice("Exit the archive before pasting".into());
            return;
        }
        if let Some(notice) = self.file_op_busy_notice() {
            self.show_notice(notice);
            return;
        }
        let dest_dir = match files::current_folder(query) {
            Ok(Some(entry)) => entry.path,
            Ok(None) => {
                self.show_notice("Open a destination folder before pasting".into());
                return;
            }
            Err(err) => {
                self.error(err.to_string());
                return;
            }
        };

        // Check if items were copied or cut from an opened archive.
        let staged_archive = {
            let guard = self.archive_selection.borrow();
            guard.as_ref().and_then(|sel| {
                if sel.is_empty() {
                    return None;
                }
                match sel.op {
                    FileMark::Copy => Some((
                        sel.format,
                        sel.archive_path.clone(),
                        sel.members.clone(),
                        false,
                        sel.encrypted,
                        sel.password.clone(),
                    )),
                    FileMark::Cut => Some((
                        sel.format,
                        sel.archive_path.clone(),
                        sel.members.clone(),
                        true,
                        sel.encrypted,
                        sel.password.clone(),
                    )),
                    _ => None,
                }
            })
        };
        if let Some((format, archive_path, members, cut, encrypted, password)) = staged_archive {
            let saved_query = query.to_owned();
            if encrypted && password.is_none() {
                {
                    let mut menu = self.menu.borrow_mut();
                    menu.title.clear();
                    menu.query = saved_query;
                }
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some("Archive Password".into()),
                        placeholder: Some("Archive password…".into()),
                        default: None,
                        password: true,
                        allow_empty: false,
                        ..Default::default()
                    },
                    InputCallback::ExtractMembersPassword {
                        format,
                        archive_path,
                        dest_dir,
                        members,
                        cut,
                    },
                );
            } else {
                self.start_file_extract_members(
                    format,
                    archive_path,
                    dest_dir,
                    members,
                    cut,
                    password.as_deref().map(String::as_str),
                    saved_query,
                );
            }
            return;
        }
        if self
            .archive_selection
            .borrow()
            .as_ref()
            .is_some_and(|s| !s.is_empty() && s.op == FileMark::Selected)
        {
            self.show_notice("Copy or cut selected archive items before pasting".into());
            return;
        }

        let (kind, sources) = {
            let sel = self.file_selection.borrow();
            if sel.is_empty() {
                drop(sel);
                self.show_notice("Nothing staged to paste".into());
                return;
            }
            match sel.op {
                Some(FileMark::Copy) => (TransferKind::Copy, sel.paths.clone()),
                Some(FileMark::Cut) => (TransferKind::Move, sel.paths.clone()),
                Some(FileMark::Selected) => {
                    drop(sel);
                    self.show_notice("Copy or cut selected files before pasting".into());
                    return;
                }
                Some(FileMark::Delete | FileMark::Favorite) | None => {
                    drop(sel);
                    self.show_notice("Files are marked for delete, not copy/move".into());
                    return;
                }
            }
        };

        let saved_query = query.to_owned();
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let inspect = gio::spawn_blocking(move || {
                file_ops::inspect_paste(kind, &sources, &dest_dir)
            })
            .await
            .expect("paste inspect worker");
            if p.op_gen.get() != op_id
                || p.menu.borrow().mode != Mode::Files
                || p.file_prompt.borrow().is_some()
            {
                return;
            }
            if let Some(notice) = p.file_op_busy_notice() {
                p.show_notice(notice);
                return;
            }
            match inspect {
                Err(err) => p.error(err),
                Ok(plan) => {
                    if plan.valid_sources.is_empty() {
                        p.file_selection.borrow_mut().clear();
                        let msg = if plan.skipped_same_dir > 0 {
                            "Already in this folder".into()
                        } else if plan.missing_sources > 0 {
                            "Staged files no longer exist".into()
                        } else {
                            "Nothing to paste".into()
                        };
                        p.menu.borrow_mut().message = msg;
                        p.refresh();
                    } else if !plan.conflicts.is_empty() {
                        p.open_file_prompt(ActiveFilePrompt::PasteConflict {
                            kind,
                            sources: plan.valid_sources,
                            dest_dir: plan.dest_dir,
                            conflicts: plan.conflicts,
                            has_dir_conflict: plan.has_dir_conflict,
                            saved_query,
                        });
                    } else {
                        p.start_file_transfer(
                            kind,
                            plan.valid_sources,
                            plan.dest_dir,
                            ConflictPolicy::Rename,
                            saved_query,
                        );
                    }
                }
            }
        });
    }

    fn open_file_prompt(self: &Rc<Self>, prompt: ActiveFilePrompt) {
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.thumb_grab.set(None);
        self.file_prompt.replace(Some(prompt));
        self.menu.borrow_mut().query.clear();
        self.set_input("");
        self.filter();
    }

    fn close_file_prompt(self: &Rc<Self>) {
        let Some(prompt) = self.file_prompt.borrow_mut().take() else {
            return;
        };
        let saved_query = prompt.saved_query().to_owned();
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        {
            let mut menu = self.menu.borrow_mut();
            menu.title.clear();
            menu.query = saved_query.clone();
        }
        self.set_input(&saved_query);
        self.filter();
    }

    fn handle_file_prompt_action(self: &Rc<Self>, action: FilePromptAction) {
        let Some(prompt) = self.file_prompt.borrow_mut().take() else {
            return;
        };
        match (prompt, action) {
            (
                ActiveFilePrompt::ConfirmDelete { saved_query, .. },
                FilePromptAction::CancelDelete,
            )
            | (
                ActiveFilePrompt::PasteConflict { saved_query, .. },
                FilePromptAction::CancelPaste,
            )
            | (
                ActiveFilePrompt::CreateEntryKind { saved_query, .. },
                FilePromptAction::CancelCreate,
            )
            | (
                ActiveFilePrompt::ArchiveFormat { saved_query, .. },
                FilePromptAction::CancelArchive,
            )
            | (
                ActiveFilePrompt::ArchiveEncryption { saved_query, .. },
                FilePromptAction::CancelArchiveEncryption,
            )
            | (
                ActiveFilePrompt::ExtractArchive { saved_query, .. },
                FilePromptAction::CancelExtract,
            )
            | (
                ActiveFilePrompt::ExtractArchiveItem { saved_query, .. },
                FilePromptAction::CancelExtract,
            ) => {
                self.restore_files_query(&saved_query);
            }
            (
                ActiveFilePrompt::ExtractArchive {
                    format,
                    file,
                    dest_dir,
                    folder_stem,
                    encrypted,
                    encrypted_headers,
                    saved_query,
                },
                FilePromptAction::OpenArchive,
            ) => {
                if encrypted_headers {
                    {
                        let mut menu = self.menu.borrow_mut();
                        menu.title.clear();
                        menu.query = saved_query;
                    }
                    self.open_input_prompt(
                        config::InputPromptConfig {
                            title: Some("Archive Password".into()),
                            placeholder: Some("Archive password…".into()),
                            default: None,
                            password: true,
                            allow_empty: false,
                            ..Default::default()
                        },
                        InputCallback::OpenArchivePassword {
                            format,
                            archive_path: file.path,
                            dest_dir,
                            folder_stem,
                            encrypted,
                        },
                    );
                } else {
                    self.open_archive_view(
                        format,
                        file.path,
                        dest_dir,
                        folder_stem,
                        encrypted,
                        None,
                        saved_query,
                    );
                }
            }
            (
                ActiveFilePrompt::ExtractArchive {
                    format,
                    file,
                    dest_dir,
                    encrypted,
                    saved_query,
                    ..
                },
                FilePromptAction::ExtractSubfolder | FilePromptAction::ExtractHere,
            ) => {
                let target = if matches!(action, FilePromptAction::ExtractSubfolder) {
                    ExtractTarget::Subfolder
                } else {
                    ExtractTarget::Here
                };
                if encrypted {
                    {
                        let mut menu = self.menu.borrow_mut();
                        menu.title.clear();
                        menu.query = saved_query;
                    }
                    self.open_input_prompt(
                        config::InputPromptConfig {
                            title: Some("Archive Password".into()),
                            placeholder: Some("Archive password…".into()),
                            default: None,
                            password: true,
                            allow_empty: false,
                            ..Default::default()
                        },
                        InputCallback::ExtractArchivePassword {
                            format,
                            archive_path: file.path,
                            dest_dir,
                            target,
                        },
                    );
                } else {
                    self.start_file_extract(format, file.path, dest_dir, target, None, saved_query);
                }
            }
            (
                ActiveFilePrompt::ExtractArchiveItem {
                    format,
                    archive_path,
                    dest_dir,
                    encrypted,
                    password,
                    member_path,
                    archive_saved_query,
                    ..
                },
                FilePromptAction::ExtractSelectedItem,
            ) => {
                self.archive_view.replace(None);
                if encrypted && password.is_none() {
                    {
                        let mut menu = self.menu.borrow_mut();
                        menu.title.clear();
                        menu.query = archive_saved_query;
                    }
                    self.open_input_prompt(
                        config::InputPromptConfig {
                            title: Some("Archive Password".into()),
                            placeholder: Some("Archive password…".into()),
                            default: None,
                            password: true,
                            allow_empty: false,
                            ..Default::default()
                        },
                        InputCallback::ExtractMembersPassword {
                            format,
                            archive_path,
                            dest_dir,
                            members: vec![member_path],
                            cut: false,
                        },
                    );
                } else {
                    self.start_file_extract_members(
                        format,
                        archive_path,
                        dest_dir,
                        vec![member_path],
                        false,
                        password.as_deref().map(String::as_str),
                        archive_saved_query,
                    );
                }
            }
            (
                ActiveFilePrompt::ExtractArchiveItem {
                    format,
                    archive_path,
                    dest_dir,
                    encrypted,
                    password,
                    archive_saved_query,
                    ..
                },
                FilePromptAction::ExtractSubfolder | FilePromptAction::ExtractHere,
            ) => {
                self.archive_view.replace(None);
                let target = if matches!(action, FilePromptAction::ExtractSubfolder) {
                    ExtractTarget::Subfolder
                } else {
                    ExtractTarget::Here
                };
                if encrypted && password.is_none() {
                    {
                        let mut menu = self.menu.borrow_mut();
                        menu.title.clear();
                        menu.query = archive_saved_query;
                    }
                    self.open_input_prompt(
                        config::InputPromptConfig {
                            title: Some("Archive Password".into()),
                            placeholder: Some("Archive password…".into()),
                            default: None,
                            password: true,
                            allow_empty: false,
                            ..Default::default()
                        },
                        InputCallback::ExtractArchivePassword {
                            format,
                            archive_path,
                            dest_dir,
                            target,
                        },
                    );
                } else {
                    self.start_file_extract(
                        format,
                        archive_path,
                        dest_dir,
                        target,
                        password.as_deref().map(String::as_str),
                        archive_saved_query,
                    );
                }
            }
            (
                ActiveFilePrompt::ArchiveFormat {
                    sources,
                    dest_dir,
                    saved_query,
                },
                FilePromptAction::ArchiveTarGz
                | FilePromptAction::ArchiveZip
                | FilePromptAction::ArchiveSevenZ,
            ) => {
                let format = match action {
                    FilePromptAction::ArchiveTarGz => ArchiveFormat::TarGz,
                    FilePromptAction::ArchiveZip => ArchiveFormat::Zip,
                    _ => ArchiveFormat::SevenZ,
                };
                if format.supports_encryption() {
                    self.open_file_prompt(ActiveFilePrompt::ArchiveEncryption {
                        format,
                        sources,
                        dest_dir,
                        saved_query,
                    });
                } else {
                    {
                        let mut menu = self.menu.borrow_mut();
                        menu.title.clear();
                        menu.query = saved_query;
                    }
                    self.open_input_prompt(
                        config::InputPromptConfig {
                            title: Some(format!("Archive Name ({})", format.extension())),
                            placeholder: Some("Archive name…".into()),
                            default: None,
                            allow_empty: false,
                            ..Default::default()
                        },
                        InputCallback::CreateArchive {
                            format,
                            sources,
                            dest_dir,
                            encrypted: false,
                        },
                    );
                }
            }
            (
                ActiveFilePrompt::ArchiveEncryption {
                    format,
                    sources,
                    dest_dir,
                    saved_query,
                },
                FilePromptAction::ArchiveNoEncryption | FilePromptAction::ArchiveEncrypt,
            ) => {
                let encrypted = matches!(action, FilePromptAction::ArchiveEncrypt);
                {
                    let mut menu = self.menu.borrow_mut();
                    menu.title.clear();
                    menu.query = saved_query;
                }
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some(format!("Archive Name ({})", format.extension())),
                        placeholder: Some("Archive name…".into()),
                        default: None,
                        allow_empty: false,
                        ..Default::default()
                    },
                    InputCallback::CreateArchive {
                        format,
                        sources,
                        dest_dir,
                        encrypted,
                    },
                );
            }
            (
                ActiveFilePrompt::CreateEntryKind {
                    dir,
                    name,
                    saved_query,
                },
                FilePromptAction::CreateFile,
            ) => match file_ops::create_file_entry(&dir, &name) {
                Ok(_) => {
                    self.pending_file_notice
                        .replace(Some(format!("Created file {name}")));
                    self.restore_files_query(&saved_query);
                }
                Err(err) => {
                    eprintln!("ReCircles: {err}");
                    self.pending_file_notice.replace(Some(err));
                    self.restore_files_query(&saved_query);
                }
            },
            (
                ActiveFilePrompt::CreateEntryKind {
                    dir,
                    name,
                    saved_query,
                },
                FilePromptAction::CreateFolder,
            ) => match file_ops::create_dir_entry(&dir, &name) {
                Ok(_) => {
                    self.pending_file_notice
                        .replace(Some(format!("Created folder {name}")));
                    self.restore_files_query(&saved_query);
                }
                Err(err) => {
                    eprintln!("ReCircles: {err}");
                    self.pending_file_notice.replace(Some(err));
                    self.restore_files_query(&saved_query);
                }
            },
            (
                ActiveFilePrompt::ConfirmDelete { paths, saved_query },
                FilePromptAction::TrashDelete,
            ) => {
                self.start_file_delete(DeleteKind::Trash, paths, saved_query);
            }
            (
                ActiveFilePrompt::ConfirmDelete { paths, saved_query },
                FilePromptAction::PermanentDelete,
            ) => {
                self.start_file_delete(DeleteKind::Permanent, paths, saved_query);
            }
            (
                ActiveFilePrompt::PasteConflict {
                    kind,
                    sources,
                    dest_dir,
                    saved_query,
                    ..
                },
                FilePromptAction::RenamePaste,
            ) => {
                self.start_file_transfer(
                    kind,
                    sources,
                    dest_dir,
                    ConflictPolicy::Rename,
                    saved_query,
                );
            }
            (
                ActiveFilePrompt::PasteConflict {
                    kind,
                    sources,
                    dest_dir,
                    saved_query,
                    ..
                },
                FilePromptAction::MergeOverwritePaste,
            ) => {
                self.start_file_transfer(
                    kind,
                    sources,
                    dest_dir,
                    ConflictPolicy::MergeOverwrite,
                    saved_query,
                );
            }
            (prompt, _) => {
                self.restore_files_query(prompt.saved_query());
            }
        }
    }

    fn restore_files_query(self: &Rc<Self>, saved_query: &str) {
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        {
            let mut menu = self.menu.borrow_mut();
            menu.title.clear();
            menu.query = saved_query.to_owned();
        }
        self.set_input(saved_query);
        self.filter();
    }

    fn spawn_file_op_poll_timer(self: &Rc<Self>) {
        let poll_gen = self.file_op_poll_gen.get().wrapping_add(1);
        self.file_op_poll_gen.set(poll_gen);
        let p = self.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if p.file_op_poll_gen.get() != poll_gen {
                return glib::ControlFlow::Break;
            }
            if p.poll_file_op() {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    /// Recheck the worker at the point of use as well as on the periodic timer.
    fn poll_file_op(self: &Rc<Self>) -> bool {
        let poll = {
            let mut guard = self.file_op.borrow_mut();
            match guard.as_mut() {
                Some(op) => op.poll(),
                None => return false,
            }
        };
        match poll {
            PollResult::Unchanged => true,
            PollResult::Updated { notifier_changed } => {
                if self.shows_launcher_progress() {
                    let frac = self
                        .file_op
                        .borrow()
                        .as_ref()
                        .and_then(|op| op.progress_display().0);
                    let animate = self.animate.get();
                    let moving = self.motion.borrow_mut().set_progress(true, frac, animate);
                    if notifier_changed {
                        self.painted_bounds.set(None);
                        self.sync_windowed_grid_dimensions();
                        self.refresh();
                    } else {
                        self.redraw(moving);
                    }
                } else if notifier_changed {
                    self.bubble_rect.set(None);
                    self.painted_bounds.set(None);
                    self.sync_windowed_grid_dimensions();
                    self.refresh();
                }
                true
            }
            PollResult::Finished { summary, notifier } => {
                self.complete_file_op(summary, notifier != OpNotifier::Janodi);
                false
            }
            PollResult::Lost { summary, .. } => {
                self.complete_file_op(summary, true);
                false
            }
        }
    }

    fn file_op_busy_notice(self: &Rc<Self>) -> Option<String> {
        if !self.poll_file_op() {
            return None;
        }
        let guard = self.file_op.borrow();
        let op = guard.as_ref()?;
        Some(if op.is_cancelling() {
            format!("Cancelling {}", op.title)
        } else {
            format!("In progress: {}", op.title)
        })
    }

    fn complete_file_op(self: &Rc<Self>, summary: String, show_in_launcher: bool) {
        self.file_op_poll_gen
            .set(self.file_op_poll_gen.get().wrapping_add(1));
        self.file_op.replace(None);
        self.bubble_rect.set(None);
        self.progress_view.set(false);
        let animate = self.animate.get();
        let _ = self.motion.borrow_mut().set_progress(false, None, animate);
        self.painted_bounds.set(None);
        self.sync_windowed_grid_dimensions();

        let in_files = self.menu.borrow().mode == Mode::Files && self.file_prompt.borrow().is_none();
        if in_files {
            if show_in_launcher {
                self.pending_file_notice.replace(Some(summary));
            }
            self.filter();
        } else {
            if show_in_launcher {
                self.show_notice(summary);
            }
            self.refresh();
        }
    }

    fn launch_file_op(
        self: &Rc<Self>,
        title: String,
        accent: ring::Rgb,
        prefer_bytes: bool,
        action: OpAction,
        saved_query: String,
    ) {
        self.launch_file_op_with_secret(title, accent, prefer_bytes, action, None, saved_query);
    }

    fn launch_file_op_with_secret(
        self: &Rc<Self>,
        title: String,
        accent: ring::Rgb,
        prefer_bytes: bool,
        action: OpAction,
        secret: Option<&str>,
        saved_query: String,
    ) {
        if let Some(notice) = self.file_op_busy_notice() {
            self.restore_files_query(&saved_query);
            self.show_notice(notice);
            return;
        }
        let notifier = if notifications::janodi_is_notification_daemon() {
            OpNotifier::Janodi
        } else {
            OpNotifier::Launcher
        };
        let spec = OpSpec {
            id: file_op_host::generate_op_id(),
            title,
            accent: [accent.0, accent.1, accent.2],
            prefer_bytes,
            notifier,
            action,
        };
        match file_op_host::spawn_operation_with_secret(&spec, secret) {
            Ok(op) => {
                self.file_selection.borrow_mut().clear();
                self.archive_selection.replace(None);
                let shows_bubble = op.shows_bubble();
                self.file_op.replace(Some(op));
                self.progress_view.set(false);
                self.spawn_file_op_poll_timer();
                if shows_bubble {
                    self.painted_bounds.set(None);
                    self.sync_windowed_grid_dimensions();
                }
                self.restore_files_query(&saved_query);
            }
            Err(err) => {
                self.restore_files_query(&saved_query);
                self.error(err);
            }
        }
    }

    fn start_file_transfer(
        self: &Rc<Self>,
        kind: TransferKind,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        policy: ConflictPolicy,
        saved_query: String,
    ) {
        let count = sources.len();
        let unit = if count == 1 { "item" } else { "items" };
        let title = match kind {
            TransferKind::Copy => format!("Copying {count} {unit}"),
            TransferKind::Move => format!("Moving {count} {unit}"),
        };
        let palette = self.palette.get();
        let accent = match kind {
            TransferKind::Copy => palette.accent_wifi,
            TransferKind::Move => palette.accent_apps,
        };
        self.launch_file_op(
            title,
            accent,
            true,
            OpAction::Paste {
                transfer: kind,
                sources,
                dest_dir,
                policy,
            },
            saved_query,
        );
    }

    fn start_file_delete(
        self: &Rc<Self>,
        kind: DeleteKind,
        paths: Vec<PathBuf>,
        saved_query: String,
    ) {
        let count = paths.len();
        let unit = if count == 1 { "item" } else { "items" };
        let title = match kind {
            DeleteKind::Trash => format!("Moving {count} {unit} to Trash"),
            DeleteKind::Permanent => format!("Deleting {count} {unit}"),
        };
        let palette = self.palette.get();
        let accent = match kind {
            DeleteKind::Trash => palette.accent_files,
            DeleteKind::Permanent => palette.accent_windows,
        };
        self.launch_file_op(
            title,
            accent,
            matches!(kind, DeleteKind::Trash),
            OpAction::Delete {
                delete: kind,
                paths,
            },
            saved_query,
        );
    }

    fn start_file_archive(
        self: &Rc<Self>,
        format: ArchiveFormat,
        sources: Vec<PathBuf>,
        dest_path: PathBuf,
        password: Option<&str>,
        saved_query: String,
    ) {
        let count = sources.len();
        let unit = if count == 1 { "item" } else { "items" };
        let title = format!("Archiving {count} {unit}");
        let accent = self.palette.get().accent_files;
        self.launch_file_op_with_secret(
            title,
            accent,
            true,
            OpAction::Archive {
                format,
                sources,
                dest_path,
                encrypted: password.is_some(),
            },
            password,
            saved_query,
        );
    }

    fn start_file_extract(
        self: &Rc<Self>,
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        target: ExtractTarget,
        password: Option<&str>,
        saved_query: String,
    ) {
        let name = archive_path
            .file_name()
            .unwrap_or(archive_path.as_os_str())
            .to_string_lossy();
        let title = format!("Extracting \"{name}\"");
        let accent = self.palette.get().accent_files;
        self.launch_file_op_with_secret(
            title,
            accent,
            true,
            OpAction::Extract {
                format,
                archive_path,
                dest_dir,
                target,
                encrypted: password.is_some(),
            },
            password,
            saved_query,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn start_file_extract_members(
        self: &Rc<Self>,
        format: ArchiveFormat,
        archive_path: PathBuf,
        dest_dir: PathBuf,
        members: Vec<String>,
        cut: bool,
        password: Option<&str>,
        saved_query: String,
    ) {
        let count = members.len();
        let unit = if count == 1 { "item" } else { "items" };
        let verb = if cut { "Moving" } else { "Extracting" };
        let title = format!("{verb} {count} {unit}");
        let palette = self.palette.get();
        let accent = if cut {
            palette.accent_apps
        } else {
            palette.accent_wifi
        };
        self.launch_file_op_with_secret(
            title,
            accent,
            true,
            OpAction::ExtractMembers {
                format,
                archive_path,
                dest_dir,
                members,
                cut,
                encrypted: password.is_some(),
            },
            password,
            saved_query,
        );
    }

    fn finish_file_choice(self: &Rc<Self>, paths: &[PathBuf]) {
        use std::{io::Write, os::unix::ffi::OsStrExt};
        let mut out = std::io::stdout().lock();
        let mut write_paths = || -> std::io::Result<()> {
            for path in paths {
                out.write_all(path.as_os_str().as_bytes())?;
                out.write_all(&[0])?;
            }
            out.flush()
        };
        if let Err(err) = write_paths() {
            self.error(err.to_string());
        } else {
            self.request_close();
        }
    }

    fn activate(self: &Rc<Self>, index: usize, secondary: bool) {
        if self.file_search_pending(self.menu.borrow().mode) || self.custom_loading.get() {
            return;
        }
        if self.pick_files && self.menu.borrow().mode == Mode::Files {
            let file = match self.menu.borrow().visible().get(index) {
                Some(Target::File(file)) => Some(file.clone()),
                _ => None,
            };
            if secondary {
                if let Some(file) = file.filter(|f| !f.is_dir) {
                    let n = self.file_selection.borrow_mut().toggle_item(file.path);
                    self.show_file_selection_message(FileMark::Selected, n);
                }
                return;
            }
            let mut paths = self.file_selection.borrow().paths.clone();
            if file.as_ref().is_some_and(|f| f.is_dir) {
                paths.clear();
            } else if paths.is_empty()
                && let Some(file) = file
            {
                paths.push(file.path);
            }
            if !paths.is_empty() {
                self.finish_file_choice(&paths);
                return;
            }
        }
        let Some(target) = self.menu.borrow().visible().get(index).cloned() else {
            return;
        };
        if let Target::Mode(mode) = target {
            if !secondary {
                self.enter(mode);
            }
            return;
        }
        if let Target::HomeEntry(entry) = target {
            if !secondary {
                if let Some(mode) = entry.builtin {
                    self.enter(mode);
                } else {
                    self.enter_custom(&entry.name);
                }
            }
            return;
        }
        if let Target::CustomItem(item) = target {
            let Some(action) = item.action(secondary) else {
                return;
            };
            self.dispatch_custom_action(&item.label, action);
            return;
        }
        if let Target::Wifi(item) = target {
            if self.busy_message.borrow().is_some() {
                return;
            }
            let action = if secondary {
                item.secondary_action
            } else {
                Some(item.action)
            };
            if let Some(action) = action {
                self.handle_wifi_action(action);
            }
            return;
        }
        if let Target::Bluetooth(item) = target {
            if self.busy_message.borrow().is_some() {
                return;
            }
            let action = if secondary {
                item.secondary_action
            } else {
                Some(item.action)
            };
            if let Some(action) = action {
                self.handle_bluetooth_action(action);
            }
            return;
        }
        if let Target::Notification(item) = target {
            if !secondary {
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.open_notification.replace(Some(item));
                self.filter();
            }
            return;
        }
        if let Target::NotificationPrompt(item) = target {
            if !secondary {
                self.handle_notification_prompt_action(item.action);
            }
            return;
        }
        if let Target::Clipboard(entry) = target {
            if self.clipboard_loading.get() {
                return;
            }
            match entry {
                ClipboardEntry::Item(item) => {
                    if secondary {
                        self.load_clipboard(Some(ClipboardEdit::Delete(vec![item.id])));
                    } else if self.windowed.get() {
                        match clipboard::copy_to_clipboard(&item.id) {
                            Ok(()) => self.show_notice("Copied to clipboard".into()),
                            Err(err) => self.error(err),
                        }
                    } else {
                        self.launch_and_quit(|| clipboard::copy_to_clipboard(&item.id));
                    }
                }
                ClipboardEntry::ConfirmDelete { .. } => {
                    if !secondary {
                        self.finish_clipboard_prompt(true);
                    }
                }
                ClipboardEntry::CancelDelete => {
                    if !secondary {
                        self.finish_clipboard_prompt(false);
                    }
                }
            }
            return;
        }
        if let Target::Settings(item) = target {
            let action = if secondary {
                item.secondary_action
            } else {
                Some(item.action)
            };
            if let Some(action) = action {
                self.handle_settings_action(action);
            }
            return;
        }
        if let Target::FilePrompt(item) = target {
            if !secondary {
                self.handle_file_prompt_action(item.action);
            }
            return;
        }
        if secondary && !matches!(target, Target::File(_)) {
            return;
        }
        if self.archive_view.borrow().is_some()
            && let Target::File(ref file) = target
        {
            if secondary {
                return;
            }
            if file.is_dir {
                if let Some(view) = self.archive_view.borrow_mut().as_mut() {
                    view.subdir = file.path.to_string_lossy().into_owned();
                }
                self.hover_position.set(None);
                self.scroll.borrow_mut().reset();
                self.motion.borrow_mut().kick_nav(1.0, self.animate.get());
                self.menu.borrow_mut().query.clear();
                self.set_input("");
                self.filter();
            } else {
                let prompt = {
                    let guard = self.archive_view.borrow();
                    guard.as_ref().map(|view| ActiveFilePrompt::ExtractArchiveItem {
                        format: view.format,
                        archive_path: view.archive_path.clone(),
                        dest_dir: view.dest_dir.clone(),
                        folder_stem: view.folder_stem.clone(),
                        encrypted: view.encrypted,
                        password: view.password.clone(),
                        member_path: file.path.to_string_lossy().into_owned(),
                        member_label: file.label(),
                        archive_saved_query: view.saved_query.clone(),
                        saved_query: self.input.text().to_string(),
                    })
                };
                if let Some(prompt) = prompt {
                    self.open_file_prompt(prompt);
                }
            }
            return;
        }
        if let Target::File(ref file) = target
            && !secondary
            && file.is_dir
        {
            if let Some(path) = &file.completion {
                self.open_folder_path(path);
            } else {
                self.error("This folder's path cannot be entered as text".into());
            }
            return;
        }
        if let Target::File(ref file) = target
            && !secondary
            && !file.is_dir
            && archive::ArchiveFormat::from_path(&file.path).is_some()
        {
            self.handle_file_extract(file.clone());
            return;
        }
        self.launch_and_quit(|| match target {
            Target::File(f) => {
                files::open(&f, secondary && !f.is_dir, &mut self.history.borrow_mut())
                    .map_err(|e| e.to_string())
            }
            Target::App(a) => a.launch().map(|()| {
                if let Err(e) = self.history.borrow_mut().record_app(&a.id) {
                    eprintln!("ReCircles: could not save app usage: {e}");
                }
            }),
            Target::Window(w) => w.focus(),
            Target::Mode(_)
            | Target::HomeEntry(_)
            | Target::CustomItem(_)
            | Target::FilePrompt(_)
            | Target::Wifi(_)
            | Target::Bluetooth(_)
            | Target::Notification(_)
            | Target::NotificationPrompt(_)
            | Target::Clipboard(_)
            | Target::Settings(_) => unreachable!(),
        });
    }

    fn run_modal_dialog<T>(&self, f: impl FnOnce() -> T) -> T {
        if self.windowed.get() {
            let result = f();
            self.input.grab_focus();
            self.queue_dirty();
            return result;
        }
        let win = self.current_window();
        win.hide();
        if let Some(display) = gdk::Display::default() {
            display.sync();
        }
        let result = f();
        win.show();
        self.input.grab_focus();
        self.queue_dirty();
        result
    }

    fn set_busy(&self, message: Option<String>) {
        self.busy_message.replace(message);
        self.queue_dirty();
    }

    fn run_foreground_task<T: Send + 'static>(
        self: &Rc<Self>,
        status: &'static str,
        task: impl FnOnce() -> Result<T, String> + Send + 'static,
        finish: impl FnOnce(&Rc<Self>, Result<T, String>) + 'static,
    ) {
        if self.foreground_task_active.replace(true) {
            return;
        }
        self.refresh();

        let context = glib::MainContext::default();
        let p = self.clone();
        let reveal = context.spawn_local(async move {
            glib::timeout_future(Duration::from_millis(500)).await;
            p.foreground_loading.set(Some(status));
            p.refresh();
        });
        let p = self.clone();
        context.spawn_local(async move {
            let result = gio::spawn_blocking(task)
                .await
                .unwrap_or_else(|_| Err("The operation could not complete.".into()));
            reveal.abort();
            p.foreground_loading.set(None);
            p.foreground_task_active.set(false);
            finish(&p, result);
            if p.close_after_foreground_task.replace(false) {
                p.request_close();
            }
        });
    }

    fn show_notice(&self, message: String) {
        self.menu.borrow_mut().message = message;
        self.queue_dirty();
    }

    fn push_settings_view(self: &Rc<Self>, view: SettingsView) {
        self.settings_stack.borrow_mut().push(view);
        self.key_capture.set(None);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        self.menu.borrow_mut().query.clear();
        self.set_input("");
        self.filter();
    }

    fn pop_settings_view(self: &Rc<Self>) -> bool {
        let popped = {
            let mut stack = self.settings_stack.borrow_mut();
            if stack.len() > 1 {
                stack.pop();
                true
            } else {
                false
            }
        };
        if popped {
            self.key_capture.set(None);
            self.hover_position.set(None);
            self.scroll.borrow_mut().reset();
            self.back_stack.borrow_mut().clear();
            self.menu.borrow_mut().query.clear();
            self.set_input("");
            self.filter();
        }
        popped
    }

    fn mutate_settings_config(
        self: &Rc<Self>,
        mutate: impl FnOnce(&mut AppConfig),
        notice: String,
    ) {
        self.mutate_settings_config_then(mutate, notice, |_| {});
    }

    fn mutate_settings_config_then(
        self: &Rc<Self>,
        mutate: impl FnOnce(&mut AppConfig),
        notice: String,
        after_save: impl FnOnce(&Rc<Self>) + 'static,
    ) {
        let mut next = self.config.borrow().clone();
        mutate(&mut next);
        self.save_settings_config(next, notice, after_save);
    }

    fn save_settings_config(
        self: &Rc<Self>,
        next: AppConfig,
        notice: String,
        after_save: impl FnOnce(&Rc<Self>) + 'static,
    ) {
        let store = self.store.clone();
        self.run_foreground_task(
            "Saving settings…",
            move || SavedConfig::write(&store, next),
            move |p, result| match result {
                Ok(saved) => {
                    p.apply_saved_config(saved);
                    p.filter();
                    after_save(p);
                    p.show_notice(notice);
                }
                Err(err) => {
                    p.refresh();
                    p.show_notice(err);
                }
            },
        );
    }

    fn restore_settings_list(self: &Rc<Self>, first: usize, selected: Option<usize>) {
        let mut menu = self.menu.borrow_mut();
        if menu.uses_list() {
            menu.scroll_list_to(first);
            menu.selected = selected.filter(|&i| i < menu.visible().len());
            drop(menu);
            self.refresh();
        }
    }

    fn add_keybind_spec(self: &Rc<Self>, field: KeybindField, spec: String) {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            self.show_notice("Keybind cannot be empty".into());
            return;
        }
        let mut next = self.config.borrow().clone();
        let list = &mut field.get_mut(&mut next.keybinds).0;
        if list.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
            self.show_notice(format!("{trimmed} is already bound to {}", field.label()));
            return;
        }
        list.push(trimmed.to_owned());
        self.save_settings_config(next, format!("Added {trimmed} to {}", field.label()), |_| {});
    }

    fn handle_key_capture(
        self: &Rc<Self>,
        field: KeybindField,
        event: &gdk::EventKey,
    ) -> glib::Propagation {
        if event.is_modifier() {
            return glib::Propagation::Stop;
        }
        let mods = event.state()
            & (gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::SHIFT_MASK
                | gdk::ModifierType::MOD1_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK);
        if event.keyval() == key::Escape && mods.is_empty() {
            self.key_capture.set(None);
            self.show_notice("Key capture cancelled".into());
            return glib::Propagation::Stop;
        }
        self.key_capture.set(None);
        if let Some(spec) = settings::format_key_event(event) {
            self.add_keybind_spec(field, spec);
        } else {
            self.show_notice("Unsupported key".into());
        }
        glib::Propagation::Stop
    }

    fn browse_icon_dialog(&self) -> Option<String> {
        self.run_modal_dialog(|| {
            let dialog = gtk::FileChooserDialog::with_buttons(
                Some("Choose Menu Icon"),
                None::<&gtk::Window>,
                gtk::FileChooserAction::Open,
                &[
                    ("Cancel", gtk::ResponseType::Cancel),
                    ("Open", gtk::ResponseType::Accept),
                ],
            );
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Images"));
            filter.add_pixbuf_formats();
            dialog.add_filter(filter);
            let response = dialog.run();
            let chosen = if response == gtk::ResponseType::Accept {
                dialog
                    .filename()
                    .and_then(|p| p.to_str().map(str::to_owned))
            } else {
                None
            };
            dialog.close();
            chosen
        })
    }

    fn handle_settings_action(self: &Rc<Self>, action: SettingsAction) {
        self.key_capture.set(None);
        match action {
            SettingsAction::OpenView(view) => self.push_settings_view(view),
            SettingsAction::GoBack => {
                self.pop_settings_view();
            }
            SettingsAction::ToggleAppearance(toggle) => {
                let notice = match toggle {
                    AppearanceToggle::OverflowLayout => {
                        let next_box = self.config.borrow().appearance.overflow_layout
                            != config::OverflowLayout::Box;
                        if next_box {
                            "Overflow layout: Box"
                        } else {
                            "Overflow layout: Rings"
                        }
                    }
                    AppearanceToggle::Animations => {
                        if !self.config.borrow().appearance.animations {
                            "Animations: On"
                        } else {
                            "Animations: Off"
                        }
                    }
                    AppearanceToggle::Animation3d => {
                        if !self.config.borrow().appearance.animation_3d {
                            "3D Loading: On"
                        } else {
                            "3D Loading: Off"
                        }
                    }
                    AppearanceToggle::Blur => {
                        if !self.config.borrow().appearance.blur {
                            "Blur: On"
                        } else {
                            "Blur: Off"
                        }
                    }
                    AppearanceToggle::HighContrast => {
                        if !self.config.borrow().appearance.high_contrast {
                            "High Contrast: On"
                        } else {
                            "High Contrast: Off"
                        }
                    }
                };
                self.mutate_settings_config(
                    |cfg| match toggle {
                        AppearanceToggle::OverflowLayout => {
                            cfg.appearance.overflow_layout = match cfg.appearance.overflow_layout {
                                config::OverflowLayout::Box => config::OverflowLayout::Rings,
                                config::OverflowLayout::Rings => config::OverflowLayout::Box,
                            };
                        }
                        AppearanceToggle::Animations => {
                            cfg.appearance.animations = !cfg.appearance.animations;
                        }
                        AppearanceToggle::Animation3d => {
                            cfg.appearance.animation_3d = !cfg.appearance.animation_3d;
                        }
                        AppearanceToggle::Blur => {
                            cfg.appearance.blur = !cfg.appearance.blur;
                        }
                        AppearanceToggle::HighContrast => {
                            cfg.appearance.high_contrast = !cfg.appearance.high_contrast;
                        }
                    },
                    notice.into(),
                );
            }
            SettingsAction::AdjustSlider(field) => {
                self.open_slider(field);
            }
            SettingsAction::AdjustScale(delta_pct) => {
                let next_pct = ((self.config.borrow().appearance.scale * 100.0).round() as i32
                    + i32::from(delta_pct))
                .clamp(60, 200);
                let next_scale = f64::from(next_pct) / 100.0;
                self.mutate_settings_config(
                    |cfg| cfg.appearance.scale = next_scale,
                    format!("UI Scale set to {next_pct}%"),
                );
            }
            SettingsAction::ResetAppearance => {
                self.mutate_settings_config(
                    |cfg| cfg.appearance = config::AppearanceConfig::default(),
                    "Appearance reset to defaults".into(),
                );
            }
            SettingsAction::ApplyTheme(id) => {
                let Some(theme) = self.store.find_theme(&id) else {
                    self.show_notice(format!("Theme {id:?} not found"));
                    return;
                };
                let (saved_first, saved_selected) = {
                    let menu = self.menu.borrow();
                    (menu.first_visible, menu.selected)
                };
                let notice = format!("Theme set to {}", theme.name);
                let mut next_colors = theme.colors;
                next_colors.theme = Some(theme.id);
                self.mutate_settings_config_then(
                    |cfg| cfg.colors = next_colors,
                    notice,
                    move |p| p.restore_settings_list(saved_first, saved_selected),
                );
            }
            SettingsAction::ImportThemeFile(path) => self.import_theme(path),
            SettingsAction::PickColor(field) => {
                self.open_color_picker(field);
            }
            SettingsAction::ResetColorGroup(group) => {
                self.mutate_settings_config(
                    |cfg| {
                        group.reset(&mut cfg.colors);
                        cfg.colors.theme = if cfg
                            .colors
                            .same_palette(&config::ColorsConfig::default())
                        {
                            Some("default".into())
                        } else {
                            None
                        };
                    },
                    format!("{} reset to defaults", group.title()),
                );
            }
            SettingsAction::ResetAllColors => {
                if matches!(
                    self.settings_stack.borrow().last(),
                    Some(SettingsView::ConfirmResetColors)
                ) {
                    self.settings_stack.borrow_mut().pop();
                }
                self.mutate_settings_config(
                    |cfg| cfg.colors = config::ColorsConfig::default(),
                    "All colors reset to defaults".into(),
                );
            }
            SettingsAction::ToggleNumberShortcuts => {
                let next_val = !self.config.borrow().keybinds.number_shortcuts;
                self.mutate_settings_config(
                    |cfg| cfg.keybinds.number_shortcuts = next_val,
                    if next_val {
                        "Number shortcuts: On".into()
                    } else {
                        "Number shortcuts: Off".into()
                    },
                );
            }
            SettingsAction::CaptureKeybind(field) => {
                self.key_capture.set(Some(field));
                self.queue_dirty();
            }
            SettingsAction::TypeKeybind(field) => {
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some(format!("Add {} Keybind", field.label())),
                        placeholder: Some("e.g. Ctrl+j, Shift+Return, Escape".into()),
                        ..Default::default()
                    },
                    InputCallback::SettingsKeybind(field),
                );
            }
            SettingsAction::RemoveKeybind { field, index } => {
                let removed = field
                    .get(&self.config.borrow().keybinds)
                    .0
                    .get(index)
                    .cloned();
                if let Some(spec) = removed {
                    self.mutate_settings_config(
                        |cfg| {
                            let list = &mut field.get_mut(&mut cfg.keybinds).0;
                            if index < list.len() {
                                list.remove(index);
                            }
                        },
                        format!("Removed {spec} from {}", field.label()),
                    );
                }
            }
            SettingsAction::ResetKeybind(field) => {
                self.mutate_settings_config(
                    |cfg| field.reset(&mut cfg.keybinds),
                    format!("{} reset to default", field.label()),
                );
            }
            SettingsAction::ResetAllKeybinds => {
                if matches!(
                    self.settings_stack.borrow().last(),
                    Some(SettingsView::ConfirmResetKeybinds)
                ) {
                    self.settings_stack.borrow_mut().pop();
                }
                self.mutate_settings_config(
                    |cfg| cfg.keybinds = config::KeybindsConfig::default(),
                    "Keybinds reset to defaults".into(),
                );
            }
            SettingsAction::MoveMainMenu { index, delta } => {
                let len = self.config.borrow().main_menu.len();
                let Some(target) = index.checked_add_signed(delta).filter(|&t| t < len) else {
                    return;
                };
                if let Some(last) = self.settings_stack.borrow_mut().last_mut()
                    && *last == SettingsView::MainMenuEntry(index)
                {
                    *last = SettingsView::MainMenuEntry(target);
                }
                self.mutate_settings_config(
                    |cfg| {
                        if index < cfg.main_menu.len() && target < cfg.main_menu.len() {
                            cfg.main_menu.swap(index, target);
                        }
                    },
                    format!("Moved to position #{}", target + 1),
                );
            }
            SettingsAction::EditMainMenuLabel(index) => {
                let current = self
                    .config
                    .borrow()
                    .main_menu
                    .get(index)
                    .and_then(|e| e.label.clone())
                    .unwrap_or_default();
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some("Custom Label (empty = default)".into()),
                        default: Some(current),
                        allow_empty: true,
                        ..Default::default()
                    },
                    InputCallback::SettingsMainMenuLabel(index),
                );
            }
            SettingsAction::EditMainMenuIcon(index) => {
                let current = self
                    .config
                    .borrow()
                    .main_menu
                    .get(index)
                    .and_then(|e| e.icon.clone())
                    .unwrap_or_default();
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some("Icon Name or Path (empty = default)".into()),
                        default: Some(current),
                        allow_empty: true,
                        ..Default::default()
                    },
                    InputCallback::SettingsMainMenuIcon(index),
                );
            }
            SettingsAction::BrowseMainMenuIcon(index) => {
                if let Some(path) = self.browse_icon_dialog() {
                    self.mutate_settings_config(
                        |cfg| {
                            if let Some(entry) = cfg.main_menu.get_mut(index) {
                                entry.icon = Some(path.clone());
                            }
                        },
                        format!("Icon set to {path}"),
                    );
                }
            }
            SettingsAction::RemoveMainMenuEntry(index) => {
                let name = self
                    .config
                    .borrow()
                    .main_menu
                    .get(index)
                    .map(|e| e.name.clone());
                let Some(name) = name else {
                    return;
                };
                let is_notifications = config::parse_builtin(&name) == Some(Mode::Notifications);
                let inside_entry_view = matches!(
                    self.settings_stack.borrow().last(),
                    Some(SettingsView::MainMenuEntry(_))
                );
                self.mutate_settings_config_then(
                    |cfg| {
                        if index < cfg.main_menu.len() {
                            cfg.main_menu.remove(index);
                            if is_notifications {
                                cfg.notifications_removed = true;
                            }
                        }
                    },
                    format!("Removed {name} from main menu"),
                    move |p| {
                        if inside_entry_view {
                            p.pop_settings_view();
                        }
                    },
                );
            }
            SettingsAction::AddMainMenuEntry(name) => {
                let is_notifications = config::parse_builtin(&name) == Some(Mode::Notifications);
                let msg = format!("Added {name} to main menu");
                self.mutate_settings_config_then(
                    |cfg| {
                        if is_notifications {
                            cfg.notifications_removed = false;
                        }
                        cfg.main_menu.push(config::MainMenuEntry {
                            name: name.clone(),
                            label: None,
                            icon: None,
                            accent: None,
                        });
                    },
                    msg,
                    |p| {
                        p.pop_settings_view();
                    },
                );
            }
            SettingsAction::ImportMenuFile(path) => self.import_menu(path),
            SettingsAction::SetFileSort(sort) => {
                let (saved_first, saved_selected) = {
                    let menu = self.menu.borrow();
                    (menu.first_visible, menu.selected)
                };
                self.mutate_settings_config_then(
                    |cfg| cfg.files.sort = sort,
                    format!("Sort files: {}", sort.label()),
                    move |p| p.restore_settings_list(saved_first, saved_selected),
                );
            }
            SettingsAction::ToggleFoldersFirst => {
                let next_val = !self.config.borrow().files.folders_first;
                self.mutate_settings_config(
                    |cfg| cfg.files.folders_first = next_val,
                    if next_val {
                        "Folders first: On".into()
                    } else {
                        "Folders first: Off".into()
                    },
                );
            }
            SettingsAction::ResetFilesSettings => {
                self.mutate_settings_config(
                    |cfg| cfg.files = config::FilesConfig::default(),
                    "Files settings reset to defaults".into(),
                );
            }
            SettingsAction::ToggleAppRenameMode => {
                let next_mode = match self.config.borrow().apps.rename_mode {
                    config::AppRenameMode::Alias => config::AppRenameMode::DesktopOverride,
                    config::AppRenameMode::DesktopOverride => config::AppRenameMode::Alias,
                };
                self.mutate_settings_config(
                    |cfg| cfg.apps.rename_mode = next_mode,
                    format!("App rename mode: {}", next_mode.label()),
                );
            }
            SettingsAction::ResetAppsSettings => {
                self.mutate_settings_config(
                    |cfg| cfg.apps = config::AppsConfig::default(),
                    "Applications settings reset to defaults".into(),
                );
            }
            SettingsAction::ResetMainMenu => {
                if matches!(
                    self.settings_stack.borrow().last(),
                    Some(SettingsView::ConfirmResetMainMenu)
                ) {
                    self.settings_stack.borrow_mut().pop();
                }
                self.mutate_settings_config(
                    |cfg| {
                        cfg.main_menu = config::default_main_menu();
                        cfg.notifications_removed = false;
                    },
                    "Main menu reset to defaults".into(),
                );
            }
            SettingsAction::ResetMemory => {
                let mut history = self.history.borrow().clone();
                self.run_foreground_task(
                    "Resetting usage memory…",
                    move || {
                        history
                            .reset_in_place()
                            .map_err(|err| format!("Could not reset memory: {err}"))?;
                        Ok(history)
                    },
                    |p, result| {
                        let notice = match result {
                            Ok(history) => {
                                p.history.replace(history);
                                "Usage memory reset".into()
                            }
                            Err(err) => err,
                        };
                        if !p.pop_settings_view() {
                            p.refresh();
                        }
                        p.show_notice(notice);
                    },
                );
            }
            SettingsAction::ResetAll => {
                self.mutate_settings_config_then(
                    |cfg| *cfg = AppConfig::default(),
                    "All settings reset to defaults".into(),
                    |p| {
                        p.pop_settings_view();
                    },
                );
            }
        }
    }

    fn import_theme(self: &Rc<Self>, path: PathBuf) {
        let store = self.store.clone();
        let mut next = self.config.borrow().clone();
        self.run_foreground_task(
            "Importing theme…",
            move || {
                let ids = store.import_theme_file(&path)?;
                let mut display_names = Vec::with_capacity(ids.len());
                for (idx, id) in ids.into_iter().enumerate() {
                    if let Some(theme) = store.find_theme(&id) {
                        display_names.push(theme.name);
                        if idx == 0 {
                            next.colors = theme.colors;
                            next.colors.theme = Some(theme.id);
                        }
                    } else {
                        display_names.push(id);
                    }
                }
                let saved = SavedConfig::write(&store, next)?;
                let notice = format!("Installed theme: {}", display_names.join(", "));
                Ok((saved, notice))
            },
            |p, result| {
                p.finish_settings_import(result, |view| matches!(view, SettingsView::ThemeImport(_)));
            },
        );
    }

    fn import_menu(self: &Rc<Self>, path: PathBuf) {
        let store = self.store.clone();
        self.run_foreground_task(
            "Importing menu…",
            move || {
                let names = store.import_menu_file(&path)?;
                let saved = SavedConfig::write(&store, store.load_config()?)?;
                Ok((saved, format!("Installed menu: {}", names.join(", "))))
            },
            |p, result| {
                p.finish_settings_import(result, |view| {
                    matches!(view, SettingsView::MainMenuImport(_) | SettingsView::MainMenuAdd)
                });
            },
        );
    }

    fn finish_settings_import(
        self: &Rc<Self>,
        result: Result<(SavedConfig, String), String>,
        is_import_view: impl Fn(&SettingsView) -> bool,
    ) {
        let (saved, notice) = match result {
            Ok(imported) => imported,
            Err(err) => {
                self.refresh();
                self.show_notice(err);
                return;
            }
        };
        self.apply_saved_config(saved);
        {
            let mut stack = self.settings_stack.borrow_mut();
            while stack.last().is_some_and(&is_import_view) {
                stack.pop();
            }
            if stack.is_empty() {
                stack.push(SettingsView::Root);
            }
        }
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        self.menu.borrow_mut().query.clear();
        self.set_input("");
        self.filter();
        self.show_notice(notice);
    }

    fn push_wifi_view(self: &Rc<Self>, view: WifiView) {
        self.wifi_stack.borrow_mut().push(view);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        self.menu.borrow_mut().query.clear();
        self.set_input("");
        self.filter();
    }

    fn pop_wifi_to_root(self: &Rc<Self>) {
        let mut stack = self.wifi_stack.borrow_mut();
        stack.truncate(1);
        if stack.is_empty() {
            stack.push(WifiView::Root);
        }
        drop(stack);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        self.menu.borrow_mut().query.clear();
        self.set_input("");
    }

    fn run_wifi_task<F>(
        self: &Rc<Self>,
        busy: String,
        success_notice: String,
        opts: WifiTaskOptions,
        task: F,
    ) where
        F: FnOnce() -> Result<(), String> + Send + 'static,
    {
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        self.network_loading.set(true);
        self.set_busy(Some(busy));
        self.filter();
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let op_result = task();
                let refreshed = wifi::load_state(opts.rescan_after);
                (op_result, refreshed)
            })
            .await
            .expect("wifi action worker");
            if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Wifi {
                return;
            }
            p.network_loading.set(false);
            p.set_busy(None);
            let (op_result, refreshed) = result;
            if let Ok(state) = refreshed {
                p.wifi_state.replace(Some(state));
            }
            match op_result {
                Ok(()) => {
                    if opts.pop_to_root_on_success {
                        p.pop_wifi_to_root();
                    } else if opts.pop_view_on_success {
                        let mut stack = p.wifi_stack.borrow_mut();
                        if stack.len() > 1 {
                            stack.pop();
                        }
                    }
                    p.filter();
                    if !success_notice.is_empty() {
                        p.show_notice(success_notice);
                    }
                }
                Err(err) => {
                    p.filter();
                    p.error(err);
                }
            }
        });
    }

    fn handle_wifi_action(self: &Rc<Self>, action: WifiAction) {
        match action {
            WifiAction::OpenView(view) => self.push_wifi_view(view),
            WifiAction::GoBack => {
                let popped = {
                    let mut stack = self.wifi_stack.borrow_mut();
                    if stack.len() > 1 {
                        stack.pop();
                        true
                    } else {
                        false
                    }
                };
                if popped {
                    self.hover_position.set(None);
                    self.scroll.borrow_mut().reset();
                    self.back_stack.borrow_mut().clear();
                    self.menu.borrow_mut().query.clear();
                    self.set_input("");
                    self.filter();
                }
            }
            WifiAction::ToggleRadio(enable) => {
                let busy = if enable {
                    "Turning Wi-Fi on…"
                } else {
                    "Turning Wi-Fi off…"
                };
                let notice = if enable {
                    "Wi-Fi turned on"
                } else {
                    "Wi-Fi turned off"
                };
                self.run_wifi_task(
                    busy.into(),
                    notice.into(),
                    WifiTaskOptions {
                        rescan_after: enable,
                        ..Default::default()
                    },
                    move || wifi::set_radio(enable),
                );
            }
            WifiAction::Rescan => {
                self.run_wifi_task(
                    "Scanning for Wi-Fi networks…".into(),
                    "Wi-Fi scan complete".into(),
                    WifiTaskOptions {
                        rescan_after: true,
                        pop_to_root_on_success: true,
                        ..Default::default()
                    },
                    || Ok(()),
                );
            }
            WifiAction::Connect(net) => {
                if !net.is_saved() && net.is_secured() {
                    let ssid = net.ssid.clone();
                    self.open_input_prompt(
                        config::InputPromptConfig {
                            title: Some(ssid.clone()),
                            prompt: Some(format!("Enter password for \"{ssid}\"")),
                            placeholder: Some("Wi-Fi password…".into()),
                            default: None,
                            password: true,
                            allow_empty: false,
                        },
                        InputCallback::WifiPassword {
                            ssid,
                            saved_uuid: None,
                        },
                    );
                } else {
                    let ssid = net.ssid.clone();
                    let notice = format!("Connected to {ssid}");
                    self.run_wifi_task(
                        format!("Connecting to {ssid}…"),
                        notice,
                        WifiTaskOptions::default(),
                        move || wifi::connect_saved_or_open(&net),
                    );
                }
            }
            WifiAction::ConnectSaved { uuid, name } => {
                let notice = format!("Connected to {name}");
                self.run_wifi_task(
                    format!("Connecting to {name}…"),
                    notice,
                    WifiTaskOptions::default(),
                    move || wifi::connect_saved(&uuid),
                );
            }
            WifiAction::ConnectWithPassword { ssid, saved_uuid } => {
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some(ssid.clone()),
                        prompt: Some(format!("Enter password for \"{ssid}\"")),
                        placeholder: Some("Wi-Fi password…".into()),
                        default: None,
                        password: true,
                        allow_empty: false,
                    },
                    InputCallback::WifiPassword { ssid, saved_uuid },
                );
            }
            WifiAction::ConnectHidden => {
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some("Hidden Wi-Fi".into()),
                        prompt: Some("Network Name (SSID)".into()),
                        placeholder: Some("Enter hidden network SSID…".into()),
                        default: None,
                        password: false,
                        allow_empty: false,
                    },
                    InputCallback::WifiHiddenSsid,
                );
            }
            WifiAction::Disconnect {
                uuid,
                device,
                label,
            } => {
                let notice = format!("Disconnected from {label}");
                self.run_wifi_task(
                    format!("Disconnecting from {label}…"),
                    notice,
                    WifiTaskOptions::default(),
                    move || wifi::disconnect(uuid.as_deref(), device.as_deref()),
                );
            }
            WifiAction::SetAutoconnect { uuid, name, enable } => {
                let notice = if enable {
                    format!("Auto-connect enabled for {name}")
                } else {
                    format!("Auto-connect disabled for {name}")
                };
                self.run_wifi_task(
                    format!("Updating {name}…"),
                    notice,
                    WifiTaskOptions::default(),
                    move || wifi::set_autoconnect(&uuid, enable),
                );
            }
            WifiAction::Forget { uuid, name } => {
                if matches!(
                    self.wifi_stack.borrow().last(),
                    Some(WifiView::ConfirmForget { .. })
                ) {
                    self.wifi_stack.borrow_mut().pop();
                }
                let notice = format!("Forgot {name}");
                self.run_wifi_task(
                    format!("Forgetting {name}…"),
                    notice,
                    WifiTaskOptions {
                        pop_view_on_success: true,
                        ..Default::default()
                    },
                    move || wifi::forget(&uuid),
                );
            }
        }
    }

    fn push_bt_view(self: &Rc<Self>, view: BluetoothView) {
        let refresh_mac = match &view {
            BluetoothView::Device { mac, .. } => Some(mac.clone()),
            _ => None,
        };
        self.bt_stack.borrow_mut().push(view);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        self.menu.borrow_mut().query.clear();
        if refresh_mac.is_some() {
            self.network_loading.set(true);
            self.set_busy(Some("Refreshing device details…".into()));
        }
        self.set_input("");
        self.filter();

        if let Some(mac) = refresh_mac {
            let op_id = self.op_gen.get().wrapping_add(1);
            self.op_gen.set(op_id);
            let p = self.clone();
            glib::MainContext::default().spawn_local(async move {
                let updated = gio::spawn_blocking(move || bluetooth::refresh_device(&mac))
                    .await
                    .expect("bluetooth info worker");
                if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Bluetooth {
                    return;
                }
                p.network_loading.set(false);
                p.set_busy(None);
                if let Ok(Some(dev)) = updated {
                    if let Some(state) = p.bt_state.borrow_mut().as_mut() {
                        if let Some(existing) = state
                            .devices
                            .iter_mut()
                            .find(|d| d.mac.eq_ignore_ascii_case(&dev.mac))
                        {
                            *existing = dev;
                        } else {
                            state.devices.push(dev);
                        }
                    }
                }
                p.filter();
            });
        }
    }

    fn pop_bt_to_root(self: &Rc<Self>) {
        let mut stack = self.bt_stack.borrow_mut();
        stack.truncate(1);
        if stack.is_empty() {
            stack.push(BluetoothView::Root);
        }
        drop(stack);
        self.hover_position.set(None);
        self.scroll.borrow_mut().reset();
        self.back_stack.borrow_mut().clear();
        self.menu.borrow_mut().query.clear();
        self.set_input("");
    }

    fn run_bt_task<F>(
        self: &Rc<Self>,
        busy: String,
        success_notice: String,
        pop_view_on_success: bool,
        pop_to_root_on_success: bool,
        task: F,
    ) where
        F: FnOnce() -> Result<(), String> + Send + 'static,
    {
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        self.network_loading.set(true);
        self.set_busy(Some(busy));
        self.filter();
        let p = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let op_result = task();
                let refreshed = bluetooth::load_state();
                (op_result, refreshed)
            })
            .await
            .expect("bluetooth action worker");
            if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Bluetooth {
                return;
            }
            p.network_loading.set(false);
            p.set_busy(None);
            let (op_result, refreshed) = result;
            if let Ok(state) = refreshed {
                p.bt_state.replace(Some(state));
            }
            match op_result {
                Ok(()) => {
                    if pop_to_root_on_success {
                        p.pop_bt_to_root();
                    } else if pop_view_on_success {
                        let mut stack = p.bt_stack.borrow_mut();
                        if stack.len() > 1 {
                            stack.pop();
                        }
                    }
                    p.filter();
                    if !success_notice.is_empty() {
                        p.show_notice(success_notice);
                    }
                }
                Err(err) => {
                    p.filter();
                    p.error(err);
                }
            }
        });
    }

    fn run_bt_pair(self: &Rc<Self>, mac: String, name: String, connect_after: bool) {
        let op_id = self.op_gen.get().wrapping_add(1);
        self.op_gen.set(op_id);
        self.network_loading.set(true);
        self.set_busy(Some(format!("Pairing with {name}…")));
        self.filter();

        let (prompt_tx, prompt_rx) = std::sync::mpsc::channel::<PairPrompt>();
        let p_prompt = self.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || {
            loop {
                match prompt_rx.try_recv() {
                    Ok(prompt) => {
                        if p_prompt.op_gen.get() != op_id
                            || p_prompt.menu.borrow().mode != Mode::Bluetooth
                        {
                            match prompt {
                                PairPrompt::ConfirmPasskey { reply, .. } => {
                                    let _ = reply.send(false);
                                }
                                PairPrompt::RequestPin { reply, .. } => {
                                    let _ = reply.send(None);
                                }
                                PairPrompt::Status(_) => {}
                            }
                            return glib::ControlFlow::Break;
                        }
                        match prompt {
                            PairPrompt::Status(msg) => {
                                p_prompt.set_busy(Some(msg));
                            }
                            PairPrompt::ConfirmPasskey {
                                device,
                                passkey,
                                reply,
                            } => {
                                let ok = p_prompt.run_modal_dialog(|| {
                                    bluetooth::prompt_confirm_passkey(&device, &passkey)
                                });
                                let _ = reply.send(ok);
                            }
                            PairPrompt::RequestPin {
                                device,
                                prompt,
                                reply,
                            } => {
                                p_prompt.open_input_prompt(
                                    config::InputPromptConfig {
                                        title: Some(format!("Pair with {device}")),
                                        prompt: Some(prompt),
                                        placeholder: Some("PIN or passkey…".into()),
                                        default: None,
                                        password: false,
                                        allow_empty: false,
                                    },
                                    InputCallback::BluetoothPin { reply },
                                );
                            }
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        return glib::ControlFlow::Continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return glib::ControlFlow::Break;
                    }
                }
            }
        });

        let p = self.clone();
        let display_name = name.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let op_result = bluetooth::pair_interactive(&mac, &name, &prompt_tx).and_then(|()| {
                    let _ = bluetooth::set_trusted(&mac, true);
                    if connect_after {
                        let _ = prompt_tx.send(PairPrompt::Status(format!(
                            "Connecting to {name}…"
                        )));
                        bluetooth::connect(&mac)
                    } else {
                        Ok(())
                    }
                });
                drop(prompt_tx);
                let refreshed = bluetooth::load_state();
                (op_result, refreshed)
            })
            .await
            .expect("bluetooth pair worker");
            if p.op_gen.get() != op_id || p.menu.borrow().mode != Mode::Bluetooth {
                return;
            }
            p.network_loading.set(false);
            p.set_busy(None);
            let (op_result, refreshed) = result;
            if let Ok(state) = refreshed {
                p.bt_state.replace(Some(state));
            }
            p.filter();
            match op_result {
                Ok(()) => {
                    let notice = if connect_after {
                        format!("Paired & connected to {display_name}")
                    } else {
                        format!("Paired with {display_name}")
                    };
                    p.show_notice(notice);
                }
                Err(err) => p.error(err),
            }
        });
    }

    fn handle_bluetooth_action(self: &Rc<Self>, action: BluetoothAction) {
        match action {
            BluetoothAction::OpenView(view) => self.push_bt_view(view),
            BluetoothAction::GoBack => {
                let popped = {
                    let mut stack = self.bt_stack.borrow_mut();
                    if stack.len() > 1 {
                        stack.pop();
                        true
                    } else {
                        false
                    }
                };
                if popped {
                    self.hover_position.set(None);
                    self.scroll.borrow_mut().reset();
                    self.back_stack.borrow_mut().clear();
                    self.menu.borrow_mut().query.clear();
                    self.set_input("");
                    self.filter();
                }
            }
            BluetoothAction::SetPower(enable) => {
                let busy = if enable {
                    "Turning Bluetooth on…"
                } else {
                    "Turning Bluetooth off…"
                };
                let notice = if enable {
                    "Bluetooth turned on"
                } else {
                    "Bluetooth turned off"
                };
                self.run_bt_task(busy.into(), notice.into(), false, false, move || {
                    bluetooth::set_power(enable)
                });
            }
            BluetoothAction::Scan => {
                self.run_bt_task(
                    "Scanning for Bluetooth devices…".into(),
                    "Bluetooth scan complete".into(),
                    false,
                    true,
                    || bluetooth::scan(6),
                );
            }
            BluetoothAction::SetDiscoverable(enable) => {
                let notice = if enable {
                    "Adapter is now discoverable"
                } else {
                    "Adapter is now hidden"
                };
                self.run_bt_task(
                    "Updating visibility…".into(),
                    notice.into(),
                    false,
                    false,
                    move || bluetooth::set_discoverable(enable),
                );
            }
            BluetoothAction::SetPairable(enable) => {
                let notice = if enable {
                    "Pairing enabled"
                } else {
                    "Pairing disabled"
                };
                self.run_bt_task(
                    "Updating pairable mode…".into(),
                    notice.into(),
                    false,
                    false,
                    move || bluetooth::set_pairable(enable),
                );
            }
            BluetoothAction::SetAlias => {
                let current = self
                    .bt_state
                    .borrow()
                    .as_ref()
                    .map(|s| s.adapter.alias.clone())
                    .unwrap_or_default();
                self.open_input_prompt(
                    config::InputPromptConfig {
                        title: Some("Adapter Name".into()),
                        prompt: Some("Visible name for this computer".into()),
                        placeholder: Some("Enter adapter name…".into()),
                        default: (!current.is_empty()).then_some(current),
                        password: false,
                        allow_empty: false,
                    },
                    InputCallback::BluetoothAlias,
                );
            }
            BluetoothAction::Connect { mac, name } => {
                let notice = format!("Connected to {name}");
                self.run_bt_task(
                    format!("Connecting to {name}…"),
                    notice,
                    false,
                    false,
                    move || bluetooth::connect(&mac),
                );
            }
            BluetoothAction::Disconnect { mac, name } => {
                let notice = format!("Disconnected {name}");
                self.run_bt_task(
                    format!("Disconnecting {name}…"),
                    notice,
                    false,
                    false,
                    move || bluetooth::disconnect(&mac),
                );
            }
            BluetoothAction::DisconnectAll => {
                let devices = self
                    .bt_state
                    .borrow()
                    .as_ref()
                    .map(|s| s.devices.clone())
                    .unwrap_or_default();
                self.run_bt_task(
                    "Disconnecting all devices…".into(),
                    "Disconnected all Bluetooth devices".into(),
                    false,
                    false,
                    move || bluetooth::disconnect_all(&devices),
                );
            }
            BluetoothAction::PairAndConnect { mac, name } => {
                self.run_bt_pair(mac, name, true);
            }
            BluetoothAction::PairOnly { mac, name } => {
                self.run_bt_pair(mac, name, false);
            }
            BluetoothAction::SetTrusted { mac, name, trusted } => {
                let notice = if trusted {
                    format!("Trusted {name}")
                } else {
                    format!("Untrusted {name}")
                };
                self.run_bt_task(
                    format!("Updating {name}…"),
                    notice,
                    false,
                    false,
                    move || bluetooth::set_trusted(&mac, trusted),
                );
            }
            BluetoothAction::SetBlocked { mac, name, blocked } => {
                let notice = if blocked {
                    format!("Blocked {name}")
                } else {
                    format!("Unblocked {name}")
                };
                self.run_bt_task(
                    format!("Updating {name}…"),
                    notice,
                    false,
                    false,
                    move || bluetooth::set_blocked(&mac, blocked),
                );
            }
            BluetoothAction::Remove { mac, name } => {
                if matches!(
                    self.bt_stack.borrow().last(),
                    Some(BluetoothView::ConfirmRemove { .. })
                ) {
                    self.bt_stack.borrow_mut().pop();
                }
                let notice = format!("Removed {name}");
                self.run_bt_task(
                    format!("Removing {name}…"),
                    notice,
                    true,
                    false,
                    move || bluetooth::remove(&mac),
                );
            }
        }
    }
}

fn rename_selection_end(name: &str, is_dir: bool) -> i32 {
    if is_dir {
        return -1;
    }
    if let Some(dot_byte) = name.rfind('.')
        && dot_byte > 0
        && dot_byte + 1 < name.len()
    {
        return name[..dot_byte].chars().count() as i32;
    }
    -1
}

fn number_from_keyval(keyval: gdk::keys::Key) -> Option<usize> {
    match keyval {
        key::_1 | key::KP_1 => Some(0),
        key::_2 | key::KP_2 => Some(1),
        key::_3 | key::KP_3 => Some(2),
        key::_4 | key::KP_4 => Some(3),
        key::_5 | key::KP_5 => Some(4),
        key::_6 | key::KP_6 => Some(5),
        key::_7 | key::KP_7 => Some(6),
        key::_8 | key::KP_8 => Some(7),
        _ => None,
    }
}

fn number_key(event: &gdk::EventKey) -> Option<usize> {
    if let Some(index) = number_from_keyval(event.keyval()) {
        return Some(index);
    }
    let state = event.state();
    if state.contains(gdk::ModifierType::SHIFT_MASK)
        && let Some(display) = gdk::Display::default()
        && let Some(keymap) = gdk::Keymap::for_display(&display)
        && let Some((unshifted, _, _, _)) = keymap.translate_keyboard_state(
            u32::from(event.hardware_keycode()),
            state - gdk::ModifierType::SHIFT_MASK,
            event.group() as i32,
        )
        && let Some(index) = number_from_keyval(unshifted.into())
    {
        return Some(index);
    }
    match event.hardware_keycode() {
        10..=17 => Some(usize::from(event.hardware_keycode() - 10)),
        _ => None,
    }
}

/// Whether the overlay has the size of its screen yet. GTK starts it at 200 × 200 and shows it
/// like that for a frame. Laying the ring out in there would throw the glass at the left edge.
fn covers_screen(area: (i32, i32), screen: (i32, i32)) -> bool {
    area.0 > screen.0 / 2 && area.1 > screen.1 / 2
}

const MAX_TICK_DT: f64 = 1.0 / 30.0;

fn tick_dt(
    previous: &Cell<Option<i64>>,
    now: i64,
    started: i64,
    mapped_at_start: bool,
    refresh_interval_us: i64,
) -> f64 {
    match previous.get() {
        Some(prev) => {
            if now <= prev {
                return 0.0;
            }
            previous.set(Some(now));
            ((now - prev) as f64 / 1_000_000.0).min(MAX_TICK_DT)
        }
        None => {
            previous.set(Some(now));
            if !mapped_at_start {
                return 0.0;
            }
            let frame_dt = if refresh_interval_us > 0 {
                (refresh_interval_us as f64 / 1_000_000.0).min(MAX_TICK_DT)
            } else {
                1.0 / 60.0
            };
            ((now - started).max(0) as f64 / 1_000_000.0).min(frame_dt)
        }
    }
}

fn union_rect(a: cairo::RectangleInt, b: cairo::RectangleInt) -> cairo::RectangleInt {
    if a.width() <= 0 || a.height() <= 0 {
        return b;
    }
    if b.width() <= 0 || b.height() <= 0 {
        return a;
    }
    let x0 = a.x().min(b.x());
    let y0 = a.y().min(b.y());
    let x1 = (a.x() + a.width()).max(b.x() + b.width());
    let y1 = (a.y() + a.height()).max(b.y() + b.height());
    cairo::RectangleInt::new(x0, y0, x1 - x0, y1 - y0)
}

fn clamp_rect(rect: cairo::RectangleInt, max_w: i32, max_h: i32) -> Option<cairo::RectangleInt> {
    if max_w <= 0 || max_h <= 0 || rect.width() <= 0 || rect.height() <= 0 {
        return None;
    }
    let x0 = rect.x().clamp(0, max_w);
    let y0 = rect.y().clamp(0, max_h);
    let x1 = (rect.x() + rect.width()).clamp(0, max_w);
    let y1 = (rect.y() + rect.height()).clamp(0, max_h);
    (x1 > x0 && y1 > y0).then(|| cairo::RectangleInt::new(x0, y0, x1 - x0, y1 - y0))
}

fn point_in_rect((x, y): (f64, f64), rect: cairo::RectangleInt) -> bool {
    if rect.width() <= 0 || rect.height() <= 0 {
        return false;
    }
    let x0 = f64::from(rect.x());
    let y0 = f64::from(rect.y());
    let x1 = x0 + f64::from(rect.width());
    let y1 = y0 + f64::from(rect.height());
    x >= x0 && x <= x1 && y >= y0 && y <= y1
}

fn clip_rects_from_context(cr: &cairo::Context) -> Option<Vec<cairo::Rectangle>> {
    let list = cr.copy_clip_rectangle_list().ok()?;
    Some(list.iter().copied().collect())
}

fn clip_rects_intersect(rects: &[cairo::Rectangle], rect: cairo::RectangleInt) -> bool {
    if rect.width() <= 0 || rect.height() <= 0 {
        return false;
    }
    let rx0 = f64::from(rect.x());
    let ry0 = f64::from(rect.y());
    let rx1 = f64::from(rect.x() + rect.width());
    let ry1 = f64::from(rect.y() + rect.height());
    rects.iter().any(|r| {
        r.width() > 0.0
            && r.height() > 0.0
            && r.x() + r.width() > rx0
            && r.x() < rx1
            && r.y() + r.height() > ry0
            && r.y() < ry1
    })
}

fn clip_rects_cover(rects: &[cairo::Rectangle], rect: cairo::RectangleInt) -> bool {
    if rect.width() <= 0 || rect.height() <= 0 {
        return true;
    }
    let rx0 = f64::from(rect.x());
    let ry0 = f64::from(rect.y());
    let rx1 = f64::from(rect.x() + rect.width());
    let ry1 = f64::from(rect.y() + rect.height());
    // Fast path for the common single-rectangle clip case.
    if rects.iter().any(|r| {
        r.x() <= rx0 && r.y() <= ry0 && r.x() + r.width() >= rx1 && r.y() + r.height() >= ry1
    }) {
        return true;
    }
    if rects.len() <= 1 {
        return false;
    }
    // Multi-rectangle clips (e.g. two adjacent exposes): shrink fractional edges
    // inward so we never over-claim coverage of partially clipped border pixels.
    let int_rects: Vec<cairo::RectangleInt> = rects
        .iter()
        .filter_map(|r| {
            let x0 = r.x().ceil() as i32;
            let y0 = r.y().ceil() as i32;
            let x1 = (r.x() + r.width()).floor() as i32;
            let y1 = (r.y() + r.height()).floor() as i32;
            (x1 > x0 && y1 > y0).then(|| cairo::RectangleInt::new(x0, y0, x1 - x0, y1 - y0))
        })
        .collect();
    if int_rects.is_empty() {
        return false;
    }
    cairo::Region::create_rectangles(&int_rects).contains_rectangle(&rect)
        == cairo::RegionOverlap::In
}

/// Maintains the invariant that whenever `Some(bounds)` is stored, every
/// non-transparent pixel on the `DrawingArea` lies within `bounds`.
fn next_painted_bounds(
    prev: Option<cairo::RectangleInt>,
    curr: Option<cairo::RectangleInt>,
    clip_rects: Option<&[cairo::Rectangle]>,
    full_surface: cairo::RectangleInt,
) -> Option<cairo::RectangleInt> {
    let rects = clip_rects?;
    match (prev, curr) {
        (Some(prev), Some(curr)) => {
            if clip_rects_cover(rects, prev) {
                Some(curr)
            } else {
                Some(union_rect(prev, curr))
            }
        }
        (Some(prev), None) => {
            if clip_rects_cover(rects, prev) {
                Some(cairo::RectangleInt::new(0, 0, 0, 0))
            } else {
                Some(prev)
            }
        }
        (None, Some(curr)) => clip_rects_cover(rects, full_surface).then_some(curr),
        (None, None) => {
            clip_rects_cover(rects, full_surface).then(|| cairo::RectangleInt::new(0, 0, 0, 0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_scroll_accumulates_touchpad_gestures_and_steps_wheel_notches() {
        let mut pager = ScrollPager::default();
        assert_eq!(pager.smooth(0.0, 1.0, false, false), 1);
        assert_eq!(pager.smooth(0.0, 1.5, false, false), 1);
        assert_eq!(pager.smooth(0.0, -1.0, false, false), -1);

        // Touchpad needs sustained travel and resets on stop or direction change.
        assert_eq!(pager.smooth(0.0, 1.0, false, true), 0);
        assert_eq!(pager.smooth(0.0, 1.0, false, true), 0);
        assert_eq!(pager.smooth(0.0, 1.0, false, true), 1);
        assert_eq!(pager.smooth(0.0, 2.0, false, true), 0);
        assert_eq!(pager.smooth(0.0, 0.0, true, true), 0);
        assert_eq!(pager.smooth(0.0, 1.5, false, true), 0);
        assert_eq!(pager.smooth(0.0, -2.0, false, true), 0);
        assert_eq!(pager.smooth(0.0, -1.0, false, true), -1);
        // Horizontal two-finger swipe also works.
        assert_eq!(pager.smooth(3.0, 0.1, false, true), 1);
    }

    #[test]
    fn custom_menu_stack_navigates_nested_submenus_and_returns_to_root() {
        let raw = r#"{
            "title": "Power",
            "items": [
                { "label": "Shutdown", "left_click": { "submenu": "confirm" } }
            ],
            "submenus": {
                "confirm": {
                    "title": "Confirm",
                    "items": [
                        { "label": "Deep", "left_click": { "submenu": "deep" } }
                    ]
                },
                "deep": {
                    "items": [
                        { "label": "Now", "left_click": "systemctl poweroff" }
                    ]
                }
            }
        }"#;
        let cfg: config::MenuConfig = serde_json::from_str(raw).unwrap();
        let mut active = ActiveCustomMenu::new("power".into(), cfg);
        assert_eq!(active.current_title(), "Power");
        assert_eq!(active.current_items().len(), 1);
        assert!(!active.pop_submenu());

        active.push_submenu("confirm".into()).unwrap();
        assert_eq!(active.current_title(), "Confirm");
        assert_eq!(active.current_items()[0].label, "Deep");

        active.push_submenu("deep".into()).unwrap();
        assert_eq!(active.current_title(), "deep");
        assert_eq!(active.current_items()[0].label, "Now");

        assert!(active.push_submenu("missing".into()).is_err());

        assert!(active.pop_submenu());
        assert_eq!(active.current_title(), "Confirm");
        assert!(active.pop_submenu());
        assert_eq!(active.current_title(), "Power");
        assert!(!active.pop_submenu());
    }

    #[test]
    fn custom_menu_loading_animation_inherits_from_root_and_respects_submenu_overrides() {
        let raw = r#"{
            "title": "Devices",
            "loading_animation": true,
            "items": [],
            "submenus": {
                "inherit": { "items": [] },
                "disable": { "loading_animation": false, "items": [] }
            }
        }"#;
        let cfg: config::MenuConfig = serde_json::from_str(raw).unwrap();
        let mut active = ActiveCustomMenu::new("devices".into(), cfg);
        assert!(active.current_loading_animation());

        active.push_submenu("inherit".into()).unwrap();
        assert!(active.current_loading_animation());
        active.pop_submenu();

        active.push_submenu("disable".into()).unwrap();
        assert!(!active.current_loading_animation());
        active.pop_submenu();

        assert_eq!(active.submenu_refresh_info("inherit").unwrap(), (None, true));
        assert_eq!(
            active.submenu_refresh_info("disable").unwrap(),
            (None, false)
        );
        assert!(active.submenu_refresh_info("missing").is_err());
    }

    #[test]
    fn custom_menu_stack_handles_list_and_input_submenus_and_inline_dropdowns() {
        let raw = r#"{
            "title": "Settings",
            "items": [
                {
                    "label": "Quick Dropdown",
                    "left_click": {
                        "title": "Select Mode",
                        "options": ["Fast", "Quiet"],
                        "command": "set-mode {}"
                    }
                }
            ],
            "submenus": {
                "list_sub": {
                    "title": "Choose Output",
                    "layout": "list",
                    "prompt": "Pick an output",
                    "options": ["HDMI", "DP"],
                    "command": "set-output {}"
                },
                "input_sub": {
                    "title": "New Name",
                    "layout": "input",
                    "prompt": "Enter device name",
                    "default": "testhost",
                    "command": "set-name {}"
                }
            }
        }"#;
        let cfg: config::MenuConfig = serde_json::from_str(raw).unwrap();
        let mut active = ActiveCustomMenu::new("settings".into(), cfg);
        assert_eq!(active.current_layout(), config::MenuLayout::Ring);
        assert!(active.current_input_action().is_none());

        active.push_submenu("list_sub".into()).unwrap();
        assert_eq!(active.current_layout(), config::MenuLayout::List);
        assert_eq!(active.current_title(), "Choose Output");
        assert_eq!(active.current_prompt(), Some("Pick an output"));
        assert_eq!(active.current_items().len(), 2);
        assert!(active.pop_submenu());

        active.push_submenu("input_sub".into()).unwrap();
        assert_eq!(active.current_layout(), config::MenuLayout::Input);
        let (prompt_cfg, cmd, _, _, _) = active.current_input_action().unwrap();
        assert_eq!(prompt_cfg.title.as_deref(), Some("New Name"));
        assert_eq!(prompt_cfg.default.as_deref(), Some("testhost"));
        assert_eq!(cmd.as_deref(), Some("set-name {}"));
        assert!(active.pop_submenu());

        let inline = active.current_items()[0]
            .action(false)
            .unwrap()
            .inline_list_submenu("Quick Dropdown")
            .unwrap();
        active.push_inline_list(inline);
        assert_eq!(active.current_layout(), config::MenuLayout::List);
        assert_eq!(active.current_title(), "Select Mode");
        assert_eq!(active.current_items().len(), 2);
        assert!(active.pop_submenu());
        assert_eq!(active.current_layout(), config::MenuLayout::Ring);
    }

    #[test]
    fn custom_menu_stack_handles_circle_submenus_and_inline_circles() {
        let raw = r#"{
            "title": "Status",
            "items": [
                {
                    "label": "About",
                    "left_click": {
                        "circle": {
                            "title": "About App",
                            "size": 400,
                            "text": "**ReCircles** Circle View"
                        }
                    }
                }
            ],
            "submenus": {
                "metrics": {
                    "title": "Metrics",
                    "layout": "circle",
                    "size": "lg",
                    "blocks": [
                        { "type": "stat", "label": "CPU", "value": "12%" }
                    ]
                }
            }
        }"#;
        let cfg: config::MenuConfig = serde_json::from_str(raw).unwrap();
        assert!(cfg.validate().is_ok());
        let mut active = ActiveCustomMenu::new("status".into(), cfg);
        assert_eq!(active.current_layout(), config::MenuLayout::Ring);
        assert!(active.current_circle_config().is_none());

        active.push_submenu("metrics".into()).unwrap();
        assert_eq!(active.current_layout(), config::MenuLayout::Circle);
        assert_eq!(active.current_title(), "Metrics");
        let circle = active.current_circle_config().unwrap();
        assert_eq!(circle.diameter(), 460.0);
        assert_eq!(circle.blocks.len(), 1);
        assert!(active.pop_submenu());

        let inline = active.current_items()[0]
            .action(false)
            .unwrap()
            .inline_circle_submenu("About")
            .unwrap();
        active.push_inline_circle(inline);
        assert_eq!(active.current_layout(), config::MenuLayout::Circle);
        assert_eq!(active.current_title(), "About App");
        assert_eq!(active.current_circle_config().unwrap().diameter(), 400.0);
        assert!(active.pop_submenu());
        assert_eq!(active.current_layout(), config::MenuLayout::Ring);
    }

    #[test]
    fn placeholder_size_of_a_new_overlay_is_not_laid_out() {
        assert!(!covers_screen((1, 1), (1920, 1080)));
        assert!(!covers_screen((200, 200), (1920, 1080)));
        assert!(covers_screen((1920, 1080), (1920, 1080)));
        // Fractional scaling can round the two differently.
        assert!(covers_screen((1535, 863), (1536, 864)));
    }

    #[test]
    fn tick_dt_avoids_startup_jump_and_clamps_frame_stalls() {
        // Before the window is mapped, frame 0 starts cleanly at dt=0 regardless of map delay.
        let prev = Cell::new(None);
        assert_eq!(tick_dt(&prev, 1_120_000, 1_000_000, false, 6_944), 0.0);
        // Frame 1 advances by the true 144Hz frame interval.
        let dt1 = tick_dt(&prev, 1_126_944, 1_000_000, false, 6_944);
        assert!((dt1 - 0.006_944).abs() < 1e-6);
        // A sudden 100ms stall is clamped so springs never teleport across their transition.
        assert_eq!(
            tick_dt(&prev, 1_226_944, 1_000_000, false, 6_944),
            MAX_TICK_DT
        );
        // Backward frame timestamps never produce negative dt AND do not rewind `previous`.
        assert_eq!(tick_dt(&prev, 1_200_000, 1_000_000, false, 6_944), 0.0);
        let dt_after_jitter = tick_dt(&prev, 1_233_888, 1_000_000, false, 6_944);
        assert!(
            (dt_after_jitter - 0.006_944).abs() < 1e-6,
            "jitter must not rewind previous: got {dt_after_jitter}"
        );

        // On an already-mapped window, initial tick is capped to one refresh interval.
        let mapped_prev = Cell::new(None);
        let first = tick_dt(&mapped_prev, 2_050_000, 2_000_000, true, 6_944);
        assert!((first - 0.006_944).abs() < 1e-6);
        // If clock.frame_time() snapped before `started`, dt is 0 (no negative step).
        let backward_prev = Cell::new(None);
        assert_eq!(tick_dt(&backward_prev, 1_999_000, 2_000_000, true, 0), 0.0);
    }

    #[test]
    fn damage_rect_union_clamp_and_clip_predicates_handle_edges() {
        let a = cairo::RectangleInt::new(100, 100, 200, 200);
        let b = cairo::RectangleInt::new(250, 50, 200, 150);
        let u = union_rect(a, b);
        assert_eq!((u.x(), u.y(), u.width(), u.height()), (100, 50, 350, 250));

        // Clamping clips negative origins and oversize extents to the surface bounds.
        let off = cairo::RectangleInt::new(-10, -20, 50, 60);
        let clamped = clamp_rect(off, 1920, 1080).unwrap();
        assert_eq!(
            (clamped.x(), clamped.y(), clamped.width(), clamped.height()),
            (0, 0, 40, 40)
        );
        assert!(clamp_rect(cairo::RectangleInt::new(2000, 0, 50, 50), 1920, 1080).is_none());
        assert!(clamp_rect(a, 0, 1080).is_none());

        let r = |x0: f64, y0: f64, x1: f64, y1: f64| cairo::Rectangle::new(x0, y0, x1 - x0, y1 - y0);

        // Entry expose at (0, 0, 20, 25) does not intersect a centered picker.
        let centered = cairo::RectangleInt::new(760, 300, 400, 480);
        assert!(!clip_rects_intersect(&[r(0.0, 0.0, 20.0, 25.0)], centered));
        assert!(clip_rects_intersect(&[r(700.0, 250.0, 800.0, 350.0)], centered));
        assert!(!clip_rects_cover(&[r(700.0, 250.0, 800.0, 350.0)], centered));
        assert!(clip_rects_cover(&[r(760.0, 300.0, 1160.0, 780.0)], centered));
        assert!(!clip_rects_cover(&[r(761.0, 300.0, 1160.0, 780.0)], centered));

        let full = cairo::RectangleInt::new(0, 0, 1920, 1080);
        let big = cairo::RectangleInt::new(650, 290, 620, 500);
        let small = cairo::RectangleInt::new(760, 300, 400, 480);
        // Two disjoint clips whose bounding box covers `big` must NOT claim `big` was cleared!
        let disjoint = [r(0.0, 0.0, 25.0, 30.0), r(1000.0, 600.0, 1300.0, 900.0)];
        assert!(!clip_rects_cover(&disjoint, big));
        assert_eq!(
            next_painted_bounds(Some(big), Some(small), Some(&disjoint), full),
            Some(big)
        );
        // Two adjacent tiles that genuinely cover `big` DO count as covering `big`.
        let adjacent = [r(650.0, 290.0, 960.0, 790.0), r(960.0, 290.0, 1270.0, 790.0)];
        assert!(clip_rects_cover(&adjacent, big));
        assert_eq!(
            next_painted_bounds(Some(big), Some(small), Some(&adjacent), full),
            Some(small)
        );

        // Before any full clear, partial exposes keep painted_bounds = None.
        assert_eq!(
            next_painted_bounds(None, Some(small), Some(&[r(760.0, 300.0, 1160.0, 780.0)]), full),
            None
        );
        // First full expose establishes exact painted_bounds.
        assert_eq!(
            next_painted_bounds(None, Some(small), Some(&[r(0.0, 0.0, 1920.0, 1080.0)]), full),
            Some(small)
        );
        // Shrinking from `big` to `small` only shrinks painted_bounds when `big` was cleared.
        assert_eq!(
            next_painted_bounds(
                Some(big),
                Some(small),
                Some(&[r(760.0, 300.0, 1160.0, 780.0)]),
                full
            ),
            Some(big)
        );
        assert_eq!(
            next_painted_bounds(
                Some(big),
                Some(small),
                Some(&[r(650.0, 290.0, 1270.0, 790.0)]),
                full
            ),
            Some(small)
        );
        // Growing during a partial expose unions prev and curr so new pixels are never forgotten.
        assert_eq!(
            next_painted_bounds(
                Some(small),
                Some(big),
                Some(&[r(700.0, 290.0, 900.0, 790.0)]),
                full
            ),
            Some(big)
        );
        // Clearing to empty (`None`) resets painted_bounds to empty once `prev` is covered.
        let cleared = next_painted_bounds(
            Some(small),
            None,
            Some(&[r(760.0, 300.0, 1160.0, 780.0)]),
            full,
        )
        .unwrap();
        assert_eq!((cleared.width(), cleared.height()), (0, 0));

        // Verify `clip_rects_from_context` captures real multi-rect Cairo clips accurately.
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 1920, 1080).unwrap();
        let cr = cairo::Context::new(&surf).unwrap();
        cr.rectangle(0.0, 0.0, 25.0, 30.0);
        cr.rectangle(1000.0, 600.0, 300.0, 300.0);
        cr.clip();
        let ctx_rects = clip_rects_from_context(&cr).unwrap();
        assert!(!clip_rects_cover(&ctx_rects, big));
        assert!(clip_rects_intersect(&ctx_rects, big));
    }

    #[test]
    fn instance_guard_closes_older_instances_and_keeps_newest() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = env::temp_dir().join(format!("recircles-instance-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let ctx = glib::MainContext::default();
        let pump_until = |flag: &AtomicBool| {
            let start = std::time::Instant::now();
            while !flag.load(Ordering::SeqCst)
                && start.elapsed() < Duration::from_millis(500)
            {
                ctx.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let first_closed = Arc::new(AtomicBool::new(false));
        let first_flag = first_closed.clone();
        let first_guard = InstanceGuard::acquire_in(&dir, move || {
            first_flag.store(true, Ordering::SeqCst);
        })
        .unwrap();
        assert!(!first_closed.load(Ordering::SeqCst));

        // When a newer instance arrives, it immediately takes over without blocking on the old loop.
        let second_closed = Arc::new(AtomicBool::new(false));
        let second_flag = second_closed.clone();
        let second_guard = InstanceGuard::acquire_in(&dir, move || {
            second_flag.store(true, Ordering::SeqCst);
        })
        .unwrap();
        pump_until(&first_closed);
        assert!(first_closed.load(Ordering::SeqCst));
        // Dropping the old guard after replacement must not remove the new instance's socket.
        drop(first_guard);
        assert!(dir.join("instance.sock").exists());
        assert!(!second_closed.load(Ordering::SeqCst));

        // A third instance immediately takes over and closes the second one.
        let third_closed = Arc::new(AtomicBool::new(false));
        let third_flag = third_closed.clone();
        let third_guard = InstanceGuard::acquire_in(&dir, move || {
            third_flag.store(true, Ordering::SeqCst);
        })
        .unwrap();
        pump_until(&second_closed);
        assert!(second_closed.load(Ordering::SeqCst));
        drop(second_guard);
        assert!(dir.join("instance.sock").exists());
        assert!(!third_closed.load(Ordering::SeqCst));

        // Normal exit of the newest instance cleans up the socket file.
        drop(third_guard);
        assert!(!dir.join("instance.sock").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_selection_stages_multi_selects_converts_and_clears() {
        let a = PathBuf::from("/tmp/recircles-sel/a.txt");
        let b = PathBuf::from("/tmp/recircles-sel/b.txt");
        let c = PathBuf::from("/tmp/recircles-sel/c.txt");

        let mut sel = FileSelection::default();
        assert!(sel.is_empty());
        assert!(!sel.is_animated());
        assert!(sel.badge().is_none());

        // Staging a file for Copy activates animation and is idempotent on repeat press.
        assert_eq!(sel.stage_item(FileMark::Copy, a.clone()), 1);
        assert_eq!(sel.stage_item(FileMark::Copy, a.clone()), 1);
        assert!(sel.is_animated());
        assert_eq!(sel.mark_for(&a), Some(FileMark::Copy));
        assert_eq!(sel.badge(), Some((FileMark::Copy, "Copy 1".into())));

        // Pressing Copy on another file accumulates into a multi-file batch.
        assert_eq!(sel.stage_item(FileMark::Copy, b.clone()), 2);
        assert_eq!(sel.paths, vec![a.clone(), b.clone()]);
        assert_eq!(sel.badge(), Some((FileMark::Copy, "Copy 2".into())));

        // Switching op on an already-staged file converts the batch in place.
        assert_eq!(sel.stage_item(FileMark::Cut, a.clone()), 2);
        assert_eq!(sel.mark_for(&a), Some(FileMark::Cut));
        assert_eq!(sel.mark_for(&b), Some(FileMark::Cut));
        assert_eq!(sel.badge(), Some((FileMark::Cut, "Move 2".into())));

        // Ctrl+A while already staging Copy/Cut/Delete preserves the active op and adds missing files.
        assert_eq!(sel.select_all(vec![b.clone(), c.clone()]), 3);
        assert_eq!(sel.mark_for(&c), Some(FileMark::Cut));
        assert_eq!(sel.badge(), Some((FileMark::Cut, "Move 3".into())));

        // Switching op on an UNSTAGED file starts a fresh batch with that file.
        let d = PathBuf::from("/tmp/recircles-sel/d.txt");
        assert_eq!(sel.stage_item(FileMark::Delete, d.clone()), 1);
        assert_eq!(sel.mark_for(&a), None);
        assert_eq!(sel.mark_for(&d), Some(FileMark::Delete));
        assert!(sel.is_animated());

        // Ctrl+Q clears everything cleanly.
        assert!(sel.clear());
        assert!(!sel.clear());
        assert!(sel.is_empty());
        assert!(!sel.is_animated());

        // Ctrl+A on an empty selection enters neutral Selected state (not animated),
        // then Ctrl+C / Ctrl+X / Ctrl+Delete converts the entire batch cleanly.
        assert_eq!(sel.select_all(vec![a.clone(), b.clone()]), 2);
        assert_eq!(sel.mark_for(&a), Some(FileMark::Selected));
        assert!(!sel.is_animated());
        assert_eq!(sel.badge(), Some((FileMark::Selected, "Selected 2".into())));

        assert_eq!(sel.convert_selected(FileMark::Copy), Some(2));
        assert_eq!(sel.mark_for(&a), Some(FileMark::Copy));
        assert_eq!(sel.mark_for(&b), Some(FileMark::Copy));
        assert!(sel.is_animated());
        assert_eq!(sel.convert_selected(FileMark::Cut), None);

        // Renaming a staged file keeps the staged selection updated with the new path.
        let a_renamed = PathBuf::from("/tmp/recircles-sel/a_renamed.txt");
        sel.replace_path(&a, a_renamed.clone());
        assert_eq!(sel.mark_for(&a), None);
        assert_eq!(sel.mark_for(&a_renamed), Some(FileMark::Copy));
        assert_eq!(sel.paths, vec![a_renamed, b]);
    }

    #[test]
    fn toggling_individual_files_preserves_the_action_until_selection_is_empty() {
        let a = PathBuf::from("/tmp/recircles-sel/a.txt");
        let b = PathBuf::from("/tmp/recircles-sel/b.txt");

        let mut sel = FileSelection::default();
        assert_eq!(sel.toggle_item(a.clone()), 1);
        assert_eq!(sel.mark_for(&a), Some(FileMark::Selected));
        assert_eq!(sel.select_all(vec![a.clone(), b.clone()]), 2);
        assert_eq!(sel.toggle_item(a.clone()), 1);
        assert_eq!(sel.mark_for(&a), None);
        assert_eq!(sel.mark_for(&b), Some(FileMark::Selected));
        assert_eq!(sel.convert_selected(FileMark::Copy), Some(1));

        for op in [FileMark::Copy, FileMark::Cut, FileMark::Delete] {
            let mut sel = FileSelection::default();
            sel.stage_item(op, a.clone());

            assert_eq!(sel.toggle_item(b.clone()), 2);
            assert_eq!(sel.paths, vec![a.clone(), b.clone()]);
            assert_eq!(sel.mark_for(&b), Some(op));

            assert_eq!(sel.toggle_item(b.clone()), 1);
            assert_eq!(sel.paths, vec![a.clone()]);
            assert_eq!(sel.mark_for(&a), Some(op));
            assert_eq!(sel.mark_for(&b), None);

            assert_eq!(sel.toggle_item(a.clone()), 0);
            assert!(sel.is_empty());
            assert_eq!(sel.op, None);
            assert_eq!(sel.toggle_item(a.clone()), 1);
            assert_eq!(sel.mark_for(&a), Some(FileMark::Selected));
        }
    }

    #[test]
    fn rename_selection_end_selects_stem_for_files_and_full_name_for_folders_and_dotfiles() {
        assert_eq!(rename_selection_end("report.pdf", false), 6);
        assert_eq!(rename_selection_end("archive.tar.gz", false), 11);
        assert_eq!(rename_selection_end("README", false), -1);
        assert_eq!(rename_selection_end(".bashrc", false), -1);
        assert_eq!(rename_selection_end("v1.0.folder", true), -1);
        assert_eq!(rename_selection_end("žluťoučký.txt", false), 9);
    }

    #[test]
    fn file_prompts_offer_three_clear_choices_with_cancel_first() {
        let delete_one = ActiveFilePrompt::ConfirmDelete {
            paths: vec![PathBuf::from("/tmp/demo/notes.txt")],
            saved_query: "/tmp/demo/".into(),
        };
        assert_eq!(delete_one.title(), "Delete \"notes.txt\"?");
        let items = delete_one.items();
        assert_eq!(items.len(), 3);
        let actions: Vec<FilePromptAction> = items
            .iter()
            .map(|t| match t {
                Target::FilePrompt(p) => p.action,
                _ => panic!("expected FilePrompt target"),
            })
            .collect();
        assert_eq!(
            actions,
            vec![
                FilePromptAction::TrashDelete,
                FilePromptAction::PermanentDelete,
                FilePromptAction::CancelDelete,
            ]
        );

        let conflict_dir = ActiveFilePrompt::PasteConflict {
            kind: TransferKind::Copy,
            sources: vec![PathBuf::from("/tmp/src/folder")],
            dest_dir: PathBuf::from("/tmp/dst"),
            conflicts: vec!["folder".into()],
            has_dir_conflict: true,
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(conflict_dir.title(), "\"folder\" already exists");
        let conflict_items = conflict_dir.items();
        assert_eq!(conflict_items.len(), 3);
        assert_eq!(conflict_items[0].label(), "Rename (keep both)");
        assert_eq!(conflict_items[1].label(), "Merge / Overwrite");
        assert_eq!(conflict_items[2].label(), "Cancel");

        let conflict_file = ActiveFilePrompt::PasteConflict {
            kind: TransferKind::Move,
            sources: vec![
                PathBuf::from("/tmp/src/a.txt"),
                PathBuf::from("/tmp/src/b.txt"),
            ],
            dest_dir: PathBuf::from("/tmp/dst"),
            conflicts: vec!["a.txt".into(), "b.txt".into()],
            has_dir_conflict: false,
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(conflict_file.title(), "2 items already exist");
        assert_eq!(conflict_file.items()[1].label(), "Overwrite");

        let create_kind = ActiveFilePrompt::CreateEntryKind {
            dir: PathBuf::from("/tmp/dst"),
            name: "notes.txt".into(),
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(create_kind.title(), "Create \"notes.txt\" as…");
        assert_eq!(create_kind.saved_query(), "/tmp/dst/");
        let create_items = create_kind.items();
        assert_eq!(create_items.len(), 3);
        let create_actions: Vec<FilePromptAction> = create_items
            .iter()
            .map(|t| match t {
                Target::FilePrompt(p) => p.action,
                _ => panic!("expected FilePrompt target"),
            })
            .collect();
        assert_eq!(
            create_actions,
            vec![
                FilePromptAction::CreateFile,
                FilePromptAction::CreateFolder,
                FilePromptAction::CancelCreate,
            ]
        );

        let archive_one = ActiveFilePrompt::ArchiveFormat {
            sources: vec![PathBuf::from("/tmp/dst/notes.txt")],
            dest_dir: PathBuf::from("/tmp/dst"),
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(archive_one.title(), "Archive \"notes.txt\"");
        assert_eq!(archive_one.saved_query(), "/tmp/dst/");

        let archive_many = ActiveFilePrompt::ArchiveFormat {
            sources: vec![
                PathBuf::from("/tmp/dst/a.txt"),
                PathBuf::from("/tmp/dst/b.txt"),
            ],
            dest_dir: PathBuf::from("/tmp/dst"),
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(archive_many.title(), "Archive 2 items");
        let archive_items = archive_many.items();
        assert_eq!(archive_items.len(), 4);
        assert_eq!(archive_items[0].label(), "tar.gz");
        assert_eq!(archive_items[1].label(), "zip");
        assert_eq!(archive_items[2].label(), "7z");
        assert_eq!(archive_items[3].label(), "Cancel");
        let archive_actions: Vec<FilePromptAction> = archive_items
            .iter()
            .map(|t| match t {
                Target::FilePrompt(p) => p.action,
                _ => panic!("expected FilePrompt target"),
            })
            .collect();
        assert_eq!(
            archive_actions,
            vec![
                FilePromptAction::ArchiveTarGz,
                FilePromptAction::ArchiveZip,
                FilePromptAction::ArchiveSevenZ,
                FilePromptAction::CancelArchive,
            ]
        );

        let enc_zip = ActiveFilePrompt::ArchiveEncryption {
            format: ArchiveFormat::Zip,
            sources: vec![PathBuf::from("/tmp/dst/notes.txt")],
            dest_dir: PathBuf::from("/tmp/dst"),
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(enc_zip.title(), "Encrypt Archive (.zip)?");
        assert_eq!(enc_zip.saved_query(), "/tmp/dst/");

        let enc_7z = ActiveFilePrompt::ArchiveEncryption {
            format: ArchiveFormat::SevenZ,
            sources: vec![PathBuf::from("/tmp/dst/notes.txt")],
            dest_dir: PathBuf::from("/tmp/dst"),
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(enc_7z.title(), "Encrypt Archive (.7z)?");
        let enc_items = enc_7z.items();
        assert_eq!(enc_items.len(), 3);
        assert_eq!(enc_items[0].label(), "No Encryption");
        assert_eq!(enc_items[1].label(), "Encrypt with Password");
        assert_eq!(enc_items[2].label(), "Cancel");
        let enc_actions: Vec<FilePromptAction> = enc_items
            .iter()
            .map(|t| match t {
                Target::FilePrompt(p) => p.action,
                _ => panic!("expected FilePrompt target"),
            })
            .collect();
        assert_eq!(
            enc_actions,
            vec![
                FilePromptAction::ArchiveNoEncryption,
                FilePromptAction::ArchiveEncrypt,
                FilePromptAction::CancelArchiveEncryption,
            ]
        );

        let extract_prompt = ActiveFilePrompt::ExtractArchive {
            format: ArchiveFormat::Zip,
            file: files::FileEntry {
                path: PathBuf::from("/tmp/dst/backup.zip"),
                is_dir: false,
                is_home: false,
                completion: None,
            },
            dest_dir: PathBuf::from("/tmp/dst"),
            folder_stem: "backup".into(),
            encrypted: true,
            encrypted_headers: false,
            saved_query: "/tmp/dst/".into(),
        };
        assert_eq!(extract_prompt.title(), "Extract \"backup.zip\"");
        assert!(extract_prompt.idle_message().contains("Password-protected"));
        let ext_items = extract_prompt.items();
        assert_eq!(ext_items.len(), 4);
        assert_eq!(ext_items[0].label(), "Extract to \"backup/\"");
        assert_eq!(ext_items[1].label(), "Extract Here");
        assert_eq!(ext_items[2].label(), "Open");
        assert_eq!(ext_items[3].label(), "Cancel");

        let item_prompt = ActiveFilePrompt::ExtractArchiveItem {
            format: ArchiveFormat::Zip,
            archive_path: PathBuf::from("/tmp/dst/backup.zip"),
            dest_dir: PathBuf::from("/tmp/dst"),
            folder_stem: "backup".into(),
            encrypted: false,
            password: None,
            member_path: "docs/notes.txt".into(),
            member_label: "notes.txt".into(),
            archive_saved_query: "/tmp/dst/".into(),
            saved_query: String::new(),
        };
        assert_eq!(item_prompt.title(), "Extract \"notes.txt\"?");
        let item_choices = item_prompt.items();
        assert_eq!(item_choices.len(), 4);
        assert_eq!(item_choices[0].label(), "Extract \"notes.txt\"");
        assert_eq!(item_choices[1].label(), "Extract Archive to \"backup/\"");
        assert_eq!(item_choices[2].label(), "Extract Archive Here");
        assert_eq!(item_choices[3].label(), "Cancel");
    }

    #[test]
    fn archive_password_transition_enables_masking_and_clears_secret() {
        let mut prompt = ActiveInputPrompt {
            title: "Archive Name (.zip)".into(),
            placeholder: "Archive name…".into(),
            text: "backup".into(),
            error: None,
            password: false,
            reveal_password: false,
            allow_empty: false,
            selected_button: Some(0),
            pressed_button: None,
            saved_query: "/tmp/".into(),
            color: None,
            callback: InputCallback::CreateArchive {
                format: ArchiveFormat::Zip,
                sources: vec![PathBuf::from("/tmp/a.txt")],
                dest_dir: PathBuf::from("/tmp"),
                encrypted: true,
            },
        };
        prompt.transition_to_archive_password(
            ArchiveFormat::Zip,
            vec![PathBuf::from("/tmp/a.txt")],
            PathBuf::from("/tmp/backup.zip"),
        );
        assert_eq!(prompt.title, "Archive Password");
        assert_eq!(prompt.placeholder, "Archive password…");
        assert!(prompt.text.is_empty());
        assert!(prompt.password);
        assert!(!prompt.reveal_password);
        assert!(!prompt.allow_empty);
        assert!(matches!(
            prompt.callback,
            InputCallback::CreateArchivePassword {
                format: ArchiveFormat::Zip,
                ..
            }
        ));

        let dummy_pw = "archive-secret-123";
        prompt.text = dummy_pw.into();
        prompt.reveal_password = true;
        let snap = sanitize_input_snapshot(prompt.to_input_state(
            dummy_pw.chars().count(),
            None,
            true,
            (1.0, 0.62, 0.28),
        ));
        assert_eq!(snap.text, "•".repeat(dummy_pw.chars().count()));
        assert!(!snap.reveal_password);
        assert!(!snap.text.contains(dummy_pw));

        prompt.clear_sensitive();
        assert!(prompt.text.is_empty());
        assert!(!prompt.reveal_password);
    }

    #[test]
    fn file_drag_helpers_select_batch_or_single_and_encode_uris() {
        let mut sel = FileSelection::default();
        let a = PathBuf::from("/tmp/my folder/photo #1.png");
        let b = PathBuf::from("/tmp/my folder/notes.txt");
        let c = PathBuf::from("/tmp/other/doc.pdf");

        // Empty selection drags only the clicked item.
        assert_eq!(drag_paths_for_file(&sel, &a), vec![a.clone()]);

        // Dragging an item inside a multi-selection drags the entire selection.
        sel.select_all(vec![a.clone(), b.clone()]);
        assert_eq!(drag_paths_for_file(&sel, &a), vec![a.clone(), b.clone()]);
        // Dragging an unselected item drags only that item.
        assert_eq!(drag_paths_for_file(&sel, &c), vec![c.clone()]);

        // URIs percent-encode spaces and `#` cleanly; gnome-copied-files and plain text match.
        let uris = paths_to_file_uris(&[a.clone(), b.clone()]);
        assert_eq!(
            uris,
            vec![
                "file:///tmp/my%20folder/photo%20%231.png".to_owned(),
                "file:///tmp/my%20folder/notes.txt".to_owned(),
            ]
        );
        assert_eq!(
            gnome_copied_files_payload(&uris, false),
            "copy\nfile:///tmp/my%20folder/photo%20%231.png\nfile:///tmp/my%20folder/notes.txt"
        );
        assert_eq!(
            gnome_copied_files_payload(&uris, true),
            "cut\nfile:///tmp/my%20folder/photo%20%231.png\nfile:///tmp/my%20folder/notes.txt"
        );
        assert_eq!(
            plain_text_paths_payload(&[a, b]),
            "/tmp/my folder/photo #1.png\n/tmp/my folder/notes.txt"
        );
    }

    #[test]
    fn notification_selection_toggles_selects_all_retains_and_clears() {
        let make_item = |id| notifications::NotificationItem {
            id,
            revision: 1,
            app: "App".into(),
            summary: format!("Summary {id}"),
            body: String::new(),
            urgency: notifications::NotificationUrgency::Normal,
            critical: false,
            timestamp_ms: 0,
            age_secs: 10,
            active: false,
            app_icon: String::new(),
            desktop_entry: None,
            icon_path: None,
        };

        let mut sel = NotificationSelection::default();
        assert!(sel.is_empty());
        assert!(sel.badge().is_none());
        assert!(sel.idle_hint().is_none());

        // Toggle marks then unmarks cleanly.
        assert_eq!(sel.toggle(10), (true, 1));
        assert_eq!(sel.mark_for(10), Some(FileMark::Delete));
        assert_eq!(sel.badge(), Some((FileMark::Delete, "Delete 1".into())));
        assert_eq!(
            sel.idle_hint().as_deref(),
            Some("1 notification marked for delete · Press Delete")
        );

        assert_eq!(sel.toggle(20), (true, 2));
        assert_eq!(sel.badge(), Some((FileMark::Delete, "Delete 2".into())));
        assert_eq!(
            sel.idle_hint().as_deref(),
            Some("2 notifications marked for delete · Press Delete")
        );

        assert_eq!(sel.toggle(10), (false, 1));
        assert_eq!(sel.mark_for(10), None);
        assert_eq!(sel.mark_for(20), Some(FileMark::Delete));

        // select_all preserves order and deduplicates existing IDs.
        assert_eq!(sel.select_all(vec![10, 20, 30]), 3);
        assert_eq!(sel.ids, vec![20, 10, 30]);

        // retain_existing drops dismissed IDs while keeping remaining ones.
        sel.retain_existing(&[make_item(20), make_item(30)]);
        assert_eq!(sel.ids, vec![20, 30]);

        // remove_ids removes deleted batch entries.
        sel.remove_ids(&[20]);
        assert_eq!(sel.ids, vec![30]);

        assert!(sel.clear());
        assert!(!sel.clear());
        assert!(sel.is_empty());
    }

    #[test]
    fn notification_prompt_asks_are_you_sure_with_cancel_second() {
        let prompt = ActiveNotificationPrompt {
            ids: vec![1, 2, 3],
            saved_query: "discord".into(),
        };
        assert_eq!(prompt.title(), "Are you sure?");
        assert_eq!(prompt.idle_message(), "Delete 3 notifications?");
        let items = prompt.items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label(), "Delete 3 notifications");
        assert_eq!(items[1].label(), "Cancel");
        match (&items[0], &items[1]) {
            (Target::NotificationPrompt(confirm), Target::NotificationPrompt(cancel)) => {
                assert_eq!(cancel.action, NotificationPromptAction::CancelDelete);
                assert_eq!(confirm.action, NotificationPromptAction::ConfirmDelete);
            }
            _ => panic!("expected NotificationPrompt targets"),
        }
    }

    #[test]
    fn clipboard_batch_prompt_puts_counted_delete_action_before_cancel() {
        let prompt = ActiveClipboardPrompt {
            edit: ClipboardEdit::Delete(vec!["17".into(), "42".into()]),
            saved_query: "search".into(),
        };
        let (title, message, choices) = prompt.content();
        assert_eq!(title, "Are you sure?");
        assert_eq!(message, "Delete 2 clipboard entries?");
        assert!(matches!(
            choices.as_slice(),
            [
                Target::Clipboard(ClipboardEntry::ConfirmDelete { label }),
                Target::Clipboard(ClipboardEntry::CancelDelete)
            ] if label == "Delete 2 entries"
        ));
        assert!(
            choices
                .iter()
                .all(|target| clipboard_target_id(target).is_none())
        );
    }

    #[test]
    fn password_prompt_snapshots_stay_masked_even_after_reveal_toggle() {
        let dummy_pw = "Dummy-WiFi-Secret-héllo!42";
        let mut prompt = ActiveInputPrompt {
            title: "HomeNet".into(),
            placeholder: "Wi-Fi password…".into(),
            text: dummy_pw.into(),
            error: None,
            password: true,
            reveal_password: false,
            allow_empty: false,
            selected_button: None,
            pressed_button: None,
            saved_query: String::new(),
            color: None,
            callback: InputCallback::WifiPassword {
                ssid: "HomeNet".into(),
                saved_uuid: None,
            },
        };

        let expected_chars = dummy_pw.chars().count();
        let expected_masked = "•".repeat(expected_chars);

        let hidden_snap = sanitize_input_snapshot(prompt.to_input_state(
            expected_chars,
            Some((2, 6)),
            true,
            (0.5, 0.7, 1.0),
        ));
        assert!(hidden_snap.password);
        assert!(!hidden_snap.reveal_password);
        assert_eq!(hidden_snap.text, expected_masked);
        assert!(!hidden_snap.text.contains(dummy_pw));
        assert!(!hidden_snap.text.contains("Secret"));
        assert_eq!(hidden_snap.cursor, expected_chars);
        assert_eq!(hidden_snap.selection, Some((2, 6)));

        // Toggle the reveal button: live state reveals while typing, saved snapshot stays masked.
        prompt.reveal_password = true;
        let live_state = prompt.to_input_state(expected_chars, None, true, (0.5, 0.7, 1.0));
        assert!(live_state.reveal_password);
        assert_eq!(live_state.text, dummy_pw);

        let retained_snap = sanitize_input_snapshot(live_state);
        assert!(retained_snap.password);
        assert!(!retained_snap.reveal_password);
        assert_eq!(retained_snap.text, expected_masked);
        assert!(!retained_snap.text.contains(dummy_pw));
        assert!(!retained_snap.text.contains("Dummy"));
        assert_eq!(retained_snap.cursor, expected_chars);
    }

    #[test]
    fn password_prompt_clears_sensitive_input_on_submit_and_cancellation() {
        let dummy_pw = "Dummy-Cancel-Submit-99!";

        // Cancellation clears text and reveal flag while retaining only masked snapshot.
        let mut cancel_prompt = ActiveInputPrompt {
            title: "Cafe".into(),
            placeholder: "Wi-Fi password…".into(),
            text: dummy_pw.into(),
            error: None,
            password: true,
            reveal_password: true,
            allow_empty: false,
            selected_button: Some(1),
            pressed_button: None,
            saved_query: "ca".into(),
            color: None,
            callback: InputCallback::WifiPassword {
                ssid: "Cafe".into(),
                saved_uuid: Some("uuid-cafe".into()),
            },
        };
        let snap_before_cancel = sanitize_input_snapshot(cancel_prompt.to_input_state(
            dummy_pw.chars().count(),
            None,
            false,
            (0.4, 0.8, 0.6),
        ));
        assert_eq!(snap_before_cancel.text, "•".repeat(dummy_pw.chars().count()));
        assert!(!snap_before_cancel.reveal_password);
        assert!(!snap_before_cancel.text.contains(dummy_pw));

        cancel_prompt.clear_sensitive();
        assert!(cancel_prompt.text.is_empty());
        assert!(!cancel_prompt.reveal_password);

        // Submit extracts saved query & callback and clears sensitive text on the prompt.
        let mut submit_prompt = ActiveInputPrompt {
            title: "Office".into(),
            placeholder: "Wi-Fi password…".into(),
            text: dummy_pw.into(),
            error: None,
            password: true,
            reveal_password: true,
            allow_empty: false,
            selected_button: Some(0),
            pressed_button: None,
            saved_query: "off".into(),
            color: None,
            callback: InputCallback::WifiPassword {
                ssid: "Office".into(),
                saved_uuid: None,
            },
        };
        let snap_before_submit = sanitize_input_snapshot(submit_prompt.to_input_state(
            dummy_pw.chars().count(),
            None,
            false,
            (0.4, 0.8, 0.6),
        ));
        assert_eq!(snap_before_submit.text, "•".repeat(dummy_pw.chars().count()));
        assert!(!snap_before_submit.reveal_password);
        assert!(!snap_before_submit.text.contains(dummy_pw));

        submit_prompt.clear_sensitive();
        assert!(submit_prompt.text.is_empty());
        assert!(!submit_prompt.reveal_password);
        let (saved_query, callback, was_password) = submit_prompt.finish_and_clear_sensitive();
        assert_eq!(saved_query, "off");
        assert!(was_password);
        assert!(matches!(
            callback,
            InputCallback::WifiPassword { ref ssid, saved_uuid: None } if ssid == "Office"
        ));
    }

    #[test]
    fn hidden_wifi_prompt_transition_enables_password_masking_and_clears_ssid() {
        let dummy_pw = "Hidden-Dummy-Key!77";
        let mut prompt = ActiveInputPrompt {
            title: "Hidden Wi-Fi".into(),
            placeholder: "Enter hidden network SSID…".into(),
            text: "GhostLab".into(),
            error: None,
            password: false,
            reveal_password: false,
            allow_empty: false,
            selected_button: Some(0),
            pressed_button: Some(0),
            saved_query: String::new(),
            color: None,
            callback: InputCallback::WifiHiddenSsid,
        };

        prompt.transition_to_hidden_password("GhostLab".into());
        assert_eq!(prompt.title, "GhostLab Password");
        assert!(prompt.text.is_empty());
        assert!(prompt.password);
        assert!(!prompt.reveal_password);
        assert!(prompt.allow_empty);
        assert!(matches!(
            prompt.callback,
            InputCallback::WifiHiddenPassword { ref ssid } if ssid == "GhostLab"
        ));

        prompt.text = dummy_pw.into();
        prompt.reveal_password = true;
        let snap = sanitize_input_snapshot(prompt.to_input_state(
            dummy_pw.chars().count(),
            None,
            true,
            (0.2, 0.6, 0.9),
        ));
        assert_eq!(snap.text, "•".repeat(dummy_pw.chars().count()));
        assert!(!snap.reveal_password);
        assert!(!snap.text.contains(dummy_pw));

        prompt.clear_sensitive();
        assert!(prompt.text.is_empty());
        assert!(!prompt.reveal_password);
    }

    #[test]
    fn non_password_prompt_snapshots_preserve_text() {
        let prompt = ActiveInputPrompt {
            title: "Rename".into(),
            placeholder: String::new(),
            text: "notes.txt".into(),
            error: None,
            password: false,
            reveal_password: false,
            allow_empty: false,
            selected_button: None,
            pressed_button: None,
            saved_query: String::new(),
            color: None,
            callback: InputCallback::BluetoothAlias,
        };
        let snap = sanitize_input_snapshot(prompt.to_input_state(5, Some((0, 5)), true, (1.0, 1.0, 1.0)));
        assert!(!snap.password);
        assert_eq!(snap.text, "notes.txt");
        assert_eq!(snap.cursor, 5);
        assert_eq!(snap.selection, Some((0, 5)));
    }
}
