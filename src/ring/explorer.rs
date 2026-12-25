//! One critically damped spring moves the glass outline, its cutout, and each
//! item from the ring's coordinates into the grid. Input uses the same live
//! presentation geometry.
use super::*;
use crate::menu::{GRID_COLUMNS, GRID_ROWS, LIST_ROWS, PAGE_SIZE};
use crate::motion::{Layout, Sector};
use crate::settings::SliderField;
use gtk::cairo::LinearGradient;

pub(super) const CELL_W: f64 = 142.0;
pub(super) const CELL_H: f64 = 110.0;
pub(super) const LEFT: f64 = 16.0;
const RIGHT_PAD: f64 = 18.0;
pub(super) const WIDTH: f64 = LEFT + GRID_COLUMNS as f64 * CELL_W + RIGHT_PAD;
pub(super) const GRID_H: f64 = CELL_H * GRID_ROWS as f64;
const HEADER_PLAIN: f64 = 48.0;
const HEADER_QUERY: f64 = 80.0;
pub(super) const BUBBLE_HEADER_EXTRA: f64 = PROGRESS_BUBBLE_H + 6.0;
pub(super) const FOOTER: f64 = 34.0;
const BOX_RADIUS: f64 = 20.0;
/// Width of the favorites on the left of the grid.
pub const SIDEBAR: f64 = 168.0;

pub const WINDOW_DEFAULT_W: f64 = WIDTH;
pub const WINDOW_DEFAULT_H: f64 = 468.0;
pub const WINDOW_MIN_W: f64 = 340.0;
pub const WINDOW_MIN_H: f64 = 300.0;

#[cfg(test)]
pub fn windowed_grid_dimensions(size: (f64, f64), ui_scale: f64) -> (usize, usize) {
    windowed_grid_dimensions_with_bubble(size, ui_scale, false)
}

pub fn windowed_grid_dimensions_with_bubble(
    size: (f64, f64),
    ui_scale: f64,
    room: impl Into<Room>,
) -> (usize, usize) {
    let Room { bubble: has_bubble, favorites } = room.into();
    let scale = if ui_scale.is_finite() {
        ui_scale.clamp(0.6, 2.0)
    } else {
        1.0
    };
    let logical_w = (size.0 / scale).max(WINDOW_MIN_W);
    let logical_h = (size.1 / scale).max(WINDOW_MIN_H);
    let header_h = HEADER_QUERY + if has_bubble { BUBBLE_HEADER_EXTRA } else { 0.0 };
    let sidebar = if favorites { windowed_sidebar(logical_w) } else { 0.0 };
    let cols = (((logical_w - sidebar - LEFT - RIGHT_PAD) / CELL_W).floor() as usize).max(2);
    let rows = (((logical_h - header_h - FOOTER) / CELL_H).floor() as usize).max(2);
    (cols, rows)
}

/// Width of the favorites beside a floating window's grid. A narrow window has no room for them.
fn windowed_sidebar(width: f64) -> f64 {
    if width >= SIDEBAR + WINDOW_MIN_W { SIDEBAR } else { 0.0 }
}

pub(super) const LIST_W: f64 = 368.0;
pub(super) const LIST_ROW_H: f64 = 42.0;
pub(super) const LIST_FOOTER: f64 = 10.0;

const INPUT_W: f64 = 388.0;
pub const INPUT_H: f64 = 172.0;
pub const SLIDER_INPUT_H: f64 = 186.0;
pub const COLOR_INPUT_H: f64 = 378.0;
const INPUT_HEADER: f64 = 46.0;
const INPUT_FOOTER: f64 = 54.0;

pub(super) fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

pub(super) fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn rubberband(offset: f64, dim: f64, coeff: f64) -> f64 {
    if offset == 0.0 || dim <= 0.0 {
        return 0.0;
    }
    let sign = offset.signum();
    let d = offset.abs();
    sign * (1.0 - (1.0 / ((d * coeff / dim) + 1.0))) * dim
}

#[derive(Clone, Copy)]
pub struct Bounds {
    pub(super) cx: f64,
    pub(super) cy: f64,
    pub(super) scale: f64,
    pub(super) settled_scale: f64,
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) radius: f64,
    pub(super) hole: f64,
    pub(super) header: f64,
    pub(super) footer: f64,
    list_rows: f64,
    list_rows_settled: bool,
    pub(super) circle_diameter_settled: bool,
    pub(super) t: f64,
    pub(super) box_t: f64,
    pub(super) list_t: f64,
    pub(super) input_t: f64,
    pub(super) circle_t: f64,
    pub(super) windowed: bool,
    pub(super) shell_handled: bool,
    pub(super) has_inline_bubble: bool,
    pub(super) has_floating_bubble: bool,
    pub(super) grid_cols: usize,
    pub(super) grid_rows: usize,
    /// Room the favorites take on the left right now.
    pub(super) sidebar: f64,
    pub(super) favorites: f64,
}

impl Bounds {
    #[cfg(test)]
    pub fn new(size: (f64, f64), anchor: (f64, f64), has_query: bool, motion: &Motion) -> Self {
        Self::new_scaled_with_options(size, anchor, has_query, motion, INPUT_H, 1.0, false)
    }

    #[cfg(test)]
    pub fn new_with_input_height(
        size: (f64, f64),
        anchor: (f64, f64),
        has_query: bool,
        motion: &Motion,
        input_h: f64,
    ) -> Self {
        Self::new_scaled_with_options(size, anchor, has_query, motion, input_h, 1.0, false)
    }

    #[allow(dead_code)]
    pub fn new_scaled_with_input_height(
        size: (f64, f64),
        anchor: (f64, f64),
        has_query: bool,
        motion: &Motion,
        input_h: f64,
        ui_scale: f64,
    ) -> Self {
        Self::new_scaled_with_options(size, anchor, has_query, motion, input_h, ui_scale, false)
    }

    pub fn new_scaled_with_options(
        size: (f64, f64),
        anchor: (f64, f64),
        has_query: bool,
        motion: &Motion,
        input_h: f64,
        ui_scale: f64,
        room: impl Into<Room>,
    ) -> Self {
        let settled = (motion.list_rows_settled(), motion.circle_diameter_settled());
        Self::for_layout(size, anchor, has_query, motion.layout(), settled, input_h, ui_scale, room.into())
    }

    /// Bounds the panel will have once `motion` has come to rest.
    pub fn at_rest(
        size: (f64, f64),
        anchor: (f64, f64),
        has_query: bool,
        motion: &Motion,
        input_h: f64,
        ui_scale: f64,
        room: impl Into<Room>,
    ) -> Self {
        let layout = motion.resting_layout();
        Self::for_layout(size, anchor, has_query, layout, (true, true), input_h, ui_scale, room.into())
    }

    #[allow(clippy::too_many_arguments)]
    fn for_layout(
        size: (f64, f64),
        anchor: (f64, f64),
        has_query: bool,
        layout: Layout,
        (list_rows_settled, circle_diameter_settled): (bool, bool),
        input_h: f64,
        ui_scale: f64,
        room: Room,
    ) -> Self {
        let has_bubble = room.bubble;
        let user_scale = if ui_scale.is_finite() {
            ui_scale.clamp(0.6, 2.0)
        } else {
            1.0
        };
        let base_header = if has_query {
            HEADER_QUERY
        } else {
            HEADER_PLAIN
        };
        let grid_header = base_header + if has_bubble { BUBBLE_HEADER_EXTRA } else { 0.0 };
        let grid_h = grid_header + GRID_H + FOOTER;
        let list_rows = layout.list_rows;
        let list_h = base_header + list_rows * LIST_ROW_H + LIST_FOOTER;

        let (w_box, w_list) = (layout.grid, layout.list);
        let (w_input, w_circle) = (layout.input, layout.circle);
        let w_sum = w_box + w_list + w_input + w_circle;
        let t = w_sum.clamp(0.0, 1.0);
        let circle_d = layout.circle_diameter;

        let w_floating = w_list + w_input + w_circle;
        let has_inline_bubble = has_bubble && (w_sum <= 1e-6 || w_box >= w_floating);
        let has_floating_bubble = has_bubble && !has_inline_bubble;

        let sidebar = if w_sum > 1e-6 {
            SIDEBAR * layout.favorites * w_box / w_sum
        } else {
            0.0
        };
        let (target_w, target_h, target_radius, header, footer) = if w_sum > 1e-6 {
            (
                (w_box * WIDTH + w_list * LIST_W + w_input * INPUT_W + w_circle * circle_d) / w_sum
                    + sidebar,
                (w_box * grid_h + w_list * list_h + w_input * input_h + w_circle * circle_d) / w_sum,
                ((w_box + w_list + w_input) * BOX_RADIUS + w_circle * (circle_d * 0.5)) / w_sum,
                (w_box * grid_header + w_list * base_header + w_input * INPUT_HEADER) / w_sum,
                (w_box * FOOTER + w_list * LIST_FOOTER + w_input * INPUT_FOOTER) / w_sum,
            )
        } else {
            (WIDTH, grid_h, BOX_RADIUS, grid_header, FOOTER)
        };

        let float_top = if has_floating_bubble {
            PROGRESS_BUBBLE_BAND
        } else {
            0.0
        };
        let fit_w = if has_floating_bubble {
            target_w.max(PROGRESS_BUBBLE_W)
        } else {
            target_w
        };
        let fit = (size.0 / (fit_w + 20.0))
            .min(size.1 / (target_h + float_top + 20.0))
            .min(user_scale)
            .max(0.0);
        let center_x = |anchor_x: f64| {
            let margin = (fit_w / 2.0 + 8.0) * fit;
            pixel_between(anchor_x, margin, size.0 - margin)
        };
        let center_y = |anchor_y: f64| {
            let top_margin = (target_h / 2.0 + float_top + 8.0) * fit;
            let bot_margin = (target_h / 2.0 + 8.0) * fit;
            pixel_between(anchor_y, top_margin, size.1 - bot_margin)
        };
        let ring = Geometry::new_scaled_with_bubble(
            size.0,
            size.1,
            anchor.0,
            anchor.1,
            user_scale,
            room,
        );
        let scale = lerp(ring.scale, fit, t);
        // Interpolate screen-space extents as well as the center on small outputs.
        let extent = |from, to| {
            lerp(from * ring.scale, to * fit, t) / lerp(ring.scale, fit, t).max(f64::EPSILON)
        };
        let hole_close_span = if w_circle > w_box + w_list + w_input {
            0.68
        } else {
            0.52
        };
        let hole_t = (1.0 - (t / hole_close_span).min(1.0)).powi(2);
        let hole = INNER * hole_t;
        Self {
            cx: lerp(ring.center_x, center_x(anchor.0), t),
            cy: lerp(ring.center_y, center_y(anchor.1), t),
            width: extent(2.0 * OUTER, target_w),
            height: extent(2.0 * OUTER, target_h),
            radius: extent(OUTER, target_radius),
            hole: if hole < 1.0 { 0.0 } else { hole },
            header,
            footer,
            list_rows,
            list_rows_settled,
            circle_diameter_settled,
            scale,
            settled_scale: fit,
            t,
            box_t: w_box,
            list_t: w_list,
            input_t: w_input,
            circle_t: w_circle,
            windowed: false,
            shell_handled: false,
            has_inline_bubble,
            has_floating_bubble,
            grid_cols: GRID_COLUMNS,
            grid_rows: GRID_ROWS,
            sidebar,
            favorites: layout.favorites,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new_windowed(
        size: (f64, f64),
        has_query: bool,
        motion: &Motion,
        ui_scale: f64,
    ) -> Self {
        Self::new_windowed_with_bubble(size, has_query, motion, ui_scale, false)
    }

    pub fn new_windowed_with_bubble(
        size: (f64, f64),
        has_query: bool,
        motion: &Motion,
        ui_scale: f64,
        room: impl Into<Room>,
    ) -> Self {
        let has_bubble = room.into().bubble;
        let user_scale = if ui_scale.is_finite() {
            ui_scale.clamp(0.6, 2.0)
        } else {
            1.0
        };
        let scale = user_scale;
        let width = (size.0 / scale).max(1.0);
        let height = (size.1 / scale).max(1.0);
        // Columns follow where the sidebar is heading, as the menu's pages do.
        let favorites = motion.layout().favorites;
        let sidebar = windowed_sidebar(width) * favorites;
        let (grid_cols, grid_rows) = windowed_grid_dimensions_with_bubble(
            size,
            user_scale,
            Room { bubble: has_bubble, favorites: motion.resting_layout().favorites > 0.5 },
        );
        let w_box = motion.box_mix().clamp(0.0, 1.0);
        let w_list = motion.list_mix().clamp(0.0, 1.0);
        let w_input = motion.input_mix().clamp(0.0, 1.0);
        let w_circle = motion.circle_mix().clamp(0.0, 1.0);
        let q_mix = if motion.is_windowed() {
            motion.query_bar_mix()
        } else {
            f64::from(has_query)
        };
        let bubble_extra = if has_bubble { BUBBLE_HEADER_EXTRA } else { 0.0 };
        let grid_header = lerp(HEADER_PLAIN, HEADER_QUERY, q_mix) + bubble_extra;
        let header = lerp(grid_header, INPUT_HEADER + bubble_extra, w_input);
        let footer = lerp(FOOTER, INPUT_FOOTER, w_input);
        Self {
            cx: size.0 * 0.5,
            cy: size.1 * 0.5,
            width,
            height,
            radius: 0.0,
            hole: 0.0,
            header,
            footer,
            list_rows: motion.layout().list_rows,
            list_rows_settled: motion.list_rows_settled(),
            circle_diameter_settled: true,
            scale,
            settled_scale: scale,
            t: 1.0,
            box_t: w_box,
            list_t: w_list,
            input_t: w_input,
            circle_t: w_circle,
            windowed: true,
            shell_handled: false,
            has_inline_bubble: has_bubble,
            has_floating_bubble: false,
            grid_cols,
            grid_rows,
            sidebar,
            favorites,
        }
    }

    pub(super) fn inline_bubble_local(&self) -> (f64, f64) {
        let top = -self.height * 0.5;
        let bubble_cy = top + 40.0 + PROGRESS_BUBBLE_H * 0.5;
        let bubble_w = (self.width - self.sidebar - 36.0).clamp(160.0, 320.0);
        (bubble_cy, bubble_w)
    }

    #[cfg(test)]
    pub fn bubble_rect(&self) -> Option<(f64, f64, f64, f64)> {
        if self.scale <= 0.0 {
            return None;
        }
        if self.has_inline_bubble {
            let (cy_local, w) = self.inline_bubble_local();
            Some(bubble_abs_rect(
                self.cx + self.sidebar * 0.5 * self.scale,
                self.cy,
                self.scale,
                cy_local,
                w,
                PROGRESS_BUBBLE_H,
            ))
        } else if self.has_floating_bubble {
            let cy_local = -self.height * 0.5 - 10.0 - PROGRESS_BUBBLE_H * 0.5;
            Some(bubble_abs_rect(
                self.cx,
                self.cy,
                self.scale,
                cy_local,
                PROGRESS_BUBBLE_W,
                PROGRESS_BUBBLE_H,
            ))
        } else {
            None
        }
    }

    pub fn center(&self) -> (f64, f64) {
        (self.cx, self.cy)
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn with_shell_handled(mut self) -> Self {
        self.shell_handled = true;
        self
    }

    pub fn glass_target(&self) -> GlassTarget {
        GlassTarget {
            rect: MorphRect {
                cx: self.cx,
                cy: self.cy,
                width: self.width * self.scale,
                height: self.height * self.scale,
                radius: self.radius * self.scale,
            },
            hole: self.hole * self.scale,
            ring: self.t < 0.5,
            unit: self.scale,
        }
    }

    pub(super) fn grid_body_h(&self) -> f64 {
        if self.windowed {
            (self.height - self.header - self.footer).max(CELL_H)
        } else {
            GRID_H
        }
    }

    pub(super) fn grid_cell_size(&self) -> (f64, f64) {
        if self.windowed {
            let cw = ((self.width - self.sidebar - LEFT - RIGHT_PAD).max(CELL_W)) / self.grid_cols as f64;
            let ch = self.grid_body_h() / self.grid_rows as f64;
            (cw, ch)
        } else {
            (CELL_W, CELL_H)
        }
    }

    pub(super) fn local(&self, (x, y): (f64, f64)) -> (f64, f64) {
        ((x - self.cx) / self.scale, (y - self.cy) / self.scale)
    }

    pub(super) fn inside(&self, x: f64, y: f64) -> bool {
        if self.windowed {
            return x.abs() <= self.width * 0.5 && y.abs() <= self.height * 0.5;
        }
        let dx = (x.abs() - (self.width * 0.5 - self.radius)).max(0.0);
        let dy = (y.abs() - (self.height * 0.5 - self.radius)).max(0.0);
        dx.hypot(dy) <= self.radius && x.hypot(y) >= self.hole
    }

    pub fn contains(&self, pos: (f64, f64)) -> bool {
        let (x, y) = self.local(pos);
        self.inside(x, y)
    }

    fn tile(&self, sector: &Sector<'_>) -> Tile {
        let index = sector.slot.grid_index();
        let (cw, ch) = self.grid_cell_size();
        let gx = self.sidebar + LEFT + (index % self.grid_cols) as f64 * cw + cw * 0.5 - self.width * 0.5;
        let gy = self.grid_top() + (index / self.grid_cols) as f64 * ch + ch * 0.5;
        let (x, y, emerge_alpha, emerge_scale) = if sector.slot.born_in_box() {
            let expand = lerp(0.76, 1.0, self.box_t);
            (
                gx * expand,
                gy * expand,
                smoothstep(0.18, 0.62, self.box_t),
                lerp(0.86, 1.0, self.box_t),
            )
        } else {
            let angle = sector
                .slot
                .ring_angle()
                .unwrap_or((sector.start + sector.end) * 0.5);
            let (emerge_alpha, emerge_scale) = if sector.slot.ring_sibling() {
                let a = smoothstep(0.0, 0.22, self.box_t);
                (a, lerp(0.88, 1.0, a))
            } else {
                (1.0, 1.0)
            };
            (
                lerp(ITEM_RADIUS * angle.cos(), gx, self.box_t),
                lerp(ITEM_RADIUS * angle.sin(), gy, self.box_t),
                emerge_alpha,
                emerge_scale,
            )
        };
        let target_w = if self.windowed {
            cw.min(CELL_W * 1.35) - 8.0
        } else {
            CELL_W - 8.0
        };
        let target_h = if self.windowed {
            ch.min(CELL_H * 1.25) - 8.0
        } else {
            CELL_H - 8.0
        };
        Tile {
            x,
            y,
            width: lerp(84.0, target_w, self.box_t),
            height: lerp(72.0, target_h, self.box_t),
            emerge_alpha,
            emerge_scale,
        }
    }

    pub fn hit(&self, pos: (f64, f64), motion: &Motion) -> Option<usize> {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) {
            return None;
        }
        if self.box_t < 0.12 {
            return motion.hit(y.atan2(x));
        }
        // Later tiles are painted on top if their paths cross mid-transition.
        [true, false]
            .into_iter()
            .flat_map(|siblings| {
                motion
                    .sectors()
                    .filter(move |s| s.slot.ring_sibling() == siblings)
            })
            .filter_map(|sector| {
                let index = sector.slot.index?;
                let tile = self.tile(&sector);
                (tile.emerge_alpha >= 0.5
                    && tile.contains(x, y)
                    && sector.slot.faces.last()?.opacity >= 0.5)
                    .then_some(index)
            })
            .last()
    }

    pub(super) fn grid_top(&self) -> f64 {
        -self.height / 2.0 + self.header
    }

    fn thumb(&self, first: usize, total: usize) -> Option<(f64, f64)> {
        let cols = self.grid_cols;
        let visible_rows = self.grid_rows;
        let rows = total.div_ceil(cols);
        if rows <= visible_rows || self.box_t < 0.96 {
            return None;
        }
        let track_h = (self.grid_body_h() - 8.0).max(26.0);
        let height = (track_h * visible_rows as f64 / rows as f64).max(26.0);
        let top = self.grid_top()
            + 4.0
            + (track_h - height) * (first / cols) as f64 / (rows - visible_rows) as f64;
        Some((top, height))
    }

    pub fn grab_thumb(&self, pos: (f64, f64), first: usize, total: usize) -> Option<f64> {
        let (top, height) = self.thumb(first, total)?;
        let (x, y) = self.local(pos);
        if !(self.width / 2.0 - 16.0..self.width / 2.0).contains(&x)
            || !(self.grid_top()..self.grid_top() + self.grid_body_h()).contains(&y)
        {
            return None;
        }
        let offset = y - top;
        Some(if (0.0..height).contains(&offset) {
            offset
        } else {
            height / 2.0
        })
    }

    pub fn dragged_first(&self, pos: (f64, f64), grab: f64, total: usize) -> usize {
        let Some((_, height)) = self.thumb(0, total) else {
            return 0;
        };
        let cols = self.grid_cols;
        let visible_rows = self.grid_rows;
        let track_h = (self.grid_body_h() - 8.0).max(26.0);
        let fraction = ((self.local(pos).1 - (self.grid_top() + 4.0) - grab)
            / (track_h - height).max(1.0))
            .clamp(0.0, 1.0);
        (fraction * (total.div_ceil(cols) - visible_rows) as f64).round() as usize * cols
    }

    pub(super) fn list_body_height(&self) -> f64 {
        self.list_rows * LIST_ROW_H
    }

    fn list_row(&self, sector: &Sector<'_>, has_scrollbar: bool) -> Tile {
        let index = sector.slot.last_index();
        let left_pad = 16.0;
        let right_pad = if has_scrollbar { 20.0 } else { 16.0 };
        let row_w = LIST_W - left_pad - right_pad;
        let rx = (left_pad - right_pad) * 0.5;
        let body_h = self.list_body_height();
        let ry = self.header + (index as f64 + 0.5) * LIST_ROW_H
            - (self.header + body_h + LIST_FOOTER) * 0.5;
        let (x, y, emerge_alpha, emerge_scale) = if sector.slot.born_in_box() {
            let expand = lerp(0.84, 1.0, self.list_t);
            (
                rx * expand,
                ry * expand,
                smoothstep(0.18, 0.62, self.list_t),
                lerp(0.90, 1.0, self.list_t),
            )
        } else {
            let angle = (sector.start + sector.end) * 0.5;
            (
                lerp(ITEM_RADIUS * angle.cos(), rx, self.list_t),
                lerp(ITEM_RADIUS * angle.sin(), ry, self.list_t),
                1.0,
                1.0,
            )
        };
        Tile {
            x,
            y,
            width: lerp(84.0, row_w, self.list_t),
            height: lerp(64.0, LIST_ROW_H - 4.0, self.list_t),
            emerge_alpha,
            emerge_scale,
        }
    }

    pub fn hit_list(&self, pos: (f64, f64), total: usize, motion: &Motion) -> Option<usize> {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) {
            return None;
        }
        if self.list_t < 0.12 {
            return motion.hit(y.atan2(x));
        }
        let has_scrollbar = total > LIST_ROWS;
        motion
            .sectors()
            .filter_map(|sector| {
                let index = sector.slot.index?;
                let row = self.list_row(&sector, has_scrollbar);
                (row.emerge_alpha >= 0.5
                    && row.contains(x, y)
                    && sector.slot.faces.last()?.opacity >= 0.5)
                    .then_some(index)
            })
            .last()
    }

    fn list_thumb(&self, first: usize, total: usize) -> Option<(f64, f64)> {
        if total <= LIST_ROWS || self.list_t < 0.96 {
            return None;
        }
        let body_h = self.list_body_height();
        let track_h = (body_h - 8.0).max(24.0);
        let height = (track_h * LIST_ROWS as f64 / total as f64).max(22.0);
        let top = self.grid_top()
            + 4.0
            + (track_h - height) * first.min(total - LIST_ROWS) as f64
                / (total - LIST_ROWS) as f64;
        Some((top, height))
    }

    pub fn grab_list_thumb(&self, pos: (f64, f64), first: usize, total: usize) -> Option<f64> {
        let (top, height) = self.list_thumb(first, total)?;
        let (x, y) = self.local(pos);
        let body_h = self.list_body_height();
        if !(self.width / 2.0 - 16.0..self.width / 2.0).contains(&x)
            || !(self.grid_top()..self.grid_top() + body_h).contains(&y)
        {
            return None;
        }
        let offset = y - top;
        Some(if (0.0..height).contains(&offset) {
            offset
        } else {
            height / 2.0
        })
    }

    pub fn dragged_list_first(&self, pos: (f64, f64), grab: f64, total: usize) -> usize {
        let Some((_, height)) = self.list_thumb(0, total) else {
            return 0;
        };
        let track_h = (self.list_body_height() - 8.0).max(24.0);
        let fraction = ((self.local(pos).1 - (self.grid_top() + 4.0) - grab)
            / (track_h - height))
            .clamp(0.0, 1.0);
        (fraction * (total - LIST_ROWS) as f64).round() as usize
    }

    fn input_field_rect(&self) -> (f64, f64, f64, f64) {
        let top = -self.height / 2.0;
        let x = -self.width / 2.0 + 18.0;
        let w = (self.width - 36.0).max(40.0);
        let h = 40.0;
        let y = top + self.header + 10.0;
        (x, y, w, h)
    }

    fn color_sv_rect(&self) -> (f64, f64, f64, f64) {
        let top = -self.height / 2.0;
        let x = -self.width / 2.0 + 20.0;
        let w = (self.width - 40.0).max(80.0);
        let y = top + self.header + 10.0;
        (x, y, w, 172.0)
    }

    fn color_hue_rect(&self) -> (f64, f64, f64, f64) {
        let top = -self.height / 2.0;
        let x = -self.width / 2.0 + 20.0;
        let w = (self.width - 40.0).max(80.0);
        let y = top + self.header + 192.0;
        (x, y, w, 14.0)
    }

    fn color_hex_field_rect(&self) -> (f64, f64, f64, f64) {
        let top = -self.height / 2.0;
        let x = -self.width / 2.0 + 20.0;
        let w = (self.width - 40.0).max(40.0);
        let y = top + self.header + 216.0;
        (x, y, w, 34.0)
    }

    pub fn hit_color_sv(&self, pos: (f64, f64)) -> Option<(f64, f64)> {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) || self.input_t < 0.45 {
            return None;
        }
        let (sx, sy, sw, sh) = self.color_sv_rect();
        if x >= sx - 8.0 && x <= sx + sw + 8.0 && y >= sy - 8.0 && y <= sy + sh + 8.0 {
            let s = ((x - sx) / sw).clamp(0.0, 1.0);
            let v = (1.0 - (y - sy) / sh).clamp(0.0, 1.0);
            return Some((s, v));
        }
        None
    }

    pub fn color_sv_at(&self, pos: (f64, f64)) -> (f64, f64) {
        let (x, y) = self.local(pos);
        let (sx, sy, sw, sh) = self.color_sv_rect();
        (
            ((x - sx) / sw).clamp(0.0, 1.0),
            (1.0 - (y - sy) / sh).clamp(0.0, 1.0),
        )
    }

    pub fn hit_color_hue(&self, pos: (f64, f64)) -> Option<f64> {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) || self.input_t < 0.45 {
            return None;
        }
        let (hx, hy, hw, hh) = self.color_hue_rect();
        if x >= hx - 8.0 && x <= hx + hw + 8.0 && y >= hy - 8.0 && y <= hy + hh + 8.0 {
            let h = (((x - hx) / hw).clamp(0.0, 1.0) * 360.0).min(359.999);
            return Some(h);
        }
        None
    }

    pub fn color_hue_at(&self, pos: (f64, f64)) -> f64 {
        let (x, _) = self.local(pos);
        let (hx, _, hw, _) = self.color_hue_rect();
        (((x - hx) / hw).clamp(0.0, 1.0) * 360.0).min(359.999)
    }

    fn input_button_rects(&self) -> [(f64, f64, f64, f64); 2] {
        let bottom = self.height / 2.0;
        let y = bottom - 43.0;
        let h = 32.0;
        let inner_w = (self.width - 36.0).max(60.0);
        let gap = 12.0;
        let btn_w = (inner_w - gap) * 0.5;
        let x0 = -self.width / 2.0 + 18.0;
        let x1 = x0 + btn_w + gap;
        [(x0, y, btn_w, h), (x1, y, btn_w, h)]
    }

    pub fn hit_input_button(&self, pos: (f64, f64)) -> Option<usize> {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) || self.input_t < 0.45 {
            return None;
        }
        for (i, (bx, by, bw, bh)) in self.input_button_rects().into_iter().enumerate() {
            if x >= bx && x <= bx + bw && y >= by && y <= by + bh {
                return Some(i);
            }
        }
        None
    }

    fn input_eye_rect(&self) -> (f64, f64, f64, f64) {
        let (fx, fy, fw, fh) = self.input_field_rect();
        let w = 32.0;
        let h = fh - 6.0;
        (fx + fw - w - 4.0, fy + 3.0, w, h)
    }

    pub fn hit_input_eye(&self, pos: (f64, f64)) -> bool {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) || self.input_t < 0.45 {
            return false;
        }
        let (ex, ey, ew, eh) = self.input_eye_rect();
        x >= ex && x <= ex + ew && y >= ey && y <= ey + eh
    }

    pub fn slider_track_rect(&self) -> (f64, f64, f64, f64) {
        let top = -self.height * 0.5;
        let x = -self.width * 0.5 + 24.0;
        let w = (self.width - 48.0).max(80.0);
        let body_top = top + self.header;
        let body_h = (self.height - self.header - self.footer).max(40.0);
        let h = 10.0;
        let y = body_top + body_h * 0.38 - h * 0.5;
        (x, y, w, h)
    }

    pub fn slider_thumb_center(
        &self,
        field: SliderField,
        visual_value: f64,
        overshoot: f64,
    ) -> (f64, f64) {
        let (tx, ty, tw, th) = self.slider_track_rect();
        let min_f = f64::from(field.min());
        let span = f64::from(field.max().saturating_sub(field.min()).max(1));
        let frac = ((visual_value - min_f) / span).clamp(0.0, 1.0);
        (tx + frac * tw + overshoot, ty + th * 0.5)
    }

    pub fn hit_slider_track(&self, pos: (f64, f64)) -> bool {
        let (x, y) = self.local(pos);
        if !self.inside(x, y) || self.input_t < 0.45 {
            return false;
        }
        let (tx, ty, tw, th) = self.slider_track_rect();
        x >= tx - 16.0 && x <= tx + tw + 16.0 && y >= ty - 18.0 && y <= ty + th + 18.0
    }

    pub fn slider_grab_offset(&self, pos: (f64, f64), field: SliderField, visual_value: f64) -> f64 {
        let (x, _) = self.local(pos);
        let (thumb_x, _) = self.slider_thumb_center(field, visual_value, 0.0);
        let dx = x - thumb_x;
        if dx.abs() <= 16.0 { dx } else { 0.0 }
    }

    pub fn slider_drag_value(
        &self,
        pos: (f64, f64),
        field: SliderField,
        grab_offset_x: f64,
    ) -> (u8, f64, f64) {
        let (x, _) = self.local(pos);
        let (tx, _, tw, _) = self.slider_track_rect();
        let raw_px = (x - grab_offset_x) - tx;
        let overshoot = if raw_px < 0.0 {
            rubberband(raw_px, 40.0, 0.55).clamp(-6.0, 0.0)
        } else if raw_px > tw {
            rubberband(raw_px - tw, 40.0, 0.55).clamp(0.0, 6.0)
        } else {
            0.0
        };
        let min_f = f64::from(field.min());
        let max_f = f64::from(field.max());
        let span = (max_f - min_f).max(1.0);
        let exact = (min_f + raw_px / tw * span).clamp(min_f, max_f);
        (exact.round() as u8, exact, overshoot)
    }

    pub(super) fn path(&self, cr: &Context) {
        cr.new_path();
        if self.windowed || self.radius <= 0.01 {
            cr.rectangle(-self.width / 2.0, -self.height / 2.0, self.width, self.height);
        } else {
            rounded_rect(
                cr,
                -self.width / 2.0,
                -self.height / 2.0,
                self.width,
                self.height,
                self.radius,
            );
        }
        if self.hole > 0.01 {
            cr.new_sub_path();
            cr.arc_negative(0.0, 0.0, self.hole, TAU, 0.0);
            cr.close_path();
        }
    }

    pub(super) fn blur_region(&self) -> Result<Region, cairo::Error> {
        if self.windowed {
            let w = (self.cx * 2.0).ceil().max(0.0) as i32;
            let h = (self.cy * 2.0).ceil().max(0.0) as i32;
            return Ok(Region::create_rectangle(&RectangleInt::new(0, 0, w, h)));
        }
        let key = [
            self.cx.to_bits(),
            self.cy.to_bits(),
            self.scale.to_bits(),
            self.width.to_bits(),
            self.height.to_bits(),
            self.radius.to_bits(),
            self.hole.to_bits(),
        ];
        thread_local! {
            static CACHE: RefCell<Option<([u64; 7], Region)>> = const { RefCell::new(None) };
        }
        CACHE.with(|cache| {
            let mut slot = cache.borrow_mut();
            if let Some((cached_key, region)) = slot.as_ref()
                && *cached_key == key
            {
                return Ok(region.copy());
            }
            let mut scratch = reko_lib::wayland_blur::RegionScratch::new();
            scratch.fill_rounded_rect(
                self.cx,
                self.cy,
                self.width * self.scale,
                self.height * self.scale,
                self.radius * self.scale,
            );
            let region = scratch.to_region();
            if self.hole > 0.01 {
                let diameter = 2.0 * self.hole * self.scale;
                region.subtract(&capsule_region(self.cx, self.cy, diameter, diameter))?;
            }
            let out = region.copy();
            *slot = Some((key, region));
            Ok(out)
        })
    }

    /// Conservative logical-pixel bounding rectangle covering the morphing panel,
    /// its drop shadow, and fading ring captions while `t < 0.30`.
    pub fn damage_rect(&self) -> RectangleInt {
        if self.scale <= 0.0 {
            return RectangleInt::new(0, 0, 0, 0);
        }
        if self.windowed {
            return RectangleInt::new(
                0,
                0,
                (self.cx * 2.0).ceil().max(0.0) as i32,
                (self.cy * 2.0).ceil().max(0.0) as i32,
            );
        }
        let mut hw = (self.width * 0.5 + 12.0) * self.scale;
        let mut hh_top = (self.height * 0.5 + 12.0) * self.scale;
        let mut hh_bot = (self.height * 0.5 + 13.0) * self.scale;
        if self.has_floating_bubble {
            hw = hw.max((PROGRESS_BUBBLE_W * 0.5 + 10.0) * self.scale);
            hh_top = hh_top.max((self.height * 0.5 + PROGRESS_BUBBLE_BAND + 12.0) * self.scale);
        }
        if self.t < 0.30 {
            let top_cap = if self.has_inline_bubble || self.has_floating_bubble {
                TOP + PROGRESS_BUBBLE_BAND
            } else {
                TOP
            };
            let side = if self.favorites > 0.0 { favorites::RING_REACH } else { SIDE + 4.0 };
            hw = hw.max(side * self.scale);
            hh_top = hh_top.max((top_cap + 4.0) * self.scale);
            hh_bot = hh_bot.max((BOTTOM + 4.0) * self.scale);
        }
        let x0 = (self.cx - hw).floor() as i32 - 2;
        let y0 = (self.cy - hh_top).floor() as i32 - 2;
        let x1 = (self.cx + hw).ceil() as i32 + 2;
        let y1 = (self.cy + hh_bot).ceil() as i32 + 2;
        RectangleInt::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }

    fn tile_strictly_inside(&self, tile: &Tile, draw_card: bool) -> bool {
        // Account for card stroke, hover zoom (1.04×), icon tilt, 2-line wrapped
        // labels, and list row dividers so content never leaks past rounded
        // corners or into the closing center hole.
        let pad_x = if draw_card { 3.0 } else { 2.0 };
        let pad_y = if draw_card { 4.0 } else { 6.0 };
        let base_hw = if self.box_t >= 0.45 && self.box_t < 0.999 {
            (tile.width * 0.5).max((CELL_W - 20.0) * 0.5)
        } else {
            tile.width * 0.5
        };
        let hw = (base_hw + pad_x) * tile.emerge_scale * 1.04;
        let hh = (tile.height * 0.5 + pad_y) * tile.emerge_scale * 1.04;
        let x0 = tile.x - hw;
        let x1 = tile.x + hw;
        let y0 = tile.y - hh;
        let y1 = tile.y + hh;
        let in_outer = |x: f64, y: f64| {
            let dx = (x.abs() - (self.width * 0.5 - self.radius)).max(0.0);
            let dy = (y.abs() - (self.height * 0.5 - self.radius)).max(0.0);
            dx.hypot(dy) <= self.radius
        };
        if !(in_outer(x0, y0) && in_outer(x1, y0) && in_outer(x0, y1) && in_outer(x1, y1)) {
            return false;
        }
        if self.hole > 0.01 {
            let cx = 0.0_f64.clamp(x0, x1);
            let cy = 0.0_f64.clamp(y0, y1);
            if cx.hypot(cy) < self.hole + 2.0 {
                return false;
            }
        }
        true
    }
}

struct Tile {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    emerge_alpha: f64,
    emerge_scale: f64,
}

impl Tile {
    fn contains(&self, x: f64, y: f64) -> bool {
        (x - self.x).abs() <= self.width / 2.0 && (y - self.y).abs() <= self.height / 2.0
    }
}

fn label(
    cr: &Context,
    layout: &gtk::pango::Layout,
    x: f64,
    cy: f64,
    width: f64,
    tint: Rgb,
    alpha: f64,
) {
    layout.set_width((width * f64::from(SCALE)) as i32);
    if layout.ellipsize() == EllipsizeMode::None {
        layout.set_ellipsize(EllipsizeMode::End);
    }
    color(cr, tint, alpha);
    cr.move_to(x, cy - f64::from(layout.pixel_size().1) / 2.0);
    pangocairo::functions::show_layout(cr, layout);
    cr.new_path();
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_cached_label(
    cr: &Context,
    text: &str,
    size: f64,
    bold: bool,
    x: f64,
    cy: f64,
    width: f64,
    ellipsize: EllipsizeMode,
    tint: Rgb,
    alpha: f64,
) -> Result<(), cairo::Error> {
    if text.is_empty() || alpha <= 0.004 {
        return Ok(());
    }
    let width_px = width.floor().max(1.0) as i32;
    let (nat_w, _) = measure_text(text, size, bold);
    let (key_w, key_ellip) = if nat_w <= width_px {
        (0, EllipsizeMode::None)
    } else {
        (width_px, ellipsize)
    };
    if let Some(cached) = cached_text_surface(
        cr,
        text,
        size,
        bold,
        key_w,
        0,
        key_ellip,
        Alignment::Left,
        tint,
        None,
    )? {
        let ty = cy - f64::from(cached.logical_h) * 0.5;
        paint_surface(cr, &cached.surface, x + cached.origin_x, ty + cached.origin_y, alpha)?;
    }
    Ok(())
}

pub(super) fn draw_soft_divider(
    cr: &Context,
    width: f64,
    y: f64,
    rgb: Rgb,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let half = width / 2.0 - 20.0;
    color(cr, rgb, alpha);
    cr.set_line_width(1.0);
    cr.move_to(-half, y);
    cr.line_to(half, y);
    cr.stroke()
}

/// A soft divider that leaves out the favorites on the left.
fn draw_grid_divider(cr: &Context, b: Bounds, y: f64, rgb: Rgb, alpha: f64) -> Result<(), cairo::Error> {
    color(cr, rgb, alpha);
    cr.set_line_width(1.0);
    cr.move_to(b.sidebar + 20.0 - b.width / 2.0, y);
    cr.line_to(b.width / 2.0 - 20.0, y);
    cr.stroke()
}

pub struct GridState {
    pub first: usize,
    pub total: usize,
    pub selected: Option<usize>,
    pub shortcuts: bool,
    pub dragging_thumb: bool,
}

pub(super) fn draw_box_shadow(
    cr: &Context,
    b: Bounds,
    p: &Palette,
    fast_morph: bool,
) -> Result<(), cairo::Error> {
    // Graduated shadow outside the morphing glass outline (matches ring_material at t=0).
    let prev_tol = cr.tolerance();
    if fast_morph {
        cr.set_tolerance(0.35);
        cr.set_line_width(3.6);
        for (expand, weight) in [(1.8, 0.90), (5.0, 0.34)] {
            cr.new_path();
            rounded_rect(
                cr,
                -b.width / 2.0 - expand,
                -b.height / 2.0 - expand + 1.0,
                b.width + 2.0 * expand,
                b.height + 2.0 * expand,
                b.radius + expand,
            );
            color(cr, p.shadow, 0.13 * weight);
            cr.stroke()?;
        }
        cr.set_tolerance(prev_tol);
        return Ok(());
    }
    cr.set_line_width(2.8);
    for (expand, weight) in [(1.4, 0.85), (4.0, 0.50), (6.6, 0.18)] {
        cr.new_path();
        rounded_rect(
            cr,
            -b.width / 2.0 - expand,
            -b.height / 2.0 - expand + 1.0,
            b.width + 2.0 * expand,
            b.height + 2.0 * expand,
            b.radius + expand,
        );
        color(cr, p.shadow, 0.13 * weight);
        cr.stroke()?;
    }
    Ok(())
}

pub(super) fn draw_box_glass(
    cr: &Context,
    b: Bounds,
    material: Material,
    p: &Palette,
) -> Result<(), cairo::Error> {
    b.path(cr);
    color(cr, p.ring_fill(), material.morphed_panel_opacity(b.t, 0.96, 1.0));
    cr.fill()
}

pub(super) fn draw_outer_rim(
    cr: &Context,
    b: Bounds,
    high_contrast: bool,
    p: &Palette,
) -> Result<(), cairo::Error> {
    cr.new_path();
    rounded_rect(
        cr,
        -b.width / 2.0,
        -b.height / 2.0,
        b.width,
        b.height,
        b.radius,
    );
    color(cr, p.rim_stroke(), if high_contrast { 1.0 } else { 0.45 });
    cr.set_line_width(if high_contrast { 1.8 } else { 1.0 });
    cr.stroke()
}

pub(super) fn draw_hole_rim(
    cr: &Context,
    hole: f64,
    high_contrast: bool,
    p: &Palette,
) -> Result<(), cairo::Error> {
    if hole <= 2.0 {
        return Ok(());
    }
    let hole_alpha = smoothstep(2.0, INNER * 0.65, hole);
    cr.new_path();
    cr.arc(0.0, 0.0, hole, 0.0, TAU);
    cr.close_path();
    color(
        cr,
        p.rim_stroke(),
        hole_alpha * if high_contrast { 1.0 } else { 0.45 },
    );
    cr.set_line_width(if high_contrast { 1.8 } else { 1.0 });
    cr.stroke()
}

const BOX_SHELL_PAD: f64 = 14.0;

#[derive(Clone, Copy, Eq, PartialEq)]
struct SettledBoxKey {
    width: u64,
    height: u64,
    radius: u64,
    header: u64,
    footer: u64,
    sidebar: u64,
    draw_dividers: bool,
    windowed: bool,
    material: Material,
    high_contrast: bool,
    ring_top: [u64; 3],
    ring_mid: [u64; 3],
    ring_bottom: [u64; 3],
    rim_top: [u64; 3],
    rim_bottom: [u64; 3],
    divider: [u64; 3],
    shadow: [u64; 3],
    sx: u64,
    sy: u64,
}

pub(super) fn draw_settled_box_shell_cached(
    cr: &Context,
    b: Bounds,
    material: Material,
    high_contrast: bool,
    p: &Palette,
) -> Result<(), cairo::Error> {
    draw_settled_shell_cached(cr, b, material, high_contrast, p, true)
}

pub(super) fn draw_settled_circle_shell_cached(
    cr: &Context,
    b: Bounds,
    material: Material,
    high_contrast: bool,
    p: &Palette,
) -> Result<(), cairo::Error> {
    draw_settled_shell_cached(cr, b, material, high_contrast, p, false)
}

fn draw_settled_shell_cached(
    cr: &Context,
    b: Bounds,
    material: Material,
    high_contrast: bool,
    p: &Palette,
    draw_dividers: bool,
) -> Result<(), cairo::Error> {
    thread_local! {
        static CACHE: RefCell<Option<(SettledBoxKey, ImageSurface)>> = const { RefCell::new(None) };
    }
    let (sx, sy) = raster_device_scale(cr);
    let key = SettledBoxKey {
        width: b.width.to_bits(),
        height: b.height.to_bits(),
        radius: b.radius.to_bits(),
        header: if draw_dividers { b.header.to_bits() } else { 0 },
        footer: if draw_dividers { b.footer.to_bits() } else { 0 },
        sidebar: b.sidebar.to_bits(),
        draw_dividers,
        windowed: b.windowed,
        material,
        high_contrast,
        ring_top: rgb_bits(p.ring_top),
        ring_mid: rgb_bits(p.ring_mid),
        ring_bottom: rgb_bits(p.ring_bottom),
        rim_top: rgb_bits(p.rim_top),
        rim_bottom: rgb_bits(p.rim_bottom),
        divider: rgb_bits(p.divider),
        shadow: rgb_bits(p.shadow),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    let pad = if b.windowed { 0.0 } else { BOX_SHELL_PAD };
    let half_w = b.width * 0.5 + pad;
    let half_h = b.height * 0.5 + pad;
    let surface = CACHE.with(|cache| -> Result<ImageSurface, cairo::Error> {
        let mut slot = cache.borrow_mut();
        if let Some((cached_key, surf)) = slot.as_ref()
            && *cached_key == key
        {
            return Ok(surf.clone());
        }
        let dim_x = (half_w * 2.0 * sx).ceil().max(1.0) as i32;
        let dim_y = (half_h * 2.0 * sy).ceil().max(1.0) as i32;
        let surf = ImageSurface::create(Format::ARgb32, dim_x, dim_y)?;
        surf.set_device_scale(sx, sy);
        {
            let ctx = Context::new(&surf)?;
            configure_crisp_context(&ctx);
            ctx.translate(half_w, half_h);
            if !b.windowed {
                draw_box_shadow(&ctx, b, p, false)?;
            }
            draw_box_glass(&ctx, b, material, p)?;
            if draw_dividers {
                draw_grid_divider(
                    &ctx,
                    b,
                    b.grid_top() - 4.0,
                    p.divider,
                    if high_contrast { 0.45 } else { 0.14 },
                )?;
                if b.footer >= 28.0 {
                    draw_grid_divider(
                        &ctx,
                        b,
                        b.height / 2.0 - b.footer + 2.0,
                        p.divider,
                        if high_contrast { 0.40 } else { 0.11 },
                    )?;
                }
            }
            if !b.windowed {
                draw_outer_rim(&ctx, b, high_contrast, p)?;
            }
        }
        *slot = Some((key, surf.clone()));
        Ok(surf)
    })?;
    paint_surface(cr, &surface, -half_w, -half_h, 1.0)
}

fn draw_tile(
    cr: &Context,
    bounds: Bounds,
    sector: Sector<'_>,
    view: &View<'_>,
    grid: &GridState,
) -> Result<(), cairo::Error> {
    let slot = sector.slot;
    let i = slot.index;
    let tile = bounds.tile(&sector);
    if tile.emerge_alpha <= 0.005 {
        return Ok(());
    }
    let tile_alpha = tile.emerge_alpha;
    let pressed = i.is_some() && view.pressed == i;
    let selected = i.is_some() && grid.selected == i;
    let active_mark = slot.active_mark();
    let p = view.palette;
    let card_mix = smoothstep(0.18, 0.58, bounds.box_t);
    let draw_card = (pressed || selected || active_mark.is_some())
        && card_mix > 0.0
        && slot.faces.last().is_some();
    let badge_alpha = smoothstep(0.74, 0.96, bounds.box_t);
    let draw_badge = grid.shortcuts
        && (i.is_some() || slot.merging_to_ring())
        && slot.grid_index() < PAGE_SIZE
        && badge_alpha > 0.0;
    let clip_to_box = !bounds.tile_strictly_inside(&tile, draw_card);

    cr.save()?;
    if clip_to_box {
        bounds.path(cr);
        cr.clip();
    }
    cr.translate(tile.x, tile.y);
    if tile.emerge_scale < 0.999 {
        cr.scale(tile.emerge_scale, tile.emerge_scale);
    }
    if draw_card && let Some(face) = slot.faces.last() {
        let (base_tint, _) = view.item_accent_mixed(&face.item, slot.accent_mix(), pressed);
        let focus = slot.focus().clamp(0.0, 1.0);
        if let Some((mark, mark_t)) = active_mark {
            let mark_tint = p.mark_accent(mark);
            let fill_alpha = if pressed {
                0.28
            } else if selected {
                0.17 + 0.06 * focus
            } else {
                0.11
            } * mark_t
                * card_mix
                * tile_alpha;
            rounded_rect(
                cr,
                0.75 - tile.width / 2.0,
                0.75 - tile.height / 2.0,
                tile.width - 1.5,
                tile.height - 1.5,
                12.0,
            );
            color(cr, mark_tint, fill_alpha);
            cr.fill_preserve()?;
            let stroke_alpha = apply_mark_stroke_style(
                cr,
                mark,
                view.motion.mark_phase(),
                mark_t,
                view.high_contrast,
                card_mix * tile_alpha,
                1.55,
            );
            color(cr, mark_tint, stroke_alpha);
            cr.stroke()?;
            cr.set_dash(&[], 0.0);
        } else {
            let fill_alpha = if pressed {
                0.27
            } else {
                0.11 + 0.08 * focus
            } * card_mix
                * tile_alpha;
            let stroke_alpha = if view.high_contrast { 1.0 } else { 0.50 } * card_mix * tile_alpha;
            cr.set_line_width(if view.high_contrast { 1.5 } else { 1.0 });
            rounded_rect(
                cr,
                0.5 - tile.width / 2.0,
                0.5 - tile.height / 2.0,
                tile.width - 1.0,
                tile.height - 1.0,
                12.0,
            );
            color(cr, base_tint, fill_alpha);
            cr.fill_preserve()?;
            color(cr, base_tint, stroke_alpha);
            cr.stroke()?;
        }
    }
    let icon_y = lerp(-9.0, -15.0, bounds.box_t);
    let plate = lerp(32.0, 48.0, bounds.box_t);
    let icon_size = lerp(20.0, 26.0, bounds.box_t);
    let focus = slot.focus().clamp(0.0, 1.0);
    let bold = bounds.box_t < 0.5;
    let wrap = bounds.box_t >= 0.45;
    let label_y = lerp(11.0, 14.5, bounds.box_t);
    let avail_w = tile.width - 12.0;
    for face in &slot.faces {
        let alpha = face.opacity * tile_alpha;
        if alpha <= 0.008 {
            continue;
        }
        let item = &face.item;
        let icon_alpha = match active_mark {
            Some((FileMark::Cut, s)) => alpha * (1.0 - 0.38 * s),
            _ => alpha,
        };
        let (base_tint, tint_transitioning) =
            view.item_accent_mixed(item, slot.accent_mix(), pressed);
        let (plate_tint, plate_transitioning) = match active_mark {
            Some((m, s)) => (
                lerp_rgb(base_tint, p.mark_accent(m), 0.72 * s),
                tint_transitioning || (s > 0.002 && s < 0.998),
            ),
            None => (base_tint, tint_transitioning),
        };
        cr.save()?;
        let zoom = if pressed { 0.96 } else { 1.0 + 0.04 * focus };
        if (zoom - 1.0).abs() >= 1e-4 {
            cr.scale(zoom, zoom);
        }
        cr.translate(0.0, icon_y);
        let tilt = slot.tilt();
        if tilt.abs() >= 0.003 {
            cr.rotate(tilt);
        }
        draw_icon_plate_live(
            cr,
            item,
            plate_tint,
            plate_transitioning,
            0.0,
            plate,
            icon_size,
            p,
            icon_alpha,
        )?;
        cr.restore()?;

        // Cache-friendly tile labels: short labels share one unconstrained surface
        // across the entire morph; wrapped labels use settled tile width (122px)
        // so words never jitter between lines while tiles glide into place.
        let (nat_w, _) = measure_text(&item.label, 12.5, bold);
        let (key_w, wrap_lines, align, ellipsize) = if f64::from(nat_w) <= avail_w {
            (0, 0, Alignment::Left, EllipsizeMode::None)
        } else if wrap {
            ((CELL_W - 20.0) as i32, 2, Alignment::Center, EllipsizeMode::End)
        } else {
            let quantized = ((avail_w / 16.0).floor() as i32 * 16).max(48);
            (quantized, 0, Alignment::Center, EllipsizeMode::End)
        };
        let label_alpha = match active_mark {
            Some((FileMark::Cut, s)) => alpha * (1.0 - 0.14 * s),
            _ => alpha,
        };
        if let Some(cached) = cached_text_surface(
            cr,
            &item.label,
            12.5,
            bold,
            key_w,
            wrap_lines,
            ellipsize,
            align,
            p.text_primary,
            Some((p.text_shadow, 0.72)),
        )? {
            let tx = if key_w == 0 {
                -f64::from(cached.logical_w) * 0.5
            } else {
                -f64::from(key_w) * 0.5
            };
            paint_surface(
                cr,
                &cached.surface,
                tx + cached.origin_x,
                label_y + cached.origin_y,
                label_alpha,
            )?;
        }
    }
    if draw_badge {
        const SHORTCUTS: [&str; 8] = ["1", "2", "3", "4", "5", "6", "7", "8"];
        if let Some(&badge) = SHORTCUTS.get(slot.grid_index()) {
            draw_cached_label(
                cr,
                badge,
                10.0,
                false,
                tile.width / 2.0 - 16.0,
                -tile.height / 2.0 + 13.0,
                12.0,
                EllipsizeMode::End,
                if selected || pressed {
                    p.text_primary
                } else {
                    p.text_suggestion
                },
                (if selected || pressed { 0.92 } else { 0.62 }) * badge_alpha * tile_alpha,
            )?;
        }
    }
    cr.restore()
}

/// The progress bubble above a panel whose glass is still moving.
pub(super) fn draw_bubble_beside_glass(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    blur: &Region,
    alpha: f64,
) -> Result<(), cairo::Error> {
    if !b.has_floating_bubble || b.scale <= 0.0 || alpha <= 0.004 {
        return Ok(());
    }
    let _raster_guard = RasterScaleGuard::new(b.settled_scale);
    let area = b.damage_rect();
    let blur = (alpha > 0.5).then_some(blur);
    with_scratch_group(
        cr,
        area.x().into(),
        area.y().into(),
        area.width().into(),
        ((PROGRESS_BUBBLE_BAND + 24.0) * b.scale).ceil(),
        alpha,
        |cr| {
            configure_crisp_context(cr);
            cr.translate(b.cx, b.cy);
            cr.scale(b.scale, b.scale);
            draw_panel_progress_bubble(cr, b, view, Material::for_view(view), blur, 0.0)
        },
    )
}

pub(super) fn draw_panel_progress_bubble(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    material: Material,
    blur: Option<&Region>,
    inline_alpha: f64,
) -> Result<(), cairo::Error> {
    let Some(pb) = view.progress else {
        return Ok(());
    };
    if pb.full_view || view.motion.loading_pose().is_some() {
        return Ok(());
    }
    if b.has_inline_bubble {
        if inline_alpha <= 0.004 {
            return Ok(());
        }
        let (bubble_cy, bubble_w) = b.inline_bubble_local();
        cr.save()?;
        cr.translate(b.sidebar * 0.5, 0.0);
        let rect = draw_progress_capsule(
            cr,
            b.cx + b.sidebar * 0.5 * b.scale,
            b.cy,
            b.scale,
            bubble_cy,
            bubble_w,
            true,
            false,
            pb,
            view,
            material,
            None,
            inline_alpha,
        )?;
        cr.restore()?;
        if let Some(slot) = pb.bubble_rect {
            slot.set(Some(rect));
        }
    } else if b.has_floating_bubble && !b.shell_handled {
        let bubble_cy = -b.height * 0.5 - 10.0 - PROGRESS_BUBBLE_H * 0.5;
        let rect = draw_progress_capsule(
            cr,
            b.cx,
            b.cy,
            b.scale,
            bubble_cy,
            PROGRESS_BUBBLE_W,
            true,
            true,
            pb,
            view,
            material,
            blur,
            1.0,
        )?;
        if let Some(slot) = pb.bubble_rect {
            slot.set(Some(rect));
        }
    }
    Ok(())
}

fn draw_inline_progress_bar(
    cr: &Context,
    b: Bounds,
    pb: ProgressBar<'_>,
    high_contrast: bool,
    p: &Palette,
    center_y: f64,
) -> Result<(), cairo::Error> {
    let bar_w = (b.width - b.sidebar - 96.0).clamp(180.0, 340.0);
    let x = -bar_w * 0.5;
    let y = center_y;
    draw_cached_label(
        cr,
        pb.label,
        11.5,
        false,
        x,
        y,
        (bar_w - 48.0).max(40.0),
        EllipsizeMode::End,
        p.text_primary,
        0.95,
    )?;
    if !pb.percent.is_empty()
        && let Some(cached) = cached_text_surface(
            cr,
            pb.percent,
            11.5,
            true,
            48,
            0,
            EllipsizeMode::None,
            Alignment::Right,
            pb.accent,
            None,
        )?
    {
        let ty = y - f64::from(cached.logical_h) * 0.5;
        paint_surface(
            cr,
            &cached.surface,
            x + bar_w - 48.0 + cached.origin_x,
            ty + cached.origin_y,
            0.98,
        )?;
    }
    let expansion = 0.45;
    SnakeBar {
        x,
        center_y: y + 16.0,
        width: bar_w,
        progress: pb.fraction,
        expansion,
        wave: SnakeWave::new(expansion, 1.0, pb.fraction, bar_w),
        phase: pb.phase,
        accent: pb.accent,
        track: p.divider,
        high_contrast,
        opacity: 1.0,
    }
    .draw(cr)
}

pub fn draw(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    grid: &GridState,
) -> Result<Region, cairo::Error> {
    if b.scale <= 0.0 {
        return Ok(Region::create());
    }
    let _raster_guard = RasterScaleGuard::new(b.settled_scale);
    let p = view.palette;
    let material = Material::for_view(view);
    let q_mix = view.motion.query_bar_mix();
    let header_settled = !b.windowed || q_mix <= 0.001 || q_mix >= 0.999;
    let settled =
        !b.shell_handled && b.t >= 0.9999 && b.hole == 0.0 && b.box_t >= 0.9999 && header_settled;
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(b.cx, b.cy);
    cr.scale(b.scale, b.scale);

    if !b.shell_handled {
        if settled {
            draw_settled_box_shell_cached(cr, b, material, view.high_contrast, p)?;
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

    // Fade out only the ring's radial dividers & outer highlight arc; items themselves
    // are rendered once below so they glide seamlessly into the grid without ghosting.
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
            if sector_view.slot.born_in_box() || sector_view.slot.merging_to_ring() {
                continue;
            }
            if let Some((start, end)) = sector_view.slot.ring_sector() {
                let ring_sec = Sector {
                    slot: sector_view.slot,
                    start,
                    end,
                };
                draw_sector_chrome(cr, &ring_sec, view, p, ring_chrome)?;
            } else if sector_view.slot.ring_angle().is_none() {
                draw_sector_chrome(cr, &sector_view, view, p, ring_chrome)?;
            }
        }
        cr.restore()?;
    }

    let body_top = b.grid_top();
    let body_h = b.grid_body_h();
    let body_cy = body_top + body_h * 0.5;
    let mut drew_inline_loading = false;
    if b.windowed {
        let full_progress = view
            .progress
            .filter(|pb| pb.full_view || view.motion.loading_pose().is_some());
        let spinner_scale = (body_h.min(b.width - b.sidebar - 40.0) / 380.0).clamp(0.38, 0.68);
        let spinner_cy = if full_progress.is_some() {
            body_cy - 24.0
        } else {
            body_cy
        };
        cr.save()?;
        cr.rectangle(b.sidebar - b.width * 0.5, body_top, b.width - b.sidebar, body_h);
        cr.clip();
        cr.translate(b.sidebar * 0.5, 0.0);
        drew_inline_loading = draw_loading_spinner_inline(cr, view, spinner_cy, spinner_scale)?;
        if let Some(pb) = full_progress {
            let pb_y = if drew_inline_loading {
                spinner_cy + OUTER * spinner_scale + 22.0
            } else {
                body_cy
            };
            draw_inline_progress_bar(cr, b, pb, view.high_contrast, p, pb_y)?;
            drew_inline_loading = true;
        }
        cr.restore()?;
    }

    if !drew_inline_loading {
        let nav_slide = if b.windowed {
            view.motion.nav_slide()
        } else {
            0.0
        };
        let win_settle = if b.windowed {
            view.motion.window_settle()
        } else {
            1.0
        };
        let body_transform =
            b.windowed && (nav_slide.abs() > 0.05 || (win_settle - 1.0).abs() > 0.001);
        if body_transform {
            cr.save()?;
            cr.rectangle(b.sidebar - b.width * 0.5, body_top, b.width - b.sidebar, body_h);
            cr.clip();
            cr.translate(nav_slide, body_cy);
            if (win_settle - 1.0).abs() > 0.001 {
                cr.scale(win_settle, win_settle);
            }
            cr.translate(0.0, -body_cy);
        }
        for siblings in [true, false] {
            for sector in view.motion.sectors() {
                if sector.slot.ring_sibling() != siblings {
                    continue;
                }
                if sector.slot.index.is_some()
                    || sector.slot.merging_to_ring()
                    || b.box_t < 0.45
                    || (view.count == 0 && sector.slot.born_in_box())
                {
                    draw_tile(cr, b, sector, view, grid)?;
                }
            }
        }
        if body_transform {
            cr.restore()?;
        }
    }

    let box_chrome = if b.windowed {
        1.0
    } else {
        smoothstep(0.65, 0.96, b.box_t)
    };
    if box_chrome > 0.0 {
        let x = b.sidebar - b.width / 2.0 + 20.0;
        let top = -b.height / 2.0;
        favorites::draw_sidebar(cr, b, view, box_chrome)?;

        let range_text = if !drew_inline_loading && grid.total > 0 {
            format!(
                "{}–{} / {}",
                grid.first + 1,
                grid.first + view.count,
                grid.total
            )
        } else {
            String::new()
        };
        let range_width = f64::from(measure_text(&range_text, 11.5, false).0) + 4.0;
        let mut right = b.width / 2.0 - 20.0 - range_width;
        draw_cached_label(
            cr,
            &range_text,
            11.5,
            false,
            right,
            top + 23.0,
            range_width,
            EllipsizeMode::End,
            p.text_suggestion,
            0.90 * box_chrome,
        )?;
        if let Some(badge) = view.staging_badge {
            let (bw, _) = measure_text(badge.label, 11.0, true);
            let pill_w = (f64::from(bw) + 20.0).clamp(48.0, 148.0);
            let pill_cx = right - 10.0 - pill_w * 0.5;
            draw_staging_pill(
                cr,
                pill_cx,
                top + 23.0,
                badge,
                view.motion.mark_phase(),
                p,
                material,
                view.high_contrast,
                box_chrome,
            )?;
            right = pill_cx - pill_w * 0.5;
        }
        let title = if view.title.is_empty() {
            "Main menu"
        } else {
            view.title
        };
        draw_cached_label(
            cr,
            title,
            16.0,
            true,
            x,
            top + 23.0,
            (right - x - 12.0).max(20.0),
            EllipsizeMode::End,
            p.text_primary,
            box_chrome,
        )?;

        if b.has_inline_bubble {
            draw_panel_progress_bubble(cr, b, view, material, None, box_chrome)?;
        }

        let query_alpha = if b.windowed {
            if view.query.is_empty() {
                0.0
            } else {
                smoothstep(0.15, 0.85, q_mix).max(if q_mix <= 0.001 { 1.0 } else { 0.0 })
            }
        } else if view.query.is_empty() {
            0.0
        } else {
            box_chrome
        };
        if !view.query.is_empty() && query_alpha > 0.005 {
            let bar_x = b.sidebar - b.width / 2.0 + 18.0;
            let bar_y = top + 40.0 + if b.has_inline_bubble { BUBBLE_HEADER_EXTRA } else { 0.0 };
            let bar_w = b.width - b.sidebar - 36.0;
            let bar_h = 28.0;
            with_scratch_group(
                cr,
                bar_x - 2.0,
                bar_y - 2.0,
                bar_w + 4.0,
                bar_h + 4.0,
                query_alpha,
                |cr| {
                    rounded_rect(cr, bar_x, bar_y, bar_w, bar_h, 8.0);
                    color(cr, p.recessed_fill(), material.opacity(0.60, 0.76));
                    cr.fill_preserve()?;
                    cr.set_line_width(if view.high_contrast { 1.2 } else { 0.8 });
                    color(
                        cr,
                        p.capsule_border,
                        if view.high_contrast { 0.85 } else { 0.28 },
                    );
                    cr.stroke()?;

                    let path = text_layout(cr, view.query, 13.0, false);
                    add_suggestion(&path, view.query, view.suggestion, p);
                    path.set_ellipsize(if view.suggestion.is_empty() {
                        EllipsizeMode::Start
                    } else {
                        EllipsizeMode::Middle
                    });
                    label(
                        cr,
                        &path,
                        bar_x + 11.0,
                        bar_y + bar_h / 2.0,
                        bar_w - 22.0,
                        p.text_capsule,
                        1.0,
                    );
                    Ok(())
                },
            )?;
        }

        if !settled {
            draw_grid_divider(
                cr,
                b,
                b.grid_top() - 4.0,
                p.divider,
                (if view.high_contrast { 0.45 } else { 0.14 }) * box_chrome,
            )?;
        }

        if !drew_inline_loading
            && let Some((thumb_top, height)) = b.thumb(grid.first, grid.total)
        {
            let track_x = b.width / 2.0 - 10.0;
            rounded_rect(
                cr,
                track_x,
                b.grid_top() + 4.0,
                4.0,
                (b.grid_body_h() - 8.0).max(26.0),
                2.0,
            );
            color(
                cr,
                p.divider,
                (if view.high_contrast { 0.30 } else { 0.10 }) * box_chrome,
            );
            cr.fill()?;

            rounded_rect(cr, track_x, thumb_top, 4.0, height, 2.0);
            let thumb_rgb = lerp_rgb(p.text_suggestion, p.text_primary, 0.35);
            color(
                cr,
                thumb_rgb,
                (if view.high_contrast {
                    0.95
                } else if grid.dragging_thumb {
                    0.85
                } else {
                    0.52
                }) * box_chrome,
            );
            cr.fill()?;
        }

        if !settled {
            draw_grid_divider(
                cr,
                b,
                b.height / 2.0 - FOOTER + 2.0,
                p.divider,
                (if view.high_contrast { 0.40 } else { 0.11 }) * box_chrome,
            )?;
        }

        if !view.status.is_empty() {
            draw_cached_label(
                cr,
                view.status,
                11.5,
                false,
                x,
                b.height / 2.0 - FOOTER / 2.0 + 1.0,
                b.width - b.sidebar - 40.0,
                EllipsizeMode::Middle,
                p.text_suggestion,
                0.95 * box_chrome,
            )?;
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
            || !view.drives.is_empty()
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

pub struct ListState {
    pub first: usize,
    pub total: usize,
    pub selected: Option<usize>,
    pub dragging_thumb: bool,
}

fn draw_list_row(
    cr: &Context,
    bounds: Bounds,
    sector: Sector<'_>,
    view: &View<'_>,
    list: &ListState,
) -> Result<(), cairo::Error> {
    let slot = sector.slot;
    let i = slot.index;
    let has_scrollbar = list.total > LIST_ROWS;
    let row = bounds.list_row(&sector, has_scrollbar);
    if row.emerge_alpha <= 0.005 {
        return Ok(());
    }
    let row_alpha = row.emerge_alpha;
    let pressed = i.is_some() && view.pressed == i;
    let selected = i.is_some() && list.selected == i;
    let p = view.palette;
    let card_mix = smoothstep(0.18, 0.58, bounds.list_t);
    let draw_card = (pressed || selected) && card_mix > 0.0 && slot.faces.last().is_some();
    let clip_to_box = !bounds.tile_strictly_inside(&row, draw_card);

    cr.save()?;
    if clip_to_box {
        bounds.path(cr);
        cr.clip();
    }
    cr.translate(row.x, row.y);
    let focus = slot.focus().clamp(0.0, 1.0);
    let zoom = if pressed {
        0.985
    } else {
        1.0 + 0.012 * focus * card_mix
    };
    let total_scale = row.emerge_scale * zoom;
    if (total_scale - 1.0).abs() >= 1e-4 {
        cr.scale(total_scale, total_scale);
    }

    if draw_card && let Some(face) = slot.faces.last() {
        let (tint, _) = view.item_accent_mixed(&face.item, slot.accent_mix(), pressed);
        let fill_alpha = if pressed {
            0.27
        } else {
            0.13 + 0.08 * focus
        } * card_mix
            * row_alpha;
        let stroke_alpha = if view.high_contrast { 1.0 } else { 0.52 } * card_mix * row_alpha;
        cr.set_line_width(if view.high_contrast { 1.5 } else { 1.0 });
        rounded_rect(
            cr,
            0.5 - row.width / 2.0,
            0.5 - row.height / 2.0,
            row.width - 1.0,
            row.height - 1.0,
            10.0,
        );
        color(cr, tint, fill_alpha);
        cr.fill_preserve()?;
        color(cr, tint, stroke_alpha);
        cr.stroke()?;

        // Subtle left accent bar inside the selected option row.
        rounded_rect(cr, -row.width / 2.0 + 7.0, -8.0, 3.0, 16.0, 1.5);
        color(cr, tint, (0.72 + 0.25 * focus) * card_mix * row_alpha);
        cr.fill()?;
    } else if bounds.t > 0.65 && i.is_some_and(|idx| idx + 1 < view.count) {
        let div_alpha = (if view.high_contrast { 0.22 } else { 0.07 })
            * smoothstep(0.65, 0.95, bounds.t)
            * row_alpha;
        cr.set_line_width(1.0);
        color(cr, p.divider, div_alpha);
        cr.move_to(-row.width / 2.0 + 14.0, row.height / 2.0 + 1.5);
        cr.line_to(row.width / 2.0 - 14.0, row.height / 2.0 + 1.5);
        cr.stroke()?;
    }

    // No icons in the pick & choose menu; only fade out departing ring icons during early morph.
    let departing_icon_alpha = if slot.born_in_box() {
        0.0
    } else {
        (1.0 - bounds.t / 0.28).clamp(0.0, 1.0)
    };

    for face in &slot.faces {
        let alpha = face.opacity * row_alpha;
        if alpha <= 0.008 {
            continue;
        }
        let item = &face.item;
        if departing_icon_alpha > 0.01 {
            let (tint, tint_transitioning) =
                view.item_accent_mixed(item, slot.accent_mix(), pressed);
            draw_icon_plate_live(
                cr,
                item,
                tint,
                tint_transitioning,
                lerp(-9.0, 0.0, bounds.t),
                32.0,
                20.0,
                p,
                alpha * departing_icon_alpha,
            )?;
        }

        let bold = selected || pressed || item.active || bounds.t < 0.45;
        let left_pad = 16.0;
        let right_reserve = if item.active { 32.0 } else { left_pad };
        let text_w = (row.width - left_pad - right_reserve).max(24.0);
        let width_px = text_w.floor().max(1.0) as i32;
        let (nat_w, _) = measure_text(&item.label, 13.5, bold);
        let (key_w, key_ellip) = if nat_w <= width_px {
            (0, EllipsizeMode::None)
        } else {
            (width_px, EllipsizeMode::End)
        };
        if let Some(cached) = cached_text_surface(
            cr,
            &item.label,
            13.5,
            bold,
            key_w,
            0,
            key_ellip,
            Alignment::Left,
            p.text_primary,
            Some((p.text_shadow, 0.72)),
        )? {
            let centered_x = -f64::from(cached.logical_w).min(text_w) * 0.5;
            let aligned_x = -row.width / 2.0 + left_pad;
            let text_x = lerp(centered_x, aligned_x, smoothstep(0.15, 0.65, bounds.t));
            let text_y = lerp(11.0, 0.0, smoothstep(0.0, 0.45, bounds.t))
                - f64::from(cached.logical_h) * 0.5;
            paint_surface(
                cr,
                &cached.surface,
                text_x + cached.origin_x,
                text_y + cached.origin_y,
                alpha,
            )?;
        }

        if item.active {
            let dot_alpha = smoothstep(0.45, 0.85, bounds.list_t) * alpha;
            if dot_alpha > 0.01 {
                let dot_x = row.width / 2.0 - 16.0;
                let (tint, _) = view.item_accent_mixed(item, slot.accent_mix(), pressed);
                cr.new_sub_path();
                cr.arc(dot_x, 0.0, 3.6, 0.0, TAU);
                color(cr, tint, (if view.high_contrast { 1.0 } else { 0.92 }) * dot_alpha);
                cr.fill()?;
            }
        }
    }
    cr.restore()
}

pub fn draw_list(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    list: &ListState,
) -> Result<Region, cairo::Error> {
    if b.scale <= 0.0 {
        return Ok(Region::create());
    }
    let _raster_guard = RasterScaleGuard::new(b.settled_scale);
    let p = view.palette;
    let material = Material::for_view(view);
    let settled =
        !b.shell_handled && b.t >= 0.9999 && b.hole == 0.0 && b.list_t >= 0.9999 && b.list_rows_settled;
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(b.cx, b.cy);
    cr.scale(b.scale, b.scale);

    if !b.shell_handled {
        if settled {
            draw_settled_box_shell_cached(cr, b, material, view.high_contrast, p)?;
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

    for sector in view.motion.sectors() {
        if sector.slot.index.is_some() || b.list_t < 0.45 {
            draw_list_row(cr, b, sector, view, list)?;
        }
    }

    let box_chrome = smoothstep(0.60, 0.94, b.list_t);
    if box_chrome > 0.0 {
        let x = -b.width / 2.0 + 20.0;
        let top = -b.height / 2.0;

        let title = if view.title.is_empty() {
            "Choose Option"
        } else {
            view.title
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
            box_chrome,
        )?;

        if b.has_inline_bubble {
            draw_panel_progress_bubble(cr, b, view, material, None, box_chrome)?;
        }

        if !view.query.is_empty() {
            let bar_x = -b.width / 2.0 + 18.0;
            let bar_y = top + 40.0 + if b.has_inline_bubble { BUBBLE_HEADER_EXTRA } else { 0.0 };
            let bar_w = b.width - 36.0;
            let bar_h = 28.0;
            with_scratch_group(
                cr,
                bar_x - 2.0,
                bar_y - 2.0,
                bar_w + 4.0,
                bar_h + 4.0,
                box_chrome,
                |cr| {
                    rounded_rect(cr, bar_x, bar_y, bar_w, bar_h, 8.0);
                    color(cr, p.recessed_fill(), material.opacity(0.60, 0.76));
                    cr.fill_preserve()?;
                    cr.set_line_width(if view.high_contrast { 1.2 } else { 0.8 });
                    color(
                        cr,
                        p.capsule_border,
                        if view.high_contrast { 0.85 } else { 0.28 },
                    );
                    cr.stroke()?;

                    let path = text_layout(cr, view.query, 13.0, false);
                    add_suggestion(&path, view.query, view.suggestion, p);
                    path.set_ellipsize(if view.suggestion.is_empty() {
                        EllipsizeMode::Start
                    } else {
                        EllipsizeMode::Middle
                    });
                    label(
                        cr,
                        &path,
                        bar_x + 11.0,
                        bar_y + bar_h / 2.0,
                        bar_w - 22.0,
                        p.text_capsule,
                        1.0,
                    );
                    Ok(())
                },
            )?;
        }

        if !settled {
            draw_soft_divider(
                cr,
                b.width,
                b.grid_top() - 4.0,
                p.divider,
                (if view.high_contrast { 0.45 } else { 0.14 }) * box_chrome,
            )?;
        }

        if let Some((thumb_top, height)) = b.list_thumb(list.first, list.total) {
            let track_x = b.width / 2.0 - 10.0;
            let track_h = (b.list_body_height() - 8.0).max(24.0);
            rounded_rect(cr, track_x, b.grid_top() + 4.0, 4.0, track_h, 2.0);
            color(
                cr,
                p.divider,
                (if view.high_contrast { 0.30 } else { 0.10 }) * box_chrome,
            );
            cr.fill()?;

            rounded_rect(cr, track_x, thumb_top, 4.0, height, 2.0);
            let thumb_rgb = lerp_rgb(p.text_suggestion, p.text_primary, 0.35);
            color(
                cr,
                thumb_rgb,
                (if view.high_contrast {
                    0.95
                } else if list.dragging_thumb {
                    0.85
                } else {
                    0.52
                }) * box_chrome,
            );
            cr.fill()?;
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
            || !view.drives.is_empty()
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorPickerState {
    pub h: f64,
    pub s: f64,
    pub v: f64,
}

impl ColorPickerState {
    pub fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        let (h, s, v) = rgb_to_hsv(r, g, b);
        Self { h, s, v }
    }

    pub fn to_rgb(self) -> (u8, u8, u8) {
        hsv_to_rgb(self.h, self.s, self.v)
    }

    pub fn hue_rgb(self) -> Rgb {
        hsv_to_rgb_f64(self.h, 1.0, 1.0)
    }
}

pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let h = if delta <= 1e-9 {
        0.0
    } else if (max - rf).abs() <= 1e-9 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() <= 1e-9 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    let s = if max <= 1e-9 { 0.0 } else { delta / max };
    (h.rem_euclid(360.0), s, max)
}

pub fn hsv_to_rgb_f64(h: f64, s: f64, v: f64) -> Rgb {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r1 + m, g1 + m, b1 + m)
}

pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let (r, g, b) = hsv_to_rgb_f64(h, s, v);
    (
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

#[derive(Clone)]
pub struct InputState {
    pub title: String,
    pub placeholder: String,
    pub text: String,
    pub error: Option<String>,
    pub password: bool,
    pub reveal_password: bool,
    pub cursor: usize,
    pub selection: Option<(usize, usize)>,
    pub selected_button: Option<usize>,
    pub pressed_button: Option<usize>,
    pub shortcuts: bool,
    pub accent: Rgb,
    pub color: Option<ColorPickerState>,
}

#[derive(Clone, Debug)]
pub struct SliderState {
    pub field: SliderField,
    pub value: u8,
    pub visual_value: f64,
    pub visual_vel: f64,
    pub overshoot: f64,
    pub overshoot_vel: f64,
    pub thumb_scale: f64,
    pub thumb_scale_vel: f64,
    pub dragging: bool,
    pub hovered: bool,
    pub grab_offset_x: f64,
    pub selected_button: Option<usize>,
    pub pressed_button: Option<usize>,
    pub shortcuts: bool,
    pub accent: Rgb,
}

fn step_critical_spring(value: &mut f64, vel: &mut f64, goal: f64, dt: f64, omega: f64) -> bool {
    let offset = *value - goal;
    let slope = *vel + omega * offset;
    let decay = (-omega * dt).exp();
    *value = goal + decay * (offset + slope * dt);
    *vel = decay * (*vel - omega * slope * dt);
    if (*value - goal).abs() < 0.001 && vel.abs() < 0.01 {
        *value = goal;
        *vel = 0.0;
        return false;
    }
    true
}

impl SliderState {
    pub fn new(field: SliderField, initial_value: u8, shortcuts: bool, accent: Rgb) -> Self {
        let v = initial_value.clamp(field.min(), field.max());
        Self {
            field,
            value: v,
            visual_value: f64::from(v),
            visual_vel: 0.0,
            overshoot: 0.0,
            overshoot_vel: 0.0,
            thumb_scale: 1.0,
            thumb_scale_vel: 0.0,
            dragging: false,
            hovered: false,
            grab_offset_x: 0.0,
            selected_button: None,
            pressed_button: None,
            shortcuts,
            accent,
        }
    }

    pub fn set_dragged(&mut self, value: u8, exact: f64, overshoot: f64, reduced_motion: bool) {
        let min = self.field.min();
        let max = self.field.max();
        self.value = value.clamp(min, max);
        self.visual_value = exact.clamp(f64::from(min), f64::from(max));
        self.visual_vel = 0.0;
        self.overshoot = if reduced_motion { 0.0 } else { overshoot };
        self.overshoot_vel = 0.0;
    }

    pub fn set_stepped(&mut self, value: u8, reduced_motion: bool) {
        let v = value.clamp(self.field.min(), self.field.max());
        self.value = v;
        if reduced_motion {
            self.visual_value = f64::from(v);
            self.visual_vel = 0.0;
            self.overshoot = 0.0;
            self.overshoot_vel = 0.0;
        }
    }

    pub fn step_by(&mut self, delta: i16, reduced_motion: bool) -> bool {
        let min = i16::from(self.field.min());
        let max = i16::from(self.field.max());
        let next = (i16::from(self.value) + delta).clamp(min, max) as u8;
        if next == self.value {
            return false;
        }
        self.set_stepped(next, reduced_motion);
        true
    }

    pub fn end_drag(&mut self, reduced_motion: bool) {
        self.dragging = false;
        self.grab_offset_x = 0.0;
        if reduced_motion {
            self.visual_value = f64::from(self.value);
            self.visual_vel = 0.0;
            self.overshoot = 0.0;
            self.overshoot_vel = 0.0;
            self.thumb_scale = if self.hovered { 1.08 } else { 1.0 };
            self.thumb_scale_vel = 0.0;
        }
    }

    pub fn step(&mut self, dt: f64, reduced_motion: bool) -> bool {
        let goal_val = f64::from(self.value);
        let goal_scale = if self.dragging {
            1.16
        } else if self.hovered {
            1.08
        } else {
            1.0
        };
        if reduced_motion {
            let changed = (!self.dragging && (self.visual_value - goal_val).abs() > 0.001)
                || (!self.dragging && self.overshoot.abs() > 0.001)
                || (self.thumb_scale - goal_scale).abs() > 0.001;
            if !self.dragging {
                self.visual_value = goal_val;
                self.visual_vel = 0.0;
                self.overshoot = 0.0;
                self.overshoot_vel = 0.0;
            }
            self.thumb_scale = goal_scale;
            self.thumb_scale_vel = 0.0;
            return changed;
        }
        let mut active = false;
        if !self.dragging {
            active |= step_critical_spring(&mut self.visual_value, &mut self.visual_vel, goal_val, dt, 44.0);
            active |= step_critical_spring(&mut self.overshoot, &mut self.overshoot_vel, 0.0, dt, 44.0);
        }
        active |= step_critical_spring(&mut self.thumb_scale, &mut self.thumb_scale_vel, goal_scale, dt, 44.0);
        active
    }

    pub fn is_animating(&self) -> bool {
        let goal_val = f64::from(self.value);
        let goal_scale = if self.dragging {
            1.16
        } else if self.hovered {
            1.08
        } else {
            1.0
        };
        (!self.dragging && ((self.visual_value - goal_val).abs() > 0.001 || self.visual_vel.abs() > 0.01))
            || (!self.dragging && (self.overshoot.abs() > 0.001 || self.overshoot_vel.abs() > 0.01))
            || (self.thumb_scale - goal_scale).abs() > 0.001
            || self.thumb_scale_vel.abs() > 0.01
    }
}

fn char_to_byte_index(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

#[allow(clippy::too_many_arguments)]
fn draw_input_button(
    cr: &Context,
    rect: (f64, f64, f64, f64),
    btn_label: &str,
    badge: Option<&str>,
    primary: bool,
    focus: f64,
    selected: bool,
    pressed: bool,
    accent: Rgb,
    high_contrast: bool,
    p: &Palette,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let (bx, by, bw, bh) = rect;
    let cx = bx + bw * 0.5;
    let cy = by + bh * 0.5;
    let zoom = if pressed {
        0.97
    } else {
        1.0 + 0.018 * focus
    };

    cr.save()?;
    cr.translate(cx, cy);
    if (zoom - 1.0).abs() >= 1e-4 {
        cr.scale(zoom, zoom);
    }

    rounded_rect(cr, -bw * 0.5, -bh * 0.5, bw, bh, 9.0);
    if primary {
        let fill_a = if pressed {
            0.32
        } else if selected {
            0.23 + 0.07 * focus
        } else {
            0.15 + 0.10 * focus
        } * alpha;
        color(cr, accent, fill_a);
        cr.fill_preserve()?;
        cr.set_line_width(if high_contrast { 1.6 } else { 1.0 });
        color(
            cr,
            accent,
            if high_contrast {
                alpha
            } else if pressed || selected {
                0.82 * alpha
            } else {
                (0.48 + 0.28 * focus) * alpha
            },
        );
        cr.stroke()?;
    } else {
        let boost = if pressed {
            0.14
        } else if selected {
            0.09
        } else {
            0.05 * focus
        };
        color(cr, p.recessed_fill(), (0.68 + boost) * alpha);
        cr.fill_preserve()?;
        cr.set_line_width(if high_contrast { 1.5 } else { 0.95 });
        let border_tint = lerp_rgb(p.capsule_border, p.text_primary, 0.28 * focus);
        color(
            cr,
            border_tint,
            if high_contrast {
                0.95 * alpha
            } else if pressed || selected {
                0.64 * alpha
            } else {
                (0.32 + 0.22 * focus) * alpha
            },
        );
        cr.stroke()?;
    }

    draw_cached_centered_text(
        cr,
        btn_label,
        13.0,
        true,
        (0.0, 0.0),
        bw - 36.0,
        p.text_primary,
        p.text_shadow,
        alpha,
    )?;

    if let Some(badge_str) = badge {
        let badge_w = 18.0;
        let badge_h = 16.0;
        let badge_x = bw * 0.5 - badge_w - 8.0;
        let badge_y = -badge_h * 0.5;
        rounded_rect(cr, badge_x, badge_y, badge_w, badge_h, 4.5);
        let pill_tint = if primary { accent } else { p.capsule_border };
        color(
            cr,
            pill_tint,
            (if selected || pressed { 0.28 } else { 0.16 }) * alpha,
        );
        cr.fill_preserve()?;
        cr.set_line_width(0.75);
        color(
            cr,
            pill_tint,
            (if selected || pressed { 0.62 } else { 0.36 }) * alpha,
        );
        cr.stroke()?;

        draw_cached_centered_text(
            cr,
            badge_str,
            10.0,
            true,
            (badge_x + badge_w * 0.5, 0.0),
            badge_w,
            p.text_primary,
            p.text_shadow,
            (if selected || pressed { 0.96 } else { 0.84 }) * alpha,
        )?;
    }

    cr.restore()
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ColorSvKey {
    hue_tenths: u32,
    w: u64,
    h: u64,
    sx: u64,
    sy: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ColorHueKey {
    w: u64,
    h: u64,
    border: [u64; 3],
    sx: u64,
    sy: u64,
}

fn draw_color_sv_cached(
    cr: &Context,
    hue: f64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let (sx, sy) = raster_device_scale(cr);
    // Quantize hue to 0.1° (3600 steps) so morph frames and SV drags always hit cache.
    let hue_tenths = (hue.rem_euclid(360.0) * 10.0).round() as u32 % 3600;
    let key = ColorSvKey {
        hue_tenths,
        w: w.to_bits(),
        h: h.to_bits(),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    thread_local! {
        static CACHE: RefCell<Option<(ColorSvKey, ImageSurface)>> = const { RefCell::new(None) };
    }
    let surf = CACHE.with(|cache| -> Result<ImageSurface, cairo::Error> {
        let mut slot = cache.borrow_mut();
        if let Some((cached_key, surf)) = slot.as_ref()
            && *cached_key == key
        {
            return Ok(surf.clone());
        }
        let surf = ImageSurface::create(
            Format::ARgb32,
            (w * sx).ceil().max(1.0) as i32,
            (h * sy).ceil().max(1.0) as i32,
        )?;
        surf.set_device_scale(sx, sy);
        {
            let ctx = Context::new(&surf)?;
            rounded_rect(&ctx, 0.0, 0.0, w, h, 10.0);
            ctx.clip();
            let (hr, hg, hb) = hsv_to_rgb_f64(f64::from(hue_tenths) * 0.1, 1.0, 1.0);
            ctx.set_source_rgb(hr, hg, hb);
            ctx.rectangle(0.0, 0.0, w, h);
            ctx.fill()?;

            let sat_grad = LinearGradient::new(0.0, 0.0, w, 0.0);
            sat_grad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 1.0);
            sat_grad.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
            ctx.set_source(&sat_grad)?;
            ctx.rectangle(0.0, 0.0, w, h);
            ctx.fill()?;

            let val_grad = LinearGradient::new(0.0, 0.0, 0.0, h);
            val_grad.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
            val_grad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 1.0);
            ctx.set_source(&val_grad)?;
            ctx.rectangle(0.0, 0.0, w, h);
            ctx.fill()?;
        }
        *slot = Some((key, surf.clone()));
        Ok(surf)
    })?;
    paint_surface(cr, &surf, x, y, alpha)
}

fn draw_color_hue_cached(
    cr: &Context,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    border: Rgb,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let (sx, sy) = raster_device_scale(cr);
    let key = ColorHueKey {
        w: w.to_bits(),
        h: h.to_bits(),
        border: rgb_bits(border),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    thread_local! {
        static CACHE: RefCell<Option<(ColorHueKey, ImageSurface)>> = const { RefCell::new(None) };
    }
    const PAD: f64 = 2.0;
    let surf = CACHE.with(|cache| -> Result<ImageSurface, cairo::Error> {
        let mut slot = cache.borrow_mut();
        if let Some((cached_key, surf)) = slot.as_ref()
            && *cached_key == key
        {
            return Ok(surf.clone());
        }
        let surf = ImageSurface::create(
            Format::ARgb32,
            ((w + PAD * 2.0) * sx).ceil().max(1.0) as i32,
            ((h + PAD * 2.0) * sy).ceil().max(1.0) as i32,
        )?;
        surf.set_device_scale(sx, sy);
        {
            let ctx = Context::new(&surf)?;
            rounded_rect(&ctx, PAD, PAD, w, h, h * 0.5);
            let hue_grad = LinearGradient::new(PAD, PAD + h * 0.5, PAD + w, PAD + h * 0.5);
            hue_grad.add_color_stop_rgb(0.0, 1.0, 0.0, 0.0);
            hue_grad.add_color_stop_rgb(1.0 / 6.0, 1.0, 1.0, 0.0);
            hue_grad.add_color_stop_rgb(2.0 / 6.0, 0.0, 1.0, 0.0);
            hue_grad.add_color_stop_rgb(3.0 / 6.0, 0.0, 1.0, 1.0);
            hue_grad.add_color_stop_rgb(4.0 / 6.0, 0.0, 0.0, 1.0);
            hue_grad.add_color_stop_rgb(5.0 / 6.0, 1.0, 0.0, 1.0);
            hue_grad.add_color_stop_rgb(1.0, 1.0, 0.0, 0.0);
            ctx.set_source(&hue_grad)?;
            ctx.fill_preserve()?;
            ctx.set_line_width(0.9);
            color(&ctx, border, 0.38);
            ctx.stroke()?;
        }
        *slot = Some((key, surf.clone()));
        Ok(surf)
    })?;
    paint_surface(cr, &surf, x - PAD, y - PAD, alpha)
}

pub fn draw_input(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    input: &InputState,
) -> Result<Region, cairo::Error> {
    if b.scale <= 0.0 {
        return Ok(Region::create());
    }
    let _raster_guard = RasterScaleGuard::new(b.settled_scale);
    let p = view.palette;
    let material = Material::for_view(view);
    let settled = !b.shell_handled && b.t >= 0.9999 && b.hole == 0.0 && b.input_t >= 0.9999;
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(b.cx, b.cy);
    cr.scale(b.scale, b.scale);

    if !b.shell_handled {
        if settled {
            draw_settled_box_shell_cached(cr, b, material, view.high_contrast, p)?;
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

    // Smoothly glide and fade out previous items while transforming into the input rectangle.
    let item_fade = (1.0 - smoothstep(0.04, 0.44, b.input_t)).clamp(0.0, 1.0);
    if item_fade > 0.008 {
        cr.save()?;
        b.path(cr);
        cr.clip();
        let pull = lerp(1.0, 0.72, b.input_t);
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
            let base_x = if slot.born_in_box() {
                if b.list_t > b.box_t { rx } else { gx }
            } else {
                ring_x * (1.0 - grid_total).max(0.0) + gx * b.box_t + rx * b.list_t
            };
            let base_y = if slot.born_in_box() {
                if b.list_t > b.box_t { ry } else { gy }
            } else {
                ring_y * (1.0 - grid_total).max(0.0) + gy * b.box_t + ry * b.list_t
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
                    let (tint, tint_transitioning) =
                        view.item_accent_mixed(&face.item, slot.accent_mix(), false);
                    draw_icon_plate_live(
                        cr,
                        &face.item,
                        tint,
                        tint_transitioning,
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
        cr.restore()?;
    }

    let chrome = smoothstep(0.28, 0.92, b.input_t);
    if chrome > 0.005 {
        let top = -b.height / 2.0;
        let x = -b.width / 2.0 + 20.0;

        let title = if input.title.is_empty() {
            view.title
        } else {
            &input.title
        };
        let title_w = if input.color.is_some() {
            (b.width - 112.0).max(40.0)
        } else {
            (b.width - 40.0).max(40.0)
        };
        draw_cached_label(
            cr,
            title,
            15.5,
            true,
            x,
            top + 23.0,
            title_w,
            EllipsizeMode::End,
            p.text_primary,
            chrome,
        )?;

        if let Some(cp) = input.color {
            let (rf, gf, bf) = hsv_to_rgb_f64(cp.h, cp.s, cp.v);
            let sw = 54.0;
            let sh = 22.0;
            let sx = b.width * 0.5 - sw - 20.0;
            let sy = top + 12.0;
            rounded_rect(cr, sx, sy, sw, sh, 7.0);
            cr.set_source_rgba(rf, gf, bf, chrome);
            cr.fill_preserve()?;
            cr.set_line_width(1.2);
            color(cr, p.text_primary, 0.55 * chrome);
            cr.stroke()?;
        }

        if b.has_inline_bubble {
            draw_panel_progress_bubble(cr, b, view, material, None, chrome)?;
        }

        if !settled {
            draw_soft_divider(
                cr,
                b.width,
                b.grid_top() - 4.0,
                p.divider,
                (if view.high_contrast { 0.45 } else { 0.14 }) * chrome,
            )?;
        }

        if let Some(cp) = input.color {
            let (rf, gf, bf) = hsv_to_rgb_f64(cp.h, cp.s, cp.v);
            let (hr, hg, hb) = cp.hue_rgb();

            // 2D Saturation / Value color square (cached per quantized hue & dimensions).
            let (sx, sy, sw, sh) = b.color_sv_rect();
            draw_color_sv_cached(cr, cp.h, sx, sy, sw, sh, chrome)?;

            rounded_rect(cr, sx, sy, sw, sh, 10.0);
            cr.set_line_width(if view.high_contrast { 1.4 } else { 0.9 });
            color(
                cr,
                p.capsule_border,
                (if view.high_contrast { 0.9 } else { 0.36 }) * chrome,
            );
            cr.stroke()?;

            // SV reticle thumb.
            let sv_x = sx + cp.s.clamp(0.0, 1.0) * sw;
            let sv_y = sy + (1.0 - cp.v.clamp(0.0, 1.0)) * sh;
            cr.new_path();
            cr.arc(sv_x, sv_y + 1.0, 9.5, 0.0, TAU);
            color(cr, p.shadow, 0.48 * chrome);
            cr.fill()?;

            cr.new_path();
            cr.arc(sv_x, sv_y, 8.0, 0.0, TAU);
            cr.set_source_rgba(rf, gf, bf, chrome);
            cr.fill_preserve()?;
            cr.set_line_width(2.4);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.96 * chrome);
            cr.stroke()?;

            cr.new_path();
            cr.arc(sv_x, sv_y, 9.2, 0.0, TAU);
            cr.set_line_width(0.8);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.35 * chrome);
            cr.stroke()?;

            // Rainbow Hue bar (cached per dimensions & border color).
            let (hx, hy, hw, hh) = b.color_hue_rect();
            let hue_mid_y = hy + hh * 0.5;
            draw_color_hue_cached(cr, hx, hy, hw, hh, p.capsule_border, chrome)?;

            // Hue thumb.
            let hue_x = hx + (cp.h.rem_euclid(360.0) / 360.0) * hw;
            cr.new_path();
            cr.arc(hue_x, hue_mid_y + 1.0, 10.0, 0.0, TAU);
            color(cr, p.shadow, 0.48 * chrome);
            cr.fill()?;

            cr.new_path();
            cr.arc(hue_x, hue_mid_y, 8.4, 0.0, TAU);
            cr.set_source_rgba(hr, hg, hb, chrome);
            cr.fill_preserve()?;
            cr.set_line_width(2.4);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.96 * chrome);
            cr.stroke()?;

            cr.new_path();
            cr.arc(hue_x, hue_mid_y, 9.6, 0.0, TAU);
            cr.set_line_width(0.8);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.35 * chrome);
            cr.stroke()?;
        }

        // Flat recessed text entry field with crisp focus border.
        let (fx, fy, fw, fh) = if input.color.is_some() {
            b.color_hex_field_rect()
        } else {
            b.input_field_rect()
        };
        let has_error = input.error.as_deref().is_some_and(|e| !e.is_empty());
        rounded_rect(cr, fx, fy, fw, fh, 10.0);
        color(
            cr,
            p.recessed_fill(),
            material.opacity(0.68, 0.82) * chrome,
        );
        cr.fill_preserve()?;
        cr.set_line_width(if view.high_contrast || has_error { 1.6 } else { 1.1 });
        let field_border = if has_error {
            input.accent
        } else {
            lerp_rgb(p.capsule_border, input.accent, 0.58)
        };
        color(
            cr,
            field_border,
            (if view.high_contrast || has_error {
                0.96
            } else {
                0.76
            }) * chrome,
        );
        cr.stroke()?;

        if let Some(err_msg) = input.error.as_deref().filter(|e| !e.is_empty()) {
            draw_cached_label(
                cr,
                err_msg,
                11.5,
                false,
                fx + 4.0,
                fy + fh + 11.0,
                (fw - 8.0).max(24.0),
                EllipsizeMode::End,
                input.accent,
                0.96 * chrome,
            )?;
        }

        // Text content, selection highlight, placeholder, eye toggle, and cursor inside the input field.
        let pad_x = 12.0;
        let show_eye = input.password && input.color.is_none();
        let right_reserve = if show_eye { 36.0 } else { pad_x };
        let avail_w = (fw - pad_x - right_reserve).max(16.0);
        let display_text = if input.password && !input.reveal_password {
            "•".repeat(input.text.chars().count())
        } else {
            input.text.clone()
        };
        let text_lay = text_layout(cr, &display_text, 14.0, false);
        let cursor_byte = char_to_byte_index(&display_text, input.cursor);
        let cursor_pos = text_lay.index_to_pos(cursor_byte as i32);
        let cursor_x = f64::from(cursor_pos.x()) / f64::from(SCALE);
        let scroll_x = (cursor_x - (avail_w - 4.0)).max(0.0);

        cr.save()?;
        cr.rectangle(fx + pad_x - 2.0, fy + 2.0, avail_w + 4.0, fh - 4.0);
        cr.clip();

        if let Some((sel_start, sel_end)) = input.selection
            && sel_start != sel_end
        {
            let (c0, c1) = if sel_start < sel_end {
                (sel_start, sel_end)
            } else {
                (sel_end, sel_start)
            };
            let b0 = char_to_byte_index(&display_text, c0);
            let b1 = char_to_byte_index(&display_text, c1);
            let x0 = f64::from(text_lay.index_to_pos(b0 as i32).x()) / f64::from(SCALE);
            let x1 = f64::from(text_lay.index_to_pos(b1 as i32).x()) / f64::from(SCALE);
            if x1 > x0 {
                rounded_rect(
                    cr,
                    fx + pad_x - scroll_x + x0,
                    fy + 6.0,
                    x1 - x0,
                    fh - 12.0,
                    4.0,
                );
                color(cr, input.accent, 0.34 * chrome);
                cr.fill()?;
            }
        }

        if !display_text.is_empty() {
            let (_, th) = text_lay.pixel_size();
            color(cr, p.text_capsule, chrome);
            cr.move_to(fx + pad_x - scroll_x, fy + (fh - f64::from(th)) * 0.5);
            pangocairo::functions::show_layout(cr, &text_lay);
            cr.new_path();
        } else if !input.placeholder.is_empty() {
            let ph_lay = text_layout(cr, &input.placeholder, 13.5, false);
            ph_lay.set_ellipsize(EllipsizeMode::End);
            ph_lay.set_width((avail_w * f64::from(SCALE)) as i32);
            let (_, th) = ph_lay.pixel_size();
            color(cr, p.text_suggestion, 0.65 * chrome);
            cr.move_to(fx + pad_x, fy + (fh - f64::from(th)) * 0.5);
            pangocairo::functions::show_layout(cr, &ph_lay);
            cr.new_path();
        }

        // Caret bar.
        let caret_x = fx + pad_x - scroll_x + cursor_x;
        let caret_h = fh - 14.0;
        rounded_rect(cr, caret_x, fy + (fh - caret_h) * 0.5, 1.8, caret_h, 0.9);
        color(cr, input.accent, 0.95 * chrome);
        cr.fill()?;
        cr.restore()?;

        if show_eye {
            let (ex, ey, ew, eh) = b.input_eye_rect();
            let ecx = ex + ew * 0.5;
            let ecy = ey + eh * 0.5;
            cr.save()?;
            cr.translate(ecx, ecy);
            cr.set_line_width(1.5);
            cr.set_line_cap(LineCap::Round);
            cr.set_line_join(LineJoin::Round);
            color(
                cr,
                if input.reveal_password {
                    input.accent
                } else {
                    p.text_suggestion
                },
                (if input.reveal_password { 0.95 } else { 0.78 }) * chrome,
            );
            // Eye almond outline
            cr.new_path();
            cr.move_to(-8.0, 0.0);
            cr.curve_to(-4.5, -5.2, 4.5, -5.2, 8.0, 0.0);
            cr.curve_to(4.5, 5.2, -4.5, 5.2, -8.0, 0.0);
            cr.stroke()?;
            // Pupil
            cr.new_path();
            cr.arc(0.0, 0.0, 2.2, 0.0, TAU);
            cr.stroke()?;
            if !input.reveal_password {
                cr.new_path();
                cr.move_to(-6.2, 5.2);
                cr.line_to(6.2, -5.2);
                cr.stroke()?;
            }
            cr.restore()?;
        }

        if !settled {
            draw_soft_divider(
                cr,
                b.width,
                b.height / 2.0 - b.footer + 2.0,
                p.divider,
                (if view.high_contrast { 0.40 } else { 0.11 }) * chrome,
            )?;
        }

        let [done_rect, cancel_rect] = b.input_button_rects();
        draw_input_button(
            cr,
            done_rect,
            "Done",
            input.shortcuts.then_some("1"),
            true,
            view.motion.input_button_focus(0),
            input.selected_button == Some(0),
            input.pressed_button == Some(0),
            input.accent,
            view.high_contrast,
            p,
            chrome,
        )?;
        draw_input_button(
            cr,
            cancel_rect,
            "Cancel",
            input.shortcuts.then_some("2"),
            false,
            view.motion.input_button_focus(1),
            input.selected_button == Some(1),
            input.pressed_button == Some(1),
            input.accent,
            view.high_contrast,
            p,
            chrome,
        )?;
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
            || !view.drives.is_empty()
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

pub fn draw_slider(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    slider: &SliderState,
) -> Result<Region, cairo::Error> {
    if b.scale <= 0.0 {
        return Ok(Region::create());
    }
    let _raster_guard = RasterScaleGuard::new(b.settled_scale);
    let p = view.palette;
    let material = Material::for_view(view);
    let settled = !b.shell_handled && b.t >= 0.9999 && b.hole == 0.0 && b.input_t >= 0.9999;
    cr.save()?;
    configure_crisp_context(cr);
    cr.translate(b.cx, b.cy);
    cr.scale(b.scale, b.scale);

    if !b.shell_handled {
        if settled {
            draw_settled_box_shell_cached(cr, b, material, view.high_contrast, p)?;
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

    let chrome = smoothstep(0.28, 0.92, b.input_t);
    if chrome > 0.005 {
        let top = -b.height * 0.5;
        let x = -b.width * 0.5 + 20.0;

        draw_cached_label(
            cr,
            slider.field.label(),
            15.5,
            true,
            x,
            top + 23.0,
            (b.width - 112.0).max(40.0),
            EllipsizeMode::End,
            p.text_primary,
            chrome,
        )?;

        // Live percentage pill in header
        let pill_w = 58.0;
        let pill_h = 24.0;
        let px = b.width * 0.5 - pill_w - 20.0;
        let py = top + 11.0;
        rounded_rect(cr, px, py, pill_w, pill_h, pill_h * 0.5);
        color(
            cr,
            slider.accent,
            (if slider.dragging { 0.28 } else { 0.18 }) * chrome,
        );
        cr.fill_preserve()?;
        cr.set_line_width(1.0);
        color(
            cr,
            slider.accent,
            (if slider.dragging { 0.78 } else { 0.52 }) * chrome,
        );
        cr.stroke()?;
        let value_text = slider.field.format_value(slider.value);
        draw_cached_centered_text(
            cr,
            &value_text,
            12.5,
            true,
            (px + pill_w * 0.5, py + pill_h * 0.5),
            pill_w - 6.0,
            p.text_primary,
            p.text_shadow,
            chrome,
        )?;

        if b.has_inline_bubble {
            draw_panel_progress_bubble(cr, b, view, material, None, chrome)?;
        }

        if !settled {
            draw_soft_divider(
                cr,
                b.width,
                b.grid_top() - 4.0,
                p.divider,
                (if view.high_contrast { 0.45 } else { 0.14 }) * chrome,
            )?;
        }

        let (tx, ty, tw, th) = b.slider_track_rect();
        let track_r = th * 0.5;
        let track_shift = slider.overshoot * 0.35;
        let track_x = tx + track_shift;
        let min_f = f64::from(slider.field.min());
        let span = f64::from(slider.field.max().saturating_sub(slider.field.min()).max(1));
        let frac = ((slider.visual_value - min_f) / span).clamp(0.0, 1.0);
        let thumb_x = tx + frac * tw + slider.overshoot;
        let thumb_y = ty + th * 0.5;

        // Recessed track well (stays legible even at 100% translucency)
        rounded_rect(cr, track_x, ty, tw, th, track_r);
        color(
            cr,
            p.recessed_fill(),
            material.control_opacity(0.36, 0.80) * chrome,
        );
        cr.fill_preserve()?;
        cr.set_line_width(if view.high_contrast { 1.4 } else { 1.0 });
        color(
            cr,
            p.capsule_border,
            (if view.high_contrast { 0.90 } else { 0.42 }) * chrome,
        );
        cr.stroke()?;

        // Flat filled accent progress bar up to thumb center
        let fill_w = (thumb_x - track_x).clamp(0.0, tw);
        if fill_w > 1.0 {
            rounded_rect(cr, track_x, ty, fill_w.max(th), th, track_r);
            color(cr, slider.accent, 0.90 * chrome);
            cr.fill()?;
        }

        // Subtle tick detents underneath track
        let tick_top = ty + th + 9.0;
        let ticks = slider.field.tick_count().max(1);
        for step in 0..=ticks {
            let t = f64::from(step) / f64::from(ticks);
            let tick_x = track_x + t * tw;
            let h = if step == 0 || step == ticks { 5.5 } else { 4.0 };
            let a = if step == 0 || step == ticks { 0.44 } else { 0.28 };
            cr.new_path();
            cr.move_to(tick_x, tick_top);
            cr.line_to(tick_x, tick_top + h);
            cr.set_line_width(1.2);
            cr.set_line_cap(LineCap::Round);
            color(cr, p.divider, a * chrome);
            cr.stroke()?;
        }

        // Wayfinding endpoint labels + optional override context hint
        let lbl_y = tick_top + 16.0;
        draw_cached_label(
            cr,
            slider.field.min_label(),
            10.5,
            false,
            track_x,
            lbl_y,
            120.0,
            EllipsizeMode::End,
            p.text_suggestion,
            0.90 * chrome,
        )?;
        {
            thread_local! {
                static MAX_LBL_CACHE: RefCell<Option<(String, (u64, u64), gtk::pango::Layout)>> =
                    const { RefCell::new(None) };
            }
            let max_text = slider.field.max_label();
            let scale_key = raster_device_scale(cr);
            let scale_bits = (scale_key.0.to_bits(), scale_key.1.to_bits());
            let layout = MAX_LBL_CACHE.with(|cell| {
                let mut slot = cell.borrow_mut();
                if let Some((cached_text, cached_scale, cached_layout)) = slot.as_ref()
                    && cached_text == max_text
                    && *cached_scale == scale_bits
                {
                    return cached_layout.clone();
                }
                let l = text_layout(cr, max_text, 10.5, false);
                l.set_width(120 * gtk::pango::SCALE);
                l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                l.set_alignment(gtk::pango::Alignment::Right);
                *slot = Some((max_text.to_owned(), scale_bits, l.clone()));
                l
            });
            pangocairo::functions::update_layout(cr, &layout);
            let (_, lh) = layout.pixel_size();
            cr.move_to(track_x + tw - 120.0, lbl_y - f64::from(lh) * 0.5);
            color(cr, p.text_suggestion, 0.90 * chrome);
            pangocairo::functions::show_layout(cr, &layout);
            cr.new_path();
        }

        let hint = if view.high_contrast && slider.field.is_appearance() {
            Some("High Contrast active")
        } else {
            None
        };
        if let Some(hint_str) = hint {
            draw_cached_centered_text(
                cr,
                hint_str,
                10.5,
                true,
                (track_x + tw * 0.5, lbl_y),
                (tw - 190.0).max(40.0),
                slider.accent,
                p.text_shadow,
                0.92 * chrome,
            )?;
        }

        // Tactile physical thumb knob with crisp border + scale feedback (no glow halo)
        let knob_r = 9.0 * slider.thumb_scale;
        cr.new_path();
        cr.arc(thumb_x, thumb_y + 1.5, knob_r + 1.5, 0.0, TAU);
        color(cr, p.shadow, 0.45 * chrome);
        cr.fill()?;

        cr.new_path();
        cr.arc(thumb_x, thumb_y, knob_r, 0.0, TAU);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.98 * chrome);
        cr.fill_preserve()?;
        cr.set_line_width(if slider.dragging { 2.0 } else { 1.6 });
        color(cr, slider.accent, 0.96 * chrome);
        cr.stroke()?;

        if !settled {
            draw_soft_divider(
                cr,
                b.width,
                b.height * 0.5 - b.footer + 2.0,
                p.divider,
                (if view.high_contrast { 0.40 } else { 0.11 }) * chrome,
            )?;
        }

        let [done_rect, cancel_rect] = b.input_button_rects();
        draw_input_button(
            cr,
            done_rect,
            "Done",
            slider.shortcuts.then_some("1"),
            true,
            view.motion.input_button_focus(0),
            slider.selected_button == Some(0),
            slider.pressed_button == Some(0),
            slider.accent,
            view.high_contrast,
            p,
            chrome,
        )?;
        draw_input_button(
            cr,
            cancel_rect,
            "Cancel",
            slider.shortcuts.then_some("2"),
            false,
            view.motion.input_button_focus(1),
            slider.selected_button == Some(1),
            slider.pressed_button == Some(1),
            slider.accent,
            view.high_contrast,
            p,
            chrome,
        )?;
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
            || !view.drives.is_empty()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn items(count: usize) -> Vec<Item> {
        (0..count)
            .map(|i| Item {
                label: format!("Folder {i}"),
                icon: Icon::Folder,
                active: false,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                mark: None,
            })
            .collect()
    }

    #[test]
    fn resizing_ring_uses_one_outline_for_paint_blur_and_input() {
        let size = (510.0, 380.0);
        let anchor = (9.0, 12.0);
        let mut motion = Motion::default();
        motion.update(items(9), None, false);
        let bounds = |m: &Motion| Bounds::new(size, anchor, true, m);
        let initial = bounds(&motion);
        motion.set_box(true);
        motion.advance(0.05);
        let mid = bounds(&motion);
        assert!(mid.width > initial.width && mid.width < WIDTH);
        assert!(mid.radius < initial.radius && mid.hole > 0.0);
        let mask = mid.blur_region().unwrap();
        for (x, y) in [
            (mid.cx, mid.cy),
            (mid.cx + mid.width * mid.scale * 0.41, mid.cy),
            (0.0, 0.0),
        ] {
            let pt = (x.floor() + 0.5, y.floor() + 0.5);
            assert_eq!(
                mid.contains(pt),
                mask.contains_point(pt.0 as i32, pt.1 as i32)
            );
        }
        motion.set_box(false);
        assert_eq!(mid.width, bounds(&motion).width);
        motion.set_box(true);
        motion.advance(10.0);
        let grid = bounds(&motion);
        assert_eq!(grid.hole, 0.0);
        assert!(grid.cx - grid.width * grid.scale / 2.0 >= 0.0);
        assert!(grid.cy - grid.height * grid.scale / 2.0 >= 0.0);
        for i in 0..12 {
            let x = -WIDTH / 2.0 + LEFT + (i % GRID_COLUMNS) as f64 * CELL_W + CELL_W / 2.0;
            let y = grid.grid_top() + (i / GRID_COLUMNS) as f64 * CELL_H + CELL_H / 2.0;
            let pos = (grid.cx + x * grid.scale, grid.cy + y * grid.scale);
            assert_eq!(grid.hit(pos, &motion), (i < 9).then_some(i));
        }
        assert!(grid.thumb(0, 12).is_none());
        let (_, height) = grid.thumb(0, 19).unwrap();
        let track = |y| {
            (
                grid.cx + (WIDTH / 2.0 - 7.0) * grid.scale,
                grid.cy + y * grid.scale,
            )
        };
        let grab = grid
            .grab_thumb(track(grid.grid_top() + 8.0), 0, 19)
            .unwrap();
        assert_eq!(
            grid.dragged_first(
                track(grid.grid_top() + GRID_H - 4.0 - height + grab),
                grab,
                19,
            ),
            8
        );
    }

    #[test]
    fn sweeping_focus_leaves_only_the_current_tile_highlighted() {
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.update(items(12), None, false);
        let palette = Palette::default();
        let bounds = Bounds::new((800.0, 600.0), (400.0, 300.0), false, &motion);
        let sample = |motion: &Motion, selected: Option<usize>| {
            let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 800, 600).unwrap();
            let view = View {
                motion,
                palette: &palette,
                count: 12,
                pressed: None,
                title: "Applications",
                query: "",
                suggestion: "",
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
            draw(
                &Context::new(&image).unwrap(),
                bounds,
                &view,
                &GridState {
                    first: 0,
                    total: 12,
                    selected,
                    shortcuts: true,
                    dragging_thumb: false,
                },
            )
            .unwrap();
            let stride = image.stride() as usize;
            let data = image.data().unwrap();
            motion
                .sectors()
                .map(|s| {
                    let tile = bounds.tile(&s);
                    let x = (bounds.cx + tile.x - tile.width / 2.0 + 5.0) as usize;
                    let y = (bounds.cy + tile.y) as usize;
                    let at = y * stride + x * 4;
                    u32::from_ne_bytes(data[at..at + 4].try_into().unwrap())
                })
                .collect::<Vec<_>>()
        };
        let idle = sample(&motion, None);
        for i in 0..12 {
            motion.select(Some(i));
            motion.advance(0.009);
        }
        let active = sample(&motion, Some(11));
        assert_eq!(idle[..11], active[..11]);
        assert_ne!(idle[11], active[11]);
    }

    #[test]
    fn closing_box_spring_never_overshoots_or_rebounds() {
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.update(items(12), None, false);
        assert_eq!(motion.box_mix(), 1.0);
        motion.set_box(false);
        let mut prev = motion.box_mix();
        for _ in 0..120 {
            motion.advance(1.0 / 120.0);
            let cur = motion.box_mix();
            assert!(cur <= prev + 1e-12, "closing box rebounded from {prev} to {cur}");
            assert!(cur >= 0.0, "closing box overshot below 0: {cur}");
            prev = cur;
        }
        assert_eq!(motion.box_mix(), 0.0);
    }

    #[test]
    fn explorer_damage_rect_contains_every_painted_pixel_across_morph() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.update(items(6), Some(0), false);
        motion.set_box(true);
        motion.update(items(12), Some(0), true);

        let zero_bounds = Bounds::new((0.0, 0.0), (0.0, 0.0), true, &motion);
        let empty = zero_bounds.damage_rect();
        assert_eq!((empty.width(), empty.height()), (0, 0));

        let grid = GridState {
            first: 0,
            total: 36,
            selected: Some(0),
            shortcuts: true,
            dragging_thumb: false,
        };
        for step in [0.0, 0.03, 0.06, 0.12, 3.0] {
            if step > 0.0 {
                motion.advance(step);
            }
            let bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);
            let damage = bounds.damage_rect();
            let mut surface = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
            let cr = Context::new(&surface).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 12,
                pressed: Some(0),
                title: "Applications",
                query: "folder",
                suggestion: " 0",
                status: "36 items found",
                page: None,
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
            draw(&cr, bounds, &view, &grid).unwrap();
            drop(cr);

            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            let (mut min_x, mut min_y) = (i32::MAX, i32::MAX);
            let (mut max_x, mut max_y) = (i32::MIN, i32::MIN);
            for py in 0..900 {
                let row = py as usize * stride;
                for px in 0..900 {
                    if data[row + px as usize * 4 + 3] != 0 {
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px + 1);
                        max_y = max_y.max(py + 1);
                    }
                }
            }
            assert!(
                min_x >= damage.x()
                    && min_y >= damage.y()
                    && max_x <= damage.x() + damage.width()
                    && max_y <= damage.y() + damage.height(),
                "morph t={:.2} painted ({min_x},{min_y})..({max_x},{max_y}) escaped damage ({},{})..({},{})",
                bounds.t,
                damage.x(),
                damage.y(),
                damage.x() + damage.width(),
                damage.y() + damage.height()
            );
        }
    }

    #[test]
    fn tile_clip_guard_keeps_center_hole_transparent_and_rejects_boundary_tiles() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.update(items(6), Some(0), false);
        motion.set_box(true);
        motion.update(items(12), Some(0), true);
        motion.advance(0.05);
        let mid = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);
        assert!(mid.hole > 10.0);

        // A tile overlapping the center hole or a rounded corner must NOT skip clipping.
        let hole_tile = Tile {
            x: 0.0,
            y: 0.0,
            width: 120.0,
            height: 90.0,
            emerge_alpha: 1.0,
            emerge_scale: 1.0,
        };
        assert!(!mid.tile_strictly_inside(&hole_tile, false));
        let corner_tile = Tile {
            x: mid.width * 0.5 - 10.0,
            y: -mid.height * 0.5 + 10.0,
            width: 120.0,
            height: 90.0,
            emerge_alpha: 1.0,
            emerge_scale: 1.0,
        };
        assert!(!mid.tile_strictly_inside(&corner_tile, true));

        // Render mid-morph with hole > 10px and assert the center hole stays completely clear.
        let mut surface = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
        let cr = Context::new(&surface).unwrap();
        let view = View {
            motion: &motion,
            palette: &palette,
            count: 12,
            pressed: Some(0),
            title: "Files",
            query: "test",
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
        let grid = GridState {
            first: 0,
            total: 12,
            selected: Some(0),
            shortcuts: true,
            dragging_thumb: false,
        };
        draw(&cr, mid, &view, &grid).unwrap();
        drop(cr);
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let safe_r = (mid.hole - 2.5) * mid.scale;
        for dy in -20..=20 {
            for dx in -20..=20 {
                if f64::from(dx).hypot(f64::from(dy)) < safe_r {
                    let px = (mid.cx as i32 + dx) as usize;
                    let py = (mid.cy as i32 + dy) as usize;
                    let alpha = data[py * stride + px * 4 + 3];
                    assert_eq!(
                        alpha, 0,
                        "tile leaked into center hole at offset ({dx},{dy}), alpha={alpha}"
                    );
                }
            }
        }

        // Once settled, an interior tile qualifies for the unclipped fast path.
        motion.advance(5.0);
        let settled = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);
        let interior = Tile {
            x: 0.0,
            y: 0.0,
            width: 120.0,
            height: 90.0,
            emerge_alpha: 1.0,
            emerge_scale: 1.0,
        };
        assert!(settled.tile_strictly_inside(&interior, true));
    }

    #[test]
    fn settled_box_cache_invalidates_on_query_material_and_palette_changes() {
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.update(items(12), None, false);

        let sample = |has_query: bool, material: Material, high_contrast: bool, palette: &Palette| {
            let bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), has_query, &motion);
            let mut surface = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
            {
                let cr = Context::new(&surface).unwrap();
                cr.translate(bounds.cx, bounds.cy);
                draw_settled_box_shell_cached(&cr, bounds, material, high_contrast, palette)
                    .unwrap();
            }
            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            let px = |x: usize, y: usize| {
                let at = y * stride + x * 4;
                [data[at], data[at + 1], data[at + 2], data[at + 3]]
            };
            // Center pixel (material/color) and top-edge pixel at query-box height (size check).
            let query_height = HEADER_QUERY + GRID_H + FOOTER;
            let top_query_y = (bounds.cy - query_height * 0.5 + 3.0) as usize;
            (px(450, 450), px(450, top_query_y))
        };

        let base = Palette::default();
        let (center_frosted, edge_no_query) = sample(false, Material::frosted(), false, &base);
        let (center_solid, edge_with_query) = sample(true, Material::solid(), false, &base);
        assert!(center_solid[3] > center_frosted[3]);
        // With query=true the box is taller, so the pixel near its top edge is opaque; without query it's outside the box (shadow only).
        assert!(edge_with_query[3] > edge_no_query[3] + 100);

        let mut blue = base;
        blue.ring_top = (0.05, 0.10, 0.90);
        blue.ring_mid = (0.05, 0.10, 0.90);
        blue.ring_bottom = (0.05, 0.10, 0.90);
        let (center_blue, _) = sample(true, Material::solid(), false, &blue);
        // Cairo ARGB32 on little-endian stores [B, G, R, A].
        assert!(center_blue[0] > center_solid[0] + 50);
    }

    #[test]
    fn input_box_morphs_from_ring_hits_done_and_cancel_buttons_and_stays_within_damage() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.update(items(5), None, false);
        motion.set_input(true);

        let input = InputState {
            title: "Adapter Name".into(),
            placeholder: String::new(),
            text: "testhost".into(),
            error: Some("Enter a valid adapter name".into()),
            password: false,
            reveal_password: false,
            cursor: 8,
            selection: Some((0, 4)),
            selected_button: Some(0),
            pressed_button: None,
            shortcuts: true,
            accent: palette.accent_action,
            color: None,
        };

        for step in [0.0, 0.04, 0.08, 3.0] {
            if step > 0.0 {
                motion.advance(step);
            }
            let bounds = Bounds::new((800.0, 600.0), (400.0, 300.0), false, &motion);
            let damage = bounds.damage_rect();
            let mut surface = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
            let cr = Context::new(&surface).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 5,
                pressed: None,
                title: "Bluetooth Settings",
                query: "",
                suggestion: "",
                status: "Adapter: testhost",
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
            let region = draw_input(&cr, bounds, &view, &input).unwrap();
            assert!(!region.is_empty());
            drop(cr);

            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            for py in 0..600 {
                let row = py as usize * stride;
                for px in 0..800 {
                    if data[row + px as usize * 4 + 3] != 0 {
                        assert!(
                            px >= damage.x()
                                && py >= damage.y()
                                && px < damage.x() + damage.width()
                                && py < damage.y() + damage.height(),
                            "input morph t={:.2} pixel ({px},{py}) escaped damage",
                            bounds.t
                        );
                    }
                }
            }
        }

        let settled = Bounds::new((800.0, 600.0), (400.0, 300.0), false, &motion);
        assert_eq!(settled.hole, 0.0);
        let [done, cancel] = settled.input_button_rects();
        let done_center = (
            settled.cx + (done.0 + done.2 * 0.5) * settled.scale,
            settled.cy + (done.1 + done.3 * 0.5) * settled.scale,
        );
        let cancel_center = (
            settled.cx + (cancel.0 + cancel.2 * 0.5) * settled.scale,
            settled.cy + (cancel.1 + cancel.3 * 0.5) * settled.scale,
        );
        assert_eq!(settled.hit_input_button(done_center), Some(0));
        assert_eq!(settled.hit_input_button(cancel_center), Some(1));
        assert_eq!(settled.hit_input_button((settled.cx, settled.cy)), None);
    }

    #[test]
    fn list_box_morphs_from_ring_hits_plain_text_rows_and_drags_scrollbar() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.update(items(4), None, false);
        motion.set_list(true, 6);
        let mut list_items = items(6);
        list_items[0].active = true;
        motion.update(list_items, Some(1), true);

        let list = ListState {
            first: 0,
            total: 10,
            selected: Some(1),
            dragging_thumb: false,
        };

        for step in [0.0, 0.04, 0.08, 3.0] {
            if step > 0.0 {
                motion.advance(step);
            }
            let bounds = Bounds::new((800.0, 600.0), (400.0, 300.0), false, &motion);
            let damage = bounds.damage_rect();
            let mut surface = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
            let cr = Context::new(&surface).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 6,
                pressed: None,
                title: "Choose Profile",
                query: "",
                suggestion: "",
                status: "Click to choose · Esc to go back",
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
            let region = draw_list(&cr, bounds, &view, &list).unwrap();
            assert!(!region.is_empty());
            drop(cr);

            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            for py in 0..600 {
                let row = py as usize * stride;
                for px in 0..800 {
                    if data[row + px as usize * 4 + 3] != 0 {
                        assert!(
                            px >= damage.x()
                                && py >= damage.y()
                                && px < damage.x() + damage.width()
                                && py < damage.y() + damage.height(),
                            "list morph t={:.2} pixel ({px},{py}) escaped damage",
                            bounds.t
                        );
                    }
                }
            }
        }

        let settled = Bounds::new((800.0, 600.0), (400.0, 300.0), false, &motion);
        assert_eq!(settled.hole, 0.0);
        for i in 0..6 {
            let y = settled.grid_top() + (i as f64 + 0.5) * LIST_ROW_H;
            let pos = (settled.cx, settled.cy + y * settled.scale);
            assert_eq!(settled.hit_list(pos, 10, &motion), Some(i));
        }

        let (thumb_top, thumb_h) = settled.list_thumb(0, 10).unwrap();
        let track_x = settled.cx + (settled.width / 2.0 - 7.0) * settled.scale;
        let grab = settled
            .grab_list_thumb((track_x, settled.cy + (thumb_top + 4.0) * settled.scale), 0, 10)
            .unwrap();
        let end_y = settled.grid_top() + settled.list_body_height() - 4.0 - thumb_h + grab;
        assert_eq!(
            settled.dragged_list_first((track_x, settled.cy + end_y * settled.scale), grab, 10),
            10 - LIST_ROWS
        );
    }

    #[test]
    fn grid_close_and_midflight_reversal_preserve_all_tile_positions_within_damage() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.update(items(5), None, false);
        motion.set_box(true);
        motion.update(items(12), None, false);
        assert_eq!(motion.box_mix(), 1.0);

        // Start closing from 12 grid items to 5 ring items.
        motion.set_box(false);
        motion.update(items(5), None, true);
        motion.advance(0.05);
        let mid_bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), false, &motion);
        assert!((0.1..0.9).contains(&mid_bounds.box_t));

        let mut pos_before = [(0.0_f64, 0.0_f64); 12];
        for s in motion.sectors() {
            let t = mid_bounds.tile(&s);
            pos_before[s.slot.grid_index()] = (t.x, t.y);
        }

        // Reversing mid-flight back to 12 grid items must not jump any tile.
        motion.set_box(true);
        motion.update(items(12), None, true);
        let rev_bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), false, &motion);
        for s in motion.sectors() {
            let t = rev_bounds.tile(&s);
            let (bx, by) = pos_before[s.slot.grid_index()];
            assert!(
                (t.x - bx).abs() < 1e-6 && (t.y - by).abs() < 1e-6,
                "tile {} jumped on mid-flight reversal: ({bx},{by}) -> ({},{})",
                s.slot.grid_index(),
                t.x,
                t.y
            );
        }

        // Settle back in grid, then verify closing morph stays inside damage_rect on every frame.
        motion.advance(3.0);
        motion.set_box(false);
        motion.update(items(5), None, true);
        let grid = GridState {
            first: 0,
            total: 12,
            selected: None,
            shortcuts: true,
            dragging_thumb: false,
        };
        for step in [0.0, 0.03, 0.06, 0.12, 0.25] {
            if step > 0.0 {
                motion.advance(step);
            }
            let bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), false, &motion);
            let damage = bounds.damage_rect();
            let mut surface = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
            let cr = Context::new(&surface).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 5,
                pressed: None,
                title: "",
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
            draw(&cr, bounds, &view, &grid).unwrap();
            drop(cr);

            let stride = surface.stride() as usize;
            let data = surface.data().unwrap();
            for py in 0..900 {
                let row = py as usize * stride;
                for px in 0..900 {
                    if data[row + px as usize * 4 + 3] != 0 {
                        assert!(
                            px >= damage.x()
                                && py >= damage.y()
                                && px < damage.x() + damage.width()
                                && py < damage.y() + damage.height(),
                            "closing morph t={:.2} pixel ({px},{py}) escaped damage",
                            bounds.t
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rgb_color_picker_renders_hits_sliders_and_stays_within_damage() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.set_input(true);
        motion.advance(10.0);

        let bounds = Bounds::new_with_input_height(
            (800.0, 600.0),
            (400.0, 300.0),
            false,
            &motion,
            COLOR_INPUT_H,
        );
        let input = InputState {
            title: "Ring Top".into(),
            placeholder: String::new(),
            text: "#422614".into(),
            error: None,
            password: false,
            reveal_password: false,
            cursor: 7,
            selection: None,
            selected_button: None,
            pressed_button: None,
            shortcuts: true,
            accent: palette.accent_action,
            color: Some(ColorPickerState::from_rgb(0x42, 0x26, 0x14)),
        };
        let image = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
        let cr = Context::new(&image).unwrap();
        let view = View {
            motion: &motion,
            palette: &palette,
            count: 0,
            pressed: None,
            title: "Ring Top",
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
        let region = draw_input(&cr, bounds, &view, &input).unwrap();
        assert!(!region.is_empty());

        let (sx, sy, sw, sh) = bounds.color_sv_rect();
        let sv_center = (
            bounds.cx + (sx + sw * 0.5) * bounds.scale,
            bounds.cy + (sy + sh * 0.5) * bounds.scale,
        );
        let (s, v) = bounds.hit_color_sv(sv_center).unwrap();
        assert!((s - 0.5).abs() < 0.02);
        assert!((v - 0.5).abs() < 0.02);

        let (hx, hy, hw, hh) = bounds.color_hue_rect();
        let hue_mid = (
            bounds.cx + (hx + hw * 0.5) * bounds.scale,
            bounds.cy + (hy + hh * 0.5) * bounds.scale,
        );
        let h = bounds.hit_color_hue(hue_mid).unwrap();
        assert!((h - 180.0).abs() < 2.0);

        // RGB -> HSV -> RGB round-trip
        for (r, g, b) in [(255, 0, 0), (0, 255, 128), (0x42, 0x26, 0x14), (255, 255, 255), (0, 0, 0)] {
            let cp = ColorPickerState::from_rgb(r, g, b);
            assert_eq!(cp.to_rgb(), (r, g, b));
        }
    }

    #[test]
    fn tile_strictly_inside_guards_hover_zoom_wrapped_labels_and_row_dividers() {
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.advance(0.06);
        let b = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);
        assert!(b.hole > 1.0, "expected active center hole mid-morph");

        // A tile whose unpadded rect misses the hole by 1px must STILL be clipped
        // once hover zoom (1.04×) and padding are accounted for.
        let near_hole = Tile {
            x: b.hole + 40.0 + 1.0,
            y: 0.0,
            width: 80.0,
            height: 60.0,
            emerge_alpha: 1.0,
            emerge_scale: 1.0,
        };
        assert!(
            !b.tile_strictly_inside(&near_hole, false),
            "tile whose hover-zoomed / padded footprint touches center hole must be clipped"
        );

        // A tile placed flush near a rounded corner must be rejected for both
        // card and non-card modes (regression for unsafe shrinking inset).
        let near_corner = Tile {
            x: b.width * 0.5 - 32.0,
            y: b.height * 0.5 - 32.0,
            width: 60.0,
            height: 60.0,
            emerge_alpha: 1.0,
            emerge_scale: 1.0,
        };
        assert!(!b.tile_strictly_inside(&near_corner, false));
        assert!(!b.tile_strictly_inside(&near_corner, true));

        // A small tile well inside a settled panel with no hole needs no clip.
        motion.advance(3.0);
        let settled = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);
        let safe = Tile {
            x: 0.0,
            y: 0.0,
            width: 80.0,
            height: 60.0,
            emerge_alpha: 1.0,
            emerge_scale: 1.0,
        };
        assert!(settled.tile_strictly_inside(&safe, true));
    }

    #[test]
    fn settled_box_shell_and_color_picker_caches_invalidate_across_radius_hue_and_scales() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.advance(10.0);
        let base_bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);

        // Verify SettledBoxKey distinguishes corner radius changes even when
        // width, height, header, footer, material, and palette match.
        let sample_corner = |radius: f64| {
            let mut b = base_bounds;
            b.radius = radius;
            let mut surf = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
            {
                let cr = Context::new(&surf).unwrap();
                cr.translate(b.cx, b.cy);
                draw_settled_box_shell_cached(&cr, b, Material::solid(), false, &palette).unwrap();
            }
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            // Point inside the square corner of a sharp radius (10) but outside a huge radius (140).
            let px = (b.cx - b.width * 0.5 + 18.0) as usize;
            let py = (b.cy - b.height * 0.5 + 18.0) as usize;
            data[py * stride + px * 4 + 3]
        };
        let sharp_alpha = sample_corner(10.0);
        let rounded_alpha = sample_corner(140.0);
        assert!(
            sharp_alpha > 150 && rounded_alpha < 40,
            "SettledBoxKey must invalidate on radius change: sharp={sharp_alpha} rounded={rounded_alpha}"
        );

        // Verify ColorPicker SV/Hue caches invalidate on hue & scale (1.0, 1.5, 2.0).
        let sample_sv_corner = |hue: f64, scale: f64| {
            let mut surf = ImageSurface::create(
                Format::ARgb32,
                (300.0 * scale).ceil() as i32,
                (200.0 * scale).ceil() as i32,
            )
            .unwrap();
            surf.set_device_scale(scale, scale);
            {
                let cr = Context::new(&surf).unwrap();
                draw_color_sv_cached(&cr, hue, 10.0, 10.0, 240.0, 140.0, 1.0).unwrap();
                draw_color_hue_cached(&cr, 10.0, 160.0, 240.0, 14.0, palette.rim_top, 1.0)
                    .unwrap();
            }
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            // Near top-right (high saturation, high value): strongly tracks hue.
            let px = (230.0 * scale) as usize;
            let py = (25.0 * scale) as usize;
            let at = py * stride + px * 4;
            // ARGB32 on little-endian: [B, G, R, A]
            [data[at + 2], data[at + 1], data[at], data[at + 3]]
        };
        for scale in [1.0, 1.5, 2.0] {
            let red = sample_sv_corner(0.0, scale);
            let blue = sample_sv_corner(240.0, scale);
            assert!(
                red[0] > 180 && red[2] < 80,
                "scale={scale} red SV sample unexpected: {red:?}"
            );
            assert!(
                blue[2] > 180 && blue[0] < 80,
                "scale={scale} blue SV sample unexpected: {blue:?}"
            );
        }
    }

    #[test]
    fn explorer_modes_stay_within_damage_rect_at_fractional_hidpi_scale() {
        let palette = Palette::default();
        let scale = 1.5_f64;
        let w = 900.0;
        let h = 900.0;

        let check_pixels_in_damage = |surf: &mut ImageSurface, dmg: RectangleInt, label: &str| {
            let pw = surf.width();
            let ph = surf.height();
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let mut painted = 0usize;
            for dy in 0..ph {
                let row = dy as usize * stride;
                for dx in 0..pw {
                    if data[row + dx as usize * 4 + 3] != 0 {
                        painted += 1;
                        let lx = (f64::from(dx) / scale).floor() as i32;
                        let ly = (f64::from(dy) / scale).floor() as i32;
                        assert!(
                            lx >= dmg.x()
                                && ly >= dmg.y()
                                && lx < dmg.x() + dmg.width()
                                && ly < dmg.y() + dmg.height(),
                            "{label}: device pixel ({dx},{dy}) logical ({lx},{ly}) escaped damage {dmg:?}"
                        );
                    }
                }
            }
            assert!(painted > 100, "{label}: expected painted pixels");
        };

        // Box morph mid at 1.5x
        let mut motion = Motion::default();
        motion.update(items(5), Some(0), false);
        motion.set_box(true);
        motion.update(items(12), Some(0), true);
        motion.advance(0.06);
        let bounds = Bounds::new((w, h), (450.0, 450.0), true, &motion);
        let grid = GridState {
            first: 0,
            total: 24,
            selected: Some(0),
            shortcuts: true,
            dragging_thumb: false,
        };
        let mut surf = ImageSurface::create(
            Format::ARgb32,
            (w * scale) as i32,
            (h * scale) as i32,
        )
        .unwrap();
        surf.set_device_scale(scale, scale);
        {
            let cr = Context::new(&surf).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 12,
                pressed: None,
                title: "Applications",
                query: "app",
                suggestion: "s",
                status: "24 apps",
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
            draw(&cr, bounds, &view, &grid).unwrap();
        }
        check_pixels_in_damage(&mut surf, bounds.damage_rect(), "box 1.5x mid");

        // ColorPicker input at 1.5x
        let mut imotion = Motion::default();
        imotion.set_input(true);
        imotion.advance(0.08);
        let ibounds = Bounds::new_with_input_height(
            (w, h),
            (450.0, 450.0),
            false,
            &imotion,
            COLOR_INPUT_H,
        );
        let input = InputState {
            title: "Ring Top".into(),
            placeholder: String::new(),
            text: "#422614".into(),
            error: None,
            password: false,
            reveal_password: false,
            cursor: 7,
            selection: None,
            selected_button: Some(0),
            pressed_button: None,
            shortcuts: true,
            accent: palette.accent_action,
            color: Some(ColorPickerState::from_rgb(0x42, 0x26, 0x14)),
        };
        let mut isurf = ImageSurface::create(
            Format::ARgb32,
            (w * scale) as i32,
            (h * scale) as i32,
        )
        .unwrap();
        isurf.set_device_scale(scale, scale);
        {
            let cr = Context::new(&isurf).unwrap();
            let view = View {
                motion: &imotion,
                palette: &palette,
                count: 0,
                pressed: None,
                title: "Ring Top",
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
            draw_input(&cr, ibounds, &view, &input).unwrap();
        }
        check_pixels_in_damage(&mut isurf, ibounds.damage_rect(), "color picker 1.5x mid");
    }

    #[test]
    fn slider_modal_renders_hits_track_and_springs_cleanly() {
        let palette = Palette::default();
        let mut s = SliderState::new(SliderField::Translucency, 60, true, palette.accent_custom);
        assert!(s.step_by(10, false));
        assert_eq!(s.value, 70);
        assert!(s.is_animating());
        for _ in 0..60 {
            s.step(1.0 / 60.0, false);
        }
        assert!((s.visual_value - 70.0).abs() < 0.05);

        let mut motion = Motion::default();
        motion.update(items(5), None, false);
        motion.set_input(true);
        motion.advance(5.0);
        let bounds = Bounds::new_with_input_height(
            (800.0, 600.0),
            (400.0, 300.0),
            false,
            &motion,
            SLIDER_INPUT_H,
        );
        let surface = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
        let cr = Context::new(&surface).unwrap();
        let view = View {
            motion: &motion,
            palette: &palette,
            count: 0,
            pressed: None,
            title: "Appearance",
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
            favorites: Default::default(),
        };
        let mask = draw_slider(&cr, bounds, &view, &s).unwrap();
        assert!(!mask.is_empty());
        let (tx, ty, tw, th) = bounds.slider_track_rect();
        assert!(bounds.hit_slider_track((400.0 + tx + tw * 0.5, 300.0 + ty + th * 0.5)));

        // Verify 0..=8 discrete range slider clamps, drags, and renders cleanly
        let mut recent = SliderState::new(SliderField::FilesRecent, 4, true, palette.accent_files);
        assert!(recent.step_by(10, true));
        assert_eq!(recent.value, 8);
        assert_eq!(recent.visual_value, 8.0);
        let (mid_val, mid_exact, _) = bounds.slider_drag_value(
            (400.0 + tx + tw * 0.5, 300.0 + ty + th * 0.5),
            SliderField::FilesRecent,
            0.0,
        );
        assert_eq!(mid_val, 4);
        assert!((mid_exact - 4.0).abs() < 0.05);
        let recent_mask = draw_slider(&cr, bounds, &view, &recent).unwrap();
        assert!(!recent_mask.is_empty());
    }

    #[test]
    fn staged_grid_tiles_and_header_pill_render_within_damage_rect() {
        let palette = Palette::default();
        let mut grid_items = items(12);
        grid_items[0].mark = Some(FileMark::Copy);
        grid_items[1].mark = Some(FileMark::Cut);
        grid_items[2].mark = Some(FileMark::Delete);
        grid_items[3].mark = Some(FileMark::Selected);

        let mut motion = Motion::default();
        motion.set_box(true);
        motion.set_staging(true, true);
        motion.update(grid_items, Some(0), true);
        for _ in 0..45 {
            motion.advance(1.0 / 60.0);
        }
        let bounds = Bounds::new((900.0, 900.0), (450.0, 450.0), true, &motion);
        let dmg = bounds.damage_rect();
        let grid = GridState {
            first: 0,
            total: 24,
            selected: Some(0),
            shortcuts: true,
            dragging_thumb: false,
        };
        let mut surf = ImageSurface::create(Format::ARgb32, 900, 900).unwrap();
        {
            let cr = Context::new(&surf).unwrap();
            let view = View {
                motion: &motion,
                palette: &palette,
                count: 12,
                pressed: None,
                title: "Files",
                query: "~/Downloads/",
                suggestion: "",
                status: "Ready to move 3 items · Ctrl+V paste · Ctrl+Q clear",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 70,
                blur: true,
                blur_available: true,
                loading_accent: Some(palette.accent_files),
                focus_item_accent: false,
                staging_badge: Some(StagingBadge {
                    mark: FileMark::Cut,
                    label: "Move 3",
                }),
                progress: None,
                drives: &[],
                favorites: Default::default(),
            };
            let mask = draw(&cr, bounds, &view, &grid).unwrap();
            assert!(!mask.is_empty());
        }
        let stride = surf.stride() as usize;
        let data = surf.data().unwrap();
        let mut painted = 0usize;
        for py in 0..900 {
            let row = py as usize * stride;
            for px in 0..900 {
                if data[row + px as usize * 4 + 3] != 0 {
                    painted += 1;
                    assert!(
                        px >= dmg.x()
                            && py >= dmg.y()
                            && px < dmg.x() + dmg.width()
                            && py < dmg.y() + dmg.height(),
                        "staged grid pixel ({px},{py}) escaped damage {dmg:?}"
                    );
                }
            }
        }
        assert!(painted > 1000);
    }

    #[test]
    fn windowed_bounds_fills_window_reflows_grid_and_renders_inline_loading_and_drag_icon() {
        let palette = Palette::default();
        assert_eq!(windowed_grid_dimensions((WINDOW_DEFAULT_W, WINDOW_DEFAULT_H), 1.0), (4, 3));
        assert_eq!(windowed_grid_dimensions((760.0, 580.0), 1.0), (5, 4));
        assert_eq!(windowed_grid_dimensions((360.0, 340.0), 1.0), (2, 2));

        let mut motion = Motion::default();
        motion.set_windowed(true, false);
        motion.set_box(true);
        let items: Vec<Item> = (0..15)
            .map(|i| Item {
                label: format!("Folder {i}"),
                icon: Icon::Folder,
                pixbuf: None,
                monochrome_icon: false,
                accent: None,
                active: false,
                mark: None,
            })
            .collect();
        motion.update(items, Some(0), false);

        let b = Bounds::new_windowed((760.0, 580.0), false, &motion, 1.0);
        assert!(b.windowed);
        assert_eq!(b.grid_cols, 5);
        assert_eq!(b.grid_rows, 4);
        assert_eq!(b.radius, 0.0);
        assert_eq!(b.width, 760.0);
        assert_eq!(b.height, 580.0);
        let blur = b.blur_region().unwrap();
        assert_eq!(blur.num_rectangles(), 1);
        assert_eq!(blur.rectangle(0), RectangleInt::new(0, 0, 760, 580));

        // Tile 0 hits in top-left cell; header clicks do not hit tiles.
        let (cw, ch) = b.grid_cell_size();
        let tile0_pos = (
            b.cx + (LEFT + cw * 0.5 - b.width * 0.5),
            b.cy + (b.grid_top() + ch * 0.5),
        );
        assert_eq!(b.hit(tile0_pos, &motion), Some(0));
        assert_eq!(b.hit((b.cx, 12.0), &motion), None);

        // Smoke render normal windowed grid and windowed inline 3D loading.
        let surf = ImageSurface::create(Format::ARgb32, 760, 580).unwrap();
        let cr = Context::new(&surf).unwrap();
        let grid = GridState {
            first: 0,
            total: 15,
            selected: Some(0),
            shortcuts: true,
            dragging_thumb: false,
        };
        fn make_view<'a>(motion: &'a Motion, palette: &'a Palette) -> View<'a> {
            View {
                motion,
                palette,
                count: 15,
                pressed: None,
                title: "Files",
                query: "",
                suggestion: "",
                status: "/home/user",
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
                drives: &[],
                favorites: Default::default(),
            }
        }
        assert!(!draw(&cr, b, &make_view(&motion, &palette), &grid).unwrap().is_empty());

        motion.set_loading(true, true);
        motion.advance(1.0 / 60.0);
        assert!(!draw(&cr, b, &make_view(&motion, &palette), &grid).unwrap().is_empty());

        // Drag icon surface renders cleanly for single and multi-file drags.
        let single = render_file_drag_icon(&palette, Icon::File, "report.pdf", 1, false, 1)
            .expect("single drag icon");
        assert!(single.width() > 80 && single.height() > 40);
        let multi = render_file_drag_icon(&palette, Icon::Folder, "Photos", 4, false, 2)
            .expect("multi drag icon");
        assert!(multi.width() > single.width());
    }

    #[test]
    fn progress_bubble_stays_above_a_panel_while_its_glass_moves() {
        let palette = Palette::default();
        let mut motion = Motion::default();
        motion.update(items(4), None, false);
        let size = (900.0, 700.0);
        let geom = Geometry::new_scaled_with_bubble(size.0, size.1, 450.0, 350.0, 1.0, true);
        motion.guide_glass(ring_target(&geom, &motion), true);
        motion.set_list(true, 4);
        let resting = Bounds::at_rest(size, (450.0, 350.0), false, &motion, INPUT_H, 1.0, true);
        assert!(motion.guide_glass(resting.glass_target(), true));
        for _ in 0..30 {
            motion.advance(1.0 / 144.0);
        }
        assert!(motion.glass_pose().is_some());
        let bubble = Cell::new(None);
        let view = View {
            motion: &motion,
            palette: &palette,
            count: 4,
            pressed: None,
            title: "Choose",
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
            progress: Some(ProgressBar {
                title: "Copying",
                fraction: Some(0.5),
                phase: 0.0,
                label: "",
                percent: "50%",
                accent: palette.accent_files,
                full_view: false,
                bubble_rect: Some(&bubble),
            }),
            drives: &[],
            favorites: Default::default(),
        };
        let bounds =
            Bounds::new_scaled_with_options(size, (450.0, 350.0), false, &motion, INPUT_H, 1.0, true);
        let list = ListState { first: 0, total: 4, selected: None, dragging_thumb: false };
        let panel = |cr: &Context, b: Bounds| draw_list(cr, b, &view, &list);
        let mut surface = ImageSurface::create(Format::ARgb32, 900, 700).unwrap();
        {
            let cr = Context::new(&surface).unwrap();
            draw_picker(&cr, &geom, &view, 900, None, Some(bounds), &panel).unwrap();
        }
        let (x, y, w, h) = bounds.bubble_rect().expect("the list floats its bubble");
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let middle = (y + h * 0.5) as usize * stride + (x + w * 0.5) as usize * 4 + 3;
        assert!(data[middle] > 60, "the bubble vanished: {}", data[middle]);
        assert!(bubble.get().is_some());
    }

    #[test]
    fn progress_bubble_layout_and_rendering_in_grid_windowed_list_input_and_circle() {
        let palette = Palette::default();
        fn make_pb<'a>(
            motion: &Motion,
            accent: Rgb,
            slot: &'a Cell<Option<(f64, f64, f64, f64)>>,
        ) -> ProgressBar<'a> {
            ProgressBar {
                title: "Copying 5 items",
                fraction: Some(motion.progress_visual()),
                phase: motion.progress_phase(),
                label: "640 MB / 1.2 GB",
                percent: "53%",
                accent,
                full_view: false,
                bubble_rect: Some(slot),
            }
        }

        // 1. Non-windowed Grid across ui_scale 0.6, 1.0, 2.0: inline under header, above tiles.
        let mut grid_motion = Motion::default();
        grid_motion.set_box(true);
        grid_motion.update(items(12), Some(0), false);
        grid_motion.set_progress(true, Some(0.53), true);
        grid_motion.advance(0.05);
        for (ui_scale, size) in [
            (0.6, (1280.0, 800.0)),
            (1.0, (1280.0, 800.0)),
            (2.0, (1920.0, 1280.0)),
        ] {
            let b = Bounds::new_scaled_with_options(
                size,
                (size.0 * 0.5, size.1 * 0.5),
                false,
                &grid_motion,
                INPUT_H,
                ui_scale,
                true,
            );
            assert!(b.has_inline_bubble);
            assert!(!b.has_floating_bubble);
            let expected = b.bubble_rect().expect("grid bubble rect");
            let grid_top_abs = b.cy + b.grid_top() * b.scale;
            let header_text_abs = b.cy + (-b.height * 0.5 + 23.0) * b.scale;
            assert!(
                expected.1 > header_text_abs && expected.1 + expected.3 < grid_top_abs,
                "grid scale={ui_scale}: bubble {expected:?} must sit between header {header_text_abs} and grid_top {grid_top_abs}"
            );

            let slot = Cell::new(None);
            let mut surf =
                ImageSurface::create(Format::ARgb32, size.0 as i32, size.1 as i32).unwrap();
            {
                let cr = Context::new(&surf).unwrap();
                let view = View {
                    motion: &grid_motion,
                    palette: &palette,
                    count: 12,
                    pressed: None,
                    title: "Files",
                    query: "",
                    suggestion: "",
                    status: "",
                    page: None,
                    high_contrast: false,
                    solid: false,
                    translucency: 70,
                    blur: true,
                    blur_available: true,
                    loading_accent: Some(palette.accent_files),
                    focus_item_accent: false,
                    staging_badge: None,
                    progress: Some(make_pb(&grid_motion, palette.accent_wifi, &slot)),
                    drives: &[],
                    favorites: Default::default(),
                };
                let grid = GridState {
                    first: 0,
                    total: 12,
                    selected: Some(0),
                    shortcuts: true,
                    dragging_thumb: false,
                };
                draw(&cr, b, &view, &grid).unwrap();
            }
            let drawn = slot.get().expect("grid draw must populate bubble_rect");
            assert!((drawn.0 - expected.0).abs() < 1e-6);
            assert!((drawn.1 - expected.1).abs() < 1e-6);
            assert!((drawn.2 - expected.2).abs() < 1e-6);
            assert!((drawn.3 - expected.3).abs() < 1e-6);

            let dmg = b.damage_rect();
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            for py in 0..size.1 as i32 {
                let row = py as usize * stride;
                for px in 0..size.0 as i32 {
                    if data[row + px as usize * 4 + 3] != 0 {
                        assert!(
                            px >= dmg.x()
                                && py >= dmg.y()
                                && px < dmg.x() + dmg.width()
                                && py < dmg.y() + dmg.height(),
                            "grid scale={ui_scale}: pixel ({px},{py}) escaped {dmg:?}"
                        );
                    }
                }
            }
        }

        // 2. Windowed Grid (plain & with query): bubble directly under header, no overlap.
        let mut win_motion = Motion::default();
        win_motion.set_windowed(true, false);
        win_motion.set_box(true);
        win_motion.update(items(12), Some(0), false);
        win_motion.set_progress(true, Some(0.53), true);
        win_motion.advance(0.05);
        for has_query in [false, true] {
            win_motion.set_query_bar(has_query, false);
            let b = Bounds::new_windowed_with_bubble(
                (760.0, 580.0),
                has_query,
                &win_motion,
                1.0,
                true,
            );
            assert!(b.has_inline_bubble);
            let expected = b.bubble_rect().expect("windowed bubble rect");
            let grid_top_abs = b.cy + b.grid_top() * b.scale;
            assert!(
                expected.0 >= 0.0
                    && expected.0 + expected.2 <= 760.0
                    && expected.1 > 23.0
                    && expected.1 + expected.3 < grid_top_abs,
                "windowed has_query={has_query}: bubble {expected:?} must sit under header and above grid_top {grid_top_abs}"
            );
            let slot = Cell::new(None);
            let surf = ImageSurface::create(Format::ARgb32, 760, 580).unwrap();
            let cr = Context::new(&surf).unwrap();
            let view = View {
                motion: &win_motion,
                palette: &palette,
                count: 12,
                pressed: None,
                title: "Files",
                query: if has_query { "~/Downloads/" } else { "" },
                suggestion: "",
                status: "",
                page: None,
                high_contrast: false,
                solid: false,
                translucency: 70,
                blur: true,
                blur_available: true,
                loading_accent: Some(palette.accent_files),
                focus_item_accent: false,
                staging_badge: None,
                progress: Some(make_pb(&win_motion, palette.accent_wifi, &slot)),
                drives: &[],
                favorites: Default::default(),
            };
            let grid = GridState {
                first: 0,
                total: 12,
                selected: Some(0),
                shortcuts: true,
                dragging_thumb: false,
            };
            draw(&cr, b, &view, &grid).unwrap();
            let drawn = slot.get().expect("windowed draw must populate bubble_rect");
            assert!((drawn.0 - expected.0).abs() < 1e-6);
            assert!((drawn.1 - expected.1).abs() < 1e-6);
        }

        // 3. Non-windowed List and Input float the bubble cleanly above the panel within damage.
        let mut list_motion = Motion::default();
        list_motion.set_list(true, 4);
        list_motion.update(items(4), Some(0), false);
        list_motion.set_progress(true, Some(0.53), true);
        list_motion.advance(0.05);
        let lb = Bounds::new_scaled_with_options(
            (1000.0, 800.0),
            (500.0, 400.0),
            false,
            &list_motion,
            INPUT_H,
            1.0,
            true,
        );
        assert!(lb.has_floating_bubble);
        let expected_list = lb.bubble_rect().expect("list floating bubble rect");
        assert!(
            expected_list.1 + expected_list.3 < lb.cy - lb.height * 0.5 * lb.scale,
            "list bubble must float strictly above the list panel"
        );
        let slot = Cell::new(None);
        let mut surf = ImageSurface::create(Format::ARgb32, 1000, 800).unwrap();
        let mask = {
            let cr = Context::new(&surf).unwrap();
            let view = View {
                motion: &list_motion,
                palette: &palette,
                count: 4,
                pressed: None,
                title: "Settings",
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
                progress: Some(make_pb(&list_motion, palette.accent_wifi, &slot)),
                drives: &[],
                favorites: Default::default(),
            };
            let list = ListState {
                first: 0,
                total: 4,
                selected: Some(0),
                dragging_thumb: false,
            };
            draw_list(&cr, lb, &view, &list).unwrap()
        };
        let drawn = slot.get().expect("list draw must populate bubble_rect");
        assert!((drawn.0 - expected_list.0).abs() < 1e-6);
        assert!((drawn.1 - expected_list.1).abs() < 1e-6);
        assert!(mask.contains_point(
            (drawn.0 + drawn.2 * 0.5).round() as i32,
            (drawn.1 + drawn.3 * 0.5).round() as i32,
        ));
        let dmg = lb.damage_rect();
        let stride = surf.stride() as usize;
        let data = surf.data().unwrap();
        for py in 0..800 {
            let row = py as usize * stride;
            for px in 0..1000 {
                if data[row + px as usize * 4 + 3] != 0 {
                    assert!(
                        px >= dmg.x()
                            && py >= dmg.y()
                            && px < dmg.x() + dmg.width()
                            && py < dmg.y() + dmg.height(),
                        "list+bubble pixel ({px},{py}) escaped {dmg:?}"
                    );
                }
            }
        }
    }
}
