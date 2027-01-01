//! A window dragged out of the preview, to bring it to the desktop shown where it is let go. Its
//! card follows the pointer, and an outline marks where the window will be.
//! The gesture and its looks are ported from Smooth (crates/shell/src/overlay.rs and input.rs, by
//! fursonek, GPL-3.0).
//!
//! Each screen has an overlay of its own while the drag lasts: one see-through surface with the card
//! and the pieces of the outline as subsurfaces. The pointer only moves and crops them, so no screen
//! sized picture is ever painted.
use crate::paint::draw;
use crate::panels::panel::sample;
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData, Region, SurfaceData},
    dispatch2::Dispatch2,
    reexports::protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceData},
    },
    shm::{Shm, slot::Buffer, slot::SlotPool},
};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{wl_callback::WlCallback, wl_output::WlOutput, wl_shm, wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

/// How far a pressed card goes before it is carried, at zoom 1. Less is still a click.
const FAR: f64 = 14.0;
/// The outline's spring: natural frequency in rad/s and damping ratio.
const FOLLOW: (f32, f32) = (22.0, 0.82);
/// Fades, and the card's way out.
const FADE: Duration = Duration::from_millis(140);
/// The outline's corner radius, and the one it opens out of the card with.
const RADIUS: f32 = 11.0;
const FROM_RADIUS: f32 = 15.0;
const INSET: i32 = 3;
const LINE: u32 = 2;

/// Whether a press at `from` has become a drag at `to`.
pub fn hauls(from: (f64, f64), to: (f64, f64), zoom: f32) -> bool {
    (to.0 - from.0).hypot(to.1 - from.1) > FAR * f64::from(zoom)
}

fn contains([x, y, w, h]: [i32; 4], (px, py): (f64, f64)) -> bool {
    (f64::from(x)..f64::from(x + w)).contains(&px) && (f64::from(y)..f64::from(y + h)).contains(&py)
}

fn clip([x, y, w, h]: [i32; 4], [sx, sy, sw, sh]: [i32; 4]) -> Option<[i32; 4]> {
    let (left, top) = (x.max(sx), y.max(sy));
    let (right, bottom) = ((x + w).min(sx + sw), (y + h).min(sy + sh));
    (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
}

/// The screen the pointer drops on; none over a pill or the place the preview was, where letting go
/// changes nothing.
pub fn target(at: (f64, f64), screens: &[[i32; 4]], blockers: &[[i32; 4]]) -> Option<usize> {
    if blockers.iter().any(|&b| contains(b, at)) {
        return None;
    }
    screens.iter().position(|&s| contains(s, at))
}

/// The screen with the centre of `rect`.
fn home([x, y, w, h]: [i32; 4], screens: &[[i32; 4]]) -> Option<usize> {
    target((f64::from(x + w / 2), f64::from(y + h / 2)), screens, &[])
}

/// Where a window at `rect`, on the screen `from`, will be once on the screen `to`, as far as it
/// shows there. On another screen this is about where KWin's sendToOutput puts it: its centre as far
/// over the screen as before, and inside it.
pub fn landing(rect: [i32; 4], from: [i32; 4], to: [i32; 4]) -> Option<[i32; 4]> {
    let [x, y, w, h] = rect;
    if w <= 0 || h <= 0 {
        return None;
    }
    if from == to {
        return clip(rect, to);
    }
    let place = |at: i32, size: i32, (old, was): (i32, i32), (new, is): (i32, i32)| {
        let centre = f64::from(at - old) + f64::from(size) / 2.0;
        let left = f64::from(new) + centre * f64::from(is) / f64::from(was.max(1)) - f64::from(size) / 2.0;
        (left.round() as i32).min(new + is - size).max(new)
    };
    let moved = [place(x, w, (from[0], from[2]), (to[0], to[2])), place(y, h, (from[1], from[3]), (to[1], to[3])), w, h];
    clip(moved, to)
}

/// A rectangle and its radius on a spring, in global logical pixels, with its opacity.
#[derive(Clone, Copy)]
struct Glide {
    from: [f32; 5],
    velocity: [f32; 5],
    to: [f32; 5],
    start: Instant,
    alpha: f32,
    alpha_to: f32,
    animate: bool,
}

impl Glide {
    /// It opens out of `from`, unless nothing is to move.
    fn new(from: [f32; 5], to: [f32; 5], now: Instant, animate: bool) -> Glide {
        let from = if animate { from } else { to };
        Glide { from, velocity: [0.0; 5], to, start: now, alpha: if animate { 0.0 } else { 1.0 }, alpha_to: 1.0, animate }
    }

    /// Values and speeds at `now`.
    fn at(&self, now: Instant) -> [(f32, f32); 5] {
        let t = now.saturating_duration_since(self.start).as_secs_f32();
        let settled = !self.animate || t * FOLLOW.0 * FOLLOW.1 > 7.5;
        std::array::from_fn(|i| if settled { (self.to[i], 0.0) } else { sample(FOLLOW, self.from[i], self.velocity[i], self.to[i], t) })
    }

    /// Head somewhere else, from where it is and at the speed it has.
    fn go(&mut self, to: [f32; 5], now: Instant) {
        if self.to != to {
            let at = self.at(now);
            (self.from, self.velocity, self.to, self.start) = (at.map(|v| v.0), at.map(|v| v.1), to, now);
        }
    }

    fn fade(&mut self, dt: f32) {
        let step = if self.animate { dt / FADE.as_secs_f32() } else { 1.0 };
        self.alpha = if self.alpha_to > self.alpha { (self.alpha + step).min(self.alpha_to) } else { (self.alpha - step).max(self.alpha_to) };
    }

    fn moving(&self, now: Instant) -> bool {
        self.alpha != self.alpha_to || self.at(now) != self.to.map(|v| (v, 0.0))
    }
}

/// Protocol objects that send nothing we need.
pub struct Quiet;

macro_rules! quiet {
    ($($object:ty),*) => {$(
        impl<D> Dispatch2<$object, D> for Quiet {
            fn event(&self, _: &mut D, _: &$object, _: <$object as wayland_client::Proxy>::Event, _: &Connection, _: &QueueHandle<D>) {}
        }
    )*};
}
quiet!(WlSubcompositor, WlSubsurface, WpViewporter, WpViewport);

/// What the overlays ask of the program's state.
pub trait Handler:
    Dispatch<WlSurface, SurfaceData<()>>
    + Dispatch<WlSubsurface, Quiet>
    + Dispatch<WpViewport, Quiet>
    + Dispatch<WlCallback, FrameCallbackData>
    + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
    + LayerShellHandler
    + 'static
{
}
impl<D> Handler for D where
    D: Dispatch<WlSurface, SurfaceData<()>>
        + Dispatch<WlSubsurface, Quiet>
        + Dispatch<WpViewport, Quiet>
        + Dispatch<WlCallback, FrameCallbackData>
        + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
        + LayerShellHandler
        + 'static
{
}

/// What the compositor has to offer for a drag.
pub struct Tools {
    pub subcompositor: WlSubcompositor,
    pub viewporter: WpViewporter,
}

/// A subsurface that is placed and cropped.
struct Piece {
    surface: WlSurface,
    sub: WlSubsurface,
    viewport: WpViewport,
    /// Kept while it is attached.
    buffer: Option<Buffer>,
}

impl Piece {
    fn new<D: Handler>(tools: &Tools, compositor: &CompositorState, parent: &WlSurface, qh: &QueueHandle<D>) -> Option<Piece> {
        // Nothing here ever takes the pointer.
        let nothing = Region::new(compositor).ok()?;
        let surface = compositor.create_surface(qh);
        surface.set_input_region(Some(nothing.wl_region()));
        let sub = tools.subcompositor.get_subsurface(&surface, parent, qh, Quiet);
        let viewport = tools.viewporter.get_viewport(&surface, qh, Quiet);
        Some(Piece { surface, sub, viewport, buffer: None })
    }

    /// New pixels: the part `[x, y, width, height]` of `from`, in the buffer's byte order.
    fn paint(&mut self, pool: &mut SlotPool, from: &Pixmap, [x, y, width, height]: [u32; 4], alpha: f32) {
        let Ok((buffer, canvas)) = pool.create_buffer(width as i32, height as i32, width as i32 * 4, wl_shm::Format::Argb8888) else { return };
        let fade = ((alpha * 256.0) as u32).min(256);
        let (stride, row) = (from.width() as usize * 4, width as usize * 4);
        for (line, to) in canvas.chunks_exact_mut(row).take(height as usize).enumerate() {
            let start = (y as usize + line) * stride + x as usize * 4;
            for (to, &from) in to.iter_mut().zip(&from.data()[start..start + row]) {
                *to = ((u32::from(from) * fade) >> 8) as u8;
            }
        }
        if buffer.attach_to(&self.surface).is_ok() {
            self.surface.damage_buffer(0, 0, width as i32, height as i32);
            self.buffer = Some(buffer);
        }
    }

    /// Show its buffer at `[x, y, w, h]` of the parent.
    fn place(&self, [x, y, w, h]: [i32; 4]) {
        self.sub.set_position(x, y);
        self.viewport.set_destination(w, h);
        self.surface.commit();
    }

    fn hide(&mut self) {
        if self.buffer.is_some() {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
            self.buffer = None;
        }
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.sub.destroy();
        self.surface.destroy();
    }
}

/// The card on the pointer, painted once.
pub struct Card {
    /// In the buffer's byte order, with room for its shadow.
    pub picture: Pixmap,
    /// Room around the card in the picture, and the card's size and corner radius, logical.
    pub margin: i32,
    pub size: (i32, i32),
    pub radius: i32,
}

/// The overlay of one screen.
struct Screen {
    // Before the layer surface, whose children they are.
    /// Top left, top, top right, left, middle, right, bottom left, bottom, bottom right.
    outline: Vec<Piece>,
    card: Piece,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    /// The see-through pixel that maps the parent.
    viewport: WpViewport,
    base: Option<Buffer>,
    layer: LayerSurface,
    output: WlOutput,
    name: Option<String>,
    rect: [i32; 4],
    scale: u32,
    pool: SlotPool,
    /// Opacity the card's buffer was made with.
    card_alpha: f32,
    glide: Option<Glide>,
    /// Corner in pixels and opacity the outline's buffers were made with.
    made: (u32, f32),
    pending: bool,
    last: Instant,
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Before their surface goes.
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
        self.viewport.destroy();
    }
}

/// A screen to put an overlay on.
pub struct Output {
    pub output: WlOutput,
    pub name: Option<String>,
    pub rect: [i32; 4],
    pub scale: u32,
}

/// The window on its way.
pub struct Cargo {
    pub uuid: String,
    pub card: Card,
    /// Where on the card it is held, and where the pointer is, in global logical pixels.
    pub grip: (f64, f64),
    pub at: (f64, f64),
    /// The window's rectangle, and the places where letting go changes nothing.
    pub window: [i32; 4],
    pub blockers: Vec<[i32; 4]>,
}

/// Where a drop goes.
pub struct Dropped {
    pub uuid: String,
    pub output: WlOutput,
    pub name: Option<String>,
    /// The window is on another screen than this one.
    pub crosses: bool,
}

pub struct State {
    tools: Option<Tools>,
    screens: Vec<Screen>,
    cargo: Option<Cargo>,
    /// The card once let go: where it stood, what it looked like and since when.
    leaving: Option<((f64, f64), Card, Instant)>,
    animate: bool,
    accent: [f32; 3],
}

impl State {
    /// Without the tools a card cannot be dragged, only clicked.
    pub fn new(tools: Option<Tools>) -> State {
        State { tools, screens: Vec::new(), cargo: None, leaving: None, animate: true, accent: [0.0; 3] }
    }

    pub fn carried(&self) -> Option<&str> {
        self.cargo.as_ref().map(|c| c.uuid.as_str())
    }

    /// Take `cargo` up, with an overlay on every screen; false when that cannot be done.
    pub fn take<D: Handler>(
        &mut self,
        cargo: Cargo,
        outputs: Vec<Output>,
        (compositor, layer_shell, shm): (&CompositorState, &LayerShell, &Shm),
        effect: impl Fn(&WlSurface) -> Option<ExtBackgroundEffectSurfaceV1>,
        qh: &QueueHandle<D>,
        (animate, accent): (bool, [f32; 3]),
    ) -> bool {
        let Some(tools) = &self.tools else { return false };
        // The one on its way out goes at once.
        self.screens.clear();
        self.leaving = None;
        for Output { output, name, rect, scale } in outputs {
            let (Ok(nothing), Ok(pool)) = (Region::new(compositor), SlotPool::new(1 << 20, shm)) else { continue };
            let surface = compositor.create_surface(qh);
            let layer = layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some(crate::NAMESPACE), Some(&output));
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            // The whole screen, whatever others reserve.
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.set_size(0, 0);
            let parent = layer.wl_surface();
            parent.set_input_region(Some(nothing.wl_region()));
            let piece = || Piece::new(tools, compositor, parent, qh);
            let outline: Vec<Piece> = (0..9).filter_map(|_| piece()).collect();
            // Made last, so it lies over the outline.
            let Some(card) = piece().filter(|_| outline.len() == 9) else { continue };
            let viewport = tools.viewporter.get_viewport(parent, qh, Quiet);
            let effect = effect(parent);
            layer.commit();
            self.screens.push(Screen { outline, card, effect, viewport, base: None, layer, output, name, rect, scale, pool, card_alpha: 0.0, glide: None, made: (0, 0.0), pending: false, last: Instant::now() });
        }
        if self.screens.is_empty() {
            return false;
        }
        (self.cargo, self.animate, self.accent) = (Some(cargo), animate, accent);
        true
    }

    fn screen(&self, surface: &WlSurface) -> Option<usize> {
        self.screens.iter().position(|s| s.layer.wl_surface() == surface)
    }

    pub fn owns(&self, surface: &WlSurface) -> bool {
        self.screen(surface).is_some()
    }

    pub fn configured<D: Handler>(&mut self, surface: &WlSurface, size: (u32, u32), compositor: &CompositorState, qh: &QueueHandle<D>) {
        let Some(i) = self.screen(surface) else { return };
        let screen = &mut self.screens[i];
        screen.viewport.set_destination(size.0.max(1) as i32, size.1.max(1) as i32);
        if screen.base.is_none() {
            let Ok((buffer, canvas)) = screen.pool.create_buffer(1, 1, 4, wl_shm::Format::Argb8888) else { return };
            canvas.fill(0);
            if buffer.attach_to(screen.layer.wl_surface()).is_err() {
                return;
            }
            screen.base = Some(buffer);
        }
        self.draw(i, compositor, qh);
    }

    /// The compositor took a surface back.
    pub fn closed(&mut self, surface: &WlSurface) {
        self.screens.retain(|s| s.layer.wl_surface() != surface);
    }

    pub fn output_gone(&mut self, output: &WlOutput) {
        self.screens.retain(|s| &s.output != output);
    }

    /// The pointer is at `at`.
    pub fn follow<D: Handler>(&mut self, at: (f64, f64), compositor: &CompositorState, qh: &QueueHandle<D>) {
        let Some(cargo) = &mut self.cargo else { return };
        cargo.at = at;
        self.draw_all(compositor, qh);
    }

    pub fn frame<D: Handler>(&mut self, surface: &WlSurface, compositor: &CompositorState, qh: &QueueHandle<D>) {
        let Some(i) = self.screen(surface) else { return };
        self.screens[i].pending = false;
        self.draw(i, compositor, qh);
    }

    /// Let go of the window: says where it drops, if anywhere, and the card pops out.
    pub fn release<D: Handler>(&mut self, compositor: &CompositorState, qh: &QueueHandle<D>) -> Option<Dropped> {
        let cargo = self.cargo.as_ref()?;
        let rects: Vec<[i32; 4]> = self.screens.iter().map(|s| s.rect).collect();
        let dropped = target(cargo.at, &rects, &cargo.blockers).map(|i| {
            let s = &self.screens[i];
            Dropped { uuid: cargo.uuid.clone(), output: s.output.clone(), name: s.name.clone(), crosses: home(cargo.window, &rects).is_some_and(|own| own != i) }
        });
        self.cancel(compositor, qh);
        dropped
    }

    /// The card pops out where it is and the outline goes.
    pub fn cancel<D: Handler>(&mut self, compositor: &CompositorState, qh: &QueueHandle<D>) {
        let Some(cargo) = self.cargo.take() else { return };
        if !self.animate {
            self.screens.clear();
            return;
        }
        self.leaving = Some(((cargo.at.0 - cargo.grip.0, cargo.at.1 - cargo.grip.1), cargo.card, Instant::now()));
        self.draw_all(compositor, qh);
    }

    /// When the overlays on their way out are to go, whether or not frames still come.
    pub fn deadline(&self) -> Option<Instant> {
        self.leaving.as_ref().map(|(_, _, since)| *since + FADE)
    }

    pub fn tick(&mut self, now: Instant) {
        if self.deadline().is_some_and(|at| now >= at) {
            self.leaving = None;
            self.screens.clear();
        }
    }

    fn draw_all<D: Handler>(&mut self, compositor: &CompositorState, qh: &QueueHandle<D>) {
        for i in 0..self.screens.len() {
            self.draw(i, compositor, qh);
        }
    }

    /// Bring the overlay of screen `i` to what is to be seen now.
    fn draw<D: Handler>(&mut self, i: usize, compositor: &CompositorState, qh: &QueueHandle<D>) {
        let now = Instant::now();
        let rects: Vec<[i32; 4]> = self.screens.iter().map(|s| s.rect).collect();
        let (animate, accent) = (self.animate, self.accent);
        let carried = self.cargo.as_ref().map(|c| ((c.at.0 - c.grip.0, c.at.1 - c.grip.1), &c.card, 1.0, 1.0));
        let popping = self.leaving.as_ref().map(|(at, card, since)| {
            let gone = (now.saturating_duration_since(*since).as_secs_f32() / FADE.as_secs_f32()).min(1.0);
            (*at, card, 1.0 - gone, 1.0 - 0.04 * f64::from(gone))
        });
        let Some((corner, card, alpha, size)) = carried.or(popping) else { return };
        // Where the outline goes, if that is on this screen.
        let to = self.cargo.as_ref().and_then(|c| {
            let on = target(c.at, &rects, &c.blockers).filter(|&on| on == i)?;
            let [x, y, w, h] = landing(c.window, rects[home(c.window, &rects).unwrap_or(on)], rects[on])?;
            Some([x + INSET, y + INSET, (w - INSET * 2).max(1), (h - INSET * 2).max(1)])
        });
        let screen = &mut self.screens[i];
        if screen.base.is_none() {
            return;
        }
        let dt = now.saturating_duration_since(screen.last).as_secs_f32().min(0.034);
        screen.last = now;
        let [sx, sy, sw, sh] = screen.rect;

        // The card: its part on this screen.
        let (cw, ch) = card.size;
        let centre = (corner.0 + f64::from(cw) / 2.0, corner.1 + f64::from(ch) / 2.0);
        let (ww, wh) = (f64::from(cw + card.margin * 2) * size, f64::from(ch + card.margin * 2) * size);
        let whole = [(centre.0 - ww / 2.0).round() as i32, (centre.1 - wh / 2.0).round() as i32, ww.round() as i32, wh.round() as i32];
        let mut blur = None;
        match clip(whole, screen.rect).filter(|_| alpha > 0.0) {
            Some([x, y, w, h]) => {
                if screen.card.buffer.is_none() || screen.card_alpha != alpha {
                    let all = [0, 0, card.picture.width(), card.picture.height()];
                    screen.card.paint(&mut screen.pool, &card.picture, all, alpha);
                    screen.card_alpha = alpha;
                }
                let pixels = |v: i32, of: u32, whole: i32| f64::from(v) * f64::from(of) / f64::from(whole);
                screen.card.viewport.set_source(
                    pixels(x - whole[0], card.picture.width(), whole[2]),
                    pixels(y - whole[1], card.picture.height(), whole[3]),
                    pixels(w, card.picture.width(), whole[2]),
                    pixels(h, card.picture.height(), whole[3]),
                );
                screen.card.place([x - sx, y - sy, w, h]);
                let glass = [whole[0] + card.margin - sx, whole[1] + card.margin - sy, cw, ch];
                // Only what is on this screen, and not behind a card on its way out.
                if self.cargo.is_some() && screen.effect.is_some() {
                    blur = Region::new(compositor).ok().inspect(|region| {
                        for [x, y, w, h] in draw::rounded_rows(glass, card.radius) {
                            region.add(x, y, w, h);
                        }
                    });
                }
            }
            None => screen.card.hide(),
        }
        if let Some(effect) = &screen.effect {
            effect.set_blur_region(blur.as_ref().map(Region::wl_region));
        }

        // The outline: it opens out of the card, glides, and fades where there is no target.
        let five = |[x, y, w, h]: [i32; 4], r: f32| [x as f32, y as f32, w as f32, h as f32, r];
        match (to, &mut screen.glide) {
            (Some(to), Some(glide)) => {
                glide.go(five(to, RADIUS), now);
                glide.alpha_to = 1.0;
            }
            (Some(to), none) => {
                let from = [corner.0.round() as i32, corner.1.round() as i32, cw, ch];
                *none = Some(Glide::new(five(from, FROM_RADIUS), five(to, RADIUS), now, animate));
            }
            (None, Some(glide)) => glide.alpha_to = 0.0,
            (None, None) => {}
        }
        let mut moving = self.leaving.is_some();
        if let Some(glide) = &mut screen.glide {
            glide.fade(dt);
            let [x, y, w, h, radius] = glide.at(now).map(|v| v.0);
            let rect = [x.round() as i32, y.round() as i32, w.round() as i32, h.round() as i32];
            // A spring goes a little past: never onto the next screen.
            match clip(rect, [sx, sy, sw, sh]).filter(|_| glide.alpha > 0.0) {
                Some([x, y, w, h]) => {
                    let paint = (radius.max(1.0), glide.alpha, accent, screen.scale);
                    outline(&mut screen.outline, &mut screen.pool, &mut screen.made, [x - sx, y - sy, w, h], paint);
                }
                None => screen.outline.iter_mut().for_each(Piece::hide),
            }
            moving |= glide.moving(now);
            if glide.alpha == 0.0 && glide.alpha_to == 0.0 {
                screen.glide = None;
            }
        }

        let parent = screen.layer.wl_surface();
        if moving && !screen.pending {
            parent.frame(qh, FrameCallbackData(parent.clone()));
            screen.pending = true;
        }
        // Takes the subsurfaces' new state with it, all at once.
        screen.layer.commit();
    }
}

/// The outline at `[x, y, w, h]` of the screen, as nine pieces: corners painted once per radius and
/// opacity, edges and middle a pixel wide and stretched.
fn outline(pieces: &mut [Piece], pool: &mut SlotPool, made: &mut (u32, f32), [x, y, w, h]: [i32; 4], (radius, alpha, [r, g, b], scale): (f32, f32, [f32; 3], u32)) {
    let corner = (radius.ceil() as i32).min(w / 2).min(h / 2);
    let pixels = corner.max(0) as u32 * scale;
    if corner > 0 && (*made != (pixels, alpha) || pieces[0].buffer.is_none()) {
        let side = pixels * 2 + 1;
        let Some(mut picture) = Pixmap::new(side, side) else { return };
        let s = scale as f32;
        let all = [0.0, 0.0, side as f32, side as f32];
        // Blue first, as the buffer has it.
        draw::fill(&mut picture.as_mut(), all, radius * s, [b, g, r, 0.12]);
        draw::ring(&mut picture.as_mut(), all, radius * s, (LINE * scale) as f32, [b, g, r, 1.0]);
        let spans = [(0, pixels), (pixels, 1), (pixels + 1, pixels)];
        for (n, piece) in pieces.iter_mut().enumerate() {
            let ((px, pw), (py, ph)) = (spans[n % 3], spans[n / 3]);
            piece.paint(pool, &picture, [px, py, pw, ph], alpha);
        }
        *made = (pixels, alpha);
    }
    let columns = [(x, corner), (x + corner, w - corner * 2), (x + w - corner, corner)];
    let rows = [(y, corner), (y + corner, h - corner * 2), (y + h - corner, corner)];
    for (n, piece) in pieces.iter_mut().enumerate() {
        let ((px, pw), (py, ph)) = (columns[n % 3], rows[n / 3]);
        if pw > 0 && ph > 0 && piece.buffer.is_some() {
            piece.place([px, py, pw, ph]);
        } else {
            piece.hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: [i32; 4] = [0, 0, 2560, 1440];
    const RIGHT: [i32; 4] = [2560, 0, 1920, 1080];

    #[test]
    fn a_press_becomes_a_drag_only_far_enough() {
        assert!(!hauls((10.0, 10.0), (24.0, 10.0), 1.0), "still a click");
        assert!(hauls((10.0, 10.0), (24.1, 10.0), 1.0));
        assert!(hauls((0.0, 0.0), (11.0, 11.0), 1.0), "in any direction");
        assert!(!hauls((0.0, 0.0), (20.0, 0.0), 1.5));
    }

    #[test]
    fn nothing_is_dropped_over_a_pill_or_where_the_preview_was() {
        let blockers = [[1000, 1390, 500, 50], [900, 1200, 700, 150]];
        let on = |at| target(at, &[LEFT, RIGHT], &blockers);
        assert_eq!(on((100.0, 100.0)), Some(0));
        assert_eq!(on((3000.0, 100.0)), Some(1));
        assert_eq!(on((1100.0, 1400.0)), None, "the bar");
        assert_eq!(on((950.0, 1250.0)), None, "the preview's place");
        assert_eq!(on((3000.0, 1200.0)), None, "no screen there");
    }

    #[test]
    fn the_outline_is_the_window_or_where_it_lands_on_the_other_screen() {
        let window = [100, 100, 800, 600];
        assert_eq!(landing(window, LEFT, LEFT), Some(window));
        assert_eq!(landing([-100, 100, 800, 600], LEFT, LEFT), Some([0, 100, 700, 600]), "clipped");
        let centred = [880, 420, 800, 600];
        assert_eq!(landing(centred, LEFT, RIGHT), Some([3120, 240, 800, 600]), "the centre stays the centre");
        assert_eq!(landing([2400, 1300, 800, 600], LEFT, RIGHT), Some([3680, 480, 800, 600]), "inside");
        assert_eq!(landing([0, 0, 2560, 1440], LEFT, RIGHT), Some(RIGHT), "larger than the screen");
        assert_eq!(landing([0, 0, 0, 0], LEFT, LEFT), None);
    }

    #[test]
    fn the_outline_opens_out_of_the_card_and_settles() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let (card, window) = ([10.0, 20.0, 150.0, 120.0, FROM_RADIUS], [500.0, 300.0, 800.0, 600.0, RADIUS]);
        let mut glide = Glide::new(card, window, t, true);
        assert_eq!(glide.at(t).map(|v| v.0.round()), card);
        assert_eq!(glide.alpha, 0.0);
        glide.fade(0.07);
        assert!((glide.alpha - 0.5).abs() < 1e-3);
        glide.fade(0.2);
        let half = glide.at(at(80));
        assert!(half[0].0 > 10.0 && half[0].0 < 500.0 && glide.moving(at(80)));
        assert_eq!(glide.at(at(1000)).map(|v| v.0), window);
        assert!(!glide.moving(at(1000)));
        // Another place sets off from where it is.
        glide.go(card, at(80));
        assert_eq!(glide.at(at(80))[0].0, half[0].0);
        let still = Glide::new(card, window, t, false);
        assert_eq!((still.at(t).map(|v| v.0), still.alpha), (window, 1.0), "no animation");
    }
}
