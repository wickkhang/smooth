//! EQ 5-to-40 Morph: centralized tuning constants, `MediaPillMode` truth table,
//! single interruptible spring `w`, and unified 40-bar symmetric topology layout.
use crate::state::State;
use smooth_core::{rect, Rect};
use smooth_motion::{Animated, Motion, Spring, Style};
use std::time::{Duration, Instant};

// === EQ 5-TO-40 MORPH TUNING ===
pub const TIME_SCALE: f32 = 1.0; // Đổi thành 0.2 để soi slow-motion
pub const MORPH_RESPONSE_S: f32 = 0.38; // Spring response (~0.38s)
pub const MORPH_DAMPING: f32 = 0.90; // Interruptible spring, không wobble
pub const SETTLE_POS_EPS: f32 = 0.001;
pub const SETTLE_VEL_EPS: f32 = 0.005;

pub const EQ_BINS: usize = smooth_platform::audio::EQ_BINS;
pub const CONTENT_X: f32 = 48.0; // 8 (pad) + 30 (cover) + 10 (gap)
pub const MINI_EQ_W: f32 = 26.0;
pub const MINI_EQ_H: f32 = 20.0;
pub const MINI_BAR_W: f32 = 3.0;
pub const MINI_BAR_GAP: f32 = 2.5;
pub const MINI_RIGHT_PAD: f32 = 16.0;
pub const FULL_EQ_X: f32 = 50.0; // CONTENT_X + 2.0
pub const FULL_EQ_W: f32 = 340.0; // LYRIC_WIDTH + 40.0
pub const FULL_EQ_H: f32 = 26.0;
pub const FULL_BAR_W: f32 = 3.5;
pub const FULL_BAR_GAP: f32 = 5.0; // 40*3.5 + 39*5.0 = 335.0 <= 340.0
pub const FULL_CONTENT_W: f32 = 356.0; // 2.0 + 340.0 + 14.0
pub const SUB_FADE_END: f32 = 0.25;

pub const TEXT_EQ_GUARD_PX: f32 = 8.0;
pub const TEXT_EXIT_W_END: f32 = 0.45; // Bung 0->1: chữ rút xong trước w=0.45
pub const TEXT_REVEAL_W_START: f32 = 0.72; // Thu 1->0: chữ lộ khi w<0.72
pub const TEXT_ARTIST_DELAY_MS: f32 = 40.0;
pub const TEXT_BLUR_MAX_PX: f32 = 3.0;
pub const TEXT_SLIDE_X_PX: f32 = 8.0;

// === NATIVE FPS EQ SMOOTHING TUNING ===
pub const EQ_ATTACK_TAU_S: f32 = 0.018;
pub const EQ_DECAY_TAU_S: f32 = 0.075;
pub const EQ_PAUSE_DECAY_TAU_S: f32 = 0.068; // dt-independent pause decay
pub const EQ_SLEEP_EPS: f32 = 0.004;
pub const MAX_FRAME_DT_S: f32 = 0.050;

/// Smoothly interpolate displayed EQ levels toward `target` using `dt`-independent exponential smoothing.
/// Returns `(changed, still_moving)` so the caller only marks `topic::MEDIA` dirty when visible pixels changed
/// and disarms `FramePacer` once settled.
pub fn step_levels_display(cur: &mut [f32; EQ_BINS], target: &[f32; EQ_BINS], dt: f32, playing: bool, delay_ms: i32) -> (bool, bool) {
    let dt = dt.clamp(0.0, MAX_FRAME_DT_S);
    if dt <= 0.0 {
        let moving = cur.iter().zip(target).any(|(&c, &t)| {
            let goal = if playing { t } else { 0.0 };
            (goal - c).abs() > 1e-4
        });
        return (false, moving);
    }
    let tau_scale = (delay_ms.clamp(0, 120) as f32 / 25.0).max(0.05);
    let a_up = 1.0 - (-dt / (EQ_ATTACK_TAU_S * tau_scale)).exp();
    let tau_down = if playing { EQ_DECAY_TAU_S * tau_scale } else { EQ_PAUSE_DECAY_TAU_S };
    let a_down = 1.0 - (-dt / tau_down).exp();
    let mut changed = false;
    let mut still_moving = false;
    for (c, &t) in cur.iter_mut().zip(target.iter()) {
        let goal = if playing { t } else { 0.0 };
        let diff = goal - *c;
        if diff.abs() <= 1e-4 {
            if *c != goal {
                *c = goal;
                changed = true;
            }
            continue;
        }
        let a = if diff > 0.0 { a_up } else { a_down };
        *c += diff * a;
        changed = true;
        if goal == 0.0 && *c < EQ_SLEEP_EPS {
            *c = 0.0;
        } else if (goal - *c).abs() > 1e-4 {
            still_moving = true;
        }
    }
    (changed, still_moving)
}

#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Single source of truth for what the media section of the pill displays.
/// Hard invariant: whenever neither lyrics nor FullEq is active, `Metadata` is always shown
/// (never an empty void beside 5 mini-EQ bars).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaPillMode {
    Metadata,
    FullEq,
    LyricsSync,
}

pub fn resolve_media_mode(st: &State) -> MediaPillMode {
    let Some(t) = &st.track else {
        return MediaPillMode::Metadata;
    };
    if !t.playing
        || !st.cfg.custom.spotify_lyrics
        || !smooth_core::lyrics::is_spotify(&t.app)
        || st.spotify_lyrics.is_none()
    {
        return MediaPillMode::Metadata;
    }
    let has_lyric = st.lyric.text.is_some() || st.lyric.prev.is_some();
    if has_lyric {
        MediaPillMode::LyricsSync
    } else if st.lyric.interlude && !st.lyric.outro_info {
        MediaPillMode::FullEq
    } else {
        MediaPillMode::Metadata
    }
}

/// Text blur-bridge & horizontal slide state driven by `EqMorph` (artist staggered by `TEXT_ARTIST_DELAY_MS`).
#[derive(Clone, Copy, Debug)]
pub struct EqTextFrame {
    pub title_vis: f32,
    pub artist_vis: f32,
    pub title_blur: f32,
    pub artist_blur: f32,
    pub title_dx: f32,
    pub artist_dx: f32,
}

/// Single interruptible spring driver `w in [0.0, 1.0]` (`0.0` = Mini 5, `1.0` = Full 40)
/// paired with a jump-free `lyric_w` base-width blend (`0.0` = Metadata width, `1.0` = Lyric width).
#[derive(Clone, Debug)]
pub struct EqMorph {
    spring: Animated,
    artist_spring: Animated,
    lyric_w: Animated,
    target: f32,
    lyric_w_target: f32,
    artist_delay_left_s: f32,
    artist_pending_target: Option<f32>,
    last_real: Instant,
    scaled_now: Instant,
    w_cached: f32,
    artist_w_cached: f32,
    lw_cached: f32,
    motion: Motion,
    active: bool,
}

impl Default for EqMorph {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            spring: Animated::new(0.0),
            artist_spring: Animated::new(0.0),
            lyric_w: Animated::new(0.0),
            target: 0.0,
            lyric_w_target: 0.0,
            artist_delay_left_s: 0.0,
            artist_pending_target: None,
            last_real: now,
            scaled_now: now,
            w_cached: 0.0,
            artist_w_cached: 0.0,
            lw_cached: 0.0,
            motion: Motion::default(),
            active: false,
        }
    }
}

impl EqMorph {
    pub fn w(&self) -> f32 {
        self.w_cached
    }

    pub fn lyric_blend(&self) -> f32 {
        self.lw_cached
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Compute title & artist visibility, blur-bridge, and horizontal slide without `scale(0)`.
    pub fn text_frame(&self) -> EqTextFrame {
        let eval = |w: f32| -> (f32, f32, f32) {
            let vis = if self.target > 0.5 {
                // Expanding 0 -> 1: hide completely before w reaches TEXT_EXIT_W_END (0.45).
                if w >= TEXT_EXIT_W_END {
                    0.0
                } else {
                    1.0 - smoothstep(0.0, TEXT_EXIT_W_END, w)
                }
            } else {
                // Collapsing 1 -> 0: reveal smoothly once w drops below TEXT_REVEAL_W_START (0.72).
                if w >= TEXT_REVEAL_W_START {
                    0.0
                } else {
                    smoothstep(TEXT_REVEAL_W_START, 0.0, w)
                }
            };
            let blur = TEXT_BLUR_MAX_PX * (1.0 - vis);
            let dx = -TEXT_SLIDE_X_PX * (1.0 - vis);
            (vis, blur, dx)
        };
        let (title_vis, title_blur, title_dx) = eval(self.w_cached);
        let (artist_vis, artist_blur, artist_dx) = eval(self.artist_w_cached);
        EqTextFrame { title_vis, artist_vis, title_blur, artist_blur, title_dx, artist_dx }
    }

    /// Interpolated width of the media content area (starting at `CONTENT_X = 48.0`).
    /// Smooth and jump-free even when interrupting `FullEq -> LyricsSync` mid-flight to `Metadata`.
    pub fn content_w(&self, meta_w: f32) -> f32 {
        let meta_content_w = meta_w + 56.0;
        let base_w = meta_content_w + (FULL_CONTENT_W - meta_content_w) * self.lw_cached;
        base_w + (FULL_CONTENT_W - base_w) * self.w_cached
    }

    /// Redirect the interruptible spring toward `mode`. Returns `true` if state changed.
    pub fn set_mode(&mut self, mode: MediaPillMode, motion: Motion, now: Instant) -> bool {
        let new_target = if mode == MediaPillMode::FullEq { 1.0 } else { 0.0 };
        let new_lw_target = match mode {
            MediaPillMode::LyricsSync => 1.0,
            MediaPillMode::Metadata => 0.0,
            MediaPillMode::FullEq => self.lyric_w_target,
        };
        self.motion = motion;
        if (new_target - self.target).abs() < 1e-4 && (new_lw_target - self.lyric_w_target).abs() < 1e-4 {
            return false;
        }
        if self.active {
            let dt = now.saturating_duration_since(self.last_real).as_secs_f32().min(0.05) * TIME_SCALE;
            self.scaled_now += Duration::from_secs_f32(dt.max(0.0));
        }
        self.last_real = now;
        let target_changed = (new_target - self.target).abs() >= 1e-4;
        self.target = new_target;
        self.lyric_w_target = new_lw_target;

        if motion.reduced {
            self.spring.set(new_target);
            self.artist_spring.set(new_target);
            self.lyric_w.set(new_lw_target);
            self.artist_delay_left_s = 0.0;
            self.artist_pending_target = None;
            self.w_cached = new_target;
            self.artist_w_cached = new_target;
            self.lw_cached = new_lw_target;
            self.active = false;
            return true;
        }

        let k = motion.k();
        let damp = if motion.style == Style::Calm { 1.0 } else { MORPH_DAMPING };
        let sp = Spring::new((std::f32::consts::TAU / MORPH_RESPONSE_S) * k, damp);
        self.spring.go(self.scaled_now, new_target, Some(sp));
        self.lyric_w.go(self.scaled_now, new_lw_target, Some(sp));
        if target_changed {
            self.artist_delay_left_s = (TEXT_ARTIST_DELAY_MS * 0.001) / k;
            self.artist_pending_target = Some(new_target);
        }
        self.w_cached = self.spring.value(self.scaled_now).clamp(0.0, 1.0);
        self.artist_w_cached = self.artist_spring.value(self.scaled_now).clamp(0.0, 1.0);
        self.lw_cached = self.lyric_w.value(self.scaled_now).clamp(0.0, 1.0);
        self.active = true;
        true
    }

    /// Snap immediately to `mode` (e.g. when leaving `Pill::Media`).
    pub fn snap(&mut self, mode: MediaPillMode) {
        let t = if mode == MediaPillMode::FullEq { 1.0 } else { 0.0 };
        let lw = if mode == MediaPillMode::LyricsSync { 1.0 } else { 0.0 };
        self.spring.set(t);
        self.artist_spring.set(t);
        self.lyric_w.set(lw);
        self.target = t;
        self.lyric_w_target = lw;
        self.artist_delay_left_s = 0.0;
        self.artist_pending_target = None;
        self.w_cached = t;
        self.artist_w_cached = t;
        self.lw_cached = lw;
        self.active = false;
    }

    /// Advance the spring clock with `TIME_SCALE`. Returns `true` while still moving.
    pub fn advance(&mut self, now: Instant) -> bool {
        if !self.active {
            return false;
        }
        let dt = now.saturating_duration_since(self.last_real).as_secs_f32().min(0.05) * TIME_SCALE;
        self.last_real = now;
        let step = dt.max(0.0);
        self.scaled_now += Duration::from_secs_f32(step);

        if let Some(pending) = self.artist_pending_target {
            if self.artist_delay_left_s > step {
                self.artist_delay_left_s -= step;
            } else {
                self.artist_delay_left_s = 0.0;
                self.artist_pending_target = None;
                let damp = if self.motion.style == Style::Calm { 1.0 } else { MORPH_DAMPING };
                let sp = Spring::new((std::f32::consts::TAU / MORPH_RESPONSE_S) * self.motion.k(), damp);
                self.artist_spring.go(self.scaled_now, pending, Some(sp));
            }
        }

        let (w, wv) = self.spring.at(self.scaled_now);
        let (aw, awv) = self.artist_spring.at(self.scaled_now);
        let (lw, lwv) = self.lyric_w.at(self.scaled_now);
        self.w_cached = w.clamp(0.0, 1.0);
        self.artist_w_cached = aw.clamp(0.0, 1.0);
        self.lw_cached = lw.clamp(0.0, 1.0);

        let w_done = (self.w_cached - self.target).abs() < SETTLE_POS_EPS && wv.abs() < SETTLE_VEL_EPS;
        let aw_done = self.artist_pending_target.is_none()
            && (self.artist_w_cached - self.target).abs() < SETTLE_POS_EPS
            && awv.abs() < SETTLE_VEL_EPS;
        let lw_done = (self.lw_cached - self.lyric_w_target).abs() < SETTLE_POS_EPS && lwv.abs() < SETTLE_VEL_EPS;
        if w_done && aw_done && lw_done {
            self.spring.set(self.target);
            self.artist_spring.set(self.target);
            self.lyric_w.set(self.lyric_w_target);
            self.w_cached = self.target;
            self.artist_w_cached = self.target;
            self.lw_cached = self.lyric_w_target;
            self.active = false;
            false
        } else {
            true
        }
    }
}

/// Compute the unified 40-bar layout `(rect, radius, alpha)` and the leftmost EQ bar `x` coordinate.
/// Each bar `i in 0..40` belongs to cluster `k = (i * 5) / 40`; bar `k * 8 + 3` is the `keeper` (`alpha = 1.0`).
/// Heights interpolate live amplitudes `lerp(h5[k], h40[i], w)` so bars never drop to 0 dB during morph.
pub fn bar_layout(w: f32, content_w: f32, pill_h: f32, bins: &[f32; EQ_BINS]) -> ([(Rect, f32, f32); EQ_BINS], f32) {
    let w = w.clamp(0.0, 1.0);
    let band5 = smooth_platform::audio::pool_5(bins);

    let mini_total = 5.0 * MINI_BAR_W + 4.0 * MINI_BAR_GAP;
    let mini_x0 = CONTENT_X + content_w - MINI_RIGHT_PAD - MINI_EQ_W;
    let mini_pad_l = (MINI_EQ_W - mini_total) * 0.5;
    let dot_x = |k: usize| mini_x0 + mini_pad_l + k as f32 * (MINI_BAR_W + MINI_BAR_GAP);

    let full_total = EQ_BINS as f32 * FULL_BAR_W + (EQ_BINS - 1) as f32 * FULL_BAR_GAP;
    let full_pad_l = (FULL_EQ_W - full_total) * 0.5;
    let bar_x = |i: usize| FULL_EQ_X + full_pad_l + i as f32 * (FULL_BAR_W + FULL_BAR_GAP);

    let aux_alpha = smoothstep(0.0, SUB_FADE_END, w);
    let bw = MINI_BAR_W + (FULL_BAR_W - MINI_BAR_W) * w;

    let bars = std::array::from_fn(|i| {
        let k = (i * 5) / EQ_BINS;
        let is_keeper = i == k * 8 + 3;
        let alpha = if is_keeper { 1.0 } else { aux_alpha };
        let x = dot_x(k) + (bar_x(i) - dot_x(k)) * w;
        let h5 = MINI_BAR_W + (MINI_EQ_H - MINI_BAR_W) * band5[k];
        let h40 = FULL_BAR_W + (FULL_EQ_H - FULL_BAR_W) * bins[i];
        let h = h5 + (h40 - h5) * w;
        let radius = bw.min(h) * 0.5;
        (rect(x, (pill_h - h) * 0.5, bw, h), radius, alpha)
    });

    let eq_left_x = dot_x(0) + (bar_x(0) - dot_x(0)) * w;
    (bars, eq_left_x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_core::config::Config;
    use smooth_core::lyrics::SyncedLyrics;
    use smooth_platform as os;
    use std::sync::Arc;

    fn make_state(app: &str, playing: bool) -> State {
        let look = os::util::SystemLook {
            dark: true,
            transparency: true,
            animations: true,
            h24: true,
            language: "en",
            accent: None,
        };
        let mut st = State::new(Config::default(), look);
        st.cfg.custom.spotify_lyrics = true;
        st.track = Some(os::media::Track {
            app: app.into(),
            title: "Coming Home".into(),
            artist: "beabadoobee".into(),
            cover: None,
            playing,
            position: 10.0,
            duration: 180.0,
            at: Instant::now(),
            can_next: true,
            can_prev: true,
            can_seek: true,
            sources: 1,
            source: None,
        });
        st
    }

    #[test]
    fn truth_table_all_nine_states_and_hard_invariant() {
        let st_non_spotify = make_state("MusicBee.exe", true);
        assert_eq!(resolve_media_mode(&st_non_spotify), MediaPillMode::Metadata);

        let mut st = make_state("Spotify.exe", true);
        assert_eq!(resolve_media_mode(&st), MediaPillMode::Metadata);

        st.spotify_lyrics = Some(Arc::new(SyncedLyrics::default()));
        assert_eq!(resolve_media_mode(&st), MediaPillMode::Metadata);

        st.lyric.interlude = true;
        assert_eq!(resolve_media_mode(&st), MediaPillMode::FullEq);

        st.lyric.past_intro = true;
        st.lyric.interlude = false;
        st.lyric.text = Some("Hello world".into());
        assert_eq!(resolve_media_mode(&st), MediaPillMode::LyricsSync);

        st.lyric.text = None;
        st.lyric.prev = None;
        st.lyric.interlude = true;
        assert_eq!(resolve_media_mode(&st), MediaPillMode::FullEq);

        st.lyric.interlude = false;
        assert_eq!(resolve_media_mode(&st), MediaPillMode::Metadata);

        st.lyric.interlude = true;
        st.lyric.outro_info = true;
        assert_eq!(resolve_media_mode(&st), MediaPillMode::Metadata);

        st.lyric.outro_info = false;
        st.lyric.interlude = true;
        st.track.as_mut().unwrap().playing = false;
        assert_eq!(resolve_media_mode(&st), MediaPillMode::Metadata);
    }

    #[test]
    fn bar_layout_preserves_live_amplitude_and_five_keepers() {
        let bins = [0.6; EQ_BINS];
        let (bars0, _) = bar_layout(0.0, 180.0, 46.0, &bins);
        let visible0 = bars0.iter().filter(|b| b.2 > 0.02).count();
        assert_eq!(visible0, 5, "exactly 5 keepers visible at w = 0.0");
        for b in bars0.iter().filter(|b| b.2 > 0.02) {
            assert!(b.0.h > MINI_BAR_W + 5.0, "live amplitude preserved at w = 0.0");
        }

        let (bars1, _) = bar_layout(1.0, FULL_CONTENT_W, 46.0, &bins);
        assert!(bars1.iter().all(|b| (b.2 - 1.0).abs() < 1e-4));
        assert!(bars1.iter().all(|b| b.0.h > FULL_BAR_W + 5.0));
    }

    #[test]
    fn spring_is_interruptible_and_width_never_jumps() {
        let mut m = EqMorph::default();
        let mut now = Instant::now();
        m.set_mode(MediaPillMode::FullEq, Motion::default(), now);
        for _ in 0..8 {
            now += Duration::from_millis(16);
            m.advance(now);
        }
        let w_mid = m.w();
        assert!(w_mid > 0.1 && w_mid < 0.95);
        let cw_before = m.content_w(140.0);
        // Interrupt mid-flight toward LyricsSync, then immediately toward Metadata
        m.set_mode(MediaPillMode::LyricsSync, Motion::default(), now);
        assert!((m.content_w(140.0) - cw_before).abs() < 0.5);
        m.set_mode(MediaPillMode::Metadata, Motion::default(), now);
        assert!((m.content_w(140.0) - cw_before).abs() < 0.5);
    }

    #[test]
    fn levels_decay_rate_is_identical_across_60_144_240_hz() {
        let sim = |hz: f32, secs: f32| {
            let steps = (hz * secs).round() as usize;
            let dt = secs / steps as f32;
            let mut cur = [1.0; EQ_BINS];
            let target = [0.0; EQ_BINS];
            for _ in 0..steps {
                step_levels_display(&mut cur, &target, dt, false, 25);
            }
            cur[0]
        };
        let v60 = sim(60.0, 0.15);
        let v144 = sim(144.0, 0.15);
        let v240 = sim(240.0, 0.15);
        let expected = (-0.15 / EQ_PAUSE_DECAY_TAU_S).exp();
        assert!((v60 - expected).abs() < 0.01, "60Hz={v60} expected={expected}");
        assert!((v144 - expected).abs() < 0.01, "144Hz={v144} expected={expected}");
        assert!((v240 - expected).abs() < 0.01, "240Hz={v240} expected={expected}");
        assert!((v60 - v144).abs() < 0.005 && (v144 - v240).abs() < 0.005);
    }
}
