//! Adaptive Dynamic Island text/icon contrast controller (hysteresis, debounce, palette & accent adaptation).
use smooth_compose::glass::LG_TINT_ALPHA_PILL;
use smooth_core::color::{rgb, Color, Palette};
use std::time::{Duration, Instant};

// === ADAPTIVE PILL TEXT/ICON TUNING ===
pub const ADAPTIVE_OFFSET_DIP: f32 = 14.0;          // Distance outside pill edge (beyond shadow drop)
pub const ADAPTIVE_POLL_MS: u64 = 350;              // Background polling interval (~2.8 Hz)
pub const ADAPTIVE_EVENT_DEBOUNCE_MS: u64 = 60;     // Fast trigger on foreground/window move/wallpaper change
pub const ADAPTIVE_TO_DARK_L: f32 = 0.58;           // sRGB perceptual luma threshold -> switch to dark text/icons
pub const ADAPTIVE_TO_LIGHT_L: f32 = 0.42;          // sRGB perceptual luma threshold -> switch to light text/icons
pub const ADAPTIVE_DEBOUNCE_MS: u64 = 150;          // Stability window before flipping polarity
pub const ADAPTIVE_SPRING_OMEGA: f32 = 9.5;         // Critically-damped spring rad/s (velvety, zero bounce)
pub const ADAPTIVE_SETTLE_EPS: f32 = 0.002;         // Disarm FramePacer once settled
pub const ADAPTIVE_SETTLE_VEL_EPS: f32 = 0.01;
pub const ADAPTIVE_ACCENT_MIN_CONTRAST: f32 = 3.8;  // Minimum contrast of music_color on bright glass

#[derive(Clone, Debug)]
pub struct PillAdapt {
    /// `1.0` = light foreground (white text/icons), `0.0` = dark warm-brown foreground.
    pub fg_light: f32,
    vel: f32,
    pub target_light: bool,
    pending: Option<(bool, Instant)>,
    pub last_sample_at: Option<Instant>,
}

impl PillAdapt {
    pub fn new(dark: bool) -> Self {
        Self { fg_light: if dark { 1.0 } else { 0.0 }, vel: 0.0, target_light: dark, pending: None, last_sample_at: None }
    }

    /// Feed a new effective sRGB luma reading with hysteresis & debounce. Returns `true` if `target_light` flipped.
    pub fn feed(&mut self, luma: f32, now: Instant) -> bool {
        self.last_sample_at = Some(now);
        let desired = if self.target_light {
            if luma >= ADAPTIVE_TO_DARK_L {
                Some(false)
            } else {
                None
            }
        } else if luma <= ADAPTIVE_TO_LIGHT_L {
            Some(true)
        } else {
            None
        };

        let Some(next) = desired else {
            self.pending = None;
            return false;
        };

        match self.pending {
            Some((want, since)) if want == next => {
                if now.saturating_duration_since(since) >= Duration::from_millis(ADAPTIVE_DEBOUNCE_MS) {
                    self.target_light = next;
                    self.pending = None;
                    return true;
                }
            }
            _ => {
                self.pending = Some((next, now));
            }
        }
        false
    }

    pub fn is_animating(&self) -> bool {
        let goal = if self.target_light { 1.0 } else { 0.0 };
        (self.fg_light - goal).abs() > ADAPTIVE_SETTLE_EPS || self.vel.abs() > ADAPTIVE_SETTLE_VEL_EPS
    }

    /// Advance `fg_light` via exact closed-form critically-damped spring (zeta = 1.0, zero bounce, dt-independent).
    pub fn advance(&mut self, dt_s: f32, reduced: bool) -> bool {
        let goal = if self.target_light { 1.0 } else { 0.0 };
        if !self.is_animating() {
            if self.fg_light != goal || self.vel != 0.0 {
                self.fg_light = goal;
                self.vel = 0.0;
                return true;
            }
            return false;
        }
        if reduced {
            self.fg_light = goal;
            self.vel = 0.0;
            return true;
        }
        let dt = dt_s.clamp(0.0, 0.1);
        let w = ADAPTIVE_SPRING_OMEGA;
        let x0 = self.fg_light - goal;
        let v0 = self.vel;
        let e = (-w * dt).exp();
        let a = v0 + w * x0;
        self.fg_light = (goal + (x0 + a * dt) * e).clamp(0.0, 1.0);
        self.vel = (v0 - w * a * dt) * e;
        if (self.fg_light - goal).abs() <= ADAPTIVE_SETTLE_EPS && self.vel.abs() <= ADAPTIVE_SETTLE_VEL_EPS {
            self.fg_light = goal;
            self.vel = 0.0;
        }
        true
    }
}

/// Composite the pill's actual glass tint over sampled background `bg`, returning perceptual sRGB luma in `[0.0, 1.0]`.
pub fn effective_luma(bg: Color, pal: &Palette, liquid_glass: bool, live: bool) -> f32 {
    let (bg_eff, tint_mult) = if liquid_glass && live {
        let (gain, lift) = if pal.dark { (1.04, 0.025) } else { (1.02, 0.04) };
        let bg_lifted = Color {
            r: (bg.r * gain + lift).clamp(0.0, 1.0),
            g: (bg.g * gain + lift).clamp(0.0, 1.0),
            b: (bg.b * gain + lift).clamp(0.0, 1.0),
            a: 1.0,
        };
        let high_tint = ((pal.tint.0.a - 0.62).max(0.0) / 0.33).clamp(0.0, 1.0);
        let mult = LG_TINT_ALPHA_PILL + (1.0 - LG_TINT_ALPHA_PILL) * high_tint;
        (bg_lifted, mult)
    } else {
        (bg, 1.0)
    };
    let tint_rgb = pal.tint.0.mix(pal.tint.1, 0.5);
    let tint_a = ((pal.tint.0.a + pal.tint.1.a) * 0.5 * tint_mult).clamp(0.0, 1.0);
    let eff_r = (tint_rgb.r * tint_a + bg_eff.r * (1.0 - tint_a)).clamp(0.0, 1.0);
    let eff_g = (tint_rgb.g * tint_a + bg_eff.g * (1.0 - tint_a)).clamp(0.0, 1.0);
    let eff_b = (tint_rgb.b * tint_a + bg_eff.b * (1.0 - tint_a)).clamp(0.0, 1.0);
    0.2126 * eff_r + 0.7152 * eff_g + 0.0722 * eff_b
}

/// Blend foreground tokens between dark-glass (light text) and light-glass (warm espresso-brown text), preserving glass tint/rim/solid.
pub fn adapted_palette(base: &Palette, fg_light: f32) -> Palette {
    let t = fg_light.clamp(0.0, 1.0);
    let light_fg = Palette::new(true, base.accent, 0.62);
    let base_dark_fg = Palette::new(false, base.accent, 0.62);
    // Warm espresso-brown ink palette for bright backgrounds (softer and easier on the eyes than cold pure black).
    let warm_ink = rgb(0x2c221d);
    let warm_mid = rgb(0x3a2c25);
    let dark_fg = Palette {
        text: warm_ink,
        dim: warm_mid.alpha(0.74),
        faint: rgb(0x47362d).alpha(0.56),
        line: warm_mid.alpha(0.12),
        track: warm_mid.alpha(0.11),
        card: warm_ink.alpha(base_dark_fg.card.a),
        well: warm_ink.alpha(base_dark_fg.well.a),
        raised: warm_ink.alpha(base_dark_fg.raised.a),
        glow: warm_ink.alpha(base_dark_fg.glow.a),
        ..base_dark_fg
    };
    Palette {
        dark: t >= 0.5,
        text: dark_fg.text.mix(light_fg.text, t),
        dim: dark_fg.dim.mix(light_fg.dim, t),
        faint: dark_fg.faint.mix(light_fg.faint, t),
        card: dark_fg.card.mix(light_fg.card, t),
        track: dark_fg.track.mix(light_fg.track, t),
        well: dark_fg.well.mix(light_fg.well, t),
        raised: dark_fg.raised.mix(light_fg.raised, t),
        glow: dark_fg.glow.mix(light_fg.glow, t),
        line: dark_fg.line.mix(light_fg.line, t),
        accent: dark_fg.accent.mix(light_fg.accent, t),
        on_accent: dark_fg.on_accent.mix(light_fg.on_accent, t),
        good: dark_fg.good.mix(light_fg.good, t),
        warn: dark_fg.warn.mix(light_fg.warn, t),
        bad: dark_fg.bad.mix(light_fg.bad, t),
        ..*base
    }
}

/// Darken pastel album/accent colors when `fg_light < 1.0` so EQ bars & progress stay legible on bright backgrounds.
pub fn adaptive_music_color(col: Color, fg_light: f32) -> Color {
    let t = fg_light.clamp(0.0, 1.0);
    if t >= 0.999 {
        return col;
    }
    let ref_bg = rgb(0xf0f0f4);
    let (h, s, mut l) = col.hsl();
    let mut dark_col = col;
    for _ in 0..16 {
        if dark_col.contrast(ref_bg) >= ADAPTIVE_ACCENT_MIN_CONTRAST {
            break;
        }
        l = (l * 0.85).max(0.14);
        dark_col = Color::from_hsl(h, s, l);
    }
    dark_col.mix(col, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_prevents_flicker_in_gray_deadband_and_requires_debounce() {
        let t0 = Instant::now();
        let mut a = PillAdapt::new(true);
        // Deadband oscillation 0.48 <-> 0.54 must never flip.
        for i in 0..20 {
            let luma = if i % 2 == 0 { 0.48 } else { 0.54 };
            assert!(!a.feed(luma, t0 + Duration::from_millis(i * 100)));
            assert!(a.target_light);
        }
        // Brief bright spike (100ms < 150ms) then back to 0.50 must not flip.
        assert!(!a.feed(0.65, t0 + Duration::from_millis(3000)));
        assert!(!a.feed(0.65, t0 + Duration::from_millis(3100)));
        assert!(!a.feed(0.50, t0 + Duration::from_millis(3120)));
        assert!(a.target_light);

        // Sustained bright >= 150ms flips to dark foreground (false).
        assert!(!a.feed(0.65, t0 + Duration::from_millis(4000)));
        assert!(a.feed(0.65, t0 + Duration::from_millis(4160)));
        assert!(!a.target_light);

        // Returning into deadband (0.45) does not flip back; must be <= 0.42 for >= 150ms.
        assert!(!a.feed(0.45, t0 + Duration::from_millis(4500)));
        assert!(!a.target_light);
        assert!(!a.feed(0.38, t0 + Duration::from_millis(5000)));
        assert!(a.feed(0.38, t0 + Duration::from_millis(5160)));
        assert!(a.target_light);
    }

    #[test]
    fn effective_luma_composites_liquid_glass_tint_over_white_and_black() {
        let pal = Palette::new(true, rgb(0x7aa2f7), 0.62);
        let l_white = effective_luma(Color::WHITE, &pal, true, true);
        let l_dark = effective_luma(rgb(0x202020), &pal, true, true);
        assert!(l_white >= ADAPTIVE_TO_DARK_L, "white bg luma {l_white} must be >= {ADAPTIVE_TO_DARK_L}");
        assert!(l_dark <= ADAPTIVE_TO_LIGHT_L, "dark bg luma {l_dark} must be <= {ADAPTIVE_TO_LIGHT_L}");
    }

    #[test]
    fn adaptive_music_color_darkens_pastel_on_bright_bg_while_preserving_hue() {
        let pastel = rgb(0xa8f0ff);
        let (h0, _, _) = pastel.hsl();
        let adapted = adaptive_music_color(pastel, 0.0);
        let contrast = adapted.contrast(rgb(0xf0f0f4));
        assert!(contrast >= ADAPTIVE_ACCENT_MIN_CONTRAST, "contrast {contrast} < {ADAPTIVE_ACCENT_MIN_CONTRAST}");
        let (h1, _, _) = adapted.hsl();
        let dh = ((h1 - h0 + 540.0) % 360.0 - 180.0).abs();
        assert!(dh < 5.0, "hue drift {dh} >= 5 deg");
    }

    #[test]
    fn fg_light_transition_is_dt_independent_and_settles() {
        let run = |hz: u32, total_ms: u32| {
            let mut a = PillAdapt::new(true);
            a.target_light = false;
            let dt = 1.0 / hz as f32;
            let steps = (total_ms as f32 / 1000.0 * hz as f32).round() as u32;
            for _ in 0..steps {
                a.advance(dt, false);
            }
            a
        };
        let a60 = run(60, 150);
        let a144 = run(144, 150);
        assert!((a60.fg_light - a144.fg_light).abs() < 0.01, "60Hz={} vs 144Hz={}", a60.fg_light, a144.fg_light);

        let settled = run(144, 1000);
        assert!(!settled.is_animating(), "must settle within 1000ms, fg_light={}", settled.fg_light);
        assert_eq!(settled.fg_light, 0.0);
    }
}
