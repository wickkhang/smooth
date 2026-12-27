//! Devices shared by the whole process, and surfaces to paint on.
use crate::painter::{Painter, Shared};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::core::*;
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::WinRT::Composition::*;
use windows::UI::Composition::*;
use windows_numerics::{Matrix3x2, Vector2};

pub struct Gfx {
    pub compositor: Compositor,
    pub factory: ID2D1Factory1,
    device: RefCell<ID2D1Device>,
    d3d: RefCell<ID3D11Device>,
    surfaces: CompositionGraphicsDevice,
    pub shared: Rc<Shared>,
    /// Bumped when the graphics device is replaced; every surface must be painted again.
    generation: Cell<u64>,
    pub(crate) lyric_cache: RefCell<LyricCache>, // custom: spotify_lyrics
    pub(crate) blur_scratch: RefCell<BlurScratch>,
    pub(crate) shimmer_cache: RefCell<ShimmerCache>,
}

#[derive(Default)]
pub(crate) struct ShimmerCache {
    pub gen: u64,
    pub size: (u32, u32),
    pub bmp: Option<ID2D1Bitmap1>,
    pub buf: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct BlurScratch {
    pub gen: u64,
    pub dc: Option<ID2D1DeviceContext>,
    pub raw: Option<(u32, u32, ID2D1Bitmap1)>,
    pub out: Option<(u32, u32, ID2D1Bitmap1)>,
    pub dir_blur: Option<ID2D1Effect>,
    pub gauss_blur: Option<ID2D1Effect>,
}

// custom: spotify_lyrics
#[derive(Default)]
pub(crate) struct LyricCache {
    pub gen: u64,
    pub dc: Option<ID2D1DeviceContext>,
    pub glow: std::collections::HashMap<(String, u32, u16, u32, u32), (ID2D1Bitmap1, f32)>,
    pub scratch_a: Option<(u32, u32, ID2D1Bitmap1)>,
    pub scratch_b: Option<(u32, u32, ID2D1Bitmap1)>,
    pub gauss_blur: Option<ID2D1Effect>,
}

/// Painting happens on the processor: a page is a few milliseconds of work, once, and every
/// movement after that belongs to the system compositor. A device on the graphics card paints no
/// faster and costs some 80 MB of driver memory, a dozen threads, and on laptops an awake card.
fn d3d_device() -> Result<ID3D11Device> {
    unsafe {
        let mut dev = None;
        let mut last = Error::empty();
        for kind in [D3D_DRIVER_TYPE_WARP, D3D_DRIVER_TYPE_HARDWARE] {
            match D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None) {
                Ok(()) => break,
                Err(e) => last = e,
            }
        }
        dev.ok_or(last)
    }
}

impl Gfx {
    /// The calling thread needs a dispatcher queue.
    pub fn new() -> Result<Rc<Gfx>> {
        unsafe {
            let compositor = Compositor::new()?;
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d3d = d3d_device()?;
            let device = factory.CreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
            let surfaces = compositor.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&device)?;
            Ok(Rc::new(Gfx { compositor, shared: Rc::new(Shared::new(&factory)?), factory, device: RefCell::new(device), d3d: RefCell::new(d3d), surfaces, generation: Cell::new(1), lyric_cache: RefCell::new(LyricCache::default()), blur_scratch: RefCell::new(BlurScratch::default()), shimmer_cache: RefCell::new(ShimmerCache::default()) }))
        }
    }
    /// Only what is needed to measure text.
    pub fn fonts() -> Result<Shared> {
        unsafe { Shared::new(&D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?) }
    }
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }
    /// Call when the display changes or painting fails. Returns true when everything must be repainted.
    pub fn recover(&self) -> bool {
        unsafe {
            if self.d3d.borrow().GetDeviceRemovedReason().is_ok() {
                return false;
            }
            let made = (|| -> Result<()> {
                let d3d = d3d_device()?;
                let device = self.factory.CreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
                self.surfaces.cast::<ICompositionGraphicsDeviceInterop>()?.SetRenderingDevice(&device)?;
                *self.d3d.borrow_mut() = d3d;
                *self.device.borrow_mut() = device;
                Ok(())
            })();
            if made.is_ok() {
                self.generation.set(self.generation.get() + 1);
            }
            made.is_ok()
        }
    }
    /// Give back memory kept for speed; called when nothing is open.
    pub fn trim(&self) {
        *self.lyric_cache.borrow_mut() = LyricCache::default(); // custom: spotify_lyrics
        *self.blur_scratch.borrow_mut() = BlurScratch::default();
        *self.shimmer_cache.borrow_mut() = ShimmerCache::default();
        unsafe {
            self.device.borrow().ClearResources(0);
            if let Ok(d) = self.d3d.borrow().cast::<IDXGIDevice3>() {
                d.Trim();
            }
        }
    }
    pub(crate) fn d2d_device(&self) -> ID2D1Device { // custom: spotify_lyrics
        self.device.borrow().clone()
    }
    pub fn layer(self: &Rc<Self>) -> Result<Layer> {
        Ok(Layer {
            visual: self.compositor.CreateSpriteVisual()?,
            brush: self.compositor.CreateSurfaceBrush()?,
            gfx: self.clone(),
            surface: RefCell::new(None),
            size: Cell::new((0, 0)),
            painted: Cell::new(0),
        })
    }
    /// Paint into memory instead of on screen. Pixels are premultiplied BGRA.
    pub fn offscreen(&self, w: u32, h: u32, scale: f32, draw: impl FnOnce(&mut Painter)) -> Result<Vec<u8>> {
        unsafe {
            let dc = self.device.borrow().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
            let mut props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: format, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
            let size = D2D_SIZE_U { width: w, height: h };
            let target = dc.CreateBitmap(size, None, 0, &props)?;
            props.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let read = dc.CreateBitmap(size, None, 0, &props)?;
            dc.SetTarget(&target);
            dc.BeginDraw();
            dc.Clear(None);
            let base = Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: 0.0, M32: 0.0 };
            draw(&mut Painter::new(&dc, self, base, scale, (w as f32 / scale, h as f32 / scale)));
            dc.EndDraw(None, None)?;
            read.CopyFromBitmap(None, &target, None)?;
            let m = read.Map(D2D1_MAP_OPTIONS_READ)?;
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h as usize {
                out.extend_from_slice(std::slice::from_raw_parts(m.bits.add(y * m.pitch as usize), w as usize * 4));
            }
            read.Unmap()?;
            Ok(out)
        }
    }
}

/// A piece of painted content: one visual, one surface.
pub struct Layer {
    pub visual: SpriteVisual,
    brush: CompositionSurfaceBrush,
    gfx: Rc<Gfx>,
    surface: RefCell<Option<CompositionDrawingSurface>>,
    size: Cell<(i32, i32)>,
    painted: Cell<u64>,
}

impl Layer {
    /// Paint `w`×`h` DIPs at `scale`. The surface is reused while the size stays the same.
    pub fn paint(&self, w: f32, h: f32, scale: f32, draw: impl FnOnce(&mut Painter)) -> Result<()> {
        let px = ((w * scale).ceil().max(1.0) as i32, (h * scale).ceil().max(1.0) as i32);
        unsafe {
            let mut slot = self.surface.borrow_mut();
            if slot.is_none() {
                let s = self.gfx.surfaces.CreateDrawingSurface(Size { Width: px.0 as f32, Height: px.1 as f32 }, DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied)?;
                self.brush.SetSurface(&s)?;
                self.brush.SetStretch(CompositionStretch::None)?;
                self.brush.SetHorizontalAlignmentRatio(0.0)?;
                self.brush.SetVerticalAlignmentRatio(0.0)?;
                self.visual.SetBrush(&self.brush)?;
                *slot = Some(s);
                self.size.set(px);
            }
            let interop: ICompositionDrawingSurfaceInterop = slot.as_ref().unwrap().cast()?;
            if self.size.get() != px {
                interop.Resize(windows::Win32::Foundation::SIZE { cx: px.0, cy: px.1 })?;
                self.size.set(px);
            }
            self.visual.SetSize(Vector2 { X: px.0 as f32, Y: px.1 as f32 })?;
            let mut at = POINT::default();
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut at)?;
            dc.SetDpi(96.0, 96.0);
            let base = Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: at.x as f32, M32: at.y as f32 };
            dc.SetTransform(&base);
            dc.Clear(None);
            draw(&mut Painter::new(&dc, &self.gfx, base, scale, (w, h)));
            interop.EndDraw()?;
            self.painted.set(self.gfx.generation());
            Ok(())
        }
    }
    /// Paint with optional Directional Motion Blur (vertical) + Gaussian Blur Bridge.
    /// When both sigmas are below `0.15`, paints directly with zero extra passes.
    pub fn paint_blurred(&self, w: f32, h: f32, scale: f32, motion_sigma: f32, bridge_sigma: f32, draw: impl FnOnce(&mut Painter)) -> Result<()> {
        if motion_sigma < 0.15 && bridge_sigma < 0.15 {
            return self.paint(w, h, scale, draw);
        }
        let px = ((w * scale).ceil().max(1.0) as i32, (h * scale).ceil().max(1.0) as i32);
        let (pw, ph) = (px.0 as u32, px.1 as u32);
        let gen = self.gfx.generation();
        unsafe {
            let (dc, raw, out, dir_blur, gauss_blur) = {
                let mut sc = self.gfx.blur_scratch.borrow_mut();
                if sc.gen != gen {
                    *sc = BlurScratch { gen, ..Default::default() };
                }
                if sc.dc.is_none() {
                    sc.dc = Some(self.gfx.d2d_device().CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?);
                }
                let dc = sc.dc.as_ref().unwrap().clone();
                let ensure = |slot: &mut Option<(u32, u32, ID2D1Bitmap1)>| -> Result<ID2D1Bitmap1> {
                    if let Some((cw, ch, b)) = slot {
                        if *cw >= pw && *ch >= ph {
                            return Ok(b.clone());
                        }
                    }
                    let nw = pw.max(slot.as_ref().map_or(0, |s| s.0));
                    let nh = ph.max(slot.as_ref().map_or(0, |s| s.1));
                    let fmt = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
                    let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: fmt, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET, ..Default::default() };
                    let b = dc.CreateBitmap(D2D_SIZE_U { width: nw, height: nh }, None, 0, &props)?;
                    *slot = Some((nw, nh, b.clone()));
                    Ok(b)
                };
                let raw = ensure(&mut sc.raw)?;
                let out = ensure(&mut sc.out)?;
                if sc.dir_blur.is_none() {
                    sc.dir_blur = Some(dc.CreateEffect(&CLSID_D2D1DirectionalBlur)?);
                }
                if sc.gauss_blur.is_none() {
                    sc.gauss_blur = Some(dc.CreateEffect(&CLSID_D2D1GaussianBlur)?);
                }
                (dc, raw, out, sc.dir_blur.as_ref().unwrap().clone(), sc.gauss_blur.as_ref().unwrap().clone())
            };

            dc.SetTarget(&raw);
            dc.BeginDraw();
            dc.Clear(None);
            let base = Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: 0.0, M32: 0.0 };
            draw(&mut Painter::new(&dc, &self.gfx, base, scale, (w, h)));
            dc.EndDraw(None, None)?;

            let mut current: ID2D1Image = raw.cast()?;
            if motion_sigma >= 0.15 {
                dir_blur.SetInput(0, Some(&current), true);
                let _ = dir_blur.SetValue(D2D1_DIRECTIONALBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &motion_sigma.to_ne_bytes());
                let _ = dir_blur.SetValue(D2D1_DIRECTIONALBLUR_PROP_ANGLE.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &90.0f32.to_ne_bytes());
                let _ = dir_blur.SetValue(D2D1_DIRECTIONALBLUR_PROP_OPTIMIZATION.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &D2D1_DIRECTIONALBLUR_OPTIMIZATION_BALANCED.0.to_ne_bytes());
                let _ = dir_blur.SetValue(D2D1_DIRECTIONALBLUR_PROP_BORDER_MODE.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &D2D1_BORDER_MODE_HARD.0.to_ne_bytes());
                current = dir_blur.GetOutput()?;
            }
            if bridge_sigma >= 0.15 {
                gauss_blur.SetInput(0, Some(&current), true);
                let _ = gauss_blur.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &bridge_sigma.to_ne_bytes());
                let _ = gauss_blur.SetValue(D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0.to_ne_bytes());
                let _ = gauss_blur.SetValue(D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &D2D1_BORDER_MODE_HARD.0.to_ne_bytes());
                current = gauss_blur.GetOutput()?;
            }

            dc.SetTarget(&out);
            dc.BeginDraw();
            dc.Clear(None);
            dc.SetTransform(&Matrix3x2::identity());
            let src = D2D_RECT_F { left: 0.0, top: 0.0, right: pw as f32, bottom: ph as f32 };
            dc.DrawImage(&current, None, Some(&src), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            dc.EndDraw(None, None)?;
            dc.SetTarget(None);

            let mut slot = self.surface.borrow_mut();
            if slot.is_none() {
                let s = self.gfx.surfaces.CreateDrawingSurface(Size { Width: px.0 as f32, Height: px.1 as f32 }, DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied)?;
                self.brush.SetSurface(&s)?;
                self.brush.SetStretch(CompositionStretch::None)?;
                self.brush.SetHorizontalAlignmentRatio(0.0)?;
                self.brush.SetVerticalAlignmentRatio(0.0)?;
                self.visual.SetBrush(&self.brush)?;
                *slot = Some(s);
                self.size.set(px);
            }
            let interop: ICompositionDrawingSurfaceInterop = slot.as_ref().unwrap().cast()?;
            if self.size.get() != px {
                interop.Resize(windows::Win32::Foundation::SIZE { cx: px.0, cy: px.1 })?;
                self.size.set(px);
            }
            self.visual.SetSize(Vector2 { X: px.0 as f32, Y: px.1 as f32 })?;
            let mut at = POINT::default();
            let dst_dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut at)?;
            dst_dc.SetDpi(96.0, 96.0);
            dst_dc.SetTransform(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: at.x as f32, M32: at.y as f32 });
            dst_dc.Clear(None);
            let dst = D2D_RECT_F { left: 0.0, top: 0.0, right: pw as f32, bottom: ph as f32 };
            dst_dc.DrawBitmap(&out, Some(&dst), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&src), None);
            interop.EndDraw()?;
            self.painted.set(gen);
            Ok(())
        }
    }
    /// Pixels that scale with the visual, for things that get magnified.
    pub fn stretch(&self) -> Result<()> {
        self.brush.SetStretch(CompositionStretch::Fill)
    }
    /// The device was replaced since this was painted.
    pub fn stale(&self) -> bool {
        self.painted.get() != self.gfx.generation()
    }
    pub fn brush(&self) -> &CompositionSurfaceBrush {
        &self.brush
    }
}
