//! Control Panel container transform, interruptible spring driver, content choreography & motion blur.
use smooth_core::config::Edge;
use smooth_core::{rect, Rect};
use smooth_motion::{Animated, Motion, Spring, Style};
use std::time::{Duration, Instant};

// === CONTROL PANEL ANIMATION TUNING ===
pub const TIME_SCALE: f32 = 1.0;              // Đổi tạm thành 0.25 để soi slow-motion
pub const OPEN_RESPONSE: f32 = 0.50;          // Spatial enter response (mượt, rõ hiệu ứng)
pub const CLOSE_RESPONSE: f32 = 0.34;         // Co gọn dứt khoát, không kéo đuôi rỗng
pub const OPEN_DAMPING: f32 = 0.90;           // Spatial enter damping_ratio (0.88..0.98)
pub const CLOSE_DAMPING: f32 = 0.98;          // Không overshoot khi đóng
pub const EFFECTS_DAMPING: f32 = 1.0;         // Opacity & blur: tuyệt đối không overshoot
#[allow(dead_code)]
pub const MIN_PANEL_SCALE: f32 = 0.90;        // Không bao giờ scale từ 0 (0.88..0.92)
pub const CONTENT_REVEAL_START: f32 = 0.24;   // Icon bắt đầu lộ khi khung mở 20..30%
pub const STAGGER_STEP_MS: f32 = 24.0;        // Stagger giữa các nhóm/tile
pub const MAX_TOTAL_STAGGER_MS: f32 = 140.0;  // Giới hạn tổng delay để không rời rạc
pub const ITEM_OFFSET_PX: f32 = 12.0;         // Dịch chuyển nhẹ từ phía anchor
pub const ITEM_START_SCALE: f32 = 0.90;       // Scale khởi điểm của item (0.90 -> 1.0)
pub const EXIT_CONTENT_SPEED_MULT: f32 = 1.45;// Nội dung tắt trước kính ~25-30%
pub const EXIT_ITEM_OFFSET_PX: f32 = 7.0;     // Trượt ngược nhẹ về anchor khi đóng
pub const EXIT_GLASS_FADE_START: f32 = 0.45;  // Floating glass bắt đầu fade từ e <= 0.45 -> 0.0 tại e <= 0.04
pub const EXIT_GLASS_FADE_END: f32 = 0.04;
pub const MOTION_BLUR_SCALE: f32 = 0.0055;    // sigma = clamp(|vel_px_s| * scale, 0, MAX)
pub const MAX_MOTION_BLUR: f32 = 7.5;         // Nhẹ GPU, mượt ở 144Hz+
pub const BLUR_OFF_THRESHOLD: f32 = 0.25;     // < 0.25px tắt hẳn effect, sắc nét 100%
pub const BRIDGE_BLUR_MAX: f32 = 4.5;         // Đỉnh Gaussian Blur Bridge (nhẹ GPU)
pub const OPEN_SETTLE_POS_EPS: f32 = 0.001;
pub const OPEN_SETTLE_VEL_EPS: f32 = 0.005;
pub const CLOSE_SETTLE_POS_EPS: f32 = 0.015;  // Dứt khoát kết thúc đóng khi đã co >98.5% về anchor
pub const CLOSE_SETTLE_VEL_EPS: f32 = 0.04;

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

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
            let span = (1.0 / EXIT_CONTENT_SPEED_MULT).clamp(0.25, 0.85);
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
#[allow(dead_code)]
pub struct QuickSample {
    pub rect: Rect,
    pub radius: f32,
    pub glass_opacity: f32,
    pub body_opacity: f32,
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

    /// Start closing immediately from an already-settled open panel.
    #[allow(clippy::too_many_arguments)]
    pub fn new_closing(anchor_rect: Rect, panel_rect: Rect, anchor_radius: f32, panel_radius: f32, edge: Edge, floating: bool, motion: Motion, now: Instant) -> Self {
        let mut tx = Self {
            open: true,
            floating,
            anchor_rect,
            panel_rect,
            anchor_radius,
            panel_radius,
            edge,
            motion,
            spatial: Animated::new(1.0),
            effects: Animated::new(1.0),
            last_real: now,
            scaled_now: now,
        };
        tx.set_open(false, motion, now);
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

    /// Interruptibly reverse or redirect without resetting position, zeroing opposing momentum so rapid spam stays consistent.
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
        let (sp, sv) = self.spatial.at(self.scaled_now);
        let (ep, ev) = self.effects.at(self.scaled_now);
        let opposing_sp = (open && sv < 0.0) || (!open && sv > 0.0);
        let opposing_ep = (open && ev < 0.0) || (!open && ev > 0.0);
        if opposing_sp {
            self.spatial = Animated::new(sp.clamp(0.0, 1.08));
        }
        if opposing_ep {
            self.effects = Animated::new(ep.clamp(0.0, 1.0));
        }
        let k = motion.k();
        let calm = motion.style == Style::Calm;
        let (resp, damp) = if open {
            (OPEN_RESPONSE / k, if calm { 1.0 } else { OPEN_DAMPING })
        } else {
            (CLOSE_RESPONSE / k, if calm { 1.0 } else { CLOSE_DAMPING })
        };
        let sp_spring = spring(resp, damp);
        let ef_spring = spring(resp, EFFECTS_DAMPING);
        self.spatial.go(self.scaled_now, target, Some(sp_spring));
        self.effects.go(self.scaled_now, target, Some(ef_spring));
    }

    pub fn settled(&mut self, now: Instant) -> bool {
        self.advance(now);
        let (sp, sv) = self.spatial.at(self.scaled_now);
        let (ep, ev) = self.effects.at(self.scaled_now);
        let target = if self.open { 1.0 } else { 0.0 };
        let (pos_eps, vel_eps) = if self.open { (OPEN_SETTLE_POS_EPS, OPEN_SETTLE_VEL_EPS) } else { (CLOSE_SETTLE_POS_EPS, CLOSE_SETTLE_VEL_EPS) };
        (sp - target).abs() <= pos_eps && sv.abs() <= vel_eps && (ep - target).abs() <= pos_eps && ev.abs() <= vel_eps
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
        // Smooth opacity fade for floating panels in both closing and mid-close reopen directions (no snap to 1.0).
        let glass_opacity = if self.floating {
            smoothstep(EXIT_GLASS_FADE_END, EXIT_GLASS_FADE_START, e_clamped)
        } else {
            1.0
        };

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
        let frame = QuickFrame { progress: p.clamp(0.0, 1.0), open: self.open, anchor_local, dir_from_anchor, speed_k: self.motion.k() };
        let body_opacity = frame.item_state(0, 1).0;

        QuickSample {
            rect: r,
            radius,
            glass_opacity,
            body_opacity,
            motion_sigma,
            bridge_sigma,
            frame,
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

    #[test]
    fn quick_close_shrinks_rect_and_fades_glass_from_first_frames() {
        let t0 = Instant::now();
        let anchor = rect(1700.0, 1020.0, 110.0, 44.0);
        let panel = rect(1510.0, 560.0, 384.0, 440.0);
        let mut tx = QuickTransition::new_closing(anchor, panel, 22.0, 28.0, Edge::Bottom, true, Motion::default(), t0);
        let s40 = tx.sample(t0 + Duration::from_millis(40), 1.0);
        assert!(s40.rect.h < panel.h - 1.0, "must shrink from first frames: {}", s40.rect.h);
        let mut settled_at = None;
        let mut faded_before_settle = false;
        for ms in (20..=650).step_by(10) {
            let t = t0 + Duration::from_millis(ms);
            let s = tx.sample(t, 1.0);
            if s.glass_opacity <= 0.001 {
                faded_before_settle = true;
            }
            if tx.settled(t) {
                settled_at = Some(ms);
                break;
            }
        }
        assert!(faded_before_settle, "glass_opacity must reach 0.0 before settling");
        assert!(settled_at.is_some_and(|ms| ms < 650), "close must settle within 650ms, got {settled_at:?}");
    }

    #[test]
    fn quick_close_interrupt_reopens_smoothly_without_jump() {
        let t0 = Instant::now();
        let anchor = rect(1700.0, 1020.0, 110.0, 44.0);
        let panel = rect(1510.0, 560.0, 384.0, 440.0);
        let mut tx = QuickTransition::new_closing(anchor, panel, 22.0, 28.0, Edge::Bottom, true, Motion::default(), t0);
        let t_mid = t0 + Duration::from_millis(120);
        let before = tx.sample(t_mid, 1.0);
        tx.set_open(true, Motion::default(), t_mid);
        let after = tx.sample(t_mid, 1.0);
        assert!((before.frame.progress - after.frame.progress).abs() < 1e-2);
        assert!((before.rect.h - after.rect.h).abs() < 1e-2);
        assert!((before.glass_opacity - after.glass_opacity).abs() < 1e-2);
        let end = tx.sample(t_mid + Duration::from_secs(2), 1.0);
        assert!((end.glass_opacity - 1.0).abs() < 1e-3);
    }
}
