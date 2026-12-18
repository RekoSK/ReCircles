//! Seamless ReIsland <-> ReCircles container morph spring engine and Unix-socket
//! handoff client (`REISLAND_MORPH`).
//!
//! Choreography follows `$ui-animation`'s Container Morph + Asymmetric Spring Character:
//! - Open (`ReIsland Bento box -> ReCircles`): independent critically damped springs
//!   (`omega = 20.0`, initial frame-1 departure velocity, zero overshoot) smoothly glide
//!   center, width, height, corner radius, and ring hole while ReCircles' interior
//!   content materializes once the container is >36% formed.
//! - Close (`ReCircles -> ReIsland compact pill`): asymmetric faster critically damped
//!   close (`omega = 28.0`, swift ~65ms content clear, fast hole seal at `omega = 40.0`)
//!   that reverses seamlessly even mid-open without position or velocity jumps.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk::cairo::RectangleInt;
use reko_lib::motion::{Spring, lerp, smoothstep};

pub const MORPH_ENV_VAR: &str = "REISLAND_MORPH";

const OPEN_OMEGA: f64 = 20.0;
const OPEN_HOLE_OMEGA: f64 = 22.0;
const OPEN_INIT_VEL_RATIO: f64 = 0.52;

const CLOSE_OMEGA: f64 = 28.0;
const CLOSE_HOLE_OMEGA: f64 = 40.0;
const CLOSE_INIT_VEL_RATIO: f64 = 0.55;

const CONTENT_OPEN_OMEGA: f64 = 28.0;
const CONTENT_CLOSE_OMEGA: f64 = 48.0;

const GEOM_SETTLE_PX: f64 = 0.35;
const GEOM_SETTLE_VEL: f64 = 2.5;
const HANDOFF_3D_ERR_PX: f64 = 1.5;

/// Glass shell rectangle in either global screen coordinates (over IPC) or
/// monitor-local logical surface coordinates (during rendering).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MorphRect {
    pub cx: f64,
    pub cy: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

impl MorphRect {
    pub fn to_local(self, mon_x: i32, mon_y: i32) -> Self {
        Self {
            cx: self.cx - f64::from(mon_x),
            cy: self.cy - f64::from(mon_y),
            ..self
        }
    }

    fn parse_csv(raw: &str) -> Option<Self> {
        let mut parts = raw.split(',');
        let cx = parts.next()?.trim().parse::<f64>().ok()?;
        let cy = parts.next()?.trim().parse::<f64>().ok()?;
        let width = parts.next()?.trim().parse::<f64>().ok()?;
        let height = parts.next()?.trim().parse::<f64>().ok()?;
        let radius = parts.next()?.trim().parse::<f64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Self::validated(cx, cy, width, height, radius)
    }

    fn parse_pill_reply(line: &str) -> Option<Self> {
        let rest = line.trim().strip_prefix("pill ")?;
        let mut parts = rest.split_whitespace();
        let cx = parts.next()?.parse::<f64>().ok()?;
        let cy = parts.next()?.parse::<f64>().ok()?;
        let width = parts.next()?.parse::<f64>().ok()?;
        let height = parts.next()?.parse::<f64>().ok()?;
        let radius = parts.next()?.parse::<f64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Self::validated(cx, cy, width, height, radius)
    }

    fn validated(cx: f64, cy: f64, width: f64, height: f64, radius: f64) -> Option<Self> {
        if !(cx.is_finite()
            && cy.is_finite()
            && width.is_finite()
            && height.is_finite()
            && radius.is_finite())
            || width < 16.0
            || height < 16.0
            || radius < 0.0
        {
            return None;
        }
        Some(Self {
            cx,
            cy,
            width,
            height,
            radius: radius.min(width * 0.5).min(height * 0.5),
        })
    }
}

/// Parsed launch configuration supplied by ReIsland via `REISLAND_MORPH`.
#[derive(Clone, Debug, PartialEq)]
pub struct IslandMorphConfig {
    pub from_global: MorphRect,
    pub return_pill_global: MorphRect,
    pub animate: bool,
    pub socket_path: PathBuf,
}

impl IslandMorphConfig {
    pub fn from_env() -> Option<Self> {
        let raw = env::var(MORPH_ENV_VAR).ok()?;
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(5, ';');
        if parts.next()? != "v1" {
            return None;
        }
        let from_global = MorphRect::parse_csv(parts.next()?)?;
        let return_pill_global = MorphRect::parse_csv(parts.next()?)?;
        let animate = match parts.next()?.trim() {
            "1" | "true" => true,
            "0" | "false" => false,
            _ => return None,
        };
        let sock = parts.next()?.trim();
        if sock.is_empty() || sock.contains('\n') || sock.contains('\0') {
            return None;
        }
        Some(Self {
            from_global,
            return_pill_global,
            animate,
            socket_path: PathBuf::from(sock),
        })
    }
}

/// Persistent client connection back to ReIsland's per-launch Unix socket.
pub struct IslandMorphChannel {
    stream: Option<UnixStream>,
    hide_sent: bool,
    reveal_sent: bool,
}

impl IslandMorphChannel {
    pub fn connect(path: &Path) -> Option<Self> {
        let stream = UnixStream::connect(path).ok()?;
        let _ = stream.set_write_timeout(Some(Duration::from_millis(30)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(30)));
        Some(Self {
            stream: Some(stream),
            hide_sent: false,
            reveal_sent: false,
        })
    }

    /// Tell ReIsland that ReCircles has mapped its overlay at the exact island rect
    /// and ReIsland should become invisible immediately.
    pub fn notify_hide(&mut self) {
        if self.hide_sent {
            return;
        }
        self.hide_sent = true;
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.write_all(b"hide\n");
            let _ = stream.flush();
        }
    }

    /// Tell ReIsland we are beginning the reverse close morph and query its live
    /// resting compact pill rect in global logical coordinates.
    pub fn request_closing(&mut self) -> Option<MorphRect> {
        let stream = self.stream.as_mut()?;
        let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(30)));
        stream.write_all(b"closing\n").ok()?;
        stream.flush().ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        MorphRect::parse_pill_reply(&line)
    }

    /// Tell ReIsland that our close morph has arrived at the pill rect and wait
    /// briefly for ReIsland's first revealed frame acknowledgement so the swap
    /// has zero blank frame.
    pub fn notify_reveal_and_wait(&mut self) {
        if self.reveal_sent {
            return;
        }
        self.reveal_sent = true;
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
        let _ = stream.set_read_timeout(Some(Duration::from_millis(55)));
        if stream.write_all(b"reveal\n").is_ok() && stream.flush().is_ok() {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
        }
    }
}

/// Live target shape of the ReCircles view in surface-local logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MorphTarget {
    pub rect: MorphRect,
    pub hole: f64,
    pub prefer_ring_opacity: bool,
}

/// Current frame's interpolated glass shell and content presentation state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MorphPose {
    pub cx: f64,
    pub cy: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub hole: f64,
    pub content_alpha: f64,
    pub content_scale: f64,
    pub caption_alpha: f64,
    /// `0.0` = ReIsland `panel_opacity()`, `1.0` = ReCircles target glass opacity.
    pub glass_mix: f64,
    pub prefer_ring_opacity: bool,
    pub closing: bool,
}

impl MorphPose {
    pub fn damage_rect(&self) -> RectangleInt {
        let pad = 16.0;
        let x0 = (self.cx - self.width * 0.5 - pad).floor() as i32 - 2;
        let y0 = (self.cy - self.height * 0.5 - pad).floor() as i32 - 2;
        let x1 = (self.cx + self.width * 0.5 + pad).ceil() as i32 + 2;
        let y1 = (self.cy + self.height * 0.5 + pad + 2.0).ceil() as i32 + 2;
        RectangleInt::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MorphPhase {
    #[default]
    Inactive,
    Opening,
    Closing,
    FinishedClose,
}

#[derive(Default)]
pub struct IslandMorphMotion {
    phase: MorphPhase,
    cx: Spring,
    cy: Spring,
    width: Spring,
    height: Spring,
    radius: Spring,
    hole: Spring,
    content_alpha: Spring,
    glass_mix: Spring,
    target_hole: f64,
    prefer_ring_opacity: bool,
    initial_travel: f64,
    kicked_open: bool,
    defer_hole_for_catalog: bool,
}

impl IslandMorphMotion {
    pub fn start_open(&mut self, from: MorphRect, animate: bool) {
        if !animate {
            self.phase = MorphPhase::Inactive;
            self.kicked_open = false;
            return;
        }
        self.phase = MorphPhase::Opening;
        self.cx = Spring::at(from.cx);
        self.cy = Spring::at(from.cy);
        self.width = Spring::at(from.width);
        self.height = Spring::at(from.height);
        self.radius = Spring::at(from.radius);
        self.hole = Spring::at(0.0);
        self.content_alpha = Spring::at(0.0);
        self.glass_mix = Spring {
            value: 0.0,
            velocity: 0.0,
            goal: 1.0,
        };
        self.target_hole = 0.0;
        self.prefer_ring_opacity = false;
        self.initial_travel = 40.0;
        self.kicked_open = false;
        self.defer_hole_for_catalog = false;
    }

    pub fn set_defer_hole_for_catalog(&mut self, defer: bool) {
        self.defer_hole_for_catalog = defer;
    }

    /// Update the live ReCircles target while opening. Safe to call every frame
    /// or on layout changes (e.g. async catalog arrival switching Ring -> Box);
    /// springs retarget continuously with velocity preservation.
    pub fn set_open_target(&mut self, target: MorphTarget) {
        if self.phase != MorphPhase::Opening {
            return;
        }
        self.cx.goal = target.rect.cx;
        self.cy.goal = target.rect.cy;
        self.width.goal = target.rect.width;
        self.height.goal = target.rect.height;
        self.radius.goal = target.rect.radius;
        self.target_hole = target.hole.max(0.0);
        self.prefer_ring_opacity = target.prefer_ring_opacity;

        if !self.kicked_open {
            self.kicked_open = true;
            self.initial_travel = self.max_geom_error().max(40.0);
            let kick = OPEN_INIT_VEL_RATIO * OPEN_OMEGA;
            self.cx.velocity = (self.cx.goal - self.cx.value) * kick;
            self.cy.velocity = (self.cy.goal - self.cy.value) * kick;
            self.width.velocity = (self.width.goal - self.width.value) * kick;
            self.height.velocity = (self.height.goal - self.height.value) * kick;
            self.radius.velocity = (self.radius.goal - self.radius.value) * kick;
            self.glass_mix.velocity = kick;
        }
    }

    /// Begin the asymmetric snappy close morph back to ReIsland's resting compact pill.
    /// If called mid-open, preserves the exact live on-screen position and velocity.
    pub fn start_close(&mut self, from_live: MorphTarget, to_pill: MorphRect, animate: bool) {
        if !animate {
            self.cx = Spring::at(to_pill.cx);
            self.cy = Spring::at(to_pill.cy);
            self.width = Spring::at(to_pill.width);
            self.height = Spring::at(to_pill.height);
            self.radius = Spring::at(to_pill.radius);
            self.hole = Spring::at(0.0);
            self.content_alpha = Spring::at(0.0);
            self.glass_mix = Spring::at(0.0);
            self.phase = MorphPhase::FinishedClose;
            return;
        }

        let from_settled = self.phase == MorphPhase::Inactive;
        if from_settled {
            self.cx = Spring::at(from_live.rect.cx);
            self.cy = Spring::at(from_live.rect.cy);
            self.width = Spring::at(from_live.rect.width);
            self.height = Spring::at(from_live.rect.height);
            self.radius = Spring::at(from_live.rect.radius);
            self.hole = Spring::at(from_live.hole.max(0.0));
            self.content_alpha = Spring::at(1.0);
            self.glass_mix = Spring::at(1.0);
            self.prefer_ring_opacity = from_live.prefer_ring_opacity;
        }

        self.phase = MorphPhase::Closing;
        self.target_hole = 0.0;
        self.cx.goal = to_pill.cx;
        self.cy.goal = to_pill.cy;
        self.width.goal = to_pill.width;
        self.height.goal = to_pill.height;
        self.radius.goal = to_pill.radius;
        self.hole.goal = 0.0;
        self.content_alpha.goal = 0.0;
        self.glass_mix.goal = 0.0;

        if from_settled {
            let kick = CLOSE_INIT_VEL_RATIO * CLOSE_OMEGA;
            self.cx.velocity = (self.cx.goal - self.cx.value) * kick;
            self.cy.velocity = (self.cy.goal - self.cy.value) * kick;
            self.width.velocity = (self.width.goal - self.width.value) * kick;
            self.height.velocity = (self.height.goal - self.height.value) * kick;
            self.radius.velocity = (self.radius.goal - self.radius.value) * kick;
            self.hole.velocity = -self.hole.value * (0.45 * CLOSE_HOLE_OMEGA);
            self.glass_mix.velocity = -kick;
        }
    }

    pub fn finish_open_for_3d_handoff(&mut self) {
        if self.phase == MorphPhase::Opening {
            self.phase = MorphPhase::Inactive;
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase != MorphPhase::Inactive
    }

    pub fn is_opening(&self) -> bool {
        self.phase == MorphPhase::Opening
    }

    #[cfg(test)]
    pub fn is_closing(&self) -> bool {
        self.phase == MorphPhase::Closing
    }

    pub fn is_finished_close(&self) -> bool {
        self.phase == MorphPhase::FinishedClose
    }

    pub fn open_geom_progress(&self) -> f64 {
        if self.phase != MorphPhase::Opening || !self.kicked_open {
            return if self.phase == MorphPhase::Inactive {
                1.0
            } else {
                0.0
            };
        }
        (1.0 - self.max_geom_error() / self.initial_travel.max(1.0)).clamp(0.0, 1.0)
    }

    pub fn ready_for_3d_handoff(&self) -> bool {
        match self.phase {
            MorphPhase::Inactive => true,
            MorphPhase::Opening => {
                self.kicked_open
                    && self.max_geom_error() <= HANDOFF_3D_ERR_PX
                    && (self.hole.value - self.target_hole).abs() <= HANDOFF_3D_ERR_PX
            }
            MorphPhase::Closing | MorphPhase::FinishedClose => false,
        }
    }

    fn max_geom_error(&self) -> f64 {
        (self.cx.value - self.cx.goal)
            .abs()
            .max((self.cy.value - self.cy.goal).abs())
            .max((self.width.value - self.width.goal).abs())
            .max((self.height.value - self.height.goal).abs())
            .max((self.radius.value - self.radius.goal).abs())
    }

    fn geom_settled(&self) -> bool {
        let springs = [
            self.cx,
            self.cy,
            self.width,
            self.height,
            self.radius,
            self.hole,
        ];
        springs.iter().all(|s| {
            (s.value - s.goal).abs() <= GEOM_SETTLE_PX && s.velocity.abs() <= GEOM_SETTLE_VEL
        })
    }

    pub fn advance(&mut self, dt: f64) -> bool {
        let dt_clamped = dt.clamp(0.0, 0.05);
        match self.phase {
            MorphPhase::Inactive | MorphPhase::FinishedClose => false,
            MorphPhase::Opening => {
                // Hole blooms smoothly once the rounded rectangle is becoming circular,
                // avoiding any hole cutout while still boxy (and while async catalog is pending).
                let min_half = (self.width.value.min(self.height.value) * 0.5).max(1.0);
                let roundness = (self.radius.value / min_half).clamp(0.0, 1.0);
                self.hole.goal =
                    if self.target_hole > 0.5 && !self.defer_hole_for_catalog && roundness >= 0.56 {
                        self.target_hole
                    } else if self.target_hole <= 0.5 {
                        0.0
                    } else {
                        0.0
                    };

                // Phase 3 of Container Morph: reveal incoming content once the shell is >36% formed.
                if self.kicked_open && self.open_geom_progress() >= 0.36 {
                    self.content_alpha.goal = 1.0;
                }

                let _ = self.cx.advance_critical(dt_clamped, OPEN_OMEGA)
                    | self.cy.advance_critical(dt_clamped, OPEN_OMEGA)
                    | self.width.advance_critical(dt_clamped, OPEN_OMEGA)
                    | self.height.advance_critical(dt_clamped, OPEN_OMEGA)
                    | self.radius.advance_critical(dt_clamped, OPEN_OMEGA)
                    | self.hole.advance_critical(dt_clamped, OPEN_HOLE_OMEGA)
                    | self
                        .content_alpha
                        .advance_critical(dt_clamped, CONTENT_OPEN_OMEGA)
                    | self.glass_mix.advance_critical(dt_clamped, OPEN_OMEGA);

                if self.kicked_open
                    && !self.defer_hole_for_catalog
                    && (self.hole.goal - self.target_hole).abs() <= 0.5
                    && self.geom_settled()
                    && self.content_alpha.value >= 0.992
                    && self.glass_mix.value >= 0.992
                {
                    self.phase = MorphPhase::Inactive;
                    return false;
                }
                true
            }
            MorphPhase::Closing => {
                let _ = self.cx.advance_critical(dt_clamped, CLOSE_OMEGA)
                    | self.cy.advance_critical(dt_clamped, CLOSE_OMEGA)
                    | self.width.advance_critical(dt_clamped, CLOSE_OMEGA)
                    | self.height.advance_critical(dt_clamped, CLOSE_OMEGA)
                    | self.radius.advance_critical(dt_clamped, CLOSE_OMEGA)
                    | self.hole.advance_critical(dt_clamped, CLOSE_HOLE_OMEGA)
                    | self
                        .content_alpha
                        .advance_critical(dt_clamped, CONTENT_CLOSE_OMEGA)
                    | self.glass_mix.advance_critical(dt_clamped, CLOSE_OMEGA);

                if self.geom_settled()
                    && self.content_alpha.value <= 0.008
                    && self.glass_mix.value <= 0.015
                {
                    self.cx.snap(self.cx.goal);
                    self.cy.snap(self.cy.goal);
                    self.width.snap(self.width.goal);
                    self.height.snap(self.height.goal);
                    self.radius.snap(self.radius.goal);
                    self.hole.snap(0.0);
                    self.content_alpha.snap(0.0);
                    self.glass_mix.snap(0.0);
                    self.phase = MorphPhase::FinishedClose;
                    return false;
                }
                true
            }
        }
    }

    pub fn pose(&self) -> Option<MorphPose> {
        if self.phase == MorphPhase::Inactive {
            return None;
        }
        let w = self.width.value.max(16.0);
        let h = self.height.value.max(16.0);
        let r = self.radius.value.clamp(0.0, w.min(h) * 0.5);
        let hole = self.hole.value.clamp(0.0, (w.min(h) * 0.5 - 4.0).max(0.0));
        let content_alpha = self.content_alpha.value.clamp(0.0, 1.0);
        let closing = matches!(self.phase, MorphPhase::Closing | MorphPhase::FinishedClose);
        let caption_alpha = if closing {
            smoothstep(0.55, 0.96, content_alpha)
        } else {
            smoothstep(0.42, 0.96, content_alpha)
        };
        let content_scale = lerp(
            if closing { 0.92 } else { 0.93 },
            1.0,
            smoothstep(0.0, 1.0, content_alpha),
        );
        Some(MorphPose {
            cx: self.cx.value,
            cy: self.cy.value,
            width: w,
            height: h,
            radius: r,
            hole,
            content_alpha,
            content_scale,
            caption_alpha,
            glass_mix: self.glass_mix.value.clamp(0.0, 1.0),
            prefer_ring_opacity: self.prefer_ring_opacity,
            closing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reisland_morph_env_and_pill_reply() {
        let raw = "v1;960.00,146.00,372.00,268.00,24.00;960.00,37.00,86.00,50.00,25.00;1;/run/user/1000/reisland/morph-1.sock";
        let cfg = IslandMorphConfig::parse(raw).expect("valid morph env");
        assert!(cfg.animate);
        assert_eq!(cfg.from_global.cx, 960.0);
        assert_eq!(cfg.from_global.width, 372.0);
        assert_eq!(cfg.return_pill_global.height, 50.0);
        assert_eq!(
            cfg.socket_path,
            PathBuf::from("/run/user/1000/reisland/morph-1.sock")
        );

        let reply = MorphRect::parse_pill_reply("pill 840.50 37.00 92.00 50.00 25.00\n").unwrap();
        assert_eq!(reply.cx, 840.5);
        assert_eq!(reply.width, 92.0);
        assert!(IslandMorphConfig::parse("v2;bad").is_none());
    }

    #[test]
    fn open_morph_to_ring_delays_hole_has_zero_overshoot_and_closes_faster() {
        let island_box = MorphRect {
            cx: 960.0,
            cy: 146.0,
            width: 372.0,
            height: 268.0,
            radius: 24.0,
        };
        let ring_target = MorphTarget {
            rect: MorphRect {
                cx: 960.0,
                cy: 216.0,
                width: 344.0,
                height: 344.0,
                radius: 172.0,
            },
            hole: 75.0,
            prefer_ring_opacity: true,
        };
        let pill_rect = MorphRect {
            cx: 960.0,
            cy: 37.0,
            width: 86.0,
            height: 50.0,
            radius: 25.0,
        };

        let mut m = IslandMorphMotion::default();
        m.start_open(island_box, true);
        m.set_open_target(ring_target);

        let p0 = m.pose().unwrap();
        assert_eq!(p0.width, 372.0);
        assert_eq!(p0.hole, 0.0);
        assert_eq!(p0.content_alpha, 0.0);

        // Frame 1 moves immediately (no ease-in lag) while hole stays closed on the rectangular frame.
        m.advance(1.0 / 60.0);
        let p1 = m.pose().unwrap();
        assert!(p1.cy > island_box.cy + 10.0);
        assert_eq!(p1.hole, 0.0);

        let mut open_frames = 1usize;
        let mut max_cy = p1.cy;
        while m.advance(1.0 / 60.0) {
            open_frames += 1;
            if let Some(p) = m.pose() {
                max_cy = max_cy.max(p.cy);
            }
            assert!(open_frames < 120, "open morph must settle within 2s");
        }
        assert!(!m.is_active());
        assert!(
            max_cy <= ring_target.rect.cy + 0.05,
            "open morph must stay critically damped without overshoot: max_cy={max_cy}"
        );

        // Close morph settles faster than open (asymmetric spring character) and clears content early.
        m.start_close(ring_target, pill_rect, true);
        assert!(m.is_closing());
        for _ in 0..4 {
            m.advance(1.0 / 60.0);
        }
        let early_close = m.pose().unwrap();
        assert!(
            early_close.content_alpha < 0.25,
            "content should fade quickly on close: {}",
            early_close.content_alpha
        );

        let mut close_frames = 4usize;
        while m.advance(1.0 / 60.0) {
            close_frames += 1;
            assert!(close_frames < 90, "close morph must settle quickly");
        }
        assert!(m.is_finished_close());
        assert!(
            close_frames < open_frames,
            "close ({close_frames}f) should be snappier than open ({open_frames}f)"
        );
        let final_pose = m.pose().unwrap();
        assert!((final_pose.width - pill_rect.width).abs() < 0.05);
        assert!((final_pose.height - pill_rect.height).abs() < 0.05);
        assert_eq!(final_pose.hole, 0.0);
    }

    #[test]
    fn mid_open_cancel_reverses_from_live_pose_without_jumping() {
        let island_box = MorphRect {
            cx: 960.0,
            cy: 146.0,
            width: 372.0,
            height: 268.0,
            radius: 24.0,
        };
        let box_target = MorphTarget {
            rect: MorphRect {
                cx: 960.0,
                cy: 214.0,
                width: 602.0,
                height: 412.0,
                radius: 20.0,
            },
            hole: 0.0,
            prefer_ring_opacity: false,
        };
        let pill_rect = MorphRect {
            cx: 960.0,
            cy: 37.0,
            width: 86.0,
            height: 50.0,
            radius: 25.0,
        };

        let mut m = IslandMorphMotion::default();
        m.start_open(island_box, true);
        m.set_open_target(box_target);
        for _ in 0..5 {
            m.advance(1.0 / 60.0);
        }
        let before_interrupt = m.pose().unwrap();
        assert!(before_interrupt.width > 400.0 && before_interrupt.width < 580.0);
        assert_eq!(before_interrupt.hole, 0.0);

        m.start_close(box_target, pill_rect, true);
        let at_interrupt = m.pose().unwrap();
        assert!((at_interrupt.width - before_interrupt.width).abs() < 1e-6);
        assert!((at_interrupt.cy - before_interrupt.cy).abs() < 1e-6);
        while m.advance(1.0 / 60.0) {}
        assert!(m.is_finished_close());
    }

    #[test]
    fn unix_socket_handshake_hide_closing_and_reveal_round_trip() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let path = std::env::temp_dir().join(format!(
            "recircles-morph-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind test unix socket");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read hide");
            assert_eq!(line.trim(), "hide");

            line.clear();
            reader.read_line(&mut line).expect("read closing");
            assert_eq!(line.trim(), "closing");
            stream
                .write_all(b"pill 960.0 37.0 88.0 50.0 25.0\n")
                .expect("write pill");
            stream.flush().expect("flush pill");

            line.clear();
            reader.read_line(&mut line).expect("read reveal");
            assert_eq!(line.trim(), "reveal");
            stream.write_all(b"revealed\n").expect("write revealed");
            stream.flush().expect("flush revealed");
        });

        let mut ch = IslandMorphChannel::connect(&path).expect("connect test socket");
        ch.notify_hide();
        // Idempotent second call must not send a duplicate line.
        ch.notify_hide();
        let pill = ch.request_closing().expect("pill reply");
        assert!((pill.cx - 960.0).abs() < 1e-6);
        assert!((pill.width - 88.0).abs() < 1e-6);
        ch.notify_reveal_and_wait();

        server.join().expect("server thread finished");
        let _ = std::fs::remove_file(&path);
    }
}
