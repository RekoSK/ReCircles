//! Circular rich-text & widget view: recursive layout engine, smooth scroll &
//! curved arc scrollbar, interactive glass buttons, and Cairo/Pango rendering.
use super::explorer::{
    Bounds, CELL_W, LEFT, LIST_FOOTER, LIST_ROW_H, LIST_W, draw_box_glass, draw_box_shadow,
    draw_cached_label, draw_hole_rim, draw_outer_rim, draw_panel_progress_bubble,
    draw_settled_box_shell_cached, draw_settled_circle_shell_cached, draw_soft_divider, lerp,
    rubberband, smoothstep,
};
use super::*;
use crate::circle::{
    ButtonStyle, CircleBlock, CircleConfig, Edges, FontWeight, ImageFit, ListItem, MarkupMode,
    ProgressStyle, StatLayout, TextAlign, VerticalAlign, to_pango_markup,
};
use crate::config::Action;
use crate::menu::LIST_ROWS;
use gtk::cairo::{LinearGradient, Matrix, SurfacePattern};
use gtk::pango::Style as FontStyle;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, TAU};
use std::hash::{Hash, Hasher};

const ARC_SCROLL_HALF_SPAN: f64 = 0.50;
const POLE_FADE_HEIGHT: f64 = 24.0;
const CIRCLE_CONTENT_WIDTH_RATIO: f64 = 0.68;
const CIRCLE_POLE_PAD_RATIO: f64 = 0.145;

#[derive(Clone, Copy, Debug)]
struct Spring1D {
    value: f64,
    velocity: f64,
    goal: f64,
}

impl Spring1D {
    fn at(value: f64) -> Self {
        Self {
            value,
            velocity: 0.0,
            goal: value,
        }
    }

    fn advance_critical(&mut self, dt: f64, omega: f64) -> bool {
        let offset = self.value - self.goal;
        let slope = self.velocity + omega * offset;
        let decay = (-omega * dt).exp();
        self.value = self.goal + decay * (offset + slope * dt);
        self.velocity = decay * (self.velocity - omega * slope * dt);
        if (self.value - self.goal).abs() < 0.001 && self.velocity.abs() < 0.02 {
            *self = Self::at(self.goal);
            return false;
        }
        true
    }
}

#[derive(Clone)]
pub struct CircleButtonHit {
    pub index: usize,
    pub label: String,
    pub rect: (f64, f64, f64, f64),
    pub action: Option<Action>,
    pub right_click: Option<Action>,
    focus: Spring1D,
}

impl CircleButtonHit {
    pub fn action(&self, secondary: bool) -> Option<&Action> {
        if secondary {
            self.right_click.as_ref()
        } else {
            self.action.as_ref()
        }
    }
}

#[derive(Clone)]
enum LaidOutKind {
    Text {
        markup: String,
        font_size: f64,
        weight: FontWeight,
        italic: bool,
        mono: bool,
        align: TextAlign,
        color: Rgb,
        color_alpha: f64,
        line_spacing: f64,
        max_lines: Option<usize>,
        padding: Edges,
        background: Option<(Rgb, f64)>,
        radius: f64,
    },
    Image {
        src: String,
        img_rect: (f64, f64, f64, f64),
        fit: ImageFit,
        radius: f64,
        circle: bool,
        caption: Option<(String, (f64, f64, f64, f64))>,
    },
    Divider {
        color: Rgb,
        color_alpha: f64,
        thickness: f64,
        inset: f64,
    },
    Container {
        background: Option<(Rgb, f64)>,
        radius: f64,
        children: Vec<LaidOutNode>,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        alignments: Vec<TextAlign>,
        col_widths: Vec<f64>,
        header_h: f64,
        row_heights: Vec<f64>,
        striped: bool,
        font_size: f64,
        accent: Rgb,
    },
    Code {
        content: String,
        language: Option<String>,
        font_size: f64,
        text_y_offset: f64,
    },
    Quote {
        markup: String,
        font_size: f64,
        accent: Rgb,
    },
    List {
        items: Vec<LaidOutListItem>,
        font_size: f64,
        accent: Rgb,
    },
    Button {
        button_index: usize,
        label: String,
        icon: Option<String>,
        style: ButtonStyle,
        accent: Rgb,
    },
    ProgressBar {
        fraction: f64,
        label: Option<String>,
        value_text: Option<String>,
        bar_h: f64,
        accent: Rgb,
    },
    ProgressRing {
        fraction: f64,
        ring_diameter: f64,
        thickness: f64,
        value_text: Option<String>,
        label: Option<String>,
        accent: Rgb,
    },
    Badge {
        label: String,
        icon: Option<String>,
        accent: Rgb,
    },
    Stat {
        label: String,
        value: String,
        detail: Option<String>,
        layout: StatLayout,
        accent: Rgb,
    },
}

#[derive(Clone)]
struct LaidOutListItem {
    marker: ListMarker,
    markup: String,
    y: f64,
}

#[derive(Clone)]
enum ListMarker {
    Bullet,
    Number(usize),
    Checkbox(bool),
}

#[derive(Clone)]
struct LaidOutNode {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    kind: LaidOutKind,
}

#[derive(Clone, PartialEq, Eq)]
enum LayoutShapeKey {
    Circle(u64),
    Rect(u64, u64, u64, u64),
}

#[derive(Clone)]
pub struct CircleViewState {
    pub title: String,
    pub config: CircleConfig,
    pub blocks: Vec<CircleBlock>,
    pub images: HashMap<String, Option<Pixbuf>>,
    pub shortcuts: bool,
    pub accent: Rgb,
    pub scroll_y: f64,
    pub scroll_goal: f64,
    scroll_vel: f64,
    overscroll: f64,
    overscroll_vel: f64,
    pub max_scroll: f64,
    pub content_h: f64,
    pub viewport_h: f64,
    pub base_y: f64,
    pub dragging_arc: Option<f64>,
    pub buttons: Vec<CircleButtonHit>,
    pub selected_button: Option<usize>,
    pub pressed_button: Option<usize>,
    nodes: Vec<LaidOutNode>,
    layout_key: Option<(LayoutShapeKey, [u64; 3], String, usize)>,
}

impl CircleViewState {
    pub fn new(
        title: String,
        config: CircleConfig,
        blocks: Vec<CircleBlock>,
        images: HashMap<String, Option<Pixbuf>>,
        shortcuts: bool,
        accent: Rgb,
    ) -> Self {
        let mut state = Self {
            title,
            config,
            blocks,
            images,
            shortcuts,
            accent,
            scroll_y: 0.0,
            scroll_goal: 0.0,
            scroll_vel: 0.0,
            overscroll: 0.0,
            overscroll_vel: 0.0,
            max_scroll: 0.0,
            content_h: 0.0,
            viewport_h: 0.0,
            base_y: 0.0,
            dragging_arc: None,
            buttons: Vec::new(),
            selected_button: None,
            pressed_button: None,
            nodes: Vec::new(),
            layout_key: None,
        };
        // Pre-compute layout at configured diameter so keyboard/hit-testing works immediately.
        let palette = Palette::default();
        state.ensure_layout(state.config.diameter(), &palette);
        state
    }

    pub fn diameter(&self) -> f64 {
        self.config.diameter()
    }

    pub fn ensure_layout(&mut self, diameter: f64, palette: &Palette) {
        self.ensure_layout_frame(LayoutFrame::Circle(diameter), palette);
    }

    pub fn ensure_layout_for_bounds(&mut self, bounds: Bounds, palette: &Palette) {
        if bounds.windowed {
            self.ensure_layout_rect(
                bounds.width,
                bounds.height,
                bounds.header,
                bounds.footer,
                palette,
            );
        } else {
            self.ensure_layout(self.diameter(), palette);
        }
    }

    pub fn ensure_layout_rect(
        &mut self,
        width: f64,
        height: f64,
        header: f64,
        footer: f64,
        palette: &Palette,
    ) {
        self.ensure_layout_frame(
            LayoutFrame::Rect {
                width,
                height,
                header,
                footer,
            },
            palette,
        );
    }

    fn ensure_layout_frame(&mut self, frame: LayoutFrame, palette: &Palette) {
        let font = active_font_family();
        let accent = self
            .config
            .accent
            .as_ref()
            .map_or(self.accent, |c| c.resolve_rgb(palette, self.accent));
        let shape_key = match frame {
            LayoutFrame::Circle(d) => LayoutShapeKey::Circle(d.to_bits()),
            LayoutFrame::Rect {
                width,
                height,
                header,
                footer,
            } => LayoutShapeKey::Rect(
                width.to_bits(),
                height.to_bits(),
                header.to_bits(),
                footer.to_bits(),
            ),
        };
        let key = (shape_key, rgb_bits(accent), font, self.blocks.len());
        if self.layout_key.as_ref() == Some(&key) {
            return;
        }
        let prev_focus: Vec<Spring1D> = self.buttons.iter().map(|b| b.focus).collect();
        let (nodes, buttons, content_h, viewport_h, base_y, max_scroll) = compute_layout(
            frame,
            &self.title,
            &self.config,
            &self.blocks,
            &self.images,
            self.shortcuts,
            palette,
            accent,
        );
        self.nodes = nodes;
        self.buttons = buttons;
        for (i, btn) in self.buttons.iter_mut().enumerate() {
            if let Some(prev) = prev_focus.get(i) {
                btn.focus = *prev;
            }
            btn.focus.goal = f64::from(self.selected_button == Some(i));
        }
        if self
            .selected_button
            .is_some_and(|idx| idx >= self.buttons.len())
        {
            self.selected_button = None;
        }
        if self
            .pressed_button
            .is_some_and(|idx| idx >= self.buttons.len())
        {
            self.pressed_button = None;
        }
        self.content_h = content_h;
        self.viewport_h = viewport_h;
        self.base_y = base_y;
        self.max_scroll = max_scroll;
        self.scroll_goal = self.scroll_goal.clamp(0.0, max_scroll);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
        self.layout_key = Some(key);
    }

    pub fn set_selected_button(&mut self, selected: Option<usize>, reduced_motion: bool) -> bool {
        let next = selected.filter(|&i| i < self.buttons.len());
        let mut changed = self.selected_button != next;
        self.selected_button = next;
        for (i, btn) in self.buttons.iter_mut().enumerate() {
            let goal = f64::from(next == Some(i));
            if btn.focus.goal != goal {
                changed = true;
                btn.focus.goal = goal;
            }
            if reduced_motion {
                btn.focus = Spring1D::at(goal);
            }
        }
        changed
    }

    pub fn cycle_button(&mut self, delta: isize, reduced_motion: bool) -> bool {
        if self.buttons.is_empty() {
            return false;
        }
        let len = self.buttons.len() as isize;
        let next = match self.selected_button {
            Some(i) => (i as isize + delta).rem_euclid(len) as usize,
            None if delta < 0 => (len - 1) as usize,
            None => 0,
        };
        let changed = self.set_selected_button(Some(next), reduced_motion);
        self.ensure_button_visible(next, reduced_motion);
        changed
    }

    pub fn ensure_button_visible(&mut self, idx: usize, reduced_motion: bool) {
        if self.max_scroll <= 0.5 {
            return;
        }
        let Some(btn) = self.buttons.get(idx) else {
            return;
        };
        let (_, by, _, bh) = btn.rect;
        let margin = 18.0;
        let rel_top = by - self.base_y;
        let rel_bot = rel_top + bh;
        let mut goal = self.scroll_goal;
        if rel_top < goal + margin {
            goal = (rel_top - margin).max(0.0);
        } else if rel_bot > goal + self.viewport_h - margin {
            goal = (rel_bot - self.viewport_h + margin).min(self.max_scroll);
        }
        self.scroll_to(goal, reduced_motion);
    }

    pub fn scroll_by(&mut self, delta_px: f64, reduced_motion: bool) -> bool {
        if self.max_scroll <= 0.5 {
            return false;
        }
        let raw = self.scroll_goal + delta_px;
        let clamped = raw.clamp(0.0, self.max_scroll);
        let over = raw - clamped;
        let changed = (clamped - self.scroll_goal).abs() > 1e-3 || over.abs() > 0.5;
        self.scroll_goal = clamped;
        if reduced_motion {
            self.scroll_y = clamped;
            self.scroll_vel = 0.0;
            self.overscroll = 0.0;
            self.overscroll_vel = 0.0;
        } else if over.abs() > 0.5 {
            let damp = rubberband(self.overscroll + over * 0.25, 22.0, 0.55).clamp(-12.0, 12.0);
            self.overscroll = damp;
            self.overscroll_vel = 0.0;
        }
        changed
    }

    pub fn scroll_to(&mut self, target: f64, reduced_motion: bool) -> bool {
        let clamped = target.clamp(0.0, self.max_scroll);
        let changed = (clamped - self.scroll_goal).abs() > 1e-3
            || (clamped - self.scroll_y).abs() > 1e-3;
        self.scroll_goal = clamped;
        if reduced_motion {
            self.scroll_y = clamped;
            self.scroll_vel = 0.0;
            self.overscroll = 0.0;
            self.overscroll_vel = 0.0;
        }
        changed
    }

    pub fn step(&mut self, dt: f64, reduced_motion: bool) -> bool {
        if reduced_motion {
            self.scroll_y = self.scroll_goal;
            self.scroll_vel = 0.0;
            self.overscroll = 0.0;
            self.overscroll_vel = 0.0;
            for btn in &mut self.buttons {
                btn.focus = Spring1D::at(btn.focus.goal);
            }
            return false;
        }
        let mut moving = false;
        if (self.scroll_y - self.scroll_goal).abs() > 0.05 || self.scroll_vel.abs() > 0.2 {
            let mut s = Spring1D {
                value: self.scroll_y,
                velocity: self.scroll_vel,
                goal: self.scroll_goal,
            };
            moving |= s.advance_critical(dt, 24.0);
            self.scroll_y = s.value.clamp(0.0, self.max_scroll);
            self.scroll_vel = s.velocity;
        } else {
            self.scroll_y = self.scroll_goal;
            self.scroll_vel = 0.0;
        }
        if self.overscroll.abs() > 0.05 || self.overscroll_vel.abs() > 0.2 {
            let mut s = Spring1D {
                value: self.overscroll,
                velocity: self.overscroll_vel,
                goal: 0.0,
            };
            moving |= s.advance_critical(dt, 22.0);
            self.overscroll = s.value;
            self.overscroll_vel = s.velocity;
        } else {
            self.overscroll = 0.0;
            self.overscroll_vel = 0.0;
        }
        for btn in &mut self.buttons {
            moving |= btn.focus.advance_critical(dt, 44.0);
        }
        moving
    }

    pub fn is_animating(&self) -> bool {
        (self.scroll_y - self.scroll_goal).abs() > 0.05
            || self.scroll_vel.abs() > 0.2
            || self.overscroll.abs() > 0.05
            || self
                .buttons
                .iter()
                .any(|b| (b.focus.value - b.focus.goal).abs() > 0.002 || b.focus.velocity.abs() > 0.02)
    }

    pub fn hit_button(&self, bounds: Bounds, pos: (f64, f64)) -> Option<usize> {
        if bounds.circle_t < 0.45 {
            return None;
        }
        let (x, y) = bounds.local(pos);
        if bounds.windowed {
            let body_top = bounds.grid_top() + 2.0;
            let body_bot = bounds.height * 0.5 - bounds.footer - 2.0;
            if x.abs() > bounds.width * 0.5 - 6.0 || y < body_top || y > body_bot {
                return None;
            }
        } else {
            let r = bounds.width.min(bounds.height) * 0.5;
            if x.hypot(y) > (r - 4.0) {
                return None;
            }
            if self.max_scroll > 0.5 {
                let pad = self.config.padding_edges();
                let d = r * 2.0;
                let clip_top = -r + (pad.top.max(d * CIRCLE_POLE_PAD_RATIO) - 6.0).max(4.0);
                let clip_bot = r - (pad.bottom.max(d * CIRCLE_POLE_PAD_RATIO) - 6.0).max(4.0);
                if y < clip_top || y > clip_bot {
                    return None;
                }
            }
        }
        let cy = y + self.scroll_y + self.overscroll;
        for btn in &self.buttons {
            let (bx, by, bw, bh) = btn.rect;
            if x >= bx && x <= bx + bw && cy >= by && cy <= by + bh {
                return Some(btn.index);
            }
        }
        None
    }

    fn rect_thumb(&self, bounds: Bounds) -> Option<(f64, f64)> {
        if self.max_scroll <= 0.5 || self.content_h <= 1.0 {
            return None;
        }
        let track_top = bounds.grid_top() + 4.0;
        let track_h = (bounds.height - bounds.header - bounds.footer - 8.0).max(26.0);
        let thumb_h = (track_h * (self.viewport_h / self.content_h)).clamp(26.0, track_h * 0.88);
        let frac = (self.scroll_y / self.max_scroll).clamp(0.0, 1.0);
        let top = track_top + frac * (track_h - thumb_h);
        Some((top, thumb_h))
    }

    fn arc_thumb_angles(&self) -> Option<(f64, f64)> {
        if self.max_scroll <= 0.5 || self.content_h <= 1.0 {
            return None;
        }
        let total_span = ARC_SCROLL_HALF_SPAN * 2.0;
        let thumb_span = (total_span * (self.viewport_h / self.content_h))
            .clamp(0.18, total_span * 0.84);
        let frac = (self.scroll_y / self.max_scroll).clamp(0.0, 1.0);
        let start = -ARC_SCROLL_HALF_SPAN + frac * (total_span - thumb_span);
        Some((start, start + thumb_span))
    }

    pub fn grab_arc_scrollbar(&self, bounds: Bounds, pos: (f64, f64)) -> Option<f64> {
        if bounds.circle_t < 0.90 {
            return None;
        }
        if bounds.windowed {
            let (top, height) = self.rect_thumb(bounds)?;
            let (x, y) = bounds.local(pos);
            let body_top = bounds.grid_top();
            let body_bot = bounds.height * 0.5 - bounds.footer;
            if !(bounds.width * 0.5 - 16.0..=bounds.width * 0.5).contains(&x)
                || !(body_top..=body_bot).contains(&y)
            {
                return None;
            }
            let offset = y - top;
            return Some(if (0.0..=height).contains(&offset) {
                offset
            } else {
                height * 0.5
            });
        }
        let (thumb_start, thumb_end) = self.arc_thumb_angles()?;
        let (x, y) = bounds.local(pos);
        let r = bounds.width.min(bounds.height) * 0.5;
        let track_r = r - 7.5;
        let dist = x.hypot(y);
        if (dist - track_r).abs() > 12.0 {
            return None;
        }
        let angle = y.atan2(x);
        if !(-ARC_SCROLL_HALF_SPAN - 0.08..=ARC_SCROLL_HALF_SPAN + 0.08).contains(&angle) {
            return None;
        }
        if (thumb_start..=thumb_end).contains(&angle) {
            Some(angle - thumb_start)
        } else {
            Some((thumb_end - thumb_start) * 0.5)
        }
    }

    pub fn drag_arc_to(&mut self, bounds: Bounds, pos: (f64, f64), grab_offset: f64, reduced: bool) {
        if bounds.windowed {
            let Some((_, height)) = self.rect_thumb(bounds) else {
                return;
            };
            let track_top = bounds.grid_top() + 4.0;
            let track_h = (bounds.height - bounds.header - bounds.footer - 8.0).max(26.0);
            let avail = (track_h - height).max(1.0);
            let (_, y) = bounds.local(pos);
            let frac = ((y - track_top - grab_offset) / avail).clamp(0.0, 1.0);
            self.scroll_to(frac * self.max_scroll, reduced);
            return;
        }
        let Some((thumb_start, thumb_end)) = self.arc_thumb_angles() else {
            return;
        };
        let thumb_span = thumb_end - thumb_start;
        let avail = (ARC_SCROLL_HALF_SPAN * 2.0 - thumb_span).max(0.001);
        let (x, y) = bounds.local(pos);
        let angle = y.atan2(x).clamp(-ARC_SCROLL_HALF_SPAN, ARC_SCROLL_HALF_SPAN);
        let frac = ((angle - grab_offset + ARC_SCROLL_HALF_SPAN) / avail).clamp(0.0, 1.0);
        self.scroll_to(frac * self.max_scroll, reduced);
    }
}

fn scratch_context() -> Context {
    thread_local! {
        static SURF: ImageSurface = ImageSurface::create(Format::ARgb32, 1, 1).expect("scratch surface");
    }
    SURF.with(|s| Context::new(s).expect("scratch context"))
}

#[allow(clippy::too_many_arguments)]
fn make_pango_layout(
    cr: &Context,
    markup: &str,
    size: f64,
    weight: FontWeight,
    italic: bool,
    mono: bool,
    align: TextAlign,
    line_spacing: f64,
    max_width: f64,
    max_lines: Option<usize>,
) -> gtk::pango::Layout {
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = FontDescription::new();
    let family = if mono {
        "Monospace".to_owned()
    } else {
        active_font_family()
    };
    font.set_family(&family);
    font.set_weight(match weight {
        FontWeight::Normal => Weight::Normal,
        FontWeight::Medium => Weight::Medium,
        FontWeight::Semibold => Weight::Semibold,
        FontWeight::Bold => Weight::Bold,
    });
    if italic {
        font.set_style(FontStyle::Italic);
    }
    font.set_absolute_size(size * f64::from(SCALE));
    layout.set_font_description(Some(&font));
    super::with_default_text_attrs(|attrs| layout.set_attributes(Some(attrs)));
    layout.set_wrap(WrapMode::WordChar);
    layout.set_spacing((line_spacing.max(0.0) * f64::from(SCALE)).round() as i32);
    layout.set_alignment(match align {
        TextAlign::Left => Alignment::Left,
        TextAlign::Center => Alignment::Center,
        TextAlign::Right => Alignment::Right,
    });
    if max_width > 0.0 {
        layout.set_width((max_width * f64::from(SCALE)).round() as i32);
    }
    if let Some(lines) = max_lines
        && lines > 0
    {
        layout.set_height(-(lines as i32));
        layout.set_ellipsize(EllipsizeMode::End);
    }
    layout.set_markup(markup);
    layout
}

#[allow(clippy::too_many_arguments)]
fn measure_markup(
    cr: &Context,
    markup: &str,
    size: f64,
    weight: FontWeight,
    italic: bool,
    mono: bool,
    align: TextAlign,
    line_spacing: f64,
    max_width: f64,
    max_lines: Option<usize>,
) -> (f64, f64) {
    let layout = make_pango_layout(
        cr,
        markup,
        size,
        weight,
        italic,
        mono,
        align,
        line_spacing,
        max_width,
        max_lines,
    );
    let (w, h) = layout.pixel_size();
    (f64::from(w), f64::from(h))
}

struct LayoutEnv<'a> {
    cr: &'a Context,
    config: &'a CircleConfig,
    images: &'a HashMap<String, Option<Pixbuf>>,
    shortcuts: bool,
    palette: &'a Palette,
    accent: Rgb,
    text_color: Rgb,
    text_alpha: f64,
    buttons: Vec<CircleButtonHit>,
}

#[derive(Clone, Copy)]
enum LayoutFrame {
    Circle(f64),
    Rect {
        width: f64,
        height: f64,
        header: f64,
        footer: f64,
    },
}

#[allow(clippy::too_many_arguments)]
fn compute_layout(
    frame: LayoutFrame,
    title: &str,
    config: &CircleConfig,
    blocks: &[CircleBlock],
    images: &HashMap<String, Option<Pixbuf>>,
    shortcuts: bool,
    palette: &Palette,
    accent: Rgb,
) -> (Vec<LaidOutNode>, Vec<CircleButtonHit>, f64, f64, f64, f64) {
    let cr = scratch_context();
    let pad = config.padding_edges();
    let (col_w, viewport_h, include_title) = match frame {
        LayoutFrame::Circle(diameter) => {
            let top_pad = pad.top.max(diameter * CIRCLE_POLE_PAD_RATIO);
            let bot_pad = pad.bottom.max(diameter * CIRCLE_POLE_PAD_RATIO);
            let col_w = (diameter * CIRCLE_CONTENT_WIDTH_RATIO - pad.horizontal())
                .clamp(120.0, (diameter - 28.0).max(120.0));
            let viewport_h = (diameter - top_pad - bot_pad).max(80.0);
            (col_w, viewport_h, config.show_title() && !title.trim().is_empty())
        }
        LayoutFrame::Rect {
            width,
            height,
            header,
            footer,
        } => {
            let col_w = (width - 44.0 - pad.horizontal()).max(140.0);
            let body_h = (height - header - footer - 20.0).max(60.0);
            let viewport_h = (body_h - pad.vertical()).max(60.0);
            (col_w, viewport_h, false)
        }
    };

    let (text_color, text_alpha) = config
        .text_color
        .as_ref()
        .map_or((palette.text_primary, 1.0), |c| c.resolve_rgba(palette, accent));

    let mut env = LayoutEnv {
        cr: &cr,
        config,
        images,
        shortcuts,
        palette,
        accent,
        text_color,
        text_alpha,
        buttons: Vec::new(),
    };

    let mut items_to_layout: Vec<CircleBlock> = Vec::with_capacity(blocks.len() + 2);
    if include_title {
        items_to_layout.push(CircleBlock::Text {
            content: title.to_owned(),
            size: Some(16.5),
            weight: Some(FontWeight::Bold),
            italic: false,
            mono: false,
            align: Some(config.default_align()),
            color: None,
            line_spacing: Some(2.0),
            max_lines: Some(2),
            markup: Some(MarkupMode::Plain),
            margin: Some(Edges {
                top: 0.0,
                right: 0.0,
                bottom: 2.0,
                left: 0.0,
            }),
            padding: None,
            background: None,
            radius: None,
        });
        if !blocks.is_empty() {
            items_to_layout.push(CircleBlock::Divider {
                color: None,
                thickness: Some(1.0),
                inset: Some(28.0),
                margin: Some(Edges {
                    top: 0.0,
                    right: 0.0,
                    bottom: 2.0,
                    left: 0.0,
                }),
            });
        }
    }
    items_to_layout.extend_from_slice(blocks);

    let gap = config.block_spacing();
    let default_align = config.default_align();
    let mut nodes = Vec::new();
    let mut cur_y = 0.0;
    for (idx, block) in items_to_layout.iter().enumerate() {
        let margin = block_margin(block);
        if idx > 0 {
            cur_y += gap;
        }
        cur_y += margin.top;
        let inner_w = (col_w - margin.horizontal()).max(40.0);
        let (mut node, h) = layout_block(&mut env, block, -col_w * 0.5 + margin.left, cur_y, inner_w, default_align);
        if let Some(n) = node.take() {
            nodes.push(n);
        }
        cur_y += h + margin.bottom;
    }

    let content_h = cur_y.max(0.0);
    let (base_y, max_scroll) = match frame {
        LayoutFrame::Circle(diameter) => {
            let top_pad = pad.top.max(diameter * CIRCLE_POLE_PAD_RATIO);
            if content_h <= viewport_h {
                (-content_h * 0.5, 0.0)
            } else {
                (-diameter * 0.5 + top_pad, content_h - viewport_h)
            }
        }
        LayoutFrame::Rect {
            height,
            header,
            ..
        } => {
            let body_top = -height * 0.5 + header + 10.0;
            if content_h <= viewport_h {
                (body_top + pad.top + (viewport_h - content_h) * 0.5, 0.0)
            } else {
                (body_top + pad.top, content_h - viewport_h)
            }
        }
    };

    for node in &mut nodes {
        offset_node_y(node, base_y);
    }
    for btn in &mut env.buttons {
        btn.rect.1 += base_y;
    }

    (nodes, env.buttons, content_h, viewport_h, base_y, max_scroll)
}

fn offset_node_y(node: &mut LaidOutNode, dy: f64) {
    offset_node_xy(node, 0.0, dy);
}

fn offset_node_xy(node: &mut LaidOutNode, dx: f64, dy: f64) {
    node.x += dx;
    node.y += dy;
    match &mut node.kind {
        LaidOutKind::Container { children, .. } => {
            for c in children {
                offset_node_xy(c, dx, dy);
            }
        }
        LaidOutKind::Image {
            img_rect, caption, ..
        } => {
            img_rect.0 += dx;
            img_rect.1 += dy;
            if let Some((_, cap_rect)) = caption {
                cap_rect.0 += dx;
                cap_rect.1 += dy;
            }
        }
        _ => {}
    }
}

fn block_margin(block: &CircleBlock) -> Edges {
    match block {
        CircleBlock::Text { margin, .. }
        | CircleBlock::Markdown { margin, .. }
        | CircleBlock::Image { margin, .. }
        | CircleBlock::Divider { margin, .. }
        | CircleBlock::Row { margin, .. }
        | CircleBlock::Column { margin, .. }
        | CircleBlock::Table { margin, .. }
        | CircleBlock::Code { margin, .. }
        | CircleBlock::Quote { margin, .. }
        | CircleBlock::List { margin, .. }
        | CircleBlock::Button { margin, .. }
        | CircleBlock::Progress { margin, .. }
        | CircleBlock::Badge { margin, .. }
        | CircleBlock::Stat { margin, .. } => margin.map_or(Edges::default(), Edges::clamped),
        CircleBlock::Spacer { .. } => Edges::default(),
    }
}

fn intrinsic_row_item_width(env: &LayoutEnv<'_>, block: &CircleBlock, max_w: f64) -> Option<f64> {
    match block {
        CircleBlock::Spacer { size, width } => Some(width.or(*size).unwrap_or(10.0).clamp(0.0, max_w)),
        CircleBlock::Badge { label, icon, .. } => {
            let markup = to_pango_markup(label, MarkupMode::Plain, env.accent);
            let (tw, _) = measure_markup(
                env.cr,
                &markup,
                11.5,
                FontWeight::Semibold,
                false,
                false,
                TextAlign::Center,
                0.0,
                0.0,
                Some(1),
            );
            let icon_w = if icon.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                18.0
            } else {
                0.0
            };
            Some((tw + 20.0 + icon_w).min(max_w))
        }
        CircleBlock::Button {
            label,
            icon,
            full_width,
            ..
        } => {
            if *full_width {
                return None;
            }
            let markup = to_pango_markup(label, MarkupMode::Plain, env.accent);
            let (tw, _) = measure_markup(
                env.cr,
                &markup,
                12.5,
                FontWeight::Semibold,
                false,
                false,
                TextAlign::Center,
                0.0,
                0.0,
                Some(1),
            );
            let icon_w = if icon.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                20.0
            } else {
                0.0
            };
            let badge_w = if env.shortcuts && env.buttons.len() < 9 {
                24.0
            } else {
                0.0
            };
            Some((tw + 28.0 + icon_w + badge_w).clamp(72.0, max_w))
        }
        CircleBlock::Progress {
            style: ProgressStyle::Ring,
            size,
            label,
            ..
        } => {
            let d = size.filter(|v| v.is_finite()).unwrap_or(64.0).clamp(36.0, 140.0);
            let lbl_w = label
                .as_deref()
                .map(|l| {
                    let m = to_pango_markup(l, MarkupMode::Plain, env.accent);
                    measure_markup(env.cr, &m, 11.0, FontWeight::Medium, false, false, TextAlign::Center, 0.0, 0.0, Some(1)).0
                })
                .unwrap_or(0.0);
            Some(d.max(lbl_w + 6.0).min(max_w))
        }
        CircleBlock::Image {
            src,
            width,
            height,
            circle,
            ..
        } => {
            let (iw, _) = resolve_image_dims(env.images, src, *width, *height, *circle, max_w);
            Some(iw.min(max_w))
        }
        _ => None,
    }
}

fn resolve_image_dims(
    images: &HashMap<String, Option<Pixbuf>>,
    src: &str,
    req_w: Option<f64>,
    req_h: Option<f64>,
    circle: bool,
    max_w: f64,
) -> (f64, f64) {
    let nat = images
        .get(src)
        .and_then(|o| o.as_ref())
        .map(|pb| (f64::from(pb.width().max(1)), f64::from(pb.height().max(1))));
    let (mut w, mut h) = match (req_w, req_h, nat) {
        (Some(rw), Some(rh), _) => (rw, rh),
        (Some(rw), None, Some((nw, nh))) => (rw, rw * (nh / nw)),
        (None, Some(rh), Some((nw, nh))) => (rh * (nw / nh), rh),
        (Some(rw), None, None) => (rw, rw),
        (None, Some(rh), None) => (rh, rh),
        (None, None, Some((nw, nh))) => {
            let scale = (max_w.min(180.0) / nw).min(120.0 / nh).min(1.0);
            (nw * scale, nh * scale)
        }
        (None, None, None) => (56.0, 56.0),
    };
    if circle {
        let s = w.min(h);
        w = s;
        h = s;
    }
    w = if w.is_finite() { w.clamp(16.0, max_w) } else { 56.0 };
    h = if h.is_finite() { h.clamp(16.0, 260.0) } else { 56.0 };
    (w, h)
}

fn layout_block(
    env: &mut LayoutEnv<'_>,
    block: &CircleBlock,
    x: f64,
    y: f64,
    avail_w: f64,
    default_align: TextAlign,
) -> (Option<LaidOutNode>, f64) {
    match block {
        CircleBlock::Spacer { size, .. } => {
            let h = size.filter(|v| v.is_finite()).unwrap_or(12.0).clamp(0.0, 160.0);
            (None, h)
        }
        CircleBlock::Divider {
            color,
            thickness,
            inset,
            ..
        } => {
            let thick = thickness.filter(|v| v.is_finite()).unwrap_or(1.0).clamp(0.5, 4.0);
            let inset_px = inset.filter(|v| v.is_finite()).unwrap_or(12.0).clamp(0.0, avail_w * 0.4);
            let (col, col_a) = color
                .as_ref()
                .map_or((env.palette.divider, 0.22), |c| {
                    let (rgb, a) = c.resolve_rgba(env.palette, env.accent);
                    (rgb, a * 0.55)
                });
            let h = (thick + 4.0).max(5.0);
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h,
                    kind: LaidOutKind::Divider {
                        color: col,
                        color_alpha: col_a,
                        thickness: thick,
                        inset: inset_px,
                    },
                }),
                h,
            )
        }
        CircleBlock::Text {
            content,
            size,
            weight,
            italic,
            mono,
            align,
            color,
            line_spacing,
            max_lines,
            markup,
            padding,
            background,
            radius,
            ..
        } => {
            let font_size = size
                .filter(|v| v.is_finite())
                .map_or_else(|| env.config.base_font_size(), |v| v.clamp(8.0, 48.0));
            let line_sp = line_spacing
                .filter(|v| v.is_finite())
                .map_or_else(|| env.config.base_line_spacing(), |v| v.clamp(0.0, 32.0));
            let eff_align = align.unwrap_or(default_align);
            let eff_weight = weight.unwrap_or(FontWeight::Medium);
            let eff_mode = markup.unwrap_or_else(|| env.config.default_markup());
            let pango = to_pango_markup(content, eff_mode, env.accent);
            let pad = padding
                .map(Edges::clamped)
                .unwrap_or_else(|| if background.is_some() { Edges::hv(8.0, 12.0) } else { Edges::default() });
            let bg = background
                .as_ref()
                .map(|c| c.resolve_rgba(env.palette, env.accent));
            let (col, col_a) = color
                .as_ref()
                .map_or((env.text_color, env.text_alpha), |c| c.resolve_rgba(env.palette, env.accent));
            let text_w = (avail_w - pad.horizontal()).max(24.0);
            let (_, th) = measure_markup(
                env.cr,
                &pango,
                font_size,
                eff_weight,
                *italic,
                *mono,
                eff_align,
                line_sp,
                text_w,
                *max_lines,
            );
            let total_h = th + pad.vertical();
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Text {
                        markup: pango,
                        font_size,
                        weight: eff_weight,
                        italic: *italic,
                        mono: *mono,
                        align: eff_align,
                        color: col,
                        color_alpha: col_a,
                        line_spacing: line_sp,
                        max_lines: *max_lines,
                        padding: pad,
                        background: bg,
                        radius: radius.filter(|v| v.is_finite()).unwrap_or(10.0).clamp(0.0, 40.0),
                    },
                }),
                total_h,
            )
        }
        CircleBlock::Image {
            src,
            width,
            height,
            fit,
            radius,
            circle,
            align,
            caption,
            ..
        } => {
            let (iw, ih) = resolve_image_dims(env.images, src, *width, *height, *circle, avail_w);
            let eff_align = align.unwrap_or(default_align);
            let ix = match eff_align {
                TextAlign::Left => x,
                TextAlign::Center => x + (avail_w - iw) * 0.5,
                TextAlign::Right => x + avail_w - iw,
            };
            let mut total_h = ih;
            let cap_layout = caption
                .as_deref()
                .filter(|c| !c.trim().is_empty())
                .map(|c| {
                    let m = to_pango_markup(c, MarkupMode::Markdown, env.accent);
                    let (_, ch) = measure_markup(
                        env.cr,
                        &m,
                        11.0,
                        FontWeight::Medium,
                        false,
                        false,
                        eff_align,
                        2.0,
                        avail_w,
                        Some(2),
                    );
                    let cy = y + ih + 5.0;
                    total_h = ih + 5.0 + ch;
                    (m, (x, cy, avail_w, ch))
                });
            let rad = if *circle {
                iw.min(ih) * 0.5
            } else {
                radius.filter(|v| v.is_finite()).unwrap_or(10.0).clamp(0.0, iw.min(ih) * 0.5)
            };
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Image {
                        src: src.clone(),
                        img_rect: (ix, y, iw, ih),
                        fit: *fit,
                        radius: rad,
                        circle: *circle,
                        caption: cap_layout,
                    },
                }),
                total_h,
            )
        }
        CircleBlock::Row {
            items,
            gap,
            align,
            valign,
            wrap,
            padding,
            background,
            radius,
            ..
        } => {
            if items.is_empty() {
                return (None, 0.0);
            }
            let row_gap = gap.filter(|v| v.is_finite()).unwrap_or(8.0).clamp(0.0, 48.0);
            let pad = padding
                .map(Edges::clamped)
                .unwrap_or_else(|| if background.is_some() { Edges::hv(8.0, 10.0) } else { Edges::default() });
            let bg = background
                .as_ref()
                .map(|c| c.resolve_rgba(env.palette, env.accent));
            let eff_align = align.unwrap_or(default_align);
            let inner_w = (avail_w - pad.horizontal()).max(40.0);
            let inner_x = x + pad.left;
            let inner_y = y + pad.top;

            let mut children = Vec::new();
            type RowItemLayout = (Option<LaidOutNode>, f64, f64, usize, usize);
            let total_inner_h = if *wrap {
                // Flow-wrap items across lines cleanly (great for badges/buttons inside a circle).
                let mut lines: Vec<Vec<RowItemLayout>> = Vec::new();
                let mut cur_line: Vec<RowItemLayout> = Vec::new();
                let mut line_w = 0.0;
                for item in items {
                    let iw = intrinsic_row_item_width(env, item, inner_w)
                        .unwrap_or_else(|| (inner_w * 0.46).max(60.0));
                    if !cur_line.is_empty() && line_w + row_gap + iw > inner_w + 0.5 {
                        lines.push(cur_line);
                        cur_line = Vec::new();
                        line_w = 0.0;
                    }
                    let btn_start = env.buttons.len();
                    let (node, h) = layout_block(env, item, 0.0, 0.0, iw, eff_align);
                    let btn_end = env.buttons.len();
                    if !cur_line.is_empty() {
                        line_w += row_gap;
                    }
                    line_w += iw;
                    cur_line.push((node, iw, h, btn_start, btn_end));
                }
                if !cur_line.is_empty() {
                    lines.push(cur_line);
                }

                let mut cy = inner_y;
                for (li, line) in lines.into_iter().enumerate() {
                    if li > 0 {
                        cy += row_gap;
                    }
                    let row_w: f64 = line.iter().map(|(_, w, _, _, _)| *w).sum::<f64>()
                        + row_gap * line.len().saturating_sub(1) as f64;
                    let row_h: f64 = line.iter().map(|(_, _, h, _, _)| *h).fold(0.0, f64::max);
                    let mut cx = match eff_align {
                        TextAlign::Left => inner_x,
                        TextAlign::Center => inner_x + (inner_w - row_w) * 0.5,
                        TextAlign::Right => inner_x + inner_w - row_w,
                    };
                    for (maybe_node, w, h, btn_start, btn_end) in line {
                        let dy = match valign {
                            VerticalAlign::Top => cy,
                            VerticalAlign::Center => cy + (row_h - h) * 0.5,
                            VerticalAlign::Bottom => cy + (row_h - h),
                        };
                        if let Some(mut n) = maybe_node {
                            offset_node_xy(&mut n, cx, dy);
                            children.push(n);
                        }
                        for btn in &mut env.buttons[btn_start..btn_end] {
                            btn.rect.0 += cx;
                            btn.rect.1 += dy;
                        }
                        cx += w + row_gap;
                    }
                    cy += row_h;
                }
                (cy - inner_y).max(0.0)
            } else {
                let total_gaps = row_gap * items.len().saturating_sub(1) as f64;
                let usable = (inner_w - total_gaps).max(20.0);
                let intrinsic: Vec<Option<f64>> = items
                    .iter()
                    .map(|it| intrinsic_row_item_width(env, it, usable))
                    .collect();
                let fixed_sum: f64 = intrinsic.iter().flatten().sum();
                let flex_count = intrinsic.iter().filter(|w| w.is_none()).count();
                let widths: Vec<f64> = if flex_count > 0 {
                    let rem = (usable - fixed_sum).max(24.0 * flex_count as f64);
                    let scale = if fixed_sum + rem > usable {
                        usable / (fixed_sum + rem)
                    } else {
                        1.0
                    };
                    let flex_w = (rem / flex_count as f64) * scale;
                    intrinsic
                        .into_iter()
                        .map(|opt| opt.map_or(flex_w, |w| w * scale))
                        .collect()
                } else if fixed_sum > usable && fixed_sum > 0.0 {
                    let scale = usable / fixed_sum;
                    intrinsic.into_iter().map(|opt| opt.unwrap_or(0.0) * scale).collect()
                } else {
                    intrinsic.into_iter().map(|opt| opt.unwrap_or(0.0)).collect()
                };

                let row_w: f64 = widths.iter().sum::<f64>() + total_gaps;
                let mut cx = match eff_align {
                    TextAlign::Left => inner_x,
                    TextAlign::Center => inner_x + (inner_w - row_w) * 0.5,
                    TextAlign::Right => inner_x + inner_w - row_w,
                };
                let mut laid: Vec<RowItemLayout> = Vec::with_capacity(items.len());
                let mut max_h = 0.0_f64;
                for (item, w) in items.iter().zip(widths) {
                    let btn_start = env.buttons.len();
                    let (node, h) = layout_block(env, item, cx, inner_y, w.max(12.0), eff_align);
                    let btn_end = env.buttons.len();
                    max_h = max_h.max(h);
                    laid.push((node, cx, h, btn_start, btn_end));
                    cx += w + row_gap;
                }
                for (maybe_node, _, h, btn_start, btn_end) in laid {
                    let dy = match valign {
                        VerticalAlign::Top => 0.0,
                        VerticalAlign::Center => (max_h - h) * 0.5,
                        VerticalAlign::Bottom => max_h - h,
                    };
                    if let Some(mut n) = maybe_node {
                        if dy.abs() > 1e-4 {
                            offset_node_y(&mut n, dy);
                        }
                        children.push(n);
                    }
                    if dy.abs() > 1e-4 {
                        for btn in &mut env.buttons[btn_start..btn_end] {
                            btn.rect.1 += dy;
                        }
                    }
                }
                max_h
            };

            let total_h = total_inner_h + pad.vertical();
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Container {
                        background: bg,
                        radius: radius.filter(|v| v.is_finite()).unwrap_or(12.0).clamp(0.0, 40.0),
                        children,
                    },
                }),
                total_h,
            )
        }
        CircleBlock::Column {
            items,
            gap,
            align,
            padding,
            background,
            radius,
            ..
        } => {
            if items.is_empty() {
                return (None, 0.0);
            }
            let col_gap = gap.filter(|v| v.is_finite()).unwrap_or(6.0).clamp(0.0, 48.0);
            let pad = padding
                .map(Edges::clamped)
                .unwrap_or_else(|| if background.is_some() { Edges::hv(10.0, 12.0) } else { Edges::default() });
            let bg = background
                .as_ref()
                .map(|c| c.resolve_rgba(env.palette, env.accent));
            let eff_align = align.unwrap_or(default_align);
            let inner_w = (avail_w - pad.horizontal()).max(30.0);
            let mut cur_y = y + pad.top;
            let mut children = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let m = block_margin(item);
                if idx > 0 {
                    cur_y += col_gap;
                }
                cur_y += m.top;
                let item_w = (inner_w - m.horizontal()).max(24.0);
                let (node, h) = layout_block(env, item, x + pad.left + m.left, cur_y, item_w, eff_align);
                if let Some(n) = node {
                    children.push(n);
                }
                cur_y += h + m.bottom;
            }
            let total_h = (cur_y - y) + pad.bottom;
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Container {
                        background: bg,
                        radius: radius.filter(|v| v.is_finite()).unwrap_or(12.0).clamp(0.0, 40.0),
                        children,
                    },
                }),
                total_h,
            )
        }
        CircleBlock::Table {
            headers,
            rows,
            alignments,
            striped,
            ..
        } => {
            let cols = headers
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            if cols == 0 {
                return (None, 0.0);
            }
            let font_size = (env.config.base_font_size() - 1.5).clamp(10.5, 14.0);
            let cell_pad_x = 8.0;
            let cell_pad_y = 5.0;
            let accent = env.accent;

            let norm_headers: Vec<String> = (0..cols)
                .map(|c| {
                    headers
                        .get(c)
                        .map(|s| to_pango_markup(s, MarkupMode::Markdown, accent))
                        .unwrap_or_default()
                })
                .collect();
            let norm_rows: Vec<Vec<String>> = rows
                .iter()
                .map(|r| {
                    (0..cols)
                        .map(|c| {
                            r.get(c)
                                .map(|s| to_pango_markup(s, MarkupMode::Markdown, accent))
                                .unwrap_or_default()
                        })
                        .collect()
                })
                .collect();
            let norm_aligns: Vec<TextAlign> = (0..cols)
                .map(|c| alignments.get(c).copied().unwrap_or(TextAlign::Left))
                .collect();

            // Natural column widths
            let mut nat_widths = vec![32.0_f64; cols];
            for (c, h) in norm_headers.iter().enumerate() {
                let (w, _) = measure_markup(env.cr, h, font_size, FontWeight::Bold, false, false, norm_aligns[c], 1.0, 0.0, Some(1));
                nat_widths[c] = nat_widths[c].max(w + cell_pad_x * 2.0);
            }
            for row in &norm_rows {
                for (c, cell) in row.iter().enumerate() {
                    let (w, _) = measure_markup(env.cr, cell, font_size, FontWeight::Medium, false, false, norm_aligns[c], 1.0, 0.0, Some(1));
                    nat_widths[c] = nat_widths[c].max(w + cell_pad_x * 2.0);
                }
            }
            let sum: f64 = nat_widths.iter().sum();
            let col_widths: Vec<f64> = if sum > 0.0 {
                nat_widths.into_iter().map(|w| (w / sum) * avail_w).collect()
            } else {
                vec![avail_w / cols as f64; cols]
            };

            let header_h = if headers.is_empty() {
                0.0
            } else {
                norm_headers
                    .iter()
                    .enumerate()
                    .map(|(c, h)| {
                        let cw = (col_widths[c] - cell_pad_x * 2.0).max(16.0);
                        measure_markup(env.cr, h, font_size, FontWeight::Bold, false, false, norm_aligns[c], 1.5, cw, None).1
                            + cell_pad_y * 2.0
                    })
                    .fold(24.0_f64, f64::max)
            };
            let mut row_heights = Vec::with_capacity(norm_rows.len());
            for row in &norm_rows {
                let rh = row
                    .iter()
                    .enumerate()
                    .map(|(c, cell)| {
                        let cw = (col_widths[c] - cell_pad_x * 2.0).max(16.0);
                        measure_markup(env.cr, cell, font_size, FontWeight::Medium, false, false, norm_aligns[c], 1.5, cw, None).1
                            + cell_pad_y * 2.0
                    })
                    .fold(22.0_f64, f64::max);
                row_heights.push(rh);
            }
            let total_h = header_h + row_heights.iter().sum::<f64>();
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Table {
                        headers: if headers.is_empty() { Vec::new() } else { norm_headers },
                        rows: norm_rows,
                        alignments: norm_aligns,
                        col_widths,
                        header_h,
                        row_heights,
                        striped: *striped,
                        font_size,
                        accent,
                    },
                }),
                total_h,
            )
        }
        CircleBlock::Code {
            content,
            language,
            size,
            ..
        } => {
            let font_size = size.filter(|v| v.is_finite()).unwrap_or(11.5).clamp(9.0, 24.0);
            let pad_x = 12.0;
            let text_y_offset = if language.as_deref().is_some_and(|l| !l.trim().is_empty()) {
                24.0
            } else {
                9.0
            };
            let escaped = to_pango_markup(content, MarkupMode::Plain, env.accent);
            let (_, th) = measure_markup(
                env.cr,
                &escaped,
                font_size,
                FontWeight::Normal,
                false,
                true,
                TextAlign::Left,
                2.0,
                (avail_w - pad_x * 2.0).max(24.0),
                None,
            );
            let total_h = text_y_offset + th + 9.0;
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Code {
                        content: escaped,
                        language: language.clone().filter(|l| !l.trim().is_empty()),
                        font_size,
                        text_y_offset,
                    },
                }),
                total_h,
            )
        }
        CircleBlock::Quote { content, accent, .. } => {
            let col = accent
                .as_ref()
                .map_or(env.accent, |c| c.resolve_rgb(env.palette, env.accent));
            let font_size = (env.config.base_font_size() - 0.5).clamp(10.5, 24.0);
            let markup = to_pango_markup(content, MarkupMode::Markdown, col);
            let (_, th) = measure_markup(
                env.cr,
                &markup,
                font_size,
                FontWeight::Medium,
                true,
                false,
                TextAlign::Left,
                2.5,
                (avail_w - 24.0).max(24.0),
                None,
            );
            let total_h = th + 14.0;
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: total_h,
                    kind: LaidOutKind::Quote {
                        markup,
                        font_size,
                        accent: col,
                    },
                }),
                total_h,
            )
        }
        CircleBlock::List {
            items,
            ordered,
            spacing,
            ..
        } => {
            if items.is_empty() {
                return (None, 0.0);
            }
            let font_size = env.config.base_font_size();
            let gap = spacing.filter(|v| v.is_finite()).unwrap_or(5.0).clamp(0.0, 24.0);
            let indent = 22.0;
            let text_w = (avail_w - indent).max(24.0);
            let mut cur_y = 0.0;
            let mut laid = Vec::with_capacity(items.len());
            for (idx, ListItem { text, checked }) in items.iter().enumerate() {
                if idx > 0 {
                    cur_y += gap;
                }
                let marker = match checked {
                    Some(done) => ListMarker::Checkbox(*done),
                    None if *ordered => ListMarker::Number(idx + 1),
                    None => ListMarker::Bullet,
                };
                let markup = to_pango_markup(text, MarkupMode::Markdown, env.accent);
                let (_, th) = measure_markup(
                    env.cr,
                    &markup,
                    font_size,
                    FontWeight::Medium,
                    false,
                    false,
                    TextAlign::Left,
                    2.5,
                    text_w,
                    None,
                );
                let h = th.max(16.0);
                laid.push(LaidOutListItem {
                    marker,
                    markup,
                    y: cur_y,
                });
                cur_y += h;
            }
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h: cur_y,
                    kind: LaidOutKind::List {
                        items: laid,
                        font_size,
                        accent: env.accent,
                    },
                }),
                cur_y,
            )
        }
        CircleBlock::Button {
            label,
            icon,
            action,
            right_click,
            style,
            accent,
            full_width,
            ..
        } => {
            let btn_accent = accent
                .as_ref()
                .map_or(env.accent, |c| c.resolve_rgb(env.palette, env.accent));
            let btn_h = 34.0;
            let btn_w = if *full_width {
                avail_w
            } else {
                intrinsic_row_item_width(env, block, avail_w).unwrap_or(avail_w)
            };
            let bx = match default_align {
                TextAlign::Left => x,
                TextAlign::Center => x + (avail_w - btn_w) * 0.5,
                TextAlign::Right => x + avail_w - btn_w,
            };
            let button_index = env.buttons.len();
            env.buttons.push(CircleButtonHit {
                index: button_index,
                label: label.clone(),
                rect: (bx, y, btn_w, btn_h),
                action: action.as_deref().cloned(),
                right_click: right_click.as_deref().cloned(),
                focus: Spring1D::at(0.0),
            });
            (
                Some(LaidOutNode {
                    x: bx,
                    y,
                    w: btn_w,
                    h: btn_h,
                    kind: LaidOutKind::Button {
                        button_index,
                        label: label.clone(),
                        icon: icon.clone().filter(|s| !s.trim().is_empty()),
                        style: *style,
                        accent: btn_accent,
                    },
                }),
                btn_h,
            )
        }
        CircleBlock::Progress {
            value,
            max,
            style,
            label,
            value_text,
            show_value,
            size,
            thickness,
            accent,
            ..
        } => {
            let denom = max.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0);
            let frac = if value.is_finite() {
                (*value / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let val_str = value_text.clone().or_else(|| {
                show_value.then(|| format!("{}%", (frac * 100.0).round() as i32))
            });
            let col = accent
                .as_ref()
                .map_or(env.accent, |c| c.resolve_rgb(env.palette, env.accent));
            match style {
                ProgressStyle::Bar => {
                    let bar_h = size.filter(|v| v.is_finite()).unwrap_or(8.0).clamp(4.0, 22.0);
                    let has_header = label.as_deref().is_some_and(|s| !s.is_empty()) || val_str.is_some();
                    let header_h = if has_header { 18.0 } else { 0.0 };
                    let total_h = header_h + bar_h + 2.0;
                    (
                        Some(LaidOutNode {
                            x,
                            y,
                            w: avail_w,
                            h: total_h,
                            kind: LaidOutKind::ProgressBar {
                                fraction: frac,
                                label: label.clone().filter(|s| !s.is_empty()),
                                value_text: val_str,
                                bar_h,
                                accent: col,
                            },
                        }),
                        total_h,
                    )
                }
                ProgressStyle::Ring => {
                    let ring_d = size.filter(|v| v.is_finite()).unwrap_or(64.0).clamp(36.0, 140.0).min(avail_w);
                    let thick = thickness.filter(|v| v.is_finite()).unwrap_or(6.0).clamp(2.5, 16.0);
                    let lbl_h = if label.as_deref().is_some_and(|s| !s.is_empty()) {
                        18.0
                    } else {
                        0.0
                    };
                    let total_h = ring_d + lbl_h;
                    (
                        Some(LaidOutNode {
                            x,
                            y,
                            w: avail_w,
                            h: total_h,
                            kind: LaidOutKind::ProgressRing {
                                fraction: frac,
                                ring_diameter: ring_d,
                                thickness: thick,
                                value_text: val_str,
                                label: label.clone().filter(|s| !s.is_empty()),
                                accent: col,
                            },
                        }),
                        total_h,
                    )
                }
            }
        }
        CircleBlock::Badge {
            label,
            icon,
            accent,
            ..
        } => {
            let col = accent
                .as_ref()
                .map_or(env.accent, |c| c.resolve_rgb(env.palette, env.accent));
            let bw = intrinsic_row_item_width(env, block, avail_w).unwrap_or(64.0);
            let bh = 24.0;
            let bx = match default_align {
                TextAlign::Left => x,
                TextAlign::Center => x + (avail_w - bw) * 0.5,
                TextAlign::Right => x + avail_w - bw,
            };
            (
                Some(LaidOutNode {
                    x: bx,
                    y,
                    w: bw,
                    h: bh,
                    kind: LaidOutKind::Badge {
                        label: label.clone(),
                        icon: icon.clone().filter(|s| !s.trim().is_empty()),
                        accent: col,
                    },
                }),
                bh,
            )
        }
        CircleBlock::Stat {
            label,
            value,
            detail,
            layout,
            accent,
            ..
        } => {
            let col = accent
                .as_ref()
                .map_or(env.accent, |c| c.resolve_rgb(env.palette, env.accent));
            let has_detail = detail.as_deref().is_some_and(|s| !s.trim().is_empty());
            let h = match layout {
                StatLayout::Horizontal => {
                    if has_detail { 36.0 } else { 26.0 }
                }
                StatLayout::Stacked => {
                    if has_detail { 56.0 } else { 42.0 }
                }
            };
            (
                Some(LaidOutNode {
                    x,
                    y,
                    w: avail_w,
                    h,
                    kind: LaidOutKind::Stat {
                        label: label.clone(),
                        value: value.clone(),
                        detail: detail.clone().filter(|s| !s.trim().is_empty()),
                        layout: *layout,
                        accent: col,
                    },
                }),
                h,
            )
        }
        CircleBlock::Markdown { .. } => (None, 0.0),
    }
}

fn help_hint_rect(b: Bounds, state: &CircleViewState, key_label: &str) -> Option<(f64, f64, f64, f64)> {
    let trimmed = key_label.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (tw, _) = measure_text(trimmed, 9.5, true);
    let bw = (f64::from(tw) + 12.0).clamp(24.0, 92.0);
    let bh = 17.0;
    if b.windowed {
        let cx = b.width * 0.5 - 20.0 - bw * 0.5;
        let cy = b.height * 0.5 - b.footer * 0.5 + 1.0;
        Some((cx - bw * 0.5, cy - bh * 0.5, bw, bh))
    } else {
        let r = b.width.min(b.height) * 0.5;
        let diameter = r * 2.0;
        let pad = state.config.padding_edges();
        let bot_pad = pad.bottom.max(diameter * CIRCLE_POLE_PAD_RATIO);
        let cy = r - (bot_pad * 0.42).clamp(16.5, 22.0);
        Some((-bw * 0.5, cy - bh * 0.5, bw, bh))
    }
}

pub fn hit_help_hint(
    bounds: Bounds,
    state: &CircleViewState,
    pos: (f64, f64),
    help_key: Option<&str>,
) -> bool {
    if bounds.scale <= 0.0 {
        return false;
    }
    let Some(key_label) = help_key else {
        return false;
    };
    let Some((bx, by, bw, bh)) = help_hint_rect(bounds, state, key_label) else {
        return false;
    };
    let lx = (pos.0 - bounds.cx) / bounds.scale;
    let ly = (pos.1 - bounds.cy) / bounds.scale;
    let pad = 4.0;
    lx >= bx - pad && lx <= bx + bw + pad && ly >= by - pad && ly <= by + bh + pad
}

fn draw_help_key_hint(
    cr: &Context,
    b: Bounds,
    state: &CircleViewState,
    key_label: &str,
    high_contrast: bool,
    p: &Palette,
    alpha: f64,
) -> Result<Option<f64>, cairo::Error> {
    let Some((bx, by, bw, bh)) = help_hint_rect(b, state, key_label) else {
        return Ok(None);
    };
    rounded_rect(cr, bx, by, bw, bh, 5.0);
    color(
        cr,
        p.capsule_border,
        (if high_contrast { 0.24 } else { 0.13 }) * alpha,
    );
    cr.fill_preserve()?;
    cr.set_line_width(if high_contrast { 1.1 } else { 0.8 });
    color(
        cr,
        p.capsule_border,
        (if high_contrast { 0.85 } else { 0.34 }) * alpha,
    );
    cr.stroke()?;
    draw_cached_centered_text(
        cr,
        key_label.trim(),
        9.5,
        true,
        (bx + bw * 0.5, by + bh * 0.5),
        (bw - 4.0).max(14.0),
        if high_contrast {
            p.text_primary
        } else {
            lerp_rgb(p.text_suggestion, p.text_primary, 0.35)
        },
        p.text_shadow,
        (if high_contrast { 0.98 } else { 0.88 }) * alpha,
    )?;
    Ok(Some(bw))
}

pub fn draw_circle(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    state: &mut CircleViewState,
    help_key: Option<&str>,
) -> Result<Region, cairo::Error> {
    if b.scale <= 0.0 {
        return Ok(Region::create());
    }
    let _raster_guard = RasterScaleGuard::new(b.settled_scale);
    let p = view.palette;
    let material = Material::for_view(view);
    if b.windowed {
        state.ensure_layout_rect(b.width, b.height, b.header, b.footer, p);
    } else {
        state.ensure_layout(view.motion.layout().circle_diameter, p);
    }

    let settled = !b.shell_handled
        && b.t >= 0.9999
        && b.hole == 0.0
        && b.circle_t >= 0.9999
        && b.circle_diameter_settled;

    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(b.cx, b.cy);
    cr.scale(b.scale, b.scale);

    if !b.shell_handled {
        if settled {
            if b.windowed {
                draw_settled_box_shell_cached(cr, b, material, view.high_contrast, p)?;
            } else {
                draw_settled_circle_shell_cached(cr, b, material, view.high_contrast, p)?;
            }
        } else {
            if !b.windowed {
                draw_box_shadow(cr, b, p, true)?;
            }
            let prev_tol = cr.tolerance();
            cr.set_tolerance(0.35);
            draw_box_glass(cr, b, material, p)?;
            cr.set_tolerance(prev_tol);
        }
    }

    let ring_chrome = if b.windowed {
        0.0
    } else {
        (1.0 - b.t / 0.28).clamp(0.0, 1.0)
    };
    if ring_chrome > 0.0 {
        cr.save()?;
        b.path(cr);
        cr.clip();
        for sector_view in view.motion.sectors() {
            if !sector_view.slot.born_in_box() {
                draw_sector_chrome(cr, &sector_view, view, p, ring_chrome)?;
            }
        }
        cr.restore()?;
    }

    // Smoothly pull and fade out departing Ring/Grid/List items as the view opens.
    let item_fade = (1.0 - smoothstep(0.04, 0.42, b.circle_t)).clamp(0.0, 1.0);
    if item_fade > 0.008 {
        draw_departing_items(cr, b, view, p, item_fade)?;
    }

    if b.windowed {
        let x = -b.width * 0.5 + 20.0;
        let top = -b.height * 0.5;
        let title = if !state.title.trim().is_empty() {
            state.title.as_str()
        } else if !view.title.is_empty() {
            view.title
        } else {
            "View"
        };
        draw_cached_label(
            cr,
            title,
            16.0,
            true,
            x,
            top + 23.0,
            (b.width - 40.0).max(20.0),
            EllipsizeMode::End,
            p.text_primary,
            1.0,
        )?;
        if b.has_inline_bubble {
            draw_panel_progress_bubble(cr, b, view, material, None, 1.0)?;
        }
        if !settled {
            draw_soft_divider(
                cr,
                b.width,
                b.grid_top() - 4.0,
                p.divider,
                if view.high_contrast { 0.45 } else { 0.14 },
            )?;
            if b.footer >= 28.0 {
                draw_soft_divider(
                    cr,
                    b.width,
                    b.height * 0.5 - b.footer + 2.0,
                    p.divider,
                    if view.high_contrast { 0.40 } else { 0.11 },
                )?;
            }
        }
        let footer_text = if !view.status.is_empty() {
            view.status
        } else if state.max_scroll > 0.5 {
            "Scroll to read · Esc to go back"
        } else {
            "Esc to go back"
        };
        let help_reserve = if let Some(key_label) = help_key {
            draw_help_key_hint(cr, b, state, key_label, view.high_contrast, p, 1.0)?
                .map_or(0.0, |w| w + 10.0)
        } else {
            0.0
        };
        draw_cached_label(
            cr,
            footer_text,
            11.5,
            false,
            x,
            b.height * 0.5 - b.footer * 0.5 + 1.0,
            (b.width - 40.0 - help_reserve).max(40.0),
            EllipsizeMode::Middle,
            p.text_suggestion,
            0.95,
        )?;
    }

    // Cross-panel handoff waits until circle_t > 0.50 so outgoing panel content dissolves first;
    // Ring -> Circle starts revealing as the inner hole finishes closing.
    let from_panel = b.box_t + b.list_t + b.input_t > 0.01;
    let content_alpha = if b.windowed {
        smoothstep(0.24, 0.88, b.circle_t)
    } else if from_panel {
        smoothstep(0.50, 0.92, b.circle_t)
    } else {
        smoothstep(0.30, 0.90, b.circle_t)
    };
    if content_alpha > 0.005 {
        if b.windowed {
            let body_top = b.grid_top() + 2.0;
            let body_bot = b.height * 0.5 - b.footer - 2.0;
            let body_h = (body_bot - body_top).max(20.0);
            let body_cy = (body_top + body_bot) * 0.5;
            let content_scale = lerp(0.96, 1.0, smoothstep(0.24, 0.94, b.circle_t))
                * view.motion.window_settle();
            let nav_slide = view.motion.nav_slide();

            cr.save()?;
            cr.rectangle(-b.width * 0.5 + 4.0, body_top, (b.width - 8.0).max(16.0), body_h);
            cr.clip();

            let top_fade = state.max_scroll > 0.5 && (state.scroll_y + state.overscroll) > 1.0;
            let bot_fade = state.max_scroll > 0.5
                && (state.scroll_y + state.overscroll) < state.max_scroll - 1.0;
            let needs_group = content_alpha < 0.999 || top_fade || bot_fade;
            let eff_scale = content_scale.max(0.5);
            let scroll = state.scroll_y + state.overscroll;
            let vis_top = body_cy + scroll - (body_h * 0.5) / eff_scale - 8.0;
            let vis_bot = body_cy + scroll + (body_h * 0.5) / eff_scale + 8.0;
            paint_circle_content_group(
                cr,
                (-b.width * 0.5 + 4.0, body_top, (b.width - 8.0).max(16.0), body_h),
                (body_top, body_bot, POLE_FADE_HEIGHT, 0.18),
                (top_fade, bot_fade),
                content_alpha,
                needs_group,
                |target| {
                    target.save()?;
                    target.translate(nav_slide, body_cy);
                    if (content_scale - 1.0).abs() > 1e-4 {
                        target.scale(content_scale, content_scale);
                    }
                    target.translate(0.0, -body_cy - scroll);
                    for node in &state.nodes {
                        if node.y + node.h + 4.0 < vis_top {
                            continue;
                        }
                        if node.y - 4.0 > vis_bot {
                            break;
                        }
                        draw_node(
                            target,
                            node,
                            state,
                            material,
                            view.high_contrast,
                            p,
                            Some((vis_top, vis_bot)),
                        )?;
                    }
                    target.restore()
                },
            )?;
            cr.restore()?;

            // Straight vertical scrollbar matching Grid View when content overflows.
            if let Some((thumb_top, thumb_h)) = state.rect_thumb(b) {
                let track_x = b.width * 0.5 - 10.0;
                let track_h = (b.height - b.header - b.footer - 8.0).max(26.0);
                rounded_rect(cr, track_x, b.grid_top() + 4.0, 4.0, track_h, 2.0);
                color(
                    cr,
                    p.divider,
                    (if view.high_contrast { 0.30 } else { 0.10 }) * content_alpha,
                );
                cr.fill()?;

                rounded_rect(cr, track_x, thumb_top, 4.0, thumb_h, 2.0);
                let thumb_rgb = lerp_rgb(p.text_suggestion, p.text_primary, 0.35);
                color(
                    cr,
                    thumb_rgb,
                    (if view.high_contrast {
                        0.95
                    } else if state.dragging_arc.is_some() {
                        0.85
                    } else {
                        0.52
                    }) * content_alpha,
                );
                cr.fill()?;
            }
        } else {
            let r = b.width.min(b.height) * 0.5;
            let inner_r = (r - 4.0).max(20.0);
            let content_scale = lerp(0.94, 1.0, smoothstep(0.28, 0.96, b.circle_t));
            let pad = state.config.padding_edges();
            let diameter = r * 2.0;
            let top_pad = pad.top.max(diameter * CIRCLE_POLE_PAD_RATIO);
            let bot_pad = pad.bottom.max(diameter * CIRCLE_POLE_PAD_RATIO);
            let clip_top = -r + (top_pad - 6.0).max(4.0);
            let clip_bot = r - (bot_pad - 6.0).max(4.0);

            cr.save()?;
            cr.new_path();
            cr.arc(0.0, 0.0, inner_r, 0.0, TAU);
            cr.close_path();
            cr.clip();
            if state.max_scroll > 0.5 {
                cr.rectangle(-r, clip_top, diameter, (clip_bot - clip_top).max(16.0));
                cr.clip();
            }

            let top_fade = state.max_scroll > 0.5 && (state.scroll_y + state.overscroll) > 1.0;
            let bot_fade = state.max_scroll > 0.5
                && (state.scroll_y + state.overscroll) < state.max_scroll - 1.0;
            let needs_group = content_alpha < 0.999 || top_fade || bot_fade;
            let eff_scale = content_scale.max(0.5);
            let scroll = state.scroll_y + state.overscroll;
            let c_top = if state.max_scroll > 0.5 {
                clip_top.max(-inner_r)
            } else {
                -inner_r
            };
            let c_bot = if state.max_scroll > 0.5 {
                clip_bot.min(inner_r)
            } else {
                inner_r
            };
            let vis_top = scroll + c_top / eff_scale - 8.0;
            let vis_bot = scroll + c_bot / eff_scale + 8.0;
            let box_rect = if state.max_scroll > 0.5 {
                (-inner_r, c_top, inner_r * 2.0, (c_bot - c_top).max(16.0))
            } else {
                (-inner_r, -inner_r, inner_r * 2.0, inner_r * 2.0)
            };
            paint_circle_content_group(
                cr,
                box_rect,
                (clip_top, clip_bot, POLE_FADE_HEIGHT, 0.24),
                (top_fade, bot_fade),
                content_alpha,
                needs_group,
                |target| {
                    target.save()?;
                    if (content_scale - 1.0).abs() > 1e-4 {
                        target.scale(content_scale, content_scale);
                    }
                    target.translate(0.0, -scroll);
                    for node in &state.nodes {
                        if node.y + node.h + 4.0 < vis_top {
                            continue;
                        }
                        if node.y - 4.0 > vis_bot {
                            break;
                        }
                        draw_node(
                            target,
                            node,
                            state,
                            material,
                            view.high_contrast,
                            p,
                            Some((vis_top, vis_bot)),
                        )?;
                    }
                    target.restore()
                },
            )?;
            cr.restore()?;

            // Curved arc scrollbar along the right rim when content overflows.
            if let Some((thumb_start, thumb_end)) = state.arc_thumb_angles() {
                let track_r = r - 7.5;
                cr.save()?;
                cr.set_line_cap(LineCap::Round);
                cr.set_line_width(3.4);
                cr.new_path();
                cr.arc(0.0, 0.0, track_r, -ARC_SCROLL_HALF_SPAN, ARC_SCROLL_HALF_SPAN);
                color(
                    cr,
                    p.divider,
                    (if view.high_contrast { 0.32 } else { 0.12 }) * content_alpha,
                );
                cr.stroke()?;

                cr.new_path();
                cr.arc(0.0, 0.0, track_r, thumb_start, thumb_end);
                let thumb_rgb = lerp_rgb(p.text_suggestion, p.text_primary, 0.38);
                color(
                    cr,
                    thumb_rgb,
                    (if view.high_contrast {
                        0.95
                    } else if state.dragging_arc.is_some() {
                        0.88
                    } else {
                        0.56
                    }) * content_alpha,
                );
                cr.stroke()?;
                cr.restore()?;
            }
            if let Some(key_label) = help_key {
                draw_help_key_hint(cr, b, state, key_label, view.high_contrast, p, content_alpha)?;
            }
        }
    }

    if !settled && !b.windowed && !b.shell_handled {
        let prev_tol = cr.tolerance();
        cr.set_tolerance(0.35);
        draw_outer_rim(cr, b, view.high_contrast, p)?;
        draw_hole_rim(cr, b.hole, view.high_contrast, p)?;
        cr.set_tolerance(prev_tol);
    }

    let mask = if !b.shell_handled && material.uses_compositor_blur() {
        b.blur_region()?
    } else {
        Region::create()
    };
    if b.has_floating_bubble {
        draw_panel_progress_bubble(cr, b, view, material, Some(&mask), 0.0)?;
    }
    if !b.shell_handled
        && ring_chrome > 0.0
        && (!view.title.is_empty()
            || !view.query.is_empty()
            || !view.status.is_empty()
            || view.progress.is_some())
    {
        let capsule_blur = (ring_chrome > 0.5).then_some(&mask);
        draw_captions_inner(
            cr,
            b.cx,
            b.cy,
            b.scale,
            view,
            capsule_blur,
            ring_chrome,
            !b.has_floating_bubble,
        )?;
    }
    cr.restore()?;
    Ok(mask)
}

fn draw_departing_items(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    p: &Palette,
    item_fade: f64,
) -> Result<(), cairo::Error> {
    cr.save()?;
    b.path(cr);
    cr.clip();
    let pull = lerp(1.0, 0.78, b.circle_t);
    let grid_total = b.box_t + b.list_t;
    let has_scrollbar = view.count > LIST_ROWS;
    for sector_view in view.motion.sectors() {
        let slot = sector_view.slot;
        if slot.born_in_box() && grid_total <= 0.01 {
            continue;
        }
        let angle = slot
            .ring_angle()
            .unwrap_or((sector_view.start + sector_view.end) * 0.5);
        let ring_x = ITEM_RADIUS * angle.cos();
        let ring_y = ITEM_RADIUS * angle.sin();
        let index = slot.grid_index();
        let (cw, ch) = b.grid_cell_size();
        let gx = b.sidebar + LEFT + (index % b.grid_cols) as f64 * cw + cw * 0.5 - b.width * 0.5;
        let gy = b.grid_top() + (index / b.grid_cols) as f64 * ch + ch * 0.5;
        let right_pad = if has_scrollbar { 20.0 } else { 14.0 };
        let rx = (14.0 - right_pad) * 0.5;
        let ry = b.header + (index as f64 + 0.5) * LIST_ROW_H
            - (b.header + b.list_body_height() + LIST_FOOTER) * 0.5;
        let (base_x, base_y) = if b.box_t > 0.05 && b.box_t >= b.list_t {
            (gx, gy)
        } else if b.list_t > 0.05 {
            (rx, ry)
        } else {
            (ring_x, ring_y)
        };
        let x = base_x * pull;
        let y = base_y * pull;
        let list_like = b.list_t > 0.45 && b.list_t >= b.box_t;
        let row_w = LIST_W - 14.0 - right_pad;
        for face in &slot.faces {
            let alpha = face.opacity * item_fade;
            if alpha <= 0.008 {
                continue;
            }
            cr.save()?;
            cr.translate(x, y);
            cr.scale(pull, pull);
            if list_like {
                draw_cached_label(
                    cr,
                    &face.item.label,
                    13.5,
                    false,
                    -row_w / 2.0 + 14.0,
                    0.0,
                    (row_w - 28.0).max(24.0),
                    EllipsizeMode::End,
                    p.text_primary,
                    alpha,
                )?;
            } else {
                let plate = lerp(32.0, 48.0, b.box_t);
                let icon_size = lerp(20.0, 26.0, b.box_t);
                let icon_y = lerp(-9.0, -15.0, b.box_t);
                let label_y = lerp(16.5, 19.5, b.box_t);
                let label_w = lerp(84.0, CELL_W - 20.0, b.box_t);
                draw_icon_plate_tinted(
                    cr,
                    &face.item,
                    view.item_accent(face.item.icon),
                    icon_y,
                    plate,
                    icon_size,
                    p,
                    alpha,
                )?;
                draw_cached_centered_text(
                    cr,
                    &face.item.label,
                    12.0,
                    true,
                    (0.0, label_y),
                    label_w,
                    p.text_primary,
                    p.text_shadow,
                    alpha,
                )?;
            }
            cr.restore()?;
        }
    }
    cr.restore()
}

#[allow(clippy::too_many_arguments)]
fn paint_circle_content_group(
    cr: &Context,
    (ux0, uy0, uw, uh): (f64, f64, f64, f64),
    (fade_top, fade_bot, fade_h, fade_frac_max): (f64, f64, f64, f64),
    (top_fade, bot_fade): (bool, bool),
    content_alpha: f64,
    needs_group: bool,
    draw_fn: impl FnOnce(&Context) -> Result<(), cairo::Error>,
) -> Result<(), cairo::Error> {
    if !needs_group {
        return draw_fn(cr);
    }
    if content_alpha <= 0.004 || uw <= 0.0 || uh <= 0.0 {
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
    if pw <= 2048 && ph <= 2048 {
        thread_local! {
            static CIRCLE_SCRATCH: RefCell<Option<ImageSurface>> = const { RefCell::new(None) };
        }
        let scratch = CIRCLE_SCRATCH.with(|cell| -> Result<ImageSurface, cairo::Error> {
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
            draw_fn(&ctx)?;
        }
        let pat = SurfacePattern::create(&scratch);
        pat.set_filter(cairo::Filter::Nearest);
        pat.set_matrix(Matrix::new(
            mat.xx() * sx,
            mat.yx() * sy,
            mat.xy() * sx,
            mat.yy() * sy,
            mat.x0() * sx - f64::from(ix0),
            mat.y0() * sy - f64::from(iy0),
        ));
        cr.set_source(&pat)?;
    } else {
        cr.push_group();
        draw_fn(cr)?;
        let group = cr.pop_group()?;
        cr.set_source(&group)?;
    }
    if top_fade || bot_fade {
        let span = (fade_bot - fade_top).max(1.0);
        let mask_grad = LinearGradient::new(0.0, fade_top, 0.0, fade_bot);
        let fade_frac = (fade_h / span).clamp(0.03, fade_frac_max);
        mask_grad.add_color_stop_rgba(
            0.0,
            0.0,
            0.0,
            0.0,
            if top_fade { 0.0 } else { content_alpha },
        );
        mask_grad.add_color_stop_rgba(fade_frac, 0.0, 0.0, 0.0, content_alpha);
        mask_grad.add_color_stop_rgba(1.0 - fade_frac, 0.0, 0.0, 0.0, content_alpha);
        mask_grad.add_color_stop_rgba(
            1.0,
            0.0,
            0.0,
            0.0,
            if bot_fade { 0.0 } else { content_alpha },
        );
        cr.mask(&mask_grad)
    } else {
        cr.paint_with_alpha(content_alpha)
    }
}

fn draw_node(
    cr: &Context,
    node: &LaidOutNode,
    state: &CircleViewState,
    material: Material,
    high_contrast: bool,
    p: &Palette,
    vis_range: Option<(f64, f64)>,
) -> Result<(), cairo::Error> {
    match &node.kind {
        LaidOutKind::Divider {
            color: col,
            color_alpha,
            thickness,
            inset,
        } => {
            let y = node.y + node.h * 0.5;
            color(
                cr,
                *col,
                if high_contrast {
                    (*color_alpha * 2.2).min(0.85)
                } else {
                    *color_alpha
                },
            );
            cr.set_line_width(*thickness);
            cr.move_to(node.x + inset, y);
            cr.line_to(node.x + node.w - inset, y);
            cr.stroke()?;
        }
        LaidOutKind::Text {
            markup,
            font_size,
            weight,
            italic,
            mono,
            align,
            color: col,
            color_alpha,
            line_spacing,
            max_lines,
            padding,
            background,
            radius,
        } => {
            if let Some((bg_rgb, bg_a)) = background {
                rounded_rect(cr, node.x, node.y, node.w, node.h, *radius);
                color(cr, *bg_rgb, bg_a * material.control_opacity(0.28, 0.72));
                cr.fill_preserve()?;
                cr.set_line_width(if high_contrast { 1.2 } else { 0.8 });
                color(cr, p.capsule_border, if high_contrast { 0.8 } else { 0.24 });
                cr.stroke()?;
            }
            let text_w = (node.w - padding.horizontal()).max(16.0);
            draw_cached_markup_with_shadow(
                cr,
                markup,
                *font_size,
                *weight,
                *italic,
                *mono,
                *align,
                *line_spacing,
                text_w,
                *max_lines,
                node.x + padding.left,
                node.y + padding.top,
                *col,
                *color_alpha,
                Some(p.text_shadow),
            )?;
        }
        LaidOutKind::Image {
            src,
            img_rect: (ix, iy, iw, ih),
            fit,
            radius,
            circle,
            caption,
        } => {
            cr.save()?;
            if *circle {
                cr.new_path();
                cr.arc(ix + iw * 0.5, iy + ih * 0.5, iw.min(*ih) * 0.5, 0.0, TAU);
                cr.close_path();
            } else {
                rounded_rect(cr, *ix, *iy, *iw, *ih, *radius);
            }
            cr.clip();
            if let Some(pb) = state.images.get(src).and_then(|o| o.as_ref()) {
                draw_pixbuf_fitted(cr, pb, *ix, *iy, *iw, *ih, *fit)?;
            } else {
                color(cr, p.recessed_fill(), material.control_opacity(0.45, 0.82));
                cr.paint()?;
            }
            cr.restore()?;

            // Subtle glass rim around image
            if *circle {
                cr.new_path();
                cr.arc(ix + iw * 0.5, iy + ih * 0.5, iw.min(*ih) * 0.5, 0.0, TAU);
                cr.close_path();
            } else {
                rounded_rect(cr, *ix, *iy, *iw, *ih, *radius);
            }
            cr.set_line_width(if high_contrast { 1.4 } else { 0.9 });
            color(cr, p.rim_stroke(), if high_contrast { 0.9 } else { 0.32 });
            cr.stroke()?;

            if let Some((cap_markup, (cx, cy, cw, _))) = caption {
                let lay = make_pango_layout(
                    cr,
                    cap_markup,
                    11.0,
                    FontWeight::Medium,
                    false,
                    false,
                    TextAlign::Center,
                    2.0,
                    *cw,
                    Some(2),
                );
                draw_pango_with_shadow(cr, &lay, *cx, *cy, p.text_suggestion, 0.9, p.text_shadow);
            }
        }
        LaidOutKind::Container {
            background,
            radius,
            children,
        } => {
            if let Some((bg_rgb, bg_a)) = background {
                rounded_rect(cr, node.x, node.y, node.w, node.h, *radius);
                color(cr, *bg_rgb, bg_a * material.control_opacity(0.32, 0.74));
                cr.fill_preserve()?;
                cr.set_line_width(if high_contrast { 1.2 } else { 0.85 });
                color(cr, p.capsule_border, if high_contrast { 0.85 } else { 0.25 });
                cr.stroke()?;
            }
            for child in children {
                if let Some((vt, vb)) = vis_range
                    && (child.y + child.h + 4.0 < vt || child.y - 4.0 > vb)
                {
                    continue;
                }
                draw_node(cr, child, state, material, high_contrast, p, vis_range)?;
            }
        }
        LaidOutKind::Table {
            headers,
            rows,
            alignments,
            col_widths,
            header_h,
            row_heights,
            striped,
            font_size,
            accent,
        } => {
            let radius = 9.0;
            cr.save()?;
            rounded_rect(cr, node.x, node.y, node.w, node.h, radius);
            cr.clip();

            // Base table backdrop
            color(cr, p.recessed_fill(), material.control_opacity(0.28, 0.68));
            cr.paint()?;

            let mut cy = node.y;
            let cell_pad_x = 8.0;
            if !headers.is_empty() && *header_h > 0.0 {
                cr.rectangle(node.x, cy, node.w, *header_h);
                color(cr, *accent, if high_contrast { 0.26 } else { 0.16 });
                cr.fill()?;

                let mut cx = node.x;
                for (c, h_markup) in headers.iter().enumerate() {
                    let cw = col_widths[c];
                    let lay = make_pango_layout(
                        cr,
                        h_markup,
                        *font_size,
                        FontWeight::Bold,
                        false,
                        false,
                        alignments[c],
                        1.5,
                        (cw - cell_pad_x * 2.0).max(12.0),
                        None,
                    );
                    let (_, th) = lay.pixel_size();
                    draw_pango_with_shadow(
                        cr,
                        &lay,
                        cx + cell_pad_x,
                        cy + (*header_h - f64::from(th)) * 0.5,
                        p.text_primary,
                        1.0,
                        p.text_shadow,
                    );
                    cx += cw;
                }
                cy += *header_h;
                cr.move_to(node.x, cy);
                cr.line_to(node.x + node.w, cy);
                cr.set_line_width(1.0);
                color(cr, p.divider, if high_contrast { 0.55 } else { 0.24 });
                cr.stroke()?;
            }

            for (ri, (row, &rh)) in rows.iter().zip(row_heights.iter()).enumerate() {
                if *striped && ri % 2 == 1 {
                    cr.rectangle(node.x, cy, node.w, rh);
                    color(cr, p.text_primary, 0.045);
                    cr.fill()?;
                }
                let mut cx = node.x;
                for (c, cell_markup) in row.iter().enumerate() {
                    let cw = col_widths[c];
                    let lay = make_pango_layout(
                        cr,
                        cell_markup,
                        *font_size,
                        FontWeight::Medium,
                        false,
                        false,
                        alignments[c],
                        1.5,
                        (cw - cell_pad_x * 2.0).max(12.0),
                        None,
                    );
                    let (_, th) = lay.pixel_size();
                    draw_pango_with_shadow(
                        cr,
                        &lay,
                        cx + cell_pad_x,
                        cy + (rh - f64::from(th)) * 0.5,
                        p.text_primary,
                        0.94,
                        p.text_shadow,
                    );
                    cx += cw;
                }
                cy += rh;
                if ri + 1 < rows.len() {
                    cr.move_to(node.x + 6.0, cy);
                    cr.line_to(node.x + node.w - 6.0, cy);
                    cr.set_line_width(0.75);
                    color(cr, p.divider, if high_contrast { 0.38 } else { 0.12 });
                    cr.stroke()?;
                }
            }
            cr.restore()?;

            rounded_rect(cr, node.x, node.y, node.w, node.h, radius);
            cr.set_line_width(if high_contrast { 1.2 } else { 0.85 });
            color(cr, p.capsule_border, if high_contrast { 0.8 } else { 0.26 });
            cr.stroke()?;
        }
        LaidOutKind::Code {
            content,
            language,
            font_size,
            text_y_offset,
        } => {
            rounded_rect(cr, node.x, node.y, node.w, node.h, 9.0);
            color(cr, p.recessed_fill(), material.control_opacity(0.48, 0.84));
            cr.fill_preserve()?;
            cr.set_line_width(if high_contrast { 1.2 } else { 0.85 });
            color(cr, p.capsule_border, if high_contrast { 0.8 } else { 0.28 });
            cr.stroke()?;

            if let Some(lang) = language {
                let lay = make_pango_layout(
                    cr,
                    &glib::markup_escape_text(lang),
                    9.5,
                    FontWeight::Semibold,
                    false,
                    true,
                    TextAlign::Right,
                    0.0,
                    (node.w - 20.0).max(20.0),
                    Some(1),
                );
                cr.move_to(node.x + 10.0, node.y + 6.0);
                color(cr, p.text_suggestion, 0.82);
                pangocairo::functions::show_layout(cr, &lay);
            }

            let lay = make_pango_layout(
                cr,
                content,
                *font_size,
                FontWeight::Normal,
                false,
                true,
                TextAlign::Left,
                2.0,
                (node.w - 24.0).max(20.0),
                None,
            );
            cr.move_to(node.x + 12.0, node.y + *text_y_offset);
            color(cr, p.text_capsule, 0.96);
            pangocairo::functions::show_layout(cr, &lay);
        }
        LaidOutKind::Quote {
            markup,
            font_size,
            accent,
        } => {
            rounded_rect(cr, node.x, node.y, node.w, node.h, 8.0);
            color(cr, *accent, if high_contrast { 0.20 } else { 0.11 });
            cr.fill()?;

            rounded_rect(cr, node.x + 3.0, node.y + 5.0, 3.0, (node.h - 10.0).max(6.0), 1.5);
            color(cr, *accent, 0.92);
            cr.fill()?;

            let lay = make_pango_layout(
                cr,
                markup,
                *font_size,
                FontWeight::Medium,
                true,
                false,
                TextAlign::Left,
                2.5,
                (node.w - 24.0).max(20.0),
                None,
            );
            draw_pango_with_shadow(cr, &lay, node.x + 15.0, node.y + 7.0, p.text_primary, 0.94, p.text_shadow);
        }
        LaidOutKind::List {
            items,
            font_size,
            accent,
        } => {
            let indent = 22.0;
            for (idx, item) in items.iter().enumerate() {
                let iy = node.y + item.y;
                if let Some((vt, vb)) = vis_range {
                    let next_y = items
                        .get(idx + 1)
                        .map_or(node.y + node.h, |next| node.y + next.y);
                    if next_y + 4.0 < vt {
                        continue;
                    }
                    if iy - 4.0 > vb {
                        break;
                    }
                }
                match item.marker {
                    ListMarker::Bullet => {
                        cr.new_path();
                        cr.arc(node.x + 8.0, iy + (*font_size * 0.62), 2.4, 0.0, TAU);
                        color(cr, *accent, 0.92);
                        cr.fill()?;
                    }
                    ListMarker::Number(n) => {
                        let num = format!("{n}.");
                        let lay = make_pango_layout(
                            cr,
                            &num,
                            (*font_size - 1.0).max(10.0),
                            FontWeight::Semibold,
                            false,
                            false,
                            TextAlign::Right,
                            0.0,
                            indent - 5.0,
                            Some(1),
                        );
                        cr.move_to(node.x, iy + 0.5);
                        color(cr, *accent, 0.94);
                        pangocairo::functions::show_layout(cr, &lay);
                    }
                    ListMarker::Checkbox(done) => {
                        let box_s = 13.0;
                        let bx = node.x + 2.0;
                        let by = iy + ((*font_size * 1.25 - box_s) * 0.5).max(1.0);
                        rounded_rect(cr, bx, by, box_s, box_s, 3.5);
                        if done {
                            color(cr, *accent, 0.92);
                            cr.fill()?;
                            cr.set_line_width(1.7);
                            cr.set_line_cap(LineCap::Round);
                            cr.set_line_join(LineJoin::Round);
                            cr.move_to(bx + 3.0, by + 6.8);
                            cr.line_to(bx + 5.6, by + 9.4);
                            cr.line_to(bx + 10.2, by + 3.8);
                            color(cr, p.text_primary, 0.98);
                            cr.stroke()?;
                        } else {
                            color(cr, p.recessed_fill(), material.control_opacity(0.38, 0.78));
                            cr.fill_preserve()?;
                            cr.set_line_width(1.2);
                            color(cr, p.capsule_border, if high_contrast { 0.9 } else { 0.52 });
                            cr.stroke()?;
                        }
                    }
                }
                let alpha = if matches!(item.marker, ListMarker::Checkbox(true)) {
                    0.74
                } else {
                    0.96
                };
                draw_cached_markup_with_shadow(
                    cr,
                    &item.markup,
                    *font_size,
                    FontWeight::Medium,
                    false,
                    false,
                    TextAlign::Left,
                    2.5,
                    (node.w - indent).max(20.0),
                    None,
                    node.x + indent,
                    iy,
                    p.text_primary,
                    alpha,
                    Some(p.text_shadow),
                )?;
            }
        }
        LaidOutKind::Button {
            button_index,
            label,
            icon,
            style,
            accent,
        } => {
            let btn = state.buttons.get(*button_index);
            let focus = btn.map_or(0.0, |b| b.focus.value.clamp(0.0, 1.0));
            let selected = state.selected_button == Some(*button_index);
            let pressed = state.pressed_button == Some(*button_index);
            let scale = if pressed {
                0.97
            } else {
                1.0 + 0.018 * focus
            };

            let eff_accent = match style {
                ButtonStyle::Danger => p.accent_windows,
                _ => *accent,
            };

            cr.save()?;
            cr.translate(node.x + node.w * 0.5, node.y + node.h * 0.5);
            if (scale - 1.0).abs() > 1e-4 {
                cr.scale(scale, scale);
            }
            rounded_rect(cr, -node.w * 0.5, -node.h * 0.5, node.w, node.h, 9.5);
            match style {
                ButtonStyle::Primary | ButtonStyle::Danger => {
                    let boost = if pressed { 0.14 } else { 0.10 * focus };
                    color(cr, eff_accent, (0.28 + boost).min(0.75));
                    cr.fill_preserve()?;
                    cr.set_line_width(if high_contrast { 1.6 } else { 1.1 });
                    color(cr, eff_accent, if high_contrast || selected || pressed { 0.98 } else { 0.68 });
                    cr.stroke()?;
                }
                ButtonStyle::Subtle => {
                    let alpha = if pressed {
                        0.26
                    } else if selected {
                        0.18
                    } else {
                        0.08 + 0.10 * focus
                    };
                    color(cr, p.text_primary, alpha);
                    cr.fill_preserve()?;
                    cr.set_line_width(if high_contrast { 1.4 } else { 0.85 });
                    color(cr, p.capsule_border, if high_contrast { 0.85 } else { 0.22 + 0.30 * focus });
                    cr.stroke()?;
                }
                ButtonStyle::Default => {
                    let boost = if pressed { 0.18 } else { 0.10 * focus };
                    color(cr, p.recessed_fill(), (material.control_opacity(0.45, 0.82) + boost).min(0.95));
                    cr.fill_preserve()?;
                    cr.set_line_width(if high_contrast { 1.5 } else { 0.95 });
                    let border_tint = lerp_rgb(p.capsule_border, eff_accent, 0.45 * focus);
                    color(
                        cr,
                        border_tint,
                        if high_contrast {
                            0.95
                        } else if pressed || selected {
                            0.74
                        } else {
                            0.36 + 0.28 * focus
                        },
                    );
                    cr.stroke()?;
                }
            }

            let show_badge = state.shortcuts && *button_index < 9 && node.w >= 68.0;
            let badge_reserve = if show_badge { 24.0 } else { 0.0 };
            let icon_pb = icon
                .as_deref()
                .and_then(|s| state.images.get(s))
                .and_then(|o| o.as_ref());
            let icon_w = if icon_pb.is_some() { 18.0 } else { 0.0 };
            let text_w = (node.w - 18.0 - badge_reserve - icon_w).max(20.0);
            let label_cx = (icon_w * 0.5) - (badge_reserve * 0.42);
            if let Some(pb) = icon_pb {
                let (tw, _) = measure_text(label, 12.5, true);
                let total = (f64::from(tw).min(text_w) + 18.0).min(node.w - 16.0 - badge_reserve);
                let ix = label_cx - total * 0.5;
                draw_pixbuf_fitted(cr, pb, ix, -7.5, 15.0, 15.0, ImageFit::Contain)?;
            }
            draw_cached_centered_text(
                cr,
                label,
                12.5,
                true,
                (label_cx, 0.0),
                text_w,
                p.text_primary,
                p.text_shadow,
                1.0,
            )?;

            if show_badge {
                let badge_str = (*button_index + 1).to_string();
                let bw = 17.0;
                let bh = 15.5;
                let bx = node.w * 0.5 - bw - 7.0;
                let by = -bh * 0.5;
                rounded_rect(cr, bx, by, bw, bh, 4.5);
                let pill_tint = if matches!(style, ButtonStyle::Primary | ButtonStyle::Danger) {
                    eff_accent
                } else {
                    p.capsule_border
                };
                color(cr, pill_tint, if selected || pressed { 0.30 } else { 0.16 });
                cr.fill_preserve()?;
                cr.set_line_width(0.75);
                color(cr, pill_tint, if selected || pressed { 0.65 } else { 0.36 });
                cr.stroke()?;
                draw_cached_centered_text(
                    cr,
                    &badge_str,
                    9.5,
                    true,
                    (bx + bw * 0.5, 0.0),
                    bw,
                    p.text_primary,
                    p.text_shadow,
                    0.9,
                )?;
            }
            cr.restore()?;
        }
        LaidOutKind::ProgressBar {
            fraction,
            label,
            value_text,
            bar_h,
            accent,
        } => {
            let has_header = label.is_some() || value_text.is_some();
            if let Some(lbl) = label {
                draw_cached_label(
                    cr,
                    lbl,
                    11.5,
                    true,
                    node.x,
                    node.y + 7.5,
                    (node.w - 64.0).max(32.0),
                    EllipsizeMode::End,
                    p.text_primary,
                    0.94,
                )?;
            }
            if let Some(val) = value_text {
                let lay = make_pango_layout(
                    cr,
                    &glib::markup_escape_text(val),
                    11.0,
                    FontWeight::Semibold,
                    false,
                    false,
                    TextAlign::Right,
                    0.0,
                    node.w,
                    Some(1),
                );
                cr.move_to(node.x, node.y + 1.0);
                color(cr, p.text_suggestion, 0.95);
                pangocairo::functions::show_layout(cr, &lay);
            }
            let ty = node.y + if has_header { 18.0 } else { 1.0 };
            let r = bar_h * 0.5;
            rounded_rect(cr, node.x, ty, node.w, *bar_h, r);
            color(cr, p.recessed_fill(), material.control_opacity(0.42, 0.82));
            cr.fill_preserve()?;
            cr.set_line_width(if high_contrast { 1.2 } else { 0.8 });
            color(cr, p.capsule_border, if high_contrast { 0.85 } else { 0.30 });
            cr.stroke()?;

            let fill_w = (node.w * fraction).clamp(0.0, node.w);
            if fill_w > 1.0 {
                rounded_rect(cr, node.x, ty, fill_w.max(*bar_h).min(node.w), *bar_h, r);
                color(cr, *accent, 0.94);
                cr.fill()?;
            }
        }
        LaidOutKind::ProgressRing {
            fraction,
            ring_diameter,
            thickness,
            value_text,
            label,
            accent,
        } => {
            let cx = node.x + node.w * 0.5;
            let r = (ring_diameter - thickness) * 0.5;
            let cy = node.y + ring_diameter * 0.5;

            cr.save()?;
            cr.set_line_width(*thickness);
            cr.set_line_cap(LineCap::Round);
            cr.new_path();
            cr.arc(cx, cy, r, 0.0, TAU);
            color(cr, p.recessed_fill(), material.control_opacity(0.46, 0.84));
            cr.stroke_preserve()?;
            color(cr, p.divider, if high_contrast { 0.36 } else { 0.16 });
            cr.stroke()?;

            if *fraction > 0.002 {
                cr.new_path();
                cr.arc(cx, cy, r, -FRAC_PI_2, -FRAC_PI_2 + TAU * fraction);
                color(cr, *accent, 0.95);
                cr.stroke()?;
            }
            cr.restore()?;

            if let Some(val) = value_text {
                let sz = (ring_diameter * 0.22).clamp(10.0, 17.0);
                draw_cached_centered_text(
                    cr,
                    val,
                    sz,
                    true,
                    (cx, cy),
                    (ring_diameter - thickness * 2.4).max(20.0),
                    p.text_primary,
                    p.text_shadow,
                    0.98,
                )?;
            }
            if let Some(lbl) = label {
                draw_cached_centered_text(
                    cr,
                    lbl,
                    11.0,
                    false,
                    (cx, node.y + ring_diameter + 9.0),
                    node.w,
                    p.text_suggestion,
                    p.text_shadow,
                    0.92,
                )?;
            }
        }
        LaidOutKind::Badge {
            label,
            icon,
            accent,
        } => {
            let r = node.h * 0.5;
            rounded_rect(cr, node.x, node.y, node.w, node.h, r);
            color(cr, *accent, if high_contrast { 0.30 } else { 0.18 });
            cr.fill_preserve()?;
            cr.set_line_width(if high_contrast { 1.3 } else { 0.9 });
            color(cr, *accent, if high_contrast { 0.95 } else { 0.55 });
            cr.stroke()?;

            let icon_pb = icon
                .as_deref()
                .and_then(|s| state.images.get(s))
                .and_then(|o| o.as_ref());
            let mut text_x = node.x + node.w * 0.5;
            let mut text_w = (node.w - 14.0).max(16.0);
            if let Some(pb) = icon_pb {
                draw_pixbuf_fitted(
                    cr,
                    pb,
                    node.x + 8.0,
                    node.y + (node.h - 13.0) * 0.5,
                    13.0,
                    13.0,
                    ImageFit::Contain,
                )?;
                text_x = node.x + 24.0 + (node.w - 30.0) * 0.5;
                text_w = (node.w - 30.0).max(12.0);
            }
            draw_cached_centered_text(
                cr,
                label,
                11.5,
                true,
                (text_x, node.y + node.h * 0.5),
                text_w,
                p.text_primary,
                p.text_shadow,
                0.98,
            )?;
        }
        LaidOutKind::Stat {
            label,
            value,
            detail,
            layout,
            accent,
        } => match layout {
            StatLayout::Horizontal => {
                rounded_rect(cr, node.x, node.y, node.w, node.h, 8.0);
                color(cr, p.recessed_fill(), material.control_opacity(0.26, 0.62));
                cr.fill()?;

                let cy = if detail.is_some() {
                    node.y + 11.5
                } else {
                    node.y + node.h * 0.5
                };
                draw_cached_label(
                    cr,
                    label,
                    12.0,
                    false,
                    node.x + 10.0,
                    cy,
                    node.w * 0.52,
                    EllipsizeMode::End,
                    p.text_suggestion,
                    0.94,
                )?;
                let val_lay = make_pango_layout(
                    cr,
                    &glib::markup_escape_text(value),
                    12.5,
                    FontWeight::Bold,
                    false,
                    false,
                    TextAlign::Right,
                    0.0,
                    (node.w - 20.0).max(20.0),
                    Some(1),
                );
                let (_, vh) = val_lay.pixel_size();
                draw_pango_with_shadow(
                    cr,
                    &val_lay,
                    node.x + 10.0,
                    cy - f64::from(vh) * 0.5,
                    *accent,
                    0.98,
                    p.text_shadow,
                );
                if let Some(det) = detail {
                    draw_cached_label(
                        cr,
                        det,
                        10.0,
                        false,
                        node.x + 10.0,
                        node.y + 26.5,
                        (node.w - 20.0).max(20.0),
                        EllipsizeMode::End,
                        p.text_suggestion,
                        0.78,
                    )?;
                }
            }
            StatLayout::Stacked => {
                rounded_rect(cr, node.x, node.y, node.w, node.h, 10.0);
                color(cr, p.recessed_fill(), material.control_opacity(0.28, 0.64));
                cr.fill_preserve()?;
                cr.set_line_width(if high_contrast { 1.1 } else { 0.75 });
                color(cr, p.capsule_border, if high_contrast { 0.75 } else { 0.22 });
                cr.stroke()?;

                let cx = node.x + node.w * 0.5;
                let inner_w = (node.w - 14.0).max(20.0);
                draw_cached_centered_text(
                    cr,
                    value,
                    18.0,
                    true,
                    (cx, node.y + 15.0),
                    inner_w,
                    *accent,
                    p.text_shadow,
                    0.98,
                )?;
                draw_cached_centered_text(
                    cr,
                    label,
                    11.0,
                    false,
                    (cx, node.y + 32.0),
                    inner_w,
                    p.text_suggestion,
                    p.text_shadow,
                    0.92,
                )?;
                if let Some(det) = detail {
                    draw_cached_centered_text(
                        cr,
                        det,
                        9.5,
                        false,
                        (cx, node.y + 46.0),
                        inner_w,
                        p.text_suggestion,
                        p.text_shadow,
                        0.76,
                    )?;
                }
            }
        },
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_cached_markup_with_shadow(
    cr: &Context,
    markup: &str,
    size: f64,
    weight: FontWeight,
    italic: bool,
    mono: bool,
    align: TextAlign,
    line_spacing: f64,
    max_width: f64,
    max_lines: Option<usize>,
    x: f64,
    y: f64,
    fg: Rgb,
    alpha: f64,
    shadow: Option<Rgb>,
) -> Result<(), cairo::Error> {
    if markup.is_empty() || alpha <= 0.004 {
        return Ok(());
    }
    struct MarkupEntry {
        family: String,
        markup: String,
        size_bits: u64,
        weight: u8,
        italic: bool,
        mono: bool,
        align: u8,
        spacing_bits: u64,
        max_w_px: i32,
        max_lines: usize,
        sx: u64,
        sy: u64,
        layout: gtk::pango::Layout,
    }
    thread_local! {
        static CACHE: RefCell<HashMap<u64, Vec<MarkupEntry>>> = RefCell::new(HashMap::with_capacity(64));
        static CACHE_LEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let (sx, sy) = raster_device_scale(cr);
    let weight_code = match weight {
        FontWeight::Normal => 0,
        FontWeight::Medium => 1,
        FontWeight::Semibold => 2,
        FontWeight::Bold => 3,
    };
    let align_code = match align {
        TextAlign::Left => 0,
        TextAlign::Center => 1,
        TextAlign::Right => 2,
    };
    let max_w_px = if max_width > 0.0 {
        max_width.round().max(1.0) as i32
    } else {
        0
    };
    let max_lines_val = max_lines.unwrap_or(0);
    let family = if mono {
        "Monospace".to_owned()
    } else {
        active_font_family()
    };
    let size_bits = size.to_bits();
    let spacing_bits = line_spacing.to_bits();
    let sx_bits = sx.to_bits();
    let sy_bits = sy.to_bits();
    let hash = {
        let mut h = DefaultHasher::new();
        family.hash(&mut h);
        markup.hash(&mut h);
        size_bits.hash(&mut h);
        weight_code.hash(&mut h);
        italic.hash(&mut h);
        mono.hash(&mut h);
        align_code.hash(&mut h);
        spacing_bits.hash(&mut h);
        max_w_px.hash(&mut h);
        max_lines_val.hash(&mut h);
        sx_bits.hash(&mut h);
        sy_bits.hash(&mut h);
        h.finish()
    };
    let layout = CACHE.with(|cache| {
        if let Some(entries) = cache.borrow().get(&hash) {
            for e in entries {
                if e.size_bits == size_bits
                    && e.weight == weight_code
                    && e.italic == italic
                    && e.mono == mono
                    && e.align == align_code
                    && e.spacing_bits == spacing_bits
                    && e.max_w_px == max_w_px
                    && e.max_lines == max_lines_val
                    && e.sx == sx_bits
                    && e.sy == sy_bits
                    && e.family == family
                    && e.markup == markup
                {
                    return e.layout.clone();
                }
            }
        }
        let built = make_pango_layout(
            cr,
            markup,
            size,
            weight,
            italic,
            mono,
            align,
            line_spacing,
            max_width,
            max_lines,
        );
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
        map.entry(hash).or_default().push(MarkupEntry {
            family,
            markup: markup.to_owned(),
            size_bits,
            weight: weight_code,
            italic,
            mono,
            align: align_code,
            spacing_bits,
            max_w_px,
            max_lines: max_lines_val,
            sx: sx_bits,
            sy: sy_bits,
            layout: built.clone(),
        });
        built
    });
    pangocairo::functions::update_layout(cr, &layout);
    if let Some(sh) = shadow {
        draw_pango_with_shadow(cr, &layout, x, y, fg, alpha, sh);
    } else {
        cr.move_to(x, y);
        color(cr, fg, alpha);
        pangocairo::functions::show_layout(cr, &layout);
        cr.new_path();
    }
    Ok(())
}

fn draw_pango_with_shadow(
    cr: &Context,
    layout: &gtk::pango::Layout,
    x: f64,
    y: f64,
    fg: Rgb,
    alpha: f64,
    shadow: Rgb,
) {
    cr.move_to(x, y + 1.0);
    color(cr, shadow, 0.55 * alpha);
    pangocairo::functions::show_layout(cr, layout);
    cr.move_to(x, y);
    color(cr, fg, alpha);
    pangocairo::functions::show_layout(cr, layout);
    cr.new_path();
}

fn draw_pixbuf_fitted(
    cr: &Context,
    pb: &Pixbuf,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    fit: ImageFit,
) -> Result<(), cairo::Error> {
    let pw = f64::from(pb.width().max(1));
    let ph = f64::from(pb.height().max(1));
    let (sx, sy) = match fit {
        ImageFit::Contain => {
            let s = (w / pw).min(h / ph);
            (s, s)
        }
        ImageFit::Cover => {
            let s = (w / pw).max(h / ph);
            (s, s)
        }
        ImageFit::Fill => (w / pw, h / ph),
    };
    let draw_w = pw * sx;
    let draw_h = ph * sy;
    let ox = x + (w - draw_w) * 0.5;
    let oy = y + (h - draw_h) * 0.5;

    cr.save()?;
    cr.translate(ox, oy);
    cr.scale(sx, sy);
    if let Ok(surf) = pixbuf_surface(pb) {
        cr.set_source_surface(&surf, 0.0, 0.0)?;
    } else {
        cr.set_source_pixbuf(pb, 0.0, 0.0);
    }
    cr.paint()?;
    cr.restore()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::circle::{CircleBlock, CircleConfig};
    use crate::config::Action;

    fn sample_view<'a>(motion: &'a Motion, palette: &'a Palette) -> View<'a> {
        View {
            favorites: Default::default(),
            motion,
            palette,
            count: 0,
            pressed: None,
            title: "Circle Demo",
            query: "",
            suggestion: "",
            status: "",
            page: None,
            high_contrast: false,
            solid: false,
            translucency: 70,
            blur: true,
            blur_available: true,
            loading_accent: None,
            focus_item_accent: false,
            staging_badge: None,
            progress: None,
            drives: &[],
        }
    }

    #[test]
    fn bounds_stays_perfectly_circular_from_ring_and_morphs_smoothly_from_grid() {
        // Ring -> Circle keeps width == height and radius == width / 2 at every step.
        let mut motion = Motion::default();
        motion.set_circle(true, 440.0);
        for _ in 0..40 {
            motion.advance(1.0 / 120.0);
            let b = Bounds::new((1920.0, 1080.0), (960.0, 540.0), false, &motion);
            assert!((b.width - b.height).abs() < 1e-6);
            assert!((b.radius - b.width * 0.5).abs() < 1e-6);
        }
        motion.update(vec![], None, false);
        let settled = Bounds::new((1920.0, 1080.0), (960.0, 540.0), false, &motion);
        assert!((settled.width - 440.0).abs() < 1e-4);
        assert!((settled.radius - 220.0).abs() < 1e-4);
        assert_eq!(settled.hole, 0.0);

        // Grid -> Circle keeps hole == 0 throughout and morphs radius smoothly from BOX_RADIUS -> 220.
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.update(vec![], None, false);
        let start_b = Bounds::new((1920.0, 1080.0), (960.0, 540.0), false, &motion);
        assert!(start_b.radius < 25.0);
        motion.set_circle(true, 440.0);
        let mut prev_r = start_b.radius;
        for _ in 0..40 {
            motion.advance(1.0 / 120.0);
            let b = Bounds::new((1920.0, 1080.0), (960.0, 540.0), false, &motion);
            assert_eq!(b.hole, 0.0);
            assert!(b.radius >= prev_r - 1e-6);
            prev_r = b.radius;
        }
    }

    #[test]
    fn circle_layout_centers_short_content_enables_scroll_on_overflow_and_hits_buttons() {
        let palette = Palette::default();
        // Short content: vertically centered, no scroll.
        let short_cfg: CircleConfig = serde_json::from_str(
            r#"{
                "size": 380,
                "blocks": [
                    "Hello **Circle**",
                    { "type": "button", "label": "Run", "action": "true" }
                ]
            }"#,
        )
        .unwrap();
        let blocks = short_cfg.expand_blocks(std::path::Path::new("."));
        let short_state = CircleViewState::new(
            "Short".into(),
            short_cfg,
            blocks,
            HashMap::new(),
            true,
            palette.accent_custom,
        );
        assert_eq!(short_state.max_scroll, 0.0);
        assert!((short_state.base_y + short_state.content_h * 0.5).abs() < 1e-6);
        assert_eq!(short_state.buttons.len(), 1);

        let mut motion = Motion::default();
        motion.set_circle(true, 380.0);
        motion.update(vec![], None, false);
        let bounds = Bounds::new((1280.0, 800.0), (640.0, 400.0), false, &motion);
        let (bx, by, bw, bh) = short_state.buttons[0].rect;
        let hit_pos = (
            bounds.cx + (bx + bw * 0.5) * bounds.scale,
            bounds.cy + (by + bh * 0.5) * bounds.scale,
        );
        assert_eq!(short_state.hit_button(bounds, hit_pos), Some(0));

        // Tall overflowing markdown + button at bottom: scrolling brings button into hit area.
        let mut long_md = String::new();
        for i in 0..24 {
            long_md.push_str(&format!("- Item number **{i}** with extra details\n"));
        }
        let mut long_cfg: CircleConfig = serde_json::from_str(r#"{ "size": 360 }"#).unwrap();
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
        let blocks = long_cfg.expand_blocks(std::path::Path::new("."));
        let mut long_state = CircleViewState::new(
            "Long".into(),
            long_cfg,
            blocks,
            HashMap::new(),
            true,
            palette.accent_custom,
        );
        assert!(long_state.max_scroll > 50.0);
        long_state.ensure_button_visible(0, true);
        assert!(long_state.scroll_y > 0.0);

        // Smoke-render across morph stages onto a headless Cairo surface.
        let surf = ImageSurface::create(Format::ARgb32, 900, 700).unwrap();
        let cr = Context::new(&surf).unwrap();
        for step in [0.0, 0.04, 10.0] {
            let mut m = Motion::default();
            m.set_circle(true, 400.0);
            m.advance(step);
            let b = Bounds::new((900.0, 700.0), (450.0, 350.0), false, &m);
            let v = sample_view(&m, &palette);
            draw_circle(&cr, b, &v, &mut long_state, Some("F1")).unwrap();
        }
    }

    #[test]
    fn circle_morph_from_ring_and_grid_stays_inside_damage_rect_and_renders_all_widgets() {
        let palette = Palette::default();
        let demo_json = r##"{
            "size": 470,
            "padding": 18,
            "spacing": 9,
            "align": "center",
            "blocks": [
                { "type": "text", "content": "**Arch Linux** · *Hyprland*", "size": 14.5 },
                {
                    "type": "row",
                    "gap": 7,
                    "wrap": true,
                    "items": [
                        { "type": "badge", "label": "Wayland", "accent": "wifi" },
                        { "type": "badge", "label": "6.14", "accent": "bluetooth" },
                        { "type": "badge", "label": "HiDPI", "accent": "apps" }
                    ]
                },
                {
                    "type": "row",
                    "gap": 18,
                    "items": [
                        { "type": "progress", "style": "ring", "label": "CPU", "value": 34, "max": 100, "accent": "apps" },
                        { "type": "progress", "style": "ring", "label": "RAM", "value": 68, "max": 100, "accent": "bluetooth" }
                    ]
                },
                { "type": "progress", "style": "bar", "label": "Battery", "value": 0.82, "accent": "wifi" },
                {
                    "type": "row",
                    "gap": 8,
                    "items": [
                        { "type": "stat", "label": "Uptime", "value": "6h 14m", "layout": "stacked", "accent": "custom" },
                        { "type": "stat", "label": "Temp", "value": "46°C", "layout": "stacked", "accent": "wifi" }
                    ]
                },
                { "type": "divider" },
                {
                    "type": "row",
                    "gap": 10,
                    "items": [
                        { "type": "button", "label": "Refresh", "style": "primary", "action": { "reload": true } },
                        { "type": "button", "label": "Notes", "style": "default", "action": "true" }
                    ]
                }
            ]
        }"##;
        let dash_cfg: CircleConfig = serde_json::from_str(demo_json).unwrap();
        let dash_blocks = dash_cfg.expand_blocks(std::path::Path::new("."));
        let mut dash = CircleViewState::new(
            "System Overview".into(),
            dash_cfg,
            dash_blocks,
            HashMap::new(),
            true,
            palette.accent_custom,
        );
        dash.set_selected_button(Some(0), true);

        let ring_items: Vec<Item> = ["Files", "Apps", "Windows", "Wi-Fi", "Bluetooth", "Settings"]
            .into_iter()
            .map(|l| Item {
                label: l.into(),
                icon: Icon::Folder,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            })
            .collect();

        let (w, h) = (960, 720);
        let check_frame = |motion: &Motion, state: &mut CircleViewState, dump_name: Option<&str>| {
            let mut surf = ImageSurface::create(Format::ARgb32, w, h).unwrap();
            let b = Bounds::new((f64::from(w), f64::from(h)), (480.0, 360.0), false, motion);
            {
                let cr = Context::new(&surf).unwrap();
                let v = sample_view(motion, &palette);
                draw_circle(&cr, b, &v, state, Some("F1")).unwrap();
            }
            if let Some(name) = dump_name
                && let Ok(dir) = std::env::var("RECIRCLES_CIRCLE_PREVIEW_DIR")
            {
                let out_path = std::path::Path::new(&dir).join(name);
                let mut bg = ImageSurface::create(Format::ARgb32, w, h).unwrap();
                {
                    let cr = Context::new(&bg).unwrap();
                    cr.set_source_rgb(0.09, 0.08, 0.11);
                    cr.paint().unwrap();
                    cr.set_source_surface(&surf, 0.0, 0.0).unwrap();
                    cr.paint().unwrap();
                }
                bg.flush();
                let bg_stride = bg.stride() as usize;
                let bg_data = bg.data().unwrap();
                let mut rgba = vec![0u8; (w * h * 4) as usize];
                for py in 0..h as usize {
                    let src_row = &bg_data[py * bg_stride..py * bg_stride + w as usize * 4];
                    let dst_row = &mut rgba[py * w as usize * 4..(py + 1) * w as usize * 4];
                    for px in 0..w as usize {
                        // Cairo ARgb32 on little-endian is BGRA premultiplied (opaque bg => a=255).
                        dst_row[px * 4] = src_row[px * 4 + 2];
                        dst_row[px * 4 + 1] = src_row[px * 4 + 1];
                        dst_row[px * 4 + 2] = src_row[px * 4];
                        dst_row[px * 4 + 3] = 255;
                    }
                }
                let pb = Pixbuf::from_bytes(
                    &glib::Bytes::from_owned(rgba),
                    gtk::gdk_pixbuf::Colorspace::Rgb,
                    true,
                    8,
                    w,
                    h,
                    w * 4,
                );
                pb.savev(out_path, "png", &[]).unwrap();
            }
            surf.flush();
            let dmg = b.damage_rect();
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let mut non_zero = 0usize;
            for py in 0..h {
                let row = &data[py as usize * stride..py as usize * stride + w as usize * 4];
                for px in 0..w {
                    let a = row[px as usize * 4 + 3];
                    if a > 0 {
                        non_zero += 1;
                        assert!(
                            px >= dmg.x()
                                && px < dmg.x() + dmg.width()
                                && py >= dmg.y()
                                && py < dmg.y() + dmg.height(),
                            "painted pixel ({px}, {py}) fell outside damage_rect {dmg:?}"
                        );
                    }
                }
            }
            assert!(non_zero > 5_000, "expected visible circle rendering");
        };

        // Ring -> Circle mid-morph & settled dashboard.
        let mut motion = Motion::default();
        motion.update(ring_items.clone(), Some(0), false);
        motion.set_circle(true, dash.diameter());
        motion.update(vec![], None, true);
        motion.advance(0.055);
        check_frame(&motion, &mut dash, Some("ring_to_circle_mid.png"));
        for _ in 0..120 {
            if !motion.advance(1.0 / 120.0) {
                break;
            }
        }
        check_frame(&motion, &mut dash, Some("circle_dashboard.png"));

        // Grid -> Circle mid-morph.
        let grid_items: Vec<Item> = (0..12)
            .map(|i| Item {
                label: format!("Item {i}"),
                icon: Icon::App,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            })
            .collect();
        let mut grid_motion = Motion::default();
        grid_motion.set_box(true);
        grid_motion.update(grid_items, Some(1), false);
        grid_motion.set_circle(true, dash.diameter());
        grid_motion.update(vec![], None, true);
        grid_motion.advance(0.055);
        check_frame(&grid_motion, &mut dash, Some("grid_to_circle_mid.png"));

        // Rich Markdown document with table, code block, quote, task list & curved arc scrollbar.
        let md_doc = "\
## Shortcuts & Tasks

Use **Tab** to focus buttons or *scroll* with the wheel.

> Native Cairo glass — zero webview overhead.

- [x] Critically damped **Ring → Circle** morph
- [x] Smooth **Grid → Circle** morph
- [ ] Write your own custom menu

| Action | Key |
| :--- | ---: |
| Scroll | `Up / Down` |
| Back | `Esc` |
| Trigger | `1–9` |

```json
{ \"layout\": \"circle\", \"size\": 420 }
```
";
        let md_cfg = CircleConfig {
            size: Some(crate::circle::CircleSize::Px(420.0)),
            align: Some(TextAlign::Left),
            text: Some(md_doc.into()),
            ..CircleConfig::default()
        };
        let md_blocks = md_cfg.expand_blocks(std::path::Path::new("."));
        let mut md_state = CircleViewState::new(
            "Markdown Guide".into(),
            md_cfg,
            md_blocks,
            HashMap::new(),
            true,
            palette.accent_custom,
        );
        md_state.scroll_to(md_state.max_scroll * 0.45, true);
        let mut settled_m = Motion::default();
        settled_m.set_circle(true, md_state.diameter());
        settled_m.update(vec![], None, false);
        check_frame(&settled_m, &mut md_state, Some("circle_markdown_scroll.png"));
    }

    #[test]
    fn windowed_circle_view_renders_in_rectangular_frame_with_straight_scrollbar_and_button_hits() {
        let palette = Palette::default();
        let mut long_md = String::new();
        for i in 0..22 {
            long_md.push_str(&format!("- Row **{i}** with detailed text inside windowed mode\n"));
        }
        let mut cfg: CircleConfig = serde_json::from_str(r#"{ "size": 360 }"#).unwrap();
        cfg.text = Some(long_md);
        cfg.blocks.push(CircleBlock::Button {
            label: "Action".into(),
            icon: None,
            action: Some(Box::new(Action::Command("true".into()))),
            right_click: None,
            style: ButtonStyle::Primary,
            accent: None,
            full_width: true,
            margin: None,
        });
        let blocks = cfg.expand_blocks(std::path::Path::new("."));
        let mut state = CircleViewState::new(
            "System Info".into(),
            cfg,
            blocks,
            HashMap::new(),
            true,
            palette.accent_custom,
        );

        let mut motion = Motion::default();
        motion.set_windowed(true, false);
        motion.set_circle(true, state.diameter());
        motion.update(vec![], None, false);

        let b = Bounds::new_windowed((602.0, 468.0), false, &motion, 1.0);
        let surf = ImageSurface::create(Format::ARgb32, 602, 468).unwrap();
        let cr = Context::new(&surf).unwrap();
        let view = sample_view(&motion, &palette);
        let mask = draw_circle(&cr, b, &view, &mut state, Some("F1")).unwrap();
        assert_eq!(mask.num_rectangles(), 1);
        assert_eq!(mask.rectangle(0), RectangleInt::new(0, 0, 602, 468));
        assert!(state.max_scroll > 40.0);

        // Straight scrollbar on right edge grabs and scrolls cleanly to the bottom.
        let (thumb_top, thumb_h) = state.rect_thumb(b).expect("rect scrollbar thumb");
        let grab_pos = (b.cx + b.width * 0.5 - 8.0, b.cy + thumb_top + thumb_h * 0.5);
        let grab = state.grab_arc_scrollbar(b, grab_pos).expect("grab rect thumb");
        state.drag_arc_to(b, (grab_pos.0, b.cy + b.height * 0.5 - b.footer - 2.0), grab, true);
        assert!((state.scroll_y - state.max_scroll).abs() < 1.0);

        // Button at bottom is now visible and hittable inside the rectangular body.
        let (bx, by, bw, bh) = state.buttons[0].rect;
        let hit_pos = (
            b.cx + (bx + bw * 0.5) * b.scale,
            b.cy + (by + bh * 0.5 - state.scroll_y) * b.scale,
        );
        assert_eq!(state.hit_button(b, hit_pos), Some(0));
    }

    #[test]
    fn image_nodes_offset_with_vertical_centering_and_row_alignment() {
        let palette = Palette::default();
        let blocks = vec![
            CircleBlock::Image {
                src: "avatar".into(),
                width: Some(48.0),
                height: Some(48.0),
                fit: ImageFit::Contain,
                radius: Some(12.0),
                circle: false,
                align: Some(TextAlign::Center),
                caption: Some("Icon".into()),
                margin: None,
            },
            CircleBlock::plain_text("Headline".into()),
        ];
        let cfg = CircleConfig {
            size: Some(crate::circle::CircleSize::Px(420.0)),
            show_title: Some(false),
            ..Default::default()
        };
        let state = CircleViewState::new(
            String::new(),
            cfg,
            blocks,
            HashMap::new(),
            false,
            palette.accent_custom,
        );
        assert_eq!(state.nodes.len(), 2);
        let img_node = &state.nodes[0];
        let text_node = &state.nodes[1];
        assert!(img_node.y < -10.0, "content should be vertically centered");
        match &img_node.kind {
            LaidOutKind::Image {
                img_rect: (_, iy, _, ih),
                caption,
                ..
            } => {
                assert!(
                    (*iy - img_node.y).abs() < 0.01,
                    "img_rect.y ({iy}) must match offset node.y ({})",
                    img_node.y
                );
                assert!(
                    *iy + *ih < text_node.y,
                    "image bottom ({}) must sit above following text ({})",
                    iy + ih,
                    text_node.y
                );
                let (_, (_, cy, _, _)) = caption.as_ref().expect("caption present");
                assert!(
                    *cy > *iy + *ih && *cy < text_node.y,
                    "caption ({cy}) must sit between image bottom and following text"
                );
            }
            _ => panic!("expected image node first"),
        }
    }

    #[test]
    fn help_key_hint_renders_and_hit_tests_in_circle_and_windowed_modes() {
        let palette = Palette::default();
        let cfg = CircleConfig {
            size: Some(crate::circle::CircleSize::Px(380.0)),
            ..Default::default()
        };
        let blocks = vec![CircleBlock::plain_text("Short card".into())];
        let mut state = CircleViewState::new(
            "Info".into(),
            cfg,
            blocks,
            HashMap::new(),
            true,
            palette.accent_custom,
        );

        assert_eq!(
            crate::config::KeybindsConfig::default().help_key_label().as_deref(),
            Some("F1")
        );

        let mut motion = Motion::default();
        motion.set_circle(true, state.diameter());
        motion.advance(10.0);
        let b = Bounds::new((800.0, 600.0), (400.0, 300.0), false, &motion);
        let v = sample_view(&motion, &palette);

        let mut without = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
        {
            let cr = Context::new(&without).unwrap();
            draw_circle(&cr, b, &v, &mut state, None).unwrap();
        }
        let mut with_f1 = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
        {
            let cr = Context::new(&with_f1).unwrap();
            draw_circle(&cr, b, &v, &mut state, Some("F1")).unwrap();
        }

        let (bx, by, bw, bh) = help_hint_rect(b, &state, "F1").expect("circle help hint rect");
        let center_pos = (
            b.cx + (bx + bw * 0.5) * b.scale,
            b.cy + (by + bh * 0.5) * b.scale,
        );
        assert!(hit_help_hint(b, &state, center_pos, Some("F1")));
        assert!(!hit_help_hint(b, &state, center_pos, None));
        assert!(!hit_help_hint(b, &state, (b.cx, b.cy), Some("F1")));

        let stride_a = without.stride() as usize;
        let stride_b = with_f1.stride() as usize;
        let data_a = without.data().unwrap();
        let data_b = with_f1.data().unwrap();
        let x0 = (b.cx + bx * b.scale).floor().max(0.0) as usize;
        let y0 = (b.cy + by * b.scale).floor().max(0.0) as usize;
        let x1 = (b.cx + (bx + bw) * b.scale).ceil().min(800.0) as usize;
        let y1 = (b.cy + (by + bh) * b.scale).ceil().min(600.0) as usize;
        let mut diff_pixels = 0usize;
        for py in y0..y1 {
            for px in x0..x1 {
                let ia = py * stride_a + px * 4;
                let ib = py * stride_b + px * 4;
                if data_a[ia..ia + 4] != data_b[ib..ib + 4] {
                    diff_pixels += 1;
                }
            }
        }
        assert!(
            diff_pixels > 40,
            "expected F1 hint pill to paint visible pixels in bottom pole, got {diff_pixels}"
        );

        let mut win_motion = Motion::default();
        win_motion.set_windowed(true, false);
        win_motion.set_circle(true, state.diameter());
        win_motion.update(vec![], None, false);
        let wb = Bounds::new_windowed((602.0, 468.0), false, &win_motion, 1.0);
        let (wbx, wby, wbw, wbh) = help_hint_rect(wb, &state, "F1").expect("windowed help hint rect");
        let wcenter = (
            wb.cx + (wbx + wbw * 0.5) * wb.scale,
            wb.cy + (wby + wbh * 0.5) * wb.scale,
        );
        assert!(hit_help_hint(wb, &state, wcenter, Some("F1")));
        assert!(!hit_help_hint(wb, &state, (wb.cx, wb.cy), Some("F1")));
    }
}
