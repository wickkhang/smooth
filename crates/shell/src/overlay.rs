//! One screen: its two windows, the islands and whatever is open above them.
use crate::clips::Flight;
use crate::layout;
use crate::quick_anim::QuickTransition;
use crate::state::*;
use crate::surface::{px, Cx, Place, Surface};
use crate::ui::{Ctx, Spot};
use crate::views;
use crate::win;
use smooth_compose::parts::{Frame, Lens};
use smooth_compose::play::{Away, Carrier, Held, Touch};
use smooth_compose::{Backdrop, Bitmap, Gfx, Glass, GlassProfile, GlassStyle, Layer, Shape, Thumbs}; // custom: show_desktop
use smooth_core::config::{Edge, Island};
use smooth_core::{rect, Rect};
use smooth_motion::Motion;
use smooth_platform::taskbar::Strip;
use smooth_platform::util::Monitor;
use smooth_platform::wins::Landing;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

/// Something open on a screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub what: What,
    pub monitor: isize,
    /// What it belongs to: an island, a button, the point of a click.
    pub from: Rect,
}

/// A window taken from the bar by its picture, on its way to another place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cargo {
    pub win: isize,
    /// The pointer, on the desktop, and where on the picture it holds it, in units of the interface.
    pub at: (i32, i32),
    pub grip: (f32, f32),
    /// The part of the desktop where letting go puts it back.
    pub home: Rect,
    /// Where it goes when it is let go now, if anywhere.
    pub to: Option<Landing>,
}

/// Which island a panel grows out of, if it does.
pub fn grows_from(st: &State, w: &What) -> Option<Island> {
    if st.cfg.bar.floating_panels {
        None
    } else {
        panel_owner(w)
    }
}

/// The island that normally expands, even when the panel is set to float.
pub fn panel_owner(w: &What) -> Option<Island> {
    match w {
        What::Home | What::Start | What::Code | What::Clips | What::Shot | What::Update => Some(Island::Pill),
        What::Quick(_) => Some(Island::Status),
        _ => None,
    }
}
pub fn in_the_middle(w: &What) -> bool {
    matches!(w, What::Settings(_) | What::Welcome(_) | What::Switcher)
}
/// Whether a collapsed Dynamic Island has no special event (screenshot/notification/code/agent/timer)
/// and should dim on hover and stay click-through.
pub fn pill_passive(st: &State) -> bool {
    !matches!(st.pill(), Pill::Shot | Pill::Clip | Pill::Toast | Pill::Code | Pill::Agents | Pill::Timer)
}

/// How much of the bar a screen shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Here,
    /// Only the pill, because it has something to say.
    Pill,
    /// Nothing of it, but there is a panel in the middle of the screen.
    Panel,
    /// Nothing at all, and the window is gone too.
    Gone,
}

/// What decides about that.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scene {
    /// The bar is not wanted right now.
    pub away: bool,
    /// The pointer called it back.
    pub revealed: bool,
    /// Something belonging to the bar is open.
    pub used: bool,
    pub middle: bool,
    pub news: bool,
}
impl Side {
    pub fn of(s: Scene) -> Side {
        match s {
            _ if !s.away || s.revealed || s.used => Side::Here,
            _ if s.news => Side::Pill,
            _ if s.middle => Side::Panel,
            _ => Side::Gone,
        }
    }
    pub fn shows(self, i: Island) -> bool {
        match self {
            Side::Here => true,
            Side::Pill => i == Island::Pill,
            Side::Panel | Side::Gone => false,
        }
    }
}

#[derive(Default, Clone)]
pub struct Shown {
    pub panel: Option<Panel>,
    pub menu: Option<Panel>,
    pub tip: Option<Panel>,
    /// The colour preview outlives hover and the bar itself.
    pub picker: Option<Panel>,
    /// An island under the pointer while it is being dragged, and the pointer's place.
    pub held: Option<(Island, f32)>,
    pub cargo: Option<Cargo>,
}

/// The layers of a screen, from the top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Menu,
    Sheet,
    Pop,
    Bar(Island),
    Desktop, // custom: show_desktop
}

pub struct Overlay {
    pub m: Monitor,
    pub scale: f32,
    pub ctx: Ctx,
    pub show: isize,
    pub input: isize,
    gfx: Rc<Gfx>,
    _target: DesktopWindowTarget,
    /// The islands, and what opens above them.
    bars: ContainerVisual,
    panels: ContainerVisual,
    touch: Touch,
    style: GlassStyle,
    wall: Option<Layer>,
    lens: Lens,
    lens_at: Option<f32>,
    thumbs: Thumbs,
    thumbs_at: Option<Instant>,
    strip: Option<Strip>,
    pub bar: Vec<(Island, Surface)>,
    /// What takes each of them over the edge and back.
    carriers: Vec<(Island, Carrier)>,
    pop: Option<Surface>,
    sheet: Option<Surface>,
    menu: Option<Surface>,
    tip: Option<Surface>,
    /// The picture under the pointer, and the outline and the shade of the place the window goes to.
    cargo: Option<Surface>,
    target: Option<[Frame; 2]>,
    leaving: Vec<(Surface, Option<Carrier>)>,
    quick_tx: Option<QuickTransition>,
    /// Drag previews fading out after a drop, and when to remove them.
    fading_drags: Vec<(ContainerVisual, Instant)>,
    /// Only one screenshot can own the pill. Fading clipboard drags are independent.
    shot_flight: Option<ContainerVisual>,
    /// What is being dragged out of the stash.
    held: Option<Held>,
    // custom: show_desktop
    desktop: Glass,
    desktop_carrier: Carrier,
    desktop_bar: Frame,
    desktop_hover: Frame,
    desktop_hot: bool,
    desktop_at: Option<Rect>,
    region: Vec<(i32, i32, i32, i32, i32)>,
    pub side: Side,
    /// The pill is out without the others, so it takes the middle of the screen.
    alone: bool,
    pill_dim: std::cell::Cell<bool>,
    /// What was out of sight goes to its new place unseen.
    unseen: bool,
    /// Something is full screen here, and the edge belongs to it.
    kept_off: bool,
    hide_at: Option<Instant>,
}

impl Overlay {
    pub fn new(gfx: &Rc<Gfx>, st: &State, m: &Monitor) -> Result<Overlay> {
        let (show, input) = win::pair(m.x, m.y, m.w, m.h)?;
        Self::inside(gfx, st, m, show, input).inspect_err(|_| {
            win::destroy(input);
            win::destroy(show);
        })
    }
    fn inside(gfx: &Rc<Gfx>, st: &State, m: &Monitor, show: isize, input: isize) -> Result<Overlay> {
        let scale = m.scale * st.cfg.general.size.factor();
        let c = &gfx.compositor;
        // Not the topmost layer: live pictures of windows go above it.
        let target = unsafe { c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(smooth_platform::util::hwnd(show), false)? };
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let (bars, panels) = (c.CreateContainerVisual()?, c.CreateContainerVisual()?);
        let glow = st.pal.accent;
        let touch = Touch::new(gfx, (620.0 * scale, 150.0 * scale), glow.alpha(0.55))?;
        root.Children()?.InsertAtTop(&touch.visual)?;
        root.Children()?.InsertAtTop(&bars)?;
        root.Children()?.InsertAtTop(&panels)?;
        let style = GlassStyle::new(gfx, Backdrop::Solid, scale, Self::shadow(st))?;
        // custom: show_desktop
        let desktop = Glass::new(gfx, (m.w as f32, m.h as f32))?;
        desktop.style(&style, &st.pal)?;
        let _ = desktop.narrow_shadow(scale, Self::shadow(st), 8.0);
        let desktop_hover = Frame::new(gfx, (m.w as f32, m.h as f32), 0.0, st.pal.glow)?;
        let desktop_bar = Frame::new(gfx, (m.w as f32, m.h as f32), 0.0, st.pal.faint)?;
        desktop.content.Children()?.InsertAtTop(&desktop_hover.visual)?;
        desktop.content.Children()?.InsertAtTop(&desktop_bar.visual)?;
        let desktop_carrier = Carrier::new(gfx, &desktop)?;
        desktop_carrier.stow()?;
        desktop.show()?;
        bars.Children()?.InsertAtTop(&desktop_carrier.visual)?;
        let o = Overlay {
            ctx: Ctx { apps: 0, monitor: m.id, w: m.w as f32 / scale, h: m.h as f32 / scale, alone: false },
            m: m.clone(),
            scale,
            show,
            input,
            gfx: gfx.clone(),
            _target: target,
            bars,
            panels,
            touch,
            style,
            wall: None,
            lens: Lens::new(gfx)?,
            lens_at: None,
            thumbs: Thumbs::new(show),
            thumbs_at: None,
            strip: None,
            bar: vec![],
            carriers: vec![],
            pop: None,
            sheet: None,
            menu: None,
            tip: None,
            cargo: None,
            target: None,
            leaving: vec![],
            quick_tx: None,
            fading_drags: vec![],
            shot_flight: None,
            held: None,
            // custom: show_desktop
            desktop,
            desktop_carrier,
            desktop_bar,
            desktop_hover,
            desktop_hot: false,
            desktop_at: None,
            region: vec![],
            side: Side::Here,
            alone: false,
            pill_dim: std::cell::Cell::new(false),
            unseen: false,
            kept_off: false,
            hide_at: None,
        };
        win::visible(show, true);
        win::visible(input, true);
        Ok(o)
    }
    fn shadow(st: &State) -> f32 {
        if st.pal.dark {
            1.0
        } else {
            0.55
        }
    }
    /// Pixels of the window as units of the interface.
    pub fn point(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale, y as f32 / self.scale)
    }

    /// Glass made of a blurred picture of the wallpaper; `None` for live blur or a plain colour.
    pub fn restyle(&mut self, st: &State, motion: Motion, solid: bool, wall: Option<&Rc<Bitmap>>) -> Result<()> {
        let backdrop = match wall {
            _ if solid => Backdrop::Solid,
            Some(b) => {
                let l = self.gfx.layer()?;
                l.paint(b.w as f32, b.h as f32, 1.0, |p| p.image(b, p.area(), 0.0, 1.0))?;
                l.stretch()?;
                let brush = l.brush().cast()?;
                self.wall = Some(l);
                Backdrop::Wallpaper(brush)
            }
            None => Backdrop::Live,
        };
        self.style = GlassStyle::new(&self.gfx, backdrop, self.scale, Self::shadow(st))?;
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale: self.scale, lens: &self.lens };
        for (i, s) in &mut self.bar {
            if *i == Island::Pill {
                let prof = if motion.reduced || !st.cfg.custom.liquid_glass { GlassProfile::Panel } else { GlassProfile::LiquidPill };
                s.glass.set_profile(prof);
            }
            s.redo(&cx, &self.style)?;
        }
        for s in [&mut self.pop, &mut self.sheet, &mut self.menu, &mut self.tip, &mut self.cargo].into_iter().flatten() {
            s.redo(&cx, &self.style)?;
        }
        self.target = None;
        // custom: show_desktop
        let _ = self.desktop.style(&self.style, &st.pal);
        let _ = self.desktop.narrow_shadow(self.scale, Self::shadow(st), 8.0);
        let _ = self.desktop_hover.color(&self.gfx, st.pal.glow);
        let _ = self.desktop_bar.color(&self.gfx, if self.desktop_hot { st.pal.text } else { st.pal.faint });
        Ok(())
    }

    /// Keep maximised windows off the bar.
    pub fn reserve(&mut self, st: &State, on: bool) {
        if !on {
            self.strip = None;
            return;
        }
        let height = (layout::STRIP * self.scale).round() as i32;
        self.strip.get_or_insert_with(|| Strip::new(self.show, win::STRIP)).set(&self.m, st.cfg.bar.edge == Edge::Top, height);
    }
    /// The part of the monitor the bar needs, down to the edge: `left, top, right, bottom`.
    pub fn area(&self, st: &State) -> (i32, i32, i32, i32) {
        let (m, h) = (&self.m, ((layout::STRIP + 4.0 - layout::MARGIN) * self.scale).round() as i32);
        match st.cfg.bar.edge {
            Edge::Bottom => (m.x, m.y + m.h - h, m.x + m.w, m.y + m.h),
            Edge::Top => (m.x, m.y, m.x + m.w, m.y + h),
        }
    }
    pub fn forget_strip(&mut self) {
        self.strip = None;
    }

    /// Bring everything on this screen in line with the state.
    pub fn refresh(&mut self, st: &State, motion: Motion, shown: &Shown, dirty: u32) -> Result<()> {
        self.ctx.alone = self.alone;
        let sh = self.gfx.shared.clone();
        let mine = |p: &Option<Panel>| p.clone().filter(|p| p.monitor == self.m.id);
        let (panel, menu, tip) = (mine(&shown.panel), mine(&shown.menu), mine(&shown.picker).or_else(|| mine(&shown.tip)));
        let grown = panel.as_ref().and_then(|p| Some((grows_from(st, &p.what)?, views::size(st, &sh, self.ctx, &p.what))));
        let mut places = layout::islands(st, &sh, &mut self.ctx, grown);
        // Adding a pin changes the width of the whole bar. Keep the switches under the pointer.
        if matches!(panel.as_ref().map(|p| &p.what), Some(What::Quick(Quick::Tray))) {
            let old = self.surface(Slot::Bar(Island::Status)).filter(|s| s.what == What::Quick(Quick::Tray));
            if let (Some(old), Some((_, new))) = (old, places.iter().find(|p| p.0 == Island::Status)) {
                let dx = old.rect.x - new.x;
                places.retain_mut(|(i, r)| {
                    r.x += dx;
                    *i == Island::Status || (r.x >= layout::MARGIN && r.right() <= self.ctx.w - layout::MARGIN)
                });
            }
        }
        if self.alone {
            if let Some(p) = places.iter_mut().find(|p| p.0 == Island::Pill) {
                p.1.x = ((self.ctx.w - p.1.w) / 2.0).round();
            }
        }
        if let Some((i, x)) = shown.held {
            if let Some(p) = places.iter_mut().find(|p| p.0 == i) {
                p.1.x = x - p.1.w / 2.0;
            }
        }
        let bottom = st.cfg.bar.edge == Edge::Bottom;
        let edge = if bottom { (0.5, 1.0) } else { (0.5, 0.0) };
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale: self.scale, lens: &self.lens };
        let size = (self.m.w as f32, self.m.h as f32);
        let first = self.bar.is_empty();
        let unseen = std::mem::take(&mut self.unseen);

        let mut old = std::mem::take(&mut self.bar);
        for (i, r) in &places {
            let what = panel.as_ref().map(|p| &p.what).filter(|_| grown.is_some_and(|(owner, _)| owner == *i)).cloned().unwrap_or(What::Island(*i));
            match old.iter().position(|b| b.0 == *i) {
                Some(k) => {
                    let (_, mut s) = old.remove(k);
                    let held = shown.held.is_some_and(|h| h.0 == *i);
                    let opens = matches!(s.what, What::Island(_)) && !matches!(what, What::Island(_));
                    if *i == Island::Pill {
                        let prof = if motion.reduced || !st.cfg.custom.liquid_glass { GlassProfile::Panel } else { GlassProfile::LiquidPill };
                        if s.glass.set_profile(prof) {
                            s.glass.style(&self.style, &st.pal)?;
                        }
                    }
                    let quick_anim = st.cfg.custom.quick_container_anim;
                    let is_status_quick_open = quick_anim && *i == Island::Status && matches!(s.what, What::Island(_)) && matches!(what, What::Quick(_));
                    let is_status_quick_close = quick_anim && *i == Island::Status && matches!(s.what, What::Quick(_)) && matches!(what, What::Island(_));
                    let spring = if is_status_quick_open || is_status_quick_close {
                        None
                    } else {
                        match panel {
                            _ if held || unseen => None,
                            None if r.w <= s.rect.w && r.h <= s.rect.h => motion.retreat(),
                            _ => motion.panel(),
                        }
                    };
                    let prev_rect = s.rect;
                    s.update(&cx, &what, *r, dirty, spring)?;
                    if is_status_quick_open {
                        let now = Instant::now();
                        let tx = QuickTransition::new(prev_rect, *r, views::radius(&What::Island(Island::Status), prev_rect.h), views::radius(&what, r.h), st.cfg.bar.edge, false, motion.reduced, now);
                        let (ax, ay) = tx.anchor_uv();
                        let _ = s.glass.set_anchor(ax, ay);
                        self.quick_tx = Some(tx);
                    } else if is_status_quick_close {
                        if let Some(tx) = self.quick_tx.as_mut().filter(|t| !t.floating) {
                            tx.set_open(false, motion.reduced, Instant::now());
                        }
                    }
                    if opens || held {
                        s.glass.lift(0.0, motion.feedback())?;
                        // Panels lie above the other islands.
                        if let Some((_, c)) = self.carriers.iter().find(|c| c.0 == *i) {
                            self.bars.Children()?.Remove(&c.visual)?;
                            self.bars.Children()?.InsertAtTop(&c.visual)?;
                        }
                    }
                    if *i == Island::Apps {
                        s.page.turn(&cx, panel.as_ref().is_some_and(|p| p.what == What::Start))?;
                    }
                    self.bar.push((*i, s));
                }
                None => {
                    let s = Surface::new(&cx, &self.style, size, &what, *r, edge)?;
                    if *i == Island::Pill && !motion.reduced && st.cfg.custom.liquid_glass {
                        if s.glass.set_profile(GlassProfile::LiquidPill) {
                            s.glass.style(&self.style, &st.pal)?;
                        }
                    }
                    let c = Carrier::new(&self.gfx, &s.glass)?;
                    self.bars.Children()?.InsertAtTop(&c.visual)?;
                    if first || !self.side.shows(*i) {
                        c.stow()?;
                        s.glass.show()?;
                    } else {
                        s.glass.pop_in(px(*r, self.scale).center_point(), motion.popover())?;
                    }
                    self.carriers.push((*i, c));
                    self.bar.push((*i, s));
                }
            }
        }
        for (i, s) in old {
            s.glass.pop_out(motion.popover())?;
            let c = self.carriers.iter().position(|c| c.0 == i).map(|k| self.carriers.remove(k).1);
            self.leaving.push((s, c));
        }

        self.place_desktop(st, motion, shown.held.is_some() || unseen); // custom: show_desktop
        if first {
            self.carry(st, motion, None, |i| self.side.shows(i).then_some(true), (self.side == Side::Here).then_some(true));
        }
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale: self.scale, lens: &self.lens };

        // What floats: at most one popover, one sheet, one menu, one tooltip.
        let floating = |p: &Option<Panel>, sheet: bool| p.clone().filter(|p| grown.is_none() && in_the_middle(&p.what) == sheet);
        let apps = places.iter().find(|i| i.0 == Island::Apps && st.cfg.bar.magnify).map(|i| i.1);
        let rect_of = |p: &Panel| {
            let s = views::size(st, &sh, cx.ctx, &p.what);
            match &p.what {
                w if in_the_middle(w) => layout::middle(cx.ctx, s),
                What::Menu(_) => layout::at(st, cx.ctx, p.from.x, p.from.y, s),
                // Magnified apps reach above the bar.
                What::Tip(_) => layout::above(st, cx.ctx, p.from, s, if apps.is_some_and(|a| a.contains(p.from.cx(), p.from.cy())) { 19.0 } else { 9.0 }),
                w if st.cfg.bar.floating_panels && panel_owner(w).is_some() => layout::popover(st, cx.ctx, p.from, s),
                _ => layout::above(st, cx.ctx, p.from, s, 10.0),
            }
        };
        let mut opening_thumbs = false;
        let slots = [(&mut self.pop, floating(&panel, false), edge), (&mut self.sheet, floating(&panel, true), (0.5, 0.5)), (&mut self.menu, menu, (0.0, 0.0)), (&mut self.tip, tip, edge)];
        for (idx, (slot, want, anchor)) in slots.into_iter().enumerate() {
            match (slot.as_mut(), want) {
                (Some(s), Some(p)) => {
                    let r = rect_of(&p);
                    let changed = s.what != p.what;
                    let jump = matches!(p.what, What::Menu(_)) && changed;
                    if idx == 0 && matches!(p.what, What::Quick(_)) && st.cfg.custom.quick_container_anim {
                        if let Some(tx) = self.quick_tx.as_mut().filter(|t| t.floating) {
                            tx.update_rects(p.from, r, views::radius(&p.what, r.h));
                            if !tx.open {
                                tx.set_open(true, motion.reduced, Instant::now());
                            }
                            s.update(&cx, &p.what, r, dirty, None)?;
                        } else {
                            s.update(&cx, &p.what, r, dirty, if jump { None } else { motion.follow().filter(|_| !changed).or(motion.panel()) })?;
                        }
                    } else {
                        s.update(&cx, &p.what, r, dirty, if jump { None } else { motion.follow().filter(|_| !changed).or(motion.panel()) })?;
                    }
                }
                (None, Some(p)) => {
                    if idx < 2 {
                        opening_thumbs = true;
                    }
                    let r = rect_of(&p);
                    if idx == 0 && matches!(p.what, What::Quick(_)) && st.cfg.custom.quick_container_anim {
                        let now = Instant::now();
                        let anchor_r = (views::bar::H / 2.0).min(p.from.h / 2.0).max(12.0);
                        let panel_r = views::radius(&p.what, r.h);
                        let mut tx = QuickTransition::new(p.from, r, anchor_r, panel_r, st.cfg.bar.edge, true, motion.reduced, now);
                        let uv = tx.anchor_uv();
                        let mut s = Surface::new(&cx, &self.style, size, &p.what, r, uv)?;
                        self.panels.Children()?.InsertAtTop(&s.glass.root)?;
                        s.glass.show()?;
                        let sample = tx.sample(now, self.scale);
                        s.glass.move_to(Shape { rect: px(sample.rect, self.scale), radius: sample.radius * self.scale }, None)?;
                        if !motion.reduced {
                            let (ms, bs) = if st.cfg.custom.quick_motion_blur { (sample.motion_sigma, sample.bridge_sigma) } else { (0.0, 0.0) };
                            let _ = s.paint_quick_frame(&cx, Some(sample.frame), ms, bs);
                            self.quick_tx = Some(tx);
                        }
                        *slot = Some(s);
                    } else {
                        let s = Surface::new(&cx, &self.style, size, &p.what, r, anchor)?;
                        self.panels.Children()?.InsertAtTop(&s.glass.root)?;
                        let at = match &p.what {
                            What::Menu(_) => (p.from.x, p.from.y),
                            _ if anchor == (0.5, 0.5) => (r.cx(), r.cy()),
                            _ => (p.from.cx(), if bottom { r.bottom() } else { r.y }),
                        };
                        let time = if p.what == What::Switcher { motion.popover().mul_f32(0.6) } else { motion.popover() };
                        s.glass.pop_in((at.0 * self.scale, at.1 * self.scale), time)?;
                        *slot = Some(s);
                    }
                }
                (Some(s), None) => {
                    if idx == 0 && matches!(s.what, What::Quick(_)) && st.cfg.custom.quick_container_anim && !motion.reduced {
                        let now = Instant::now();
                        if let Some(tx) = self.quick_tx.as_mut().filter(|t| t.floating) {
                            if tx.open {
                                tx.set_open(false, false, now);
                            }
                        } else {
                            let anchor_rect = self.bar.iter().find(|b| b.0 == Island::Status).map(|b| b.1.rect).unwrap_or(s.rect);
                            let anchor_r = (views::bar::H / 2.0).min(anchor_rect.h / 2.0).max(12.0);
                            let panel_r = views::radius(&s.what, s.rect.h);
                            let mut tx = QuickTransition::new(anchor_rect, s.rect, anchor_r, panel_r, st.cfg.bar.edge, true, true, now);
                            tx.set_open(false, false, now);
                            self.quick_tx = Some(tx);
                        }
                    } else {
                        let s = slot.take().unwrap();
                        s.glass.pop_out(motion.popover().mul_f32(0.8))?;
                        self.leaving.push((s, None));
                    }
                }
                (None, None) => {}
            }
        }
        self.haul(st, motion, shown.cargo.as_ref(), dirty)?;
        if self.cargo.is_none() {
            self.pictures(motion, opening_thumbs);
        }
        self.mask(st);
        Ok(())
    }

    /// The picture of a carried window, if any of it is on this screen.
    fn card(&self, c: &Cargo) -> Option<Rect> {
        let (x, y) = self.point(c.at.0 - self.m.x, c.at.1 - self.m.y);
        let (w, h) = views::widgets::PREVIEW;
        let r = rect(x - c.grip.0, y - c.grip.1, w, h);
        (r.right() > 0.0 && r.x < self.ctx.w && r.bottom() > 0.0 && r.y < self.ctx.h).then_some(r)
    }
    pub fn concerns(&self, c: &Cargo) -> bool {
        c.to.is_some_and(|l| l.monitor == self.m.id) || self.card(c).is_some()
    }
    /// The pointer moves with a window, or without one again. Screens next to each other each show
    /// their part of the picture.
    pub fn haul(&mut self, st: &State, motion: Motion, cargo: Option<&Cargo>, dirty: u32) -> Result<()> {
        if cargo.is_none() && self.cargo.is_none() && self.target.is_none() {
            return Ok(());
        }
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale: self.scale, lens: &self.lens };
        let size = (self.m.w as f32, self.m.h as f32);
        let card = cargo.and_then(|c| Some((What::Carried(c.win), self.card(c)?)));
        match (self.cargo.as_mut(), &card) {
            (Some(s), Some((what, r))) => s.update(&cx, what, *r, dirty, None)?,
            (None, Some((what, r))) => {
                // At once: it takes the place of what the pointer was on.
                let s = Surface::new(&cx, &self.style, size, what, *r, (0.0, 0.0))?;
                self.panels.Children()?.InsertAtTop(&s.glass.root)?;
                s.glass.show()?;
                self.cargo = Some(s);
            }
            (Some(_), None) => {
                let s = self.cargo.take().unwrap();
                s.glass.pop_out(motion.popover())?;
                self.leaving.push((s, None));
                self.thumbs.clear();
            }
            (None, None) => {}
        }
        if self.cargo.is_some() {
            self.thumbs_at = None;
            let list = self.wanted_pictures();
            self.thumbs.show(&list, 9.0 * self.scale);
        }

        let k = self.scale;
        let to = cargo.and_then(|c| c.to).filter(|l| l.monitor == self.m.id).map(|l| l.seen.offset(-self.m.x as f32, -self.m.y as f32).inset(3.0 * k, 3.0 * k));
        match (to, &self.target) {
            (Some(to), t) => {
                if t.is_none() {
                    let accent = st.pal.accent;
                    let f = [Frame::new(&self.gfx, size, (2.0 * k).round(), accent)?, Frame::new(&self.gfx, size, 0.0, accent.alpha(0.12))?];
                    for f in &f {
                        self.panels.Children()?.InsertAtBottom(&f.visual)?;
                    }
                    self.target = Some(f);
                }
                for f in self.target.iter().flatten() {
                    // It opens out of the picture.
                    if let (None, Some((_, r))) = (f.at(), &card) {
                        f.go(px(*r, k), 15.0 * k, None, motion.popover())?;
                    }
                    f.go(to, 11.0 * k, motion.follow(), motion.popover())?;
                }
            }
            (None, Some(t)) => {
                for f in t {
                    f.hide(motion.popover())?;
                }
            }
            (None, None) => {}
        }
        Ok(())
    }
    /// The open popover and what is between it and the edge, on the desktop.
    pub fn nest(&self, st: &State) -> Option<Rect> {
        let r = self.pop.as_ref()?.rect;
        let r = if st.cfg.bar.edge == Edge::Bottom { rect(r.x, r.y, r.w, self.ctx.h - r.y) } else { rect(r.x, 0.0, r.w, r.bottom()) };
        Some(px(r, self.scale).offset(self.m.x as f32, self.m.y as f32))
    }
    /// Live pictures of windows belong to the compositor, not to our glass, so they are placed by hand.
    fn pictures(&mut self, motion: Motion, opening: bool) {
        let list = self.wanted_pictures_at(Instant::now());
        if list.is_empty() {
            self.thumbs.clear();
            self.thumbs_at = None;
        } else if opening {
            self.thumbs_at = Some(Instant::now() + if self.sheet.is_some() { motion.content_out() / 2 } else { motion.popover() });
        } else if self.thumbs_at.is_none() {
            self.thumbs.show(&list, 9.0 * self.scale);
        }
    }
    fn wanted_pictures(&self) -> Vec<(isize, Rect)> {
        self.wanted_pictures_at(Instant::now())
    }
    fn wanted_pictures_at(&self, now: Instant) -> Vec<(isize, Rect)> {
        let k = self.scale;
        [&self.sheet, &self.pop, &self.cargo]
            .into_iter()
            .flatten()
            .flat_map(|s| {
                let sh = s.glass.shape(now).rect;
                s.page.out.thumbs.iter().map(move |(h, r)| (*h, rect(sh.x + r.x * k, sh.y + r.y * k, r.w * k, r.h * k)))
            })
            .collect()
    }

    /// Take clicks exactly where there is glass.
    fn mask(&mut self, st: &State) {
        let k = self.scale;
        let mut v: Vec<_> = vec![];
        if self.side != Side::Here && !self.kept_off {
            // A thread at the edge brings the bar back.
            let strip = (2.0 * k).round().max(2.0) as i32;
            let y = if st.cfg.bar.edge == Edge::Bottom { self.m.h - strip } else { 0 };
            v.push((0, y, self.m.w, y + strip, 0));
        }
        let passive_pill = self.side == Side::Pill && st.cfg.custom.dynamic_island && pill_passive(st);
        let resting: Vec<Rect> = self.bar.iter().filter(|b| self.side.shows(b.0) && matches!(b.1.what, What::Island(_)) && !(self.side == Side::Pill && b.0 == Island::Pill)).map(|b| b.1.rect).collect();
        for r in resting {
            let r = px(self.to_the_edge(st, r), k);
            v.push((r.x as i32, r.y as i32, r.right() as i32, r.bottom() as i32, 0));
        }
        for s in self.bar.iter().filter(|b| self.side.shows(b.0) && !(passive_pill && b.0 == Island::Pill)).map(|b| &b.1).chain([&self.pop, &self.sheet, &self.menu].into_iter().flatten()) {
            let r = px(s.rect, k);
            v.push((r.x as i32, r.y as i32, r.right() as i32, r.bottom() as i32, (views::radius(&s.what, s.rect.h) * k) as i32));
        }
        // custom: show_desktop
        if let Some(r) = self.desktop_rect(st) {
            let e = px(self.to_the_edge(st, r), k);
            v.push((e.x as i32, e.y as i32, e.right() as i32, e.bottom() as i32, 0));
            let p = px(r, k);
            v.push((p.x as i32, p.y as i32, p.right() as i32, p.bottom() as i32, (r.w / 2.0 * k) as i32));
        }
        if v != self.region {
            win::region(self.input, &v);
            self.region = v;
        }
    }

    /// The part between the middle of an island and the edge of the screen. It belongs to the island
    /// too: the edge is easy to hit, and the pointer is there when it has called the bar.
    fn to_the_edge(&self, st: &State, r: Rect) -> Rect {
        match st.cfg.bar.edge {
            Edge::Bottom => rect(r.x, r.cy(), r.w, self.ctx.h - r.cy()),
            Edge::Top => rect(r.x, 0.0, r.w, r.cy()),
        }
    }

    /// The places whose list changed under its chrome since anyone asked.
    pub fn swapped(&mut self) -> Vec<Slot> {
        let mut out = vec![];
        for (i, s) in &mut self.bar {
            if std::mem::take(&mut s.swapped) {
                out.push(Slot::Bar(*i));
            }
        }
        for (slot, s) in [(Slot::Pop, &mut self.pop), (Slot::Sheet, &mut self.sheet), (Slot::Menu, &mut self.menu)] {
            if let Some(s) = s {
                if std::mem::take(&mut s.swapped) {
                    out.push(slot);
                }
            }
        }
        for s in [&mut self.tip, &mut self.cargo].into_iter().flatten() {
            s.swapped = false;
        }
        out
    }
    pub fn surface(&self, s: Slot) -> Option<&Surface> {
        match s {
            Slot::Menu => self.menu.as_ref(),
            Slot::Sheet => self.sheet.as_ref(),
            Slot::Pop => self.pop.as_ref(),
            Slot::Bar(i) => self.bar.iter().find(|b| b.0 == i).map(|b| &b.1),
            Slot::Desktop => None, // custom: show_desktop
        }
    }
    /// Do something to a surface that may paint.
    pub fn with<R>(&mut self, st: &State, motion: Motion, s: Slot, f: impl FnOnce(&Cx, &mut Surface) -> R) -> Option<R> {
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale: self.scale, lens: &self.lens };
        let surface = match s {
            Slot::Menu => self.menu.as_mut(),
            Slot::Sheet => self.sheet.as_mut(),
            Slot::Pop => self.pop.as_mut(),
            Slot::Bar(i) => self.bar.iter_mut().find(|b| b.0 == i).map(|b| &mut b.1),
            Slot::Desktop => None, // custom: show_desktop
        }?;
        Some(f(&cx, surface))
    }
    /// What is at a point, from the top layer down.
    pub fn hit(&self, st: &State, x: f32, y: f32) -> Option<(Slot, Option<Place>)> {
        let mut slots = vec![Slot::Menu, Slot::Sheet, Slot::Pop];
        // An open panel covers its neighbours.
        let (open, rest): (Vec<_>, Vec<_>) = self.bar.iter().filter(|b| self.side.shows(b.0)).partition(|b| !matches!(b.1.what, What::Island(_)));
        slots.extend(open.into_iter().chain(rest).map(|b| Slot::Bar(b.0)));
        if let Some(found) = slots.into_iter().find_map(|s| {
            let f = self.surface(s)?;
            let below = || matches!(f.what, What::Island(_)).then(|| self.to_the_edge(st, f.rect)).filter(|e| e.contains(x, y)).map(|_| (x - f.rect.x, f.rect.h / 2.0));
            let (lx, ly) = f.local(x, y).or_else(below)?;
            Some((s, f.page.hit(lx, ly)))
        }) {
            return Some(found);
        }
        // custom: show_desktop
        if let Some(r) = self.desktop_rect(st) {
            if r.contains(x, y) || self.to_the_edge(st, r).contains(x, y) {
                return Some((Slot::Desktop, None));
            }
        }
        None
    }
    // custom: show_desktop
    fn desktop_place(&self, st: &State) -> Option<Rect> {
        if !st.cfg.custom.show_desktop {
            return None;
        }
        const W: f32 = 16.0;
        let last = self.bar.iter().map(|b| b.1.rect).max_by(|a, b| a.right().total_cmp(&b.right()))?;
        let room = self.ctx.w - last.right();
        let (gap, w) = if room >= layout::GAP + W + layout::MARGIN {
            (layout::GAP, W)
        } else if room >= 4.0 + 8.0 {
            (4.0, (room - 4.0).min(W))
        } else {
            return None;
        };
        let bottom = st.cfg.bar.edge == Edge::Bottom;
        let line = if bottom { self.ctx.h - layout::MARGIN - views::bar::PILL_H / 2.0 } else { layout::MARGIN + views::bar::PILL_H / 2.0 };
        Some(rect(last.right() + gap, line - views::bar::H / 2.0, w, views::bar::H))
    }
    // custom: show_desktop
    fn desktop_rect(&self, st: &State) -> Option<Rect> {
        if self.side != Side::Here || self.kept_off {
            return None;
        }
        self.desktop_place(st)
    }
    // custom: show_desktop
    fn place_desktop(&mut self, st: &State, motion: Motion, jump: bool) {
        let Some(r) = self.desktop_place(st) else {
            self.desktop_at = None;
            self.desktop_hot = false;
            let _ = self.desktop.hide();
            let _ = self.desktop.lift(0.0, None);
            let _ = self.desktop_hover.hide(Duration::ZERO);
            let _ = self.desktop_bar.hide(Duration::ZERO);
            let _ = self.desktop_bar.color(&self.gfx, st.pal.faint);
            return;
        };
        let k = self.scale;
        let edge = if st.cfg.bar.edge == Edge::Bottom { (0.5, 1.0) } else { (0.5, 0.0) };
        let _ = self.desktop.set_anchor(edge.0, edge.1);
        let was = self.desktop_at.replace(r);
        let spring = if jump || was.is_none() { None } else { motion.panel() };
        let _ = self.desktop.move_to(Shape { rect: px(r, k), radius: (r.w / 2.0) * k }, spring);
        let (bw, bh) = (3.0, 16.0);
        let bar_r = rect(r.cx() - bw / 2.0, r.cy() - bh / 2.0, bw, bh);
        let _ = self.desktop_bar.go(px(bar_r, k), (bw / 2.0) * k, spring, Duration::ZERO);
        if self.desktop_hot {
            let _ = self.desktop_hover.go(px(r, k), (r.w / 2.0) * k, spring, Duration::ZERO);
        }
        if !self.desktop.visible() {
            let _ = self.desktop.show();
        }
    }
    // custom: show_desktop
    pub fn hover_desktop(&mut self, st: &State, on: bool, motion: Motion) {
        if self.desktop_hot == on {
            return;
        }
        self.desktop_hot = on;
        let dy = if st.cfg.bar.edge == Edge::Bottom { -3.0 } else { 3.0 } * self.scale;
        let _ = self.desktop.lift(if on && !motion.reduced { dy.round() } else { 0.0 }, motion.follow());
        let _ = self.desktop_bar.color(&self.gfx, if on { st.pal.text } else { st.pal.faint });
        if let Some(r) = self.desktop_rect(st).filter(|_| on) {
            let _ = self.desktop_hover.go(px(r, self.scale), (r.w / 2.0) * self.scale, None, motion.popover());
        } else {
            let _ = self.desktop_hover.hide(motion.popover());
        }
    }
    pub fn fade_pill(&self, st: &State, dim: bool, motion: Motion) {
        let on = dim && self.side == Side::Pill && st.cfg.custom.dynamic_island && pill_passive(st);
        if self.pill_dim.replace(on) == on {
            return;
        }
        let Some((_, s)) = self.bar.iter().find(|b| b.0 == Island::Pill) else { return };
        let to_opacity = if on { 0.18 } else { 1.0 };
        let fade_time = if on { motion.popover().mul_f32(1.4) } else { motion.popover() };
        let _ = smooth_compose::glass::fade(&s.glass.root, None, to_opacity, fade_time, Duration::ZERO);
    }
    pub fn press_desktop(&self, down: bool, motion: Motion) {
        let on = if down { motion.feedback() } else { motion.bounce() };
        if !down || !motion.reduced {
            let _ = self.desktop.press(down, on);
        }
    }
    pub fn spot(&self, s: Slot, p: Place) -> Option<(&Spot, Rect)> {
        let f = self.surface(s)?;
        Some((f.page.spot(p)?, f.page.place(p)?.offset(f.rect.x, f.rect.y)))
    }
    pub fn island(&self, i: Island) -> Option<Rect> {
        self.bar.iter().find(|b| b.0 == i).map(|b| b.1.rect)
    }

    fn lens_x(&self, x: f32, now: Instant) -> f32 {
        let left = self.bar.iter().find(|b| b.0 == Island::Apps).map_or(0.0, |b| b.1.glass.pinned_left(now));
        x * self.scale - left
    }
    /// The pointer is over the apps, at `x` in units of the interface, or no longer there.
    pub fn magnify(&mut self, x: Option<f32>, motion: Motion) {
        self.lens_at = x;
        let _ = match x {
            Some(x) => self.lens.follow(self.lens_x(x, Instant::now())),
            None => Ok(()),
        }
        .and_then(|_| self.lens.strength(x.is_some() as u8 as f32, motion.popover()));
    }
    pub fn lens_to(&mut self, x: f32) {
        self.lens_at = Some(x);
        let _ = self.lens.follow(self.lens_x(x, Instant::now()));
    }

    pub fn levels(&self, v: &[f32; 5], time: Duration) {
        for (_, s) in &self.bar {
            s.page.levels(v, time);
        }
    }
    pub fn has_wave(&self) -> bool {
        self.bar.iter().any(|b| self.side.shows(b.0) && b.1.page.has_wave())
    }

    /// Send islands over the edge (`false`) or bring them back (`true`), in a wave that starts at
    /// `from`, a place along the bar, or ends there. Returns how long the last one is on its way.
    fn carry(&self, st: &State, motion: Motion, from: Option<f32>, which: impl Fn(Island) -> Option<bool>, desktop: Option<bool>) -> Duration {
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale: self.scale, lens: &self.lens };
        let x = from.unwrap_or(self.ctx.w / 2.0);
        let dy = if st.cfg.bar.edge == Edge::Bottom { 76.0 } else { -76.0 } * self.scale;
        // The pill alone comes out from below itself.
        let far = |r: Rect| if self.alone { 0.0 } else { (r.x - x).max(x - r.right()).max(0.0) };
        let list: Vec<_> = self.bar.iter().filter_map(|(i, s)| Some((*i, s, &self.carriers.iter().find(|c| c.0 == *i)?.1, which(*i)?))).collect();
        let desk = desktop.and_then(|on| Some((self.desktop_at.or_else(|| self.desktop_place(st))?, on))); // custom: show_desktop
        let (first, last) = list.iter().map(|l| far(l.1.rect)).chain(desk.map(|(r, _)| far(r))).fold((f32::MAX, 0.0f32), |a, f| (a.0.min(f), a.1.max(f)));
        let mut longest = Duration::ZERO;
        for (i, s, c, on) in list {
            let f = far(s.rect);
            // Gathered under the pointer, from where they spread out.
            let pull = if self.alone { 0.0 } else { ((x - s.rect.cx()) * 0.24).clamp(-150.0, 150.0) * self.scale };
            let _ = if on {
                let after = motion.wave(f - first);
                if i == Island::Apps {
                    let _ = s.page.emerge(&cx, x - s.rect.x, after);
                }
                // What grows from less swings further, so the place of the pointer stands out.
                let near = (1.0 - f / 600.0).max(0.0);
                c.enter(Away { x: pull, y: dy, scale: 0.66 - 0.36 * near }, motion.emerge(near), after, motion.content_out())
            } else {
                // The furthest go first, the last one is where the pointer was.
                let after = motion.wave((last - f) * 0.4);
                longest = longest.max(after);
                c.leave(Away { x: pull * 0.6, y: dy, scale: 0.72 }, motion.sink(), after, motion.popover())
            };
        }
        // custom: show_desktop
        if let Some((r, on)) = desk {
            let f = far(r);
            let pull = if self.alone { 0.0 } else { ((x - r.cx()) * 0.24).clamp(-150.0, 150.0) * self.scale };
            let _ = if on {
                let after = motion.wave(f - first);
                let near = (1.0 - f / 600.0).max(0.0);
                self.desktop_carrier.enter(Away { x: pull, y: dy, scale: 0.66 - 0.36 * near }, motion.emerge(near), after, motion.content_out())
            } else {
                let after = motion.wave((last - f) * 0.4);
                longest = longest.max(after);
                self.desktop_carrier.leave(Away { x: pull * 0.6, y: dy, scale: 0.72 }, motion.sink(), after, motion.popover())
            };
        }
        longest + motion.popover()
    }

    /// Step aside, or come back. `from`: where along the bar the pointer is, if it is on this screen.
    pub fn step_aside(&mut self, st: &State, motion: Motion, side: Side, from: Option<f32>) {
        let was = std::mem::replace(&mut self.side, side);
        if was == side {
            return;
        }
        if side.shows(Island::Pill) {
            let alone = side == Side::Pill;
            self.unseen |= !was.shows(Island::Pill) && self.alone != alone;
            self.alone = alone;
        }
        let desktop_on = ((side == Side::Here) != (was == Side::Here)).then_some(side == Side::Here); // custom: show_desktop
        let time = self.carry(st, motion, from, |i| Some(side.shows(i)).filter(|on| *on != was.shows(i)), desktop_on);
        if side != Side::Pill {
            self.fade_pill(st, false, motion);
        }
        // custom: show_desktop
        if side != Side::Here {
            self.desktop_hot = false;
            let _ = self.desktop.lift(0.0, None);
            let _ = self.desktop_hover.hide(Duration::ZERO);
            let _ = self.desktop_bar.color(&self.gfx, st.pal.faint);
        }
        if side == Side::Gone {
            // Gone from the screen altogether, so the system can hand it to the video or the game.
            self.hide_at = Some(Instant::now() + time + Duration::from_millis(60));
            if !self.kept_off {
                win::raise(self.input);
            }
        } else if was == Side::Gone {
            self.wake();
        }
        self.mask(st);
    }
    fn wake(&mut self) {
        self.hide_at = None;
        win::visible(self.show, true);
        win::raise(self.show);
        win::raise(self.input);
    }
    /// Leave the edge to what is full screen: neither the pointer nor clicks end up with us there.
    pub fn keep_off(&mut self, st: &State, on: bool) {
        if std::mem::replace(&mut self.kept_off, on) != on {
            self.mask(st);
        }
    }
    /// The pointer touches the edge where the bar is hidden: answer at once.
    pub fn touched(&mut self, st: &State, motion: Motion, x: f32) {
        let time = motion.bloom();
        if time.is_zero() || self.side == Side::Here {
            return;
        }
        if self.side == Side::Gone {
            self.wake();
            self.hide_at = Some(Instant::now() + time);
        }
        let _ = self.touch.at(x * self.scale, if st.cfg.bar.edge == Edge::Bottom { self.m.h as f32 } else { 0.0 }, time);
    }
    /// An island rises to meet the pointer.
    pub fn lift(&self, st: &State, i: Island, up: bool, motion: Motion) {
        let Some(s) = self.surface(Slot::Bar(i)).filter(|s| i != Island::Apps && !(i == Island::Pill && (self.alone || st.cfg.custom.dynamic_island)) && (!up || matches!(s.what, What::Island(_)))) else { return };
        let dy = if st.cfg.bar.edge == Edge::Bottom { -3.0 } else { 3.0 } * self.scale;
        let _ = s.glass.lift(if up && !motion.reduced { dy.round() } else { 0.0 }, motion.follow());
    }
    /// Would something of this size show here, with the pointer there on the desktop?
    pub fn touches(&self, (w, h): (f32, f32), at: (i32, i32)) -> bool {
        // As it leans, it takes a little more.
        let (x, y, r) = (at.0 - self.m.x, at.1 - self.m.y, (w.max(h) * self.scale) as i32 + 40);
        x > -r && x < self.m.w + r && y > -r && y < self.m.h + r
    }
    /// Something of the stash hangs on the pointer. Screens next to each other show their part of it.
    pub fn hold(&mut self, motion: Motion, b: &Bitmap, size: (f32, f32), at: (i32, i32), lean: f32) -> Result<()> {
        let k = self.scale;
        if self.held.is_none() {
            if !self.touches(size, at) {
                return Ok(());
            }
            let (w, h) = ((size.0 * k).round(), (size.1 * k).round());
            // By its lower part, so that the place it goes to can be seen.
            let v = Held::new(&self.gfx, b, (w, h), (w / 2.0, h * 0.86), k, motion.follow())?;
            self.panels.Children()?.InsertAtTop(&v.root)?;
            self.held = Some(v);
            // Over windows that stay on top as well.
            self.raise();
        }
        let v = self.held.as_ref().unwrap();
        v.at((at.0 - self.m.x) as f32, (at.1 - self.m.y) as f32)?;
        v.lean(lean, motion.swing())
    }
    /// The button is up. What was held goes into the program below, or is gone at once.
    pub fn let_go(&mut self, motion: Motion, gently: bool) {
        let Some(v) = self.held.take() else { return };
        let time = if gently { motion.popover() } else { Duration::ZERO };
        if !time.is_zero() {
            let _ = v.leave(motion.retreat(), time);
        }
        self.fading_drags.push((v.root, Instant::now() + time));
    }
    pub fn end_flight(&mut self) -> bool {
        let Some(v) = self.shot_flight.take() else { return false };
        let _ = self.panels.Children().and_then(|c| c.Remove(&v));
        true
    }
    /// The picture of a screenshot flies from the pointer into the pill. Says when it is there; `None`
    /// if it cannot go.
    pub fn fly(&mut self, st: &State, motion: Motion, f: &Flight) -> Option<Duration> {
        if st.pill() != Pill::Shot {
            return None;
        }
        let (b, at) = (&f.picture, f.at);
        let time = motion.flight();
        let k = self.scale;
        let pill = self.surface(Slot::Bar(Island::Pill)).filter(|s| !time.is_zero() && self.side.shows(Island::Pill) && matches!(s.what, What::Island(_)))?.rect;
        let to = px(views::bar::shot_place(st)?.offset(pill.x, pill.y), k);
        // As large as the pointer can hold, and all of it on the screen.
        let w = (f.width * k).min(self.m.w as f32 / 3.0);
        let h = w * to.h / to.w;
        let on = |at: i32, size: f32, all: i32| (at as f32 - size / 2.0).clamp(12.0 * k, (all as f32 - size - 12.0 * k).max(12.0 * k));
        let from = rect(on(at.0 - self.m.x, w, self.m.w), on(at.1 - self.m.y, h, self.m.h), w, h);
        let v = smooth_compose::play::fly(&self.gfx, b, k, from, to, views::bar::SHOT_ROUND * k, f.fresh, time).ok()?;
        self.panels.Children().and_then(|c| c.InsertAtTop(&v)).ok()?;
        self.shot_flight = Some(v);
        Some(time)
    }
    /// Something has landed in an island: it gives way for a moment.
    pub fn land(&self, i: Island, motion: Motion) {
        if let Some(s) = self.surface(Slot::Bar(i)).filter(|_| !motion.reduced && self.side.shows(i)) {
            let _ = s.glass.press(true, None).and_then(|_| s.glass.press(false, motion.bounce()));
        }
    }
    /// For games: not even the thread at the edge stays.
    pub fn vanish(&self, gone: bool) {
        win::visible(self.input, !gone);
    }

    /// Finish what was scheduled. Returns when to look again.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut soon = |t: Option<Instant>| {
            if let Some(t) = t {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        };
        for s in self.bar.iter_mut().map(|b| &mut b.1).chain([&mut self.pop, &mut self.sheet, &mut self.menu, &mut self.tip, &mut self.cargo].into_iter().flatten()) {
            soon(s.tick(now));
        }
        self.leaving.retain_mut(|(s, c)| {
            let t = s.tick(now);
            soon(t);
            // A surface on its way out lives until its glass is hidden.
            let keep = s.glass.leaving();
            if !keep {
                let _ = match c {
                    Some(c) => self.bars.Children().and_then(|k| k.Remove(&c.visual)),
                    None => self.panels.Children().and_then(|k| k.Remove(&s.glass.root)),
                };
            }
            keep
        });
        if let Some(x) = self.lens_at {
            if let Some((_, s)) = self.bar.iter().find(|b| b.0 == Island::Apps) {
                if !s.glass.settled(now) {
                    let _ = self.lens.follow(x * self.scale - s.glass.pinned_left(now));
                    soon(Some(now + Duration::from_millis(8)));
                }
            }
        }
        if self.thumbs_at.is_some_and(|t| now >= t) {
            self.thumbs_at = None;
            let list = self.wanted_pictures_at(now);
            self.thumbs.show(&list, 9.0 * self.scale);
        } else if self.thumbs_at.is_none()
            && [&self.sheet, &self.pop, &self.cargo].into_iter().flatten().any(|s| !s.page.out.thumbs.is_empty() && !s.glass.settled(now))
        {
            let list = self.wanted_pictures_at(now);
            self.thumbs.show(&list, 9.0 * self.scale);
            soon(Some(now + Duration::from_millis(8)));
        }
        soon(self.thumbs_at);
        let panels = &self.panels;
        self.fading_drags.retain(|(v, t)| {
            if now >= *t {
                let _ = panels.Children().and_then(|c| c.Remove(v));
            }
            now < *t
        });
        soon(self.fading_drags.iter().map(|f| f.1).min());
        if self.hide_at.is_some_and(|t| now >= t) {
            self.hide_at = None;
            win::visible(self.show, false);
        }
        soon(self.hide_at);
        next
    }

    /// Advance the interruptible Control Panel container transform, choreography & motion blur.
    pub fn tick_quick(&mut self, st: &State, motion: Motion, now: Instant) -> Option<Instant> {
        let tx = self.quick_tx.as_mut()?;
        let settled = tx.settled(now);
        let sample = tx.sample(now, self.scale);
        let floating = tx.floating;
        let open = tx.open;
        let scale = self.scale;
        let cx = Cx { gfx: &self.gfx, st, motion, ctx: self.ctx, scale, lens: &self.lens };
        let target_surface = if floating {
            self.pop.as_mut()
        } else {
            self.bar.iter_mut().find(|b| b.0 == Island::Status).map(|b| &mut b.1)
        };
        if let Some(s) = target_surface {
            let _ = s.glass.move_to(Shape { rect: px(sample.rect, scale), radius: sample.radius * scale }, None);
            if settled {
                if open {
                    let _ = s.paint_quick_frame(&cx, None, 0.0, 0.0);
                }
            } else {
                let (ms, bs) = if st.cfg.custom.quick_motion_blur { (sample.motion_sigma, sample.bridge_sigma) } else { (0.0, 0.0) };
                let _ = s.paint_quick_frame(&cx, Some(sample.frame), ms, bs);
            }
        }
        if settled {
            self.quick_tx = None;
            if floating && !open {
                if let Some(s) = self.pop.take() {
                    let _ = self.panels.Children().and_then(|c| c.Remove(&s.glass.root));
                }
                self.mask(st);
            }
            None
        } else {
            Some(now + Duration::from_millis(16))
        }
    }
    pub fn raise(&self) {
        if self.side != Side::Gone {
            win::raise(self.show);
            win::raise(self.input);
        } else if !self.kept_off {
            win::raise(self.input);
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.thumbs.clear();
        self.strip = None;
        crate::uia::forget(self.input);
        crate::drop::refuse(self.input);
        win::destroy(self.input);
        win::destroy(self.show);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floating_panels_leave_their_islands_in_place() {
        let look = smooth_platform::util::SystemLook { dark: true, transparency: true, animations: true, h24: true, polish: false, accent: None };
        let mut st = State::new(Default::default(), look);
        for floating in [false, true, false] {
            st.cfg.bar.floating_panels = floating;
            for what in [What::Start, What::Home, What::Clips, What::Code, What::Shot, What::Update] {
                assert_eq!(grows_from(&st, &what), (!floating).then_some(Island::Pill));
            }
            assert_eq!(grows_from(&st, &What::Quick(Quick::Main)), (!floating).then_some(Island::Status));
            assert_eq!(grows_from(&st, &What::Widget(Island::Github)), None);
        }
    }
    #[test]
    fn the_bar_leaves_only_when_nobody_needs_it() {
        let away = Scene { away: true, ..Default::default() };
        assert_eq!(Side::of(Scene { news: true, middle: true, ..Default::default() }), Side::Here);
        assert_eq!(Side::of(away), Side::Gone);
        assert_eq!(Side::of(Scene { revealed: true, ..away }), Side::Here);
        assert_eq!(Side::of(Scene { used: true, news: true, ..away }), Side::Here);
        assert_eq!(Side::of(Scene { news: true, middle: true, ..away }), Side::Pill);
        assert_eq!(Side::of(Scene { middle: true, ..away }), Side::Panel);
        assert!(Side::Pill.shows(Island::Pill) && !Side::Pill.shows(Island::Apps));
    }
}
