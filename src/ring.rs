//! The ring uses logical pixels. Rendering and input share the same center,
//! scale and clockwise sector boundaries.
use crate::config::KeybindsConfig;
use crate::glass::{GlassPose, GlassTarget};
use crate::island_morph::MorphRect;
use crate::motion::{EmptyRing, LoadingPose, Motion, WedgePose};
pub mod circle;
pub mod explorer;
mod favorites;
pub(crate) mod file_icons;
use file_icons::FileIcon;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;

use gtk::cairo::{
    self, Context, FillRule, Format, ImageSurface, LineCap, LineJoin, Matrix, RectangleInt, Region,
};
use gtk::gdk::prelude::GdkContextExt;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::glib::{self, object::ObjectType, prelude::ObjectExt};
use gtk::pango::{
    Alignment, AttrColor, AttrFontFeatures, AttrList, EllipsizeMode, FontDescription, SCALE,
    Weight, WrapMode,
};

const OUTER: f64 = 172.0;
const INNER: f64 = 75.0;
const EMPTY_OUTER: f64 = 98.0;
const EMPTY_INNER: f64 = 56.0;
const EMPTY_OUTER_PULSE: f64 = 11.0;
const EMPTY_INNER_PULSE: f64 = 6.0;
const ITEM_RADIUS: f64 = (OUTER + INNER) / 2.0;
const SIDE: f64 = OUTER + 12.0;
const TOP: f64 = OUTER + 44.0;
const BOTTOM: f64 = OUTER + 82.0;
pub const PROGRESS_BUBBLE_W: f64 = 276.0;
pub const PROGRESS_BUBBLE_H: f64 = 48.0;
pub const PROGRESS_BUBBLE_GAP: f64 = 8.0;
pub const PROGRESS_BUBBLE_BAND: f64 = PROGRESS_BUBBLE_H + PROGRESS_BUBBLE_GAP;
const PROGRESS_CAPSULE_3D_H: f64 = 40.0;

/// Surface-local logical rectangle `(x, y, width, height)`.
pub type BubbleRect = (f64, f64, f64, f64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Icon {
    Files,
    Applications,
    Windows,
    Wifi,
    Bluetooth,
    Notifications,
    Notification,
    NotificationCritical,
    Clipboard,
    Image,
    CustomMenu,
    Folder,
    Home,
    File,
    FileType(FileIcon),
    UsbDrive,
    HardDrive,
    App,
    Window,
    Submenu,
    Action,
    WifiNetwork,
    WifiConnected,
    WifiLocked,
    WifiOff,
    BluetoothDevice,
    BluetoothConnected,
    BluetoothOff,
    Scan,
    Settings,
    ToggleOn,
    ToggleOff,
    Add,
    Disconnect,
    Forget,
    Palette,
    Keyboard,
    Appearance,
    Material,
    Scale,
    MoveUp,
    MoveDown,
    Reset,
    ColorSwatch(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum FileMark {
    Copy,
    Cut,
    Delete,
    Selected,
    Favorite,
}

impl FileMark {
    pub fn is_animated(self) -> bool {
        matches!(self, Self::Copy | Self::Cut | Self::Delete)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StagingBadge<'a> {
    pub mark: FileMark,
    pub label: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub struct ProgressBar<'a> {
    /// Operation title (e.g. `"Copying 3 items"`). Shown inside the compact bubble.
    pub title: &'a str,
    /// Fill and ribbons of the bar, or the swell of an unknown total while scanning.
    pub silk: SilkMotion,
    /// Left progress label (e.g. `"1.4 GB / 3.2 GB"` or `"12 / 40 items"`).
    pub label: &'a str,
    /// Right percentage label (e.g. `"44%"`).
    pub percent: &'a str,
    /// Accent color for the progress bar fill.
    pub accent: Rgb,
    /// True when the full 3D/inline progress view is open; false for the compact bubble.
    pub full_view: bool,
    /// Output slot populated in surface-local logical pixels `(x, y, w, h)` whenever
    /// the compact progress bubble is painted.
    pub bubble_rect: Option<&'a Cell<Option<BubbleRect>>>,
}

#[derive(Clone, PartialEq)]
pub struct Item {
    pub label: String,
    pub icon: Icon,
    pub pixbuf: Option<Pixbuf>,
    pub monochrome_icon: bool,
    pub accent: Option<Rgb>,
    pub active: bool,
    pub mark: Option<FileMark>,
}

pub use reko_lib::appearance::{Material, Palette, Rgb, lerp_rgb};
use reko_lib::silk_progress::{SilkBar, SilkMotion};
use reko_lib::lens::{self, Bead, Glass, Outline, SOFT_GLOSS};
use reko_lib::wayland_blur::rounded_rect_region;

pub(crate) trait PaletteExt {
    fn mark_accent(&self, mark: FileMark) -> Rgb;
    fn accent(&self, icon: Icon) -> Rgb;
}

impl PaletteExt for Palette {
    fn mark_accent(&self, mark: FileMark) -> Rgb {
        match mark {
            FileMark::Copy => self.accent_wifi,
            FileMark::Cut => self.accent_apps,
            FileMark::Delete => self.accent_windows,
            FileMark::Selected => self.accent_bluetooth,
            FileMark::Favorite => {
                let ring = self.ring_fill();
                let luma = 0.2126 * ring.0 + 0.7152 * ring.1 + 0.0722 * ring.2;
                if luma > 0.55 {
                    (0.82, 0.58, 0.04)
                } else {
                    (1.0, 0.82, 0.25)
                }
            }
        }
    }

    fn accent(&self, icon: Icon) -> Rgb {
        match icon {
            Icon::Files
            | Icon::Folder
            | Icon::Home
            | Icon::File
            | Icon::FileType(_)
            | Icon::UsbDrive
            | Icon::HardDrive => self.accent_files,
            Icon::Applications | Icon::App => self.accent_apps,
            Icon::Windows | Icon::Window | Icon::Disconnect | Icon::Forget => self.accent_windows,
            Icon::Wifi
            | Icon::WifiNetwork
            | Icon::WifiConnected
            | Icon::WifiLocked
            | Icon::WifiOff
            | Icon::ToggleOn => self.accent_wifi,
            Icon::Bluetooth
            | Icon::BluetoothDevice
            | Icon::BluetoothConnected
            | Icon::BluetoothOff => self.accent_bluetooth,
            Icon::Notifications | Icon::Notification => self.accent_notifications,
            Icon::NotificationCritical => self.accent_windows,
            Icon::Clipboard | Icon::Image => self.accent_clipboard,
            Icon::CustomMenu
            | Icon::Submenu
            | Icon::Settings
            | Icon::Scan
            | Icon::Add
            | Icon::Palette
            | Icon::Keyboard
            | Icon::Appearance
            | Icon::Material
            | Icon::Scale
            | Icon::MoveUp
            | Icon::MoveDown => self.accent_custom,
            Icon::Action | Icon::ToggleOff | Icon::Reset => self.accent_action,
            Icon::ColorSwatch(r, g, b) => (
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DriveChip<'a> {
    pub label: &'a str,
    pub icon: Icon,
    pub mounted: bool,
    pub hovered: bool,
    pub pressed: bool,
}

pub use favorites::{FavoriteChip, Favorites};

/// What the picker keeps room for beside its menu.
#[derive(Clone, Copy, Debug, Default)]
pub struct Room {
    /// The bubble of a running file operation.
    pub bubble: bool,
    pub favorites: bool,
}

impl From<bool> for Room {
    fn from(bubble: bool) -> Self {
        Self { bubble, favorites: false }
    }
}

pub struct View<'a> {
    pub motion: &'a Motion,
    pub palette: &'a Palette,
    pub count: usize,
    pub pressed: Option<usize>,
    pub title: &'a str,
    pub query: &'a str,
    pub suggestion: &'a str,
    pub status: &'a str,
    /// Current page and page count, both one-based.
    pub page: Option<(usize, usize)>,
    pub high_contrast: bool,
    pub solid: bool,
    pub translucency: u8,
    pub blur: bool,
    pub blur_available: bool,
    pub loading_accent: Option<Rgb>,
    /// When true (main menu), smoothly blend a focused/pressed item's icon and
    /// highlight chrome from the shared `loading_accent` toward the item's own
    /// submenu accent color.
    pub focus_item_accent: bool,
    pub staging_badge: Option<StagingBadge<'a>>,
    pub progress: Option<ProgressBar<'a>>,
    pub drives: &'a [DriveChip<'a>],
    pub favorites: Favorites<'a>,
}

impl View<'_> {
    pub(crate) fn item_accent(&self, icon: Icon) -> Rgb {
        if let Icon::ColorSwatch(r, g, b) = icon {
            return (
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
            );
        }
        if icon == Icon::NotificationCritical {
            return self.palette.accent_windows;
        }
        self.loading_accent
            .unwrap_or_else(|| self.palette.accent(icon))
    }

    /// Resolve an item's accent color, blending smoothly toward its submenu or
    /// custom accent color when hovered/pressed. Returns `(color, transitioning)`
    /// so callers bypass the icon-plate surface cache while mid-transition.
    pub(crate) fn item_accent_mixed(&self, item: &Item, mix: f64, pressed: bool) -> (Rgb, bool) {
        let base = self.item_accent(item.icon);
        if matches!(item.icon, Icon::ColorSwatch(..) | Icon::NotificationCritical) {
            return (base, false);
        }
        let target = if let Some(custom) = item.accent {
            custom
        } else if self.focus_item_accent {
            self.palette.accent(item.icon)
        } else {
            return (base, false);
        };
        if rgb_close(base, target) {
            return (base, false);
        }
        let t = if pressed { 1.0 } else { mix.clamp(0.0, 1.0) };
        if t <= 0.002 {
            (base, false)
        } else if t >= 0.998 {
            (target, false)
        } else {
            (lerp_rgb(base, target, t), true)
        }
    }
}

/// The whole pixel nearest to `v` between `low` and `high`. A picker centred on one looks the
/// same whether it is drawn directly or from a cached picture, so nothing shifts when it rests.
pub(crate) fn pixel_between(v: f64, low: f64, high: f64) -> f64 {
    let exact = v.max(low).min(high);
    let whole = exact.round().max(low.ceil()).min(high.floor());
    if whole >= low && whole <= high { whole } else { exact }
}

#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    width: f64,
    center_x: f64,
    center_y: f64,
    scale: f64,
    has_bubble: bool,
}

impl Geometry {
    #[cfg(test)]
    pub fn new(width: f64, height: f64, anchor_x: f64, anchor_y: f64) -> Self {
        Self::new_scaled(width, height, anchor_x, anchor_y, 1.0)
    }

    #[cfg(test)]
    pub fn new_scaled(
        width: f64,
        height: f64,
        anchor_x: f64,
        anchor_y: f64,
        ui_scale: f64,
    ) -> Self {
        Self::new_scaled_with_bubble(width, height, anchor_x, anchor_y, ui_scale, false)
    }

    pub fn new_scaled_with_bubble(
        width: f64,
        height: f64,
        anchor_x: f64,
        anchor_y: f64,
        ui_scale: f64,
        room: impl Into<Room>,
    ) -> Self {
        let room = room.into();
        let has_bubble = room.bubble;
        let side = if room.favorites { SIDE.max(favorites::RING_SIDE) } else { SIDE };
        let user_scale = if ui_scale.is_finite() {
            ui_scale.clamp(0.6, 2.0)
        } else {
            1.0
        };
        let top = if has_bubble {
            TOP + PROGRESS_BUBBLE_BAND
        } else {
            TOP
        };
        let fit = (width / (2.0 * side)).min(height / (top + BOTTOM));
        let scale = fit.min(user_scale).max(0.0);
        // min/max tolerate the subpixel rounding of a perfectly fitted surface.
        Self {
            width,
            center_x: pixel_between(anchor_x, side * scale, width - side * scale),
            center_y: pixel_between(anchor_y, top * scale, height - BOTTOM * scale),
            scale,
            has_bubble,
        }
    }

    #[cfg(test)]
    pub fn ring_bubble_rect(&self, motion: &Motion) -> Option<(f64, f64, f64, f64)> {
        let scale = self.scale;
        if scale <= 0.0 || !self.has_bubble || motion.loading_pose().is_some() {
            return None;
        }
        let outer = caption_outer_radius(motion);
        let bubble_cy = -outer - 10.0 - PROGRESS_BUBBLE_H * 0.5;
        Some(bubble_abs_rect(
            self.center_x,
            self.center_y,
            scale,
            bubble_cy,
            PROGRESS_BUBBLE_W,
            PROGRESS_BUBBLE_H,
        ))
    }

    pub fn angle(&self, x: f64, y: f64) -> Option<f64> {
        let scale = self.scale;
        if scale <= 0.0 {
            return None;
        }
        let dx = (x - self.center_x) / scale;
        let dy = (y - self.center_y) / scale;
        if !(INNER..=OUTER).contains(&dx.hypot(dy)) {
            return None;
        }
        Some(dy.atan2(dx))
    }

    pub fn hit_drive(
        &self,
        x: f64,
        y: f64,
        motion: &Motion,
        drives: &[DriveChip<'_>],
    ) -> Option<usize> {
        if drives.is_empty() {
            return None;
        }
        let scale = self.scale;
        if scale <= 0.0 {
            return None;
        }
        let lx = (x - self.center_x) / scale;
        let ly = (y - self.center_y) / scale;
        let outer = caption_outer_radius(motion);
        drive_pill_layout(drives, outer)
            .into_iter()
            .enumerate()
            .find_map(|(i, (px, py, pw, ph))| {
                ((px - 1.0..=px + pw + 1.0).contains(&lx)
                    && (py - 1.0..=py + ph + 1.0).contains(&ly))
                .then_some(i)
            })
    }

    /// Conservative logical-pixel bounding rectangle covering the painted ring,
    /// its drop shadow, captions, and (when loading) 3D perspective expansion.
    pub fn damage_rect(&self, motion: &Motion) -> RectangleInt {
        let scale = self.scale;
        if scale <= 0.0 {
            return RectangleInt::new(0, 0, 0, 0);
        }
        let top_base = if self.has_bubble && motion.loading_pose().is_none() {
            TOP + PROGRESS_BUBBLE_BAND
        } else {
            TOP
        };
        let (side, top, bottom) = if motion.loading_pose().is_some() {
            // 3D perspective scales the front edge up to ~1.20× OUTER plus shadow.
            (SIDE.max(224.0), TOP.max(224.0), BOTTOM.max(224.0))
        } else {
            (SIDE + 4.0, top_base + 4.0, BOTTOM + 4.0)
        };
        let side = if motion.layout().favorites > 0.0 {
            side.max(favorites::RING_REACH)
        } else {
            side
        };
        let x0 = (self.center_x - side * scale).floor() as i32 - 2;
        let y0 = (self.center_y - top * scale).floor() as i32 - 2;
        let x1 = (self.center_x + side * scale).ceil() as i32 + 2;
        let y1 = (self.center_y + bottom * scale).ceil() as i32 + 2;
        RectangleInt::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }
}

fn rgb_bits((r, g, b): Rgb) -> [u64; 3] {
    [r.to_bits(), g.to_bits(), b.to_bits()]
}

fn surface_device_scale(cr: &Context) -> (f64, f64) {
    let (sx, sy) = cr.target().device_scale();
    (
        if sx.is_finite() && sx > 0.0 { sx } else { 1.0 },
        if sy.is_finite() && sy > 0.0 { sy } else { 1.0 },
    )
}

thread_local! {
    static RASTER_LOGICAL_SCALE: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

pub(crate) struct RasterScaleGuard(Option<f64>);

impl RasterScaleGuard {
    pub(crate) fn new(logical_scale: f64) -> Self {
        let valid = logical_scale.is_finite() && logical_scale > 0.0;
        let prev = RASTER_LOGICAL_SCALE.with(|cell| {
            let old = cell.get();
            cell.set(valid.then_some(logical_scale));
            old
        });
        Self(prev)
    }
}

impl Drop for RasterScaleGuard {
    fn drop(&mut self) {
        RASTER_LOGICAL_SCALE.with(|cell| cell.set(self.0));
    }
}

/// Device pixels per user-space unit for rasterizing cached offscreen surfaces.
/// Uses the scoped settled logical scale when active so animations never thrash
/// caches while settled frames match the CTM 1:1.
pub(crate) fn raster_device_scale(cr: &Context) -> (f64, f64) {
    let (dev_sx, dev_sy) = surface_device_scale(cr);
    if let Some(s) = RASTER_LOGICAL_SCALE.with(|cell| cell.get()) {
        return (dev_sx * s, dev_sy * s);
    }
    let mat = cr.matrix();
    let ctm_sx = mat.xx().hypot(mat.yx());
    let ctm_sy = mat.xy().hypot(mat.yy());
    let sx = if ctm_sx.is_finite() && ctm_sx > 0.01 {
        dev_sx * ctm_sx
    } else {
        dev_sx
    };
    let sy = if ctm_sy.is_finite() && ctm_sy > 0.01 {
        dev_sy * ctm_sy
    } else {
        dev_sy
    };
    (sx, sy)
}

pub(crate) fn configure_crisp_context(cr: &Context) {
    cr.set_antialias(cairo::Antialias::Best);
    thread_local! {
        static FONT_OPTS: Option<cairo::FontOptions> = cairo::FontOptions::new().ok().map(|mut opts| {
            opts.set_antialias(cairo::Antialias::Gray);
            opts.set_hint_style(cairo::HintStyle::Slight);
            opts.set_hint_metrics(cairo::HintMetrics::On);
            opts
        });
    }
    FONT_OPTS.with(|opts| {
        if let Some(opts) = opts {
            cr.set_font_options(opts);
        }
    });
}

fn pixbuf_surface(pixbuf: &Pixbuf) -> Result<ImageSurface, cairo::Error> {
    thread_local! {
        static CACHE: RefCell<HashMap<usize, (glib::WeakRef<Pixbuf>, ImageSurface)>> =
            RefCell::new(HashMap::new());
    }
    let key = pixbuf.as_ptr() as usize;
    CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some((weak, surface)) = map.get(&key)
            && weak.upgrade().is_some_and(|alive| alive == *pixbuf)
        {
            return Ok(surface.clone());
        }
        let surface = ImageSurface::create(Format::ARgb32, pixbuf.width(), pixbuf.height())?;
        {
            let ctx = Context::new(&surface)?;
            ctx.set_operator(cairo::Operator::Source);
            ctx.set_source_pixbuf(pixbuf, 0.0, 0.0);
            ctx.paint()?;
        }
        if map.len() >= 64 {
            map.retain(|_, (weak, _)| weak.upgrade().is_some());
            if map.len() >= 64 {
                map.clear();
            }
        }
        map.insert(key, (pixbuf.downgrade(), surface.clone()));
        Ok(surface)
    })
}

/// Paints `draw` through a bounded reusable offscreen 1:1 device-pixel scratch surface
/// when `alpha < 0.996` (or draws directly onto `cr` at full opacity), avoiding per-frame
/// `cr.push_group()` allocations.
pub(crate) fn with_scratch_group(
    cr: &Context,
    ux0: f64,
    uy0: f64,
    uw: f64,
    uh: f64,
    alpha: f64,
    draw: impl FnOnce(&Context) -> Result<(), cairo::Error>,
) -> Result<(), cairo::Error> {
    if alpha >= 0.996 {
        return draw(cr);
    }
    if alpha <= 0.004 || uw <= 0.0 || uh <= 0.0 {
        return Ok(());
    }
    let (sx, sy) = surface_device_scale(cr);
    let mat = cr.matrix();
    let corners = [
        (ux0, uy0),
        (ux0 + uw, uy0),
        (ux0, uy0 + uh),
        (ux0 + uw, uy0 + uh),
    ];
    let (mut px0, mut py0, mut px1, mut py1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for (x, y) in corners {
        let (lx, ly) = mat.transform_point(x, y);
        let dx = lx * sx;
        let dy = ly * sy;
        px0 = px0.min(dx);
        py0 = py0.min(dy);
        px1 = px1.max(dx);
        py1 = py1.max(dy);
    }
    let ix0 = px0.floor() as i32;
    let iy0 = py0.floor() as i32;
    let pw = (px1.ceil() as i32 - ix0).max(0);
    let ph = (py1.ceil() as i32 - iy0).max(0);
    if pw <= 0 || ph <= 0 {
        return Ok(());
    }
    if pw > 2048 || ph > 2048 {
        cr.push_group();
        draw(cr)?;
        cr.pop_group_to_source()?;
        return cr.paint_with_alpha(alpha);
    }
    thread_local! {
        static GROUP_SCRATCH: RefCell<Option<ImageSurface>> = const { RefCell::new(None) };
    }
    let scratch = GROUP_SCRATCH.with(|cell| -> Result<ImageSurface, cairo::Error> {
        let mut slot = cell.borrow_mut();
        let reuse = slot
            .as_ref()
            .is_some_and(|s| s.width() >= pw && s.height() >= ph);
        if !reuse {
            let alloc_w = pw.max(slot.as_ref().map_or(0, ImageSurface::width));
            let alloc_h = ph.max(slot.as_ref().map_or(0, ImageSurface::height));
            *slot = Some(ImageSurface::create(Format::ARgb32, alloc_w, alloc_h)?);
        }
        Ok(slot.as_ref().unwrap().clone())
    })?;
    {
        let ctx = Context::new(&scratch)?;
        configure_crisp_context(&ctx);
        ctx.rectangle(0.0, 0.0, f64::from(pw), f64::from(ph));
        ctx.clip();
        ctx.set_operator(cairo::Operator::Source);
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        ctx.paint()?;
        ctx.set_operator(cairo::Operator::Over);
        ctx.translate(-f64::from(ix0), -f64::from(iy0));
        ctx.scale(sx, sy);
        ctx.transform(mat);
        draw(&ctx)?;
    }
    cr.save()?;
    cr.identity_matrix();
    cr.rectangle(
        f64::from(ix0) / sx,
        f64::from(iy0) / sy,
        f64::from(pw) / sx,
        f64::from(ph) / sy,
    );
    cr.clip();
    cr.scale(1.0 / sx, 1.0 / sy);
    cr.set_source_surface(&scratch, f64::from(ix0), f64::from(iy0))?;
    cr.source().set_filter(cairo::Filter::Nearest);
    cr.paint_with_alpha(alpha)?;
    cr.restore()
}

fn color(cr: &Context, (r, g, b): Rgb, alpha: f64) {
    cr.set_source_rgba(r, g, b, alpha);
}

fn sector_at(cr: &Context, start: f64, end: f64, inner: f64, outer: f64) {
    cr.new_path();
    cr.arc(0.0, 0.0, outer, start, end);
    cr.arc_negative(0.0, 0.0, inner, end, start);
    cr.close_path();
}

fn sector(cr: &Context, start: f64, end: f64) {
    sector_at(cr, start, end, INNER, OUTER);
}

fn ring_radii(motion: &Motion) -> Option<(f64, f64)> {
    motion.empty_ring().map(empty_ring_radii)
}

fn empty_ring_radii(empty: EmptyRing) -> (f64, f64) {
    let target_outer = EMPTY_OUTER + EMPTY_OUTER_PULSE * empty.wave;
    let target_inner = EMPTY_INNER - EMPTY_INNER_PULSE * empty.wave;
    let outer = OUTER + (target_outer - OUTER) * empty.mix;
    let inner = INNER + (target_inner - INNER) * empty.mix;
    (inner, outer)
}

fn caption_outer_radius(motion: &Motion) -> f64 {
    if motion.loading_pose().is_some() || motion.panel_mix() > 0.001 {
        return OUTER;
    }
    match motion.empty_ring() {
        Some(empty) => {
            let envelope = EMPTY_OUTER + EMPTY_OUTER_PULSE * empty.pulse;
            OUTER + (envelope - OUTER) * empty.mix
        }
        None => OUTER,
    }
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
    cr.close_path();
}

/// Pixel centers inside a horizontal capsule, in surface-local logical units.
/// Equal width and height give a disk. Cairo coalesces identical scanlines.
fn capsule_region(cx: f64, cy: f64, width: f64, height: f64) -> Region {
    let radius = height * 0.5;
    let straight = (width - height) * 0.5;
    let first_pixel = |edge: f64| (edge - 0.5).ceil() as i32;
    let rows: Vec<_> = (first_pixel(cy - radius)..first_pixel(cy + radius))
        .filter_map(|y| {
            let dy = f64::from(y) + 0.5 - cy;
            let reach = straight + (radius * radius - dy * dy).max(0.0).sqrt();
            let left = first_pixel(cx - reach);
            let right = first_pixel(cx + reach);
            (right > left).then(|| RectangleInt::new(left, y, right - left, 1))
        })
        .collect();
    Region::create_rectangles(&rows)
}

trait MaterialExt {
    fn for_view(view: &View<'_>) -> Self;
}

impl MaterialExt for Material {
    fn for_view(view: &View<'_>) -> Self {
        Self::new(
            view.translucency,
            view.blur,
            view.blur_available,
            view.high_contrast,
            view.solid,
        )
    }
}

/// Icon paths are drawn in a 24 × 24 grid.
fn glyph(cr: &Context, icon: Icon) -> Result<(), cairo::Error> {
    cr.new_path();
    cr.set_line_width(1.6);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);
    match icon {
        Icon::Files | Icon::Folder => {
            cr.move_to(3.0, 8.5);
            cr.line_to(3.0, 6.3);
            cr.curve_to(3.0, 5.1, 3.9, 4.3, 5.2, 4.3);
            cr.line_to(9.1, 4.3);
            cr.line_to(11.8, 7.0);
            cr.line_to(18.6, 7.0);
            cr.curve_to(20.1, 7.0, 21.0, 7.9, 21.0, 9.4);
            cr.line_to(21.0, 17.3);
            cr.curve_to(21.0, 18.8, 20.0, 19.7, 18.7, 19.7);
            cr.line_to(5.3, 19.7);
            cr.curve_to(3.9, 19.7, 3.0, 18.8, 3.0, 17.4);
            cr.close_path();
            cr.move_to(3.5, 10.0);
            cr.line_to(20.5, 10.0);
        }
        Icon::Home => {
            cr.move_to(3.2, 10.6);
            cr.line_to(12.0, 3.4);
            cr.line_to(20.8, 10.6);
            cr.move_to(5.4, 8.8);
            cr.line_to(5.4, 18.2);
            cr.curve_to(5.4, 19.4, 6.2, 20.1, 7.4, 20.1);
            cr.line_to(16.6, 20.1);
            cr.curve_to(17.8, 20.1, 18.6, 19.4, 18.6, 18.2);
            cr.line_to(18.6, 8.8);
            cr.move_to(9.8, 20.1);
            cr.line_to(9.8, 14.8);
            cr.curve_to(9.8, 13.7, 10.5, 13.1, 11.5, 13.1);
            cr.line_to(12.5, 13.1);
            cr.curve_to(13.5, 13.1, 14.2, 13.7, 14.2, 14.8);
            cr.line_to(14.2, 20.1);
        }
        Icon::Applications | Icon::App => {
            for (x, y) in [(3.4, 3.4), (13.3, 3.4), (3.4, 13.3), (13.3, 13.3)] {
                rounded_rect(cr, x, y, 7.2, 7.2, 1.8);
            }
        }
        Icon::Windows | Icon::Window => {
            cr.move_to(6.4, 16.2);
            cr.line_to(4.3, 16.2);
            cr.curve_to(3.0, 16.2, 2.4, 15.4, 2.4, 14.2);
            cr.line_to(2.4, 5.5);
            cr.curve_to(2.4, 4.2, 3.3, 3.5, 4.5, 3.5);
            cr.line_to(15.0, 3.5);
            cr.curve_to(16.2, 3.5, 17.0, 4.3, 17.0, 5.4);
            cr.line_to(17.0, 6.4);
            rounded_rect(cr, 7.1, 8.0, 14.5, 12.3, 1.9);
            cr.move_to(7.7, 11.6);
            cr.line_to(21.0, 11.6);
        }
        Icon::File => {
            file_icons::page_outline(cr);
            cr.move_to(8.0, 14.0);
            cr.line_to(15.5, 14.0);
        }
        Icon::FileType(kind) => file_icons::draw(cr, kind),
        Icon::UsbDrive => {
            // Upright USB flash drive with metal connector cap and body.
            rounded_rect(cr, 9.0, 3.2, 6.0, 4.4, 0.9);
            rounded_rect(cr, 6.8, 7.6, 10.4, 13.0, 2.5);
            cr.move_to(10.8, 5.4);
            cr.line_to(10.8, 5.6);
            cr.move_to(13.2, 5.4);
            cr.line_to(13.2, 5.6);
            cr.move_to(10.2, 14.2);
            cr.line_to(13.8, 14.2);
        }
        Icon::HardDrive => {
            // Hard drive / SSD enclosure with front bezel and status LEDs.
            rounded_rect(cr, 3.4, 5.6, 17.2, 12.8, 2.6);
            cr.move_to(3.8, 13.6);
            cr.line_to(20.2, 13.6);
            cr.new_sub_path();
            cr.arc(16.6, 16.0, 0.9, 0.0, TAU);
            cr.new_sub_path();
            cr.arc(13.4, 16.0, 0.9, 0.0, TAU);
        }
        Icon::CustomMenu | Icon::Submenu => {
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 8.6, 0.0, TAU);
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 3.8, 0.0, TAU);
            if icon == Icon::CustomMenu {
                for angle in [0.0, FRAC_PI_2, PI, PI + FRAC_PI_2] {
                    cr.move_to(12.0 + 3.8 * angle.cos(), 12.0 + 3.8 * angle.sin());
                    cr.line_to(12.0 + 8.6 * angle.cos(), 12.0 + 8.6 * angle.sin());
                }
            }
        }
        Icon::Action => file_icons::terminal(cr),
        Icon::Wifi | Icon::WifiNetwork | Icon::WifiConnected | Icon::WifiLocked | Icon::WifiOff => {
            let cy = 17.6;
            for r in [12.0, 8.2, 4.4] {
                cr.new_sub_path();
                cr.arc(12.0, cy, r, -PI * 0.76, -PI * 0.24);
            }
            cr.new_sub_path();
            cr.arc(12.0, cy, 1.35, 0.0, TAU);
            if icon == Icon::WifiLocked {
                // Small padlock in the bottom-right corner.
                rounded_rect(cr, 15.4, 15.6, 6.2, 5.2, 1.1);
                cr.new_sub_path();
                cr.arc(18.5, 15.6, 2.0, PI, TAU);
            } else if icon == Icon::WifiOff {
                cr.move_to(4.0, 4.0);
                cr.line_to(20.0, 20.0);
            }
        }
        Icon::Bluetooth | Icon::BluetoothDevice | Icon::BluetoothConnected | Icon::BluetoothOff => {
            cr.move_to(7.2, 7.2);
            cr.line_to(16.8, 16.4);
            cr.line_to(12.0, 20.6);
            cr.line_to(12.0, 3.4);
            cr.line_to(16.8, 7.6);
            cr.line_to(7.2, 16.8);
            if icon == Icon::BluetoothConnected {
                cr.new_sub_path();
                cr.arc(12.0, 12.0, 8.8, -0.45, 0.45);
                cr.new_sub_path();
                cr.arc(12.0, 12.0, 8.8, PI - 0.45, PI + 0.45);
            } else if icon == Icon::BluetoothOff {
                cr.move_to(4.0, 4.0);
                cr.line_to(20.0, 20.0);
            }
        }
        Icon::Scan => {
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 7.6, -2.55, 0.35);
            cr.move_to(16.6, 14.3);
            cr.line_to(19.5, 14.9);
            cr.line_to(19.6, 11.8);
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 7.6, 0.6, 3.45);
            cr.move_to(7.4, 9.7);
            cr.line_to(4.5, 9.1);
            cr.line_to(4.4, 12.2);
        }
        Icon::Settings => file_icons::sliders(cr),
        Icon::ToggleOn | Icon::ToggleOff => {
            rounded_rect(cr, 2.8, 6.8, 18.4, 10.4, 5.2);
            let knob_x = if icon == Icon::ToggleOn { 15.8 } else { 8.2 };
            cr.new_sub_path();
            cr.arc(knob_x, 12.0, 3.0, 0.0, TAU);
        }
        Icon::Add => {
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 8.6, 0.0, TAU);
            cr.move_to(12.0, 7.4);
            cr.line_to(12.0, 16.6);
            cr.move_to(7.4, 12.0);
            cr.line_to(16.6, 12.0);
        }
        Icon::Disconnect => {
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 8.4, 0.0, TAU);
            cr.move_to(8.8, 8.8);
            cr.line_to(15.2, 15.2);
            cr.move_to(15.2, 8.8);
            cr.line_to(8.8, 15.2);
        }
        Icon::Forget => {
            cr.move_to(4.5, 6.8);
            cr.line_to(19.5, 6.8);
            cr.move_to(9.2, 6.8);
            cr.line_to(9.6, 4.4);
            cr.line_to(14.4, 4.4);
            cr.line_to(14.8, 6.8);
            cr.move_to(6.6, 6.8);
            cr.line_to(7.4, 19.0);
            cr.curve_to(7.5, 20.0, 8.2, 20.5, 9.2, 20.5);
            cr.line_to(14.8, 20.5);
            cr.curve_to(15.8, 20.5, 16.5, 20.0, 16.6, 19.0);
            cr.line_to(17.4, 6.8);
            cr.move_to(10.2, 10.6);
            cr.line_to(10.2, 16.8);
            cr.move_to(13.8, 10.6);
            cr.line_to(13.8, 16.8);
        }
        Icon::Palette => {
            // Artist palette outline with paint dots.
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 8.6, 0.35, TAU - 0.15);
            cr.curve_to(19.0, 13.8, 15.6, 13.8, 15.2, 16.2);
            cr.curve_to(14.8, 18.6, 17.8, 19.2, 16.4, 20.0);
            for (cx, cy) in [(8.0, 9.2), (12.0, 7.2), (16.0, 9.2), (7.6, 13.8)] {
                cr.new_sub_path();
                cr.arc(cx, cy, 1.1, 0.0, TAU);
            }
        }
        Icon::Keyboard => {
            rounded_rect(cr, 2.8, 6.2, 18.4, 11.6, 2.4);
            for x in [6.2, 9.6, 13.0, 16.4] {
                cr.move_to(x, 9.8);
                cr.line_to(x + 1.2, 9.8);
            }
            for x in [7.4, 10.8, 14.2] {
                cr.move_to(x, 12.6);
                cr.line_to(x + 1.2, 12.6);
            }
            cr.move_to(7.5, 15.2);
            cr.line_to(16.5, 15.2);
        }
        Icon::Appearance => {
            // Half-filled contrast / display circle with sparkle rays.
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 5.2, 0.0, TAU);
            cr.move_to(12.0, 6.8);
            cr.line_to(12.0, 17.2);
            for i in 0..8 {
                let a = f64::from(i) * FRAC_PI_4;
                cr.move_to(12.0 + a.cos() * 7.6, 12.0 + a.sin() * 7.6);
                cr.line_to(12.0 + a.cos() * 9.4, 12.0 + a.sin() * 9.4);
            }
        }
        Icon::Material => {
            // Overlapping translucent glass panes.
            rounded_rect(cr, 3.6, 4.4, 11.4, 11.4, 2.8);
            rounded_rect(cr, 9.0, 8.6, 11.4, 11.4, 2.8);
        }
        Icon::Scale => {
            // Diagonal expand/resize arrows.
            cr.move_to(14.5, 4.5);
            cr.line_to(19.5, 4.5);
            cr.line_to(19.5, 9.5);
            cr.move_to(19.5, 4.5);
            cr.line_to(13.2, 10.8);
            cr.move_to(9.5, 19.5);
            cr.line_to(4.5, 19.5);
            cr.line_to(4.5, 14.5);
            cr.move_to(4.5, 19.5);
            cr.line_to(10.8, 13.2);
        }
        Icon::Notifications | Icon::Notification | Icon::NotificationCritical => {
            // Bell matching JANODI's compact notification glyph.
            cr.move_to(12.0, 3.8);
            cr.curve_to(8.1, 3.8, 6.4, 6.6, 6.4, 9.6);
            cr.curve_to(6.4, 13.5, 4.5, 15.0, 4.2, 16.0);
            cr.line_to(19.8, 16.0);
            cr.curve_to(19.5, 15.0, 17.6, 13.5, 17.6, 9.6);
            cr.curve_to(17.6, 6.6, 15.9, 3.8, 12.0, 3.8);
            cr.close_path();
            cr.new_sub_path();
            cr.arc(12.0, 17.8, 2.3, 0.12 * TAU, 0.38 * TAU);
        }
        Icon::Clipboard => {
            // Clipboard board with top clip and 2 text lines.
            rounded_rect(cr, 8.2, 2.8, 7.6, 3.6, 1.3);
            cr.move_to(8.2, 4.6);
            cr.line_to(6.2, 4.6);
            cr.curve_to(5.1, 4.6, 4.4, 5.4, 4.4, 6.5);
            cr.line_to(4.4, 19.3);
            cr.curve_to(4.4, 20.4, 5.1, 21.2, 6.2, 21.2);
            cr.line_to(17.8, 21.2);
            cr.curve_to(18.9, 21.2, 19.6, 20.4, 19.6, 19.3);
            cr.line_to(19.6, 6.5);
            cr.curve_to(19.6, 5.4, 18.9, 4.6, 17.8, 4.6);
            cr.line_to(15.8, 4.6);
            cr.move_to(8.0, 11.4);
            cr.line_to(16.0, 11.4);
            cr.move_to(8.0, 15.6);
            cr.line_to(13.8, 15.6);
        }
        Icon::Image => file_icons::landscape(cr),
        Icon::MoveUp => {
            cr.move_to(12.0, 18.5);
            cr.line_to(12.0, 5.8);
            cr.move_to(7.0, 10.8);
            cr.line_to(12.0, 5.8);
            cr.line_to(17.0, 10.8);
        }
        Icon::MoveDown => {
            cr.move_to(12.0, 5.5);
            cr.line_to(12.0, 18.2);
            cr.move_to(7.0, 13.2);
            cr.line_to(12.0, 18.2);
            cr.line_to(17.0, 13.2);
        }
        Icon::Reset => {
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 7.6, -2.35, 2.55);
            cr.move_to(6.2, 4.4);
            cr.line_to(6.6, 8.8);
            cr.line_to(10.8, 7.6);
        }
        Icon::ColorSwatch(..) => {
            cr.new_sub_path();
            cr.arc(12.0, 12.0, 7.8, 0.0, TAU);
        }
    }
    cr.stroke()
}

thread_local! {
    static CUSTOM_FONT_FAMILY: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn set_font_family(family: &str) {
    CUSTOM_FONT_FAMILY.with(|slot| {
        let mut s = slot.borrow_mut();
        s.clear();
        s.push_str(family.trim());
    });
}

pub(crate) fn active_font_family() -> String {
    CUSTOM_FONT_FAMILY.with(|slot| {
        let s = slot.borrow();
        if s.is_empty() {
            "Sans".to_owned()
        } else {
            s.clone()
        }
    })
}

pub(crate) fn with_default_text_attrs(f: impl FnOnce(&AttrList)) {
    thread_local! {
        static ATTRS: AttrList = {
            let attrs = AttrList::new();
            attrs.insert(AttrFontFeatures::new("tnum=1"));
            attrs
        };
    }
    ATTRS.with(|attrs| f(attrs));
}

pub(super) fn text_layout(cr: &Context, text: &str, size: f64, bold: bool) -> gtk::pango::Layout {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = FontDescription::new();
    let family = active_font_family();
    font.set_family(&family);
    font.set_weight(if bold {
        Weight::Semibold
    } else {
        Weight::Medium
    });
    font.set_absolute_size(size * f64::from(SCALE));
    layout.set_font_description(Some(&font));
    layout.set_single_paragraph_mode(true);
    with_default_text_attrs(|attrs| layout.set_attributes(Some(attrs)));
    layout.set_text(text);
    layout
}

fn draw_centered_text(
    cr: &Context,
    layout: &gtk::pango::Layout,
    (x, y): (f64, f64),
    width: f64,
    text_color: Rgb,
    shadow: Rgb,
    alpha: f64,
) -> Result<(), cairo::Error> {
    layout.set_ellipsize(EllipsizeMode::End);
    layout.set_alignment(Alignment::Center);
    layout.set_width((width * f64::from(SCALE)) as i32);
    let (_, h) = layout.pixel_size();
    let top = y - f64::from(h) / 2.0;
    cr.move_to(x - width / 2.0, top + 1.0);
    color(cr, shadow, 0.80 * alpha);
    pangocairo::functions::show_layout(cr, layout);
    cr.move_to(x - width / 2.0, top);
    color(cr, text_color, alpha);
    pangocairo::functions::show_layout(cr, layout);
    Ok(())
}

fn center_text(
    cr: &Context,
    layout: &gtk::pango::Layout,
    y: f64,
    width: f64,
    text_color: Rgb,
    shadow: Rgb,
) -> Result<(), cairo::Error> {
    draw_centered_text(cr, layout, (0.0, y), width, text_color, shadow, 1.0)
}

fn add_suggestion(layout: &gtk::pango::Layout, text: &str, suffix: &str, palette: &Palette) {
    if suffix.is_empty() {
        return;
    }
    layout.set_text(&format!("{text}{suffix}"));
    let attrs = AttrList::new();
    attrs.insert(AttrFontFeatures::new("tnum=1"));
    let (r, g, b) = palette.text_suggestion;
    let mut ghost = AttrColor::new_foreground(
        (r * 65_535.0).round() as u16,
        (g * 65_535.0).round() as u16,
        (b * 65_535.0).round() as u16,
    );
    ghost.set_start_index(text.len() as u32);
    attrs.insert(ghost);
    layout.set_attributes(Some(&attrs));
}

fn capsule(
    cr: &Context,
    text: &str,
    y: f64,
    max_w: f64,
    suggestion: Option<&str>,
    material: Material,
    high_contrast: bool,
    palette: &Palette,
) -> Result<(f64, f64), cairo::Error> {
    let is_query = suggestion.is_some();
    let suffix = suggestion.unwrap_or_default();
    let layout = text_layout(cr, text, if is_query { 14.0 } else { 12.0 }, true);
    add_suggestion(&layout, text, suffix, palette);
    let (text_width, _) = layout.pixel_size();
    let h = if is_query { 32.0 } else { 26.0 };
    let w = (f64::from(text_width) + 28.0).clamp(h, max_w);
    let left = -w / 2.0;
    let top = y - h / 2.0;
    let radius = h / 2.0;

    // Soft stepped outer shadow strictly outside the capsule surface.
    cr.save()?;
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    for (pad, alpha) in [(1.8, 0.065), (3.6, 0.038), (5.4, 0.018)] {
        cr.new_path();
        rounded_rect(
            cr,
            left - pad,
            top + 1.0 - pad,
            w + 2.0 * pad,
            h + 2.0 * pad,
            radius + pad,
        );
        rounded_rect(cr, left, top, w, h, radius);
        color(cr, palette.shadow, alpha);
        cr.fill()?;
    }
    cr.restore()?;

    let fill = palette.capsule_fill();
    cr.new_path();
    rounded_rect(cr, left, top, w, h, radius);
    color(cr, fill, material.ring_opacity(1.02));
    cr.fill_preserve()?;

    color(
        cr,
        palette.capsule_rim(),
        if high_contrast { 1.0 } else { 0.44 },
    );
    cr.set_line_width(if high_contrast { 1.6 } else { 1.0 });
    cr.stroke()?;

    if is_query {
        // Keep the end of a typed path visible, or clip the preview after it.
        layout.set_ellipsize(if suffix.is_empty() {
            EllipsizeMode::Start
        } else {
            EllipsizeMode::End
        });
        layout.set_width(((w - 22.0) * f64::from(SCALE)) as i32);
        layout.set_alignment(Alignment::Center);
        let (_, text_h) = layout.pixel_size();
        let text_top = y - f64::from(text_h) / 2.0;
        let attrs = layout.attributes();
        with_default_text_attrs(|def_attrs| layout.set_attributes(Some(def_attrs)));
        cr.move_to(-(w - 22.0) / 2.0, text_top + 1.0);
        color(cr, palette.text_shadow, 0.80);
        pangocairo::functions::show_layout(cr, &layout);
        layout.set_attributes(attrs.as_ref());
        cr.move_to(-(w - 22.0) / 2.0, text_top);
        cr.set_source_rgb(
            palette.text_capsule.0,
            palette.text_capsule.1,
            palette.text_capsule.2,
        );
        pangocairo::functions::show_layout(cr, &layout);
    } else {
        center_text(
            cr,
            &layout,
            y,
            w - 22.0,
            palette.text_capsule,
            palette.text_shadow,
        )?;
    }
    Ok((w, h))
}

struct TextMeasureEntry {
    family: String,
    text: String,
    size_bits: u64,
    bold: bool,
    dims: (i32, i32),
}

/// Measures single-line unwrapped text on a 1×1 identity-scale Cairo context so
/// animations that vary CTM scale never thrash FreeType's scaled-font cache.
pub(crate) fn measure_text(text: &str, size: f64, bold: bool) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    thread_local! {
        static SCRATCH: RefCell<Option<Context>> = const { RefCell::new(None) };
        static CACHE: RefCell<HashMap<u64, Vec<TextMeasureEntry>>> = RefCell::new(HashMap::with_capacity(64));
        static CACHE_LEN: Cell<usize> = const { Cell::new(0) };
    }
    let size_bits = size.to_bits();
    let family = CUSTOM_FONT_FAMILY.with(|slot| {
        let s = slot.borrow();
        if s.is_empty() { "Sans".to_owned() } else { s.clone() }
    });
    let hash = {
        let mut h = DefaultHasher::new();
        family.hash(&mut h);
        text.hash(&mut h);
        size_bits.hash(&mut h);
        bold.hash(&mut h);
        h.finish()
    };
    CACHE.with(|cache| {
        if let Some(entries) = cache.borrow().get(&hash) {
            for e in entries {
                if e.size_bits == size_bits
                    && e.bold == bold
                    && e.family == family
                    && e.text == text
                {
                    return e.dims;
                }
            }
        }
        let dims = SCRATCH.with(|scratch| {
            let mut slot = scratch.borrow_mut();
            let cr = slot.get_or_insert_with(|| {
                let surf = ImageSurface::create(Format::ARgb32, 1, 1).expect("1x1 scratch surface");
                Context::new(&surf).expect("1x1 scratch context")
            });
            text_layout(cr, text, size, bold).pixel_size()
        });
        let mut map = cache.borrow_mut();
        CACHE_LEN.with(|len| {
            let cur = len.get();
            if cur >= 256 {
                map.clear();
                len.set(1);
            } else {
                len.set(cur + 1);
            }
        });
        map.entry(hash).or_default().push(TextMeasureEntry {
            family,
            text: text.to_owned(),
            size_bits,
            bold,
            dims,
        });
        dims
    })
}

struct TextSurfaceEntry {
    family: String,
    text: String,
    size_bits: u64,
    bold: bool,
    width_px: i32,
    wrap_lines: i8,
    ellipsize: u8,
    alignment: u8,
    text_color: [u64; 3],
    shadow: Option<([u64; 3], u64)>,
    sx: u64,
    sy: u64,
    value: Option<CachedText>,
}

#[derive(Clone)]
pub(crate) struct CachedText {
    pub(crate) surface: ImageSurface,
    pub(crate) origin_x: f64,
    pub(crate) origin_y: f64,
    pub(crate) logical_w: i32,
    pub(crate) logical_h: i32,
}

fn ellipsize_code(mode: EllipsizeMode) -> u8 {
    match mode {
        EllipsizeMode::None => 0,
        EllipsizeMode::Start => 1,
        EllipsizeMode::Middle => 2,
        EllipsizeMode::End => 3,
        _ => 3,
    }
}

fn alignment_code(align: Alignment) -> u8 {
    match align {
        Alignment::Left => 0,
        Alignment::Center => 1,
        Alignment::Right => 2,
        _ => 0,
    }
}

/// Renders and caches a styled Pango text layout (including optional drop shadow)
/// at identity logical scale (device scale `(sx, sy)`) so scaling/hover/morph
/// animations simply blit a tight `ImageSurface` without re-shaping or thrashing
/// FreeType's glyph cache.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cached_text_surface(
    cr: &Context,
    text: &str,
    size: f64,
    bold: bool,
    width_px: i32,
    wrap_lines: i8,
    ellipsize: EllipsizeMode,
    alignment: Alignment,
    text_color: Rgb,
    shadow: Option<(Rgb, f64)>,
) -> Result<Option<CachedText>, cairo::Error> {
    if text.is_empty() {
        return Ok(None);
    }
    let (sx, sy) = raster_device_scale(cr);
    let size_bits = size.to_bits();
    let ellip_code = ellipsize_code(ellipsize);
    let align_code = alignment_code(alignment);
    let color_bits = rgb_bits(text_color);
    let shadow_bits = shadow.map(|(rgb, a)| (rgb_bits(rgb), a.to_bits()));
    let sx_bits = sx.to_bits();
    let sy_bits = sy.to_bits();
    let family = CUSTOM_FONT_FAMILY.with(|slot| {
        let s = slot.borrow();
        if s.is_empty() { "Sans".to_owned() } else { s.clone() }
    });
    let hash = {
        let mut h = DefaultHasher::new();
        family.hash(&mut h);
        text.hash(&mut h);
        size_bits.hash(&mut h);
        bold.hash(&mut h);
        width_px.hash(&mut h);
        wrap_lines.hash(&mut h);
        ellip_code.hash(&mut h);
        align_code.hash(&mut h);
        color_bits.hash(&mut h);
        shadow_bits.hash(&mut h);
        sx_bits.hash(&mut h);
        sy_bits.hash(&mut h);
        h.finish()
    };
    thread_local! {
        static MEASURE_CTX: RefCell<Option<Context>> = const { RefCell::new(None) };
        static CACHE: RefCell<HashMap<u64, Vec<TextSurfaceEntry>>> =
            RefCell::new(HashMap::with_capacity(64));
        static CACHE_LEN: Cell<usize> = const { Cell::new(0) };
    }
    CACHE.with(|cache| {
        if let Some(entries) = cache.borrow().get(&hash) {
            for e in entries {
                if e.size_bits == size_bits
                    && e.bold == bold
                    && e.width_px == width_px
                    && e.wrap_lines == wrap_lines
                    && e.ellipsize == ellip_code
                    && e.alignment == align_code
                    && e.text_color == color_bits
                    && e.shadow == shadow_bits
                    && e.sx == sx_bits
                    && e.sy == sy_bits
                    && e.family == family
                    && e.text == text
                {
                    return Ok(e.value.clone());
                }
            }
        }
        let built = MEASURE_CTX.with(|scratch| -> Result<Option<CachedText>, cairo::Error> {
            let mut slot = scratch.borrow_mut();
            let mcr = match slot.as_ref() {
                Some(c) => c,
                None => {
                    let surf = ImageSurface::create(Format::ARgb32, 1, 1)?;
                    let c = Context::new(&surf)?;
                    configure_crisp_context(&c);
                    *slot = Some(c);
                    slot.as_ref().unwrap()
                }
            };
            let layout = text_layout(mcr, text, size, bold);
            if width_px > 0 {
                layout.set_width(width_px * SCALE);
            }
            if wrap_lines > 0 {
                layout.set_wrap(WrapMode::WordChar);
                layout.set_height(-i32::from(wrap_lines));
            }
            layout.set_ellipsize(ellipsize);
            layout.set_alignment(alignment);
            let (ink, logical) = layout.pixel_extents();
            let shadow_dy = if shadow.is_some() { 1 } else { 0 };
            let x0 = ink.x().min(logical.x()) - 2;
            let y0 = ink.y().min(logical.y()) - 2;
            let x1 = (ink.x() + ink.width()).max(logical.x() + logical.width()) + 2;
            let y1 = (ink.y() + ink.height() + shadow_dy)
                .max(logical.y() + logical.height() + shadow_dy)
                + 2;
            let lw = x1 - x0;
            let lh = y1 - y0;
            if lw <= 0 || lh <= 0 {
                return Ok(None);
            }
            let surf = ImageSurface::create(
                Format::ARgb32,
                (f64::from(lw) * sx).ceil() as i32 + 1,
                (f64::from(lh) * sy).ceil() as i32 + 1,
            )?;
            surf.set_device_scale(sx, sy);
            // Snap the text origin inside the cache surface to an exact device pixel
            // so glyphs rasterize on the pixel grid at fractional UI scales.
            let draw_x = (f64::from(-x0) * sx).round() / sx;
            let draw_y = (f64::from(-y0) * sy).round() / sy;
            {
                let ctx = Context::new(&surf)?;
                configure_crisp_context(&ctx);
                pangocairo::functions::update_layout(&ctx, &layout);
                if let Some((shadow_rgb, shadow_alpha)) = shadow {
                    ctx.move_to(draw_x, draw_y + 1.0);
                    color(&ctx, shadow_rgb, shadow_alpha);
                    pangocairo::functions::show_layout(&ctx, &layout);
                }
                ctx.move_to(draw_x, draw_y);
                color(&ctx, text_color, 1.0);
                pangocairo::functions::show_layout(&ctx, &layout);
            }
            Ok(Some(CachedText {
                surface: surf,
                origin_x: -draw_x,
                origin_y: -draw_y,
                logical_w: logical.width(),
                logical_h: logical.height(),
            }))
        })?;
        let mut map = cache.borrow_mut();
        CACHE_LEN.with(|len| {
            let cur = len.get();
            if cur >= 384 {
                map.clear();
                len.set(1);
            } else {
                len.set(cur + 1);
            }
        });
        map.entry(hash).or_default().push(TextSurfaceEntry {
            family,
            text: text.to_owned(),
            size_bits,
            bold,
            width_px,
            wrap_lines,
            ellipsize: ellip_code,
            alignment: align_code,
            text_color: color_bits,
            shadow: shadow_bits,
            sx: sx_bits,
            sy: sy_bits,
            value: built.clone(),
        });
        Ok(built)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_cached_centered_text(
    cr: &Context,
    text: &str,
    size: f64,
    bold: bool,
    (x, y): (f64, f64),
    width: f64,
    text_color: Rgb,
    shadow: Rgb,
    alpha: f64,
) -> Result<(), cairo::Error> {
    if text.is_empty() || alpha <= 0.004 {
        return Ok(());
    }
    let width_px = width.floor().max(1.0) as i32;
    let (nat_w, _) = measure_text(text, size, bold);
    let (key_w, align) = if nat_w <= width_px {
        (0, Alignment::Left)
    } else {
        (width_px, Alignment::Center)
    };
    if let Some(cached) = cached_text_surface(
        cr,
        text,
        size,
        bold,
        key_w,
        0,
        if key_w > 0 {
            EllipsizeMode::End
        } else {
            EllipsizeMode::None
        },
        align,
        text_color,
        Some((shadow, 0.80)),
    )? {
        let tx = if key_w == 0 {
            x - f64::from(cached.logical_w) * 0.5
        } else {
            x - f64::from(key_w) * 0.5
        };
        let ty = y - f64::from(cached.logical_h) * 0.5;
        paint_surface(cr, &cached.surface, tx + cached.origin_x, ty + cached.origin_y, alpha)?;
    }
    Ok(())
}

const CAPSULE_CACHE_PAD: f64 = 8.0;

#[derive(Clone, Eq, PartialEq, Hash)]
struct CapsuleKey {
    text: String,
    suggestion: Option<String>,
    max_w_bits: u64,
    material: Material,
    high_contrast: bool,
    ring_top: [u64; 3],
    ring_mid: [u64; 3],
    ring_bottom: [u64; 3],
    capsule_top: [u64; 3],
    capsule_bottom: [u64; 3],
    capsule_border: [u64; 3],
    rim_top: [u64; 3],
    rim_bottom: [u64; 3],
    shadow: [u64; 3],
    text_capsule: [u64; 3],
    text_suggestion: [u64; 3],
    text_shadow: [u64; 3],
    sx: u64,
    sy: u64,
}

#[allow(clippy::too_many_arguments)]
fn capsule_cached(
    cr: &Context,
    text: &str,
    y: f64,
    max_w: f64,
    suggestion: Option<&str>,
    material: Material,
    high_contrast: bool,
    palette: &Palette,
    alpha: f64,
) -> Result<(f64, f64), cairo::Error> {
    let (sx, sy) = raster_device_scale(cr);
    let key = CapsuleKey {
        text: text.to_owned(),
        suggestion: suggestion.map(str::to_owned),
        max_w_bits: max_w.to_bits(),
        material,
        high_contrast,
        ring_top: rgb_bits(palette.ring_top),
        ring_mid: rgb_bits(palette.ring_mid),
        ring_bottom: rgb_bits(palette.ring_bottom),
        capsule_top: rgb_bits(palette.capsule_top),
        capsule_bottom: rgb_bits(palette.capsule_bottom),
        capsule_border: rgb_bits(palette.capsule_border),
        rim_top: rgb_bits(palette.rim_top),
        rim_bottom: rgb_bits(palette.rim_bottom),
        shadow: rgb_bits(palette.shadow),
        text_capsule: rgb_bits(palette.text_capsule),
        text_suggestion: rgb_bits(palette.text_suggestion),
        text_shadow: rgb_bits(palette.text_shadow),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    thread_local! {
        static CACHE: RefCell<HashMap<CapsuleKey, (ImageSurface, f64, f64)>> =
            RefCell::new(HashMap::new());
    }
    let (surf, w, h) = CACHE.with(|cache| -> Result<(ImageSurface, f64, f64), cairo::Error> {
        let mut map = cache.borrow_mut();
        if let Some(hit) = map.get(&key) {
            return Ok(hit.clone());
        }
        let is_query = suggestion.is_some();
        let suffix = suggestion.unwrap_or_default();
        let combined = if suffix.is_empty() {
            text.to_owned()
        } else {
            format!("{text}{suffix}")
        };
        let (text_width, _) = measure_text(&combined, if is_query { 14.0 } else { 12.0 }, true);
        let h = if is_query { 32.0 } else { 26.0 };
        let w = (f64::from(text_width) + 28.0).clamp(h, max_w);
        let surf_w = w + CAPSULE_CACHE_PAD * 2.0;
        let surf_h = h + CAPSULE_CACHE_PAD * 2.0;
        let surf = ImageSurface::create(
            Format::ARgb32,
            (surf_w * sx).ceil() as i32,
            (surf_h * sy).ceil() as i32,
        )?;
        surf.set_device_scale(sx, sy);
        let (actual_w, actual_h) = {
            let ctx = Context::new(&surf)?;
            configure_crisp_context(&ctx);
            ctx.translate(surf_w * 0.5, surf_h * 0.5);
            capsule(&ctx, text, 0.0, max_w, suggestion, material, high_contrast, palette)?
        };
        if map.len() >= 32 {
            map.clear();
        }
        map.insert(key, (surf.clone(), actual_w, actual_h));
        Ok((surf, actual_w, actual_h))
    })?;
    paint_surface(
        cr,
        &surf,
        -(w + CAPSULE_CACHE_PAD * 2.0) * 0.5,
        y - (h + CAPSULE_CACHE_PAD * 2.0) * 0.5,
        alpha,
    )?;
    Ok((w, h))
}

fn ring_material_at(
    cr: &Context,
    inner: f64,
    outer: f64,
    material: Material,
    palette: &Palette,
) -> Result<(), cairo::Error> {
    // Stepped soft shadow just outside the rim leaves the center hole completely clear.
    cr.save()?;
    cr.set_line_join(LineJoin::Round);
    for (expand, width, alpha) in [(1.4, 2.6, 0.10), (3.8, 2.8, 0.055), (6.4, 2.8, 0.024)] {
        cr.new_path();
        cr.arc(0.0, 1.0, outer + expand, 0.0, TAU);
        color(cr, palette.shadow, alpha);
        cr.set_line_width(width);
        cr.stroke()?;
    }
    cr.restore()?;

    sector_at(cr, 0.0, TAU, inner, outer);
    color(cr, palette.ring_fill(), material.ring_opacity(0.96));
    cr.fill()
}

fn ring_material(cr: &Context, material: Material, palette: &Palette) -> Result<(), cairo::Error> {
    ring_material_at(cr, INNER, OUTER, material, palette)
}

fn draw_ring_rim_at(
    cr: &Context,
    inner: f64,
    outer: f64,
    high_contrast: bool,
    palette: &Palette,
) -> Result<(), cairo::Error> {
    color(
        cr,
        palette.rim_stroke(),
        if high_contrast { 1.0 } else { 0.45 },
    );
    cr.set_line_width(if high_contrast { 1.8 } else { 1.0 });
    for radius in [inner, outer] {
        cr.new_sub_path();
        cr.arc(0.0, 0.0, radius, 0.0, TAU);
        cr.close_path();
    }
    cr.stroke()
}

fn draw_ring_rim(cr: &Context, high_contrast: bool, palette: &Palette) -> Result<(), cairo::Error> {
    draw_ring_rim_at(cr, INNER, OUTER, high_contrast, palette)
}

const RING_CACHE_HALF: f64 = 184.0;

/// Half the size of a cached ring picture. It is a whole number of pixels, so that the middle of
/// the ring lies between the same pixels as in a ring drawn directly.
fn ring_cache_half(device_scale: f64) -> f64 {
    (RING_CACHE_HALF * device_scale).ceil() / device_scale
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct RingMaterialKey {
    material: Material,
    top: [u64; 3],
    mid: [u64; 3],
    bottom: [u64; 3],
    shadow: [u64; 3],
    sx: u64,
    sy: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct RingRimKey {
    high_contrast: bool,
    rim_top: [u64; 3],
    rim_bottom: [u64; 3],
    sx: u64,
    sy: u64,
}

fn draw_ring_material_cached(
    cr: &Context,
    material: Material,
    palette: &Palette,
) -> Result<(), cairo::Error> {
    thread_local! {
        static CACHE: RefCell<Option<(RingMaterialKey, ImageSurface)>> = const { RefCell::new(None) };
    }
    let (sx, sy) = raster_device_scale(cr);
    let half = (ring_cache_half(sx), ring_cache_half(sy));
    let key = RingMaterialKey {
        material,
        top: rgb_bits(palette.ring_top),
        mid: rgb_bits(palette.ring_mid),
        bottom: rgb_bits(palette.ring_bottom),
        shadow: rgb_bits(palette.shadow),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    let surface = CACHE.with(|cache| -> Result<ImageSurface, cairo::Error> {
        let mut slot = cache.borrow_mut();
        if let Some((cached_key, surf)) = slot.as_ref()
            && *cached_key == key
        {
            return Ok(surf.clone());
        }
        let (dim_x, dim_y) = ((half.0 * 2.0 * sx).round() as i32, (half.1 * 2.0 * sy).round() as i32);
        let surf = ImageSurface::create(Format::ARgb32, dim_x, dim_y)?;
        surf.set_device_scale(sx, sy);
        {
            let ctx = Context::new(&surf)?;
            configure_crisp_context(&ctx);
            ctx.translate(half.0, half.1);
            ring_material(&ctx, material, palette)?;
        }
        *slot = Some((key, surf.clone()));
        Ok(surf)
    })?;
    paint_surface(cr, &surface, -half.0, -half.1, 1.0)
}

pub(crate) fn paint_surface(
    cr: &Context,
    surface: &ImageSurface,
    x: f64,
    y: f64,
    alpha: f64,
) -> Result<(), cairo::Error> {
    if alpha <= 0.004 {
        return Ok(());
    }
    let mat = cr.matrix();
    let (src_sx, src_sy) = surface.device_scale();
    let (dst_sx, dst_sy) = surface_device_scale(cr);
    let axis_aligned = mat.xy().abs() < 1e-6
        && mat.yx().abs() < 1e-6
        && mat.xx() > 0.0
        && mat.yy() > 0.0;
    let unit_device_ratio = axis_aligned
        && (mat.xx() * dst_sx - src_sx).abs() < 1e-3
        && (mat.yy() * dst_sy - src_sy).abs() < 1e-3;
    if unit_device_ratio {
        // Snap the blit origin to an exact destination device pixel so settled
        // cached text, rims, capsules, and icon plates copy 1:1 with zero blur.
        let dev_x = (mat.xx() * x + mat.x0()) * dst_sx;
        let dev_y = (mat.yy() * y + mat.y0()) * dst_sy;
        let snapped_x = (dev_x.round() / dst_sx - mat.x0()) / mat.xx();
        let snapped_y = (dev_y.round() / dst_sy - mat.y0()) / mat.yy();
        cr.set_source_surface(surface, snapped_x, snapped_y)?;
        cr.source().set_filter(cairo::Filter::Nearest);
    } else {
        cr.set_source_surface(surface, x, y)?;
        let eff_x = mat.xx().hypot(mat.yx()) * dst_sx / src_sx.max(1e-6);
        let eff_y = mat.xy().hypot(mat.yy()) * dst_sy / src_sy.max(1e-6);
        let filter = if eff_x < 0.5 || eff_y < 0.5 {
            cairo::Filter::Good
        } else {
            cairo::Filter::Bilinear
        };
        cr.source().set_filter(filter);
    }
    if alpha >= 0.996 {
        cr.paint()
    } else {
        cr.paint_with_alpha(alpha)
    }
}

fn draw_ring_rim_cached(
    cr: &Context,
    high_contrast: bool,
    palette: &Palette,
) -> Result<(), cairo::Error> {
    thread_local! {
        static CACHE: RefCell<Option<(RingRimKey, ImageSurface)>> = const { RefCell::new(None) };
    }
    let (sx, sy) = raster_device_scale(cr);
    let half = (ring_cache_half(sx), ring_cache_half(sy));
    let key = RingRimKey {
        high_contrast,
        rim_top: rgb_bits(palette.rim_top),
        rim_bottom: rgb_bits(palette.rim_bottom),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    let surface = CACHE.with(|cache| -> Result<ImageSurface, cairo::Error> {
        let mut slot = cache.borrow_mut();
        if let Some((cached_key, surf)) = slot.as_ref()
            && *cached_key == key
        {
            return Ok(surf.clone());
        }
        let (dim_x, dim_y) = ((half.0 * 2.0 * sx).round() as i32, (half.1 * 2.0 * sy).round() as i32);
        let surf = ImageSurface::create(Format::ARgb32, dim_x, dim_y)?;
        surf.set_device_scale(sx, sy);
        {
            let ctx = Context::new(&surf)?;
            configure_crisp_context(&ctx);
            ctx.translate(half.0, half.1);
            draw_ring_rim(&ctx, high_contrast, palette)?;
        }
        *slot = Some((key, surf.clone()));
        Ok(surf)
    })?;
    paint_surface(cr, &surface, -half.0, -half.1, 1.0)
}

const LABEL_INNER_MARGIN: f64 = 3.0;
const LABEL_OUTER_MARGIN: f64 = 4.5;
const LABEL_RAY_MARGIN: f64 = 3.5;
const MIN_MAIN_FONT: f64 = 9.5;
const MAX_HOVER_ZOOM: f64 = 1.04;

/// Horizontal `[lo, hi]` span on scanline `y` that lies inside the annular sector
/// `[start, end]` with inner/outer/ray padding, picking the interval closest to `ref_x`.
fn sector_horizontal_span_at_y(
    y: f64,
    start: f64,
    end: f64,
    ref_x: f64,
) -> Option<(f64, f64)> {
    let r_in = INNER + LABEL_INNER_MARGIN;
    let r_out = OUTER - LABEL_OUTER_MARGIN;
    if y.abs() >= r_out {
        return None;
    }
    let x_out = (r_out * r_out - y * y).sqrt();
    let mut intervals = [(0.0_f64, 0.0_f64); 2];
    let mut len = if y.abs() < r_in {
        let x_in = (r_in * r_in - y * y).sqrt();
        intervals[0] = (-x_out, -x_in);
        intervals[1] = (x_in, x_out);
        2
    } else {
        intervals[0] = (-x_out, x_out);
        1
    };

    if end - start <= PI + 1e-4 {
        let planes = [
            (-start.sin(), start.cos()),
            (end.sin(), -end.cos()),
        ];
        let mut out_len = 0;
        for i in 0..len {
            let (mut lo, mut hi) = intervals[i];
            for (a, b) in planes {
                let rhs = LABEL_RAY_MARGIN - b * y;
                if a > 1e-9 {
                    lo = lo.max(rhs / a);
                } else if a < -1e-9 {
                    hi = hi.min(rhs / a);
                } else if rhs > 0.0 {
                    lo = hi + 1.0;
                }
            }
            if lo < hi {
                intervals[out_len] = (lo, hi);
                out_len += 1;
            }
        }
        len = out_len;
    }

    intervals[..len].iter().copied().min_by(|&(l1, h1), &(l2, h2)| {
        let dist = |lo: f64, hi: f64| {
            if ref_x < lo {
                lo - ref_x
            } else if ref_x > hi {
                ref_x - hi
            } else {
                0.0
            }
        };
        dist(l1, h1).total_cmp(&dist(l2, h2))
    })
}

/// Safe horizontal `[lo, hi]` range inside sector `[start, end]` across the vertical
/// band `[y_top, y_bot]`.
fn sector_label_span(
    y_top: f64,
    y_bot: f64,
    start: f64,
    end: f64,
    ref_x: f64,
) -> Option<(f64, f64)> {
    let ys = [y_top, y_bot, 0.0];
    let n = if y_top < 0.0 && 0.0 < y_bot { 3 } else { 2 };
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    for &y in &ys[..n] {
        let (l, h) = sector_horizontal_span_at_y(y, start, end, ref_x)?;
        lo = lo.max(l);
        hi = hi.min(h);
    }
    (lo < hi).then_some((lo, hi))
}

#[derive(Clone, Copy)]
struct ItemStyle {
    horizontal_radius: f64,
    plate: f64,
    icon_size: f64,
    icon_y: f64,
    label_y: f64,
    base_font: f64,
    max_label_width: f64,
    shrink_to_fit: bool,
}

fn item_style(main: bool, count: usize) -> ItemStyle {
    if main && count <= 3 {
        // Longer home labels need clearance where the rim curves inward below them.
        ItemStyle {
            horizontal_radius: ITEM_RADIUS - 8.0,
            plate: 41.0,
            icon_size: 26.0,
            icon_y: -12.0,
            label_y: 22.0,
            base_font: 15.0,
            max_label_width: 148.0,
            shrink_to_fit: true,
        }
    } else if main && count <= 5 {
        ItemStyle {
            horizontal_radius: ITEM_RADIUS,
            plate: 36.0,
            icon_size: 23.0,
            icon_y: -10.5,
            label_y: 19.5,
            base_font: 13.5,
            max_label_width: 148.0,
            shrink_to_fit: true,
        }
    } else if main {
        ItemStyle {
            horizontal_radius: ITEM_RADIUS,
            plate: 33.0,
            icon_size: 21.0,
            icon_y: -9.5,
            label_y: 18.0,
            base_font: 12.5,
            max_label_width: 148.0,
            shrink_to_fit: true,
        }
    } else {
        ItemStyle {
            horizontal_radius: ITEM_RADIUS,
            plate: 32.0,
            icon_size: 20.0,
            icon_y: -9.0,
            label_y: 17.5,
            base_font: 12.5,
            max_label_width: if count <= 3 { 104.0 } else { 83.0 },
            shrink_to_fit: false,
        }
    }
}

#[cfg(test)]
fn fit_item_label(
    cr: &Context,
    label: &str,
    sector_bounds: (f64, f64),
    origin: (f64, f64),
    style: ItemStyle,
    zoom: f64,
) -> (gtk::pango::Layout, f64, f64) {
    let (start, end) = sector_bounds;
    let (origin_x, origin_y) = origin;
    let mut layout = text_layout(cr, label, style.base_font, true);
    let (mut text_w, text_h) = layout.pixel_size();
    let zoom_ref = zoom.max(MAX_HOVER_ZOOM);
    let y_center = origin_y + style.label_y * zoom_ref;
    let half_h = (f64::from(text_h) / 2.0 + 1.0) * zoom_ref;

    let local_span = sector_label_span(y_center - half_h, y_center + half_h, start, end, origin_x)
        .map(|(lo, hi)| ((lo - origin_x) / zoom_ref, (hi - origin_x) / zoom_ref));

    let Some((local_lo, local_hi)) = local_span else {
        return (layout, 0.0, style.max_label_width.min(104.0));
    };

    let avail_w = (local_hi - local_lo).max(0.0);
    let width = avail_w.min(style.max_label_width);
    if style.shrink_to_fit && f64::from(text_w) > width && width > 0.0 {
        let mut size = (style.base_font * (width / f64::from(text_w)))
            .clamp(MIN_MAIN_FONT, style.base_font);
        layout = text_layout(cr, label, size, true);
        text_w = layout.pixel_size().0;
        while f64::from(text_w) > width && size > MIN_MAIN_FONT {
            size = (size - 0.5).max(MIN_MAIN_FONT);
            layout = text_layout(cr, label, size, true);
            text_w = layout.pixel_size().0;
        }
    }

    let draw_w = f64::from(text_w).min(width);
    let label_x = if local_lo <= -draw_w / 2.0 && draw_w / 2.0 <= local_hi {
        0.0
    } else if draw_w < avail_w {
        0.0_f64.clamp(local_lo + draw_w / 2.0, local_hi - draw_w / 2.0)
    } else {
        (local_lo + local_hi) * 0.5
    };
    (layout, label_x, width)
}

fn fit_item_label_cached(
    label: &str,
    sector_bounds: (f64, f64),
    origin: (f64, f64),
    style: ItemStyle,
    zoom: f64,
) -> (f64, f64, f64) {
    let (start, end) = sector_bounds;
    let (origin_x, origin_y) = origin;
    let mut size = style.base_font;
    let (mut text_w, text_h) = measure_text(label, size, true);
    let zoom_ref = zoom.max(MAX_HOVER_ZOOM);
    let y_center = origin_y + style.label_y * zoom_ref;
    let half_h = (f64::from(text_h) / 2.0 + 1.0) * zoom_ref;

    let local_span = sector_label_span(y_center - half_h, y_center + half_h, start, end, origin_x)
        .map(|(lo, hi)| ((lo - origin_x) / zoom_ref, (hi - origin_x) / zoom_ref));

    let Some((local_lo, local_hi)) = local_span else {
        return (size, 0.0, style.max_label_width.min(104.0));
    };

    let avail_w = (local_hi - local_lo).max(0.0);
    let width = avail_w.min(style.max_label_width);
    if style.shrink_to_fit && f64::from(text_w) > width && width > 0.0 {
        size = (style.base_font * (width / f64::from(text_w)))
            .clamp(MIN_MAIN_FONT, style.base_font);
        text_w = measure_text(label, size, true).0;
        while f64::from(text_w) > width && size > MIN_MAIN_FONT {
            size = (size - 0.5).max(MIN_MAIN_FONT);
            text_w = measure_text(label, size, true).0;
        }
    }

    let draw_w = f64::from(text_w).min(width);
    let label_x = if local_lo <= -draw_w / 2.0 && draw_w / 2.0 <= local_hi {
        0.0
    } else if draw_w < avail_w {
        0.0_f64.clamp(local_lo + draw_w / 2.0, local_hi - draw_w / 2.0)
    } else {
        (local_lo + local_hi) * 0.5
    };
    (size, label_x, width)
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_foreground(
    cr: &Context,
    item: &Item,
    tint: Rgb,
    y: f64,
    plate: f64,
    icon_size: f64,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    cr.save()?;
    if let Some(image) = &item.pixbuf {
        let width = f64::from(image.width());
        let height = f64::from(image.height());
        let scale = (plate - 5.0) / width.max(height);
        cr.translate(0.0, y);
        cr.scale(scale, scale);
        let icon_filter = if scale < 0.5 {
            cairo::Filter::Good
        } else {
            cairo::Filter::Bilinear
        };
        if item.monochrome_icon {
            if let Ok(surface) = pixbuf_surface(image) {
                let pattern = cairo::SurfacePattern::create(&surface);
                pattern.set_filter(icon_filter);
                cr.translate(-width / 2.0, -height / 2.0);
                color(cr, tint, alpha);
                cr.mask(&pattern)?;
            } else {
                cr.set_source_pixbuf(image, -width / 2.0, -height / 2.0);
                cr.source().set_filter(icon_filter);
                if alpha < 1.0 {
                    cr.paint_with_alpha(alpha)?;
                } else {
                    cr.paint()?;
                }
            }
        } else if let Ok(surface) = pixbuf_surface(image) {
            paint_surface(cr, &surface, -width / 2.0, -height / 2.0, alpha)?;
        } else {
            cr.set_source_pixbuf(image, -width / 2.0, -height / 2.0);
            cr.source().set_filter(icon_filter);
            if alpha < 1.0 {
                cr.paint_with_alpha(alpha)?;
            } else {
                cr.paint()?;
            }
        }
    } else if let Icon::ColorSwatch(r, g, b) = item.icon {
        cr.translate(-icon_size / 2.0, y - icon_size / 2.0);
        cr.scale(icon_size / 24.0, icon_size / 24.0);
        cr.new_path();
        cr.arc(12.0, 12.0, 7.8, 0.0, TAU);
        cr.set_source_rgba(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
            alpha,
        );
        cr.fill_preserve()?;
        color(cr, palette.text_primary, 0.55 * alpha);
        cr.set_line_width(1.6);
        cr.stroke()?;
    } else {
        cr.translate(-icon_size / 2.0, y - icon_size / 2.0);
        cr.scale(icon_size / 24.0, icon_size / 24.0);
        color(cr, tint, alpha);
        glyph(cr, item.icon)?;
    }
    cr.restore()
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_plate_uncached(
    cr: &Context,
    item: &Item,
    tint: Rgb,
    y: f64,
    plate: f64,
    icon_size: f64,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    // Draw flat tinted plate, then foreground, then active indicator dot on top.
    rounded_rect(
        cr,
        -plate / 2.0,
        y - plate / 2.0,
        plate,
        plate,
        plate * 0.29,
    );
    color(cr, tint, 0.14 * alpha);
    cr.fill_preserve()?;
    color(cr, tint, 0.36 * alpha);
    cr.set_line_width(0.85);
    cr.stroke()?;
    draw_icon_foreground(cr, item, tint, y, plate, icon_size, palette, alpha)?;
    if item.active {
        let dot_x = plate / 2.0 - 2.0;
        let dot_y = y - plate / 2.0 + 2.0;
        cr.new_sub_path();
        cr.arc(dot_x, dot_y, 3.8, 0.0, TAU);
        color(cr, tint, 0.98 * alpha);
        cr.fill_preserve()?;
        cr.set_line_width(1.2);
        color(cr, palette.ring_fill(), 0.95 * alpha);
        cr.stroke()?;
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct IconPlateKey {
    icon: Icon,
    pixbuf_ptr: usize,
    monochrome_icon: bool,
    active: bool,
    plate_bits: u64,
    icon_size_bits: u64,
    tint: [u64; 3],
    ring_fill: [u64; 3],
    text_primary: [u64; 3],
    sx: u64,
    sy: u64,
}

struct CachedIconPlate {
    pixbuf: Option<glib::WeakRef<Pixbuf>>,
    surface: ImageSurface,
    half: f64,
}

fn cached_icon_plate_surface(
    cr: &Context,
    item: &Item,
    tint: Rgb,
    plate: f64,
    icon_size: f64,
    palette: &Palette,
) -> Result<(ImageSurface, f64), cairo::Error> {
    thread_local! {
        static CACHE: RefCell<HashMap<IconPlateKey, CachedIconPlate>> =
            RefCell::new(HashMap::new());
    }
    let (sx, sy) = raster_device_scale(cr);
    let key = IconPlateKey {
        icon: item.icon,
        pixbuf_ptr: item.pixbuf.as_ref().map_or(0, |pb| pb.as_ptr() as usize),
        monochrome_icon: item.monochrome_icon,
        active: item.active,
        plate_bits: plate.to_bits(),
        icon_size_bits: icon_size.to_bits(),
        tint: rgb_bits(tint),
        ring_fill: rgb_bits(palette.ring_fill()),
        text_primary: rgb_bits(palette.text_primary),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(entry) = map.get(&key) {
            let valid = match (&item.pixbuf, &entry.pixbuf) {
                (Some(pb), Some(w)) => w.upgrade().is_some_and(|alive| alive == *pb),
                (None, None) => true,
                _ => false,
            };
            if valid {
                return Ok((entry.surface.clone(), entry.half));
            }
        }
        // Tight bounding half-size reduces rotated bilinear pixel count (~20% fewer pixels).
        let pad = if item.active { 3.5 } else { 1.5 };
        let half = (plate * 0.5 + pad).ceil();
        let dim_x = (half * 2.0 * sx).ceil() as i32;
        let dim_y = (half * 2.0 * sy).ceil() as i32;
        let surf = ImageSurface::create(Format::ARgb32, dim_x, dim_y)?;
        surf.set_device_scale(sx, sy);
        {
            let ctx = Context::new(&surf)?;
            configure_crisp_context(&ctx);
            ctx.translate(half, half);
            draw_icon_plate_uncached(&ctx, item, tint, 0.0, plate, icon_size, palette, 1.0)?;
        }
        if map.len() >= 128 {
            map.retain(|_, entry| entry.pixbuf.as_ref().is_none_or(|w| w.upgrade().is_some()));
            if map.len() >= 128 {
                map.clear();
            }
        }
        map.insert(
            key,
            CachedIconPlate {
                pixbuf: item.pixbuf.as_ref().map(ObjectExt::downgrade),
                surface: surf.clone(),
                half,
            },
        );
        Ok((surf, half))
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_icon_plate_live(
    cr: &Context,
    item: &Item,
    tint: Rgb,
    transitioning: bool,
    y: f64,
    plate: f64,
    icon_size: f64,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    if alpha <= 0.004 {
        return Ok(());
    }
    if transitioning {
        return draw_icon_plate_uncached(cr, item, tint, y, plate, icon_size, palette, alpha);
    }
    draw_icon_plate_tinted(cr, item, tint, y, plate, icon_size, palette, alpha)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_icon_plate_tinted(
    cr: &Context,
    item: &Item,
    tint: Rgb,
    y: f64,
    plate: f64,
    icon_size: f64,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    if alpha <= 0.004 {
        return Ok(());
    }
    // Snap ring/settled plate sizes to their exact canonical key so late morph
    // frames never allocate throwaway cache entries, and reuse the canonical
    // 48px box plate (single blit) while `plate` interpolates across 32..48.
    const BOX_PLATE: f64 = 48.0;
    const BOX_ICON: f64 = 26.0;
    let canonical = [
        (32.0, 20.0),
        (33.0, 21.0),
        (36.0, 23.0),
        (41.0, 26.0),
        (BOX_PLATE, BOX_ICON),
    ]
    .into_iter()
    .find(|&(p, i)| (plate - p).abs() < 0.05 && (icon_size - i).abs() < 0.05);
    if let Some((cp, ci)) = canonical {
        let (surf, half) = cached_icon_plate_surface(cr, item, tint, cp, ci, palette)?;
        return paint_surface(cr, &surf, -half, y - half, alpha);
    }

    let (surf, half) = cached_icon_plate_surface(cr, item, tint, BOX_PLATE, BOX_ICON, palette)?;
    let s = plate / BOX_PLATE;
    cr.save()?;
    cr.translate(0.0, y);
    cr.scale(s, s);
    paint_surface(cr, &surf, -half, -half, alpha)?;
    cr.restore()
}

#[cfg(test)]
fn draw_icon_plate(
    cr: &Context,
    item: &Item,
    y: f64,
    plate: f64,
    icon_size: f64,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    draw_icon_plate_tinted(
        cr,
        item,
        palette.accent(item.icon),
        y,
        plate,
        icon_size,
        palette,
        alpha,
    )
}

fn apply_mark_stroke_style(
    cr: &Context,
    mark: FileMark,
    phase: f64,
    strength: f64,
    high_contrast: bool,
    alpha: f64,
    line_width: f64,
) -> f64 {
    cr.set_line_width(if high_contrast {
        line_width + 0.5
    } else {
        line_width
    });
    match mark {
        FileMark::Copy => {
            cr.set_dash(&[7.0, 5.0], -(phase * 22.0));
            (if high_contrast { 1.0 } else { 0.94 }) * strength * alpha
        }
        FileMark::Cut => {
            cr.set_dash(&[5.0, 5.0], -(phase * 22.0));
            (if high_contrast { 1.0 } else { 0.92 }) * strength * alpha
        }
        FileMark::Delete => {
            cr.set_dash(&[], 0.0);
            let breathe = if phase > 0.0 {
                0.58 + 0.38 * (0.5 + 0.5 * (phase * 2.6).sin())
            } else {
                0.92
            };
            (if high_contrast { 1.0 } else { breathe }) * strength * alpha
        }
        FileMark::Selected | FileMark::Favorite => {
            cr.set_dash(&[], 0.0);
            (if high_contrast { 1.0 } else { 0.88 }) * strength * alpha
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_staging_pill(
    cr: &Context,
    cx: f64,
    cy: f64,
    badge: StagingBadge<'_>,
    phase: f64,
    palette: &Palette,
    material: Material,
    high_contrast: bool,
    alpha: f64,
) -> Result<(f64, f64), cairo::Error> {
    let (tw, _) = measure_text(badge.label, 11.0, true);
    let h = 22.0;
    let w = (f64::from(tw) + 20.0).clamp(48.0, 148.0);
    let x = cx - w * 0.5;
    let y = cy - h * 0.5;
    let tint = palette.mark_accent(badge.mark);

    cr.save()?;
    rounded_rect(cr, x, y, w, h, h * 0.5);
    color(cr, palette.capsule_fill(), material.ring_opacity(0.96) * alpha);
    cr.fill_preserve()?;
    color(cr, tint, 0.20 * alpha);
    cr.fill_preserve()?;
    let stroke_alpha =
        apply_mark_stroke_style(cr, badge.mark, phase, 1.0, high_contrast, alpha, 1.45);
    color(cr, tint, stroke_alpha);
    cr.stroke()?;
    cr.set_dash(&[], 0.0);

    draw_cached_centered_text(
        cr,
        badge.label,
        11.0,
        true,
        (cx, cy),
        w - 12.0,
        palette.text_primary,
        palette.text_shadow,
        alpha,
    )?;
    cr.restore()?;
    Ok((w, h))
}

#[allow(clippy::too_many_arguments)]
fn draw_item(
    cr: &Context,
    item: &Item,
    tint: Rgb,
    tint_transitioning: bool,
    mark: Option<(FileMark, f64)>,
    start: f64,
    end: f64,
    count: usize,
    pressed: bool,
    focus: f64,
    tilt: f64,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    cr.save()?;
    let angle = (start + end) * 0.5;
    let main = matches!(
        item.icon,
        Icon::Files
            | Icon::Applications
            | Icon::Windows
            | Icon::Wifi
            | Icon::Bluetooth
            | Icon::Notifications
            | Icon::CustomMenu
    );
    let style = item_style(main, count);
    let origin_x = style.horizontal_radius * angle.cos();
    let origin_y = ITEM_RADIUS * angle.sin();
    cr.translate(origin_x, origin_y);
    let zoom = if pressed { 0.96 } else { 1.0 + 0.04 * focus };
    if (zoom - 1.0).abs() >= 1e-4 {
        cr.scale(zoom, zoom);
    }
    let icon_alpha = match mark {
        Some((FileMark::Cut, s)) => alpha * (1.0 - 0.38 * s),
        _ => alpha,
    };
    let (plate_tint, plate_transitioning) = match mark {
        Some((m, s)) => (
            lerp_rgb(tint, palette.mark_accent(m), 0.72 * s),
            tint_transitioning || (s > 0.002 && s < 0.998),
        ),
        None => (tint, tint_transitioning),
    };
    cr.save()?;
    // Below 0.003 rad (~0.17°), displacement at the plate corner is <0.07 px;
    // skipping rotation keeps Pixman on its ~5× faster unrotated SSE2 path.
    if tilt.abs() >= 0.003 {
        cr.rotate(tilt);
    }
    draw_icon_plate_live(
        cr,
        item,
        plate_tint,
        plate_transitioning,
        style.icon_y,
        style.plate,
        style.icon_size,
        palette,
        icon_alpha,
    )?;
    cr.restore()?;

    let (font_size, label_x, width) = fit_item_label_cached(
        &item.label,
        (start, end),
        (origin_x, origin_y),
        style,
        zoom,
    );
    let label_alpha = match mark {
        Some((FileMark::Cut, s)) => alpha * (1.0 - 0.14 * s),
        _ => alpha,
    };
    draw_cached_centered_text(
        cr,
        &item.label,
        font_size,
        true,
        (label_x, style.label_y),
        width,
        palette.text_primary,
        palette.text_shadow,
        label_alpha,
    )?;
    cr.restore()
}

const PERSPECTIVE_D: f64 = 1050.0;
const RING_HALF_THICKNESS: f64 = 11.0;
const RING_SEGMENTS: usize = 64;

#[derive(Clone, Copy)]
struct Vec3(f64, f64, f64);

impl Vec3 {
    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1, self.2 + other.2)
    }

    fn scale(self, s: f64) -> Self {
        Self(self.0 * s, self.1 * s, self.2 * s)
    }

    fn dot(self, other: Self) -> f64 {
        self.0 * other.0 + self.1 * other.1 + self.2 * other.2
    }

    fn cross(self, other: Self) -> Self {
        Self(
            self.1 * other.2 - self.2 * other.1,
            self.2 * other.0 - self.0 * other.2,
            self.0 * other.1 - self.1 * other.0,
        )
    }

    fn normalize(self) -> Self {
        let len = self.dot(self).sqrt();
        if len > 0.0 {
            Self(self.0 / len, self.1 / len, self.2 / len)
        } else {
            Self(0.0, 0.0, 1.0)
        }
    }
}

struct Transform3D {
    r: [[f64; 3]; 3],
}

impl Transform3D {
    fn from_pose(pose: LoadingPose) -> Self {
        Self { r: pose.rotation }
    }

    fn rotate(&self, v: Vec3) -> Vec3 {
        Vec3(
            self.r[0][0] * v.0 + self.r[0][1] * v.1 + self.r[0][2] * v.2,
            self.r[1][0] * v.0 + self.r[1][1] * v.1 + self.r[1][2] * v.2,
            self.r[2][0] * v.0 + self.r[2][1] * v.1 + self.r[2][2] * v.2,
        )
    }

    fn project_world(w: Vec3) -> (f64, f64, f64) {
        let persp = PERSPECTIVE_D / (PERSPECTIVE_D - w.2);
        (w.0 * persp, w.1 * persp, w.2)
    }

    fn project(&self, p: Vec3) -> (f64, f64, f64) {
        Self::project_world(self.rotate(p))
    }

    fn cam_local(&self) -> Vec3 {
        Vec3(
            self.r[2][0] * PERSPECTIVE_D,
            self.r[2][1] * PERSPECTIVE_D,
            self.r[2][2] * PERSPECTIVE_D,
        )
    }
}

fn rgb_close(a: Rgb, b: Rgb) -> bool {
    (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4 && (a.2 - b.2).abs() < 1e-4
}

fn trace_polygon(cr: &Context, pts: &[(f64, f64)]) {
    if let Some(&(x0, y0)) = pts.first() {
        cr.move_to(x0, y0);
        for &(x, y) in &pts[1..] {
            cr.line_to(x, y);
        }
        cr.close_path();
    }
}

fn convex_hull(mut pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut lower: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

struct ConvexScanner {
    left: Vec<(f64, f64)>,
    right: Vec<(f64, f64)>,
    li: usize,
    ri: usize,
    min_y: f64,
    max_y: f64,
}

impl ConvexScanner {
    fn new(poly: &[(f64, f64)]) -> Option<Self> {
        let n = poly.len();
        if n < 3 {
            return None;
        }
        let mut top = 0;
        let mut bot = 0;
        for i in 1..n {
            if poly[i].1 < poly[top].1 {
                top = i;
            }
            if poly[i].1 > poly[bot].1 {
                bot = i;
            }
        }
        let min_y = poly[top].1;
        let max_y = poly[bot].1;
        if min_y.partial_cmp(&max_y) != Some(std::cmp::Ordering::Less) {
            return None;
        }
        let mut left = Vec::with_capacity(n / 2 + 2);
        let mut i = top;
        loop {
            left.push(poly[i]);
            if i == bot {
                break;
            }
            i = (i + 1) % n;
        }
        let mut right = Vec::with_capacity(n / 2 + 2);
        let mut i = top;
        loop {
            right.push(poly[i]);
            if i == bot {
                break;
            }
            i = (i + n - 1) % n;
        }
        Some(Self {
            left,
            right,
            li: 0,
            ri: 0,
            min_y,
            max_y,
        })
    }

    fn span(&mut self, y: f64) -> Option<(f64, f64)> {
        if y < self.min_y || y >= self.max_y {
            return None;
        }
        while self.li + 1 < self.left.len() && self.left[self.li + 1].1 <= y {
            self.li += 1;
        }
        while self.ri + 1 < self.right.len() && self.right[self.ri + 1].1 <= y {
            self.ri += 1;
        }
        if self.li + 1 >= self.left.len() || self.ri + 1 >= self.right.len() {
            return None;
        }
        let (lx0, ly0) = self.left[self.li];
        let (lx1, ly1) = self.left[self.li + 1];
        let (rx0, ry0) = self.right[self.ri];
        let (rx1, ry1) = self.right[self.ri + 1];
        if ly1.partial_cmp(&ly0) != Some(std::cmp::Ordering::Greater)
            || ry1.partial_cmp(&ry0) != Some(std::cmp::Ordering::Greater)
        {
            return None;
        }
        let x_a = lx0 + ((y - ly0) / (ly1 - ly0)) * (lx1 - lx0);
        let x_b = rx0 + ((y - ry0) / (ry1 - ry0)) * (rx1 - rx0);
        let (lo, hi) = if x_a <= x_b { (x_a, x_b) } else { (x_b, x_a) };
        (lo < hi).then_some((lo, hi))
    }
}

fn blur_region_3d(
    geom: &Geometry,
    scale: f64,
    outer_hull: &[(f64, f64)],
    inner_front: &[(f64, f64, f64)],
    inner_back: &[(f64, f64, f64)],
) -> Region {
    let outer_s: Vec<(f64, f64)> = outer_hull
        .iter()
        .map(|&(x, y)| (geom.center_x + x * scale, geom.center_y + y * scale))
        .collect();
    let Some(mut outer_scan) = ConvexScanner::new(&outer_s) else {
        return Region::create();
    };
    let inner_f_s: Vec<(f64, f64)> = inner_front
        .iter()
        .map(|&(x, y, _)| (geom.center_x + x * scale, geom.center_y + y * scale))
        .collect();
    let inner_b_s: Vec<(f64, f64)> = inner_back
        .iter()
        .map(|&(x, y, _)| (geom.center_x + x * scale, geom.center_y + y * scale))
        .collect();
    let mut inner_f_scan = ConvexScanner::new(&inner_f_s);
    let mut inner_b_scan = ConvexScanner::new(&inner_b_s);

    let first_pixel = |edge: f64| (edge - 0.5).ceil() as i32;
    let y0 = first_pixel(outer_scan.min_y);
    let y1 = first_pixel(outer_scan.max_y);
    let mut rows = Vec::with_capacity((y1 - y0).max(0) as usize * 2);
    for y in y0..y1 {
        let y_mid = f64::from(y) + 0.5;
        let Some((out_l, out_r)) = outer_scan.span(y_mid) else {
            continue;
        };
        let hole = match (
            inner_f_scan.as_mut().and_then(|s| s.span(y_mid)),
            inner_b_scan.as_mut().and_then(|s| s.span(y_mid)),
        ) {
            (Some((l1, r1)), Some((l2, r2))) => {
                let hl = l1.max(l2);
                let hr = r1.min(r2);
                (hr > hl).then_some((hl, hr))
            }
            _ => None,
        };
        let ol = first_pixel(out_l);
        let or = first_pixel(out_r);
        if let Some((hl, hr)) = hole {
            let hl_px = first_pixel(hl).clamp(ol, or);
            let hr_px = first_pixel(hr).clamp(ol, or);
            if hl_px > ol {
                rows.push(RectangleInt::new(ol, y, hl_px - ol, 1));
            }
            if or > hr_px {
                rows.push(RectangleInt::new(hr_px, y, or - hr_px, 1));
            }
        } else if or > ol {
            rows.push(RectangleInt::new(ol, y, or - ol, 1));
        }
    }
    Region::create_rectangles(&rows)
}

fn draw_sector_chrome(
    cr: &Context,
    sector_view: &crate::motion::Sector<'_>,
    view: &View<'_>,
    palette: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let slot = sector_view.slot;
    let (start, end) = (sector_view.start, sector_view.end);
    let span = end - start;
    let pressed = slot.index.is_some() && slot.index == view.pressed;
    let focus = slot.focus().clamp(0.0, 1.0);
    let active_mark = slot.active_mark();

    if let Some((mark, mark_t)) = active_mark {
        let mark_tint = palette.mark_accent(mark);
        sector(cr, start, end);
        color(
            cr,
            mark_tint,
            (if pressed { 0.22 } else { 0.10 + 0.05 * focus }) * mark_t * alpha,
        );
        cr.fill()?;
    }

    // While the highlight glides between sectors it is drawn once for all of them.
    if view.motion.wedge().is_none()
        && (slot.focused() || pressed || focus > 0.005)
        && let Some(face) = slot.faces.last()
    {
        let (base_tint, _) = view.item_accent_mixed(&face.item, slot.accent_mix(), pressed);
        let tint = active_mark
            .map(|(m, s)| lerp_rgb(base_tint, palette.mark_accent(m), s))
            .unwrap_or(base_tint);
        if active_mark.is_none() {
            let fill_alpha = if pressed {
                0.23
            } else if slot.focused() {
                0.05 + 0.08 * focus
            } else {
                0.13 * focus
            };
            sector(cr, start, end);
            color(cr, tint, fill_alpha * alpha);
            cr.fill()?;
        }
        if active_mark.is_none() {
            if span >= TAU - 0.0001 {
                cr.arc(0.0, 0.0, OUTER - 2.6, 0.0, TAU);
                cr.close_path();
            } else {
                let inset = 0.026_f64.min(span * 0.25).min((TAU - span) * 0.5);
                cr.arc(0.0, 0.0, OUTER - 2.6, start + inset, end - inset);
            }
            let stroke_alpha = if pressed {
                0.98
            } else if slot.focused() {
                0.45 + 0.53 * focus
            } else {
                0.98 * focus
            };
            cr.set_line_cap(LineCap::Round);
            cr.set_line_width(if view.high_contrast { 3.5 } else { 2.6 });
            color(cr, tint, stroke_alpha * alpha);
            cr.stroke()?;
        }
    }

    if let Some((mark, mark_t)) = active_mark {
        let mark_tint = palette.mark_accent(mark);
        let phase = view.motion.mark_phase();
        cr.save()?;
        cr.set_line_cap(LineCap::Round);
        let stroke_alpha = apply_mark_stroke_style(
            cr,
            mark,
            phase,
            mark_t,
            view.high_contrast,
            alpha,
            2.6,
        );
        color(cr, mark_tint, stroke_alpha);
        if span >= TAU - 0.0001 {
            cr.arc(0.0, 0.0, OUTER - 2.6, 0.0, TAU);
            cr.close_path();
        } else {
            let inset = 0.026_f64.min(span * 0.25).min((TAU - span) * 0.5);
            cr.arc(0.0, 0.0, OUTER - 2.6, start + inset, end - inset);
        }
        cr.stroke()?;

        // Subtle matching inner arc makes staged sectors unmistakable even in dense rings.
        let inner_alpha = apply_mark_stroke_style(
            cr,
            mark,
            phase,
            mark_t,
            view.high_contrast,
            alpha * 0.65,
            1.6,
        );
        color(cr, mark_tint, inner_alpha);
        if span >= TAU - 0.0001 {
            cr.arc(0.0, 0.0, INNER + 2.2, 0.0, TAU);
            cr.close_path();
        } else {
            let inset = 0.04_f64.min(span * 0.25).min((TAU - span) * 0.5);
            cr.arc(0.0, 0.0, INNER + 2.2, start + inset, end - inset);
        }
        cr.stroke()?;
        cr.restore()?;
    }

    if span < TAU - 0.0001 {
        cr.move_to((INNER + 1.0) * start.cos(), (INNER + 1.0) * start.sin());
        cr.line_to((OUTER - 1.0) * start.cos(), (OUTER - 1.0) * start.sin());
        let opacity = slot
            .faces
            .iter()
            .map(|face| face.opacity)
            .sum::<f64>()
            .min(1.0);
        color(
            cr,
            palette.divider,
            opacity * if view.high_contrast { 0.72 } else { 0.19 } * alpha,
        );
        cr.set_line_width(1.0);
        cr.stroke()?;
    }
    Ok(())
}

/// Draw the ring's items, and with `chrome` also the sectors they lie on.
fn draw_sectors(
    cr: &Context,
    view: &View<'_>,
    palette: &Palette,
    alpha: f64,
    chrome: bool,
) -> Result<(), cairo::Error> {
    if alpha <= 0.004 {
        return Ok(());
    }
    let count = view.count;
    if chrome && let Some(wedge) = view.motion.wedge() {
        draw_gliding_highlight(cr, view, &wedge, alpha)?;
    }
    for sector_view in view.motion.sectors() {
        let slot = sector_view.slot;
        if slot.born_in_box() {
            continue;
        }
        let (start, end) = (sector_view.start, sector_view.end);
        let span = end - start;
        let pressed = slot.index.is_some() && slot.index == view.pressed;
        if chrome {
            draw_sector_chrome(cr, &sector_view, view, palette, alpha)?;
        }
        // Wide active sectors (up to 8 items: TAU/8 ≈ 0.785) already fit their
        // icon plates and fitted labels inside the wedge; skip Cairo's expensive
        // curved arc clip mask unless a wedge is shrinking or narrow.
        let needs_sector_clip = span < 0.72 || slot.index.is_none();
        if needs_sector_clip {
            cr.save()?;
            sector(cr, start, end);
            cr.clip();
        }
        for face in &slot.faces {
            let face_alpha = face.opacity * alpha;
            if face_alpha <= 0.008 {
                continue;
            }
            let (tint, tint_transitioning) =
                view.item_accent_mixed(&face.item, slot.accent_mix(), pressed);
            draw_item(
                cr,
                &face.item,
                tint,
                tint_transitioning,
                slot.active_mark(),
                start,
                end,
                count,
                pressed,
                slot.focus(),
                slot.tilt(),
                palette,
                face_alpha,
            )?;
        }
        if needs_sector_clip {
            cr.restore()?;
        }
        cr.new_path();
    }
    Ok(())
}

static RING_COS_SIN: LazyLock<[(f64, f64); RING_SEGMENTS]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let a = TAU * i as f64 / RING_SEGMENTS as f64;
        (a.cos(), a.sin())
    })
});

static RING_MID_COS_SIN: LazyLock<[(f64, f64); RING_SEGMENTS]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let a = TAU * (i as f64 + 0.5) / RING_SEGMENTS as f64;
        (a.cos(), a.sin())
    })
});

fn draw_loading_ring_3d(
    cr: &Context,
    geom: &Geometry,
    scale: f64,
    view: &View<'_>,
    material: Material,
    pose: LoadingPose,
) -> Result<Region, cairo::Error> {
    let palette = view.palette;
    let accent = view.loading_accent.unwrap_or(palette.rim_top);
    let tf = Transform3D::from_pose(pose);
    let cam = tf.cam_local();
    let half_h = RING_HALF_THICKNESS * pose.depth;

    let mut outer_front = Vec::with_capacity(RING_SEGMENTS);
    let mut outer_back = Vec::with_capacity(RING_SEGMENTS);
    let mut inner_front = Vec::with_capacity(RING_SEGMENTS);
    let mut inner_back = Vec::with_capacity(RING_SEGMENTS);
    let radius_scale = 1.0 - 0.025 * pose.depth;
    let outer_r = OUTER * radius_scale;
    let inner_r = INNER * radius_scale;

    for &(ca, sa) in RING_COS_SIN.iter() {
        outer_front.push(tf.project(Vec3(outer_r * ca, outer_r * sa, half_h)));
        outer_back.push(tf.project(Vec3(outer_r * ca, outer_r * sa, -half_h)));
        inner_front.push(tf.project(Vec3(inner_r * ca, inner_r * sa, half_h)));
        inner_back.push(tf.project(Vec3(inner_r * ca, inner_r * sa, -half_h)));
    }

    let mut hull_input = Vec::with_capacity(RING_SEGMENTS * 2);
    for &(x, y, _) in &outer_front {
        hull_input.push((x, y));
    }
    for &(x, y, _) in &outer_back {
        hull_input.push((x, y));
    }
    let outer_hull = convex_hull(hull_input);
    let (mut hx0, mut hy0, mut hx1, mut hy1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for &(x, y) in &outer_hull {
        hx0 = hx0.min(x);
        hy0 = hy0.min(y);
        hx1 = hx1.max(x);
        hy1 = hy1.max(y);
    }

    // Graduated shadow outside the 3D silhouette leaves the glass and center hole clear.
    cr.set_line_width(2.8);
    cr.set_line_join(LineJoin::Bevel);
    for (expand, weight) in [(1.4, 0.85), (4.0, 0.50), (6.6, 0.18)] {
        cr.new_path();
        for (idx, &(x, y)) in outer_hull.iter().enumerate() {
            let r = x.hypot(y);
            let s = if r > 1e-3 { (r + expand) / r } else { 1.0 };
            let px = x * s;
            let py = y * s + 1.0;
            if idx == 0 {
                cr.move_to(px, py);
            } else {
                cr.line_to(px, py);
            }
        }
        cr.close_path();
        color(cr, palette.shadow, 0.13 * weight);
        cr.stroke()?;
    }

    let light = Vec3(-0.42, -0.72, 0.80).normalize();
    let half_vec = Vec3(light.0, light.1, light.2 + 1.0).normalize();
    let front_is_pos = cam.2 >= 0.0;

    let shade_outer = |ca: f64, sa: f64| -> Rgb {
        let n = tf.rotate(Vec3(ca, sa, 0.0));
        let diff = n.dot(light).max(0.0);
        let spec = n.dot(half_vec).max(0.0).powf(12.0);
        let base = lerp_rgb(palette.ring_bottom, palette.ring_top, 0.20 + 0.80 * diff);
        let lit = lerp_rgb(base, palette.rim_top, 0.28 * diff + 0.48 * spec);
        lerp_rgb(lit, accent, (0.22 * diff + 0.45 * spec) * pose.depth)
    };
    let shade_inner = |ca: f64, sa: f64| -> Rgb {
        let n = tf.rotate(Vec3(-ca, -sa, 0.0));
        let diff = n.dot(light).max(0.0);
        let spec = n.dot(half_vec).max(0.0).powf(10.0);
        let base = lerp_rgb(palette.ring_mid, palette.ring_top, 0.12 + 0.72 * diff);
        let lit = lerp_rgb(base, palette.rim_bottom, 0.20 * diff + 0.34 * spec);
        lerp_rgb(lit, accent, (0.16 * diff + 0.32 * spec) * pose.depth)
    };

    if half_h > 0.05 && hx0.is_finite() {
        struct WallQuad {
            z_avg: f64,
            pts: [(f64, f64); 4],
            rgb: Rgb,
        }
        let mut quads = Vec::with_capacity(RING_SEGMENTS * 2);

        for (i, &(ca, sa)) in RING_MID_COS_SIN.iter().enumerate() {
            let j = (i + 1) % RING_SEGMENTS;

            // Outer cylindrical wall.
            if cam.0 * ca + cam.1 * sa - outer_r > -4.0 {
                let (p0, p1, p2, p3) = (outer_front[i], outer_front[j], outer_back[j], outer_back[i]);
                quads.push(WallQuad {
                    z_avg: 0.25 * (p0.2 + p1.2 + p2.2 + p3.2),
                    pts: [(p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1), (p3.0, p3.1)],
                    rgb: shade_outer(ca, sa),
                });
            }

            // Inner cylindrical wall (the 3D hole thickness).
            if -(cam.0 * ca + cam.1 * sa) + inner_r > -4.0 {
                let (p0, p1, p2, p3) = (inner_front[i], inner_front[j], inner_back[j], inner_back[i]);
                quads.push(WallQuad {
                    z_avg: 0.25 * (p0.2 + p1.2 + p2.2 + p3.2),
                    pts: [(p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1), (p3.0, p3.1)],
                    rgb: shade_inner(ca, sa),
                });
            }
        }

        quads.sort_by(|a, b| a.z_avg.total_cmp(&b.z_avg));

        let draw_quads = |target: &Context| -> Result<(), cairo::Error> {
            for q in &quads {
                // Overlap adjacent circumferential edges slightly to prevent AA seams
                // without stroking every quad or protruding beyond silhouettes.
                let dt = (q.pts[1].0 - q.pts[0].0, q.pts[1].1 - q.pts[0].1);
                let lt = dt.0.hypot(dt.1);
                let ft = if lt > 1e-3 { (0.45 / lt).min(0.15) } else { 0.0 };
                let db = (q.pts[2].0 - q.pts[3].0, q.pts[2].1 - q.pts[3].1);
                let lb = db.0.hypot(db.1);
                let fb = if lb > 1e-3 { (0.45 / lb).min(0.15) } else { 0.0 };

                target.new_path();
                target.move_to(q.pts[0].0 - dt.0 * ft, q.pts[0].1 - dt.1 * ft);
                target.line_to(q.pts[1].0 + dt.0 * ft, q.pts[1].1 + dt.1 * ft);
                target.line_to(q.pts[2].0 + db.0 * fb, q.pts[2].1 + db.0 * fb);
                target.line_to(q.pts[3].0 - db.0 * fb, q.pts[3].1 - db.0 * fb);
                target.close_path();
                target.set_source_rgb(q.rgb.0, q.rgb.1, q.rgb.2);
                target.fill()?;
            }
            Ok(())
        };

        let wall_alpha = material.opacity(0.80, 0.88);
        if wall_alpha < 1.0 {
            // Reuse a persistent scratch ImageSurface in exact 1:1 device pixels
            // instead of allocating and freeing an offscreen surface via `push_group()`
            // on every frame of the 3D spin.
            let (sx, sy) = surface_device_scale(cr);
            let mat = cr.matrix();
            let corners = [
                (hx0 - 4.0, hy0 - 4.0),
                (hx1 + 4.0, hy0 - 4.0),
                (hx0 - 4.0, hy1 + 4.0),
                (hx1 + 4.0, hy1 + 4.0),
            ];
            let (mut px0, mut py0, mut px1, mut py1) = (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            );
            for (ux, uy) in corners {
                let (lx, ly) = mat.transform_point(ux, uy);
                let dx = lx * sx;
                let dy = ly * sy;
                px0 = px0.min(dx);
                py0 = py0.min(dy);
                px1 = px1.max(dx);
                py1 = py1.max(dy);
            }
            let ix0 = px0.floor() as i32;
            let iy0 = py0.floor() as i32;
            let pw = (px1.ceil() as i32 - ix0).max(0);
            let ph = (py1.ceil() as i32 - iy0).max(0);
            if pw > 0 && ph > 0 {
                thread_local! {
                    static WALL_SCRATCH: RefCell<Option<ImageSurface>> = const { RefCell::new(None) };
                }
                let scratch = WALL_SCRATCH.with(|cell| -> Result<ImageSurface, cairo::Error> {
                    let mut slot = cell.borrow_mut();
                    let reuse = slot
                        .as_ref()
                        .is_some_and(|s| s.width() >= pw && s.height() >= ph);
                    if !reuse {
                        let alloc_w = pw.max(slot.as_ref().map_or(0, ImageSurface::width));
                        let alloc_h = ph.max(slot.as_ref().map_or(0, ImageSurface::height));
                        *slot = Some(ImageSurface::create(Format::ARgb32, alloc_w, alloc_h)?);
                    }
                    Ok(slot.as_ref().unwrap().clone())
                })?;
                {
                    let ctx = Context::new(&scratch)?;
                    configure_crisp_context(&ctx);
                    ctx.rectangle(0.0, 0.0, f64::from(pw), f64::from(ph));
                    ctx.clip();
                    ctx.set_operator(cairo::Operator::Source);
                    ctx.set_source_rgba(0.0, 0.0, 0.0, 0.0);
                    ctx.paint()?;
                    ctx.set_operator(cairo::Operator::Over);
                    ctx.translate(-f64::from(ix0), -f64::from(iy0));
                    ctx.scale(sx, sy);
                    ctx.transform(mat);
                    draw_quads(&ctx)?;
                }
                cr.save()?;
                cr.identity_matrix();
                cr.rectangle(
                    f64::from(ix0) / sx,
                    f64::from(iy0) / sy,
                    f64::from(pw) / sx,
                    f64::from(ph) / sy,
                );
                cr.clip();
                cr.scale(1.0 / sx, 1.0 / sy);
                cr.set_source_surface(&scratch, f64::from(ix0), f64::from(iy0))?;
                cr.source().set_filter(cairo::Filter::Nearest);
                cr.paint_with_alpha(wall_alpha)?;
                cr.restore()?;
            }
        } else {
            draw_quads(cr)?;
        }
    }

    // Near flat glass face (only visible when camera is strictly outside the thickness slab).
    if cam.2.abs() > half_h {
        let face_outer: Vec<(f64, f64)> = if front_is_pos {
            outer_front.iter().map(|&(x, y, _)| (x, y)).collect()
        } else {
            outer_back.iter().map(|&(x, y, _)| (x, y)).collect()
        };
        let face_inner: Vec<(f64, f64)> = if front_is_pos {
            inner_front.iter().map(|&(x, y, _)| (x, y)).collect()
        } else {
            inner_back.iter().map(|&(x, y, _)| (x, y)).collect()
        };

        let trace_face = |cr: &Context| {
            cr.new_path();
            trace_polygon(cr, &face_outer);
            cr.new_sub_path();
            trace_polygon(cr, &face_inner);
        };

        // Upright tangent basis in the visible face plane so lighting and settling
        // sectors stay screen-aligned regardless of arbitrary 3D tumble or roll.
        let face_n = tf.rotate(Vec3(0.0, 0.0, if front_is_pos { 1.0 } else { -1.0 }));
        let face_u = Vec3(
            1.0 - face_n.0 * face_n.0,
            -face_n.0 * face_n.1,
            -face_n.0 * face_n.2,
        )
        .normalize();
        let face_v = face_n.cross(face_u);
        let face_center = face_n.scale(half_h);
        let project_face = |fx: f64, fy: f64| {
            Transform3D::project_world(face_center.add(face_u.scale(fx)).add(face_v.scale(fy)))
        };

        cr.save()?;
        cr.set_fill_rule(FillRule::EvenOdd);
        trace_face(cr);
        color(cr, palette.ring_fill(), material.ring_opacity(0.96));
        cr.fill()?;

        // Keep fading or emerging sectors aligned with the ring during brief entry/settle.
        let face_facing = (cam.2.abs() / PERSPECTIVE_D).clamp(0.0, 1.0);
        if face_facing > 0.35 && view.motion.sectors().next().is_some() {
            let o = project_face(0.0, 0.0);
            let px = project_face(100.0 * radius_scale, 0.0);
            let py = project_face(0.0, 100.0 * radius_scale);
            let ex = ((px.0 - o.0) / 100.0, (px.1 - o.1) / 100.0);
            let ey = ((py.0 - o.0) / 100.0, (py.1 - o.1) / 100.0);
            let det = ex.0 * ey.1 - ex.1 * ey.0;
            if det.abs() > 0.15 {
                let sector_alpha = ((face_facing - 0.35) / 0.65).clamp(0.0, 1.0);
                cr.save()?;
                trace_face(cr);
                cr.clip();
                cr.set_fill_rule(FillRule::Winding);
                cr.transform(Matrix::new(ex.0, ex.1, ey.0, ey.1, o.0, o.1));
                draw_sectors(cr, view, palette, sector_alpha, true)?;
                cr.restore()?;
            }
        }
        cr.restore()?;

        // Near face rims (matching 2D rim stroke and blending cleanly as depth -> 0).
        color(
            cr,
            palette.rim_stroke(),
            if view.high_contrast { 1.0 } else { 0.45 },
        );
        cr.set_line_width(if view.high_contrast { 1.8 } else { 1.0 });
        trace_face(cr);
        cr.stroke()?;

        if pose.depth > 0.01 {
            cr.new_path();
            trace_polygon(cr, &face_outer);
            cr.set_line_width(if view.high_contrast { 2.2 } else { 1.4 });
            color(cr, accent, 0.45 * pose.depth);
            cr.stroke()?;
        }
    }

    if material.uses_compositor_blur() {
        Ok(blur_region_3d(geom, scale, &outer_hull, &inner_front, &inner_back))
    } else {
        Ok(Region::create())
    }
}

fn ring_blur_region_cached(
    cx: f64,
    cy: f64,
    inner: f64,
    outer: f64,
    scale: f64,
) -> Result<Region, cairo::Error> {
    let key = [
        cx.to_bits(),
        cy.to_bits(),
        inner.to_bits(),
        outer.to_bits(),
        scale.to_bits(),
    ];
    thread_local! {
        static CACHE: RefCell<Option<([u64; 5], Region)>> = const { RefCell::new(None) };
    }
    CACHE.with(|cache| {
        let mut slot = cache.borrow_mut();
        if let Some((cached_key, region)) = slot.as_ref()
            && *cached_key == key
        {
            return Ok(region.copy());
        }
        let disk = |r| capsule_region(cx, cy, 2.0 * r * scale, 2.0 * r * scale);
        let ring = disk(outer);
        ring.subtract(&disk(inner))?;
        let out = ring.copy();
        *slot = Some((key, ring));
        Ok(out)
    })
}

fn draw_inner(cr: &Context, geom: &Geometry, view: &View<'_>) -> Result<Region, cairo::Error> {
    let scale = geom.scale;
    if scale <= 0.0 {
        return Ok(Region::create());
    }
    let _raster_guard = RasterScaleGuard::new(geom.scale);
    let palette = view.palette;
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(geom.center_x, geom.center_y);
    cr.scale(scale, scale);
    let material = Material::for_view(view);
    let blur = if let Some(pose) = view.motion.loading_pose() {
        draw_loading_ring_3d(cr, geom, scale, view, material, pose)?
    } else if let Some((inner, outer)) = ring_radii(view.motion) {
        ring_material_at(cr, inner, outer, material, palette)?;
        let blur = if material.uses_compositor_blur() {
            ring_blur_region_cached(geom.center_x, geom.center_y, inner, outer, scale)?
        } else {
            Region::create()
        };
        if view.motion.sectors().next().is_some() {
            cr.save()?;
            sector_at(cr, 0.0, TAU, inner, outer);
            cr.clip();
            let s = outer / OUTER;
            cr.scale(s, s);
            draw_sectors(cr, view, palette, 1.0, true)?;
            cr.restore()?;
        }
        draw_ring_rim_at(cr, inner, outer, view.high_contrast, palette)?;
        blur
    } else {
        draw_ring_material_cached(cr, material, palette)?;
        let blur = if material.uses_compositor_blur() {
            ring_blur_region_cached(geom.center_x, geom.center_y, INNER, OUTER, scale)?
        } else {
            Region::create()
        };
        draw_sectors(cr, view, palette, 1.0, true)?;
        draw_ring_rim_cached(cr, view.high_contrast, palette)?;
        blur
    };

    // The same Pango measurement, center and opening scale drive both the
    // painted capsule and the compositor mask. Shadows stay outside the mask.
    draw_captions(cr, geom.center_x, geom.center_y, scale, view, Some(&blur), 1.0)?;
    cr.restore()?;
    Ok(blur)
}

pub(crate) fn bubble_abs_rect(
    cx: f64,
    cy: f64,
    scale: f64,
    local_cy: f64,
    local_w: f64,
    local_h: f64,
) -> (f64, f64, f64, f64) {
    let w = local_w * scale;
    let h = local_h * scale;
    let x = cx - w * 0.5;
    let y = cy + local_cy * scale - h * 0.5;
    (x, y, w, h)
}

/// A progress bar in the shared silk style, at an x, middle y, width and height.
fn progress_bar(
    (x, center_y, width, height): (f64, f64, f64, f64),
    accent: Rgb,
    palette: &Palette,
    high_contrast: bool,
    opacity: f64,
) -> SilkBar {
    SilkBar {
        x,
        center_y,
        width,
        height,
        accent,
        accent_opacity: 0.94,
        track: palette.divider,
        track_opacity: if high_contrast { 0.34 } else { 0.16 },
        opacity,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_progress_capsule(
    cr: &Context,
    cx: f64,
    cy: f64,
    scale: f64,
    y: f64,
    width: f64,
    show_title: bool,
    with_shadow: bool,
    pb: ProgressBar<'_>,
    view: &View<'_>,
    material: Material,
    blur: Option<&Region>,
    alpha: f64,
) -> Result<(f64, f64, f64, f64), cairo::Error> {
    let palette = view.palette;
    let w = width;
    let h = if show_title {
        PROGRESS_BUBBLE_H
    } else {
        PROGRESS_CAPSULE_3D_H
    };
    let radius = 14.0;
    let left = -w * 0.5;
    let top = y - h * 0.5;

    if with_shadow {
        // Stepped outer drop shadow strictly outside the progress capsule.
        cr.save()?;
        cr.set_fill_rule(FillRule::EvenOdd);
        for (pad, s_alpha) in [(1.8, 0.065), (3.6, 0.038), (5.4, 0.018)] {
            cr.new_path();
            rounded_rect(
                cr,
                left - pad,
                top + 1.0 - pad,
                w + 2.0 * pad,
                h + 2.0 * pad,
                radius + pad,
            );
            rounded_rect(cr, left, top, w, h, radius);
            color(cr, palette.shadow, s_alpha * alpha);
            cr.fill()?;
        }
        cr.restore()?;
    }

    // Frosted shell (standalone capsule or nested recessed header pill).
    cr.new_path();
    rounded_rect(cr, left, top, w, h, radius);
    if with_shadow {
        color(
            cr,
            palette.capsule_fill(),
            material.ring_opacity(1.02) * alpha,
        );
        cr.fill_preserve()?;
        color(
            cr,
            palette.capsule_rim(),
            (if view.high_contrast { 1.0 } else { 0.44 }) * alpha,
        );
        cr.set_line_width(if view.high_contrast { 1.6 } else { 1.0 });
        cr.stroke()?;
    } else {
        color(
            cr,
            palette.recessed_fill(),
            material.control_opacity(0.46, 0.78) * alpha,
        );
        cr.fill_preserve()?;
        color(
            cr,
            palette.capsule_border,
            (if view.high_contrast { 0.90 } else { 0.34 }) * alpha,
        );
        cr.set_line_width(if view.high_contrast { 1.3 } else { 0.9 });
        cr.stroke()?;
    }

    let inner_left = left + 14.0;
    let inner_w = (w - 28.0).max(40.0);

    let bar_cy = if show_title {
        // Row 1: operation title (left) + percent (right).
        let title_y = top + 11.5;
        let pct_w = if pb.percent.is_empty() {
            0.0
        } else {
            f64::from(measure_text(pb.percent, 11.0, true).0) + 8.0
        };
        if !pb.title.is_empty() {
            let max_w = (inner_w - pct_w).max(40.0);
            let width_px = max_w.floor() as i32;
            let (nat_w, _) = measure_text(pb.title, 11.0, true);
            let (key_w, ellip) = if nat_w <= width_px {
                (0, EllipsizeMode::None)
            } else {
                (width_px, EllipsizeMode::End)
            };
            if let Some(cached) = cached_text_surface(
                cr,
                pb.title,
                11.0,
                true,
                key_w,
                0,
                ellip,
                Alignment::Left,
                palette.text_primary,
                Some((palette.text_shadow, 0.75)),
            )? {
                let ty = title_y - f64::from(cached.logical_h) * 0.5;
                paint_surface(
                    cr,
                    &cached.surface,
                    inner_left + cached.origin_x,
                    ty + cached.origin_y,
                    alpha,
                )?;
            }
        }
        if !pb.percent.is_empty()
            && let Some(cached) = cached_text_surface(
                cr,
                pb.percent,
                11.0,
                true,
                0,
                0,
                EllipsizeMode::None,
                Alignment::Left,
                palette.text_primary,
                Some((palette.text_shadow, 0.75)),
            )?
        {
            let tx = inner_left + inner_w - f64::from(cached.logical_w);
            let ty = title_y - f64::from(cached.logical_h) * 0.5;
            paint_surface(
                cr,
                &cached.surface,
                tx + cached.origin_x,
                ty + cached.origin_y,
                alpha,
            )?;
        }

        // Row 2: byte/item label (left).
        let label_y = top + 24.5;
        if !pb.label.is_empty() {
            let width_px = inner_w.floor() as i32;
            let (nat_w, _) = measure_text(pb.label, 10.5, false);
            let (key_w, ellip) = if nat_w <= width_px {
                (0, EllipsizeMode::None)
            } else {
                (width_px, EllipsizeMode::End)
            };
            if let Some(cached) = cached_text_surface(
                cr,
                pb.label,
                10.5,
                false,
                key_w,
                0,
                ellip,
                Alignment::Left,
                palette.text_capsule,
                Some((palette.text_shadow, 0.72)),
            )? {
                let ty = label_y - f64::from(cached.logical_h) * 0.5;
                paint_surface(
                    cr,
                    &cached.surface,
                    inner_left + cached.origin_x,
                    ty + cached.origin_y,
                    alpha,
                )?;
            }
        }
        top + 38.0
    } else {
        // 3D in-ring capsule: label + percent on top row, progress bar underneath.
        let text_y = top + 12.5;
        let pct_w = if pb.percent.is_empty() {
            0.0
        } else {
            f64::from(measure_text(pb.percent, 11.5, true).0) + 8.0
        };
        if !pb.label.is_empty() {
            let lbl_w = (inner_w - pct_w).max(40.0);
            let width_px = lbl_w.floor() as i32;
            let (nat_w, _) = measure_text(pb.label, 11.5, false);
            let (key_w, ellip) = if nat_w <= width_px {
                (0, EllipsizeMode::None)
            } else {
                (width_px, EllipsizeMode::End)
            };
            if let Some(cached) = cached_text_surface(
                cr,
                pb.label,
                11.5,
                false,
                key_w,
                0,
                ellip,
                Alignment::Left,
                palette.text_capsule,
                Some((palette.text_shadow, 0.72)),
            )? {
                let ty = text_y - f64::from(cached.logical_h) * 0.5;
                paint_surface(
                    cr,
                    &cached.surface,
                    inner_left + cached.origin_x,
                    ty + cached.origin_y,
                    alpha,
                )?;
            }
        }
        if !pb.percent.is_empty()
            && let Some(cached) = cached_text_surface(
                cr,
                pb.percent,
                11.5,
                true,
                0,
                0,
                EllipsizeMode::None,
                Alignment::Left,
                palette.text_primary,
                Some((palette.text_shadow, 0.75)),
            )?
        {
            let tx = inner_left + inner_w - f64::from(cached.logical_w);
            let ty = text_y - f64::from(cached.logical_h) * 0.5;
            paint_surface(
                cr,
                &cached.surface,
                tx + cached.origin_x,
                ty + cached.origin_y,
                alpha,
            )?;
        }
        top + 28.0
    };

    // The bubble has three rows, so its bar gets a little less room.
    let height = if show_title { 5.0 } else { 5.5 };
    progress_bar(
        (inner_left, bar_cy, inner_w, height),
        pb.accent,
        palette,
        view.high_contrast,
        alpha,
    )
    .draw(cr, &pb.silk)?;

    if with_shadow
        && material.uses_compositor_blur()
        && let Some(blur) = blur
    {
        blur.union(&rounded_rect_region(
            cx,
            cy + y * scale,
            w * scale,
            h * scale,
            radius * scale,
        ))?;
    }
    Ok(bubble_abs_rect(cx, cy, scale, y, w, h))
}

const DRIVE_ROW_OFFSET: f64 = 24.0;
const DRIVE_PILL_H: f64 = 26.0;
const DRIVE_PILL_GAP: f64 = 7.0;
const DRIVE_ROW_MAX_W: f64 = 352.0;
const DRIVE_PILL_MIN_W: f64 = 52.0;
const DRIVE_PILL_MAX_W: f64 = 200.0;
const DRIVE_MAX_VISIBLE: usize = 6;

fn drive_pill_layout(drives: &[DriveChip<'_>], outer: f64) -> Vec<(f64, f64, f64, f64)> {
    let visible = drives.len().min(DRIVE_MAX_VISIBLE);
    if visible == 0 {
        return Vec::new();
    }
    let mut widths: Vec<f64> = drives[..visible]
        .iter()
        .map(|chip| {
            let (tw, _) = measure_text(chip.label, 11.5, true);
            let chrome = if chip.mounted { 45.0 } else { 38.0 };
            (f64::from(tw) + chrome).clamp(DRIVE_PILL_MIN_W, DRIVE_PILL_MAX_W)
        })
        .collect();

    let total_gaps = DRIVE_PILL_GAP * (visible.saturating_sub(1)) as f64;
    let available = (DRIVE_ROW_MAX_W - total_gaps).max(24.0);
    let sum: f64 = widths.iter().sum();
    if sum > available {
        let floor = (available / visible as f64).min(DRIVE_PILL_MIN_W);
        let reducible: f64 = widths.iter().map(|&w| (w - floor).max(0.0)).sum();
        let excess = sum - available;
        if reducible > 1e-4 {
            let ratio = ((reducible - excess) / reducible).clamp(0.0, 1.0);
            for w in &mut widths {
                if *w > floor {
                    *w = floor + (*w - floor) * ratio;
                }
            }
        } else {
            let each = available / visible as f64;
            widths.fill(each);
        }
    }

    let total_w = widths.iter().sum::<f64>() + total_gaps;
    let y_top = outer + DRIVE_ROW_OFFSET - DRIVE_PILL_H * 0.5;
    let mut x = -total_w * 0.5;
    let mut rects = Vec::with_capacity(visible);
    for w in widths {
        rects.push((x, y_top, w, DRIVE_PILL_H));
        x += w + DRIVE_PILL_GAP;
    }
    rects
}

#[allow(clippy::too_many_arguments)]
fn draw_drive_pills(
    cr: &Context,
    cx: f64,
    cy: f64,
    scale: f64,
    outer: f64,
    drives: &[DriveChip<'_>],
    view: &View<'_>,
    material: Material,
    blur: Option<&Region>,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let palette = view.palette;
    let rects = drive_pill_layout(drives, outer);
    for (chip, (left, top, w, h)) in drives.iter().zip(rects) {
        let radius = h * 0.5;
        let pill_cx = left + w * 0.5;
        let pill_cy = top + h * 0.5;

        cr.save()?;
        if chip.pressed {
            cr.translate(pill_cx, pill_cy);
            cr.scale(0.97, 0.97);
            cr.translate(-pill_cx, -pill_cy);
        }

        // Soft stepped outer shadow strictly outside the pill surface.
        cr.save()?;
        cr.set_fill_rule(FillRule::EvenOdd);
        for (pad, s_alpha) in [(1.8, 0.065), (3.6, 0.038), (5.4, 0.018)] {
            cr.new_path();
            rounded_rect(
                cr,
                left - pad,
                top + 1.0 - pad,
                w + 2.0 * pad,
                h + 2.0 * pad,
                radius + pad,
            );
            rounded_rect(cr, left, top, w, h, radius);
            color(cr, palette.shadow, s_alpha * alpha);
            cr.fill()?;
        }
        cr.restore()?;

        // Frosted glass pill shell with hover/press accent wash.
        cr.new_path();
        rounded_rect(cr, left, top, w, h, radius);
        color(cr, palette.capsule_fill(), material.ring_opacity(1.02) * alpha);
        cr.fill_preserve()?;
        if chip.hovered || chip.pressed {
            let wash = if chip.pressed { 0.30 } else { 0.20 };
            color(cr, palette.accent_files, wash * alpha);
            cr.fill_preserve()?;
        }

        let (rim_rgb, rim_alpha, rim_w) = if chip.hovered || chip.pressed {
            (
                palette.accent_files,
                if view.high_contrast { 1.0 } else { 0.88 },
                if view.high_contrast { 1.7 } else { 1.2 },
            )
        } else if chip.mounted {
            (
                palette.capsule_rim(),
                if view.high_contrast { 1.0 } else { 0.52 },
                if view.high_contrast { 1.6 } else { 1.0 },
            )
        } else {
            (
                palette.capsule_rim(),
                if view.high_contrast { 0.90 } else { 0.34 },
                if view.high_contrast { 1.4 } else { 0.9 },
            )
        };
        color(cr, rim_rgb, rim_alpha * alpha);
        cr.set_line_width(rim_w);
        cr.stroke()?;

        // Drive icon (USB or hard drive) scaled cleanly from the 24x24 glyph grid.
        let icon_size = 14.0;
        let icon_cx = left + 16.5;
        let icon_rgb = if chip.hovered || chip.pressed {
            lerp_rgb(palette.accent_files, palette.text_primary, 0.25)
        } else if chip.mounted {
            palette.accent_files
        } else {
            lerp_rgb(palette.text_suggestion, palette.accent_files, 0.45)
        };
        let icon_alpha = if chip.hovered || chip.pressed || chip.mounted {
            0.96 * alpha
        } else {
            0.84 * alpha
        };
        cr.save()?;
        cr.translate(icon_cx - icon_size * 0.5, pill_cy - icon_size * 0.5);
        cr.scale(icon_size / 24.0, icon_size / 24.0);
        color(cr, icon_rgb, icon_alpha);
        glyph(cr, chip.icon)?;
        cr.restore()?;

        // Drive label.
        let text_left = left + 27.0;
        let right_reserve = if chip.mounted { 16.5 } else { 10.0 };
        let text_max_w = (w - 27.0 - right_reserve).max(10.0);
        let text_rgb = if chip.hovered || chip.pressed {
            palette.text_primary
        } else if chip.mounted {
            palette.text_capsule
        } else {
            lerp_rgb(palette.text_suggestion, palette.text_capsule, 0.72)
        };
        let width_px = text_max_w.floor().max(1.0) as i32;
        let (nat_w, _) = measure_text(chip.label, 11.5, true);
        let (key_w, ellip) = if nat_w <= width_px {
            (0, EllipsizeMode::None)
        } else {
            (width_px, EllipsizeMode::End)
        };
        if let Some(cached) = cached_text_surface(
            cr,
            chip.label,
            11.5,
            true,
            key_w,
            0,
            ellip,
            Alignment::Left,
            text_rgb,
            Some((palette.text_shadow, 0.78)),
        )? {
            let ty = pill_cy - f64::from(cached.logical_h) * 0.5;
            paint_surface(
                cr,
                &cached.surface,
                text_left + cached.origin_x,
                ty + cached.origin_y,
                alpha,
            )?;
        }

        // Subtle mounted status dot on the right edge.
        if chip.mounted {
            cr.new_path();
            cr.arc(left + w - 9.5, pill_cy, 2.3, 0.0, TAU);
            color(cr, palette.accent_files, 0.95 * alpha);
            cr.fill()?;
        }

        cr.restore()?;

        if material.uses_compositor_blur()
            && let Some(blur) = blur
        {
            blur.union(&capsule_region(
                cx + pill_cx * scale,
                cy + pill_cy * scale,
                w * scale,
                h * scale,
            ))?;
        }
    }
    Ok(())
}

fn draw_captions(
    cr: &Context,
    cx: f64,
    cy: f64,
    scale: f64,
    view: &View<'_>,
    blur: Option<&Region>,
    alpha: f64,
) -> Result<(), cairo::Error> {
    draw_captions_inner(cr, cx, cy, scale, view, blur, alpha, true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_captions_inner(
    cr: &Context,
    cx: f64,
    cy: f64,
    scale: f64,
    view: &View<'_>,
    blur: Option<&Region>,
    alpha: f64,
    draw_bubble: bool,
) -> Result<(), cairo::Error> {
    if alpha <= 0.004 {
        return Ok(());
    }
    let material = Material::for_view(view);
    let palette = view.palette;
    let outer = caption_outer_radius(view.motion);
    let draw_capsule_at =
        |text: &str,
         x_offset: f64,
         y: f64,
         max_w: f64,
         suggestion: Option<&str>|
         -> Result<(), cairo::Error> {
            cr.save()?;
            if x_offset.abs() > 1e-4 {
                cr.translate(x_offset, 0.0);
            }
            let (w, h) = capsule_cached(
                cr,
                text,
                y,
                max_w,
                suggestion,
                material,
                view.high_contrast,
                palette,
                alpha,
            )?;
            cr.restore()?;
            if material.uses_compositor_blur()
                && let Some(blur) = blur
            {
                blur.union(&capsule_region(
                    cx + x_offset * scale,
                    cy + y * scale,
                    w * scale,
                    h * scale,
                ))?;
            }
            Ok(())
        };

    let full_progress_view = view
        .progress
        .is_some_and(|pb| pb.full_view || view.motion.loading_pose().is_some());
    let has_bubble = view.progress.is_some() && !full_progress_view;
    let title_y = if has_bubble {
        -outer - 22.0 - PROGRESS_BUBBLE_BAND
    } else {
        -outer - 22.0
    };
    if !view.title.is_empty() {
        let title = match view.page {
            Some((current, total)) if total > 1 => {
                format!("{}   ·   {current} / {total}", view.title)
            }
            _ => view.title.to_owned(),
        };
        if let Some(badge) = view.staging_badge.filter(|_| !full_progress_view) {
            let (tw, _) = measure_text(&title, 12.0, true);
            let title_w = (f64::from(tw) + 28.0).clamp(26.0, 210.0);
            let (bw, _) = measure_text(badge.label, 11.0, true);
            let pill_w = (f64::from(bw) + 20.0).clamp(48.0, 130.0);
            let gap = 8.0;
            let total_w = title_w + gap + pill_w;
            let title_cx = -total_w * 0.5 + title_w * 0.5;
            let pill_cx = total_w * 0.5 - pill_w * 0.5;
            draw_capsule_at(&title, title_cx, title_y, 210.0, None)?;
            let (pw, ph) = draw_staging_pill(
                cr,
                pill_cx,
                title_y,
                badge,
                view.motion.mark_phase(),
                palette,
                material,
                view.high_contrast,
                alpha,
            )?;
            if material.uses_compositor_blur()
                && let Some(blur) = blur
            {
                blur.union(&capsule_region(
                    cx + pill_cx * scale,
                    cy + title_y * scale,
                    pw * scale,
                    ph * scale,
                ))?;
            }
        } else {
            draw_capsule_at(&title, 0.0, title_y, 280.0, None)?;
        }
    }

    if let Some(pb) = view.progress {
        if full_progress_view {
            draw_progress_capsule(
                cr,
                cx,
                cy,
                scale,
                outer + 24.0,
                PROGRESS_BUBBLE_W,
                false,
                true,
                pb,
                view,
                material,
                blur,
                alpha,
            )?;
            if !view.status.is_empty() {
                draw_capsule_at(view.status, 0.0, outer + 63.0, 320.0, None)?;
            }
            return Ok(());
        } else if draw_bubble {
            let bubble_y = -outer - 10.0 - PROGRESS_BUBBLE_H * 0.5;
            let rect = draw_progress_capsule(
                cr,
                cx,
                cy,
                scale,
                bubble_y,
                PROGRESS_BUBBLE_W,
                true,
                true,
                pb,
                view,
                material,
                blur,
                alpha,
            )?;
            if let Some(slot) = pb.bubble_rect {
                slot.set(Some(rect));
            }
        }
    }

    favorites::draw_beside_ring(cr, cx, cy, scale, view, material, blur, alpha)?;

    let show_drives = view.query.is_empty() && !view.drives.is_empty();
    if show_drives {
        draw_drive_pills(
            cr,
            cx,
            cy,
            scale,
            outer,
            view.drives,
            view,
            material,
            blur,
            alpha,
        )?;
    }

    if !view.query.is_empty() {
        draw_capsule_at(view.query, 0.0, outer + 25.0, 332.0, Some(view.suggestion))?;
    }
    if !view.status.is_empty() {
        let y = outer
            + if !view.query.is_empty() {
                60.0
            } else if show_drives {
                58.0
            } else {
                24.0
            };
        draw_capsule_at(view.status, 0.0, y, 344.0, None)?;
    }
    Ok(())
}

/// Draw and return this frame's compositor blur region in surface-local logical pixels.
pub fn draw(cr: &Context, geom: &Geometry, view: &View<'_>) -> Region {
    draw_inner(cr, geom, view).unwrap_or_else(|err| {
        eprintln!("ReCircles could not draw the ring: {err}");
        Region::create()
    })
}

/// Where the ring comes to rest, in surface pixels. An empty ring is smaller.
pub fn ring_target(geom: &Geometry, motion: &Motion) -> GlassTarget {
    let scale = geom.scale;
    let (inner, outer) = motion.resting_empty_ring().map_or((INNER, OUTER), empty_ring_radii);
    GlassTarget {
        rect: MorphRect {
            cx: geom.center_x,
            cy: geom.center_y,
            width: 2.0 * outer * scale,
            height: 2.0 * outer * scale,
            radius: outer * scale,
        },
        hole: inner * scale,
        ring: true,
        unit: scale,
    }
}

/// Draw one frame of the picker and return the region the compositor should blur.
///
/// `panel` draws the current panel in surface pixels when there are `bounds` for one, otherwise
/// the picker shows the ring. `damage` is the area the frame can touch.
pub fn draw_picker(
    cr: &Context,
    geom: &Geometry,
    view: &View<'_>,
    surface_width: i32,
    damage: Option<RectangleInt>,
    bounds: Option<explorer::Bounds>,
    panel: &dyn Fn(&Context, explorer::Bounds) -> Result<Region, cairo::Error>,
) -> Result<Region, cairo::Error> {
    let pose = view.motion.glass_pose().filter(|_| !view.motion.is_windowed());
    let paint = |cr: &Context| -> Result<Region, cairo::Error> {
        let Some(pose) = &pose else {
            return match bounds {
                Some(bounds) => panel(cr, bounds),
                None => Ok(draw(cr, geom, view)),
            };
        };
        let region = draw_glass(cr, pose, view, surface_width, |cr| {
            let Some(bounds) = bounds else {
                return draw_ring_in_glass(cr, geom, pose, view);
            };
            if pose.carries {
                let (to, from) = (pose.center(), bounds.center());
                cr.translate(to.0, to.1);
                cr.scale(pose.content_scale, pose.content_scale);
                cr.translate(-from.0, -from.1);
            }
            panel(cr, bounds.with_shell_handled())?;
            draw_items_beside_panel(cr, bounds, view)
        })?;
        draw_captions_beside_glass(cr, geom, pose, view, &region)?;
        if let Some(bounds) = bounds {
            let alpha = pose.content_alpha * explorer::smoothstep(0.2, 0.9, view.motion.layout().panel());
            explorer::draw_bubble_beside_glass(cr, bounds, view, &region, alpha)?;
        }
        Ok(region)
    };
    let wedge = view.motion.wedge().filter(|wedge| {
        wedge.lift > 0.0 && bounds.is_none() && pose.as_ref().is_none_or(|pose| pose.placed)
    });
    let (Some(wedge), Some(rect)) = (wedge, damage) else {
        return paint(cr);
    };
    // The gliding highlight is a lens over the finished ring, so the ring goes to a buffer that
    // the lens can read.
    let area = (rect.x().into(), rect.y().into(), rect.width().into(), rect.height().into());
    let mut region = None;
    lens::buffered(cr, area, |cr| {
        region = Some(paint(cr)?);
        draw_gliding_glass(cr, geom, view, &wedge)
    })?;
    Ok(region.unwrap_or_else(Region::create))
}

/// Draw the picker's glass while it moves, with `content` inside it, and return the region the
/// compositor should blur. `content` draws in surface pixels.
fn draw_glass(
    cr: &Context,
    pose: &GlassPose,
    view: &View<'_>,
    surface_width: i32,
    content: impl FnOnce(&Context) -> Result<(), cairo::Error>,
) -> Result<Region, cairo::Error> {
    let material = Material::for_view(view);
    let palette = view.palette;
    let gloss = if view.high_contrast { 0.0 } else { pose.gloss };
    let step = |panel: (f64, f64, f64), ring: (f64, f64, f64)| {
        (
            explorer::lerp(panel.0, ring.0, pose.ring),
            explorer::lerp(panel.1, ring.1, pose.ring),
            explorer::lerp(panel.2, ring.2, pose.ring),
        )
    };
    let glass = Glass {
        fill: palette.ring_fill(),
        fill_alpha: explorer::lerp(material.panel_opacity(), material.ring_opacity(0.96), pose.ring),
        rim: palette.rim_stroke(),
        rim_alpha: if view.high_contrast { 1.0 } else { 0.45 },
        rim_width: if view.high_contrast { 1.8 } else { 1.0 },
        // ReIsland draws its hairline just inside the outline, the picker on it.
        rim_offset: -0.5 * (1.0 - pose.gloss / SOFT_GLOSS),
        shadow: palette.shadow,
        shadow_steps: [
            step((1.4, 2.8, 0.1105), (1.4, 2.6, 0.10)),
            step((4.0, 2.8, 0.065), (3.8, 2.8, 0.055)),
            step((6.6, 2.8, 0.0234), (6.4, 2.8, 0.024)),
        ],
        lift: pose.lift,
        opacity: pose.opacity,
        gloss,
        bottom_fade: 0.0,
    };
    cr.save()?;
    cr.scale(pose.unit, pose.unit);
    lens::shell(cr, &pose.shape, &glass, |cr| {
        if pose.content_alpha <= 0.004 {
            return Ok(());
        }
        cr.scale(1.0 / pose.unit, 1.0 / pose.unit);
        configure_crisp_context(cr);
        let bounds = pose.damage_rect();
        with_scratch_group(
            cr,
            bounds.x().into(),
            bounds.y().into(),
            bounds.width().into(),
            bounds.height().into(),
            pose.content_alpha,
            content,
        )
    })?;
    cr.restore()?;

    let mut rects = Vec::new();
    if material.uses_compositor_blur() && pose.opacity > 0.02 {
        pose.shape.region_rows(pose.unit, surface_width, |rect| rects.push(rect));
    }
    Ok(Region::create_rectangles(&rects))
}

/// The ring's sectors inside moving glass. They ride along while the picker opens and closes.
fn draw_ring_in_glass(
    cr: &Context,
    geom: &Geometry,
    pose: &GlassPose,
    view: &View<'_>,
) -> Result<(), cairo::Error> {
    if geom.scale <= 0.0 {
        return Ok(());
    }
    let _raster_guard = RasterScaleGuard::new(geom.scale);
    let outer = ring_radii(view.motion).map_or(OUTER, |(_, outer)| outer);
    let half = pose.shape.width.min(pose.shape.height) * 0.5;
    let grown = (half / outer).min(1.06);
    // Closing glass leaves its content behind instead of squeezing it.
    let size = if pose.closing { explorer::lerp(grown, 1.0, 0.35) } else { grown };
    let (cx, cy) = pose.center();
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(cx, cy);
    let scale = geom.scale * size * outer / OUTER;
    cr.scale(scale, scale);
    draw_sectors(cr, view, view.palette, 1.0, true)?;
    cr.restore()
}

/// A prompt, slider or circle has no place for the ring's items, so they fade while it takes over
/// and come back when it leaves. A grid or list carries them along itself.
fn draw_items_beside_panel(
    cr: &Context,
    bounds: explorer::Bounds,
    view: &View<'_>,
) -> Result<(), cairo::Error> {
    let layout = view.motion.layout();
    let alpha = 1.0 - explorer::smoothstep(0.0, 0.4, layout.panel());
    if alpha <= 0.004 || layout.grid + layout.list > layout.input + layout.circle {
        return Ok(());
    }
    let _raster_guard = RasterScaleGuard::new(bounds.scale());
    let (cx, cy) = bounds.center();
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(cx, cy);
    cr.scale(bounds.scale(), bounds.scale());
    draw_sectors(cr, view, view.palette, alpha, false)?;
    cr.restore()
}

/// The ring's captions while the glass moves. They keep their place and fade.
fn draw_captions_beside_glass(
    cr: &Context,
    geom: &Geometry,
    pose: &GlassPose,
    view: &View<'_>,
    blur: &Region,
) -> Result<(), cairo::Error> {
    let panel = view.motion.layout().panel();
    let alpha = pose.caption_alpha * (1.0 - explorer::smoothstep(0.0, 0.2, panel));
    if alpha <= 0.004 || geom.scale <= 0.0 {
        return Ok(());
    }
    let _raster_guard = RasterScaleGuard::new(geom.scale);
    let scale = geom.scale * explorer::lerp(0.94, 1.0, alpha);
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(geom.center_x, geom.center_y);
    cr.scale(scale, scale);
    // A capsule that fades out gives up its blur first, so no blurred shape stays behind.
    let blur = (alpha > 0.5).then_some(blur);
    draw_captions(cr, geom.center_x, geom.center_y, scale, view, blur, alpha)?;
    cr.restore()
}

/// Corner radius of the gliding highlight.
fn wedge_corner(wedge: &WedgePose) -> f64 {
    15.0 * explorer::smoothstep(0.0, 0.8, wedge.lift)
}

/// Outline of a sector whose corners round off by `r`.
fn soft_sector(cr: &Context, start: f64, end: f64, r: f64) {
    if r < 0.05 {
        return sector(cr, start, end);
    }
    let at = |angle: f64, radius: f64| (radius * angle.cos(), radius * angle.sin());
    let (outer, inner) = (r / OUTER, r / INNER);
    let corner = |angle: f64, radius: f64, to: (f64, f64)| {
        const K: f64 = 0.62;
        let from = cr.current_point().unwrap_or((0.0, 0.0));
        let tip = at(angle, radius);
        let pull = |v: (f64, f64)| (v.0 + (tip.0 - v.0) * K, v.1 + (tip.1 - v.1) * K);
        let (a, b) = (pull(from), pull(to));
        cr.curve_to(a.0, a.1, b.0, b.1, to.0, to.1);
    };
    let line = |to: (f64, f64)| cr.line_to(to.0, to.1);
    cr.new_path();
    cr.arc(0.0, 0.0, OUTER, start + outer, end - outer);
    corner(end, OUTER, at(end, OUTER - r));
    line(at(end, INNER + r));
    corner(end, INNER, at(end - inner, INNER));
    cr.arc_negative(0.0, 0.0, INNER, end - inner, start + inner);
    corner(start, INNER, at(start, INNER + r));
    line(at(start, OUTER - r));
    corner(start, OUTER, at(start + outer, OUTER));
    cr.close_path();
}

/// The highlight on its way between sectors, drawn once where it is instead of per sector. It
/// lies under the icons and labels and takes its colour from the sectors it covers.
fn draw_gliding_highlight(
    cr: &Context,
    view: &View<'_>,
    wedge: &WedgePose,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let (mut tint, mut shown, mut covered) = ((0.0, 0.0, 0.0), 0.0, 0.0);
    for sector in view.motion.sectors() {
        let Some(face) = sector.slot.faces.last() else {
            continue;
        };
        let turn = TAU * (((wedge.start + wedge.end) - (sector.start + sector.end)) * 0.5 / TAU).round();
        let overlap = wedge.end.min(sector.end + turn) - wedge.start.max(sector.start + turn);
        if overlap <= 0.0 {
            continue;
        }
        let (accent, _) = view.item_accent_mixed(&face.item, 1.0, false);
        tint.0 += accent.0 * overlap;
        tint.1 += accent.1 * overlap;
        tint.2 += accent.2 * overlap;
        // A staged item has its own look instead of the highlight.
        shown += overlap * (1.0 - sector.slot.active_mark().map_or(0.0, |(_, mark)| mark));
        covered += overlap;
    }
    if covered <= 1e-6 {
        return Ok(());
    }
    let tint = (tint.0 / covered, tint.1 / covered, tint.2 / covered);
    let alpha = alpha * wedge.alpha * shown / covered;
    let (start, end) = (wedge.start, wedge.end);
    let r = wedge_corner(wedge);
    soft_sector(cr, start, end, r);
    color(cr, tint, if view.pressed.is_some() { 0.23 } else { 0.13 } * alpha);
    cr.fill()?;
    let inset = (0.026 + r / OUTER * 0.95).min((end - start) * 0.25);
    cr.arc(0.0, 0.0, OUTER - 2.6, start + inset, end - inset);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_width(if view.high_contrast { 3.5 } else { 2.6 });
    color(cr, tint, 0.98 * alpha);
    cr.stroke()?;
    cr.new_path();
    Ok(())
}

/// A light piece of glass over the gliding highlight. `cr` must already show the ring.
fn draw_gliding_glass(
    cr: &Context,
    geom: &Geometry,
    view: &View<'_>,
    wedge: &WedgePose,
) -> Result<(), cairo::Error> {
    if view.high_contrast || geom.scale <= 0.0 {
        return Ok(());
    }
    let radii = (INNER + 1.0, OUTER - 0.5);
    let (cx, cy) = (geom.center_x / geom.scale, geom.center_y / geom.scale);
    let middle = (wedge.start + wedge.end) * 0.5;
    let radius = (radii.0 + radii.1) * 0.5;
    let outline = Outline::RingSector {
        cx,
        cy,
        angles: (wedge.start, wedge.end),
        radii,
        corner: wedge_corner(wedge),
    };
    let look = Bead {
        tint: view.palette.accent_action,
        tint_alpha: 0.0,
        zoom: 1.05,
        gloss: SOFT_GLOSS,
        bevel: 19.0,
        lift: wedge.lift,
        opacity: wedge.alpha,
    };
    cr.save()?;
    cr.scale(geom.scale, geom.scale);
    let centre = (cx + radius * middle.cos(), cy + radius * middle.sin());
    lens::bead(cr, &outline, centre, look)?;
    cr.restore()
}

/// Draws the keyboard shortcuts Help Overlay centered on the ring.
pub fn draw_help_overlay(
    cr: &Context,
    geom: &Geometry,
    viewport: (f64, f64),
    view: &View<'_>,
    kb: &KeybindsConfig,
) -> Result<Region, cairo::Error> {
    let base_scale = geom.scale;
    let box_w = 468.0;
    let box_h = 592.0;
    let max_scale_x = ((viewport.0 - 24.0) / box_w).max(0.25);
    let max_scale_y = ((viewport.1 - 24.0) / box_h).max(0.25);
    let scale = base_scale.min(max_scale_x).min(max_scale_y);
    let half_w = box_w * 0.5 * scale + 12.0;
    let half_h = box_h * 0.5 * scale + 12.0;
    let hx = geom
        .center_x
        .clamp(half_w.min(viewport.0 * 0.5), (viewport.0 - half_w).max(viewport.0 * 0.5));
    let hy = geom
        .center_y
        .clamp(half_h.min(viewport.1 * 0.5), (viewport.1 - half_h).max(viewport.1 * 0.5));

    let p = view.palette;
    let material = Material::for_view(view);
    let x = -box_w * 0.5;
    let y = -box_h * 0.5;

    let _raster_guard = RasterScaleGuard::new(geom.scale);
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(hx, hy);
    cr.scale(scale, scale);

    // Outer drop shadow
    cr.save()?;
    cr.set_fill_rule(FillRule::EvenOdd);
    for (pad, alpha) in [(2.4, 0.11), (5.2, 0.065), (8.4, 0.03)] {
        cr.new_path();
        rounded_rect(
            cr,
            x - pad,
            y + 2.0 - pad,
            box_w + 2.0 * pad,
            box_h + 2.0 * pad,
            18.0 + pad,
        );
        rounded_rect(cr, x, y, box_w, box_h, 18.0);
        color(cr, p.shadow, alpha);
        cr.fill()?;
    }
    cr.restore()?;

    // Flat panel fill
    cr.new_path();
    rounded_rect(cr, x, y, box_w, box_h, 18.0);
    color(cr, p.ring_fill(), material.heavy_opacity(0.64));
    cr.fill_preserve()?;

    color(
        cr,
        p.rim_stroke(),
        if view.high_contrast { 1.0 } else { 0.45 },
    );
    cr.set_line_width(if view.high_contrast { 1.8 } else { 1.0 });
    cr.stroke()?;

    let fmt_list = |l: &crate::config::KeyList| -> String {
        if l.0.is_empty() {
            "Unbound".into()
        } else {
            l.0.join(", ")
        }
    };
    let next_prev = format!("{} / {}", fmt_list(&kb.next), fmt_list(&kb.previous));
    let act_sec = format!(
        "{} / {}",
        fmt_list(&kb.activate),
        fmt_list(&kb.secondary_activate)
    );
    let open_dir = fmt_list(&kb.open_current_folder);
    let comps = format!(
        "{} / {}",
        fmt_list(&kb.accept_completion),
        fmt_list(&kb.undo_completion)
    );
    let back_home = format!("{} / {}", fmt_list(&kb.back), fmt_list(&kb.home));
    let pages = format!(
        "{} / {}",
        fmt_list(&kb.page_next),
        fmt_list(&kb.page_previous)
    );
    let clear_q = fmt_list(&kb.clear_query);
    let help_k = fmt_list(&kb.help);
    let file_transfer = format!(
        "{} / {} / {}",
        fmt_list(&kb.file_copy),
        fmt_list(&kb.file_cut),
        fmt_list(&kb.file_paste)
    );
    let file_paths = format!(
        "{} / {}",
        fmt_list(&kb.file_copy_path),
        fmt_list(&kb.file_paste_path)
    );
    let file_select = format!(
        "{} / {} / {}",
        fmt_list(&kb.file_select),
        fmt_list(&kb.file_select_all),
        fmt_list(&kb.file_clear_selection)
    );
    let file_del = format!(
        "{} / {}",
        fmt_list(&kb.file_mark_delete),
        fmt_list(&kb.file_delete)
    );
    let file_archive_k = fmt_list(&kb.file_archive);
    let file_new_k = fmt_list(&kb.file_new);
    let rename_k = fmt_list(&kb.rename);
    let fav_k = fmt_list(&kb.favorite);
    let float_k = fmt_list(&kb.float_window);

    let title_lay = text_layout(cr, "ReCircles Shortcuts", 15.0, true);
    title_lay.set_ellipsize(EllipsizeMode::End);
    title_lay.set_width(((box_w - 44.0) * f64::from(SCALE)) as i32);
    cr.move_to(x + 22.0, y + 17.0);
    color(cr, p.text_primary, 1.0);
    pangocairo::functions::show_layout(cr, &title_lay);

    // Header divider
    let div_y = y + 48.0;
    cr.new_path();
    cr.move_to(x + 20.0, div_y);
    cr.line_to(x + box_w - 20.0, div_y);
    color(cr, p.divider, if view.high_contrast { 0.45 } else { 0.16 });
    cr.set_line_width(1.0);
    cr.stroke()?;

    let rows: [(&str, &str); 19] = [
        ("Next / Previous", &next_prev),
        ("Activate / Secondary", &act_sec),
        ("Open Current Folder", &open_dir),
        ("Complete / Parent Dir", &comps),
        ("Step Back / Home", &back_home),
        ("Next / Prev Page", &pages),
        ("Copy / Move / Paste", &file_transfer),
        ("Copy Folder Path / Paste", &file_paths),
        ("Toggle / Select All / Clear", &file_select),
        ("Mark / Delete", &file_del),
        ("Archive Files", &file_archive_k),
        ("New Folder / File", &file_new_k),
        ("Rename File / App", &rename_k),
        ("Favorite File / App", &fav_k),
        ("Open Favorite", if kb.number_shortcuts { "Alt+Shift+1–8" } else { "Unbound" }),
        ("Float Window", &float_k),
        ("Clear Search", &clear_q),
        ("Delete Word", "Ctrl+BackSpace"),
        ("Toggle Help", &help_k),
    ];

    for (idx, (label, binding)) in rows.iter().enumerate() {
        let ry = y + 59.0 + idx as f64 * 27.0;
        let lbl = text_layout(cr, label, 12.5, false);
        lbl.set_ellipsize(EllipsizeMode::End);
        lbl.set_width((176.0 * f64::from(SCALE)) as i32);
        cr.move_to(x + 22.0, ry);
        color(cr, p.text_suggestion, 0.94);
        pangocairo::functions::show_layout(cr, &lbl);

        let val = text_layout(cr, binding, 12.0, true);
        val.set_ellipsize(EllipsizeMode::End);
        val.set_alignment(Alignment::Right);
        val.set_width((236.0 * f64::from(SCALE)) as i32);
        cr.move_to(x + box_w - 22.0 - 236.0, ry);
        color(cr, p.text_primary, 0.98);
        pangocairo::functions::show_layout(cr, &val);
    }

    // Footer divider
    let foot_div_y = y + box_h - 38.0;
    cr.new_path();
    cr.move_to(x + 20.0, foot_div_y);
    cr.line_to(x + box_w - 20.0, foot_div_y);
    color(cr, p.divider, if view.high_contrast { 0.35 } else { 0.12 });
    cr.set_line_width(1.0);
    cr.stroke()?;

    let hint_lay = text_layout(cr, "Press Esc or click anywhere to dismiss", 11.5, false);
    hint_lay.set_ellipsize(EllipsizeMode::End);
    hint_lay.set_alignment(Alignment::Center);
    hint_lay.set_width(((box_w - 40.0) * f64::from(SCALE)) as i32);
    cr.move_to(x + 20.0, y + box_h - 26.0);
    color(cr, p.text_suggestion, 0.82);
    pangocairo::functions::show_layout(cr, &hint_lay);

    cr.restore()?;

    let region = if material.uses_compositor_blur() {
        rounded_rect_region(hx, hy, box_w * scale, box_h * scale, 18.0 * scale)
    } else {
        Region::create()
    };
    Ok(region)
}

/// Renders the themed 3D tumbling ring or 2D pulsing ring inline inside the
/// floating window's glass body while a provider is loading.
pub(super) fn draw_loading_spinner_inline(
    cr: &Context,
    view: &View<'_>,
    center_y: f64,
    spinner_scale: f64,
) -> Result<bool, cairo::Error> {
    let p = view.palette;
    let inline_material = Material {
        compositor_blur: false,
        ..Material::for_view(view)
    };
    if let Some(pose) = view.motion.loading_pose() {
        let dummy = Geometry {
            width: 0.0,
            has_bubble: false,
            center_x: 0.0,
            center_y: 0.0,
            scale: 1.0,
        };
        cr.save()?;
        cr.translate(0.0, center_y);
        cr.scale(spinner_scale, spinner_scale);
        let _ = draw_loading_ring_3d(cr, &dummy, 1.0, view, inline_material, pose)?;
        cr.restore()?;
        return Ok(true);
    }
    if let Some((inner, outer)) = ring_radii(view.motion)
        && view.motion.empty_ring().is_some_and(|e| e.pulse > 0.005)
    {
        cr.save()?;
        cr.translate(0.0, center_y);
        cr.scale(spinner_scale * 1.15, spinner_scale * 1.15);
        ring_material_at(cr, inner, outer, inline_material, p)?;
        draw_ring_rim_at(cr, inner, outer, view.high_contrast, p)?;
        cr.restore()?;
        return Ok(true);
    }
    Ok(false)
}

/// Renders a themed HiDPI drag preview pill for Wayland/GTK file drag-and-drop.
pub fn render_file_drag_icon(
    palette: &Palette,
    icon: Icon,
    label: &str,
    count: usize,
    high_contrast: bool,
    scale_factor: i32,
) -> Option<ImageSurface> {
    let scale = f64::from(scale_factor.max(1));
    let count_badge = (count > 1).then(|| format!("{count}"));
    let badge_w = count_badge
        .as_deref()
        .map_or(0.0, |b| (f64::from(measure_text(b, 11.0, true).0) + 16.0).max(24.0));
    let (label_nat_w, _) = measure_text(label, 12.5, true);
    let right_pad = if badge_w > 0.0 { 10.0 + badge_w + 12.0 } else { 14.0 };
    let pill_w = (50.0 + f64::from(label_nat_w).min(176.0) + right_pad).clamp(112.0, 260.0);
    let pill_h = 44.0;
    let pad = 8.0;
    let total_w = pill_w + pad * 2.0;
    let total_h = pill_h + pad * 2.0;

    let surf = ImageSurface::create(
        Format::ARgb32,
        (total_w * scale).ceil() as i32,
        (total_h * scale).ceil() as i32,
    )
    .ok()?;
    surf.set_device_scale(scale, scale);
    // Anchor the cursor cleanly near the top-left icon so the dragged item stays visible.
    surf.set_device_offset(-(pad + 22.0), -(pad + pill_h * 0.5));

    let cr = Context::new(&surf).ok()?;
    configure_crisp_context(&cr);
    cr.translate(pad, pad);

    // Subtle elevation shadow
    cr.set_line_width(2.4);
    for (expand, alpha) in [(1.4, 0.16), (3.6, 0.08)] {
        cr.new_path();
        rounded_rect(
            &cr,
            -expand,
            -expand + 1.0,
            pill_w + expand * 2.0,
            pill_h + expand * 2.0,
            13.0 + expand,
        );
        color(&cr, palette.shadow, alpha);
        cr.stroke().ok()?;
    }

    // Themed glass pill background
    cr.new_path();
    rounded_rect(&cr, 0.0, 0.0, pill_w, pill_h, 13.0);
    color(&cr, palette.ring_fill(), if high_contrast { 0.98 } else { 0.92 });
    cr.fill_preserve().ok()?;
    color(
        &cr,
        palette.accent_files,
        if high_contrast { 0.98 } else { 0.65 },
    );
    cr.set_line_width(if high_contrast { 1.6 } else { 1.1 });
    cr.stroke().ok()?;

    // File/folder icon plate
    let item = Item {
        label: label.to_owned(),
        icon,
        pixbuf: None,
        monochrome_icon: false,
        accent: None,
        active: false,
        mark: None,
    };
    cr.save().ok()?;
    cr.translate(24.0, pill_h * 0.5);
    draw_icon_plate_tinted(&cr, &item, palette.accent_files, 0.0, 28.0, 16.0, palette, 1.0).ok()?;
    cr.restore().ok()?;

    // Filename label
    let text_x = 46.0;
    let text_w = (pill_w - text_x - right_pad + 4.0).max(24.0);
    let lay = text_layout(&cr, label, 12.5, true);
    lay.set_ellipsize(EllipsizeMode::End);
    lay.set_width((text_w * f64::from(SCALE)) as i32);
    let (_, th) = lay.pixel_size();
    cr.move_to(text_x, (pill_h - f64::from(th)) * 0.5);
    color(&cr, palette.text_primary, 0.98);
    pangocairo::functions::show_layout(&cr, &lay);

    // Multi-file count badge
    if let Some(badge) = count_badge {
        let bx = pill_w - 10.0 - badge_w;
        let by = (pill_h - 22.0) * 0.5;
        cr.new_path();
        rounded_rect(&cr, bx, by, badge_w, 22.0, 11.0);
        color(&cr, palette.accent_files, 0.28);
        cr.fill_preserve().ok()?;
        color(&cr, palette.accent_files, 0.85);
        cr.set_line_width(1.0);
        cr.stroke().ok()?;

        let blay = text_layout(&cr, &badge, 11.0, true);
        let (bw, bh) = blay.pixel_size();
        cr.move_to(
            bx + (badge_w - f64::from(bw)) * 0.5,
            by + (22.0 - f64::from(bh)) * 0.5,
        );
        color(&cr, palette.text_primary, 0.98);
        pangocairo::functions::show_layout(&cr, &blay);
    }

    Some(surf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translucent_caption_tracks_ring_color_with_the_same_capsule_tint() {
        let render = |ring_color| {
            let palette = Palette {
                ring_top: ring_color,
                ring_mid: ring_color,
                ring_bottom: ring_color,
                ..Palette::default()
            };
            let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 80, 40).unwrap();
            {
                let cr = Context::new(&image).unwrap();
                cr.translate(40.0, 20.0);
                capsule(
                    &cr,
                    "",
                    0.0,
                    80.0,
                    None,
                    Material::translucent(),
                    false,
                    &palette,
                )
                .unwrap();
            }
            let offset = 20 * image.stride() as usize + 40 * 4;
            let pixels = image.data().unwrap();
            u32::from_ne_bytes(pixels[offset..offset + 4].try_into().unwrap()).to_be_bytes()
        };
        let [warm_alpha, warm_red, _, warm_blue] = render((1.0, 0.0, 0.0));
        let [cool_alpha, cool_red, _, cool_blue] = render((0.0, 0.0, 1.0));
        assert!(warm_red > cool_red && cool_blue > warm_blue);
        assert!((1..255).contains(&warm_alpha));
        assert_eq!(warm_alpha, cool_alpha);
    }

    #[test]
    fn blur_mask_tracks_the_scaled_glass_and_excludes_the_clear_spaces() {
        let g = Geometry::new(381.0, 384.0, 380.0, 0.0);
        let motion = Motion::default();
        {
            let scale = g.scale;
            let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 381, 384).unwrap();
            let palette = Palette::default();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 0,
                pressed: None,
                title: "Files",
                query: "~/",
                suggestion: "Projects/",
                status: "Type a folder path",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 60,
                blur: true,
                blur_available: true,
                loading_accent: None,
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            let region = draw_inner(&Context::new(&image).unwrap(), &g, &view).unwrap();
            let stride = image.stride() as usize;
            let pixels = image.data().unwrap();
            for (dx, dy, glass) in [
                (0.0, 0.0, false),
                (INNER - 3.0, 0.0, false),
                (INNER + 3.0, 0.0, true),
                (OUTER - 3.0, 0.0, true),
                (OUTER + 10.0, 0.0, false),
                (0.0, -OUTER - 22.0, true),
                (0.0, -OUTER - 5.0, false),
                (0.0, OUTER + 25.0, true),
                (0.0, OUTER + 44.0, false),
                (0.0, OUTER + 60.0, true),
                (110.0, OUTER + 60.0, false),
            ] {
                let x = (g.center_x + dx * scale) as i32;
                let y = (g.center_y + dy * scale) as i32;
                assert_eq!(
                    region.contains_point(x, y),
                    glass,
                    "{dx},{dy} at scale {scale}"
                );
                let offset = y as usize * stride + x as usize * 4;
                let argb = u32::from_ne_bytes(pixels[offset..offset + 4].try_into().unwrap());
                assert_eq!(argb >> 24 > 100, glass, "{dx},{dy} at scale {scale}");
                if dx == INNER + 3.0 {
                    assert!((130..=170).contains(&(argb >> 24)), "glass alpha {argb:#x}");
                }
            }
            drop(pixels);
            let cr = Context::new(&image).unwrap();
            assert!(
                draw_inner(
                    &cr,
                    &g,
                    &View {
                        high_contrast: true,
                        ..view
                    }
                )
                .unwrap()
                .is_empty()
            );
            assert!(
                draw_inner(
                    &cr,
                    &g,
                    &View {
                        translucency: 60,
                blur: true,
                blur_available: false,
                        ..view
                    }
                )
                .unwrap()
                .is_empty()
            );
        }
    }

    #[test]
    fn empty_modes_keep_the_title_above_the_ring() {
        let g = Geometry::new(500.0, 500.0, 250.0, 240.0);
        for title in ["Files", "Applications", "Alt-Tab"] {
            let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 500, 500).unwrap();
            {
                let cr = Context::new(&image).unwrap();
                let palette = Palette::default();
                let view = View {
                    motion: &Motion::default(),
                    palette: &palette,
                    count: 0,
                    pressed: None,
                    title,
                    query: "",
                    suggestion: "",
                    status: "Loading…",
                    page: None,
                    high_contrast: false,
                    solid: true,
                    translucency: 60,
                blur: true,
                blur_available: false,
                    loading_accent: None,
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: None,
                    drives: &[],
                    favorites: Default::default(),
                };
                draw_inner(&cr, &g, &view).unwrap();
            }
            let offset = 46 * image.stride() as usize + 250 * 4;
            let pixels = image.data().unwrap();
            let pixel = u32::from_ne_bytes(pixels[offset..offset + 4].try_into().unwrap());
            assert_eq!(pixel >> 24, 255, "{title}");
        }
    }

    #[test]
    fn active_result_preserves_the_transparent_hole_and_draws_its_app_icon() {
        let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 500, 500).unwrap();
        let g = Geometry::new(500.0, 500.0, 250.0, 240.0);
        {
            let cr = Context::new(&image).unwrap();
            let icon = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 16).unwrap();
            icon.fill(0xe52d49ff);
            let mut motion = Motion::default();
            motion.update(
                vec![Item {
                    label: "Editor".into(),
                    icon: Icon::App,
                    pixbuf: Some(icon),
                    monochrome_icon: false,
                    accent: None,
                    active: false,
                    mark: None,
                }],
                Some(0),
                false,
            );
            let palette = Palette::default();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 1,
                pressed: Some(0),
                title: "Files",
                query: "~/",
                suggestion: "Documents/",
                status: "",
                page: None,
                high_contrast: true,
                solid: true,
                translucency: 60,
                blur: true,
                blur_available: false,
                loading_accent: None,
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            draw_inner(&cr, &g, &view).unwrap();
        }
        let stride = image.stride() as usize;
        let pixels = image.data().unwrap();
        let pixel = |x: usize, y: usize| {
            let offset = y * stride + x * 4;
            u32::from_ne_bytes(pixels[offset..offset + 4].try_into().unwrap())
        };
        assert_eq!(pixel(250, 240), 0);
        assert_eq!(pixel(320, 240), 0);
        assert_eq!(pixel(370, 240) >> 24, 255);
        assert_eq!(pixel(250, 108), 0xffe52d49);
        assert_ne!(pixel(250, 96), 0xffe52d49);
    }

    #[test]
    fn every_visible_sector_agrees_with_its_hit_area() {
        for count in 1..=8 {
            let g = Geometry::new(800.0, 600.0, 450.0, 300.0);
            let mut layout = Motion::default();
            layout.update(
                (0..count)
                    .map(|i| Item {
                        label: i.to_string(),
                        icon: Icon::Folder,
                        pixbuf: None,
                        monochrome_icon: false,
                        accent: None,
                        active: false,
                        mark: None,
                    })
                    .collect(),
                None,
                false,
            );
            assert_eq!(g.angle(450.0, 300.0), None);
            for i in 0..count {
                let a = -FRAC_PI_2 + TAU * i as f64 / count as f64;
                let x = g.center_x + ITEM_RADIUS * a.cos() * g.scale;
                let y = g.center_y + ITEM_RADIUS * a.sin() * g.scale;
                assert_eq!(g.angle(x, y).and_then(|a| layout.hit(a)), Some(i));
            }
            assert_eq!(g.angle(450.0 + OUTER + 1.0, 300.0), None);
        }
    }

    #[test]
    fn single_item_highlight_closes_the_bottom_seam() {
        let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 500, 500).unwrap();
        let g = Geometry::new(500.0, 500.0, 250.0, 240.0);
        {
            let cr = Context::new(&image).unwrap();
            let mut motion = Motion::default();
            motion.update(
                vec![Item {
                    label: "Only".into(),
                    icon: Icon::App,
                    pixbuf: None,
                    monochrome_icon: false,
                    accent: None,
                    active: false,
                    mark: None,
                }],
                Some(0),
                false,
            );
            let palette = Palette::default();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 1,
                pressed: None,
                title: "Applications",
                query: "",
                suggestion: "",
                status: "",
                page: None,
                high_contrast: false,
                solid: true,
                translucency: 60,
                blur: true,
                blur_available: false,
                loading_accent: None,
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            draw_inner(&cr, &g, &view).unwrap();
        }
        let stride = image.stride() as usize;
        let pixels = image.data().unwrap();
        let red = |x: usize, y: usize| {
            let offset = y * stride + x * 4;
            (u32::from_ne_bytes(pixels[offset..offset + 4].try_into().unwrap()) >> 16) & 0xff
        };
        let r = (OUTER - 2.6).round() as usize;
        assert!(red(250, 240 + r) > 220, "bottom highlight missing");
        assert!(red(250, 240 - r) > 220, "top highlight missing");
    }

    #[test]
    fn renders_wifi_and_bluetooth_glyphs_and_active_badges() {
        let icons = [
            Icon::Wifi,
            Icon::Bluetooth,
            Icon::WifiNetwork,
            Icon::WifiConnected,
            Icon::WifiLocked,
            Icon::WifiOff,
            Icon::BluetoothDevice,
            Icon::BluetoothConnected,
            Icon::BluetoothOff,
            Icon::Notifications,
            Icon::Notification,
            Icon::NotificationCritical,
            Icon::Scan,
            Icon::Settings,
            Icon::ToggleOn,
            Icon::ToggleOff,
            Icon::Add,
            Icon::Disconnect,
            Icon::Forget,
            Icon::Palette,
            Icon::Keyboard,
            Icon::Appearance,
            Icon::MoveUp,
            Icon::MoveDown,
            Icon::Reset,
            Icon::ColorSwatch(0xff, 0x9e, 0x47),
        ];
        let g = Geometry::new(500.0, 500.0, 250.0, 240.0);
        let palette = Palette::default();
        for chunk in icons.chunks(8) {
            let items: Vec<_> = chunk
                .iter()
                .enumerate()
                .map(|(i, &icon)| Item {
                    label: format!("Item {i}"),
                    icon,
                    pixbuf: None,
                    monochrome_icon: false,
                    accent: None,
                    active: i % 2 == 0,
                    mark: None,
                })
                .collect();
            let mut motion = Motion::default();
            motion.update(items, Some(0), false);
            let image = cairo::ImageSurface::create(cairo::Format::ARgb32, 500, 500).unwrap();
            let cr = Context::new(&image).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: chunk.len(),
                pressed: None,
                title: "Wi-Fi",
                query: "",
                suggestion: "",
                status: "Connected",
                page: None,
                high_contrast: false,
                solid: true,
                translucency: 60,
                blur: true,
                blur_available: false,
                loading_accent: None,
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            draw_inner(&cr, &g, &view).unwrap();
        }
    }

    #[test]
    fn overlays_fit_at_corners_and_on_small_outputs() {
        for (w, h) in [(290.0, 240.0), (1920.0, 1080.0)] {
            for (x, y) in [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)] {
                let g = Geometry::new(w, h, x, y);
                assert!(g.center_x - SIDE * g.scale >= -1e-6);
                assert!(g.center_y - TOP * g.scale >= -1e-6);
                assert!(g.center_x + SIDE * g.scale <= w + 1e-6);
                assert!(g.center_y + BOTTOM * g.scale <= h + 1e-6);
                assert_eq!(g.angle(g.center_x, g.center_y), None);
            }
        }
    }

    #[test]
    fn loading_ring_renders_3d_rotation_and_tracks_blur_mask() {
        let g = Geometry::new(500.0, 500.0, 250.0, 240.0);
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.set_loading(true, true);

        let mut saw_narrower_edge = false;
        let mut saw_clear_hole = false;
        for step in 0..90 {
            motion.advance(1.0 / 30.0);
            let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 500, 500).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 0,
                pressed: None,
                title: "Bluetooth",
                query: "",
                suggestion: "",
                status: "",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 60,
                blur: true,
                blur_available: true,
                loading_accent: Some(palette.accent_bluetooth),
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            let region = draw_inner(&Context::new(&image).unwrap(), &g, &view).unwrap();
            assert!(!region.is_empty(), "step {step} should produce blur region");

            // Check the top title capsule is drawn and the bottom status area stays empty.
            let stride = image.stride() as usize;
            let pixels = image.data().unwrap();
            let alpha_at = |x: usize, y: usize| {
                let offset = y * stride + x * 4;
                u32::from_ne_bytes(pixels[offset..offset + 4].try_into().unwrap()) >> 24
            };
            assert!(alpha_at(250, 46) > 100, "title capsule missing at step {step}");
            assert_eq!(alpha_at(250, 436), 0, "status capsule should be absent at step {step}");

            if !region.contains_point(250, 240) && alpha_at(250, 240) == 0 {
                saw_clear_hole = true;
            }
            // When tumbling through edge-on in any direction, a cardinal flank clears out.
            if [(250 + 130, 240), (250 - 130, 240), (250, 240 + 130), (250, 240 - 130)]
                .into_iter()
                .any(|(x, y)| !region.contains_point(x, y))
            {
                saw_narrower_edge = true;
            }
            drop(pixels);

            let cr = Context::new(&image).unwrap();
            assert!(
                draw_inner(
                    &cr,
                    &g,
                    &View {
                        solid: true,
                        ..view
                    }
                )
                .unwrap()
                .is_empty()
            );
        }
        assert!(saw_clear_hole, "3D ring should show its transparent center hole");
        assert!(saw_narrower_edge, "3D ring should foreshorten horizontally while spinning");
    }

    #[test]
    fn main_menu_titles_fit_inside_their_sectors_without_clipping() {
        let image = cairo::ImageSurface::create(cairo::Format::ARgb32, 500, 500).unwrap();
        let cr = Context::new(&image).unwrap();
        let sets: &[&[&str]] = &[
            &["Files", "Applications", "Alt-Tab"],
            &["Files", "Applications", "Alt-Tab", "Wi-Fi", "Bluetooth"],
            &[
                "Files",
                "Applications",
                "Alt-Tab",
                "Wi-Fi",
                "Bluetooth",
                "Notifications",
                "Clipboard",
                "Settings",
            ],
            &[
                "Files",
                "Applications",
                "Alt-Tab",
                "Wi-Fi",
                "Bluetooth",
                "Screenshots",
                "Power Menu",
                "Audio Mixer",
            ],
        ];
        for labels in sets {
            let count = labels.len();
            let seam = -FRAC_PI_2 - PI / count as f64;
            let span = TAU / count as f64;
            let style = item_style(true, count);
            for (i, &label) in labels.iter().enumerate() {
                let start = seam + i as f64 * span;
                let end = start + span;
                let angle = (start + end) * 0.5;
                let origin_x = style.horizontal_radius * angle.cos();
                let origin_y = ITEM_RADIUS * angle.sin();
                for zoom in [1.0, MAX_HOVER_ZOOM] {
                    let (layout, label_x, width) = fit_item_label(
                        &cr,
                        label,
                        (start, end),
                        (origin_x, origin_y),
                        style,
                        zoom,
                    );
                    let (text_w, text_h) = layout.pixel_size();
                    assert!(
                        f64::from(text_w) <= width + 0.5,
                        "count={count} item {label:?} ({text_w}px) exceeded width {width:.1}px"
                    );
                    let half_w = f64::from(text_w) * 0.5 * zoom;
                    let cx = origin_x + label_x * zoom;
                    let cy = origin_y + style.label_y * zoom;
                    let half_h = f64::from(text_h) * 0.5 * zoom;
                    for (px, py) in [
                        (cx - half_w, cy - half_h),
                        (cx + half_w, cy - half_h),
                        (cx - half_w, cy + half_h),
                        (cx + half_w, cy + half_h),
                    ] {
                        let r = px.hypot(py);
                        assert!(
                            (INNER..=OUTER).contains(&r),
                            "count={count} item {label:?} corner ({px:.1},{py:.1}) r={r:.1} outside [{INNER},{OUTER}]"
                        );
                        let da = (py.atan2(px) - start).rem_euclid(TAU);
                        assert!(
                            da <= span,
                            "count={count} item {label:?} corner ({px:.1},{py:.1}) outside sector"
                        );
                    }
                }
            }
        }
    }

    fn painted_bbox(surface: &mut ImageSurface) -> Option<(i32, i32, i32, i32)> {
        let w = surface.width();
        let h = surface.height();
        let stride = surface.stride() as usize;
        let (sx, sy) = surface.device_scale();
        let data = surface.data().ok()?;
        let (mut min_x, mut min_y) = (i32::MAX, i32::MAX);
        let (mut max_x, mut max_y) = (i32::MIN, i32::MIN);
        for py in 0..h {
            let row = py as usize * stride;
            for px in 0..w {
                if data[row + px as usize * 4 + 3] != 0 {
                    let lx = (f64::from(px) / sx).floor() as i32;
                    let ly = (f64::from(py) / sy).floor() as i32;
                    let rx = (f64::from(px + 1) / sx).ceil() as i32;
                    let ry = (f64::from(py + 1) / sy).ceil() as i32;
                    min_x = min_x.min(lx);
                    min_y = min_y.min(ly);
                    max_x = max_x.max(rx);
                    max_y = max_y.max(ry);
                }
            }
        }
        (min_x < max_x && min_y < max_y).then_some((min_x, min_y, max_x, max_y))
    }

    #[test]
    fn damage_rect_contains_every_painted_pixel_in_2d_and_3d_modes() {
        let palette = Palette::default();
        let items: Vec<Item> = (0..8)
            .map(|i| Item {
                label: format!("Application {i}"),
                icon: Icon::Applications,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: i == 0,
                mark: None,
            })
            .collect();

        // Zero scale produces an empty damage rect.
        let zero_g = Geometry::new(0.0, 0.0, 0.0, 0.0);
        let empty = zero_g.damage_rect(&Motion::default());
        assert_eq!((empty.width(), empty.height()), (0, 0));

        // 2D ring with all captions, shadow, active dot, and both 1x and 2x device scales.
        for (dev_scale, lw, lh, anchor) in [
            (1.0, 900.0, 900.0, (450.0, 450.0)),
            (2.0, 900.0, 900.0, (450.0, 450.0)),
            (1.0, 420.0, 500.0, (20.0, 20.0)),
        ] {
            let mut motion = Motion::default();
            motion.update(items.clone(), Some(0), false);
            motion.advance(0.03);
            let geom = Geometry::new(lw, lh, anchor.0, anchor.1);
            let damage = geom.damage_rect(&motion);
            let mut surface = ImageSurface::create(
                Format::ARgb32,
                (lw * dev_scale) as i32,
                (lh * dev_scale) as i32,
            )
            .unwrap();
            surface.set_device_scale(dev_scale, dev_scale);
            let cr = Context::new(&surface).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: items.len(),
                pressed: Some(0),
                title: "Applications",
                query: "firefox",
                suggestion: " browser",
                status: "8 matching applications",
                page: Some((1, 3)),
                high_contrast: true,
                solid: false,
                translucency: 60,
                blur: true,
                blur_available: true,
                loading_accent: None,
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            draw(&cr, &geom, &view);
            drop(cr);
            let (min_x, min_y, max_x, max_y) = painted_bbox(&mut surface).unwrap();
            assert!(
                min_x >= damage.x()
                    && min_y >= damage.y()
                    && max_x <= damage.x() + damage.width()
                    && max_y <= damage.y() + damage.height(),
                "2D painted bbox ({min_x},{min_y})..({max_x},{max_y}) escaped damage ({},{})..({},{})",
                damage.x(),
                damage.y(),
                damage.x() + damage.width(),
                damage.y() + damage.height()
            );
        }

        // 3D loading ring across multiple tumble orientations.
        let mut lmotion = Motion::default();
        lmotion.set_loading(true, true);
        let geom = Geometry::new(900.0, 900.0, 450.0, 450.0);
        for step in [0.05, 0.25, 0.55, 1.10, 2.00] {
            lmotion.advance(step);
            let damage = geom.damage_rect(&lmotion);
            let mut surface = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
            let cr = Context::new(&surface).unwrap();
            let view = View {
                motion: &lmotion,
                palette: &palette,
                count: 0,
                pressed: None,
                title: "Scanning Wi-Fi",
                query: "net",
                suggestion: "work",
                status: "Searching nearby networks",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 60,
                blur: true,
                blur_available: true,
                loading_accent: Some(palette.accent_wifi),
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            draw(&cr, &geom, &view);
            drop(cr);
            let (min_x, min_y, max_x, max_y) = painted_bbox(&mut surface).unwrap();
            assert!(
                min_x >= damage.x()
                    && min_y >= damage.y()
                    && max_x <= damage.x() + damage.width()
                    && max_y <= damage.y() + damage.height(),
                "3D step={step} painted bbox ({min_x},{min_y})..({max_x},{max_y}) escaped damage ({},{})..({},{})",
                damage.x(),
                damage.y(),
                damage.x() + damage.width(),
                damage.y() + damage.height()
            );
        }
    }

    #[test]
    fn convex_scanner_matches_brute_force_edge_intersections() {
        fn brute_span(poly: &[(f64, f64)], y: f64) -> Option<(f64, f64)> {
            let n = poly.len();
            if n < 3 {
                return None;
            }
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for i in 0..n {
                let (x0, y0) = poly[i];
                let (x1, y1) = poly[(i + 1) % n];
                let (ya, yb, xa, xb) = if y0 <= y1 {
                    (y0, y1, x0, x1)
                } else {
                    (y1, y0, x1, x0)
                };
                if ya <= y && y < yb {
                    let x = xa + ((y - ya) / (yb - ya)) * (xb - xa);
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
            (lo < hi).then_some((lo, hi))
        }

        // Degenerate polygons return None cleanly.
        assert!(ConvexScanner::new(&[]).is_none());
        assert!(ConvexScanner::new(&[(0.0, 0.0), (10.0, 10.0)]).is_none());
        assert!(ConvexScanner::new(&[(0.0, 5.0), (10.0, 5.0), (20.0, 5.0)]).is_none());

        let regular_64: Vec<_> = (0..64)
            .map(|i| {
                let a = TAU * i as f64 / 64.0;
                (100.0 + 80.0 * a.cos(), 100.0 + 45.0 * a.sin())
            })
            .collect();
        let flat_trapezoid = vec![(20.0, 10.0), (80.0, 10.0), (100.0, 60.0), (0.0, 60.0)];
        let diamond = vec![(50.0, 5.0), (95.0, 50.0), (50.0, 95.0), (5.0, 50.0)];
        let mut lmotion = Motion::default();
        lmotion.set_loading(true, true);
        for _ in 0..30 {
            lmotion.advance(1.0 / 60.0);
        }
        let tf = Transform3D::from_pose(lmotion.loading_pose().unwrap());
        let projected_ellipse: Vec<_> = (0..RING_SEGMENTS)
            .map(|i| {
                let a = TAU * i as f64 / RING_SEGMENTS as f64;
                let (x, y, _) = tf.project(Vec3(INNER * a.cos(), INNER * a.sin(), 10.0));
                (200.0 + x, 200.0 + y)
            })
            .collect();

        for poly in [regular_64, flat_trapezoid, diamond, projected_ellipse] {
            let mut scanner = ConvexScanner::new(&poly).unwrap();
            let y0 = (scanner.min_y.floor() as i32) - 2;
            let y1 = (scanner.max_y.ceil() as i32) + 2;
            for iy in y0..=y1 {
                let y = f64::from(iy) + 0.5;
                let got = scanner.span(y);
                let expected = brute_span(&poly, y);
                match (got, expected) {
                    (Some((a0, a1)), Some((b0, b1))) => {
                        assert!((a0 - b0).abs() < 1e-9 && (a1 - b1).abs() < 1e-9);
                    }
                    (None, None) => {}
                    _ => panic!("scanline y={y}: scanner={got:?} != brute={expected:?}"),
                }
            }
        }
    }

    #[test]
    fn cached_ring_surfaces_invalidate_on_style_and_scale_changes() {
        let render_pixel = |material: Material, high_contrast: bool, palette: &Palette, scale: f64| {
            let dim = (400.0 * scale) as i32;
            let mut surface = ImageSurface::create(Format::ARgb32, dim, dim).unwrap();
            surface.set_device_scale(scale, scale);
            {
                let cr = Context::new(&surface).unwrap();
                cr.translate(200.0, 200.0);
                draw_ring_material_cached(&cr, material, palette).unwrap();
                draw_ring_rim_cached(&cr, high_contrast, palette).unwrap();
            }
            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            let px = |lx: f64, ly: f64| {
                let x = (lx * scale) as usize;
                let y = (ly * scale) as usize;
                let at = y * stride + x * 4;
                [data[at], data[at + 1], data[at + 2], data[at + 3]]
            };
            (px(200.0, 200.0 - 120.0), px(200.0, 200.0 - OUTER))
        };

        let base = Palette::default();
        let (body_frosted, rim_normal) = render_pixel(Material::frosted(), false, &base, 1.0);
        let (body_solid, rim_hc) = render_pixel(Material::solid(), true, &base, 1.0);
        assert!(body_solid[3] > body_frosted[3], "Solid material should have higher alpha");
        assert!(rim_hc[3] >= rim_normal[3] && rim_hc != rim_normal);

        let mut green = base;
        green.ring_top = (0.05, 0.90, 0.15);
        green.ring_mid = (0.05, 0.85, 0.15);
        green.ring_bottom = (0.05, 0.80, 0.15);
        let (body_green, _) = render_pixel(Material::solid(), false, &green, 1.0);
        assert!(body_green[1] > body_solid[1] + 50, "Palette change must invalidate cache");

        // 2x HiDPI renders validly without panicking or stale 1x artifacts.
        let (body_2x, _) = render_pixel(Material::solid(), false, &green, 2.0);
        assert!(body_2x[1] > body_solid[1] + 50);
    }

    #[test]
    fn empty_ring_pulse_shrinks_radius_modulates_width_and_updates_blur_mask() {
        let g = Geometry::new(500.0, 500.0, 250.0, 240.0);
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.set_empty(true, false, false);
        assert_eq!(ring_radii(&motion), Some((EMPTY_INNER, EMPTY_OUTER)));

        motion.set_empty(true, true, true);

        let mut min_width = f64::INFINITY;
        let mut max_width = 0.0_f64;
        for step in 0..120 {
            motion.advance(1.0 / 60.0);
            let (inner, outer) = ring_radii(&motion).expect("empty ring radii");
            if step >= 30 {
                assert!(outer < OUTER - 50.0, "empty ring should be smaller than normal OUTER");
                let width = outer - inner;
                min_width = min_width.min(width);
                max_width = max_width.max(width);
            }
            let image = ImageSurface::create(Format::ARgb32, 500, 500).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 0,
                pressed: None,
                title: "Clipboard",
                query: "",
                suggestion: "",
                status: "",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 60,
                blur: true,
                blur_available: true,
                loading_accent: None,
                focus_item_accent: false,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            let region = draw_inner(&Context::new(&image).unwrap(), &g, &view).unwrap();
            let mid_r = (inner + outer) * 0.5;
            assert!(
                region.contains_point((g.center_x + mid_r) as i32, g.center_y as i32),
                "blur mask should cover pulsing ring body at step {step}"
            );
            assert!(
                !region.contains_point(g.center_x as i32, g.center_y as i32),
                "center hole should stay clear at step {step}"
            );
            if outer < OUTER - 20.0 {
                assert!(
                    !region.contains_point((g.center_x + OUTER - 4.0) as i32, g.center_y as i32),
                    "shrunken ring should not blur the full normal outer radius at step {step}"
                );
            }
        }
        assert!(
            max_width - min_width > 25.0,
            "ring width should pulse significantly (min={min_width:.1}, max={max_width:.1})"
        );
    }

    #[test]
    fn icon_plate_and_capsule_caches_invalidate_across_pixbuf_palette_and_scale() {
        let base = Palette::default();
        let make_pb = |rgba: u32| {
            let pb = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 32).unwrap();
            pb.fill(rgba);
            pb
        };
        let render_center_rgba = |item: &Item, plate: f64, icon_size: f64, palette: &Palette, scale: f64| {
            let dim = (120.0 * scale).ceil() as i32;
            let mut surf = ImageSurface::create(Format::ARgb32, dim, dim).unwrap();
            surf.set_device_scale(scale, scale);
            {
                let cr = Context::new(&surf).unwrap();
                cr.translate(60.0, 60.0);
                draw_icon_plate(&cr, item, 0.0, plate, icon_size, palette, 1.0).unwrap();
            }
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let px = (60.0 * scale) as usize;
            let py = (60.0 * scale) as usize;
            let at = py * stride + px * 4;
            // ARGB32 on little-endian: [B, G, R, A] -> return [R, G, B, A]
            [data[at + 2], data[at + 1], data[at], data[at + 3]]
        };

        let red_item = Item {
            label: "App".into(),
            icon: Icon::App,
            pixbuf: Some(make_pb(0xff2020ff)),
            monochrome_icon: false,
            accent: None,
            active: false,
            mark: None,
        };
        let green_item = Item {
            label: "App".into(),
            icon: Icon::App,
            pixbuf: Some(make_pb(0x20ff20ff)),
            monochrome_icon: false,
            accent: None,
            active: true,
            mark: None,
        };
        for scale in [1.0, 1.5, 2.0] {
            // Canonical 48px and morph-interpolated 40px must both render the right pixbuf.
            for (plate, icon_size) in [(48.0, 26.0), (40.0, 23.0)] {
                let red = render_center_rgba(&red_item, plate, icon_size, &base, scale);
                let green = render_center_rgba(&green_item, plate, icon_size, &base, scale);
                assert!(
                    red[0] > 180 && red[1] < 80,
                    "scale={scale} plate={plate} red pixbuf mismatch: {red:?}"
                );
                assert!(
                    green[1] > 180 && green[0] < 80,
                    "scale={scale} plate={plate} green pixbuf mismatch: {green:?}"
                );
            }
        }

        // Verify capsule_cached invalidates on palette ring tint change.
        let sample_capsule = |palette: &Palette| {
            let mut surf = ImageSurface::create(Format::ARgb32, 300, 120).unwrap();
            let w = {
                let cr = Context::new(&surf).unwrap();
                cr.translate(150.0, 0.0);
                capsule_cached(
                    &cr,
                    "Applications",
                    60.0,
                    240.0,
                    None,
                    Material::frosted(),
                    false,
                    palette,
                    1.0,
                )
                .unwrap()
                .0
            };
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let px = (150.0 - w * 0.5 + 6.0).round() as usize;
            let at = 60 * stride + px * 4;
            [data[at + 2], data[at + 1], data[at], data[at + 3]]
        };
        let mut blue_pal = base;
        blue_pal.ring_top = (0.05, 0.15, 0.95);
        blue_pal.ring_mid = (0.05, 0.15, 0.90);
        blue_pal.ring_bottom = (0.05, 0.15, 0.85);
        let c_base = sample_capsule(&base);
        let c_blue = sample_capsule(&blue_pal);
        assert!(
            c_blue[2] > c_base[2] + 40,
            "capsule_cached must invalidate on palette change: base={c_base:?} blue={c_blue:?}"
        );
    }

    #[test]
    fn ring_2d_and_3d_wall_scratch_stay_inside_damage_rect_across_fractional_scales() {
        let palette = Palette::default();
        let geom = Geometry::new(700.0, 700.0, 350.0, 350.0);
        let sample_items: Vec<Item> = [
            ("Files", Icon::Files),
            ("Applications", Icon::Applications),
            ("Alt-Tab", Icon::Windows),
            ("Wi-Fi", Icon::Wifi),
            ("Bluetooth", Icon::Bluetooth),
        ]
        .into_iter()
        .map(|(label, icon)| Item {
            label: label.into(),
            icon,
            pixbuf: None,
            monochrome_icon: false,
            accent: None,
            active: false,
            mark: None,
        })
        .collect();

        for scale in [1.0_f64, 1.25, 1.5, 2.0] {
            let pw = (700.0 * scale).ceil() as i32;
            let ph = (700.0 * scale).ceil() as i32;

            // 1. 2D opening ring with captions & hover zoom
            let mut m2d = Motion::default();
            m2d.update(sample_items.clone(), Some(1), false);
            m2d.advance(0.05);
            let dmg2d = geom.damage_rect(&m2d);
            let mut surf2d = ImageSurface::create(Format::ARgb32, pw, ph).unwrap();
            surf2d.set_device_scale(scale, scale);
            {
                let cr = Context::new(&surf2d).unwrap();
                let view = View {
                    motion: &m2d,
                    palette: &palette,
                    count: sample_items.len(),
                    pressed: None,
                    title: "ReCircles",
                    query: "app",
                    suggestion: "lications",
                    status: "5 items",
                    page: Some((1, 2)),
                    high_contrast: false,
                    solid: false,
                    translucency: 60,
                    blur: true,
                    blur_available: true,
                    loading_accent: None,
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: None,
                    drives: &[],
                    favorites: Default::default(),
                };
                let _ = draw(&cr, &geom, &view);
            }
            let stride2d = surf2d.stride() as usize;
            let data2d = surf2d.data().unwrap();
            let mut painted2d = 0usize;
            for dy in 0..ph {
                let row = dy as usize * stride2d;
                for dx in 0..pw {
                    if data2d[row + dx as usize * 4 + 3] != 0 {
                        painted2d += 1;
                        let lx = (f64::from(dx) / scale).floor() as i32;
                        let ly = (f64::from(dy) / scale).floor() as i32;
                        assert!(
                            lx >= dmg2d.x()
                                && ly >= dmg2d.y()
                                && lx < dmg2d.x() + dmg2d.width()
                                && ly < dmg2d.y() + dmg2d.height(),
                            "2D ring scale={scale} pixel ({dx},{dy}) logical ({lx},{ly}) escaped {dmg2d:?}"
                        );
                    }
                }
            }
            assert!(painted2d > 500);

            // 2. 3D loading spin exercising translucent WALL_SCRATCH
            let mut m3d = Motion::default();
            m3d.set_loading(true, true);
            for _ in 0..35 {
                m3d.advance(1.0 / 60.0);
            }
            let dmg3d = geom.damage_rect(&m3d);
            let mut surf3d = ImageSurface::create(Format::ARgb32, pw, ph).unwrap();
            surf3d.set_device_scale(scale, scale);
            {
                let cr = Context::new(&surf3d).unwrap();
                let view = View {
                    motion: &m3d,
                    palette: &palette,
                    count: 0,
                    pressed: None,
                    title: "Bluetooth",
                    query: "",
                    suggestion: "",
                    status: "Scanning...",
                    page: None,
                    high_contrast: false,
                    solid: false,
                    translucency: 60,
                    blur: true,
                    blur_available: true,
                    loading_accent: Some(palette.accent_bluetooth),
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: None,
                    drives: &[],
                    favorites: Default::default(),
                };
                let region = draw(&cr, &geom, &view);
                assert!(!region.is_empty());
            }
            let stride3d = surf3d.stride() as usize;
            let data3d = surf3d.data().unwrap();
            let mut painted3d = 0usize;
            for dy in 0..ph {
                let row = dy as usize * stride3d;
                for dx in 0..pw {
                    if data3d[row + dx as usize * 4 + 3] != 0 {
                        painted3d += 1;
                        let lx = (f64::from(dx) / scale).floor() as i32;
                        let ly = (f64::from(dy) / scale).floor() as i32;
                        assert!(
                            lx >= dmg3d.x()
                                && ly >= dmg3d.y()
                                && lx < dmg3d.x() + dmg3d.width()
                                && ly < dmg3d.y() + dmg3d.height(),
                            "3D ring scale={scale} pixel ({dx},{dy}) logical ({lx},{ly}) escaped {dmg3d:?}"
                        );
                    }
                }
            }
            assert!(painted3d > 500, "3D ring at scale={scale} should render visible pixels");
            // Center of 3D ring hole remains transparent when viewing near face.
            let cx = (geom.center_x * scale) as usize;
            let cy = (geom.center_y * scale) as usize;
            assert_eq!(
                data3d[cy * stride3d + cx * 4 + 3],
                0,
                "3D ring center hole should stay transparent at scale={scale}"
            );
        }
    }

    #[test]
    fn cached_surfaces_rasterize_at_effective_ui_scale_and_snap_1to1() {
        let mut dst = ImageSurface::create(Format::ARgb32, 320, 120).unwrap();
        dst.set_device_scale(2.0, 2.0);
        let cr = Context::new(&dst).unwrap();
        cr.translate(12.37, 18.63);
        cr.scale(1.1, 1.1);

        let _guard = RasterScaleGuard::new(1.1);
        let cached = cached_text_surface(
            &cr,
            "Files",
            12.0,
            true,
            0,
            0,
            EllipsizeMode::None,
            Alignment::Left,
            (1.0, 1.0, 1.0),
            None,
        )
        .unwrap()
        .expect("cached text surface");
        let (sx, sy) = cached.surface.device_scale();
        assert!((sx - 2.2).abs() < 1e-6 && (sy - 2.2).abs() < 1e-6);

        // A 1px solid line in a matching-scale surface should copy 1:1 without
        // blurring onto neighboring rows even when blitted at a fractional offset.
        let src = ImageSurface::create(Format::ARgb32, 16, 16).unwrap();
        src.set_device_scale(2.2, 2.2);
        {
            let sctx = Context::new(&src).unwrap();
            sctx.identity_matrix();
            sctx.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            sctx.rectangle(0.0, 5.0 / 2.2, 16.0 / 2.2, 1.0 / 2.2);
            sctx.fill().unwrap();
        }
        paint_surface(&cr, &src, 3.27, 4.41, 1.0).unwrap();
        drop(cr);

        let width = dst.width() as usize;
        let height = dst.height() as usize;
        let stride = dst.stride() as usize;
        let data = dst.data().unwrap();
        let mut full_rows = 0;
        let mut partial_rows = 0;
        for y in 0..height {
            let mut max_a = 0u8;
            for x in 0..width {
                max_a = max_a.max(data[y * stride + x * 4 + 3]);
            }
            if max_a == 255 {
                full_rows += 1;
            } else if max_a > 0 {
                partial_rows += 1;
            }
        }
        assert_eq!(full_rows, 1, "1px line should land on exactly one device row");
        assert_eq!(partial_rows, 0, "1:1 pixel-snapped blit should not bleed into adjacent rows");
    }

    #[test]
    fn loading_progress_bar_and_staged_ring_marks_stay_within_damage_rect() {
        let palette = Palette::default();
        let geom = Geometry::new(700.0, 700.0, 350.0, 350.0);

        // 1. Staged Copy / Cut / Delete / Selected sectors + header staging pill in Ring view.
        let staged_items = vec![
            Item {
                label: "CopyMe.txt".into(),
                icon: Icon::File,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: Some(FileMark::Copy),
            },
            Item {
                label: "MoveMe".into(),
                icon: Icon::Folder,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: Some(FileMark::Cut),
            },
            Item {
                label: "DeleteMe.log".into(),
                icon: Icon::File,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: Some(FileMark::Delete),
            },
            Item {
                label: "Selected.rs".into(),
                icon: Icon::File,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: Some(FileMark::Selected),
            },
            Item {
                label: "Favorite".into(),
                icon: Icon::Folder,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: Some(FileMark::Favorite),
            },
        ];
        assert!(!FileMark::Favorite.is_animated());
        let fav_rgb = palette.mark_accent(FileMark::Favorite);
        assert!(fav_rgb.0 > 0.8 && fav_rgb.1 > 0.6 && fav_rgb.2 < 0.4);
        let mut smotion = Motion::default();
        smotion.set_staging(true, true);
        smotion.update(staged_items.clone(), Some(0), true);
        for _ in 0..20 {
            smotion.advance(1.0 / 60.0);
        }
        let sdmg = geom.damage_rect(&smotion);
        let mut ssurf = ImageSurface::create(Format::ARgb32, 700, 700).unwrap();
        {
            let cr = Context::new(&ssurf).unwrap();
            let view = View {
                motion: &smotion,
                palette: &palette,
                count: staged_items.len(),
                pressed: None,
                title: "Files",
                query: "~/Downloads/",
                suggestion: "",
                status: "Ready to copy 2 items · Ctrl+V paste · Ctrl+Q clear",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 70,
                blur: true,
                blur_available: true,
                loading_accent: Some(palette.accent_files),
                focus_item_accent: false,
                staging_badge: Some(StagingBadge {
                    mark: FileMark::Copy,
                    label: "Copy 2",
                }),
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            let region = draw(&cr, &geom, &view);
            assert!(!region.is_empty());
        }
        let (x0, y0, x1, y1) = painted_bbox(&mut ssurf).unwrap();
        assert!(
            x0 >= sdmg.x()
                && y0 >= sdmg.y()
                && x1 <= sdmg.x() + sdmg.width()
                && y1 <= sdmg.y() + sdmg.height(),
            "staged ring bbox ({x0},{y0})..({x1},{y1}) escaped {sdmg:?}"
        );

        // 2. Both 3D tumbling and 2D pulsing loading animations with determinate & scanning progress bars.
        for (is_3d, frac, label, pct) in [
            (true, Some(0.55), "1.4 GB / 2.5 GB", "55%"),
            (true, None, "Scanning 420 items…", ""),
            (false, Some(0.42), "42 / 100 items", "42%"),
            (false, None, "Scanning…", ""),
        ] {
            let mut lmotion = Motion::default();
            if is_3d {
                lmotion.set_loading(true, true);
            } else {
                lmotion.set_empty(true, true, true);
            }
            lmotion.set_progress(true, frac, true);
            for _ in 0..35 {
                lmotion.advance(1.0 / 60.0);
            }
            let dmg = geom.damage_rect(&lmotion);
            let mut surf = ImageSurface::create(Format::ARgb32, 700, 700).unwrap();
            {
                let cr = Context::new(&surf).unwrap();
                let view = View {
                    motion: &lmotion,
                    palette: &palette,
                    count: 0,
                    pressed: None,
                    title: if is_3d {
                        "Copying 12 items"
                    } else {
                        "Deleting 100 items"
                    },
                    query: "",
                    suggestion: "",
                    status: "Esc to cancel",
                    page: None,
                    high_contrast: false,
                    solid: false,
                    translucency: 70,
                    blur: true,
                    blur_available: true,
                    loading_accent: Some(palette.accent_files),
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: Some(ProgressBar {
                        title: if is_3d {
                            "Copying 12 items"
                        } else {
                            "Deleting 100 items"
                        },
                        silk: lmotion.progress_silk(),
                        label,
                        percent: pct,
                        accent: palette.accent_files,
                        full_view: true,
                        bubble_rect: None,
                    }),
                    drives: &[],
                    favorites: Default::default(),
                };
                let region = draw(&cr, &geom, &view);
                assert!(!region.is_empty());
            }
            let (px0, py0, px1, py1) = painted_bbox(&mut surf).unwrap();
            assert!(
                px0 >= dmg.x()
                    && py0 >= dmg.y()
                    && px1 <= dmg.x() + dmg.width()
                    && py1 <= dmg.y() + dmg.height(),
                "loading 3d={is_3d} frac={frac:?} bbox ({px0},{py0})..({px1},{py1}) escaped {dmg:?}"
            );
        }
    }

    #[test]
    fn home_focus_smoothly_blends_item_accent_to_submenu_color() {
        let palette = Palette::default();
        let home_items = vec![
            Item {
                label: "Alt-Tab".into(),
                icon: Icon::Windows,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            },
            Item {
                label: "Bluetooth".into(),
                icon: Icon::Bluetooth,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            },
        ];
        let mut motion = Motion::default();
        motion.update(home_items, None, false);

        fn make_view<'a>(motion: &'a Motion, palette: &'a Palette) -> View<'a> {
            View {
                motion,
                palette,
                count: 2,
                pressed: None,
                title: "",
                query: "",
                suggestion: "",
                status: "",
                page: None,
                high_contrast: false,
                solid: true,
                translucency: 70,
                blur: false,
                blur_available: false,
                loading_accent: Some(palette.accent_custom),
                focus_item_accent: true,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            }
        }

        let view = make_view(&motion, &palette);
        let win_item = Item {
            label: "Alt-Tab".into(),
            icon: Icon::Windows,
            pixbuf: None,
            monochrome_icon: false,
            accent: None,
            active: false,
            mark: None,
        };
        assert_eq!(view.item_accent_mixed(&win_item, 0.0, false), (palette.accent_custom, false));
        let (mid, transitioning) = view.item_accent_mixed(&win_item, 0.5, false);
        assert!(transitioning);
        assert!(rgb_close(mid, lerp_rgb(palette.accent_custom, palette.accent_windows, 0.5)));
        assert_eq!(view.item_accent_mixed(&win_item, 1.0, false), (palette.accent_windows, false));
        assert_eq!(view.item_accent_mixed(&win_item, 0.0, true), (palette.accent_windows, false));

        // Custom item with per-item accent blends from monochrome base to its own accent
        // even when `focus_item_accent` is false (custom menus).
        let custom_item = Item {
            label: "Shutdown".into(),
            icon: Icon::Action,
            pixbuf: Some(Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 32).unwrap()),
            monochrome_icon: true,
            accent: Some(palette.accent_windows),
            active: false,
            mark: None,
        };
        let mut custom_view = make_view(&motion, &palette);
        custom_view.focus_item_accent = false;
        assert_eq!(
            custom_view.item_accent_mixed(&custom_item, 0.0, false),
            (palette.accent_custom, false)
        );
        let (custom_mid, custom_trans) = custom_view.item_accent_mixed(&custom_item, 0.5, false);
        assert!(custom_trans);
        assert!(rgb_close(
            custom_mid,
            lerp_rgb(palette.accent_custom, palette.accent_windows, 0.5)
        ));
        assert_eq!(
            custom_view.item_accent_mixed(&custom_item, 1.0, false),
            (palette.accent_windows, false)
        );

        // Monochrome pixbuf alpha mask actually renders in the live tint color (not source RGB).
        let mask_pb = Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 32, 32).unwrap();
        mask_pb.fill(0xffffffff); // opaque white mask
        let masked_item = Item {
            pixbuf: Some(mask_pb),
            ..custom_item
        };
        let render_center_rgb = |tint: Rgb| -> (u8, u8, u8) {
            let mut surf = ImageSurface::create(Format::ARgb32, 64, 64).unwrap();
            {
                let cr = Context::new(&surf).unwrap();
                cr.translate(32.0, 32.0);
                draw_icon_foreground(&cr, &masked_item, tint, 0.0, 32.0, 20.0, &palette, 1.0)
                    .unwrap();
            }
            surf.flush();
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let i = 32 * stride + 32 * 4;
            (data[i + 2], data[i + 1], data[i])
        };
        let at_rest = render_center_rgb(palette.accent_custom);
        let on_hover = render_center_rgb(palette.accent_bluetooth);
        assert!(
            at_rest.0 > at_rest.2 + 40,
            "amber rest tint should be warm: {at_rest:?}"
        );
        assert!(
            on_hover.2 > on_hover.0 + 40,
            "blue hover tint should shift pixel RGB to blue: {on_hover:?}"
        );

        // Render Alt-Tab focused mid-transition and settled, verifying its sector
        // arc shifts cleanly from amber toward red-ish (lower green/blue channel).
        let g = Geometry::new(500.0, 500.0, 250.0, 250.0);
        let sample_arc = |m: &Motion| {
            let mut surf = ImageSurface::create(Format::ARgb32, 500, 500).unwrap();
            {
                let cr = Context::new(&surf).unwrap();
                let v = make_view(m, &palette);
                draw_inner(&cr, &g, &v).unwrap();
            }
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            // Sector 0 is centered at the top (-PI/2); sample its outer highlight arc midpoint.
            let x = 250usize;
            let y = (250.0 - (OUTER - 2.6)).round() as usize;
            let at = y * stride + x * 4;
            let px = u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
            let r = ((px >> 16) & 0xff) as i32;
            let g_ch = ((px >> 8) & 0xff) as i32;
            let b = (px & 0xff) as i32;
            (r, g_ch, b)
        };

        motion.select(Some(0));
        motion.advance(1.0 / 60.0);
        let early = sample_arc(&motion);
        for _ in 0..30 {
            motion.advance(1.0 / 60.0);
        }
        let settled = sample_arc(&motion);
        // Amber accent_custom has higher green (0.72) than red-ish accent_windows (0.48),
        // so as focus settles on Alt-Tab, R - G increases toward red-ish.
        assert!(
            (settled.0 - settled.1) > (early.0 - early.1),
            "expected Alt-Tab highlight to shift toward red-ish: early={early:?}, settled={settled:?}"
        );
    }

    #[test]
    fn glass_opens_and_closes_within_its_damage_rect() {
        let palette = Palette::default();
        let items = vec![
            Item {
                label: "Wi-Fi".into(),
                icon: Icon::Wifi,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: true,
                mark: None,
            },
            Item {
                label: "Bluetooth".into(),
                icon: Icon::Bluetooth,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            },
            Item {
                label: "Office".into(),
                icon: Icon::Wifi,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            },
        ];
        let mut motion = Motion::default();
        motion.update(items.clone(), Some(0), false);

        let g = Geometry::new(900.0, 620.0, 450.0, 212.0);
        let ring_target = ring_target(&g, &motion);
        let island_box = MorphRect {
            cx: 450.0,
            cy: 146.0,
            width: 372.0,
            height: 268.0,
            radius: 24.0,
        };
        let pill = MorphRect {
            cx: 450.0,
            cy: 37.0,
            width: 86.0,
            height: 50.0,
            radius: 25.0,
        };

        let view = View {
            motion: &motion,
            palette: &palette,
            count: 3,
            pressed: None,
            title: "Wi-Fi",
            query: "",
            suggestion: "",
            status: "Connected",
            page: None,
            high_contrast: false,
            solid: false,
            translucency: 70,
            blur: true,
            blur_available: true,
            loading_accent: Some(palette.accent_wifi),
            focus_item_accent: false,
            staging_badge: None,
            progress: None,
            drives: &[],
            favorites: Default::default(),
        };

        let mut picker = Motion::default();
        picker.update(items, Some(0), false);
        let check_frame = |motion: &Motion, label: &str| {
            let Some(pose) = motion.glass_pose() else {
                return;
            };
            let view = View { motion, ..view };
            let damage = {
                let (glass, ring) = (pose.damage_rect(), g.damage_rect(motion));
                if pose.caption_alpha > 0.004 {
                    let x0 = glass.x().min(ring.x());
                    let y0 = glass.y().min(ring.y());
                    let x1 = (glass.x() + glass.width()).max(ring.x() + ring.width());
                    let y1 = (glass.y() + glass.height()).max(ring.y() + ring.height());
                    RectangleInt::new(x0, y0, x1 - x0, y1 - y0)
                } else {
                    glass
                }
            };
            let mut surf = ImageSurface::create(Format::ARgb32, 900, 620).unwrap();
            let blur = {
                let cr = Context::new(&surf).unwrap();
                let none = |_: &Context, _: explorer::Bounds| Ok(Region::create());
                draw_picker(&cr, &g, &view, 900, Some(damage), None, &none).unwrap()
            };
            for i in 0..blur.num_rectangles() {
                let r = blur.rectangle(i);
                assert!(
                    r.x() >= 0 && r.y() >= 0 && r.x() + r.width() <= 900 && r.y() + r.height() <= 620,
                    "{label}: blur rect {r:?} escaped surface bounds"
                );
            }
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let alpha = |x: usize, y: usize| data[y * stride + x * 4 + 3];
            for y in 0..620 {
                for x in 0..900 {
                    let (px, py) = (x as i32, y as i32);
                    let inside = px >= damage.x()
                        && px < damage.x() + damage.width()
                        && py >= damage.y()
                        && py < damage.y() + damage.height();
                    assert!(
                        inside || alpha(x, y) == 0,
                        "{label}: painted pixel ({x}, {y}) escaped damage rect {damage:?}"
                    );
                }
            }
            let (cx, cy) = pose.center();
            let middle = alpha(cx.round() as usize, cy.round() as usize);
            if pose.shape.hole > 40.0 {
                assert_eq!(middle, 0, "{label}: the hole must stay clear");
            } else if pose.shape.hole == 0.0 && pose.opacity > 0.9 {
                assert!(middle > 40, "{label}: closed glass must be filled");
            }
        };

        for island in [Some(island_box), None] {
            let tag = if island.is_some() { "island" } else { "pointer" };
            picker.open(island);
            assert!(picker.guide_glass(ring_target, true));
            for step in 0..90 {
                if step % 3 == 0 {
                    check_frame(&picker, &format!("{tag}-open-{step}"));
                }
                picker.advance(1.0 / 60.0);
            }
            assert!(picker.glass_pose().is_none(), "{tag}: the opened ring draws its own shell");
            picker.close(ring_target, island.map(|_| pill), true);
            for step in 0..60 {
                check_frame(&picker, &format!("{tag}-close-{step}"));
                if picker.glass_closed() {
                    break;
                }
                picker.advance(1.0 / 60.0);
            }
            assert!(picker.glass_closed());
        }
    }

    #[test]
    fn drive_pills_render_between_ring_and_status_hit_test_and_stay_within_damage_rect() {
        let palette = Palette::default();
        let geom = Geometry::new(640.0, 640.0, 320.0, 300.0);
        let mut motion = Motion::default();
        motion.update(
            vec![
                Item {
                    label: "Home".into(),
                    icon: Icon::Home,
                    pixbuf: None,
                    monochrome_icon: false,
                    accent: None,
                    active: false,
                    mark: None,
                },
                Item {
                    label: "Projects".into(),
                    icon: Icon::Folder,
                    pixbuf: None,
                    monochrome_icon: false,
                    accent: None,
                    active: false,
                    mark: None,
                },
            ],
            None,
            true,
        );
        motion.advance(10.0);

        let drive_sets: &[&[DriveChip<'_>]] = &[
            &[
                DriveChip {
                    label: "MY_USB",
                    icon: Icon::UsbDrive,
                    mounted: true,
                    hovered: true,
                    pressed: false,
                },
                DriveChip {
                    label: "Windows",
                    icon: Icon::HardDrive,
                    mounted: false,
                    hovered: false,
                    pressed: false,
                },
            ],
            &[
                DriveChip {
                    label: "SanDisk Ultra 64GB",
                    icon: Icon::UsbDrive,
                    mounted: true,
                    hovered: false,
                    pressed: true,
                },
                DriveChip {
                    label: "Verbatim Vi3000 NVMe",
                    icon: Icon::HardDrive,
                    mounted: true,
                    hovered: false,
                    pressed: false,
                },
                DriveChip {
                    label: "Backup HDD 2TB",
                    icon: Icon::HardDrive,
                    mounted: false,
                    hovered: false,
                    pressed: false,
                },
                DriveChip {
                    label: "SD_CARD_CAMERA",
                    icon: Icon::UsbDrive,
                    mounted: true,
                    hovered: false,
                    pressed: false,
                },
                DriveChip {
                    label: "Extra Volume",
                    icon: Icon::HardDrive,
                    mounted: false,
                    hovered: false,
                    pressed: false,
                },
            ],
        ];

        let dmg = geom.damage_rect(&motion);
        for drives in drive_sets {
            let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 640, 640).unwrap();
            let region = {
                let cr = Context::new(&surf).unwrap();
                let view = View {
                    favorites: Default::default(),
                    motion: &motion,
                    palette: &palette,
                    count: 2,
                    pressed: None,
                    title: "Files",
                    query: "",
                    suggestion: "",
                    status: "Recent folders · Type a path",
                    page: None,
                    high_contrast: false,
                    solid: false,
                    translucency: 70,
                    blur: true,
                    blur_available: true,
                    loading_accent: Some(palette.accent_files),
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: None,
                    drives,
                };
                draw(&cr, &geom, &view)
            };

            let (x0, y0, x1, y1) = painted_bbox(&mut surf).unwrap();
            assert!(
                x0 >= dmg.x()
                    && y0 >= dmg.y()
                    && x1 <= dmg.x() + dmg.width()
                    && y1 <= dmg.y() + dmg.height(),
                "drive pills escaped damage_rect: bbox=({x0},{y0})..({x1},{y1}), dmg={dmg:?}"
            );

            let rects = drive_pill_layout(drives, OUTER);
            assert_eq!(rects.len(), drives.len());
            for (i, (px, py, pw, ph)) in rects.iter().enumerate() {
                // Every pill stays strictly below the ring rim and above the status capsule.
                assert!(*py > OUTER, "pill {i} top {py} overlapped ring outer {OUTER}");
                assert!(
                    py + ph < OUTER + 58.0 - 13.0,
                    "pill {i} bottom {} overlapped status capsule",
                    py + ph
                );
                let sx = geom.center_x + (px + pw * 0.5) * geom.scale;
                let sy = geom.center_y + (py + ph * 0.5) * geom.scale;
                assert_eq!(
                    geom.hit_drive(sx, sy, &motion, drives),
                    Some(i),
                    "expected pill {i} hit at ({sx:.1}, {sy:.1})"
                );
                assert!(
                    region.contains_point(sx.round() as i32, sy.round() as i32),
                    "blur mask missing drive pill {i}"
                );
            }

            // Ring center and status capsule below must not hit a drive pill.
            assert_eq!(
                geom.hit_drive(geom.center_x, geom.center_y, &motion, drives),
                None
            );
            assert_eq!(
                geom.hit_drive(
                    geom.center_x,
                    geom.center_y + (OUTER + 58.0) * geom.scale,
                    &motion,
                    drives,
                ),
                None
            );
        }
    }

    #[test]
    fn progress_bubble_layout_and_rendering_stay_within_damage_across_scales() {
        let palette = Palette::default();
        let items: Vec<Item> = ["Files", "Apps", "Windows", "Settings"]
            .into_iter()
            .map(|label| Item {
                label: label.into(),
                icon: Icon::Folder,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            })
            .collect();
        let mut motion = Motion::default();
        motion.update(items.clone(), Some(0), false);
        motion.set_progress(true, Some(0.45), true);
        motion.advance(0.05);

        for (ui_scale, w, h, anchor) in [
            (0.6, 1280.0, 720.0, (640.0, 360.0)),
            (1.0, 1280.0, 720.0, (640.0, 360.0)),
            (1.0, 1280.0, 720.0, (12.0, 12.0)),
            (2.0, 1920.0, 1200.0, (960.0, 600.0)),
        ] {
            let geom =
                Geometry::new_scaled_with_bubble(w, h, anchor.0, anchor.1, ui_scale, true);
            let expected = geom
                .ring_bubble_rect(&motion)
                .expect("expected ring bubble rect");
            let scale = geom.scale;
            let ring_top = geom.center_y - OUTER * scale;
            let title_cy = geom.center_y - (OUTER + 22.0 + PROGRESS_BUBBLE_BAND) * scale;
            assert!(
                expected.1 >= 0.0 && expected.1 + expected.3 < ring_top,
                "scale={ui_scale}: bubble {expected:?} must stay on-screen and above ring top {ring_top}"
            );
            assert!(
                title_cy < expected.1,
                "scale={ui_scale}: title center {title_cy} must stay above bubble top {}",
                expected.1
            );

            let dmg = geom.damage_rect(&motion);
            let mut surf = ImageSurface::create(Format::ARgb32, w as i32, h as i32).unwrap();
            let slot = Cell::new(None);
            let blur = {
                let cr = Context::new(&surf).unwrap();
                let view = View {
                    motion: &motion,
                    palette: &palette,
                    count: items.len(),
                    pressed: None,
                    title: "Files",
                    query: "",
                    suggestion: "",
                    status: "Recent folders",
                    page: None,
                    high_contrast: false,
                    solid: false,
                    translucency: 70,
                    blur: true,
                    blur_available: true,
                    loading_accent: Some(palette.accent_files),
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: Some(ProgressBar {
                        title: "Copying 3 items",
                        silk: motion.progress_silk(),
                        label: "1.4 GB / 3.2 GB",
                        percent: "45%",
                        accent: palette.accent_wifi,
                        full_view: false,
                        bubble_rect: Some(&slot),
                    }),
                    drives: &[],
                    favorites: Default::default(),
                };
                draw(&cr, &geom, &view)
            };

            let drawn = slot.get().expect("draw must populate bubble_rect");
            assert!((drawn.0 - expected.0).abs() < 1e-6);
            assert!((drawn.1 - expected.1).abs() < 1e-6);
            assert!((drawn.2 - expected.2).abs() < 1e-6);
            assert!((drawn.3 - expected.3).abs() < 1e-6);

            let (x0, y0, x1, y1) = painted_bbox(&mut surf).unwrap();
            assert!(
                x0 >= dmg.x()
                    && y0 >= dmg.y()
                    && x1 <= dmg.x() + dmg.width()
                    && y1 <= dmg.y() + dmg.height(),
                "scale={ui_scale}: ring+bubble bbox ({x0},{y0})..({x1},{y1}) escaped {dmg:?}"
            );
            assert!(
                blur.contains_point(
                    (drawn.0 + drawn.2 * 0.5).round() as i32,
                    (drawn.1 + drawn.3 * 0.5).round() as i32,
                ),
                "scale={ui_scale}: blur region must cover progress bubble"
            );
        }
    }
}

#[cfg(test)]
mod perf_bench {
    use super::*;
    use crate::circle::{CircleConfig, CircleBlock, ButtonStyle};
    use crate::config::{Action, ConfigStore, FilesConfig};
    use crate::ring::circle::{CircleViewState, draw_circle};
    use crate::ring::explorer::{Bounds, GridState, INPUT_H, SLIDER_INPUT_H, SliderState, draw as draw_explorer, draw_slider};
    use crate::settings::SliderField;
    use gtk::gdk_pixbuf::Colorspace;
    use std::fs;
    use std::hint::black_box;
    use std::path::Path;
    use std::time::Instant;

    struct BenchResult {
        name: String,
        iters: usize,
        mean_us: f64,
        median_us: f64,
        p95_us: f64,
        p99_us: f64,
        min_us: f64,
    }

    struct DiffResult {
        name: String,
        width: i32,
        height: i32,
        max_channel_diff: u8,
        mean_abs_diff: f64,
        rmse: f64,
        pct_changed: f64,
    }

    fn summarize(name: String, mut samples: Vec<u128>) -> BenchResult {
        samples.sort_unstable();
        let n = samples.len().max(1);
        let sum: u128 = samples.iter().sum();
        BenchResult {
            name,
            iters: n,
            mean_us: (sum as f64 / n as f64) / 1000.0,
            median_us: samples[n / 2] as f64 / 1000.0,
            p95_us: samples[((n * 95) / 100).min(n - 1)] as f64 / 1000.0,
            p99_us: samples[((n * 99) / 100).min(n - 1)] as f64 / 1000.0,
            min_us: samples[0] as f64 / 1000.0,
        }
    }

    fn run_bench(name: &str, warmup: usize, iters: usize, mut f: impl FnMut(usize)) -> BenchResult {
        for i in 0..warmup {
            f(i);
        }
        let mut samples = Vec::with_capacity(iters);
        for i in 0..iters {
            let t0 = Instant::now();
            f(i);
            samples.push(t0.elapsed().as_nanos());
        }
        summarize(name.to_owned(), samples)
    }

    fn golden(name: &str, surf: &mut ImageSurface, diffs: &mut Vec<DiffResult>) {
        let Ok(dir) = std::env::var("PERF_GOLDEN_DIR") else {
            return;
        };
        let mode = std::env::var("PERF_GOLDEN_MODE").unwrap_or_default();
        surf.flush();
        let (w, h) = (surf.width(), surf.height());
        let stride = surf.stride() as usize;
        let data = surf.data().unwrap();
        let mut packed = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            packed.extend_from_slice(&data[y * stride..y * stride + (w as usize) * 4]);
        }
        let path = Path::new(&dir).join(format!("{name}.raw"));
        if mode == "save" {
            fs::create_dir_all(&dir).unwrap();
            let mut blob = Vec::with_capacity(8 + packed.len());
            blob.extend_from_slice(&w.to_le_bytes());
            blob.extend_from_slice(&h.to_le_bytes());
            blob.extend_from_slice(&packed);
            fs::write(&path, blob).unwrap();
        } else if mode == "compare" {
            let expected =
                fs::read(&path).unwrap_or_else(|e| panic!("missing golden {}: {e}", path.display()));
            let ew = i32::from_le_bytes(expected[0..4].try_into().unwrap());
            let eh = i32::from_le_bytes(expected[4..8].try_into().unwrap());
            assert_eq!((w, h), (ew, eh), "golden size mismatch for {name}");
            let exp = &expected[8..];
            let mut max_diff = 0u8;
            let mut sum_abs = 0u64;
            let mut sum_sq = 0u64;
            let mut changed = 0usize;
            let px_count = (w * h) as usize;
            for p in 0..px_count {
                let b = p * 4;
                let mut any = false;
                for c in 0..4 {
                    let d = packed[b + c].abs_diff(exp[b + c]);
                    if d > 0 {
                        any = true;
                        max_diff = max_diff.max(d);
                        sum_abs += u64::from(d);
                        sum_sq += u64::from(d) * u64::from(d);
                    }
                }
                if any {
                    changed += 1;
                }
            }
            let ch = (px_count * 4) as f64;
            diffs.push(DiffResult {
                name: name.to_owned(),
                width: w,
                height: h,
                max_channel_diff: max_diff,
                mean_abs_diff: sum_abs as f64 / ch,
                rmse: (sum_sq as f64 / ch).sqrt(),
                pct_changed: (changed as f64 / px_count as f64) * 100.0,
            });
        }
    }

    fn synth_app_pixbuf(size: i32, seed: u8) -> Pixbuf {
        let mut rgba = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                rgba.push(((x as u8).wrapping_mul(5)).wrapping_add(seed));
                rgba.push(((y as u8).wrapping_mul(5)).wrapping_add(seed));
                rgba.push(215);
                rgba.push(255);
            }
        }
        Pixbuf::from_bytes(
            &glib::Bytes::from_owned(rgba),
            Colorspace::Rgb,
            true,
            8,
            size,
            size,
            size * 4,
        )
    }

    fn sample_items_with_icons(n: usize) -> Vec<Item> {
        (0..n)
            .map(|i| Item {
                label: format!("App Item {i}"),
                icon: Icon::App,
                pixbuf: Some(synth_app_pixbuf(48, (i as u8) * 19)),
                monochrome_icon: false,
                accent: None,
                active: i == 0,
                mark: None,
            })
            .collect()
    }

    fn clear_surface(cr: &Context) {
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        cr.paint().unwrap();
        cr.set_operator(cairo::Operator::Over);
    }

    const W: f64 = 960.0;
    const H: f64 = 800.0;

    /// A picker on a surface: the ring of the home menu, or a grid of files.
    struct Stage {
        motion: Motion,
        geom: Geometry,
        scale: f64,
        boxed: bool,
        selected: Option<usize>,
        surface: ImageSurface,
    }

    impl Stage {
        fn new(scale: f64) -> Self {
            let mut motion = Motion::default();
            motion.update(sample_items_with_icons(7), None, false);
            let (w, h) = (W * scale, H * scale);
            Self {
                motion,
                geom: Geometry::new_scaled(w, h, w * 0.5, h * 0.5, scale),
                scale,
                boxed: false,
                selected: None,
                surface: ImageSurface::create(Format::ARgb32, w as i32, h as i32).unwrap(),
            }
        }

        fn bounds(&self, at_rest: bool) -> Option<Bounds> {
            let (size, anchor) = (
                (W * self.scale, H * self.scale),
                (W * self.scale * 0.5, H * self.scale * 0.5),
            );
            let shown = if at_rest { self.boxed } else { self.boxed || self.motion.panel_mix() > 0.001 };
            let make = if at_rest { Bounds::at_rest } else { Bounds::new_scaled_with_options };
            shown.then(|| make(size, anchor, false, &self.motion, INPUT_H, self.scale, false))
        }

        fn guide(&mut self) {
            let target = self
                .bounds(true)
                .map_or_else(|| ring_target(&self.geom, &self.motion), |b| b.glass_target());
            self.motion.guide_glass(target, true);
        }

        fn set_box(&mut self, boxed: bool) {
            self.boxed = boxed;
            self.motion.set_box(boxed);
            let count = if boxed { 12 } else { 7 };
            self.motion.update(sample_items_with_icons(count), None, true);
            self.guide();
        }

        fn select(&mut self, selected: Option<usize>) {
            self.selected = selected;
            self.motion.select(selected);
        }

        fn draw(&mut self) -> Region {
            let palette = Palette::default();
            let cr = Context::new(&self.surface).unwrap();
            clear_surface(&cr);
            let count = if self.boxed { 12 } else { 7 };
            let view = View {
                motion: &self.motion,
                palette: &palette,
                count,
                pressed: None,
                title: if self.boxed { "Files" } else { "" },
                query: "",
                suggestion: "",
                status: "",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 60,
                blur: true,
                blur_available: true,
                loading_accent: Some(palette.accent_files),
                focus_item_accent: !self.boxed,
                staging_badge: None,
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            let grid = GridState {
                first: 0,
                total: count,
                selected: self.selected,
                shortcuts: false,
                dragging_thumb: false,
            };
            let bounds = self.bounds(false);
            let base = bounds.map_or_else(|| self.geom.damage_rect(&self.motion), |b| b.damage_rect());
            let panel = |cr: &Context, b: Bounds| draw_explorer(cr, b, &view, &grid);
            draw_picker(
                &cr,
                &self.geom,
                &view,
                self.surface.width(),
                Some(base),
                bounds,
                &panel,
            )
            .unwrap()
        }

        /// Run until everything rests, handing out every frame and its drawing time.
        fn run(&mut self, what: &str, mut each: impl FnMut(&str, &mut Self, &Region, f64)) {
            for frame in 0..500 {
                let moving = self.motion.advance(1.0 / 144.0);
                if !self.motion.glass_closed() {
                    self.guide();
                }
                let started = Instant::now();
                let region = self.draw();
                each(what, self, &region, started.elapsed().as_secs_f64() * 1000.0);
                if !moving {
                    return;
                }
                assert!(frame < 499, "{what} never came to rest");
            }
        }
    }

    /// Open, sweep the highlight around, change to a grid and back, close.
    fn lens_frames(scale: f64, mut each: impl FnMut(&str, &mut Stage, &Region, f64)) {
        let mut stage = Stage::new(scale);
        stage.motion.open(None);
        stage.guide();
        stage.run("open", &mut each);
        for sector in [1, 2, 4, 0] {
            stage.select(Some(sector));
            stage.run("hover", &mut each);
        }
        stage.set_box(true);
        stage.run("ring to grid", &mut each);
        stage.set_box(false);
        stage.run("grid to ring", &mut each);
        let target = ring_target(&stage.geom, &stage.motion);
        stage.motion.close(target, None, true);
        stage.run("close", &mut each);
        assert!(stage.motion.glass_closed());
    }

    #[test]
    fn moving_glass_hands_over_to_the_resting_picker_without_a_visible_step() {
        for scale in [1.0, 1.2] {
            let mut previous: Option<(bool, Vec<u8>)> = None;
            let mut handovers = 0;
            lens_frames(scale, |what, stage, _, _| {
                let moves = stage.motion.glass_pose().is_some() || stage.motion.wedge().is_some();
                let pixels = stage.surface.data().unwrap().to_vec();
                if let Some((moved, before)) = &previous
                    && *moved
                    && !moves
                {
                    let step = before.iter().zip(&pixels).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                    assert!(step <= 40, "{what} at {scale}x jumps by {step} when it comes to rest");
                    handovers += 1;
                }
                previous = Some((moves, pixels));
            });
            assert!(handovers >= 6, "{handovers}");
        }
    }

    #[test]
    fn blur_follows_the_moving_glass() {
        let mut checked = 0;
        lens_frames(1.2, |what, stage, region, _| {
            let Some(pose) = stage.motion.glass_pose().filter(|pose| pose.opacity > 0.999) else {
                return;
            };
            checked += 1;
            // Captions blur their own capsules, so look only at the glass on its own.
            if checked % 4 != 0 || pose.caption_alpha * (1.0 - stage.motion.panel_mix()) > 0.004 {
                return;
            }
            let stride = stage.surface.stride() as usize;
            let data = stage.surface.data().unwrap();
            let (cx, cy) = pose.center();
            let half = (pose.shape.width * pose.unit * 0.5, pose.shape.height * pose.unit * 0.5);
            for y in ((cy - half.1) as i32..(cy + half.1) as i32).step_by(3) {
                for x in ((cx - half.0) as i32..(cx + half.0) as i32).step_by(3) {
                    let alpha = data[y as usize * stride + x as usize * 4 + 3];
                    let blurred = region.contains_point(x, y);
                    // The lit hairline alone can reach this far on the pixel just past the outline.
                    assert!(alpha < 205 || blurred, "{what}: glass at {x},{y} has no blur");
                    assert!(alpha > 60 || !blurred, "{what}: blur at {x},{y} has no glass");
                }
            }
        });
        assert!(checked > 100);
    }

    #[test]
    #[ignore]
    fn lens_frame_times() {
        for scale in [1.0, 1.2, 2.0] {
            let mut times: Vec<(String, f64)> = Vec::new();
            for _ in 0..3 {
                lens_frames(scale, |what, _, _, ms| times.push((what.to_owned(), ms)));
            }
            for what in ["open", "hover", "ring to grid", "grid to ring", "close"] {
                let mut of: Vec<f64> = times.iter().filter(|(w, _)| w == what).map(|t| t.1).collect();
                of.sort_by(f64::total_cmp);
                let mean = of.iter().sum::<f64>() / of.len() as f64;
                let at = |share: f64| of[((of.len() - 1) as f64 * share) as usize];
                println!(
                    "scale {scale} {what}: mean {mean:.2} ms, 99% under {:.2} ms, worst {:.2} ms over {} frames",
                    at(0.99),
                    at(1.0),
                    of.len()
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn perf_bench_suite() {
        let palette = Palette::default();
        let mut results = Vec::new();
        let mut diffs = Vec::new();

        for (scale_tag, ui_scale) in [("1x", 1.0_f64), ("1.2x", 1.2_f64), ("2x", 2.0_f64)] {
            let surf = ImageSurface::create(Format::ARgb32, 1920, 1080).unwrap();
            let mut gsurf = ImageSurface::create(Format::ARgb32, 1920, 1080).unwrap();
            let geom = Geometry::new_scaled(1920.0, 1080.0, 960.0, 540.0, ui_scale);

            // 1. ring_opening_spring
            {
                let items = sample_items_with_icons(8);
                let mut gmotion = Motion::default();
                gmotion.update(items.clone(), Some(0), true);
                gmotion.advance(0.04);
                let name = format!("ring_opening_spring_{scale_tag}");
                results.push(run_bench(&name, 10, 180, |i| {
                    let mut m = Motion::default();
                    m.update(items.clone(), Some(0), true);
                    m.advance(0.01 + (i % 10) as f64 * 0.008);
                    let cr = Context::new(&surf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &m,
                        palette: &palette,
                        count: 8,
                        pressed: None,
                        title: "Home",
                        query: "",
                        suggestion: "",
                        status: "Type to search · Esc to close",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: None,
                        focus_item_accent: true,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let reg = draw(&cr, &geom, &view);
                    black_box(reg.num_rectangles());
                }));
                {
                    let cr = Context::new(&gsurf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &gmotion,
                        palette: &palette,
                        count: 8,
                        pressed: None,
                        title: "Home",
                        query: "",
                        suggestion: "",
                        status: "Type to search · Esc to close",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: None,
                        focus_item_accent: true,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let _ = draw(&cr, &geom, &view);
                }
                golden(&name, &mut gsurf, &mut diffs);
            }

            // 2. ring_hover_sweep_8_sectors
            {
                let items = sample_items_with_icons(8);
                let mut motion = Motion::default();
                motion.update(items, Some(0), true);
                motion.advance(10.0);
                let name = format!("ring_hover_sweep_8_sectors_{scale_tag}");
                results.push(run_bench(&name, 15, 250, |i| {
                    motion.select(Some(i % 8));
                    motion.advance(1.0 / 144.0);
                    let cr = Context::new(&surf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &motion,
                        palette: &palette,
                        count: 8,
                        pressed: None,
                        title: "Home",
                        query: "",
                        suggestion: "",
                        status: "Type to search · Esc to close",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: None,
                        focus_item_accent: true,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let reg = draw(&cr, &geom, &view);
                    black_box(reg.num_rectangles());
                }));
                let mut gm = Motion::default();
                gm.update(sample_items_with_icons(8), Some(2), false);
                {
                    let cr = Context::new(&gsurf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &gm,
                        palette: &palette,
                        count: 8,
                        pressed: None,
                        title: "Home",
                        query: "",
                        suggestion: "",
                        status: "Type to search · Esc to close",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: None,
                        focus_item_accent: true,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let _ = draw(&cr, &geom, &view);
                }
                golden(&name, &mut gsurf, &mut diffs);
            }

            // 3. explorer_box_12_items_query_drives
            {
                let items = sample_items_with_icons(12);
                let mut motion = Motion::default();
                motion.set_box(true);
                motion.set_query_bar(true, false);
                motion.update(items, Some(0), false);
                let bounds = Bounds::new_scaled_with_input_height((1920.0, 1080.0), (960.0, 540.0), false, &motion, INPUT_H, ui_scale);
                let drives = [
                    DriveChip {
                        label: "NVMe System",
                        icon: Icon::HardDrive,
                        mounted: true,
                        hovered: false,
                        pressed: false,
                    },
                    DriveChip {
                        label: "Backup USB",
                        icon: Icon::UsbDrive,
                        mounted: true,
                        hovered: true,
                        pressed: false,
                    },
                ];
                let grid = GridState {
                    first: 0,
                    total: 36,
                    selected: Some(2),
                    shortcuts: true,
                    dragging_thumb: false,
                };
                let name = format!("explorer_box_12_items_query_drives_{scale_tag}");
                results.push(run_bench(&name, 15, 220, |i| {
                    motion.select(Some(i % 12));
                    motion.advance(1.0 / 144.0);
                    let cr = Context::new(&surf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        favorites: Default::default(),
                        motion: &motion,
                        palette: &palette,
                        count: 12,
                        pressed: None,
                        title: "Applications",
                        query: "term",
                        suggestion: "",
                        status: "12 matching items",
                        page: Some((1, 3)),
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: Some(palette.accent_apps),
                        focus_item_accent: true,
                        staging_badge: None,
                        progress: None,
                        drives: &drives,
                    };
                    let reg = draw_explorer(&cr, bounds, &view, &grid).unwrap();
                    black_box(reg.num_rectangles());
                }));
                let mut gm = Motion::default();
                gm.set_box(true);
                gm.set_query_bar(true, false);
                gm.update(sample_items_with_icons(12), Some(2), false);
                {
                    let cr = Context::new(&gsurf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        favorites: Default::default(),
                        motion: &gm,
                        palette: &palette,
                        count: 12,
                        pressed: None,
                        title: "Applications",
                        query: "term",
                        suggestion: "",
                        status: "12 matching items",
                        page: Some((1, 3)),
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: Some(palette.accent_apps),
                        focus_item_accent: true,
                        staging_badge: None,
                        progress: None,
                        drives: &drives,
                    };
                    let _ = draw_explorer(&cr, bounds, &view, &grid).unwrap();
                }
                golden(&name, &mut gsurf, &mut diffs);
            }

            // 5. circle_view_scrollable_card
            {
                let mut long_md = String::new();
                for i in 0..24 {
                    long_md.push_str(&format!("- Item number **{i}** with extra details and `inline` formatting\n"));
                }
                let mut long_cfg: CircleConfig = serde_json::from_str(r#"{ "size": 400 }"#).unwrap();
                long_cfg.text = Some(long_md);
                long_cfg.blocks.push(CircleBlock::Button {
                    label: "Bottom Action".into(),
                    icon: None,
                    action: Some(Box::new(Action::Command("true".into()))),
                    right_click: None,
                    style: ButtonStyle::Primary,
                    accent: None,
                    full_width: false,
                    margin: None,
                });
                let blocks = long_cfg.expand_blocks(Path::new("."));
                let mut state = CircleViewState::new(
                    "Circle View".into(),
                    long_cfg,
                    blocks,
                    HashMap::new(),
                    true,
                    palette.accent_custom,
                );
                let mut motion = Motion::default();
                motion.set_circle(true, 400.0);
                motion.update(vec![], None, false);
                let bounds = Bounds::new_scaled_with_input_height((1920.0, 1080.0), (960.0, 540.0), false, &motion, INPUT_H, ui_scale);
                let view = View {
                    motion: &motion,
                    palette: &palette,
                    count: 0,
                    pressed: None,
                    title: "Circle View",
                    query: "",
                    suggestion: "",
                    status: "",
                    page: None,
                    high_contrast: false,
                    solid: false,
                    translucency: 70,
                    blur: true,
                    blur_available: true,
                    loading_accent: Some(palette.accent_custom),
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: None,
                    drives: &[],
                    favorites: Default::default(),
                };
                let name = format!("circle_view_scrollable_card_{scale_tag}");
                results.push(run_bench(&name, 10, 180, |i| {
                    state.scroll_y = ((i % 40) as f64) * 3.0;
                    let cr = Context::new(&surf).unwrap();
                    clear_surface(&cr);
                    let reg = draw_circle(&cr, bounds, &view, &mut state, Some("F1")).unwrap();
                    black_box(reg.num_rectangles());
                }));
                state.scroll_y = 24.0;
                {
                    let cr = Context::new(&gsurf).unwrap();
                    clear_surface(&cr);
                    let _ = draw_circle(&cr, bounds, &view, &mut state, Some("F1")).unwrap();
                }
                golden(&name, &mut gsurf, &mut diffs);
            }

            // 6. loading_ring_3d_spin
            {
                let mut motion = Motion::default();
                motion.update(sample_items_with_icons(6), Some(0), false);
                motion.set_loading(true, true);
                motion.advance(0.15);
                let name = format!("loading_ring_3d_spin_{scale_tag}");
                results.push(run_bench(&name, 10, 180, |_| {
                    motion.advance(1.0 / 144.0);
                    let cr = Context::new(&surf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &motion,
                        palette: &palette,
                        count: 6,
                        pressed: None,
                        title: "Bluetooth",
                        query: "",
                        suggestion: "",
                        status: "Scanning devices…",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: Some(palette.accent_bluetooth),
                        focus_item_accent: false,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let reg = draw(&cr, &geom, &view);
                    black_box(reg.num_rectangles());
                }));
                let mut gm = Motion::default();
                gm.update(sample_items_with_icons(6), Some(0), false);
                gm.set_loading(true, true);
                gm.advance(0.18);
                {
                    let cr = Context::new(&gsurf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &gm,
                        palette: &palette,
                        count: 6,
                        pressed: None,
                        title: "Bluetooth",
                        query: "",
                        suggestion: "",
                        status: "Scanning devices…",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: Some(palette.accent_bluetooth),
                        focus_item_accent: false,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let _ = draw(&cr, &geom, &view);
                }
                golden(&name, &mut gsurf, &mut diffs);
            }

            // 7. translucency_slider_drag
            {
                let mut motion = Motion::default();
                motion.set_input(true);
                motion.update(vec![], None, false);
                let bounds = Bounds::new_scaled_with_input_height((1920.0, 1080.0), (960.0, 540.0), false, &motion, SLIDER_INPUT_H, ui_scale);
                let mut slider = SliderState::new(SliderField::Translucency, 70, true, palette.accent_custom);
                let name = format!("translucency_slider_drag_{scale_tag}");
                results.push(run_bench(&name, 15, 220, |i| {
                    let v = 30 + (i % 60) as u8;
                    slider.set_dragged(v, f64::from(v), 0.0, false);
                    let cr = Context::new(&surf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &motion,
                        palette: &palette,
                        count: 0,
                        pressed: None,
                        title: "Translucency",
                        query: "",
                        suggestion: "",
                        status: "",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: v,
                        blur: true,
                        blur_available: true,
                        loading_accent: Some(palette.accent_custom),
                        focus_item_accent: false,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let reg = draw_slider(&cr, bounds, &view, &slider).unwrap();
                    black_box(reg.num_rectangles());
                }));
                slider.set_dragged(70, 70.0, 0.0, false);
                {
                    let cr = Context::new(&gsurf).unwrap();
                    clear_surface(&cr);
                    let view = View {
                        motion: &motion,
                        palette: &palette,
                        count: 0,
                        pressed: None,
                        title: "Translucency",
                        query: "",
                        suggestion: "",
                        status: "",
                        page: None,
                        high_contrast: false,
                        solid: false,
                        translucency: 70,
                        blur: true,
                        blur_available: true,
                        loading_accent: Some(palette.accent_custom),
                        focus_item_accent: false,
                        staging_badge: None,
                        progress: None,
                        drives: &[],
                        favorites: Default::default(),
                    };
                    let _ = draw_slider(&cr, bounds, &view, &slider).unwrap();
                }
                golden(&name, &mut gsurf, &mut diffs);
            }
        }

        // Micro-benches: config_load_startup, apps_list_startup, files_entries_history
        {
            let tmp_dir = std::env::temp_dir().join(format!("recircles-bench-cfg-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp_dir);
            fs::create_dir_all(tmp_dir.join("themes")).unwrap();
            let store = ConfigStore::from_dir(tmp_dir.clone());
            let _ = store.generate_default_config(true).unwrap();
            results.push(run_bench("config_load_startup", 10, 200, |_| {
                let cfg = store.load_config().unwrap();
                black_box(cfg.appearance.translucency);
            }));
            let _ = fs::remove_dir_all(&tmp_dir);

            results.push(run_bench("apps_list_startup", 2, 20, |_| {
                let list = crate::apps::list().unwrap();
                black_box(list.len());
            }));

            let hist_dir = std::env::temp_dir().join(format!("recircles-bench-hist-{}", std::process::id()));
            let _ = fs::remove_dir_all(&hist_dir);
            let hist = crate::history::History::from_dir(hist_dir.clone()).unwrap();
            let files_dir = std::env::temp_dir().join(format!("recircles-bench-files-{}", std::process::id()));
            let _ = fs::remove_dir_all(&files_dir);
            fs::create_dir_all(&files_dir).unwrap();
            for i in 0..64 {
                fs::write(files_dir.join(format!("item_{i:02}.txt")), b"bench").unwrap();
            }
            let files_query = format!("{}/", files_dir.display());
            let files_cfg = FilesConfig::default();
            results.push(run_bench("files_entries_history", 10, 100, |_| {
                let items = crate::files::entries(&files_query, &hist, &files_cfg).unwrap();
                black_box(items.len());
            }));
            let _ = fs::remove_dir_all(&files_dir);
            let _ = fs::remove_dir_all(&hist_dir);
        }

        let mut json = String::from("{\n  \"project\": \"ReCircles\",\n  \"benchmarks\": [\n");
        for (i, r) in results.iter().enumerate() {
            let fps_med = if r.median_us > 0.0 { 1_000_000.0 / r.median_us } else { 0.0 };
            println!(
                "BENCH ReCircles {} iters={} mean={:.2}us median={:.2}us p95={:.2}us p99={:.2}us fps_med={:.1}",
                r.name, r.iters, r.mean_us, r.median_us, r.p95_us, r.p99_us, fps_med
            );
            if i > 0 {
                json.push_str(",\n");
            }
            json.push_str(&format!(
                "    {{\"name\":\"{}\",\"iters\":{},\"mean_us\":{:.3},\"median_us\":{:.3},\"p95_us\":{:.3},\"p99_us\":{:.3},\"min_us\":{:.3}}}",
                r.name, r.iters, r.mean_us, r.median_us, r.p95_us, r.p99_us, r.min_us
            ));
        }
        json.push_str("\n  ],\n  \"golden_diffs\": [\n");
        for (i, d) in diffs.iter().enumerate() {
            println!(
                "GOLDEN ReCircles {} {}x{} max_diff={} mean_abs={:.4} rmse={:.4} pct_changed={:.3}%",
                d.name, d.width, d.height, d.max_channel_diff, d.mean_abs_diff, d.rmse, d.pct_changed
            );
            if i > 0 {
                json.push_str(",\n");
            }
            json.push_str(&format!(
                "    {{\"name\":\"{}\",\"width\":{},\"height\":{},\"max_channel_diff\":{},\"mean_abs_diff\":{:.6},\"rmse\":{:.6},\"pct_changed\":{:.4}}}",
                d.name, d.width, d.height, d.max_channel_diff, d.mean_abs_diff, d.rmse, d.pct_changed
            ));
        }
        json.push_str("\n  ]\n}\n");
        if let Ok(out) = std::env::var("PERF_BENCH_OUT") {
            if let Some(p) = Path::new(&out).parent() {
                fs::create_dir_all(p).unwrap();
            }
            fs::write(&out, json).unwrap();
        }
    }
}
