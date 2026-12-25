//! The picker's glass in motion: it opens from the pointer or from ReIsland's menu, stretches
//! between the ring and its panels, and gathers itself again when the picker closes.
//!
//! The glass is one pane with four edges. An edge that moves outward leads and the others follow,
//! so it stretches as it travels. The layout inside keeps its own springs and never waits for the
//! glass. Once everything has come to rest there is no pose, and the picker draws its own shell.

use gtk::cairo::RectangleInt;
use reko_lib::lens::{Edges, Lift, SOFT_GLOSS, Shape, SpringTuning};
use reko_lib::motion::{Spring, lerp, smoothstep};

use crate::island_morph::MorphRect;

/// Two edge frequencies and their shared damping: how fast edges lead and follow.
type Pace = (f64, f64, f64);

const FROM_POINTER: Pace = (14.5, 14.5, 0.68);
const FROM_ISLAND: Pace = (17.0, 11.5, 0.78);
const TO_PANEL: Pace = (16.0, 13.0, 0.74);
const TO_RING: Pace = (17.0, 14.0, 0.78);
const TO_POINTER: Pace = (21.0, 21.0, 1.0);
const TO_ISLAND: Pace = (21.0, 14.5, 0.86);

const HOLE_OPENS: SpringTuning = (13.0, 0.66);
const HOLE_SEALS: SpringTuning = (44.0, 1.0);

/// Diameter of the drop that the picker opens from and closes into, in logical units.
const DROP: f64 = 26.0;
/// Width at which a closing drop starts to fade.
const FADE_BELOW: f64 = 70.0;
/// Content appears once the glass has this much room for it.
const CONTENT_ROOM: f64 = 150.0;

/// Shape the picker's current layout rests in, in surface pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassTarget {
    pub rect: MorphRect,
    pub hole: f64,
    /// Whether this is the ring rather than a panel.
    pub ring: bool,
    /// Surface pixels per logical unit.
    pub unit: f64,
}

/// The glass and its content in one frame.
#[derive(Clone, Copy, Debug)]
pub struct GlassPose {
    /// Outline in logical units.
    pub shape: Shape,
    /// Surface pixels per logical unit.
    pub unit: f64,
    pub lift: f64,
    pub gloss: f64,
    pub opacity: f64,
    /// `0.0` is a panel's material, `1.0` the ring's.
    pub ring: f64,
    pub content_alpha: f64,
    pub content_scale: f64,
    pub caption_alpha: f64,
    /// Whether the glass carries its content along, as it does while opening and closing.
    pub carries: bool,
    pub closing: bool,
    /// Whether the outline is close enough to its rest for details to lie on it.
    pub placed: bool,
}

impl GlassPose {
    pub fn center(&self) -> (f64, f64) {
        (self.shape.cx * self.unit, self.shape.cy * self.unit)
    }

    /// Surface pixels the glass and its shadow can touch.
    pub fn damage_rect(&self) -> RectangleInt {
        let (x, y, w, h) = self.shape.bounds();
        let low = |v: f64| (v * self.unit).floor() as i32 - 2;
        let high = |v: f64| (v * self.unit).ceil() as i32 + 2;
        let (x0, y0) = (low(x), low(y));
        RectangleInt::new(x0, y0, (high(x + w) - x0).max(0), (high(y + h) - y0).max(0))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// At rest. The picker draws its own shell.
    #[default]
    Resting,
    Opening,
    /// Between the ring and a panel, or two panels.
    Reshaping,
    Closing,
    Closed,
}

#[derive(Default)]
pub struct GlassMotion {
    phase: Phase,
    pace: Pace,
    unit: f64,
    x: Edges,
    y: Edges,
    /// Corner radius as a share of half the shorter side, so that a circle stays one.
    round: Spring,
    hole: Spring,
    hole_goal: f64,
    ring: Spring,
    lift: Lift,
    gloss: Spring,
    fade: Spring,
    content: Spring,
    caption: Spring,
    /// ReIsland's shell in surface pixels, when the picker opens from it.
    island: Option<MorphRect>,
    /// Whether the edges have a place on the surface yet.
    seated: bool,
    /// The target keeps moving by itself, as the pulsing ring does.
    target_moves: bool,
    hold_hole: bool,
}

/// A target in logical units.
struct Goal {
    x: (f64, f64),
    y: (f64, f64),
    round: f64,
}

impl Goal {
    fn new(rect: MorphRect, unit: f64) -> Self {
        let span = |middle: f64, size: f64| ((middle - size * 0.5) / unit, (middle + size * 0.5) / unit);
        Self {
            x: span(rect.cx, rect.width),
            y: span(rect.cy, rect.height),
            round: (rect.radius / (rect.width.min(rect.height) * 0.5).max(1.0)).clamp(0.0, 1.0),
        }
    }

    fn drop_at(cx: f64, cy: f64, unit: f64) -> Self {
        let size = DROP * unit;
        Self::new(MorphRect { cx, cy, width: size, height: size, radius: size * 0.5 }, unit)
    }
}

impl GlassMotion {
    /// Open from ReIsland's shell, or from a drop in the middle of the picker. The glass starts to
    /// move with the first [`follow`](Self::follow).
    pub fn open(&mut self, island: Option<MorphRect>) {
        *self = Self {
            phase: Phase::Opening,
            pace: if island.is_some() { FROM_ISLAND } else { FROM_POINTER },
            island,
            // ReIsland's glass is matte. A drop fades in with the picker's own look.
            gloss: Spring { value: if island.is_some() { 0.0 } else { SOFT_GLOSS }, velocity: 0.0, goal: SOFT_GLOSS },
            fade: Spring { value: f64::from(island.is_some()), velocity: 0.0, goal: 1.0 },
            ..Self::default()
        };
    }

    /// Keep the ring closed while the picker does not know yet whether it needs a panel.
    pub fn hold_hole(&mut self, hold: bool) {
        self.hold_hole = hold;
    }

    /// Tell the glass where the current layout rests. Safe to call on every frame: a changed
    /// layout sets the glass in motion, and glass that already moves keeps its speed.
    pub fn follow(&mut self, target: GlassTarget, animate: bool) {
        if matches!(self.phase, Phase::Closing | Phase::Closed) {
            return;
        }
        let was_ring = self.ring.goal > 0.5;
        self.measure_in(target.unit);
        let goal = Goal::new(target.rect, self.unit);
        if self.phase == Phase::Opening && !self.seated {
            let from = self.island.take().map_or_else(
                || Goal::drop_at(target.rect.cx, target.rect.cy, self.unit),
                |rect| Goal::new(rect, self.unit),
            );
            self.seat(&from);
            self.ring = Spring::at(if self.fade.value < 1.0 { f64::from(target.ring) } else { 0.0 });
        }
        if self.phase == Phase::Opening && self.pace == FROM_POINTER && self.fade.value < 0.5 {
            self.carry_drop_to(&goal);
        }
        // The ring breathes by itself, so only a panel coming or going moves the glass.
        let moved = |spring: &Spring, to: f64| (spring.goal - to).abs() > 0.5;
        let reshaped = target.ring != was_ring
            || (!target.ring
                && (moved(&self.x.start, goal.x.0)
                    || moved(&self.x.end, goal.x.1)
                    || moved(&self.y.start, goal.y.0)
                    || moved(&self.y.end, goal.y.1)));
        if !animate || !self.seated || (self.phase == Phase::Resting && !reshaped) {
            self.seat(&goal);
            self.hole_goal = target.hole / self.unit;
            self.ring = Spring::at(f64::from(target.ring));
            self.rest();
            return;
        }
        if self.phase == Phase::Resting {
            self.phase = Phase::Reshaping;
        }
        if self.phase == Phase::Reshaping {
            self.pace = if target.ring { TO_RING } else { TO_PANEL };
            if target.ring != was_ring {
                // Captions belong to the ring. A new ring brings its own.
                self.caption = Spring::at(0.0);
            }
        }
        self.target_moves = (self.x.start.goal - goal.x.0).abs() > 1e-3 && !reshaped;
        self.aim(&goal);
        self.hole_goal = target.hole / self.unit;
        self.ring.goal = f64::from(target.ring);
    }

    /// Gather into ReIsland's pill, or into a drop where the picker is. An opening picker turns
    /// around where it is.
    pub fn close(&mut self, resting: GlassTarget, pill: Option<MorphRect>, animate: bool) {
        if !self.seated || self.phase == Phase::Resting {
            self.follow(resting, false);
        }
        let to = pill.map_or_else(
            || {
                let (x, y) = (self.x, self.y);
                let middle = |e: Edges| (e.start.goal + e.end.goal) * 0.5 * self.unit;
                Goal::drop_at(middle(x), middle(y), self.unit)
            },
            |rect| Goal::new(rect, self.unit),
        );
        self.pace = if pill.is_some() { TO_ISLAND } else { TO_POINTER };
        self.aim(&to);
        self.hole_goal = 0.0;
        self.ring.goal = if pill.is_some() { 0.0 } else { self.ring.goal };
        self.gloss.goal = if pill.is_some() { 0.0 } else { SOFT_GLOSS };
        self.content.goal = 0.0;
        self.caption.goal = 0.0;
        self.phase = Phase::Closing;
        self.island = pill;
        if !animate {
            self.seat(&to);
            self.finish_close();
        }
    }

    /// Come to rest at once, for example when the loading ring takes over.
    pub fn finish(&mut self) {
        if matches!(self.phase, Phase::Opening | Phase::Reshaping) {
            self.rest();
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase != Phase::Resting
    }

    pub fn is_closed(&self) -> bool {
        self.phase == Phase::Closed
    }

    /// Opening, with the content not laid out yet, so that it may still pick another layout.
    pub fn is_undecided(&self) -> bool {
        self.phase == Phase::Opening && self.hole.value < 1.0
    }

    /// Whether the loading ring can take over without a visible jump.
    pub fn is_ready_for_loading(&self) -> bool {
        match self.phase {
            Phase::Resting => true,
            Phase::Opening | Phase::Reshaping => {
                self.seated
                    && self.ring.goal > 0.5
                    && self.within(1.5)
                    && (self.hole.value - self.hole_goal).abs() <= 1.5
            }
            Phase::Closing | Phase::Closed => false,
        }
    }

    pub fn advance(&mut self, dt: f64) -> bool {
        if matches!(self.phase, Phase::Resting | Phase::Closed) {
            return false;
        }
        if !self.seated {
            return true;
        }
        let dt = dt.clamp(0.0, 0.05);
        let (lead, follow, zeta) = self.pace;
        self.x.advance(dt, lead, follow, zeta);
        // The height trails the width a little when the glass spreads into a panel.
        let slower = lerp(0.84, 1.0, self.ring.goal);
        self.y.advance(dt, lead * slower, follow * slower, zeta);
        for spring in self.sides() {
            spring.settle_pixels();
        }
        let mean = (lead + follow) * 0.5;
        self.round.advance_critical(dt, mean * 1.05);
        self.ring.advance_critical(dt, mean);
        self.lift.advance(dt, self.x.speed().max(self.y.speed()), 55.0, 760.0);
        self.gloss.advance_critical(dt, 20.0);
        self.advance_hole(dt);
        self.advance_content(dt);

        let closing = self.phase == Phase::Closing;
        if closing && self.island.is_none() && self.x.length() < FADE_BELOW {
            self.fade.goal = 0.0;
        }
        self.fade.advance_critical(dt, 34.0);
        if closing {
            let gone = self.fade.value <= 0.02 || (self.island.is_some() && self.within(1.2) && self.speed() < 40.0);
            if gone && self.content.value <= 0.02 {
                self.finish_close();
            }
        } else if self.is_settled() {
            self.rest();
        }
        matches!(self.phase, Phase::Opening | Phase::Reshaping | Phase::Closing)
    }

    /// The hole opens once there is a round body for it to open in.
    fn advance_hole(&mut self, dt: f64) {
        let half = self.x.length().min(self.y.length()) * 0.5;
        let goal_half = (self.x.end.goal - self.x.start.goal) * 0.5;
        let open = self.hole_goal > 0.5
            && !self.hold_hole
            && self.round.value >= 0.62
            && half > goal_half * 0.48;
        self.hole.goal = if open { self.hole_goal } else { 0.0 };
        let (omega, zeta) = if self.hole.goal > self.hole.value { HOLE_OPENS } else { HOLE_SEALS };
        if self.hole.advance_damped(dt, omega, zeta) {
            self.hole.settle_pixels();
        }
    }

    /// Content follows the glass and never arrives before there is room for it.
    fn advance_content(&mut self, dt: f64) {
        if self.phase == Phase::Closing {
            self.content.advance_critical(dt, 46.0);
            self.caption.advance_critical(dt, 44.0);
            return;
        }
        if self.x.length() > CONTENT_ROOM {
            self.content.goal = 1.0;
        }
        self.content.advance_critical(dt, 13.0);
        // Captions wait until the glass has cleared the space they sit in.
        let width = self.x.end.goal - self.x.start.goal;
        let formed = (self.x.length() - 60.0) / (width - 60.0).max(1.0);
        let clear = (self.y.start.value - self.y.start.goal).abs() < 9.0;
        if self.ring.goal > 0.5 && formed > 0.86 && clear {
            self.caption.goal = 1.0;
        }
        self.caption.advance_critical(dt, 18.0);
    }

    pub fn pose(&self) -> Option<GlassPose> {
        if self.phase == Phase::Resting || !self.seated {
            return None;
        }
        let (width, height) = (self.x.length().max(18.0), self.y.length().max(18.0));
        let half = width.min(height) * 0.5;
        let ring = self.ring.value.clamp(0.0, 1.0);
        let flat = 1.0 - ring;
        let content_alpha = smoothstep(0.0, 1.0, self.content.value);
        let carries = self.phase != Phase::Reshaping;
        Some(GlassPose {
            shape: Shape {
                cx: self.x.middle(),
                cy: self.y.middle(),
                width,
                height,
                radius: half * self.round.value.clamp(0.0, 1.0),
                hole: if self.hole.value < 5.0 { 0.0 } else { self.hole.value.min(half - 6.0) },
                top: (-self.y.start.velocity * 0.0062).clamp(-12.0, 18.0).min(width * 0.05) * flat,
                bottom: (self.y.end.velocity * 0.0062).clamp(-12.0, 18.0).min(width * 0.05) * flat,
                side: ((self.x.end.velocity - self.x.start.velocity) * 0.0022).clamp(-6.0, 9.0) * flat,
            },
            unit: self.unit,
            lift: self.lift.get(),
            gloss: self.gloss.value.clamp(0.0, SOFT_GLOSS),
            opacity: self.fade.value.clamp(0.0, 1.0),
            ring,
            content_alpha,
            content_scale: if carries { lerp(0.93, 1.0, content_alpha) } else { 1.0 },
            caption_alpha: self.caption.value.clamp(0.0, 1.0),
            carries,
            closing: matches!(self.phase, Phase::Closing | Phase::Closed),
            placed: self.within(1.5) && self.phase != Phase::Closing,
        })
    }

    fn sides(&mut self) -> [&mut Spring; 4] {
        [&mut self.x.start, &mut self.x.end, &mut self.y.start, &mut self.y.end]
    }

    fn speed(&self) -> f64 {
        self.x.speed().max(self.y.speed())
    }

    fn within(&self, distance: f64) -> bool {
        [self.x.start, self.x.end, self.y.start, self.y.end]
            .iter()
            .all(|side| (side.value - side.goal).abs() <= distance)
    }

    fn is_settled(&self) -> bool {
        let near = |spring: &Spring| (spring.value - spring.goal).abs() < 0.008;
        // A pulsing ring never stands still, so meeting it closely enough has to do.
        let (distance, lift, hole) = if self.target_moves { (1.5, 0.12, 2.0) } else { (0.0, 0.0, 0.0) };
        !self.hold_hole
            && self.within(distance)
            && self.lift.get() <= lift
            && (self.hole.value - self.hole_goal).abs() <= hole
            && self.content.value >= 0.992
            && (self.caption.value >= 0.992 || self.ring.goal < 0.5)
            && [&self.round, &self.ring, &self.gloss, &self.fade].into_iter().all(near)
    }

    fn aim(&mut self, goal: &Goal) {
        self.x.aim(goal.x.0, goal.x.1);
        self.y.aim(goal.y.0, goal.y.1);
        self.round.goal = goal.round;
    }

    /// The window gets its real size only once it is shown. A drop that has hardly appeared moves
    /// along with the picker instead of travelling there.
    fn carry_drop_to(&mut self, goal: &Goal) {
        for (edges, (from, to)) in [(&mut self.x, goal.x), (&mut self.y, goal.y)] {
            let shift = (from + to) * 0.5 - (edges.start.goal + edges.end.goal) * 0.5;
            for side in [&mut edges.start, &mut edges.end] {
                side.value += shift;
                side.goal += shift;
            }
        }
    }

    fn seat(&mut self, goal: &Goal) {
        self.x = Edges::at(goal.x.0, goal.x.1);
        self.y = Edges::at(goal.y.0, goal.y.1);
        self.round = Spring::at(goal.round);
        self.seated = true;
    }

    fn rest(&mut self) {
        self.phase = Phase::Resting;
        self.x.snap();
        self.y.snap();
        self.round.snap(self.round.goal);
        self.hole = Spring::at(self.hole_goal);
        self.ring.snap(self.ring.goal);
        self.gloss = Spring::at(SOFT_GLOSS);
        self.fade = Spring::at(1.0);
        self.content = Spring::at(1.0);
        self.caption = Spring::at(1.0);
        self.lift.snap_to_rest();
        self.island = None;
    }

    fn finish_close(&mut self) {
        self.phase = Phase::Closed;
        self.x.snap();
        self.y.snap();
        self.round.snap(self.round.goal);
        self.ring.snap(self.ring.goal);
        self.gloss.snap(self.gloss.goal);
        self.hole = Spring::at(0.0);
        self.content = Spring::at(0.0);
        self.caption = Spring::at(0.0);
    }

    /// Keep the glass where it is when the display scale changes underneath it.
    fn measure_in(&mut self, unit: f64) {
        let unit = if unit.is_finite() && unit > 0.0 { unit } else { 1.0 };
        let k = if self.unit > 0.0 { self.unit / unit } else { 1.0 };
        self.unit = unit;
        if (k - 1.0).abs() < 1e-9 {
            return;
        }
        let hole = &mut self.hole;
        for spring in [&mut self.x.start, &mut self.x.end, &mut self.y.start, &mut self.y.end, hole] {
            spring.value *= k;
            spring.velocity *= k;
            spring.goal *= k;
        }
        self.hole_goal *= k;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 1.0 / 144.0;

    fn rect(cx: f64, cy: f64, width: f64, height: f64, radius: f64) -> MorphRect {
        MorphRect { cx, cy, width, height, radius }
    }

    fn ring() -> GlassTarget {
        GlassTarget { rect: rect(960.0, 216.0, 344.0, 344.0, 172.0), hole: 75.0, ring: true, unit: 1.0 }
    }

    fn panel() -> GlassTarget {
        GlassTarget { rect: rect(960.0, 230.0, 602.0, 412.0, 20.0), hole: 0.0, ring: false, unit: 1.0 }
    }

    const MENU: MorphRect =
        MorphRect { cx: 960.0, cy: 233.0, width: 372.0, height: 442.0, radius: 24.0 };
    const PILL: MorphRect =
        MorphRect { cx: 960.0, cy: 37.0, width: 86.0, height: 50.0, radius: 25.0 };

    /// Run to the end and return how long it took.
    fn run(glass: &mut GlassMotion, mut each: impl FnMut(&GlassPose)) -> f64 {
        for frame in 1..=400 {
            let moving = glass.advance(DT);
            if let Some(pose) = glass.pose() {
                each(&pose);
            }
            if !moving {
                return f64::from(frame) * DT;
            }
        }
        panic!("the glass never came to rest");
    }

    #[test]
    fn opens_from_a_drop_and_the_hole_waits_for_a_round_body() {
        let mut glass = GlassMotion::default();
        glass.open(None);
        assert!(glass.pose().is_none());
        glass.follow(ring(), true);
        let first = glass.pose().unwrap();
        assert!((first.shape.width - DROP).abs() < 1e-9 && first.opacity == 0.0);
        let mut widest: f64 = 0.0;
        let time = run(&mut glass, |pose| {
            widest = widest.max(pose.shape.width);
            assert!(pose.shape.hole == 0.0 || pose.shape.width > 160.0);
            assert!(pose.content_alpha < 0.2 || pose.shape.width > CONTENT_ROOM);
        });
        assert!(time < 1.4, "{time}");
        assert!(widest > 346.0 && widest < 380.0, "{widest}");
        assert!(!glass.is_active() && glass.pose().is_none());
    }

    #[test]
    fn a_drop_opens_in_place_when_the_window_gets_its_size_late() {
        let mut glass = GlassMotion::default();
        glass.open(None);
        let mut early = ring();
        (early.rect.cx, early.rect.cy, early.unit) = (300.0, 200.0, 0.8);
        glass.follow(early, true);
        glass.advance(DT);
        glass.follow(ring(), true);
        run(&mut glass, |pose| {
            let (cx, cy) = pose.center();
            assert!((cx - 960.0).abs() < 1e-6 && (cy - 216.0).abs() < 1e-6, "{cx} {cy}");
        });
    }

    #[test]
    fn leaves_reisland_matte_and_returns_to_its_pill() {
        let mut glass = GlassMotion::default();
        glass.open(Some(MENU));
        glass.follow(ring(), true);
        let first = glass.pose().unwrap();
        assert_eq!((first.shape.cy, first.shape.width, first.shape.height), (233.0, 372.0, 442.0));
        assert_eq!((first.gloss, first.opacity, first.shape.hole), (0.0, 1.0, 0.0));
        run(&mut glass, |_| {});

        glass.close(ring(), Some(PILL), true);
        assert!(glass.pose().unwrap().shape.hole > 74.0);
        for _ in 0..8 {
            glass.advance(DT);
        }
        assert!(glass.pose().unwrap().content_alpha < 0.35);
        let time = run(&mut glass, |_| {});
        assert!(time < 0.6, "{time}");
        assert!(glass.is_closed());
        let last = glass.pose().unwrap();
        assert!((last.shape.cy - 37.0).abs() < 1e-9 && (last.shape.width - 86.0).abs() < 1e-9);
        assert_eq!((last.gloss, last.shape.hole), (0.0, 0.0));
    }

    #[test]
    fn turns_around_midway_without_a_jump() {
        let mut glass = GlassMotion::default();
        glass.open(Some(MENU));
        glass.follow(panel(), true);
        for _ in 0..14 {
            glass.advance(DT);
        }
        let before = glass.pose().unwrap().shape;
        glass.close(panel(), Some(PILL), true);
        let after = glass.pose().unwrap().shape;
        assert!((before.width - after.width).abs() < 1e-9 && (before.cy - after.cy).abs() < 1e-9);
        run(&mut glass, |_| {});
        assert!(glass.is_closed());
    }

    #[test]
    fn stretches_between_ring_and_panel_and_ignores_a_breathing_ring() {
        let mut glass = GlassMotion::default();
        glass.follow(ring(), true);
        assert!(!glass.is_active(), "the first layout just appears");
        let mut breathing = ring();
        breathing.rect.width -= 20.0;
        breathing.rect.height -= 20.0;
        glass.follow(breathing, true);
        assert!(!glass.is_active());

        glass.follow(panel(), true);
        assert!(glass.is_active() && !glass.is_ready_for_loading());
        let mut lift: f64 = 0.0;
        run(&mut glass, |pose| lift = lift.max(pose.lift));
        assert!(lift > 0.4, "{lift}");
        glass.follow(panel(), true);
        assert!(!glass.is_active());

        glass.follow(ring(), true);
        let mut last = 0.0;
        run(&mut glass, |pose| last = pose.shape.hole);
        assert!((last - 75.0).abs() < 0.5);
    }

    #[test]
    fn meets_a_ring_that_keeps_pulsing() {
        let mut glass = GlassMotion::default();
        glass.follow(panel(), true);
        let mut time = 0.0;
        loop {
            let mut target = ring();
            target.rect.width = 206.0 + 20.0 * f64::sin(time * 5.0);
            target.rect.height = target.rect.width;
            target.rect.radius = target.rect.width * 0.5;
            target.hole = 56.0;
            glass.follow(target, true);
            if !glass.advance(DT) {
                break;
            }
            time += DT;
            assert!(time < 4.0, "the glass chased the ring forever");
        }
    }

    #[test]
    fn reduced_motion_never_shows_moving_glass() {
        let mut glass = GlassMotion::default();
        for target in [ring(), panel(), ring()] {
            glass.follow(target, false);
            assert!(glass.pose().is_none() && !glass.advance(DT));
        }
        glass.close(ring(), Some(PILL), false);
        assert!(glass.is_closed());
    }

    #[test]
    fn closes_into_a_drop_that_fades() {
        let mut glass = GlassMotion::default();
        glass.follow(panel(), false);
        glass.close(panel(), None, true);
        let mut last = 1.0;
        let time = run(&mut glass, |pose| {
            assert!(pose.opacity <= last + 1e-9);
            last = pose.opacity;
        });
        assert!(time < 0.45, "{time}");
        assert!(glass.is_closed() && last < 0.03);
    }
}
