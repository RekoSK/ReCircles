use crate::config::{
    self, AccentColors, AppConfig, AppRenameMode, AppearanceConfig, AppsConfig, CapsuleColors,
    ColorsConfig, ConfigStore, FileSort, FilesConfig, KeyList, KeybindsConfig, MAX_LAST_OPENED,
    MainMenuEntry, OverflowLayout, RingColors, TextColors,
};
use crate::menu::Mode;
use crate::ring::Icon;
use gtk::gdk;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorGroup {
    Ring,
    Capsule,
    Text,
    Accents,
}

impl ColorGroup {
    pub fn title(self) -> &'static str {
        match self {
            Self::Ring => "Ring Colors",
            Self::Capsule => "Capsule Colors",
            Self::Text => "Text Colors",
            Self::Accents => "Accent Colors",
        }
    }

    pub fn fields(self) -> &'static [ColorField] {
        match self {
            Self::Ring => &[
                ColorField::RingTop,
                ColorField::RingMid,
                ColorField::RingBottom,
                ColorField::RimTop,
                ColorField::RimBottom,
                ColorField::Divider,
                ColorField::Shadow,
            ],
            Self::Capsule => &[
                ColorField::CapsuleTop,
                ColorField::CapsuleBottom,
                ColorField::CapsuleBorder,
            ],
            Self::Text => &[
                ColorField::TextPrimary,
                ColorField::TextCapsule,
                ColorField::TextSuggestion,
                ColorField::TextShadow,
            ],
            Self::Accents => &[
                ColorField::AccentFiles,
                ColorField::AccentApps,
                ColorField::AccentWindows,
                ColorField::AccentWifi,
                ColorField::AccentBluetooth,
                ColorField::AccentNotifications,
                ColorField::AccentClipboard,
                ColorField::AccentCustom,
                ColorField::AccentAction,
            ],
        }
    }

    pub fn reset(self, colors: &mut ColorsConfig) {
        match self {
            Self::Ring => colors.ring = RingColors::default(),
            Self::Capsule => colors.capsule = CapsuleColors::default(),
            Self::Text => colors.text = TextColors::default(),
            Self::Accents => colors.accents = AccentColors::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorField {
    RingTop,
    RingMid,
    RingBottom,
    RimTop,
    RimBottom,
    Divider,
    Shadow,
    CapsuleTop,
    CapsuleBottom,
    CapsuleBorder,
    TextPrimary,
    TextCapsule,
    TextSuggestion,
    TextShadow,
    AccentFiles,
    AccentApps,
    AccentWindows,
    AccentWifi,
    AccentBluetooth,
    AccentNotifications,
    AccentClipboard,
    AccentCustom,
    AccentAction,
}

impl ColorField {
    pub fn label(self) -> &'static str {
        match self {
            Self::RingTop => "Ring Top",
            Self::RingMid => "Ring Mid",
            Self::RingBottom => "Ring Bottom",
            Self::RimTop => "Rim Top",
            Self::RimBottom => "Rim Bottom",
            Self::Divider => "Divider",
            Self::Shadow => "Ring Shadow",
            Self::CapsuleTop => "Capsule Top",
            Self::CapsuleBottom => "Capsule Bottom",
            Self::CapsuleBorder => "Capsule Border",
            Self::TextPrimary => "Primary Text",
            Self::TextCapsule => "Capsule Text",
            Self::TextSuggestion => "Suggestion Text",
            Self::TextShadow => "Text Shadow",
            Self::AccentFiles => "Files Accent",
            Self::AccentApps => "Apps Accent",
            Self::AccentWindows => "Windows Accent",
            Self::AccentWifi => "Wi-Fi Accent",
            Self::AccentBluetooth => "Bluetooth Accent",
            Self::AccentNotifications => "Notifications Accent",
            Self::AccentClipboard => "Clipboard Accent",
            Self::AccentCustom => "Custom Accent",
            Self::AccentAction => "Action Accent",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::RingTop => "Top",
            Self::RingMid => "Mid",
            Self::RingBottom => "Bottom",
            Self::RimTop => "Rim Top",
            Self::RimBottom => "Rim Bottom",
            Self::Divider => "Divider",
            Self::Shadow => "Shadow",
            Self::CapsuleTop => "Top",
            Self::CapsuleBottom => "Bottom",
            Self::CapsuleBorder => "Border",
            Self::TextPrimary => "Primary",
            Self::TextCapsule => "Capsule",
            Self::TextSuggestion => "Suggestion",
            Self::TextShadow => "Shadow",
            Self::AccentFiles => "Files",
            Self::AccentApps => "Apps",
            Self::AccentWindows => "Windows",
            Self::AccentWifi => "Wi-Fi",
            Self::AccentBluetooth => "Bluetooth",
            Self::AccentNotifications => "Notifications",
            Self::AccentClipboard => "Clipboard",
            Self::AccentCustom => "Custom",
            Self::AccentAction => "Action",
        }
    }

    pub fn get(self, colors: &ColorsConfig) -> &str {
        match self {
            Self::RingTop => &colors.ring.top,
            Self::RingMid => &colors.ring.mid,
            Self::RingBottom => &colors.ring.bottom,
            Self::RimTop => &colors.ring.rim_top,
            Self::RimBottom => &colors.ring.rim_bottom,
            Self::Divider => &colors.ring.divider,
            Self::Shadow => &colors.ring.shadow,
            Self::CapsuleTop => &colors.capsule.top,
            Self::CapsuleBottom => &colors.capsule.bottom,
            Self::CapsuleBorder => &colors.capsule.border,
            Self::TextPrimary => &colors.text.primary,
            Self::TextCapsule => &colors.text.capsule,
            Self::TextSuggestion => &colors.text.suggestion,
            Self::TextShadow => &colors.text.shadow,
            Self::AccentFiles => &colors.accents.files,
            Self::AccentApps => &colors.accents.apps,
            Self::AccentWindows => &colors.accents.windows,
            Self::AccentWifi => &colors.accents.wifi,
            Self::AccentBluetooth => &colors.accents.bluetooth,
            Self::AccentNotifications => &colors.accents.notifications,
            Self::AccentClipboard => &colors.accents.clipboard,
            Self::AccentCustom => &colors.accents.custom,
            Self::AccentAction => &colors.accents.action,
        }
    }

    pub fn set(self, colors: &mut ColorsConfig, value: String) {
        let slot = match self {
            Self::RingTop => &mut colors.ring.top,
            Self::RingMid => &mut colors.ring.mid,
            Self::RingBottom => &mut colors.ring.bottom,
            Self::RimTop => &mut colors.ring.rim_top,
            Self::RimBottom => &mut colors.ring.rim_bottom,
            Self::Divider => &mut colors.ring.divider,
            Self::Shadow => &mut colors.ring.shadow,
            Self::CapsuleTop => &mut colors.capsule.top,
            Self::CapsuleBottom => &mut colors.capsule.bottom,
            Self::CapsuleBorder => &mut colors.capsule.border,
            Self::TextPrimary => &mut colors.text.primary,
            Self::TextCapsule => &mut colors.text.capsule,
            Self::TextSuggestion => &mut colors.text.suggestion,
            Self::TextShadow => &mut colors.text.shadow,
            Self::AccentFiles => &mut colors.accents.files,
            Self::AccentApps => &mut colors.accents.apps,
            Self::AccentWindows => &mut colors.accents.windows,
            Self::AccentWifi => &mut colors.accents.wifi,
            Self::AccentBluetooth => &mut colors.accents.bluetooth,
            Self::AccentNotifications => &mut colors.accents.notifications,
            Self::AccentClipboard => &mut colors.accents.clipboard,
            Self::AccentCustom => &mut colors.accents.custom,
            Self::AccentAction => &mut colors.accents.action,
        };
        *slot = value;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeybindField {
    Back,
    Home,
    Activate,
    SecondaryActivate,
    OpenCurrentFolder,
    Next,
    Previous,
    PageNext,
    PagePrevious,
    AcceptCompletion,
    UndoCompletion,
    ClearQuery,
    Help,
    FileCopy,
    FileCut,
    FilePaste,
    FileCopyPath,
    FilePastePath,
    FileSelect,
    FileSelectAll,
    FileClearSelection,
    FileMarkDelete,
    FileDelete,
    FileArchive,
    FileNew,
    Rename,
    Favorite,
    FloatWindow,
}

impl KeybindField {
    pub const ALL: &'static [Self] = &[
        Self::Back,
        Self::Home,
        Self::Activate,
        Self::SecondaryActivate,
        Self::OpenCurrentFolder,
        Self::Next,
        Self::Previous,
        Self::PageNext,
        Self::PagePrevious,
        Self::AcceptCompletion,
        Self::UndoCompletion,
        Self::ClearQuery,
        Self::Help,
        Self::FileCopy,
        Self::FileCut,
        Self::FilePaste,
        Self::FileCopyPath,
        Self::FilePastePath,
        Self::FileSelect,
        Self::FileSelectAll,
        Self::FileClearSelection,
        Self::FileMarkDelete,
        Self::FileDelete,
        Self::FileArchive,
        Self::FileNew,
        Self::Rename,
        Self::Favorite,
        Self::FloatWindow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Back => "Back",
            Self::Home => "Home",
            Self::Activate => "Activate",
            Self::SecondaryActivate => "Secondary Activate",
            Self::OpenCurrentFolder => "Open Folder",
            Self::Next => "Next Item",
            Self::Previous => "Previous Item",
            Self::PageNext => "Next Page",
            Self::PagePrevious => "Previous Page",
            Self::AcceptCompletion => "Accept Completion",
            Self::UndoCompletion => "Undo Completion",
            Self::ClearQuery => "Clear Query",
            Self::Help => "Help Overlay",
            Self::FileCopy => "Copy File",
            Self::FileCut => "Move / Cut File",
            Self::FilePaste => "Paste Files",
            Self::FileCopyPath => "Copy Current Folder Path",
            Self::FilePastePath => "Paste Path",
            Self::FileSelect => "Toggle File Selection",
            Self::FileSelectAll => "Select All Files",
            Self::FileClearSelection => "Unselect Files",
            Self::FileMarkDelete => "Mark for Delete",
            Self::FileDelete => "Delete Files",
            Self::FileArchive => "Archive Files",
            Self::FileNew => "New Folder / File",
            Self::Rename => "Rename",
            Self::Favorite => "Favorite",
            Self::FloatWindow => "Float Window",
        }
    }

    pub fn get(self, kb: &KeybindsConfig) -> &KeyList {
        match self {
            Self::Back => &kb.back,
            Self::Home => &kb.home,
            Self::Activate => &kb.activate,
            Self::SecondaryActivate => &kb.secondary_activate,
            Self::OpenCurrentFolder => &kb.open_current_folder,
            Self::Next => &kb.next,
            Self::Previous => &kb.previous,
            Self::PageNext => &kb.page_next,
            Self::PagePrevious => &kb.page_previous,
            Self::AcceptCompletion => &kb.accept_completion,
            Self::UndoCompletion => &kb.undo_completion,
            Self::ClearQuery => &kb.clear_query,
            Self::Help => &kb.help,
            Self::FileCopy => &kb.file_copy,
            Self::FileCut => &kb.file_cut,
            Self::FilePaste => &kb.file_paste,
            Self::FileCopyPath => &kb.file_copy_path,
            Self::FilePastePath => &kb.file_paste_path,
            Self::FileSelect => &kb.file_select,
            Self::FileSelectAll => &kb.file_select_all,
            Self::FileClearSelection => &kb.file_clear_selection,
            Self::FileMarkDelete => &kb.file_mark_delete,
            Self::FileDelete => &kb.file_delete,
            Self::FileArchive => &kb.file_archive,
            Self::FileNew => &kb.file_new,
            Self::Rename => &kb.rename,
            Self::Favorite => &kb.favorite,
            Self::FloatWindow => &kb.float_window,
        }
    }

    pub fn get_mut(self, kb: &mut KeybindsConfig) -> &mut KeyList {
        match self {
            Self::Back => &mut kb.back,
            Self::Home => &mut kb.home,
            Self::Activate => &mut kb.activate,
            Self::SecondaryActivate => &mut kb.secondary_activate,
            Self::OpenCurrentFolder => &mut kb.open_current_folder,
            Self::Next => &mut kb.next,
            Self::Previous => &mut kb.previous,
            Self::PageNext => &mut kb.page_next,
            Self::PagePrevious => &mut kb.page_previous,
            Self::AcceptCompletion => &mut kb.accept_completion,
            Self::UndoCompletion => &mut kb.undo_completion,
            Self::ClearQuery => &mut kb.clear_query,
            Self::Help => &mut kb.help,
            Self::FileCopy => &mut kb.file_copy,
            Self::FileCut => &mut kb.file_cut,
            Self::FilePaste => &mut kb.file_paste,
            Self::FileCopyPath => &mut kb.file_copy_path,
            Self::FilePastePath => &mut kb.file_paste_path,
            Self::FileSelect => &mut kb.file_select,
            Self::FileSelectAll => &mut kb.file_select_all,
            Self::FileClearSelection => &mut kb.file_clear_selection,
            Self::FileMarkDelete => &mut kb.file_mark_delete,
            Self::FileDelete => &mut kb.file_delete,
            Self::FileArchive => &mut kb.file_archive,
            Self::FileNew => &mut kb.file_new,
            Self::Rename => &mut kb.rename,
            Self::Favorite => &mut kb.favorite,
            Self::FloatWindow => &mut kb.float_window,
        }
    }

    pub fn reset(self, kb: &mut KeybindsConfig) {
        let defaults = KeybindsConfig::default();
        *self.get_mut(kb) = self.get(&defaults).clone();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SliderField {
    Translucency,
    FilesRecent,
    AppsRecent,
}

impl SliderField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Translucency => "Translucency",
            Self::FilesRecent => "Last Opened",
            Self::AppsRecent => "Last Opened",
        }
    }

    pub fn min(self) -> u8 {
        0
    }

    pub fn max(self) -> u8 {
        match self {
            Self::Translucency => 100,
            Self::FilesRecent | Self::AppsRecent => MAX_LAST_OPENED,
        }
    }

    pub fn step_small(self) -> i16 {
        1
    }

    pub fn step_large(self) -> i16 {
        match self {
            Self::Translucency => 10,
            Self::FilesRecent | Self::AppsRecent => 2,
        }
    }

    pub fn step_scroll(self, shift: bool) -> i16 {
        match self {
            Self::Translucency => if shift { 10 } else { 5 },
            Self::FilesRecent | Self::AppsRecent => 1,
        }
    }

    pub fn tick_count(self) -> u8 {
        match self {
            Self::Translucency => 4,
            Self::FilesRecent | Self::AppsRecent => MAX_LAST_OPENED,
        }
    }

    pub fn format_value(self, value: u8) -> String {
        match self {
            Self::Translucency => format!("{value}%"),
            Self::FilesRecent | Self::AppsRecent => value.to_string(),
        }
    }

    pub fn is_appearance(self) -> bool {
        matches!(self, Self::Translucency)
    }

    pub fn min_label(self) -> &'static str {
        match self {
            Self::Translucency => "0% · Opaque",
            Self::FilesRecent | Self::AppsRecent => "0 · Off",
        }
    }

    pub fn max_label(self) -> &'static str {
        match self {
            Self::Translucency => "100% · Clear",
            Self::FilesRecent | Self::AppsRecent => "8 · Max",
        }
    }

    pub fn get(self, cfg: &AppConfig) -> u8 {
        match self {
            Self::Translucency => cfg.appearance.translucency.min(100),
            Self::FilesRecent => cfg.files.last_opened.min(MAX_LAST_OPENED),
            Self::AppsRecent => cfg.apps.last_opened.min(MAX_LAST_OPENED),
        }
    }

    pub fn set(self, cfg: &mut AppConfig, value: u8) {
        let clamped = value.clamp(self.min(), self.max());
        match self {
            Self::Translucency => cfg.appearance.translucency = clamped,
            Self::FilesRecent => cfg.files.last_opened = clamped,
            Self::AppsRecent => cfg.apps.last_opened = clamped,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppearanceToggle {
    OverflowLayout,
    Animations,
    Animation3d,
    Blur,
    HighContrast,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsView {
    Root,
    Appearance,
    Colors,
    ColorTheme,
    ThemeImport(PathBuf),
    ColorGroup(ColorGroup),
    Keybinds,
    Keybind(KeybindField),
    MainMenu,
    MainMenuEntry(usize),
    FilesSettings,
    FilesSort,
    AppsSettings,
    MainMenuAdd,
    MainMenuImport(PathBuf),
    ConfirmResetColors,
    ConfirmResetKeybinds,
    ConfirmResetMainMenu,
    ConfirmResetMemory,
    ConfirmResetAll,
}

impl SettingsView {
    pub fn layout(&self) -> config::MenuLayout {
        match self {
            Self::ColorTheme | Self::FilesSort => config::MenuLayout::List,
            _ => config::MenuLayout::Ring,
        }
    }

    pub fn title(&self, config: &AppConfig) -> String {
        match self {
            Self::Root => "Settings".into(),
            Self::Appearance => "Appearance".into(),
            Self::Colors => "Colors".into(),
            Self::ColorTheme => "Theme".into(),
            Self::ThemeImport(dir) => import_dir_title("Add Theme", dir),
            Self::ColorGroup(group) => group.title().into(),
            Self::Keybinds => "Keybinds".into(),
            Self::Keybind(field) => field.label().into(),
            Self::MainMenu => "Main Menu".into(),
            Self::MainMenuEntry(index) => config
                .main_menu
                .get(*index)
                .map(entry_display_label)
                .unwrap_or_else(|| "Main Menu Entry".into()),
            Self::FilesSettings => "Files Settings".into(),
            Self::FilesSort => "Sort Files".into(),
            Self::AppsSettings => "Applications Settings".into(),
            Self::MainMenuAdd => "Add to Main Menu".into(),
            Self::MainMenuImport(dir) => import_dir_title("Add Menu", dir),
            Self::ConfirmResetColors => "Reset All Colors?".into(),
            Self::ConfirmResetKeybinds => "Reset Keybinds?".into(),
            Self::ConfirmResetMainMenu => "Reset Main Menu?".into(),
            Self::ConfirmResetMemory => "Reset Memory?".into(),
            Self::ConfirmResetAll => "Reset All Settings?".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsAction {
    OpenView(SettingsView),
    ToggleAppearance(AppearanceToggle),
    AdjustSlider(SliderField),
    AdjustScale(i8),
    ResetAppearance,
    ApplyTheme(String),
    ImportThemeFile(PathBuf),
    PickColor(ColorField),
    ResetColorGroup(ColorGroup),
    ResetAllColors,
    ToggleNumberShortcuts,
    CaptureKeybind(KeybindField),
    TypeKeybind(KeybindField),
    RemoveKeybind { field: KeybindField, index: usize },
    ResetKeybind(KeybindField),
    ResetAllKeybinds,
    MoveMainMenu { index: usize, delta: isize },
    EditMainMenuLabel(usize),
    EditMainMenuIcon(usize),
    BrowseMainMenuIcon(usize),
    RemoveMainMenuEntry(usize),
    AddMainMenuEntry(String),
    ImportMenuFile(PathBuf),
    SetFileSort(FileSort),
    ToggleFoldersFirst,
    ResetFilesSettings,
    ToggleAppRenameMode,
    ResetAppsSettings,
    ResetMainMenu,
    ResetMemory,
    ResetAll,
    GoBack,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsItem {
    pub label: String,
    pub detail: String,
    pub icon: Icon,
    pub theme_icon: String,
    pub active: bool,
    pub action: SettingsAction,
    pub secondary_action: Option<SettingsAction>,
}

fn swatch_icon(hex: &str) -> Icon {
    let (r, g, b) = config::parse_hex_rgb_u8(hex).unwrap_or((180, 140, 100));
    Icon::ColorSwatch(r, g, b)
}

fn entry_display_label(entry: &MainMenuEntry) -> String {
    if let Some(label) = entry.label.as_deref().filter(|l| !l.trim().is_empty()) {
        return label.to_owned();
    }
    if let Some(mode) = config::parse_builtin(&entry.name) {
        return mode.title().to_owned();
    }
    entry.name.clone()
}

fn builtin_icon(mode: Mode) -> Icon {
    match mode {
        Mode::Files => Icon::Files,
        Mode::Apps => Icon::Applications,
        Mode::Windows => Icon::Windows,
        Mode::Wifi => Icon::Wifi,
        Mode::Bluetooth => Icon::Bluetooth,
        Mode::Notifications => Icon::Notifications,
        Mode::Clipboard => Icon::Clipboard,
        Mode::Settings => Icon::Settings,
        Mode::Home | Mode::Custom => Icon::CustomMenu,
    }
}

fn format_key_list(list: &KeyList) -> String {
    if list.0.is_empty() {
        "Unbound".into()
    } else {
        list.0.join(", ")
    }
}

pub fn build_items(
    config: &AppConfig,
    store: &ConfigStore,
    view: &SettingsView,
) -> Vec<SettingsItem> {
    match view {
        SettingsView::Root => build_root_items(),
        SettingsView::Appearance => build_appearance_items(&config.appearance),
        SettingsView::Colors => build_colors_items(&config.colors, store),
        SettingsView::ColorTheme => build_color_theme_items(&config.colors, store),
        SettingsView::ThemeImport(dir) => build_theme_import_items(dir),
        SettingsView::ColorGroup(group) => build_color_group_items(&config.colors, *group),
        SettingsView::Keybinds => build_keybinds_items(&config.keybinds),
        SettingsView::Keybind(field) => build_keybind_detail_items(&config.keybinds, *field),
        SettingsView::MainMenu => build_main_menu_items(config),
        SettingsView::MainMenuEntry(index) => build_main_menu_entry_items(config, *index),
        SettingsView::FilesSettings => build_files_settings_items(&config.files),
        SettingsView::FilesSort => build_files_sort_items(&config.files),
        SettingsView::AppsSettings => build_apps_settings_items(&config.apps),
        SettingsView::MainMenuAdd => build_main_menu_add_items(config, store),
        SettingsView::MainMenuImport(dir) => build_main_menu_import_items(dir),
        SettingsView::ConfirmResetColors => build_confirm_action_items(
            "Reset Colors",
            "Restore default color palette",
            SettingsAction::ResetAllColors,
            "Keep current colors",
        ),
        SettingsView::ConfirmResetKeybinds => build_confirm_action_items(
            "Reset Keybinds",
            "Restore all keybinds to defaults",
            SettingsAction::ResetAllKeybinds,
            "Keep current keybinds",
        ),
        SettingsView::ConfirmResetMainMenu => build_confirm_action_items(
            "Reset Main Menu",
            "Restore default main ring entries",
            SettingsAction::ResetMainMenu,
            "Keep current main ring",
        ),
        SettingsView::ConfirmResetMemory => build_confirm_reset_memory_items(),
        SettingsView::ConfirmResetAll => build_confirm_reset_items(),
    }
}

pub fn idle_status(config: &AppConfig, view: &SettingsView) -> String {
    match view {
        SettingsView::Root => "Changes save to reko.json and apply immediately".into(),
        SettingsView::Appearance => "Click any option to configure".into(),
        SettingsView::Colors => "Choose a theme or color category".into(),
        SettingsView::ColorTheme => "Click a theme to apply · Esc to go back".into(),
        SettingsView::ThemeImport(dir) => {
            format!("{} · Select a .json or .zip theme", dir.display())
        }
        SettingsView::ColorGroup(_) => "Click any color to open the RGB picker".into(),
        SettingsView::Keybinds => "Click a binding to edit · Esc to go back".into(),
        SettingsView::Keybind(field) => {
            format!("Current: {}", format_key_list(field.get(&config.keybinds)))
        }
        SettingsView::MainMenu => {
            format!("{} items in main ring · Click to reorder or edit", config.main_menu.len())
        }
        SettingsView::MainMenuEntry(index) => config
            .main_menu
            .get(*index)
            .map(|e| format!("Position #{} · {}", index + 1, e.name))
            .unwrap_or_else(|| "Entry not found".into()),
        SettingsView::FilesSettings => "Configure file sorting and last opened items".into(),
        SettingsView::FilesSort => "Click a sort order to apply · Esc to go back".into(),
        SettingsView::AppsSettings => "Configure last opened applications".into(),
        SettingsView::MainMenuAdd => "Pin a menu or choose Add Menu to import .json / .zip".into(),
        SettingsView::MainMenuImport(dir) => {
            format!("{} · Select a .json or .zip menu", dir.display())
        }
        SettingsView::ConfirmResetColors => "Restore all custom colors back to defaults?".into(),
        SettingsView::ConfirmResetKeybinds => "Restore all custom keybinds back to defaults?".into(),
        SettingsView::ConfirmResetMainMenu => "Restore the main ring entries back to defaults?".into(),
        SettingsView::ConfirmResetMemory => {
            "This will clear saved most used folders and apps history".into()
        }
        SettingsView::ConfirmResetAll => "This will overwrite reko.json with defaults".into(),
    }
}

fn build_root_items() -> Vec<SettingsItem> {
    vec![
        SettingsItem {
            label: "Appearance".into(),
            detail: "Layout, scale, animations, translucency, blur and contrast".into(),
            icon: Icon::Appearance,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::Appearance),
            secondary_action: None,
        },
        SettingsItem {
            label: "Colors".into(),
            detail: "Ring, capsule, text and accent hex colors".into(),
            icon: Icon::Palette,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::Colors),
            secondary_action: None,
        },
        SettingsItem {
            label: "Keybinds".into(),
            detail: "Navigation, activation, completion and number shortcuts".into(),
            icon: Icon::Keyboard,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::Keybinds),
            secondary_action: None,
        },
        SettingsItem {
            label: "Main Menu".into(),
            detail: "Reorder, customize labels/icons, add or remove entries".into(),
            icon: Icon::CustomMenu,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::MainMenu),
            secondary_action: None,
        },
        SettingsItem {
            label: "Reset Memory".into(),
            detail: "Clear most used folders and apps history".into(),
            icon: Icon::Reset,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ConfirmResetMemory),
            secondary_action: None,
        },
        SettingsItem {
            label: "Reset All".into(),
            detail: "Restore all settings in reko.json to defaults".into(),
            icon: Icon::Reset,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ConfirmResetAll),
            secondary_action: None,
        },
    ]
}

fn toggle_item(
    label: &str,
    on: bool,
    on_detail: &str,
    off_detail: &str,
    action: SettingsAction,
) -> SettingsItem {
    SettingsItem {
        label: label.into(),
        detail: if on {
            format!("On · {on_detail}")
        } else {
            format!("Off · {off_detail}")
        },
        icon: if on { Icon::ToggleOn } else { Icon::ToggleOff },
        theme_icon: String::new(),
        active: on,
        action,
        secondary_action: None,
    }
}

fn build_appearance_items(a: &AppearanceConfig) -> Vec<SettingsItem> {
    let is_box = a.overflow_layout == OverflowLayout::Box;
    vec![
        SettingsItem {
            label: if is_box {
                "Overflow: Box".into()
            } else {
                "Overflow: Rings".into()
            },
            detail: if is_box {
                "Grid box for 9+ items · Click to switch to paged rings".into()
            } else {
                "Paged rings for 9+ items · Click to switch to grid box".into()
            },
            icon: Icon::Windows,
            theme_icon: String::new(),
            active: is_box,
            action: SettingsAction::ToggleAppearance(AppearanceToggle::OverflowLayout),
            secondary_action: None,
        },
        toggle_item(
            "Animations",
            a.animations,
            "Smooth springs and transitions",
            "Instant transitions (reduced motion)",
            SettingsAction::ToggleAppearance(AppearanceToggle::Animations),
        ),
        toggle_item(
            "3D Loading",
            a.animation_3d,
            "3D tumbling loading ring",
            "2D pulsing loading ring",
            SettingsAction::ToggleAppearance(AppearanceToggle::Animation3d),
        ),
        SettingsItem {
            label: "Translucency".into(),
            detail: if a.translucency == 0 {
                "0% · Solid opaque surfaces · Click to adjust".into()
            } else if a.translucency == 100 {
                "100% · Pure clear glass · Click to adjust".into()
            } else {
                format!("{}% · See-through glass · Click to adjust", a.translucency)
            },
            icon: Icon::Material,
            theme_icon: String::new(),
            active: a.translucency > 0,
            action: SettingsAction::AdjustSlider(SliderField::Translucency),
            secondary_action: None,
        },
        toggle_item(
            "Blur",
            a.blur,
            "Frosted glass backdrop",
            "No background blur",
            SettingsAction::ToggleAppearance(AppearanceToggle::Blur),
        ),
        SettingsItem {
            label: "UI Scale".into(),
            detail: format!("{:.0}% · Left-click +10% · Right-click -10%", a.scale * 100.0),
            icon: Icon::Scale,
            theme_icon: String::new(),
            active: (a.scale - 1.0).abs() > 0.005,
            action: SettingsAction::AdjustScale(10),
            secondary_action: Some(SettingsAction::AdjustScale(-10)),
        },
        toggle_item(
            "High Contrast",
            a.high_contrast,
            "Opaque high-contrast rim and surfaces",
            "Standard contrast",
            SettingsAction::ToggleAppearance(AppearanceToggle::HighContrast),
        ),
        SettingsItem {
            label: "Reset Appearance".into(),
            detail: "Restore default appearance settings".into(),
            icon: Icon::Reset,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::ResetAppearance,
            secondary_action: None,
        },
    ]
}

fn build_colors_items(c: &ColorsConfig, store: &ConfigStore) -> Vec<SettingsItem> {
    let active_name = store
        .active_theme(c)
        .map(|t| t.name)
        .unwrap_or_else(|| "Custom".into());
    vec![
        SettingsItem {
            label: "Theme".into(),
            detail: format!("Current: {active_name} · Choose a built-in or local theme"),
            icon: Icon::Palette,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ColorTheme),
            secondary_action: None,
        },
        SettingsItem {
            label: "Ring".into(),
            detail: format!("7 colors · Top {} · Rim {}", c.ring.top, c.ring.rim_top),
            icon: swatch_icon(&c.ring.top),
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ColorGroup(ColorGroup::Ring)),
            secondary_action: None,
        },
        SettingsItem {
            label: "Capsule".into(),
            detail: format!(
                "3 colors · Top {} · Border {}",
                c.capsule.top, c.capsule.border
            ),
            icon: swatch_icon(&c.capsule.top),
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ColorGroup(ColorGroup::Capsule)),
            secondary_action: None,
        },
        SettingsItem {
            label: "Text".into(),
            detail: format!(
                "4 colors · Primary {} · Suggestion {}",
                c.text.primary, c.text.suggestion
            ),
            icon: swatch_icon(&c.text.primary),
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ColorGroup(ColorGroup::Text)),
            secondary_action: None,
        },
        SettingsItem {
            label: "Accents".into(),
            detail: format!(
                "8 colors · Files {} · Apps {}",
                c.accents.files, c.accents.apps
            ),
            icon: swatch_icon(&c.accents.files),
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ColorGroup(ColorGroup::Accents)),
            secondary_action: None,
        },
        SettingsItem {
            label: "Reset All Colors".into(),
            detail: "Restore default color palette".into(),
            icon: Icon::Reset,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::ConfirmResetColors),
            secondary_action: None,
        },
    ]
}

fn build_color_theme_items(c: &ColorsConfig, store: &ConfigStore) -> Vec<SettingsItem> {
    let active_id = store.active_theme(c).map(|t| t.id);
    let themes = store.list_themes();
    let mut items = Vec::with_capacity(themes.len() + 1);
    for theme in themes {
        let is_active = active_id.as_deref() == Some(theme.id.as_str());
        let kind = if theme.builtin { "Built-in" } else { "Local" };
        items.push(SettingsItem {
            label: theme.name,
            detail: if is_active {
                format!("Active · {kind} theme")
            } else {
                format!("{kind} theme · Click to apply")
            },
            icon: swatch_icon(&theme.colors.ring.rim_bottom),
            theme_icon: String::new(),
            active: is_active,
            action: SettingsAction::ApplyTheme(theme.id),
            secondary_action: None,
        });
    }
    items.push(SettingsItem {
        label: "Add local theme...".into(),
        detail: "Browse folders for a theme .json or .zip to install".into(),
        icon: Icon::Add,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::OpenView(SettingsView::ThemeImport(default_import_dir())),
        secondary_action: None,
    });
    items
}

fn build_color_group_items(colors: &ColorsConfig, group: ColorGroup) -> Vec<SettingsItem> {
    let mut items: Vec<SettingsItem> = group
        .fields()
        .iter()
        .map(|&field| {
            let hex = field.get(colors);
            SettingsItem {
                label: field.short_label().into(),
                detail: format!("{hex} · Click to edit RGB color"),
                icon: swatch_icon(hex),
                theme_icon: String::new(),
                active: false,
                action: SettingsAction::PickColor(field),
                secondary_action: Some(SettingsAction::PickColor(field)),
            }
        })
        .collect();
    items.push(SettingsItem {
        label: "Reset Group".into(),
        detail: format!("Restore default {}", group.title().to_lowercase()),
        icon: Icon::Reset,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::ResetColorGroup(group),
        secondary_action: None,
    });
    items
}

fn build_keybinds_items(kb: &KeybindsConfig) -> Vec<SettingsItem> {
    let mut items = Vec::with_capacity(KeybindField::ALL.len() + 2);
    items.push(toggle_item(
        "Number Shortcuts",
        kb.number_shortcuts,
        "1–8 select visible items",
        "Number shortcuts disabled",
        SettingsAction::ToggleNumberShortcuts,
    ));
    for &field in KeybindField::ALL {
        items.push(SettingsItem {
            label: field.label().into(),
            detail: format!("{} · Click to edit", format_key_list(field.get(kb))),
            icon: Icon::Keyboard,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::Keybind(field)),
            secondary_action: None,
        });
    }
    items.push(SettingsItem {
        label: "Reset Keybinds".into(),
        detail: "Restore all keybinds to defaults".into(),
        icon: Icon::Reset,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::OpenView(SettingsView::ConfirmResetKeybinds),
        secondary_action: None,
    });
    items
}

fn build_keybind_detail_items(kb: &KeybindsConfig, field: KeybindField) -> Vec<SettingsItem> {
    let mut items = vec![
        SettingsItem {
            label: "Press Key".into(),
            detail: format!("Capture a new keybind for {}", field.label()),
            icon: Icon::Add,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::CaptureKeybind(field),
            secondary_action: None,
        },
        SettingsItem {
            label: "Type Key".into(),
            detail: "Enter a key name like Escape, Ctrl+u or Shift+Tab".into(),
            icon: Icon::Keyboard,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::TypeKeybind(field),
            secondary_action: None,
        },
    ];
    for (index, spec) in field.get(kb).0.iter().enumerate() {
        items.push(SettingsItem {
            label: spec.clone(),
            detail: "Click to remove this binding".into(),
            icon: Icon::Forget,
            theme_icon: String::new(),
            active: true,
            action: SettingsAction::RemoveKeybind { field, index },
            secondary_action: None,
        });
    }
    let defaults = KeybindsConfig::default();
    items.push(SettingsItem {
        label: "Reset Binding".into(),
        detail: format!("Default: {}", format_key_list(field.get(&defaults))),
        icon: Icon::Reset,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::ResetKeybind(field),
        secondary_action: None,
    });
    items
}

fn build_main_menu_items(config: &AppConfig) -> Vec<SettingsItem> {
    let mut items = Vec::with_capacity(config.main_menu.len() + 2);
    for (index, entry) in config.main_menu.iter().enumerate() {
        let builtin = config::parse_builtin(&entry.name);
        let icon = builtin.map(builtin_icon).unwrap_or(Icon::CustomMenu);
        let mut detail_parts = vec![format!("#{} · {}", index + 1, entry.name)];
        if builtin == Some(Mode::Notifications) {
            detail_parts.push("Built-in · Shown when JANODI is running".into());
        }
        if let Some(label) = entry.label.as_deref().filter(|l| !l.trim().is_empty()) {
            detail_parts.push(format!("Label: {label}"));
        }
        if let Some(ic) = entry.icon.as_deref().filter(|i| !i.trim().is_empty()) {
            detail_parts.push(format!("Icon: {ic}"));
        }
        let is_settings = builtin == Some(Mode::Settings);
        items.push(SettingsItem {
            label: entry_display_label(entry),
            detail: if is_settings {
                detail_parts.join(" · ")
            } else {
                format!("{} · Right-click to remove", detail_parts.join(" · "))
            },
            icon,
            theme_icon: entry.icon.clone().unwrap_or_default(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::MainMenuEntry(index)),
            secondary_action: (!is_settings).then_some(SettingsAction::RemoveMainMenuEntry(index)),
        });
    }
    items.push(SettingsItem {
        label: "Add Entry".into(),
        detail: "Pin a built-in or custom menu to the main ring".into(),
        icon: Icon::Add,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::OpenView(SettingsView::MainMenuAdd),
        secondary_action: None,
    });
    items.push(SettingsItem {
        label: "Reset Main Menu".into(),
        detail: "Restore default main ring entries".into(),
        icon: Icon::Reset,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::OpenView(SettingsView::ConfirmResetMainMenu),
        secondary_action: None,
    });
    items
}

fn build_main_menu_entry_items(config: &AppConfig, index: usize) -> Vec<SettingsItem> {
    let Some(entry) = config.main_menu.get(index) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    if index > 0 {
        items.push(SettingsItem {
            label: "Move Earlier".into(),
            detail: format!("Move from #{} to #{}", index + 1, index),
            icon: Icon::MoveUp,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::MoveMainMenu { index, delta: -1 },
            secondary_action: None,
        });
    }
    if index + 1 < config.main_menu.len() {
        items.push(SettingsItem {
            label: "Move Later".into(),
            detail: format!("Move from #{} to #{}", index + 1, index + 2),
            icon: Icon::MoveDown,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::MoveMainMenu { index, delta: 1 },
            secondary_action: None,
        });
    }
    let current_label = entry
        .label
        .as_deref()
        .filter(|l| !l.trim().is_empty())
        .unwrap_or("Default");
    items.push(SettingsItem {
        label: "Set Label".into(),
        detail: format!("Current: {current_label} · Empty resets to default"),
        icon: Icon::Action,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::EditMainMenuLabel(index),
        secondary_action: None,
    });
    let current_icon = entry
        .icon
        .as_deref()
        .filter(|i| !i.trim().is_empty())
        .unwrap_or("Default");
    items.push(SettingsItem {
        label: "Set Icon".into(),
        detail: format!("Current: {current_icon} · Click to type · Right-click to browse"),
        icon: Icon::Palette,
        theme_icon: entry.icon.clone().unwrap_or_default(),
        active: false,
        action: SettingsAction::EditMainMenuIcon(index),
        secondary_action: Some(SettingsAction::BrowseMainMenuIcon(index)),
    });
    match config::parse_builtin(&entry.name) {
        Some(Mode::Files) => {
            items.push(SettingsItem {
                label: "Settings".into(),
                detail: format!(
                    "Sort: {} · Folders first: {} · Last opened: {}",
                    config.files.sort.label(),
                    if config.files.folders_first {
                        "On"
                    } else {
                        "Off"
                    },
                    config.files.last_opened
                ),
                icon: Icon::Settings,
                theme_icon: String::new(),
                active: false,
                action: SettingsAction::OpenView(SettingsView::FilesSettings),
                secondary_action: None,
            });
        }
        Some(Mode::Apps) => {
            items.push(SettingsItem {
                label: "Settings".into(),
                detail: format!(
                    "Last opened: {} · Rename: {}",
                    config.apps.last_opened,
                    config.apps.rename_mode.label()
                ),
                icon: Icon::Settings,
                theme_icon: String::new(),
                active: false,
                action: SettingsAction::OpenView(SettingsView::AppsSettings),
                secondary_action: None,
            });
        }
        _ => {}
    }
    items.push(SettingsItem {
        label: "Remove".into(),
        detail: format!("Remove {} from the main ring", entry.name),
        icon: Icon::Forget,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::RemoveMainMenuEntry(index),
        secondary_action: None,
    });
    items
}

fn build_files_settings_items(files: &FilesConfig) -> Vec<SettingsItem> {
    let last_opened = files.last_opened.min(MAX_LAST_OPENED);
    vec![
        SettingsItem {
            label: "Sort Files".into(),
            detail: format!("Current: {} · Click to choose sort order", files.sort.label()),
            icon: Icon::File,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::OpenView(SettingsView::FilesSort),
            secondary_action: None,
        },
        toggle_item(
            "Folders First",
            files.folders_first,
            "Show folders before files in every directory",
            "Mix folders and files using the selected sort order",
            SettingsAction::ToggleFoldersFirst,
        ),
        SettingsItem {
            label: "Last Opened".into(),
            detail: if last_opened == 0 {
                "0 · Off · Click to adjust".into()
            } else {
                format!("{last_opened} at top · Click to adjust (0–8)")
            },
            icon: Icon::Folder,
            theme_icon: String::new(),
            active: last_opened > 0,
            action: SettingsAction::AdjustSlider(SliderField::FilesRecent),
            secondary_action: None,
        },
        SettingsItem {
            label: "Reset".into(),
            detail: "Restore default Files settings".into(),
            icon: Icon::Reset,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::ResetFilesSettings,
            secondary_action: None,
        },
    ]
}

fn build_files_sort_items(files: &FilesConfig) -> Vec<SettingsItem> {
    FileSort::ALL
        .iter()
        .map(|&sort| {
            let is_active = files.sort == sort;
            SettingsItem {
                label: sort.label().into(),
                detail: if is_active {
                    format!("Active · {}", sort.description())
                } else {
                    format!("{} · Click to apply", sort.description())
                },
                icon: Icon::File,
                theme_icon: String::new(),
                active: is_active,
                action: SettingsAction::SetFileSort(sort),
                secondary_action: None,
            }
        })
        .collect()
}

fn build_apps_settings_items(apps: &AppsConfig) -> Vec<SettingsItem> {
    let last_opened = apps.last_opened.min(MAX_LAST_OPENED);
    let system_override = apps.rename_mode == AppRenameMode::DesktopOverride;
    vec![
        SettingsItem {
            label: "Last Opened".into(),
            detail: if last_opened == 0 {
                "0 · Off · Click to adjust".into()
            } else {
                format!("{last_opened} at top · Click to adjust (0–8)")
            },
            icon: Icon::App,
            theme_icon: String::new(),
            active: last_opened > 0,
            action: SettingsAction::AdjustSlider(SliderField::AppsRecent),
            secondary_action: None,
        },
        SettingsItem {
            label: "Rename Mode".into(),
            detail: format!(
                "{} · {} · Click to switch",
                apps.rename_mode.label(),
                apps.rename_mode.description()
            ),
            icon: if system_override {
                Icon::ToggleOn
            } else {
                Icon::ToggleOff
            },
            theme_icon: String::new(),
            active: system_override,
            action: SettingsAction::ToggleAppRenameMode,
            secondary_action: None,
        },
        SettingsItem {
            label: "Reset".into(),
            detail: "Restore default Applications settings & aliases".into(),
            icon: Icon::Reset,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::ResetAppsSettings,
            secondary_action: None,
        },
    ]
}

fn default_import_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn import_dir_title(prefix: &str, dir: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && dir == home
    {
        return format!("{prefix} · ~");
    }
    let leaf = dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("/");
    format!("{prefix} · {leaf}")
}

fn build_main_menu_add_items(config: &AppConfig, store: &ConfigStore) -> Vec<SettingsItem> {
    let mut items = vec![SettingsItem {
        label: "Add Menu".into(),
        detail: "Browse folders for a menu .json or .zip to install".into(),
        icon: Icon::Add,
        theme_icon: String::new(),
        active: false,
        action: SettingsAction::OpenView(SettingsView::MainMenuImport(default_import_dir())),
        secondary_action: None,
    }];
    let builtins = [
        ("files", Mode::Files),
        ("apps", Mode::Apps),
        ("windows", Mode::Windows),
        ("wifi", Mode::Wifi),
        ("bluetooth", Mode::Bluetooth),
        ("notifications", Mode::Notifications),
        ("clipboard", Mode::Clipboard),
        ("settings", Mode::Settings),
    ];
    for (name, mode) in builtins {
        let already = config
            .main_menu
            .iter()
            .any(|e| config::parse_builtin(&e.name) == Some(mode));
        if !already {
            items.push(SettingsItem {
                label: mode.title().into(),
                detail: format!("Built-in menu ({name}) · Click to add"),
                icon: builtin_icon(mode),
                theme_icon: String::new(),
                active: false,
                action: SettingsAction::AddMainMenuEntry(name.into()),
                secondary_action: None,
            });
        }
    }
    for name in store.list_custom_menus() {
        let already = config.main_menu.iter().any(|e| e.name == name);
        if !already {
            let label = store
                .load_menu(&name)
                .ok()
                .and_then(|m| m.title)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| name.clone());
            items.push(SettingsItem {
                label,
                detail: format!("Custom menu ({name}.json) · Click to add"),
                icon: Icon::CustomMenu,
                theme_icon: String::new(),
                active: false,
                action: SettingsAction::AddMainMenuEntry(name),
                secondary_action: None,
            });
        }
    }
    items
}

#[derive(Clone, Copy)]
enum ImportKind {
    Menu,
    Theme,
}

impl ImportKind {
    fn open_dir(self, path: PathBuf) -> SettingsAction {
        match self {
            Self::Menu => SettingsAction::OpenView(SettingsView::MainMenuImport(path)),
            Self::Theme => SettingsAction::OpenView(SettingsView::ThemeImport(path)),
        }
    }

    fn import_file(self, path: PathBuf) -> SettingsAction {
        match self {
            Self::Menu => SettingsAction::ImportMenuFile(path),
            Self::Theme => SettingsAction::ImportThemeFile(path),
        }
    }

    fn file_detail(self, path: &Path, is_zip: bool) -> String {
        match (self, is_zip) {
            (Self::Menu, true) => {
                format!("Menu archive (.zip) · Click to install · {}", path.display())
            }
            (Self::Menu, false) => {
                format!("Menu JSON (.json) · Click to install · {}", path.display())
            }
            (Self::Theme, true) => {
                format!("Theme archive (.zip) · Click to install · {}", path.display())
            }
            (Self::Theme, false) => {
                format!("Theme JSON (.json) · Click to install · {}", path.display())
            }
        }
    }

    fn file_icon(self, is_zip: bool) -> Icon {
        match (self, is_zip) {
            (Self::Menu, true) => Icon::CustomMenu,
            (Self::Theme, _) => Icon::Palette,
            (Self::Menu, false) => Icon::File,
        }
    }
}

fn build_main_menu_import_items(dir: &Path) -> Vec<SettingsItem> {
    build_import_items(dir, ImportKind::Menu)
}

fn build_theme_import_items(dir: &Path) -> Vec<SettingsItem> {
    build_import_items(dir, ImportKind::Theme)
}

fn build_import_items(dir: &Path, kind: ImportKind) -> Vec<SettingsItem> {
    let mut items = Vec::new();
    if let Some(parent) = dir.parent() {
        items.push(SettingsItem {
            label: "..".into(),
            detail: format!("Parent folder · {}", parent.display()),
            icon: Icon::MoveUp,
            theme_icon: String::new(),
            active: false,
            action: kind.open_dir(parent.to_path_buf()),
            secondary_action: None,
        });
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return items;
    };
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    let mut files: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            dirs.push((name.to_owned(), path));
        } else if meta.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            match ext.as_deref() {
                Some("json") => files.push((name.to_owned(), path, false)),
                Some("zip") => files.push((name.to_owned(), path, true)),
                _ => {}
            }
        }
    }
    dirs.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    files.sort_by_key(|(name, _, _)| name.to_ascii_lowercase());

    for (name, path) in dirs {
        items.push(SettingsItem {
            detail: format!("Folder · {}", path.display()),
            label: name,
            icon: Icon::Folder,
            theme_icon: String::new(),
            active: false,
            action: kind.open_dir(path),
            secondary_action: None,
        });
    }
    for (name, path, is_zip) in files {
        items.push(SettingsItem {
            detail: kind.file_detail(&path, is_zip),
            label: name,
            icon: kind.file_icon(is_zip),
            theme_icon: String::new(),
            active: true,
            action: kind.import_file(path),
            secondary_action: None,
        });
    }
    items
}

fn build_confirm_action_items(
    confirm_label: &str,
    confirm_detail: &str,
    action: SettingsAction,
    cancel_detail: &str,
) -> Vec<SettingsItem> {
    vec![
        SettingsItem {
            label: confirm_label.into(),
            detail: confirm_detail.into(),
            icon: Icon::Forget,
            theme_icon: String::new(),
            active: false,
            action,
            secondary_action: None,
        },
        SettingsItem {
            label: "Cancel".into(),
            detail: cancel_detail.into(),
            icon: Icon::Disconnect,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::GoBack,
            secondary_action: None,
        },
    ]
}

fn build_confirm_reset_items() -> Vec<SettingsItem> {
    vec![
        SettingsItem {
            label: "Reset Everything".into(),
            detail: "Overwrite reko.json with default settings".into(),
            icon: Icon::Forget,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::ResetAll,
            secondary_action: None,
        },
        SettingsItem {
            label: "Cancel".into(),
            detail: "Keep current settings".into(),
            icon: Icon::Disconnect,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::GoBack,
            secondary_action: None,
        },
    ]
}

fn build_confirm_reset_memory_items() -> Vec<SettingsItem> {
    vec![
        SettingsItem {
            label: "Clear Memory".into(),
            detail: "Reset most-used apps & folders".into(),
            icon: Icon::Forget,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::ResetMemory,
            secondary_action: None,
        },
        SettingsItem {
            label: "Cancel".into(),
            detail: "Keep saved usage memory".into(),
            icon: Icon::Disconnect,
            theme_icon: String::new(),
            active: false,
            action: SettingsAction::GoBack,
            secondary_action: None,
        },
    ]
}

/// Format a GDK key event into a ReCircles keybind string (e.g. `Ctrl+Shift+j`).
pub fn format_key_event(event: &gdk::EventKey) -> Option<String> {
    if event.is_modifier() {
        return None;
    }
    format_key_parts(event.keyval(), event.state())
}

pub fn format_key_parts(keyval: gdk::keys::Key, state: gdk::ModifierType) -> Option<String> {
    let mut mods = state
        & (gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::MOD1_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::META_MASK);
    let keyval = if keyval == gdk::keys::constants::ISO_Left_Tab {
        mods.insert(gdk::ModifierType::SHIFT_MASK);
        gdk::keys::constants::Tab
    } else {
        keyval.to_lower()
    };
    let raw_name = keyval.name()?;
    let key_name = raw_name.as_str();
    if key_name.is_empty() || keyval == gdk::keys::constants::VoidSymbol {
        return None;
    }
    let mut parts = Vec::new();
    if mods.contains(gdk::ModifierType::CONTROL_MASK) {
        parts.push("Ctrl");
    }
    if mods.contains(gdk::ModifierType::MOD1_MASK) {
        parts.push("Alt");
    }
    if mods.contains(gdk::ModifierType::SHIFT_MASK) {
        parts.push("Shift");
    }
    if mods.contains(gdk::ModifierType::SUPER_MASK) {
        parts.push("Super");
    }
    if mods.contains(gdk::ModifierType::META_MASK) {
        parts.push("Meta");
    }
    parts.push(key_name);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_store(label: &str) -> (PathBuf, ConfigStore) {
        let dir = std::env::temp_dir().join(format!(
            "recircles-settings-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        (dir.clone(), ConfigStore::from_dir(dir))
    }

    #[test]
    fn builds_all_settings_views_and_covers_all_config_fields() {
        let (dir, store) = temp_store("views");
        let cfg = AppConfig::default();

        let root = build_items(&cfg, &store, &SettingsView::Root);
        assert_eq!(root.len(), 6);

        let appearance = build_items(&cfg, &store, &SettingsView::Appearance);
        assert_eq!(appearance.len(), 8);
        let blur = appearance
            .iter()
            .find(|i| i.label == "Blur")
            .expect("Blur toggle present");
        assert_eq!(
            blur.action,
            SettingsAction::ToggleAppearance(AppearanceToggle::Blur)
        );
        assert!(blur.active);
        let ui_scale = appearance
            .iter()
            .find(|i| i.label == "UI Scale")
            .expect("UI Scale setting present");
        assert_eq!(ui_scale.action, SettingsAction::AdjustScale(10));
        assert_eq!(
            ui_scale.secondary_action,
            Some(SettingsAction::AdjustScale(-10))
        );

        let colors = build_items(&cfg, &store, &SettingsView::Colors);
        assert_eq!(colors.len(), 6);
        assert_eq!(colors[0].label, "Theme");
        assert_eq!(
            colors[0].action,
            SettingsAction::OpenView(SettingsView::ColorTheme)
        );

        let theme_view = SettingsView::ColorTheme;
        assert_eq!(theme_view.layout(), config::MenuLayout::List);
        let theme_items = build_items(&cfg, &store, &theme_view);
        assert!(theme_items.iter().any(|i| i.label == "Light Green"));
        assert_eq!(
            theme_items.last().map(|i| i.label.as_str()),
            Some("Add local theme...")
        );
        assert!(theme_items[0].active);

        // 7 ring + 3 capsule + 4 text + 9 accents = 23 color fields (+1 reset per group)
        assert_eq!(
            build_items(&cfg, &store, &SettingsView::ColorGroup(ColorGroup::Ring)).len(),
            8
        );
        assert_eq!(
            build_items(&cfg, &store, &SettingsView::ColorGroup(ColorGroup::Capsule)).len(),
            4
        );
        assert_eq!(
            build_items(&cfg, &store, &SettingsView::ColorGroup(ColorGroup::Text)).len(),
            5
        );
        assert_eq!(
            build_items(&cfg, &store, &SettingsView::ColorGroup(ColorGroup::Accents)).len(),
            10
        );

        let keybinds = build_items(&cfg, &store, &SettingsView::Keybinds);
        assert_eq!(keybinds.len(), KeybindField::ALL.len() + 2);
        assert!(keybinds.iter().any(|item| {
            item.label == "Toggle File Selection"
                && item.detail.starts_with("Ctrl+s")
                && item.action
                    == SettingsAction::OpenView(SettingsView::Keybind(KeybindField::FileSelect))
        }));
        for (field, binding) in [
            (KeybindField::FileCopyPath, "Ctrl+Alt+c"),
            (KeybindField::FilePastePath, "Ctrl+Alt+v"),
        ] {
            assert!(keybinds.iter().any(|item| {
                item.detail.starts_with(binding)
                    && item.action == SettingsAction::OpenView(SettingsView::Keybind(field))
            }));
        }

        // Activate has 2 defaults (Return, KP_Enter) + Press Key + Type Key + Reset = 5
        let activate = build_items(&cfg, &store, &SettingsView::Keybind(KeybindField::Activate));
        assert_eq!(activate.len(), 5);

        // Main menu has 8 default entries + Add Entry + Reset = 10
        let main_menu = build_items(&cfg, &store, &SettingsView::MainMenu);
        assert_eq!(main_menu.len(), 10);

        // First entry (files) has Move Later, Set Label, Set Icon, Settings, Remove (no Move Earlier)
        let first_entry = build_items(&cfg, &store, &SettingsView::MainMenuEntry(0));
        assert_eq!(first_entry.len(), 5);
        assert!(first_entry.iter().any(|i| {
            i.label == "Settings"
                && i.action == SettingsAction::OpenView(SettingsView::FilesSettings)
        }));

        // Second entry (apps) has Move Earlier, Move Later, Set Label, Set Icon, Settings, Remove
        let second_entry = build_items(&cfg, &store, &SettingsView::MainMenuEntry(1));
        assert_eq!(second_entry.len(), 6);
        assert!(second_entry.iter().any(|i| {
            i.label == "Settings"
                && i.action == SettingsAction::OpenView(SettingsView::AppsSettings)
        }));

        // Third entry (windows) has Move Earlier, Move Later, Set Label, Set Icon, Remove
        let third_entry = build_items(&cfg, &store, &SettingsView::MainMenuEntry(2));
        assert_eq!(third_entry.len(), 5);

        // Files Settings has Sort Files, Folders First, Last Opened, Reset
        let files_settings = build_items(&cfg, &store, &SettingsView::FilesSettings);
        assert_eq!(files_settings.len(), 4);
        assert_eq!(
            files_settings[0].action,
            SettingsAction::OpenView(SettingsView::FilesSort)
        );
        assert_eq!(
            files_settings[1].action,
            SettingsAction::ToggleFoldersFirst
        );
        assert!(files_settings[1].active);
        assert_eq!(
            files_settings[2].action,
            SettingsAction::AdjustSlider(SliderField::FilesRecent)
        );

        // Files Sort is a List dropdown with 6 sort options
        assert_eq!(SettingsView::FilesSort.layout(), config::MenuLayout::List);
        let sort_items = build_items(&cfg, &store, &SettingsView::FilesSort);
        assert_eq!(sort_items.len(), 6);
        assert_eq!(sort_items.iter().filter(|i| i.active).count(), 1);

        // Apps Settings has Last Opened, Rename Mode, Reset
        let apps_settings = build_items(&cfg, &store, &SettingsView::AppsSettings);
        assert_eq!(apps_settings.len(), 3);
        assert_eq!(
            apps_settings[0].action,
            SettingsAction::AdjustSlider(SliderField::AppsRecent)
        );
        assert_eq!(apps_settings[1].action, SettingsAction::ToggleAppRenameMode);

        // Confirm reset has 2 items
        let confirm = build_items(&cfg, &store, &SettingsView::ConfirmResetAll);
        assert_eq!(confirm.len(), 2);

        // Confirm reset memory has 2 items
        let confirm_mem = build_items(&cfg, &store, &SettingsView::ConfirmResetMemory);
        assert_eq!(confirm_mem.len(), 2);
        assert_eq!(confirm_mem[0].label, "Clear Memory");
        assert_eq!(confirm_mem[1].label, "Cancel");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn color_field_getters_setters_and_group_resets_work() {
        let mut colors = ColorsConfig::default();
        for group in [
            ColorGroup::Ring,
            ColorGroup::Capsule,
            ColorGroup::Text,
            ColorGroup::Accents,
        ] {
            for &field in group.fields() {
                field.set(&mut colors, "#123456".into());
                assert_eq!(field.get(&colors), "#123456");
            }
            group.reset(&mut colors);
            let defaults = ColorsConfig::default();
            for &field in group.fields() {
                assert_eq!(field.get(&colors), field.get(&defaults));
            }
        }
    }

    #[test]
    fn format_key_parts_round_trips_through_keybind_compiler() {
        let spec = format_key_parts(
            gdk::keys::constants::ISO_Left_Tab,
            gdk::ModifierType::SHIFT_MASK,
        )
        .unwrap();
        assert_eq!(spec, "Shift+Tab");

        let spec2 = format_key_parts(
            gdk::keys::constants::U,
            gdk::ModifierType::CONTROL_MASK,
        )
        .unwrap();
        assert_eq!(spec2, "Ctrl+u");

        let spec3 = format_key_parts(
            gdk::keys::constants::Delete,
            gdk::ModifierType::CONTROL_MASK,
        )
        .unwrap();
        assert_eq!(spec3, "Ctrl+Delete");

        let spec4 = format_key_parts(
            gdk::keys::constants::Delete,
            gdk::ModifierType::empty(),
        )
        .unwrap();
        assert_eq!(spec4, "Delete");

        let mut kb = KeybindsConfig::default();
        kb.previous.0.push(spec);
        kb.clear_query.0.push(spec2);
        kb.file_mark_delete.0.push(spec3);
        kb.file_delete.0.push(spec4);
        assert!(kb.compile().is_ok());
    }

    #[test]
    fn main_menu_add_lists_unpinned_builtins_and_custom_menus() {
        let (dir, store) = temp_store("add-list");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            store.menu_path("power"),
            r#"{"title":"Power Menu","items":[]}"#,
        )
        .unwrap();
        let mut cfg = AppConfig::default();
        cfg.main_menu.retain(|e| e.name != "wifi");

        let add_items = build_items(&cfg, &store, &SettingsView::MainMenuAdd);
        let labels: Vec<&str> = add_items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["Add Menu", "Wi-Fi", "Power Menu"]);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn color_theme_dropdown_lists_builtins_local_themes_and_add_option_last() {
        let (dir, store) = temp_store("themes-dropdown");
        std::fs::create_dir_all(store.themes_dir()).unwrap();
        std::fs::write(
            store.theme_path("matcha"),
            r##"{"name":"Matcha","ring":{"top":"#dff5e4"}}"##,
        )
        .unwrap();

        let cfg = AppConfig {
            colors: store.find_theme("matcha").unwrap().colors,
            ..Default::default()
        };
        let items = build_items(&cfg, &store, &SettingsView::ColorTheme);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"Light Green"));
        assert!(labels.contains(&"Matcha"));
        assert_eq!(labels.last().copied(), Some("Add local theme..."));

        let matcha = items.iter().find(|i| i.label == "Matcha").unwrap();
        assert!(matcha.active);
        assert_eq!(matcha.action, SettingsAction::ApplyTheme("matcha".into()));

        let colors_root = build_items(&cfg, &store, &SettingsView::Colors);
        assert!(colors_root[0].detail.contains("Matcha"));

        let import_items = build_items(&cfg, &store, &SettingsView::ThemeImport(store.themes_dir()));
        assert!(import_items.iter().any(|i| {
            i.label == "matcha.json"
                && i.action == SettingsAction::ImportThemeFile(store.theme_path("matcha"))
        }));

        let _ = std::fs::remove_dir_all(dir);
    }
}
