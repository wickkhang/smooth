//! Track-change visual transition: Organic Shimmer (Step 1) + Dot-Noise Image Resolve (Step 2).
use smooth_compose::Bitmap;
use smooth_core::color::Color;
use smooth_platform::image::Pixels;
use std::rc::Rc;
use std::time::Instant;

// === TRACK TRANSITION TUNING ===
pub const TIME_SCALE: f32 = 1.0; // 0.25 để soi slow-motion
pub const TOTAL_MS: f32 = 1050.0;
pub const ARTWORK_WAIT_MAX_MS: f32 = 220.0;

// A. Organic Shimmer
pub const SHIMMER_W: u32 = 96;
pub const SHIMMER_H: u32 = 16;
pub const WARP_AMP: f32 = 0.42;
pub const SHIMMER_ENV_IN_MS: f32 = 140.0;
pub const SHIMMER_ENV_OUT_MS: f32 = 300.0;
pub const SHIMMER_BODY_OPACITY: f32 = 0.16; // [0.12..0.22]
pub const SHIMMER_BLOOM_WIDTHS: [(f32, f32); 3] = [(9.0, 0.11), (5.5, 0.17), (3.0, 0.24)];
pub const SHIMMER_RIM_WIDTH: f32 = 1.25;
pub const SHIMMER_RIM_INSET: f32 = 0.6;
pub const SHIMMER_RIM_OPACITY: f32 = 0.72;
pub const SHIMMER_RGB_SHIFT: f32 = 0.045;

// B. Dot-Noise Image Resolve
pub const DOT_PITCH: f32 = 2.0; // 15x15 chấm cho cover 30x30 DIP
pub const DOT_SIZE: f32 = 1.45;
pub const CONTENT_DOT_PITCH: f32 = 2.1; // lưới chấm dày phủ toàn bộ Dynamic Island
pub const CONTENT_DOT_SIZE: f32 = 1.65;
pub const CONTENT_DOT_OPACITY: f32 = 1.0;
pub const DOT_GRID_SAMPLE: u32 = 16; // downsample 16x16 từ Pixels::shrink
pub const PHASE_WAKE_END: f32 = 0.20;
pub const PHASE_BREATHE_END: f32 = 0.42;
pub const COVER_BLUR_MAX_PX: f32 = 4.5;
pub const COVER_SCALE_START: f32 = 1.04;

// C. Text Blur Swap
pub const TEXT_BLUR_MAX_PX: f32 = 3.5;
pub const TEXT_OLD_END: f32 = 0.36;
pub const TEXT_NEW_START: f32 = 0.22;
pub const TEXT_NEW_END: f32 = 0.72;
pub const TEXT_ARTIST_DELAY_MS: f32 = 45.0;
pub const TEXT_OLD_DY_PX: f32 = -3.0;
pub const TEXT_NEW_DY_PX: f32 = 4.0;

const HUE_OFFSETS: [f32; 3] = [-16.0, 0.0, 18.0];

fn normalize_shimmer_stop(c: Color, neutral_ok: bool) -> Color {
    let (h, s, l) = c.hsl();
    if neutral_ok && s < 0.08 {
        return Color::from_hsl(h, s.min(0.08), l.clamp(0.56, 0.82)).alpha(1.0);
    }
    Color::from_hsl(h, s.clamp(0.28, 0.85), l.clamp(0.50, 0.78)).alpha(1.0)
}

/// Build a 3-stop analogous palette purely from `accent` (or `fallback`) without injecting hardcoded pink/cyan.
pub fn build_palette(accent: Option<Color>, fallback: Color) -> [Color; 3] {
    let base = accent.unwrap_or(fallback);
    let (h, s, l) = base.hsl();
    let sc = s.clamp(0.34, 0.78);
    let lc = l.clamp(0.54, 0.74);
    [
        Color::from_hsl((h + HUE_OFFSETS[0]).rem_euclid(360.0), sc, (lc + 0.04).min(0.80)).alpha(1.0),
        Color::from_hsl(h.rem_euclid(360.0), sc, lc).alpha(1.0),
        Color::from_hsl((h + HUE_OFFSETS[2]).rem_euclid(360.0), (sc * 0.95).clamp(0.30, 0.80), (lc - 0.03).max(0.48)).alpha(1.0),
    ]
}

/// Extract a 3-stop palette directly from the album cover's `16×16` pixel grid so transition colors
/// genuinely reflect the cover artwork's own colors (falling back to subtle monochrome tones for B&W covers).
pub fn extract_cover_palette(grid: &[Color; 256], accent: Option<Color>, fallback: Color) -> [Color; 3] {
    const BUCKETS: usize = 24;
    let mut w = [0.0f32; BUCKETS];
    let mut sum = [(0.0f32, 0.0f32, 0.0f32); BUCKETS];
    let mut avg_rgb = (0.0f32, 0.0f32, 0.0f32);
    let mut opaque_n = 0.0f32;

    for &c in grid {
        if c.a < 0.5 {
            continue;
        }
        opaque_n += 1.0;
        avg_rgb.0 += c.r;
        avg_rgb.1 += c.g;
        avg_rgb.2 += c.b;
        let (h, s, l) = c.hsl();
        let lum_w = (1.0 - (2.0 * l - 1.0).abs()).powf(0.6);
        let k = s.powf(0.85) * lum_w;
        if s < 0.12 || k < 0.05 {
            continue;
        }
        let b = ((h / (360.0 / BUCKETS as f32)) as usize) % BUCKETS;
        w[b] += k;
        sum[b].0 += c.r * k;
        sum[b].1 += c.g * k;
        sum[b].2 += c.b * k;
    }

    if opaque_n <= 0.0 {
        return build_palette(accent, fallback);
    }

    // Collect candidate chromatic buckets sorted by visual weight descending.
    let mut cands: Vec<(f32, f32, Color)> = (0..BUCKETS)
        .filter(|&i| w[i] > 0.15)
        .map(|i| {
            let c = Color { r: sum[i].0 / w[i], g: sum[i].1 / w[i], b: sum[i].2 / w[i], a: 1.0 };
            let (h, _, _) = c.hsl();
            (w[i], h, c)
        })
        .collect();
    cands.sort_by(|a, b| b.0.total_cmp(&a.0));

    let hue_dist = |a: f32, b: f32| {
        let d = (a - b).abs();
        d.min(360.0 - d)
    };

    let mut picked: Vec<(f32, Color)> = Vec::with_capacity(3);
    for min_sep in [32.0f32, 18.0f32] {
        for &(_, h, c) in &cands {
            if picked.len() >= 3 {
                break;
            }
            if picked.iter().all(|&(ph, _)| hue_dist(h, ph) >= min_sep) {
                picked.push((h, normalize_shimmer_stop(c, false)));
            }
        }
        if picked.len() >= 3 {
            break;
        }
    }

    match picked.len() {
        3 => [picked[0].1, picked[1].1, picked[2].1],
        2 => {
            let mid = normalize_shimmer_stop(picked[0].1.mix(picked[1].1, 0.5), false);
            [picked[0].1, mid, picked[1].1]
        }
        1 => {
            // Single chromatic hue on cover: create 3 cohesive tonal variations of that exact cover hue.
            let (h, s, l) = picked[0].1.hsl();
            [
                Color::from_hsl((h - 10.0).rem_euclid(360.0), (s * 0.90).clamp(0.25, 0.85), (l + 0.08).min(0.82)).alpha(1.0),
                picked[0].1,
                Color::from_hsl((h + 12.0).rem_euclid(360.0), s.clamp(0.28, 0.85), (l - 0.07).max(0.46)).alpha(1.0),
            ]
        }
        _ => {
            // Monochrome / B&W album cover: keep a clean silver/warm-neutral palette from the cover itself.
            let avg = Color { r: avg_rgb.0 / opaque_n, g: avg_rgb.1 / opaque_n, b: avg_rgb.2 / opaque_n, a: 1.0 };
            let (h, s, _) = avg.hsl();
            let s = s.min(0.10);
            [
                Color::from_hsl(h, s, 0.62).alpha(1.0),
                Color::from_hsl(h, s, 0.78).alpha(1.0),
                Color::from_hsl(h, s, 0.52).alpha(1.0),
            ]
        }
    }
}

/// Downsample cover artwork to a `16×16` un-premultiplied RGB grid using `Pixels::shrink(16, 16)`.
pub fn sample_cover_16(p: &Pixels) -> [Color; 256] {
    let mut out = [Color::BLACK; 256];
    if p.w == 0 || p.h == 0 || p.bgra.len() < 4 {
        return out;
    }
    let s = p.shrink(DOT_GRID_SAMPLE, DOT_GRID_SAMPLE);
    for y in 0..DOT_GRID_SAMPLE {
        let sy = (y * s.h / DOT_GRID_SAMPLE).min(s.h.saturating_sub(1));
        for x in 0..DOT_GRID_SAMPLE {
            let sx = (x * s.w / DOT_GRID_SAMPLE).min(s.w.saturating_sub(1));
            let i = ((sy * s.w + sx) * 4) as usize;
            let (b, g, r, a) = (s.bgra[i], s.bgra[i + 1], s.bgra[i + 2], s.bgra[i + 3]);
            out[(y * DOT_GRID_SAMPLE + x) as usize] = if a == 0 {
                Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }
            } else {
                let af = a as f32 / 255.0;
                Color {
                    r: (r as f32 / a as f32).clamp(0.0, 1.0),
                    g: (g as f32 / a as f32).clamp(0.0, 1.0),
                    b: (b as f32 / a as f32).clamp(0.0, 1.0),
                    a: af,
                }
            };
        }
    }
    out
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Smooth fade-in (`140ms`) and fade-out (`300ms`) envelope over `TOTAL_MS`.
pub fn shimmer_envelope(elapsed_ms: f32) -> f32 {
    if elapsed_ms <= 0.0 || elapsed_ms >= TOTAL_MS {
        return 0.0;
    }
    let fade_in = smoothstep(elapsed_ms / SHIMMER_ENV_IN_MS);
    let fade_out = smoothstep((TOTAL_MS - elapsed_ms) / SHIMMER_ENV_OUT_MS);
    fade_in * fade_out
}

/// Evaluate 1D cubic Bézier timing curve `cubic-bezier(x1, y1, x2, y2)` at progress `t in [0, 1]`.
pub fn cubic_bezier(t: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let sample = |u: f32, p1: f32, p2: f32| {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
    };
    let deriv = |u: f32, p1: f32, p2: f32| {
        let inv = 1.0 - u;
        3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
    };
    let mut u = t;
    for _ in 0..6 {
        let err = sample(u, x1, x2) - t;
        if err.abs() < 1e-5 {
            break;
        }
        let d = deriv(u, x1, x2);
        if d.abs() < 1e-6 {
            break;
        }
        u = (u - err / d).clamp(0.0, 1.0);
    }
    if (sample(u, x1, x2) - t).abs() > 1e-4 {
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..16 {
            u = 0.5 * (lo + hi);
            if sample(u, x1, x2) < t {
                lo = u;
            } else {
                hi = u;
            }
        }
    }
    sample(u, y1, y2).clamp(0.0, 1.0)
}

#[inline]
fn hash2(ix: i32, iy: i32) -> f32 {
    let mut n = ix.wrapping_mul(374_761_393).wrapping_add(iy.wrapping_mul(668_265_263));
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    ((n ^ (n >> 16)) as u32) as f32 / u32::MAX as f32
}

#[inline]
fn value_noise_2d(x: f32, y: f32) -> f32 {
    let fx0 = x.floor();
    let fy0 = y.floor();
    let ix = fx0 as i32;
    let iy = fy0 as i32;
    let ux = smoothstep(x - fx0);
    let uy = smoothstep(y - fy0);
    let v00 = hash2(ix, iy);
    let v10 = hash2(ix + 1, iy);
    let v01 = hash2(ix, iy + 1);
    let v11 = hash2(ix + 1, iy + 1);
    let a = v00 + (v10 - v00) * ux;
    let b = v01 + (v11 - v01) * ux;
    a + (b - a) * uy
}

#[inline]
fn sample_palette(pal: &[Color; 3], k: f32) -> Color {
    let k = k.clamp(0.0, 1.0);
    if k <= 0.5 {
        pal[0].mix(pal[1], k * 2.0)
    } else {
        pal[1].mix(pal[2], (k - 0.5) * 2.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverPhase {
    Wake,
    Breathe,
    Resolve,
}

#[derive(Clone, Copy, Debug)]
pub struct CoverTxFrame {
    #[allow(dead_code)]
    pub phase: CoverPhase,
    pub wake_p: f32,
    #[allow(dead_code)]
    pub resolve_p: f32,
    pub dot_resolve_p: f32,
    pub old_alpha: f32,
    pub old_blur: f32,
    pub new_alpha: f32,
    pub new_blur: f32,
    pub new_scale: f32,
    pub time_s: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct TextSlotFrame {
    pub old_alpha: f32,
    pub old_blur: f32,
    pub old_dy: f32,
    pub new_alpha: f32,
    pub new_blur: f32,
    pub new_dy: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct TextTxFrame {
    pub title: TextSlotFrame,
    pub artist: TextSlotFrame,
}

/// Active state for an in-flight track-change transition.
pub struct TrackTx {
    dir: i8,
    last_real: Instant,
    elapsed_ms: f32,
    wall_ms: f32,
    breathe_wait_ms: f32,
    old_title: String,
    old_artist: String,
    old_cover: Option<Rc<Bitmap>>,
    new_cover_ready: bool,
    new_cover_16: Option<[Color; 256]>,
    palette: [Color; 3],
}

impl TrackTx {
    pub fn start(
        old_title: String,
        old_artist: String,
        old_cover: Option<Rc<Bitmap>>,
        new_cover: Option<(&Pixels, Option<Color>)>,
        fallback: Color,
        dir: i8,
        now: Instant,
    ) -> Self {
        let (new_cover_ready, new_cover_16, palette) = match new_cover {
            Some((p, accent)) => {
                let grid = sample_cover_16(p);
                let pal = extract_cover_palette(&grid, accent, fallback);
                (true, Some(grid), pal)
            }
            None => (false, None, build_palette(None, fallback)),
        };
        Self {
            dir: if dir < 0 { -1 } else { 1 },
            last_real: now,
            elapsed_ms: 0.0,
            wall_ms: 0.0,
            breathe_wait_ms: 0.0,
            old_title,
            old_artist,
            old_cover,
            new_cover_ready,
            new_cover_16,
            palette,
        }
    }

    /// Seamlessly restart on rapid skip without queuing:
    /// preserves breathing rhythm when in Wake/Breathe, resets Resolve phase.
    #[allow(clippy::too_many_arguments)]
    pub fn interrupt(
        &mut self,
        cur_title: String,
        cur_artist: String,
        cur_cover: Option<Rc<Bitmap>>,
        new_cover: Option<(&Pixels, Option<Color>)>,
        fallback: Color,
        dir: i8,
        now: Instant,
    ) {
        self.dir = if dir < 0 { -1 } else { 1 };
        self.last_real = now;
        self.old_title = cur_title;
        self.old_artist = cur_artist;
        self.old_cover = cur_cover;
        self.breathe_wait_ms = 0.0;
        let wake_end = TOTAL_MS * PHASE_WAKE_END;
        let breathe_end = TOTAL_MS * PHASE_BREATHE_END;
        if self.elapsed_ms >= breathe_end {
            self.elapsed_ms = wake_end * 0.5;
        } else {
            self.elapsed_ms = self.elapsed_ms.min(wake_end);
        }
        match new_cover {
            Some((p, accent)) => {
                let grid = sample_cover_16(p);
                self.new_cover_ready = true;
                self.palette = extract_cover_palette(&grid, accent, fallback);
                self.new_cover_16 = Some(grid);
            }
            None => {
                self.new_cover_ready = false;
                self.new_cover_16 = None;
                self.palette = build_palette(None, fallback);
            }
        }
    }

    /// Supply cover artwork that arrived after track metadata.
    pub fn on_artwork_ready(&mut self, p: &Pixels, accent: Option<Color>, fallback: Color) {
        let grid = sample_cover_16(p);
        self.new_cover_ready = true;
        self.palette = extract_cover_palette(&grid, accent, fallback);
        self.new_cover_16 = Some(grid);
    }

    pub fn old_cover(&self) -> Option<&Bitmap> {
        self.old_cover.as_deref()
    }
    pub fn old_title(&self) -> &str {
        &self.old_title
    }
    pub fn old_artist(&self) -> &str {
        &self.old_artist
    }

    /// Evaluate Text Blur Swap parameters for title and artist (staggered by `TEXT_ARTIST_DELAY_MS`).
    pub fn text_frame(&self) -> TextTxFrame {
        let eval = |elapsed_ms: f32| -> TextSlotFrame {
            let t = (elapsed_ms / TOTAL_MS).clamp(0.0, 1.0);
            let p_old = smoothstep(t / TEXT_OLD_END);
            let old_alpha = if t >= TEXT_OLD_END { 0.0 } else { (1.0 - p_old).clamp(0.0, 1.0) };
            let old_blur = TEXT_BLUR_MAX_PX * p_old;
            let old_dy = TEXT_OLD_DY_PX * p_old;

            let raw_new = ((t - TEXT_NEW_START) / (TEXT_NEW_END - TEXT_NEW_START)).clamp(0.0, 1.0);
            let p_new = cubic_bezier(raw_new, 0.16, 1.0, 0.3, 1.0);
            let new_alpha = if t <= TEXT_NEW_START { 0.0 } else { p_new.clamp(0.0, 1.0) };
            let new_blur = TEXT_BLUR_MAX_PX * (1.0 - p_new);
            let new_dy = TEXT_NEW_DY_PX * (1.0 - p_new);
            TextSlotFrame { old_alpha, old_blur, old_dy, new_alpha, new_blur, new_dy }
        };
        TextTxFrame {
            title: eval(self.elapsed_ms),
            artist: eval((self.elapsed_ms - TEXT_ARTIST_DELAY_MS).max(0.0)),
        }
    }

    /// Advance animation clock with `TIME_SCALE` and `speed_k` (`Motion::k()`). Holds in `Breathe` up to `ARTWORK_WAIT_MAX_MS`
    /// while `!new_cover_ready`. Returns `true` when finished.
    pub fn advance(&mut self, now: Instant, speed_k: f32) -> bool {
        let dt_ms = (now.saturating_duration_since(self.last_real).as_secs_f32() * 1000.0).min(50.0) * TIME_SCALE * speed_k.max(0.1);
        self.last_real = now;
        self.wall_ms += dt_ms;

        let wake_end_ms = TOTAL_MS * PHASE_WAKE_END;
        let breathe_end_ms = TOTAL_MS * PHASE_BREATHE_END;
        if !self.new_cover_ready && self.elapsed_ms >= wake_end_ms && self.breathe_wait_ms < ARTWORK_WAIT_MAX_MS {
            let remaining = (ARTWORK_WAIT_MAX_MS - self.breathe_wait_ms).max(0.0);
            let hold = dt_ms.min(remaining);
            self.breathe_wait_ms += hold;
            let leftover = dt_ms - hold;
            self.elapsed_ms = (self.elapsed_ms + hold * 0.25).min(breathe_end_ms - 1.0) + leftover;
        } else {
            self.elapsed_ms += dt_ms;
        }
        self.elapsed_ms >= TOTAL_MS
    }

    /// Evaluate current Cover Art resolve parameters for Wake / Breathe / Resolve.
    pub fn cover_frame(&self) -> CoverTxFrame {
        let t = (self.elapsed_ms / TOTAL_MS).clamp(0.0, 1.0);
        let time_s = self.wall_ms * 0.001;
        if t <= PHASE_WAKE_END {
            let wake_p = smoothstep(t / PHASE_WAKE_END);
            CoverTxFrame {
                phase: CoverPhase::Wake,
                wake_p,
                resolve_p: 0.0,
                dot_resolve_p: 0.0,
                old_alpha: (1.0 - 0.85 * wake_p).clamp(0.0, 1.0),
                old_blur: 2.2 * wake_p,
                new_alpha: 0.0,
                new_blur: COVER_BLUR_MAX_PX,
                new_scale: COVER_SCALE_START,
                time_s,
            }
        } else if t <= PHASE_BREATHE_END {
            let breathe_p = smoothstep((t - PHASE_WAKE_END) / (PHASE_BREATHE_END - PHASE_WAKE_END));
            CoverTxFrame {
                phase: CoverPhase::Breathe,
                wake_p: 1.0,
                resolve_p: 0.0,
                dot_resolve_p: 0.0,
                old_alpha: (0.15 * (1.0 - breathe_p)).clamp(0.0, 1.0),
                old_blur: 2.2 + 1.3 * breathe_p,
                new_alpha: 0.18 * breathe_p,
                new_blur: COVER_BLUR_MAX_PX,
                new_scale: COVER_SCALE_START,
                time_s,
            }
        } else {
            let raw_r = ((t - PHASE_BREATHE_END) / (1.0 - PHASE_BREATHE_END)).clamp(0.0, 1.0);
            let resolve_p = cubic_bezier(raw_r, 0.16, 1.0, 0.3, 1.0);
            let dot_resolve_p = smoothstep(raw_r);
            CoverTxFrame {
                phase: CoverPhase::Resolve,
                wake_p: 1.0,
                resolve_p,
                dot_resolve_p,
                old_alpha: 0.0,
                old_blur: 0.0,
                new_alpha: (0.18 + 0.82 * resolve_p).clamp(0.0, 1.0),
                new_blur: COVER_BLUR_MAX_PX * (1.0 - resolve_p),
                new_scale: 1.0 + (COVER_SCALE_START - 1.0) * (1.0 - resolve_p),
                time_s,
            }
        }
    }

    /// Compute the dot color at grid cell `(gx, gy)` for the Cover Art Dot-Noise Image Resolve overlay.
    pub fn dot_color(&self, frame: &CoverTxFrame, gx: u32, gy: u32, cols: u32, rows: u32) -> Option<Color> {
        let h1 = hash2(gx as i32 + 17, gy as i32 + 31);
        let h2 = hash2(gx as i32 * 3 + 7, gy as i32 * 5 + 13);
        let u = (gx as f32 + 0.5) / cols.max(1) as f32;
        let v = (gy as f32 + 0.5) / rows.max(1) as f32;
        let sweep = if self.dir >= 0 { u } else { 1.0 - u };

        let wake_in = smoothstep((frame.wake_p - h1 * 0.45) / 0.45);
        let out_thr = h1 * 0.50 + sweep * 0.25;
        let resolve_out = 1.0 - smoothstep((frame.dot_resolve_p - out_thr * 0.72) / 0.42);

        let dist = (u - 0.5).hypot(v - 0.5) * 2.0;
        let breath = 0.5 + 0.5 * (frame.time_s * 6.5 - dist * 3.2 + h1 * 1.4).sin();
        let tw = 0.5 + 0.5 * (frame.time_s * (8.5 + h2 * 7.5) + h1 * std::f32::consts::TAU).sin();
        let energy = wake_in * resolve_out * (0.62 + 0.25 * breath + 0.13 * tw);
        if energy < 0.02 {
            return None;
        }

        let pal_col = sample_palette(&self.palette, (h1 * 0.6 + sweep * 0.4).clamp(0.0, 1.0));
        let base = if let Some(grid) = &self.new_cover_16 {
            let sx = ((gx * DOT_GRID_SAMPLE) / cols.max(1)).min(DOT_GRID_SAMPLE - 1);
            let sy = ((gy * DOT_GRID_SAMPLE) / rows.max(1)).min(DOT_GRID_SAMPLE - 1);
            let sample = grid[(sy * DOT_GRID_SAMPLE + sx) as usize];
            sample.mix(pal_col, 0.45 * (1.0 - frame.dot_resolve_p * 0.7))
        } else {
            pal_col
        };
        let lit = base.mix(Color::WHITE, tw * 0.38 * (1.0 - frame.dot_resolve_p * 0.6));
        Some(lit.alpha(energy.clamp(0.0, 1.0)))
    }

    /// Compute the dot color at grid cell `(gx, gy)` for the interior Dot-Noise storm
    /// sweeping diagonally across the entire music section at the exact speed of Step 1's shimmer wave.
    pub fn content_dot_color(&self, frame: &CoverTxFrame, gx: u32, gy: u32, cols: u32, rows: u32) -> Option<Color> {
        let env = shimmer_envelope(self.elapsed_ms);
        if env <= 0.005 {
            return None;
        }
        let h1 = hash2(gx as i32 + 101, gy as i32 + 53);
        let h2 = hash2(gx as i32 * 7 + 19, gy as i32 * 11 + 29);
        let h3 = hash2(gx as i32 * 13 + 37, gy as i32 * 17 + 71);

        let u = (gx as f32 + 0.5) / cols.max(1) as f32;
        let v = (gy as f32 + 0.5) / rows.max(1) as f32;
        let sweep = if self.dir >= 0 { u } else { 1.0 - u };

        // Exact same sweep timeline & wave centers as Step 1 shimmer_sample, with diagonal slant + random gust jitter.
        let p = (self.elapsed_ms / TOTAL_MS).clamp(0.0, 1.0);
        let c1 = -0.22 + 1.44 * p;
        let c2 = -0.46 + 1.56 * p;
        let diag = (v - 0.5) * 0.22;
        let jitter = (h1 - 0.5) * 0.24;
        let s = sweep + diag + jitter;

        let d1 = (s - c1) / 0.24;
        let d2 = (s - c2) / 0.30;
        let storm = ((-0.5 * d1 * d1).exp() + 0.62 * (-0.5 * d2 * d2).exp()).min(1.0);
        if storm < 0.04 {
            return None;
        }

        // Organic ragged sparsity: thick core, scattered sparks at leading/trailing edges.
        if h3 > storm * 1.45 + 0.12 {
            return None;
        }

        // Soft edge feather so the storm stays nested inside the pill rim across the whole Dynamic Island.
        let right_fade = smoothstep((1.0 - u) / 0.05);
        let left_fade = smoothstep(u / 0.05);
        let vert_fade = smoothstep(v / 0.10) * smoothstep((1.0 - v) / 0.10);
        let mask = right_fade * left_fade * vert_fade;
        if mask <= 0.02 {
            return None;
        }

        // Wide random contrast between soft background dots and bright twinkling hero sparks.
        let tw = 0.5 + 0.5 * (frame.time_s * (7.0 + h2 * 11.0) + h3 * std::f32::consts::TAU).sin();
        let tier = 0.28 + 0.72 * h2.powf(1.35);
        let energy = storm * env * mask * CONTENT_DOT_OPACITY * tier * (0.65 + 0.35 * tw);
        if energy < 0.02 {
            return None;
        }

        let pal_col = sample_palette(&self.palette, ((s - c1) * 1.1 + 0.5 + (h1 - 0.5) * 0.35).clamp(0.0, 1.0));
        // Brighter dots get a stronger crisp pearl/white sparkle core; dimmer dots stay deep accent-tinted.
        let sparkle_white = (tier * tw).powf(1.4) * 0.72;
        let lit = pal_col.mix(Color::WHITE, sparkle_white);
        Some(lit.alpha(energy.clamp(0.0, 1.0)))
    }

    /// Fill premultiplied BGRA8 scratch buffer (`SHIMMER_W * SHIMMER_H * 4`) with an organic
    /// domain-warped dual-Gaussian wave with RGB chromatic phase shift.
    pub fn shimmer_sample(&self, aspect_w: f32, aspect_h: f32, out_bgra: &mut [u8]) {
        let expected = (SHIMMER_W as usize) * (SHIMMER_H as usize) * 4;
        if out_bgra.len() < expected {
            return;
        }
        let env = shimmer_envelope(self.elapsed_ms);
        if env <= 0.0005 {
            out_bgra[..expected].fill(0);
            return;
        }
        let p = (self.elapsed_ms / TOTAL_MS).clamp(0.0, 1.0);
        let t = self.elapsed_ms * 0.001;
        let dir = self.dir as f32;
        let h = aspect_h.max(1.0);
        let w = aspect_w.max(h);

        let c1 = -0.22 + 1.44 * p;
        let sigma1 = 0.24;
        let c2 = -0.46 + 1.56 * p;
        let sigma2 = 0.30;

        let bell = |s: f32| -> f32 {
            let d1 = (s - c1) / sigma1;
            let d2 = (s - c2) / sigma2;
            ((-0.5 * d1 * d1).exp() + 0.58 * (-0.5 * d2 * d2).exp()).min(1.0)
        };
        let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;

        for iy in 0..SHIMMER_H {
            let v = (iy as f32 + 0.5) / SHIMMER_H as f32;
            let py = (v * h) / h;
            let row = (iy * SHIMMER_W) as usize;
            for ix in 0..SHIMMER_W {
                let u = (ix as f32 + 0.5) / SHIMMER_W as f32;
                let px = (u * w / h) * 0.45;

                let n = value_noise_2d(px * 1.8 + t * 0.7 * dir, py * 2.2 - t * 0.5);
                let warp = (0.55 * (px * 2.1 + t * 2.4 * dir).sin()
                    + 0.35 * (py * 3.7 - px * 1.3 - t * 1.9 * dir).cos()
                    + 0.30 * (n * 2.0 - 1.0))
                    * WARP_AMP;

                let s_base = if self.dir >= 0 { u } else { 1.0 - u };
                let s = s_base + warp * 0.32;

                let s_r = s + SHIMMER_RGB_SHIFT;
                let s_g = s;
                let s_b = s - SHIMMER_RGB_SHIFT;

                let er = bell(s_r) * env;
                let eg = bell(s_g) * env;
                let eb = bell(s_b) * env;

                let phase = |sv: f32| ((sv - c1) * 1.15 + 0.5 + 0.18 * warp).clamp(0.0, 1.0);
                let pr = sample_palette(&self.palette, phase(s_r)).r * er;
                let pg = sample_palette(&self.palette, phase(s_g)).g * eg;
                let pb = sample_palette(&self.palette, phase(s_b)).b * eb;
                let a = er.max(eg).max(eb).clamp(0.0, 1.0);

                let idx = (row + ix as usize) * 4;
                out_bgra[idx] = to_u8(pb);
                out_bgra[idx + 1] = to_u8(pg);
                out_bgra[idx + 2] = to_u8(pr);
                out_bgra[idx + 3] = to_u8(a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_core::color::rgb;
    use std::time::Duration;

    #[test]
    fn palette_clamps_extreme_colors_and_keeps_three_stops() {
        let fallback = rgb(0x7aa2f7);
        for accent in [None, Some(rgb(0x000000)), Some(rgb(0xffffff)), Some(rgb(0xff0000)), Some(rgb(0x1db954))] {
            let pal = build_palette(accent, fallback);
            for c in pal {
                assert!((c.a - 1.0).abs() < 1e-5);
                assert!(c.r >= 0.0 && c.r <= 1.0);
                assert!(c.g >= 0.0 && c.g <= 1.0);
                assert!(c.b >= 0.0 && c.b <= 1.0);
                let (_, s, l) = c.hsl();
                assert!(s >= 0.25 && s <= 0.90, "unexpected saturation {s} for {accent:?}");
                assert!(l >= 0.45 && l <= 0.85, "unexpected lightness {l} for {accent:?}");
            }
            assert_ne!(pal[0].hex(), pal[2].hex());
        }
    }

    #[test]
    fn extract_cover_palette_stays_faithful_to_artwork_colors() {
        // Half warm orange-red, half golden yellow: must stay warm (hue < 90° or > 330°), never pink/blue!
        let mut grid = [rgb(0xe04f26); 256];
        for px in &mut grid[128..] {
            *px = rgb(0xf0b429);
        }
        let pal = extract_cover_palette(&grid, None, rgb(0x7aa2f7));
        for c in pal {
            let (h, _, _) = c.hsl();
            assert!(h < 80.0 || h > 330.0, "warm cover should not drift into pink/blue, got hue={h}");
        }
        // Monochrome grayscale cover must stay neutral (low saturation).
        let bw = [rgb(0x505050); 256];
        let bw_pal = extract_cover_palette(&bw, None, rgb(0x7aa2f7));
        for c in bw_pal {
            let (_, s, _) = c.hsl();
            assert!(s <= 0.12, "B&W cover should stay neutral, got sat={s}");
        }
    }

    #[test]
    fn envelope_ramps_smoothly_in_and_out() {
        assert_eq!(shimmer_envelope(0.0), 0.0);
        assert_eq!(shimmer_envelope(TOTAL_MS), 0.0);
        assert!((shimmer_envelope(SHIMMER_ENV_IN_MS * 0.5) - 0.5).abs() < 1e-4);
        assert!((shimmer_envelope(SHIMMER_ENV_IN_MS) - 1.0).abs() < 1e-5);
        assert!((shimmer_envelope(TOTAL_MS - SHIMMER_ENV_OUT_MS) - 1.0).abs() < 1e-5);
        assert!((shimmer_envelope(TOTAL_MS - SHIMMER_ENV_OUT_MS * 0.5) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn cubic_bezier_resolve_curve_is_monotonic_and_fast_out() {
        assert_eq!(cubic_bezier(0.0, 0.16, 1.0, 0.3, 1.0), 0.0);
        assert_eq!(cubic_bezier(1.0, 0.16, 1.0, 0.3, 1.0), 1.0);
        let mut prev = 0.0;
        for i in 1..=20 {
            let t = i as f32 / 20.0;
            let y = cubic_bezier(t, 0.16, 1.0, 0.3, 1.0);
            assert!(y >= prev, "non-monotonic at t={t}: {y} < {prev}");
            prev = y;
        }
        assert!(cubic_bezier(0.5, 0.16, 1.0, 0.3, 1.0) > 0.85);
    }

    #[test]
    fn shimmer_sample_produces_valid_premultiplied_bgra() {
        let now = Instant::now();
        let mut tx = TrackTx::start("Old".into(), "Artist".into(), None, None, rgb(0x7aa2f7), 1, now);
        tx.elapsed_ms = 320.0;
        let mut buf = vec![0u8; (SHIMMER_W * SHIMMER_H * 4) as usize];
        tx.shimmer_sample(340.0, 46.0, &mut buf);
        let mut max_a = 0u8;
        for px in buf.chunks_exact(4) {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            assert!(b <= a && g <= a && r <= a, "invalid premultiplied pixel: {:?}", px);
            max_a = max_a.max(a);
        }
        assert!(max_a > 180, "expected visible shimmer peak, got max_a={max_a}");
    }

    #[test]
    fn cover_resolve_waits_in_breathe_and_resolves_when_ready() {
        let mut now = Instant::now();
        let mut tx = TrackTx::start("Old".into(), "Artist".into(), None, None, rgb(0x7aa2f7), 1, now);
        // Advance into Breathe without artwork.
        for _ in 0..8 {
            now += Duration::from_millis(30);
            assert!(!tx.advance(now, 1.0));
        }
        assert_eq!(tx.cover_frame().phase, CoverPhase::Breathe);
        // Supply artwork; should enter Resolve and finish.
        let px = Pixels { w: 16, h: 16, bgra: [40, 180, 90, 255].repeat(256) };
        tx.on_artwork_ready(&px, Some(rgb(0x1db954)), rgb(0x7aa2f7));
        let mut done = false;
        for _ in 0..50 {
            now += Duration::from_millis(30);
            if tx.advance(now, 1.0) {
                done = true;
                break;
            }
        }
        assert!(done);
        let end = tx.cover_frame();
        assert_eq!(end.phase, CoverPhase::Resolve);
        assert!(end.new_blur < 0.05);
        assert!((end.new_scale - 1.0).abs() < 0.005);
    }

    #[test]
    fn text_frame_staggers_artist_and_blurs_cleanly() {
        let now = Instant::now();
        let mut tx = TrackTx::start("Old Song".into(), "Old Artist".into(), None, None, rgb(0x7aa2f7), 1, now);
        let start = tx.text_frame();
        assert!((start.title.old_alpha - 1.0).abs() < 1e-4);
        assert_eq!(start.title.new_alpha, 0.0);

        tx.elapsed_ms = TOTAL_MS * 0.30;
        let mid = tx.text_frame();
        assert!(mid.title.old_blur > 0.5 && mid.title.old_dy < 0.0);
        assert!(mid.title.new_alpha > mid.artist.new_alpha, "artist should lag title by 45ms");

        tx.elapsed_ms = TOTAL_MS;
        let end = tx.text_frame();
        assert_eq!(end.title.old_alpha, 0.0);
        assert!((end.title.new_alpha - 1.0).abs() < 1e-4);
        assert!(end.title.new_blur < 1e-4 && end.title.new_dy.abs() < 1e-4);
        assert!((end.artist.new_alpha - 1.0).abs() < 1e-4);
    }
}
