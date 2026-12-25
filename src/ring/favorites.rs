//! Favorites stay within reach in every folder: pills on both sides of the ring, and a list on
//! the left of the grid.
use super::explorer::{Bounds, SIDEBAR, draw_cached_label};
use super::*;

const PILL_H: f64 = 30.0;
const PILL_GAP: f64 = 9.0;
const PILL_MAX_W: f64 = 150.0;
/// A pill with less room than this shows only its icon.
const PILL_MIN_W: f64 = 62.0;
/// Angle between neighbouring pills in degrees.
const STEP: f64 = 15.0;
/// Pills keep this distance from the edge of the output.
const EDGE: f64 = 6.0;
/// The circle that runs through the round ends of all pills.
const ORBIT: f64 = OUTER + PILL_GAP + PILL_H * 0.5;
/// Room the ring needs on each side so that at least the icons fit.
pub(super) const RING_SIDE: f64 = ORBIT + PILL_H * 0.5 + EDGE;
/// How far the longest pills and their shadows reach from the middle of the ring.
pub(super) const RING_REACH: f64 = ORBIT - PILL_H * 0.5 + PILL_MAX_W + 8.0;

const ROW_TOP: f64 = 44.0;
const ROW_PITCH: f64 = 40.0;
const ROW_GAP: f64 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct FavoriteChip<'a> {
    pub label: &'a str,
    pub icon: Icon,
    /// Its folder is the one on screen.
    pub active: bool,
    pub hovered: bool,
    pub pressed: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Favorites<'a> {
    pub chips: &'a [FavoriteChip<'a>],
    /// Distance from the middle of the ring to the left and right edge of the output.
    pub room: (f64, f64),
}

struct Pill {
    x: f64,
    y: f64,
    w: f64,
    on_right: bool,
}

impl Pill {
    fn shows_label(&self) -> bool {
        self.w > PILL_H
    }
}

/// Clockwise from the top right. The title above the ring and the path, drives and status below
/// it keep their place.
fn pills(favorites: Favorites<'_>) -> Vec<Pill> {
    let n = favorites.chips.len();
    let right = n.div_ceil(2);
    let cap = PILL_H * 0.5;
    favorites
        .chips
        .iter()
        .enumerate()
        .map(|(i, chip)| {
            let on_right = i < right;
            let (row, rows) = if on_right { (i, right) } else { (n - 1 - i, n - right) };
            let angle = ((row as f64 - (rows as f64 - 1.0) * 0.5) * STEP).to_radians();
            let (dx, y) = (ORBIT * angle.cos(), ORBIT * angle.sin());
            let room = if on_right { favorites.room.1 } else { favorites.room.0 };
            let (text_w, _) = measure_text(chip.label, 11.5, true);
            let wanted = (f64::from(text_w) + 43.0).min(PILL_MAX_W);
            let w = wanted.min(room - EDGE - (dx - cap));
            let w = if w < wanted.min(PILL_MIN_W) { PILL_H } else { w };
            let x = if on_right { dx - cap } else { cap - dx - w };
            Pill { x, y: y - cap, w, on_right }
        })
        .collect()
}

impl Geometry {
    pub fn favorite_room(&self) -> (f64, f64) {
        if self.scale <= 0.0 {
            return (0.0, 0.0);
        }
        (self.center_x / self.scale, (self.width - self.center_x) / self.scale)
    }

    pub fn hit_favorite(&self, (x, y): (f64, f64), chips: &[FavoriteChip<'_>]) -> Option<usize> {
        if self.scale <= 0.0 {
            return None;
        }
        let x = (x - self.center_x) / self.scale;
        let y = (y - self.center_y) / self.scale;
        pills(Favorites { chips, room: self.favorite_room() }).iter().position(|pill| {
            (pill.x - 1.0..=pill.x + pill.w + 1.0).contains(&x)
                && (pill.y - 1.0..=pill.y + PILL_H + 1.0).contains(&y)
        })
    }
}

impl Bounds {
    /// Distance between the sidebar's rows. They move closer together in a low window.
    fn favorite_pitch(&self, count: usize) -> f64 {
        ((self.height - ROW_TOP - 10.0) / count.max(1) as f64).min(ROW_PITCH)
    }

    pub fn hit_favorite(&self, position: (f64, f64), count: usize) -> Option<usize> {
        if self.sidebar < SIDEBAR * 0.9 || self.box_t < 0.9 {
            return None;
        }
        let (x, y) = self.local(position);
        let x = x + self.width * 0.5;
        let y = y + self.height * 0.5 - ROW_TOP;
        if !(10.0..=self.sidebar - 10.0).contains(&x) || y < 0.0 {
            return None;
        }
        let index = (y / self.favorite_pitch(count)) as usize;
        (index < count).then_some(index)
    }
}

fn draw_icon(cr: &Context, icon: Icon, x: f64, cy: f64, size: f64) -> Result<(), cairo::Error> {
    cr.save()?;
    cr.translate(x, cy - size * 0.5);
    cr.scale(size / 24.0, size / 24.0);
    glyph(cr, icon)?;
    cr.restore()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_beside_ring(
    cr: &Context,
    cx: f64,
    cy: f64,
    scale: f64,
    view: &View<'_>,
    material: Material,
    blur: Option<&Region>,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let shown = view.motion.layout().favorites;
    let alpha = alpha * shown;
    if alpha <= 0.004 || view.motion.loading_pose().is_some() {
        return Ok(());
    }
    let p = view.palette;
    let strong = view.high_contrast;
    let accent = p.mark_accent(FileMark::Favorite);
    for (chip, pill) in view.favorites.chips.iter().zip(pills(view.favorites)) {
        let Pill { x, y, w, on_right } = pill;
        let (mid_x, mid_y) = (x + w * 0.5, y + PILL_H * 0.5);
        let radius = PILL_H * 0.5;
        let lit = chip.active || chip.hovered || chip.pressed;
        cr.save()?;
        if chip.pressed {
            cr.translate(mid_x, mid_y);
            cr.scale(0.97, 0.97);
            cr.translate(-mid_x, -mid_y);
        }

        // Shadow around the pill, as under the drives.
        cr.save()?;
        cr.set_fill_rule(FillRule::EvenOdd);
        for (pad, shade) in [(1.8, 0.065), (3.6, 0.038), (5.4, 0.018)] {
            cr.new_path();
            rounded_rect(cr, x - pad, y + 1.0 - pad, w + 2.0 * pad, PILL_H + 2.0 * pad, radius + pad);
            rounded_rect(cr, x, y, w, PILL_H, radius);
            color(cr, p.shadow, shade * alpha);
            cr.fill()?;
        }
        cr.restore()?;

        cr.new_path();
        rounded_rect(cr, x, y, w, PILL_H, radius);
        color(cr, p.capsule_fill(), material.ring_opacity(1.02) * alpha);
        cr.fill_preserve()?;
        if lit {
            color(cr, accent, if chip.pressed { 0.30 } else { 0.20 } * alpha);
            cr.fill_preserve()?;
        }
        let (rim, rim_alpha, rim_w) = if lit {
            (accent, if strong { 1.0 } else { 0.88 }, if strong { 1.7 } else { 1.2 })
        } else {
            (accent, if strong { 1.0 } else { 0.52 }, if strong { 1.6 } else { 1.0 })
        };
        color(cr, rim, rim_alpha * alpha);
        cr.set_line_width(rim_w);
        cr.stroke()?;

        // The icon sits at the end next to the ring.
        let icon_x = match (pill.shows_label(), on_right) {
            (false, _) => mid_x - 7.5,
            (true, true) => x + 9.0,
            (true, false) => x + w - 24.0,
        };
        color(cr, accent, 0.96 * alpha);
        draw_icon(cr, chip.icon, icon_x, mid_y, 15.0)?;

        if pill.shows_label() {
            let width_px = (w - 42.0).ceil() as i32;
            let (natural, _) = measure_text(chip.label, 11.5, true);
            let (key_w, ellipsize) = if natural <= width_px {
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
                ellipsize,
                Alignment::Left,
                if lit { p.text_primary } else { p.text_capsule },
                Some((p.text_shadow, 0.78)),
            )? {
                let text_x = x + if on_right { 29.0 } else { 14.0 };
                let text_y = mid_y - f64::from(cached.logical_h) * 0.5;
                let (ox, oy) = (cached.origin_x, cached.origin_y);
                paint_surface(cr, &cached.surface, text_x + ox, text_y + oy, alpha)?;
            }
        }
        cr.restore()?;

        // A pill that fades gives up its blur first, so no blurred shape stays behind.
        if material.uses_compositor_blur()
            && shown > 0.5
            && let Some(blur) = blur
        {
            blur.union(&capsule_region(
                cx + mid_x * scale,
                cy + mid_y * scale,
                w * scale,
                PILL_H * scale,
            ))?;
        }
    }
    Ok(())
}

pub(super) fn draw_sidebar(
    cr: &Context,
    b: Bounds,
    view: &View<'_>,
    alpha: f64,
) -> Result<(), cairo::Error> {
    let alpha = alpha * (b.sidebar / SIDEBAR).clamp(0.0, 1.0);
    if alpha <= 0.004 {
        return Ok(());
    }
    let p = view.palette;
    let strong = view.high_contrast;
    let (left, top) = (-b.width * 0.5, -b.height * 0.5);
    cr.save()?;
    cr.rectangle(left, top, b.sidebar + 1.0, b.height);
    cr.clip();

    color(cr, p.divider, if strong { 0.45 } else { 0.14 } * alpha);
    cr.set_line_width(1.0);
    cr.move_to(left + b.sidebar + 0.5, top + 14.0);
    cr.line_to(left + b.sidebar + 0.5, -top - 14.0);
    cr.stroke()?;
    draw_cached_label(
        cr,
        "Favorites",
        11.5,
        true,
        left + 27.5,
        top + 23.0,
        SIDEBAR - 40.0,
        EllipsizeMode::End,
        p.text_suggestion,
        0.90 * alpha,
    )?;

    let pitch = b.favorite_pitch(view.favorites.chips.len());
    let (x, w, h) = (left + 10.0, SIDEBAR - 20.0, pitch - ROW_GAP);
    let accent = p.mark_accent(FileMark::Favorite);
    for (i, chip) in view.favorites.chips.iter().enumerate() {
        let cy = top + ROW_TOP + pitch * (i as f64 + 0.5);
        if chip.active || chip.hovered || chip.pressed {
            let fill = match (chip.pressed, chip.active) {
                (true, _) => 0.27,
                (_, true) => 0.19,
                _ => 0.11,
            };
            rounded_rect(cr, x + 0.5, cy - h * 0.5 + 0.5, w - 1.0, h - 1.0, 10.0);
            color(cr, accent, fill * alpha);
            cr.fill_preserve()?;
            cr.set_line_width(if strong { 1.5 } else { 1.0 });
            color(cr, accent, if strong { 1.0 } else { 0.52 } * alpha);
            cr.stroke()?;
        }
        if chip.active {
            rounded_rect(cr, x + 6.0, cy - 8.0, 3.0, 16.0, 1.5);
            color(cr, accent, 0.97 * alpha);
            cr.fill()?;
        }
        color(cr, accent, 0.96 * alpha);
        draw_icon(cr, chip.icon, x + 16.0, cy, 16.0)?;
        draw_cached_label(
            cr,
            chip.label,
            12.5,
            chip.active,
            x + 40.0,
            cy,
            w - 48.0,
            EllipsizeMode::End,
            p.text_primary,
            alpha,
        )?;
    }
    cr.restore()
}

#[cfg(test)]
mod tests {
    use super::super::explorer::{GridState, INPUT_H, WINDOW_DEFAULT_W, windowed_grid_dimensions_with_bubble};
    use super::*;
    use gtk::cairo::{Format, ImageSurface};

    const LABELS: [&str; 8] = [
        "Documents", "Downloads", "Pictures", "Projects",
        "A folder with a very long name", "Thesis", "Music", "V",
    ];
    const ROOM: Room = Room { bubble: false, favorites: true };

    fn chips(count: usize) -> Vec<FavoriteChip<'static>> {
        LABELS[..count]
            .iter()
            .enumerate()
            .map(|(i, label)| FavoriteChip {
                label,
                icon: Icon::Folder,
                active: i == 1,
                hovered: false,
                pressed: false,
            })
            .collect()
    }

    fn view<'a>(motion: &'a Motion, palette: &'a Palette, favorites: Favorites<'a>) -> View<'a> {
        View {
            motion,
            palette,
            count: 0,
            pressed: None,
            title: "Files",
            query: "/home/",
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
            favorites,
        }
    }

    fn assert_painted_inside(surface: &mut ImageSurface, damage: RectangleInt, what: &str) {
        let (w, h, stride) = (surface.width(), surface.height(), surface.stride());
        let data = surface.data().unwrap();
        for y in 0..h {
            for x in 0..w {
                let inside = x >= damage.x()
                    && y >= damage.y()
                    && x < damage.x() + damage.width()
                    && y < damage.y() + damage.height();
                assert!(
                    inside || data[(y * stride + x * 4 + 3) as usize] == 0,
                    "{what}: ({x}, {y}) lies outside {damage:?}"
                );
            }
        }
    }

    #[test]
    fn pills_fit_the_output_and_never_overlap_wherever_the_ring_opens() {
        for count in 1..=8 {
            let chips = chips(count);
            for scale in [0.8, 1.0, 1.2] {
                for anchor in [0.0, 300.0, 960.0, 1700.0, 1920.0] {
                    let g = Geometry::new_scaled_with_bubble(1920.0, 1080.0, anchor, 540.0, scale, ROOM);
                    let pills = pills(Favorites { chips: &chips, room: g.favorite_room() });
                    assert_eq!(pills.len(), count);
                    for (i, pill) in pills.iter().enumerate() {
                        assert!(pill.w >= PILL_H);
                        assert!(g.center_x + pill.x * g.scale >= 0.0);
                        assert!(g.center_x + (pill.x + pill.w) * g.scale <= 1920.0);
                        // The end next to the ring stays clear of it.
                        let end = if pill.on_right { pill.x } else { pill.x + pill.w }.abs() + PILL_H * 0.5;
                        let distance = end.hypot(pill.y + PILL_H * 0.5) - PILL_H * 0.5;
                        assert!((distance - OUTER - PILL_GAP).abs() < 1e-6);
                        for other in &pills[..i] {
                            assert!(
                                pill.on_right != other.on_right || (pill.y - other.y).abs() > PILL_H + 10.0
                            );
                        }
                        let middle = (
                            g.center_x + (pill.x + pill.w * 0.5) * g.scale,
                            g.center_y + (pill.y + PILL_H * 0.5) * g.scale,
                        );
                        assert_eq!(g.hit_favorite(middle, &chips), Some(i));
                    }
                    assert_eq!(g.hit_favorite((g.center_x, g.center_y), &chips), None);
                }
            }
        }
    }

    #[test]
    fn pills_shrink_to_icons_at_an_edge_instead_of_moving_the_ring_far() {
        let chips = chips(8);
        let at = |x| Geometry::new_scaled_with_bubble(1920.0, 1080.0, x, 540.0, 1.0, ROOM);
        let edge = at(0.0);
        assert!(edge.center_x <= RING_SIDE.ceil());
        let pills_at = |g: &Geometry| pills(Favorites { chips: &chips, room: g.favorite_room() });
        assert!(pills_at(&edge).iter().all(|pill| pill.on_right || !pill.shows_label()));
        assert!(pills_at(&edge).iter().all(|pill| !pill.on_right || pill.shows_label()));
        assert!(pills_at(&at(960.0)).iter().all(Pill::shows_label));
    }

    #[test]
    fn pills_paint_inside_the_damaged_area_and_blur_only_while_shown() {
        let palette = Palette::default();
        let chips = chips(8);
        for anchor in [0.0, 450.0, 900.0] {
            let g = Geometry::new_scaled_with_bubble(900.0, 620.0, anchor, 310.0, 1.0, ROOM);
            let favorites = Favorites { chips: &chips, room: g.favorite_room() };
            let mut motion = Motion::default();
            let paint = |motion: &Motion| {
                let mut surface = ImageSurface::create(Format::ARgb32, 900, 620).unwrap();
                let cr = Context::new(&surface).unwrap();
                let region = draw(&cr, &g, &view(motion, &palette, favorites));
                drop(cr);
                assert_painted_inside(&mut surface, g.damage_rect(motion), "ring");
                region
            };
            let pill = &pills(favorites)[0];
            let (x, y) = (
                (g.center_x + (pill.x + pill.w * 0.5) * g.scale) as i32,
                (g.center_y + (pill.y + PILL_H * 0.5) * g.scale) as i32,
            );
            assert!(!paint(&motion).contains_point(x, y));
            motion.set_favorites(true, false);
            assert!(paint(&motion).contains_point(x, y));
        }
    }

    #[test]
    fn the_grid_grows_a_sidebar_and_keeps_its_tiles() {
        let palette = Palette::default();
        let chips = chips(8);
        let mut motion = Motion::default();
        motion.set_box(true);
        motion.advance(10.0);
        let at = |motion: &Motion| {
            Bounds::new_scaled_with_options(
                (1000.0, 700.0), (500.0, 350.0), true, motion, INPUT_H, 1.0, ROOM,
            )
        };
        let plain = at(&motion);
        assert_eq!(plain.sidebar, 0.0);
        motion.set_favorites(true, true);
        for _ in 0..90 {
            let b = at(&motion);
            let mut surface = ImageSurface::create(Format::ARgb32, 1000, 700).unwrap();
            let cr = Context::new(&surface).unwrap();
            let grid = GridState {
                first: 0, total: 0, selected: None, shortcuts: false, dragging_thumb: false,
            };
            let favorites = Favorites { chips: &chips, room: (500.0, 500.0) };
            super::super::explorer::draw(&cr, b, &view(&motion, &palette, favorites), &grid).unwrap();
            drop(cr);
            assert_painted_inside(&mut surface, b.damage_rect(), "grid");
            motion.advance(1.0 / 60.0);
        }
        let b = at(&motion);
        assert!((b.width - plain.width - SIDEBAR).abs() < 0.01);
        assert_eq!(b.grid_cell_size(), plain.grid_cell_size());
        let left = b.cx - b.width * 0.5;
        let top = b.cy - b.height * 0.5;
        for i in 0..8 {
            let y = top + ROW_TOP + ROW_PITCH * (i as f64 + 0.5);
            assert_eq!(b.hit_favorite((left + 80.0, y), 8), Some(i));
        }
        assert_eq!(b.hit_favorite((left + 80.0, top + 20.0), 8), None);
        assert_eq!(b.hit_favorite((left + SIDEBAR + 20.0, top + 100.0), 8), None);
        assert_eq!(b.hit_favorite((left + 80.0, top + 100.0), 1), None);
    }

    #[test]
    fn a_floating_window_makes_room_for_favorites_only_when_wide_enough() {
        let columns = |w: f64, favorites| {
            windowed_grid_dimensions_with_bubble((w, 468.0), 1.0, Room { bubble: false, favorites }).0
        };
        assert_eq!(columns(WINDOW_DEFAULT_W + SIDEBAR, true), 4);
        assert_eq!(columns(WINDOW_DEFAULT_W, false), 4);
        assert_eq!(columns(400.0, true), columns(400.0, false));

        let mut motion = Motion::default();
        motion.set_windowed(true, false);
        motion.set_box(true);
        motion.set_favorites(true, false);
        motion.advance(10.0);
        let low = Bounds::new_windowed((800.0, 300.0), false, &motion, 1.0);
        // All eight rows fit a low window.
        assert_eq!(low.hit_favorite((80.0, 285.0), 8), Some(7));
        let narrow = Bounds::new_windowed((400.0, 400.0), false, &motion, 1.0);
        assert_eq!(narrow.sidebar, 0.0);
        assert_eq!(narrow.hit_favorite((80.0, 100.0), 8), None);
    }
}
