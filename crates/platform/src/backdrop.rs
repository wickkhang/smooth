//! Lightweight desktop perimeter & wallpaper backdrop sampler for Adaptive Dynamic Island text/icon contrast.
use crate::Post;
use smooth_core::color::Color;
use std::sync::mpsc::{sync_channel, SyncSender};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HALFTONE, HDC, SRCCOPY,
};

// === ADAPTIVE PILL BACKDROP SAMPLING ===
pub const ADAPTIVE_GRID_W: u32 = 8; // 8x2 = 16 samples per pill
pub const ADAPTIVE_GRID_H: u32 = 2;

#[derive(Clone, Copy, Debug)]
pub struct SampleReq {
    pub monitor: isize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub monitor: isize,
    pub rgb: Color,
}

fn trimmed_median_color(mut pixels: Vec<(f32, Color)>) -> Color {
    if pixels.is_empty() {
        return Color::BLACK;
    }
    pixels.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n = pixels.len();
    let (lo, hi) = if n >= 8 { (n / 4, n - n / 4) } else { (0, n) };
    let count = (hi - lo).max(1) as f32;
    let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
    for (_, c) in &pixels[lo..hi] {
        r += c.r;
        g += c.g;
        b += c.b;
    }
    Color { r: (r / count).clamp(0.0, 1.0), g: (g / count).clamp(0.0, 1.0), b: (b / count).clamp(0.0, 1.0), a: 1.0 }
}

fn sample_region_gdi(dc_screen: HDC, dc_mem: HDC, bits: *const u8, req: SampleReq) -> Option<Color> {
    if req.w <= 0 || req.h <= 0 || bits.is_null() {
        return None;
    }
    unsafe {
        let _ = SetStretchBltMode(dc_mem, HALFTONE);
        let _ = SetBrushOrgEx(dc_mem, 0, 0, None);
        // SRCCOPY without CAPTUREBLT: reads desktop behind perimeter without WDA_EXCLUDEFROMCAPTURE.
        let ok = StretchBlt(dc_mem, 0, 0, ADAPTIVE_GRID_W as i32, ADAPTIVE_GRID_H as i32, Some(dc_screen), req.x, req.y, req.w, req.h, SRCCOPY).as_bool();
        if !ok {
            return None;
        }
        let count = (ADAPTIVE_GRID_W * ADAPTIVE_GRID_H) as usize;
        let buf = std::slice::from_raw_parts(bits, count * 4);
        let mut pixels = Vec::with_capacity(count);
        // CreateDIBSection 32-bit is BGRA byte order: b=0, g=1, r=2.
        for px in buf.chunks_exact(4) {
            let b = px[0] as f32 / 255.0;
            let g = px[1] as f32 / 255.0;
            let r = px[2] as f32 / 255.0;
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            pixels.push((luma, Color { r, g, b, a: 1.0 }));
        }
        Some(trimmed_median_color(pixels))
    }
}

/// Start the backdrop sampling worker thread (0% CPU while idle; bounded `sync_channel(1)`).
pub fn start(post: Post<Vec<Sample>>) -> SyncSender<Vec<SampleReq>> {
    let (tx, rx) = sync_channel::<Vec<SampleReq>>(1);
    crate::util::thread("backdrop", move || unsafe {
        let dc_mem = CreateCompatibleDC(None);
        if dc_mem.is_invalid() {
            return;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ADAPTIVE_GRID_W as i32,
            biHeight: -(ADAPTIVE_GRID_H as i32), // top-down 32-bit BGRA DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(dc_mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc_mem);
            return;
        };
        if hbmp.is_invalid() || bits.is_null() {
            let _ = DeleteDC(dc_mem);
            return;
        }
        let old = SelectObject(dc_mem, hbmp.into());

        while let Ok(reqs) = rx.recv() {
            if reqs.is_empty() {
                continue;
            }
            let dc_screen = GetDC(None);
            if dc_screen.is_invalid() {
                continue;
            }
            let mut out = Vec::with_capacity(reqs.len());
            for req in reqs {
                if let Some(rgb) = sample_region_gdi(dc_screen, dc_mem, bits.cast::<u8>(), req) {
                    out.push(Sample { monitor: req.monitor, rgb });
                }
            }
            let _ = ReleaseDC(None, dc_screen);
            if !out.is_empty() {
                post(out);
            }
        }

        let _ = SelectObject(dc_mem, old);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(dc_mem);
    });
    tx
}

/// Sample an 8x2 grid directly from an in-RAM BGRA wallpaper bitmap (0 GDI calls).
pub fn sample_bitmap_region(w: u32, h: u32, bgra: &[u8], rx: u32, ry: u32, rw: u32, rh: u32) -> Color {
    if w == 0 || h == 0 || bgra.len() < (w as usize * h as usize * 4) {
        return Color::BLACK;
    }
    let rx = rx.min(w - 1);
    let ry = ry.min(h - 1);
    let rw = rw.max(1).min(w - rx);
    let rh = rh.max(1).min(h - ry);
    let mut pixels = Vec::with_capacity((ADAPTIVE_GRID_W * ADAPTIVE_GRID_H) as usize);
    for gy in 0..ADAPTIVE_GRID_H {
        let py = (ry + ((gy * 2 + 1) * rh) / (ADAPTIVE_GRID_H * 2)).min(h - 1);
        for gx in 0..ADAPTIVE_GRID_W {
            let px = (rx + ((gx * 2 + 1) * rw) / (ADAPTIVE_GRID_W * 2)).min(w - 1);
            let idx = ((py as usize) * (w as usize) + (px as usize)) * 4;
            let b = bgra[idx] as f32 / 255.0;
            let g = bgra[idx + 1] as f32 / 255.0;
            let r = bgra[idx + 2] as f32 / 255.0;
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            pixels.push((luma, Color { r, g, b, a: 1.0 }));
        }
    }
    trimmed_median_color(pixels)
}
