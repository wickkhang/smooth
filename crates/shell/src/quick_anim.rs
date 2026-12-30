//! Control Panel container transform, interruptible spring driver, content choreography & motion blur.
use smooth_core::config::Edge;
use smooth_core::{rect, Rect};
use smooth_motion::{Animated, Motion, Spring, Style};
use std::time::{Duration, Instant};

// === CONTROL PANEL ANIMATION TUNING ===
pub const TIME_SCALE: f32 = 1.0;            // Đổi tạm thành 0.25 để soi slow-motion
pub const OPEN_RESPONSE: f32 = 0.56;        // Spatial enter response (mượt, chậm rõ hiệu ứng)
pub const CLOSE_RESPONSE: f32 = 0.40;       // Spatial exit response
pub const OPEN_DAMPING: f32 = 0.90;         // Spatial enter damping_ratio (0.88..0.98)
pub const CLOSE_DAMPING: f32 = 0.98;        // Spatial exit damping_ratio (0.95..1.0)
pub const EFFECTS_DAMPING: f32 = 1.0;       // Opacity & blur: tuyệt đối không overshoot
#[allow(dead_code)]
pub const MIN_PANEL_SCALE: f32 = 0.90;      // Không bao giờ scale từ 0 (0.88..0.92)
pub const CONTENT_REVEAL_START: f32 = 0.24; // Icon bắt đầu lộ khi khung mở 20..30%
pub const STAGGER_STEP_MS: f32 = 24.0;      // Stagger giữa các nhóm/tile
pub const MAX_TOTAL_STAGGER_MS: f32 = 140.0;// Giới hạn tổng delay để không rời rạc
pub const ITEM_OFFSET_PX: f32 = 12.0;       // Dịch chuyển nhẹ từ phía anchor
pub const ITEM_START_SCALE: f32 = 0.90;     // Scale khởi điểm của item (0.90 -> 1.0)
pub const EXIT_CONTENT_SPEED_MULT: f32 = 2.0; // Exit content hoàn tất trong 40..55% đầu
pub const EXIT_ITEM_OFFSET_PX: f32 = 7.0;   // Trượt ngược nhẹ về anchor khi đóng
pub const MOTION_BLUR_SCALE: f32 = 0.0075;  // sigma = clamp(|vel_px_s| * scale, 0, MAX)
pub const MAX_MOTION_BLUR: f32 = 13.0;      // Tối đa 6..14px (< 20px)
pub const BLUR_OFF_THRESHOLD: f32 = 0.15;   // < 0.15px tắt hẳn effect, sắc nét 100%
pub const BRIDGE_BLUR_MAX: f32 = 7.0;       // Đỉnh Gaussian Blur Bridge (kiểu defocus lyrics)
pub const SLEEP_POS_EPS: f32 = 0.001;
pub const SLEEP_VEL_EPS: f32 = 0.005;

fn spring(response: f32, damping: f32) -> Spring {
    Spring::new(std::f32::consts::TAU / response, damping)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    rect(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.w, b.w, t).max(1.0), lerp(a.h, b.h, t).max(1.0))
}

/// Per-frame choreography parameters passed into `views::quick::draw`.
#[derive(Clone, Copy, Debug)]
pub struct QuickFrame {
    pub progress: f32,
    pub open: bool,
    /// Anchor center in the panel's local DIP coordinates.
    pub anchor_local: (f32, f32),
    /// `+1.0` when bar is at bottom (items rise up from bottom), `-1.0` when bar is at top.
    pub dir_from_anchor: f32,
    pub speed_k: f32,
}

impl QuickFrame {
    /// Pure function of `(progress, open)` for group `index` of `total` (sorted near -> far from anchor).
    /// Returns `(opacity, scale, offset_y)`.
    pub fn item_state(&self, index: usize, total: usize) -> (f32, f32, f32) {
        let p = self.progress.clamp(0.0, 1.0);
        let k = self.speed_k.max(0.1);
        if self.open {
            let delay_ms = (index as f32 * STAGGER_STEP_MS).min(MAX_TOTAL_STAGGER_MS) / k;
            let delay_frac = delay_ms / ((OPEN_RESPONSE / k) * 1000.0);
            let start = (CONTENT_REVEAL_START + delay_frac).min(0.85);
            let raw = ((p - start) / (1.0 - start).max(0.15)).clamp(0.0, 1.0);
            let t = 1.0 - (1.0 - raw).powi(3); // ease-out cubic
            let scale = lerp(ITEM_START_SCALE, 1.0, t);
            let offset_y = self.dir_from_anchor * ITEM_OFFSET_PX * (1.0 - t);
            (t, scale, offset_y)
        } else {
            let rev_i = total.saturating_sub(1).saturating_sub(index);
            let rev_delay_ms = (rev_i as f32 * 10.0).min(60.0) / k;
            let rev_delay = rev_delay_ms / ((CLOSE_RESPONSE / k) * 1000.0) * 0.25;
            let span = (1.0 / EXIT_CONTENT_SPEED_MULT).clamp(0.25, 0.55);
            let exit_floor = 1.0 - span;
            let t = ((p - exit_floor - rev_delay) / span).clamp(0.0, 1.0);
            let scale = lerp(ITEM_START_SCALE, 1.0, t);
            let offset_y = self.dir_from_anchor * EXIT_ITEM_OFFSET_PX * (1.0 - t);
            (t, scale, offset_y)
        }
    }
}

/// Sampled frame state from `QuickTransition`.
#[derive(Clone, Copy, Debug)]
pub struct QuickSample {
    pub rect: Rect,
    pub radius: f32,
    pub motion_sigma: f32,
    pub bridge_sigma: f32,
    pub frame: QuickFrame,
}

/// Single source-of-truth interruptible transition driver for Control Panel (`What::Quick(_)`).
pub struct QuickTransition {
    pub open: bool,
    pub floating: bool,
    pub anchor_rect: Rect,
    pub panel_rect: Rect,
    pub anchor_radius: f32,
    pub panel_radius: f32,
    pub edge: Edge,
    motion: Motion,
    spatial: Animated,
    effects: Animated,
    last_real: Instant,
    scaled_now: Instant,
}

impl QuickTransition {
    #[allow(clippy::too_many_arguments)]
    pub fn new(anchor_rect: Rect, panel_rect: Rect, anchor_radius: f32, panel_radius: f32, edge: Edge, floating: bool, motion: Motion, now: Instant) -> Self {
        let mut tx = Self {
            open: false,
            floating,
            anchor_rect,
            panel_rect,
            anchor_radius,
            panel_radius,
            edge,
            motion,
            spatial: Animated::new(0.0),
            effects: Animated::new(0.0),
            last_real: now,
            scaled_now: now,
        };
        tx.set_open(true, motion, now);
        tx
    }

    pub fn anchor_uv(&self) -> (f32, f32) {
        let ax = ((self.anchor_rect.cx() - self.panel_rect.x) / self.panel_rect.w.max(1.0)).clamp(0.0, 1.0);
        let ay = if self.edge == Edge::Bottom { 1.0 } else { 0.0 };
        (ax, ay)
    }

    fn advance(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last_real);
        self.last_real = now;
        if TIME_SCALE == 1.0 {
            self.scaled_now += dt;
        } else {
            self.scaled_now += Duration::from_secs_f32(dt.as_secs_f32() * TIME_SCALE.max(0.01));
        }
    }

    pub fn update_rects(&mut self, anchor_rect: Rect, panel_rect: Rect, anchor_radius: f32, panel_radius: f32) {
        self.anchor_rect = anchor_rect;
        self.panel_rect = panel_rect;
        self.anchor_radius = anchor_radius;
        self.panel_radius = panel_radius;
    }

    /// Interruptibly reverse or redirect without resetting position or velocity.
    pub fn set_open(&mut self, open: bool, motion: Motion, now: Instant) {
        self.advance(now);
        self.open = open;
        self.motion = motion;
        let target = if open { 1.0 } else { 0.0 };
        if motion.reduced {
            self.spatial.set(target);
            self.effects.set(target);
            return;
        }
        let k = motion.k();
        let calm = motion.style == Style::Calm;
        let (resp, damp) = if open {
            (OPEN_RESPONSE / k, if calm { 1.0 } else { OPEN_DAMPING })
        } else {
            (CLOSE_RESPONSE / k, if calm { 1.0 } else { CLOSE_DAMPING })
        };
        let sp = spring(resp, damp);
        let ef = spring(resp, EFFECTS_DAMPING);
        self.spatial.go(self.scaled_now, target, Some(sp));
        self.effects.go(self.scaled_now, target, Some(ef));
    }

    pub fn settled(&mut self, now: Instant) -> bool {
        self.advance(now);
        let (sp, sv) = self.spatial.at(self.scaled_now);
        let (ep, ev) = self.effects.at(self.scaled_now);
        let target = if self.open { 1.0 } else { 0.0 };
        (sp - target).abs() <= SLEEP_POS_EPS && sv.abs() <= SLEEP_VEL_EPS && (ep - target).abs() <= SLEEP_POS_EPS && ev.abs() <= SLEEP_VEL_EPS
    }

    pub fn sample(&mut self, now: Instant, scale: f32) -> QuickSample {
        self.advance(now);
        let (p, vel) = self.spatial.at(self.scaled_now);
        let (e, _) = self.effects.at(self.scaled_now);
        let max_p = if self.motion.style == Style::Calm { 1.0 } else { 1.08 };
        let p_clamped = p.clamp(0.0, max_p);
        let e_clamped = e.clamp(0.0, 1.0);

        let r = lerp_rect(self.anchor_rect, self.panel_rect, p_clamped);
        let radius = lerp(self.anchor_radius, self.panel_radius, p_clamped.clamp(0.0, 1.0));

        // Directional Motion Blur (vertical Y axis) from actual pixel velocity, DPI-scaled.
        let travel_px = (self.panel_rect.h - self.anchor_rect.h).abs() * scale;
        let vel_px = (vel * travel_px).abs();
        let raw_motion = (vel_px * MOTION_BLUR_SCALE).clamp(0.0, MAX_MOTION_BLUR * scale);
        let motion_sigma = if raw_motion < BLUR_OFF_THRESHOLD { 0.0 } else { raw_motion };

        // Gaussian Blur Bridge: bell curve peaking mid-transition, 0 at endpoints, DPI-scaled.
        let raw_bridge = (4.0 * e_clamped * (1.0 - e_clamped)).max(0.0).powf(1.2) * (BRIDGE_BLUR_MAX * scale);
        let bridge_sigma = if raw_bridge < BLUR_OFF_THRESHOLD { 0.0 } else { raw_bridge };

        let anchor_local = (self.anchor_rect.cx() - self.panel_rect.x, self.anchor_rect.cy() - self.panel_rect.y);
        let dir_from_anchor = if self.edge == Edge::Bottom { 1.0 } else { -1.0 };

        QuickSample {
            rect: r,
            radius,
            motion_sigma,
            bridge_sigma,
            frame: QuickFrame { progress: p.clamp(0.0, 1.0), open: self.open, anchor_local, dir_from_anchor, speed_k: self.motion.k() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_transition_is_interruptible_and_settles() {
        let t0 = Instant::now();
        let anchor = rect(1700.0, 1020.0, 140.0, 44.0);
        let panel = rect(1510.0, 560.0, 384.0, 440.0);
        let mut tx = QuickTransition::new(anchor, panel, 22.0, 28.0, Edge::Bottom, true, Motion::default(), t0);
        let mid = t0 + Duration::from_millis(120);
        let s1 = tx.sample(mid, 1.0);
        assert!(s1.frame.progress > 0.0 && s1.frame.progress < 1.0);
        tx.set_open(false, Motion::default(), mid);
        let s2 = tx.sample(mid, 1.0);
        assert!((s1.frame.progress - s2.frame.progress).abs() < 1e-3);
        let end = mid + Duration::from_secs(3);
        assert!(tx.settled(end));
        let s3 = tx.sample(end, 1.0);
        assert_eq!(s3.motion_sigma, 0.0);
        assert_eq!(s3.bridge_sigma, 0.0);
    }
}
