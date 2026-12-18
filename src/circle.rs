//! Circle View document schema, theme color resolution, validation, and
//! zero-dependency Markdown-lite → Pango/block AST parser.
use crate::config::{Action, SubmenuConfig, parse_hex_rgb_u8};
use crate::ring::{Palette, Rgb};
use gtk::glib;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_CIRCLE_DIAMETER: f64 = 380.0;
pub const MIN_CIRCLE_DIAMETER: f64 = 240.0;
pub const MAX_CIRCLE_DIAMETER: f64 = 720.0;
pub const DEFAULT_FONT_SIZE: f64 = 13.5;
pub const DEFAULT_LINE_SPACING: f64 = 3.0;
pub const DEFAULT_BLOCK_SPACING: f64 = 10.0;

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CircleSize {
    Px(f64),
    Preset(CircleSizePreset),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircleSizePreset {
    Ring,
    #[serde(alias = "small")]
    Sm,
    #[serde(alias = "medium")]
    Md,
    #[serde(alias = "large")]
    Lg,
    #[serde(alias = "xlarge")]
    Xl,
}

impl CircleSize {
    pub fn diameter(self) -> f64 {
        let raw = match self {
            Self::Px(px) if px.is_finite() => px,
            Self::Px(_) => DEFAULT_CIRCLE_DIAMETER,
            Self::Preset(CircleSizePreset::Ring) => 344.0,
            Self::Preset(CircleSizePreset::Sm) => 320.0,
            Self::Preset(CircleSizePreset::Md) => 380.0,
            Self::Preset(CircleSizePreset::Lg) => 460.0,
            Self::Preset(CircleSizePreset::Xl) => 560.0,
        };
        raw.clamp(MIN_CIRCLE_DIAMETER, MAX_CIRCLE_DIAMETER)
    }
}

impl<'de> Deserialize<'de> for CircleSize {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Num(f64),
            Preset(CircleSizePreset),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Num(px) => Ok(Self::Px(px)),
            Raw::Preset(p) => Ok(Self::Preset(p)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Edges {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl Edges {
    pub const fn uniform(v: f64) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    pub const fn hv(vertical: f64, horizontal: f64) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    pub fn clamped(self) -> Self {
        let c = |v: f64| if v.is_finite() { v.clamp(0.0, 160.0) } else { 0.0 };
        Self {
            top: c(self.top),
            right: c(self.right),
            bottom: c(self.bottom),
            left: c(self.left),
        }
    }

    pub fn horizontal(self) -> f64 {
        self.left + self.right
    }

    pub fn vertical(self) -> f64 {
        self.top + self.bottom
    }

    pub fn is_zero(self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

impl<'de> Deserialize<'de> for Edges {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Obj {
            top: Option<f64>,
            right: Option<f64>,
            bottom: Option<f64>,
            left: Option<f64>,
            #[serde(alias = "horizontal")]
            x: Option<f64>,
            #[serde(alias = "vertical")]
            y: Option<f64>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Scalar(f64),
            Pair([f64; 2]),
            Quad([f64; 4]),
            Obj(Obj),
        }
        let edges = match Raw::deserialize(deserializer)? {
            Raw::Scalar(v) => Self::uniform(v),
            Raw::Pair([v, h]) => Self::hv(v, h),
            Raw::Quad([t, r, b, l]) => Self {
                top: t,
                right: r,
                bottom: b,
                left: l,
            },
            Raw::Obj(o) => Self {
                top: o.top.or(o.y).unwrap_or(0.0),
                right: o.right.or(o.x).unwrap_or(0.0),
                bottom: o.bottom.or(o.y).unwrap_or(0.0),
                left: o.left.or(o.x).unwrap_or(0.0),
            },
        };
        Ok(edges.clamped())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerticalAlign {
    Top,
    #[default]
    Center,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontWeight {
    Normal,
    #[default]
    Medium,
    Semibold,
    Bold,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkupMode {
    #[default]
    #[serde(alias = "md")]
    Markdown,
    Pango,
    #[serde(alias = "none", alias = "raw")]
    Plain,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    #[default]
    Default,
    Primary,
    Subtle,
    Danger,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStyle {
    #[default]
    Bar,
    #[serde(alias = "radial", alias = "circle")]
    Ring,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatLayout {
    #[default]
    #[serde(alias = "row", alias = "inline")]
    Horizontal,
    #[serde(alias = "vertical", alias = "column")]
    Stacked,
}

/// Theme token (`"accent"`, `"muted"`, `"wifi"`, `"danger"`, ...) or hex color (`#RGB`, `#RRGGBB`, `#RRGGBBAA`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ColorSpec(pub String);

impl ColorSpec {
    pub fn resolve_rgba(&self, palette: &Palette, default_accent: Rgb) -> (Rgb, f64) {
        let trimmed = self.0.trim();
        let lower = trimmed.to_ascii_lowercase();
        let token = match lower.as_str() {
            "primary" | "text" | "fg" => Some(palette.text_primary),
            "muted" | "secondary" | "subtle" | "suggestion" => Some(palette.text_suggestion),
            "capsule" => Some(palette.text_capsule),
            "accent" => Some(default_accent),
            "custom" => Some(palette.accent_custom),
            "files" => Some(palette.accent_files),
            "apps" | "yellow" => Some(palette.accent_apps),
            "windows" | "danger" | "error" | "red" => Some(palette.accent_windows),
            "wifi" | "success" | "ok" | "green" => Some(palette.accent_wifi),
            "bluetooth" | "info" | "blue" => Some(palette.accent_bluetooth),
            "notifications" => Some(palette.accent_notifications),
            "clipboard" => Some(palette.accent_clipboard),
            "action" | "warning" | "warn" | "orange" => Some(palette.accent_action),
            "surface" | "card" | "recessed" => Some(palette.recessed_fill()),
            "divider" | "border" => Some(palette.divider),
            _ => None,
        };
        if let Some(rgb) = token {
            return (rgb, 1.0);
        }
        if let Some((r, g, b)) = parse_hex_rgb_u8(trimmed) {
            let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
            let alpha = if hex.len() == 8 {
                u8::from_str_radix(&hex[6..8], 16)
                    .map_or(1.0, |a| f64::from(a) / 255.0)
            } else {
                1.0
            };
            return (
                (f64::from(r) / 255.0, f64::from(g) / 255.0, f64::from(b) / 255.0),
                alpha,
            );
        }
        (default_accent, 1.0)
    }

    pub fn resolve_rgb(&self, palette: &Palette, default_accent: Rgb) -> Rgb {
        self.resolve_rgba(palette, default_accent).0
    }

    pub fn is_valid(&self) -> bool {
        let trimmed = self.0.trim();
        if trimmed.is_empty() {
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "primary"
                | "text"
                | "fg"
                | "muted"
                | "secondary"
                | "subtle"
                | "suggestion"
                | "capsule"
                | "accent"
                | "custom"
                | "files"
                | "apps"
                | "yellow"
                | "windows"
                | "danger"
                | "error"
                | "red"
                | "wifi"
                | "success"
                | "ok"
                | "green"
                | "bluetooth"
                | "info"
                | "blue"
                | "notifications"
                | "clipboard"
                | "action"
                | "warning"
                | "warn"
                | "orange"
                | "surface"
                | "card"
                | "recessed"
                | "divider"
                | "border"
        ) {
            return true;
        }
        parse_hex_rgb_u8(trimmed).is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListItem {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

impl<'de> Deserialize<'de> for ListItem {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Obj {
            #[serde(alias = "content", alias = "label")]
            text: String,
            #[serde(default)]
            checked: Option<bool>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Obj(Obj),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Text(text) => Ok(Self {
                text,
                checked: None,
            }),
            Raw::Obj(obj) => Ok(Self {
                text: obj.text,
                checked: obj.checked,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CircleBlock {
    #[serde(alias = "paragraph", alias = "heading", alias = "label")]
    Text {
        #[serde(alias = "text", alias = "value")]
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weight: Option<FontWeight>,
        #[serde(default, skip_serializing_if = "is_false")]
        italic: bool,
        #[serde(default, alias = "monospace", skip_serializing_if = "is_false")]
        mono: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<TextAlign>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line_spacing: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_lines: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        markup: Option<MarkupMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<Edges>,
        #[serde(default, alias = "bg", skip_serializing_if = "Option::is_none")]
        background: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    #[serde(alias = "md")]
    Markdown {
        #[serde(default, alias = "text", skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, alias = "path", skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<TextAlign>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "img", alias = "icon")]
    Image {
        #[serde(alias = "path", alias = "icon")]
        src: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f64>,
        #[serde(default)]
        fit: ImageFit,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
        #[serde(default, skip_serializing_if = "is_false")]
        circle: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<TextAlign>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "space")]
    Spacer {
        #[serde(default, alias = "height", skip_serializing_if = "Option::is_none")]
        size: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f64>,
    },
    #[serde(alias = "hr", alias = "separator", alias = "line")]
    Divider {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inset: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "hstack")]
    Row {
        #[serde(
            default,
            alias = "children",
            alias = "blocks",
            deserialize_with = "deserialize_blocks"
        )]
        items: Vec<CircleBlock>,
        #[serde(default, alias = "spacing", skip_serializing_if = "Option::is_none")]
        gap: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<TextAlign>,
        #[serde(default)]
        valign: VerticalAlign,
        #[serde(default, skip_serializing_if = "is_false")]
        wrap: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<Edges>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
        #[serde(default, alias = "bg", skip_serializing_if = "Option::is_none")]
        background: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    #[serde(alias = "col", alias = "vstack", alias = "card", alias = "box")]
    Column {
        #[serde(
            default,
            alias = "children",
            alias = "blocks",
            deserialize_with = "deserialize_blocks"
        )]
        items: Vec<CircleBlock>,
        #[serde(default, alias = "spacing", skip_serializing_if = "Option::is_none")]
        gap: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        align: Option<TextAlign>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        padding: Option<Edges>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
        #[serde(default, alias = "bg", skip_serializing_if = "Option::is_none")]
        background: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    Table {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<String>,
        #[serde(default)]
        rows: Vec<Vec<String>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        alignments: Vec<TextAlign>,
        #[serde(default = "default_true")]
        striped: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "code_block")]
    Code {
        #[serde(alias = "text")]
        content: String,
        #[serde(default, alias = "lang", skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "blockquote")]
    Quote {
        #[serde(alias = "text")]
        content: String,
        #[serde(default, alias = "color", skip_serializing_if = "Option::is_none")]
        accent: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    List {
        items: Vec<ListItem>,
        #[serde(default, skip_serializing_if = "is_false")]
        ordered: bool,
        #[serde(default, alias = "gap", skip_serializing_if = "Option::is_none")]
        spacing: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "btn")]
    Button {
        #[serde(alias = "text", alias = "title")]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, alias = "left_click", alias = "left", skip_serializing_if = "Option::is_none")]
        action: Option<Box<Action>>,
        #[serde(default, alias = "right", skip_serializing_if = "Option::is_none")]
        right_click: Option<Box<Action>>,
        #[serde(default)]
        style: ButtonStyle,
        #[serde(default, alias = "color", skip_serializing_if = "Option::is_none")]
        accent: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "is_false")]
        full_width: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "bar", alias = "gauge", alias = "meter")]
    Progress {
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        #[serde(default)]
        style: ProgressStyle,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_text: Option<String>,
        #[serde(default = "default_true")]
        show_value: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<f64>,
        #[serde(default, alias = "color", skip_serializing_if = "Option::is_none")]
        accent: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "pill", alias = "tag", alias = "chip")]
    Badge {
        #[serde(alias = "text")]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, alias = "color", skip_serializing_if = "Option::is_none")]
        accent: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
    #[serde(alias = "kv", alias = "metric", alias = "key_value")]
    Stat {
        label: String,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default)]
        layout: StatLayout,
        #[serde(default, alias = "color", skip_serializing_if = "Option::is_none")]
        accent: Option<ColorSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin: Option<Edges>,
    },
}

fn deserialize_blocks<'de, D>(deserializer: D) -> Result<Vec<CircleBlock>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Text(String),
        Block(Box<CircleBlock>),
    }
    let raw = Vec::<Entry>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .map(|entry| match entry {
            Entry::Text(content) => CircleBlock::plain_text(content),
            Entry::Block(b) => *b,
        })
        .collect())
}

impl CircleBlock {
    pub fn plain_text(content: String) -> Self {
        Self::Text {
            content,
            size: None,
            weight: None,
            italic: false,
            mono: false,
            align: None,
            color: None,
            line_spacing: None,
            max_lines: None,
            markup: None,
            margin: None,
            padding: None,
            background: None,
            radius: None,
        }
    }

    pub fn heading(content: String, level: usize, align: Option<TextAlign>) -> Self {
        let size = match level {
            1 => 20.0,
            2 => 16.5,
            3 => 14.5,
            _ => 13.5,
        };
        let top = match level {
            1 => 2.0,
            2 => 4.0,
            _ => 3.0,
        };
        Self::Text {
            content,
            size: Some(size),
            weight: Some(FontWeight::Bold),
            italic: false,
            mono: false,
            align,
            color: None,
            line_spacing: Some(2.0),
            max_lines: None,
            markup: Some(MarkupMode::Markdown),
            margin: Some(Edges {
                top,
                right: 0.0,
                bottom: 2.0,
                left: 0.0,
            }),
            padding: None,
            background: None,
            radius: None,
        }
    }

    pub fn collect_images(&self, out: &mut Vec<String>) {
        match self {
            Self::Image { src, .. } if !src.trim().is_empty() => out.push(src.clone()),
            Self::Button { icon: Some(src), .. } | Self::Badge { icon: Some(src), .. }
                if !src.trim().is_empty() =>
            {
                out.push(src.clone());
            }
            Self::Row { items, .. } | Self::Column { items, .. } => {
                for child in items {
                    child.collect_images(out);
                }
            }
            _ => {}
        }
    }

    pub fn validate(&self, scope: &str, submenus: &BTreeMap<String, SubmenuConfig>) -> Result<(), String> {
        match self {
            Self::Text {
                color, background, ..
            } => {
                validate_opt_color(scope, "text color", color)?;
                validate_opt_color(scope, "text background", background)?;
            }
            Self::Markdown { content, file, .. } => {
                if content.as_deref().is_none_or(|c| c.is_empty())
                    && file.as_deref().is_none_or(|f| f.trim().is_empty())
                {
                    return Err(format!("{scope}: markdown block requires content or file."));
                }
            }
            Self::Image { src, .. } => {
                if src.trim().is_empty() {
                    return Err(format!("{scope}: image block requires a non-empty src."));
                }
            }
            Self::Divider { color, .. } => {
                validate_opt_color(scope, "divider color", color)?;
            }
            Self::Row {
                items, background, ..
            }
            | Self::Column {
                items, background, ..
            } => {
                validate_opt_color(scope, "container background", background)?;
                for child in items {
                    child.validate(scope, submenus)?;
                }
            }
            Self::Quote { accent, .. } => {
                validate_opt_color(scope, "quote accent", accent)?;
            }
            Self::Button {
                label,
                action,
                right_click,
                accent,
                ..
            } => {
                if label.trim().is_empty() {
                    return Err(format!("{scope}: button label cannot be empty."));
                }
                validate_opt_color(scope, "button accent", accent)?;
                if action.is_none() && right_click.is_none() {
                    return Err(format!(
                        "{scope}: button {label:?} requires an action (command, submenu, reload, input, options, or circle)."
                    ));
                }
                for (slot, act) in [("action", action.as_deref()), ("right_click", right_click.as_deref())] {
                    if let Some(act) = act {
                        crate::config::validate_action_for(scope, label, slot, act, submenus)?;
                    }
                }
            }
            Self::Progress {
                value, max, accent, ..
            } => {
                if !value.is_finite() {
                    return Err(format!("{scope}: progress value must be finite."));
                }
                if let Some(m) = max
                    && (!m.is_finite() || *m <= 0.0)
                {
                    return Err(format!("{scope}: progress max must be > 0."));
                }
                validate_opt_color(scope, "progress accent", accent)?;
            }
            Self::Badge { label, accent, .. } => {
                if label.trim().is_empty() {
                    return Err(format!("{scope}: badge label cannot be empty."));
                }
                validate_opt_color(scope, "badge accent", accent)?;
            }
            Self::Stat { accent, .. } => {
                validate_opt_color(scope, "stat accent", accent)?;
            }
            Self::Spacer { .. } | Self::Table { .. } | Self::Code { .. } | Self::List { .. } => {}
        }
        Ok(())
    }
}

fn validate_opt_color(scope: &str, field: &str, color: &Option<ColorSpec>) -> Result<(), String> {
    if let Some(spec) = color
        && !spec.is_valid()
    {
        return Err(format!(
            "{scope}: invalid {field} {:?} (expected theme token or #RGB/#RRGGBB/#RRGGBBAA).",
            spec.0
        ));
    }
    Ok(())
}

/// Circle View configuration fields flattened onto `MenuConfig` and `SubmenuConfig`,
/// and reused inside inline `ActionObject.circle` specs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CircleConfig {
    #[serde(default, alias = "diameter", skip_serializing_if = "Option::is_none")]
    pub size: Option<CircleSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<Edges>,
    #[serde(default, alias = "gap", skip_serializing_if = "Option::is_none")]
    pub spacing: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<TextAlign>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_spacing: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<ColorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<ColorSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_title: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markup: Option<MarkupMode>,
    #[serde(
        default,
        alias = "markdown",
        alias = "body",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<String>,
    #[serde(
        default,
        alias = "file",
        alias = "markdown_file",
        skip_serializing_if = "Option::is_none"
    )]
    pub text_file: Option<String>,
    #[serde(
        default,
        alias = "content",
        alias = "elements",
        deserialize_with = "deserialize_blocks",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub blocks: Vec<CircleBlock>,
}

impl CircleConfig {
    pub fn diameter(&self) -> f64 {
        self.size
            .map_or(DEFAULT_CIRCLE_DIAMETER, CircleSize::diameter)
    }

    pub fn padding_edges(&self) -> Edges {
        self.padding.map_or(Edges::uniform(0.0), Edges::clamped)
    }

    pub fn block_spacing(&self) -> f64 {
        self.spacing
            .filter(|v| v.is_finite())
            .map_or(DEFAULT_BLOCK_SPACING, |v| v.clamp(0.0, 64.0))
    }

    pub fn default_align(&self) -> TextAlign {
        self.align.unwrap_or(TextAlign::Center)
    }

    pub fn base_font_size(&self) -> f64 {
        self.font_size
            .filter(|v| v.is_finite())
            .map_or(DEFAULT_FONT_SIZE, |v| v.clamp(8.0, 48.0))
    }

    pub fn base_line_spacing(&self) -> f64 {
        self.line_spacing
            .filter(|v| v.is_finite())
            .map_or(DEFAULT_LINE_SPACING, |v| v.clamp(0.0, 32.0))
    }

    pub fn default_markup(&self) -> MarkupMode {
        self.markup.unwrap_or(MarkupMode::Markdown)
    }

    pub fn show_title(&self) -> bool {
        self.show_title.unwrap_or(true)
    }

    pub fn has_content(&self) -> bool {
        self.text.as_deref().is_some_and(|t| !t.is_empty())
            || self.text_file.as_deref().is_some_and(|f| !f.trim().is_empty())
            || !self.blocks.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.size.is_none()
            && self.padding.is_none()
            && self.spacing.is_none()
            && self.align.is_none()
            && self.font_size.is_none()
            && self.line_spacing.is_none()
            && self.text_color.is_none()
            && self.accent.is_none()
            && self.show_title.is_none()
            && self.markup.is_none()
            && self.text.is_none()
            && self.text_file.is_none()
            && self.blocks.is_empty()
    }

    pub fn validate(
        &self,
        scope: &str,
        submenus: &BTreeMap<String, SubmenuConfig>,
        require_content: bool,
    ) -> Result<(), String> {
        validate_opt_color(scope, "text_color", &self.text_color)?;
        validate_opt_color(scope, "accent", &self.accent)?;
        if require_content && !self.has_content() {
            return Err(format!(
                "{scope} with circle layout requires text, text_file, blocks, or on_open."
            ));
        }
        for block in &self.blocks {
            block.validate(scope, submenus)?;
        }
        Ok(())
    }

    /// Expands shorthand `text`, `text_file`, and nested `CircleBlock::Markdown`
    /// blocks into a flat/structured AST ready for layout and rendering.
    pub fn expand_blocks(&self, base_dir: &Path) -> Vec<CircleBlock> {
        let mut out = Vec::new();
        let default_mode = self.default_markup();

        if let Some(file_spec) = self.text_file.as_deref().filter(|s| !s.trim().is_empty()) {
            match read_text_file(base_dir, file_spec) {
                Ok(raw) => push_text_source(&mut out, &raw, default_mode, self.align),
                Err(err) => out.push(error_callout_block(err)),
            }
        }
        if let Some(text) = self.text.as_deref().filter(|s| !s.is_empty()) {
            push_text_source(&mut out, text, default_mode, self.align);
        }

        for block in &self.blocks {
            expand_block_into(block, base_dir, self.align, &mut out);
        }
        out
    }
}

fn push_text_source(
    out: &mut Vec<CircleBlock>,
    raw: &str,
    mode: MarkupMode,
    align: Option<TextAlign>,
) {
    match mode {
        MarkupMode::Markdown => out.extend(parse_markdown_blocks(raw, align)),
        MarkupMode::Pango | MarkupMode::Plain => {
            out.push(CircleBlock::Text {
                content: raw.to_owned(),
                size: None,
                weight: None,
                italic: false,
                mono: false,
                align,
                color: None,
                line_spacing: None,
                max_lines: None,
                markup: Some(mode),
                margin: None,
                padding: None,
                background: None,
                radius: None,
            });
        }
    }
}

fn expand_block_into(
    block: &CircleBlock,
    base_dir: &Path,
    default_align: Option<TextAlign>,
    out: &mut Vec<CircleBlock>,
) {
    match block {
        CircleBlock::Markdown {
            content,
            file,
            align,
            margin,
        } => {
            let eff_align = (*align).or(default_align);
            let mut parsed = Vec::new();
            if let Some(f) = file.as_deref().filter(|s| !s.trim().is_empty()) {
                match read_text_file(base_dir, f) {
                    Ok(raw) => parsed.extend(parse_markdown_blocks(&raw, eff_align)),
                    Err(err) => parsed.push(error_callout_block(err)),
                }
            }
            if let Some(c) = content.as_deref().filter(|s| !s.is_empty()) {
                parsed.extend(parse_markdown_blocks(c, eff_align));
            }
            if let Some(m) = margin
                && !m.is_zero()
            {
                out.push(CircleBlock::Column {
                    items: parsed,
                    gap: None,
                    align: eff_align,
                    padding: None,
                    margin: Some(*m),
                    background: None,
                    radius: None,
                });
            } else {
                out.extend(parsed);
            }
        }
        CircleBlock::Row {
            items,
            gap,
            align,
            valign,
            wrap,
            padding,
            margin,
            background,
            radius,
        } => {
            let mut expanded = Vec::with_capacity(items.len());
            for child in items {
                expand_block_into(child, base_dir, (*align).or(default_align), &mut expanded);
            }
            out.push(CircleBlock::Row {
                items: expanded,
                gap: *gap,
                align: *align,
                valign: *valign,
                wrap: *wrap,
                padding: *padding,
                margin: *margin,
                background: background.clone(),
                radius: *radius,
            });
        }
        CircleBlock::Column {
            items,
            gap,
            align,
            padding,
            margin,
            background,
            radius,
        } => {
            let mut expanded = Vec::with_capacity(items.len());
            for child in items {
                expand_block_into(child, base_dir, (*align).or(default_align), &mut expanded);
            }
            out.push(CircleBlock::Column {
                items: expanded,
                gap: *gap,
                align: *align,
                padding: *padding,
                margin: *margin,
                background: background.clone(),
                radius: *radius,
            });
        }
        other => out.push(other.clone()),
    }
}

fn error_callout_block(message: String) -> CircleBlock {
    CircleBlock::Quote {
        content: message,
        accent: Some(ColorSpec("danger".into())),
        margin: None,
    }
}

pub fn resolve_asset_path(base_dir: &Path, spec: &str) -> PathBuf {
    let trimmed = spec.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

fn read_text_file(base_dir: &Path, spec: &str) -> Result<String, String> {
    let path = resolve_asset_path(base_dir, spec);
    fs::read_to_string(&path).map_err(|err| format!("Could not read {}: {err}", path.display()))
}

/// Inline Circle View spec on `ActionObject` (`"circle": "# Quick Note"` or `"circle": { ... }`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CircleSpec {
    Text(String),
    Config(Box<InlineCircleConfig>),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InlineCircleConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(flatten)]
    pub circle: CircleConfig,
}

impl CircleSpec {
    pub fn to_submenu(&self, fallback_title: &str) -> SubmenuConfig {
        match self {
            Self::Text(text) => SubmenuConfig {
                title: Some(fallback_title.to_owned()),
                layout: crate::config::MenuLayout::Circle,
                circle: CircleConfig {
                    text: Some(text.clone()),
                    ..CircleConfig::default()
                },
                ..SubmenuConfig::default()
            },
            Self::Config(cfg) => SubmenuConfig {
                title: cfg
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| Some(fallback_title.to_owned())),
                layout: crate::config::MenuLayout::Circle,
                circle: cfg.circle.clone(),
                ..SubmenuConfig::default()
            },
        }
    }

    pub fn validate(&self, scope: &str, submenus: &BTreeMap<String, SubmenuConfig>) -> Result<(), String> {
        match self {
            Self::Text(t) if t.trim().is_empty() => {
                Err(format!("{scope}: inline circle text cannot be empty."))
            }
            Self::Text(_) => Ok(()),
            Self::Config(cfg) => cfg.circle.validate(scope, submenus, true),
        }
    }
}

/// Converts a Markdown-lite document into structured `CircleBlock` nodes.
pub fn parse_markdown_blocks(input: &str, default_align: Option<TextAlign>) -> Vec<CircleBlock> {
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block: ```lang
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim();
            let language = (!lang.is_empty()).then(|| lang.to_owned());
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if lines[i].trim().starts_with("```") {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(CircleBlock::Code {
                content: code_lines.join("\n"),
                language,
                size: None,
                margin: None,
            });
            continue;
        }

        // Headings: # .. ####
        if let Some((level, heading_text)) = parse_heading_line(trimmed) {
            blocks.push(CircleBlock::heading(heading_text.to_owned(), level, default_align));
            i += 1;
            continue;
        }

        // Horizontal rule: ---, ***, ___
        if is_horizontal_rule(trimmed) {
            blocks.push(CircleBlock::Divider {
                color: None,
                thickness: None,
                inset: None,
                margin: None,
            });
            i += 1;
            continue;
        }

        // Standalone image line: ![alt](src)
        if let Some((alt, src)) = parse_standalone_image(trimmed) {
            blocks.push(CircleBlock::Image {
                src: src.to_owned(),
                width: None,
                height: None,
                fit: ImageFit::Contain,
                radius: Some(8.0),
                circle: false,
                align: default_align,
                caption: (!alt.is_empty()).then(|| alt.to_owned()),
                margin: None,
            });
            i += 1;
            continue;
        }

        // Blockquote: > ...
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                let Some(rest) = t.strip_prefix('>') else {
                    break;
                };
                quote_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
                i += 1;
            }
            blocks.push(CircleBlock::Quote {
                content: quote_lines.join("\n"),
                accent: None,
                margin: None,
            });
            continue;
        }

        // GFM pipe table: header row + separator row (| --- | :---: | ---: |)
        if i + 1 < lines.len()
            && trimmed.contains('|')
            && let Some(alignments) = parse_table_separator(lines[i + 1].trim())
        {
            let headers = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trim = lines[i].trim();
                if row_trim.is_empty() || !row_trim.contains('|') {
                    break;
                }
                rows.push(split_table_row(row_trim));
                i += 1;
            }
            blocks.push(CircleBlock::Table {
                headers,
                rows,
                alignments,
                striped: true,
                margin: None,
            });
            continue;
        }

        // Unordered or task list: - item / * item / + item / - [x] item
        if let Some(first_item) = parse_unordered_list_item(trimmed) {
            let mut items = vec![first_item];
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                let Some(item) = parse_unordered_list_item(t) else {
                    break;
                };
                items.push(item);
                i += 1;
            }
            blocks.push(CircleBlock::List {
                items,
                ordered: false,
                spacing: None,
                margin: None,
            });
            continue;
        }

        // Ordered list: 1. item
        if let Some(first_text) = parse_ordered_list_item(trimmed) {
            let mut items = vec![ListItem {
                text: first_text.to_owned(),
                checked: None,
            }];
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                let Some(text) = parse_ordered_list_item(t) else {
                    break;
                };
                items.push(ListItem {
                    text: text.to_owned(),
                    checked: None,
                });
                i += 1;
            }
            blocks.push(CircleBlock::List {
                items,
                ordered: true,
                spacing: None,
                margin: None,
            });
            continue;
        }

        // Regular paragraph (consume until blank line or next block opener)
        let mut para = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("```")
                || parse_heading_line(t).is_some()
                || is_horizontal_rule(t)
                || parse_standalone_image(t).is_some()
                || t.starts_with('>')
                || parse_unordered_list_item(t).is_some()
                || parse_ordered_list_item(t).is_some()
                || (i + 1 < lines.len()
                    && t.contains('|')
                    && parse_table_separator(lines[i + 1].trim()).is_some())
            {
                break;
            }
            para.push(t);
            i += 1;
        }
        blocks.push(CircleBlock::Text {
            content: para.join("\n"),
            size: None,
            weight: None,
            italic: false,
            mono: false,
            align: default_align,
            color: None,
            line_spacing: None,
            max_lines: None,
            markup: Some(MarkupMode::Markdown),
            margin: None,
            padding: None,
            background: None,
            radius: None,
        });
    }

    blocks
}

fn parse_heading_line(line: &str) -> Option<(usize, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes, text))
}

fn is_horizontal_rule(line: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in line.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        match marker {
            None => marker = Some(ch),
            Some(m) if m != ch => return false,
            _ => {}
        }
        count += 1;
    }
    count >= 3
}

fn parse_standalone_image(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("![")?;
    let close_alt = rest.find("](")?;
    let alt = &rest[..close_alt];
    let after = &rest[close_alt + 2..];
    let src = after.strip_suffix(')')?.trim();
    if src.is_empty() || src.contains(')') {
        return None;
    }
    Some((alt.trim(), src))
}

fn parse_unordered_list_item(line: &str) -> Option<ListItem> {
    let rest = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))?;
    if let Some(task) = rest.strip_prefix("[ ] ") {
        return Some(ListItem {
            text: task.trim().to_owned(),
            checked: Some(false),
        });
    }
    if let Some(task) = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))
    {
        return Some(ListItem {
            text: task.trim().to_owned(),
            checked: Some(true),
        });
    }
    Some(ListItem {
        text: rest.trim().to_owned(),
        checked: None,
    })
}

fn parse_ordered_list_item(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = line[digits..].strip_prefix(". ")?;
    Some(rest.trim())
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    trimmed
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect()
}

fn parse_table_separator(line: &str) -> Option<Vec<TextAlign>> {
    if !line.contains('-') || !line.contains('|') {
        return None;
    }
    let cells = split_table_row(line);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in &cells {
        let t = cell.trim();
        let left_colon = t.starts_with(':');
        let right_colon = t.ends_with(':');
        let dashes = t.trim_matches(':');
        if dashes.len() < 3 || !dashes.bytes().all(|b| b == b'-') {
            return None;
        }
        let align = match (left_colon, right_colon) {
            (true, true) => TextAlign::Center,
            (false, true) => TextAlign::Right,
            _ => TextAlign::Left,
        };
        aligns.push(align);
    }
    Some(aligns)
}

pub fn rgb_to_hex((r, g, b): Rgb) -> String {
    let to_u8 = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", to_u8(r), to_u8(g), to_u8(b))
}

/// Converts text into validated Pango markup according to `mode`.
/// In `MarkupMode::Pango`, malformed markup safely falls back to escaped plain text.
pub fn to_pango_markup(text: &str, mode: MarkupMode, accent: Rgb) -> String {
    match mode {
        MarkupMode::Plain => glib::markup_escape_text(text).to_string(),
        MarkupMode::Pango => {
            if gtk::pango::parse_markup(text, '\0').is_ok() {
                text.to_owned()
            } else {
                glib::markup_escape_text(text).to_string()
            }
        }
        MarkupMode::Markdown => inline_markdown_to_pango(text, &rgb_to_hex(accent)),
    }
}

/// Parses inline Markdown (`***bold italic***`, `**bold**`, `*italic*`, `_italic_`,
/// `~~strike~~`, `` `code` ``, `[label](url)`, backslash escapes) into XML-safe Pango markup.
pub fn inline_markdown_to_pango(input: &str, accent_hex: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 16);
    let mut i = 0;

    while i < bytes.len() {
        // Backslash escape for punctuation
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = input[i + 1..].chars().next().unwrap();
            if matches!(next, '*' | '_' | '`' | '~' | '[' | ']' | '\\') {
                out.push_str(&glib::markup_escape_text(&next.to_string()));
                i += 1 + next.len_utf8();
                continue;
            }
        }

        // Inline code: `...`
        if bytes[i] == b'`'
            && let Some(rel_end) = input[i + 1..].find('`')
            && rel_end > 0
        {
            let code = &input[i + 1..i + 1 + rel_end];
            out.push_str("<tt><span alpha=\"92%\">");
            out.push_str(&glib::markup_escape_text(code));
            out.push_str("</span></tt>");
            i += rel_end + 2;
            continue;
        }

        // Markdown link: [label](url) -> accent underlined label
        if bytes[i] == b'['
            && let Some(rel_close) = input[i + 1..].find("](")
        {
            let label = &input[i + 1..i + 1 + rel_close];
            let after_mid = i + 1 + rel_close + 2;
            if let Some(rel_paren) = input[after_mid..].find(')')
                && !label.is_empty()
                && !label.contains('\n')
            {
                out.push_str("<span foreground=\"");
                out.push_str(accent_hex);
                out.push_str("\" underline=\"single\">");
                out.push_str(&inline_markdown_to_pango(label, accent_hex));
                out.push_str("</span>");
                i = after_mid + rel_paren + 1;
                continue;
            }
        }

        // Bold + Italic: ***...***
        if input[i..].starts_with("***")
            && let Some(rel_end) = find_closing_delim(&input[i + 3..], "***")
        {
            let inner = &input[i + 3..i + 3 + rel_end];
            out.push_str("<b><i>");
            out.push_str(&inline_markdown_to_pango(inner, accent_hex));
            out.push_str("</i></b>");
            i += rel_end + 6;
            continue;
        }

        // Bold: **...** or __...__
        if (input[i..].starts_with("**") || input[i..].starts_with("__"))
            && let delim = &input[i..i + 2]
            && let Some(rel_end) = find_closing_delim(&input[i + 2..], delim)
        {
            let inner = &input[i + 2..i + 2 + rel_end];
            out.push_str("<b>");
            out.push_str(&inline_markdown_to_pango(inner, accent_hex));
            out.push_str("</b>");
            i += rel_end + 4;
            continue;
        }

        // Strikethrough: ~~...~~
        if input[i..].starts_with("~~")
            && let Some(rel_end) = find_closing_delim(&input[i + 2..], "~~")
        {
            let inner = &input[i + 2..i + 2 + rel_end];
            out.push_str("<s>");
            out.push_str(&inline_markdown_to_pango(inner, accent_hex));
            out.push_str("</s>");
            i += rel_end + 4;
            continue;
        }

        // Italic: *...* (not space after opener) or word-bounded _..._
        if bytes[i] == b'*'
            && i + 1 < bytes.len()
            && !bytes[i + 1].is_ascii_whitespace()
            && bytes[i + 1] != b'*'
            && let Some(rel_end) = find_closing_single(&input[i + 1..], b'*')
        {
            let inner = &input[i + 1..i + 1 + rel_end];
            out.push_str("<i>");
            out.push_str(&inline_markdown_to_pango(inner, accent_hex));
            out.push_str("</i>");
            i += rel_end + 2;
            continue;
        }

        if bytes[i] == b'_'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && i + 1 < bytes.len()
            && !bytes[i + 1].is_ascii_whitespace()
            && bytes[i + 1] != b'_'
            && let Some(rel_end) = find_closing_underscore(&input[i + 1..])
        {
            let inner = &input[i + 1..i + 1 + rel_end];
            out.push_str("<i>");
            out.push_str(&inline_markdown_to_pango(inner, accent_hex));
            out.push_str("</i>");
            i += rel_end + 2;
            continue;
        }

        // Plain character (escaped for XML/Pango)
        let ch = input[i..].chars().next().unwrap();
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }

    out
}

fn find_closing_delim(haystack: &str, delim: &str) -> Option<usize> {
    if haystack.is_empty() || haystack.starts_with(char::is_whitespace) {
        return None;
    }
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(delim) {
        let idx = offset + pos;
        if idx > 0
            && !haystack[..idx].ends_with(char::is_whitespace)
            && !haystack[..idx].ends_with('\\')
        {
            return Some(idx);
        }
        offset = idx + 1;
    }
    None
}

fn find_closing_single(haystack: &str, ch: u8) -> Option<usize> {
    let bytes = haystack.as_bytes();
    (0..bytes.len()).find(|&idx| {
        bytes[idx] == ch
            && idx > 0
            && !bytes[idx - 1].is_ascii_whitespace()
            && bytes[idx - 1] != b'\\'
            && (idx + 1 >= bytes.len() || bytes[idx + 1] != ch)
    })
}

fn find_closing_underscore(haystack: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    (0..bytes.len()).find(|&idx| {
        bytes[idx] == b'_'
            && idx > 0
            && !bytes[idx - 1].is_ascii_whitespace()
            && bytes[idx - 1] != b'\\'
            && (idx + 1 >= bytes.len() || !bytes[idx + 1].is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MenuConfig;

    #[test]
    fn circle_size_edges_and_colors_parse_all_shorthands_and_clamp() {
        let cfg: CircleConfig = serde_json::from_str(
            r##"{
                "size": "lg",
                "padding": [12, 20],
                "spacing": 14,
                "align": "left",
                "text_color": "muted",
                "accent": "#ff8000",
                "blocks": [
                    "Simple string block",
                    { "type": "spacer", "size": 8 },
                    { "type": "divider", "color": "wifi" }
                ]
            }"##,
        )
        .unwrap();
        assert_eq!(cfg.diameter(), 460.0);
        assert_eq!(cfg.padding_edges(), Edges::hv(12.0, 20.0));
        assert_eq!(cfg.block_spacing(), 14.0);
        assert_eq!(cfg.default_align(), TextAlign::Left);
        assert_eq!(cfg.blocks.len(), 3);
        assert!(matches!(cfg.blocks[0], CircleBlock::Text { ref content, .. } if content == "Simple string block"));

        // Numeric size clamping and object/quad edges.
        let huge: CircleConfig = serde_json::from_str(
            r#"{ "size": 9999, "padding": { "top": 10, "x": 16, "bottom": -4 } }"#,
        )
        .unwrap();
        assert_eq!(huge.diameter(), MAX_CIRCLE_DIAMETER);
        assert_eq!(
            huge.padding_edges(),
            Edges {
                top: 10.0,
                right: 16.0,
                bottom: 0.0,
                left: 16.0
            }
        );

        let tiny: CircleConfig =
            serde_json::from_str(r#"{ "size": 50, "padding": [1, 2, 3, 4] }"#).unwrap();
        assert_eq!(tiny.diameter(), MIN_CIRCLE_DIAMETER);
        assert_eq!(
            tiny.padding_edges(),
            Edges {
                top: 1.0,
                right: 2.0,
                bottom: 3.0,
                left: 4.0
            }
        );

        let p = Palette::default();
        assert_eq!(ColorSpec("wifi".into()).resolve_rgb(&p, p.accent_custom), p.accent_wifi);
        assert_eq!(ColorSpec("danger".into()).resolve_rgb(&p, p.accent_custom), p.accent_windows);
        let (rgb, a) = ColorSpec("#ff000080".into()).resolve_rgba(&p, p.accent_custom);
        assert!((rgb.0 - 1.0).abs() < 1e-6 && rgb.1 == 0.0 && rgb.2 == 0.0);
        assert!((a - 128.0 / 255.0).abs() < 1e-3);
        assert!(!ColorSpec("not_a_real_color".into()).is_valid());
    }

    #[test]
    fn markdown_parser_handles_headings_lists_tasks_quotes_code_images_and_tables() {
        let md = "\
# Welcome

Hello **world** & *friends* with `my_code` and ~~old~~ [docs](https://rekosk.dev).

> Stay minimal

- [x] Done task
- [ ] Open task

1. First
2. Second

---

![Logo](~/logo.png)

```rust
let x = a < b && c > d;
```

| Name | Score |
| :--- | ---: |
| Alpha | 100 |
| Beta | 85 |
";
        let blocks = parse_markdown_blocks(md, Some(TextAlign::Left));
        assert!(matches!(blocks[0], CircleBlock::Text { ref content, size: Some(20.0), .. } if content == "Welcome"));
        assert!(matches!(blocks[1], CircleBlock::Text { ref content, .. } if content.contains("**world**")));
        assert!(matches!(blocks[2], CircleBlock::Quote { ref content, .. } if content == "Stay minimal"));
        assert!(matches!(
            &blocks[3],
            CircleBlock::List { items, ordered: false, .. }
                if items.len() == 2 && items[0].checked == Some(true) && items[1].checked == Some(false)
        ));
        assert!(matches!(
            &blocks[4],
            CircleBlock::List { items, ordered: true, .. }
                if items.len() == 2 && items[0].text == "First"
        ));
        assert!(matches!(blocks[5], CircleBlock::Divider { .. }));
        assert!(matches!(
            &blocks[6],
            CircleBlock::Image { src, caption: Some(cap), .. } if src == "~/logo.png" && cap == "Logo"
        ));
        assert!(matches!(
            &blocks[7],
            CircleBlock::Code { language: Some(lang), content, .. }
                if lang == "rust" && content.contains("a < b && c > d")
        ));
        assert!(matches!(
            &blocks[8],
            CircleBlock::Table { headers, rows, alignments, .. }
                if headers == &["Name", "Score"]
                    && rows.len() == 2
                    && alignments == &[TextAlign::Left, TextAlign::Right]
        ));

        let pango = inline_markdown_to_pango(
            "A & B < C **bold** *it* my_var_name `x < y` ~~del~~ [link](u)",
            "#ff9e47",
        );
        assert!(pango.contains("A &amp; B &lt; C"));
        assert!(pango.contains("<b>bold</b>"));
        assert!(pango.contains("<i>it</i>"));
        assert!(pango.contains("my_var_name"));
        assert!(pango.contains("<tt><span alpha=\"92%\">x &lt; y</span></tt>"));
        assert!(pango.contains("<s>del</s>"));
        assert!(pango.contains("foreground=\"#ff9e47\""));
        assert!(gtk::pango::parse_markup(&pango, '\0').is_ok());
    }

    #[test]
    fn pango_mode_validates_and_falls_back_cleanly_on_invalid_markup() {
        let accent = (1.0, 0.5, 0.2);
        let valid = to_pango_markup("<b>Hello</b>", MarkupMode::Pango, accent);
        assert_eq!(valid, "<b>Hello</b>");
        let broken = to_pango_markup("<b>Unclosed & raw", MarkupMode::Pango, accent);
        assert_eq!(broken, "&lt;b&gt;Unclosed &amp; raw");
        assert!(gtk::pango::parse_markup(&broken, '\0').is_ok());
    }

    #[test]
    fn circle_validation_checks_nested_button_actions_and_submenus() {
        let ok_json = r#"{
            "title": "Dashboard",
            "layout": "circle",
            "blocks": [
                {
                    "type": "row",
                    "items": [
                        { "type": "button", "label": "Details", "action": { "submenu": "more" } },
                        { "type": "progress", "style": "ring", "value": 42, "max": 100 }
                    ]
                }
            ],
            "submenus": {
                "more": { "layout": "circle", "text": "More **details**" }
            }
        }"#;
        let menu: MenuConfig = serde_json::from_str(ok_json).unwrap();
        assert!(menu.validate().is_ok());

        let bad_sub = r#"{
            "layout": "circle",
            "blocks": [
                { "type": "button", "label": "Broken", "action": { "submenu": "nope" } }
            ]
        }"#;
        let menu: MenuConfig = serde_json::from_str(bad_sub).unwrap();
        assert!(menu.validate().is_err());

        let empty_circle = r#"{ "layout": "circle", "title": "Empty" }"#;
        let menu: MenuConfig = serde_json::from_str(empty_circle).unwrap();
        assert!(menu.validate().is_err());

        // Dynamic circle populated by on_open is valid even if blocks/text start empty.
        let dynamic_circle = r#"{ "layout": "circle", "on_open": "true" }"#;
        let menu: MenuConfig = serde_json::from_str(dynamic_circle).unwrap();
        assert!(menu.validate().is_ok());
    }
}
