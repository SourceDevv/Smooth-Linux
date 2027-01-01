//! What the settings and setup windows share: the glass toplevel with its own title bar, input, the
//! one-window lock and the controls drawn alike.
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    background_effect::{BackgroundEffectHandler, BackgroundEffectState},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{BTN_LEFT, PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{DecorationMode, Window as Toplevel, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::{error::Error, os::fd::BorrowedFd, time::Duration};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::Capability as Effect,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Inhibitors,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1 as Inhibitor,
};

use crate::config::Config;
use crate::paint::theme::Theme;
use crate::{paint::draw, sys, paint::text::Font};
use resvg::tiny_skia::{LineCap, Paint, PathBuilder, Pixmap, PixmapMut, Stroke, Transform};

/// Height of our own title bar, when the compositor draws none.
pub const HEADER: i32 = 40;
/// Text and knobs on the accent colour.
pub const DARK: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

/// Linux key codes, the same on every layout.
pub mod key {
    pub const ESC: u32 = 1;
    pub const TAB: u32 = 15;
    pub const ENTER: u32 = 28;
    pub const SPACE: u32 = 57;
    pub const KP_ENTER: u32 = 96;
    pub const UP: u32 = 103;
    pub const LEFT: u32 = 105;
    pub const RIGHT: u32 = 106;
    pub const DOWN: u32 = 108;
}

/// What a window shows, without any Wayland.
pub trait Content {
    fn title(&self) -> &'static str;
    fn size(&self) -> (i32, i32);
    /// Whether our own title bar is drawn; the height counts it.
    fn set_header(&mut self, header: bool);
    fn header(&self) -> bool;
    fn paint(&self, target: &mut PixmapMut, font: Option<&Font>, theme: &Theme, scale: u32);
    /// The left button went down. Returns whether something changed, as the next three do.
    fn press(&mut self, x: f32, y: f32) -> bool;
    fn drag(&mut self, _x: f32) -> bool {
        false
    }
    fn release(&mut self) {}
    fn scroll(&mut self, _x: f32, _y: f32, _steps: f32) -> bool {
        false
    }
    /// A key went down; `None` asks to close.
    fn key(&mut self, code: u32, shift: bool) -> Option<bool>;
    /// Input changed something.
    fn changed(&mut self) {}
    /// The window got the keyboard.
    fn focused(&mut self) {}
    /// The window lost it.
    fn unfocused(&mut self) {}
    /// While true every key goes to `record`, and the compositor's shortcuts are off.
    fn recording(&self) -> bool {
        false
    }
    /// A key went down or up while recording.
    fn record(&mut self, _sym: Keysym, _held: &Modifiers, _pressed: bool) {}
    /// Wakes the loop for work done elsewhere.
    fn wake(&self) -> Option<BorrowedFd<'_>> {
        None
    }
    fn timeout(&self) -> Option<Duration> {
        None
    }
    /// After each turn of the loop.
    fn turn(&mut self) -> Turn {
        Turn::default()
    }
}

#[derive(Default)]
pub struct Turn {
    pub redraw: bool,
    pub exit: bool,
}

/// `None` when another window of this `name` holds the lock. Held until the process ends.
pub fn lock(name: &str) -> Result<Option<std::fs::File>, Box<dyn Error>> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
    let path = std::path::Path::new(&dir).join(format!("smooth-linux-{name}-{display}.lock"));
    let file = std::fs::File::options().create(true).truncate(false).write(true).open(path)?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(file)),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A window that could be opened and has yet to run.
pub struct Window {
    queue: EventQueue<Host>,
    conn: Connection,
    host: Host,
}

/// Connect and make the toplevel; an error means no window can be shown at all.
pub fn open(app_id: &str, theme: Theme, content: impl Content + 'static) -> Result<Window, Box<dyn Error>> {
    let conn = Connection::connect_to_env().map_err(|e| format!("cannot connect to Wayland: {e}"))?;
    let (globals, queue) = registry_queue_init::<Host>(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let xdg = XdgShell::bind(&globals, &qh)?;
    let effects = BackgroundEffectState::new(&globals, &qh);

    let surface = compositor.create_surface(&qh);
    let effect = effects.get_background_effect(&surface, &qh).ok();
    let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(content.title());
    window.set_app_id(app_id);
    let (w, h) = content.size();
    let size = (w as u32, h as u32);
    window.set_min_size(Some(size));
    window.set_max_size(Some(size));
    window.commit();
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
    let activation = ActivationState::bind(&globals, &qh).ok();

    let host = Host {
        qh: qh.clone(),
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new((size.0 * size.1 * 4) as usize, &shm)?,
        compositor,
        shm,
        effects,
        effect,
        window,
        activation,
        token,
        font: Font::load(&theme.font),
        theme,
        content: Box::new(content),
        background: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        inhibitors: globals.bind(&qh, 1..=1, Quiet).ok(),
        inhibitor: None,
        scale: 1,
        configured: false,
        frame_pending: false,
        dirty: false,
        exit: false,
    };
    Ok(Window { queue, conn, host })
}

impl Window {
    pub fn run(self) -> Result<(), Box<dyn Error>> {
        let Window { mut queue, conn, mut host } = self;
        // Waited on beside the content, which the dispatch changes: a copy of its descriptor.
        let wake = host.content.wake().map(|fd| fd.try_clone_to_owned()).transpose()?;
        let wake: Vec<BorrowedFd> = wake.iter().map(std::os::fd::AsFd::as_fd).collect();
        while !host.exit {
            let timeout = host.content.timeout();
            sys::dispatch(&mut queue, &mut host, &wake, timeout)?;
            let turn = host.content.turn();
            host.dirty |= turn.redraw;
            host.exit |= turn.exit;
            host.inhibit();
            host.draw_if_dirty();
        }
        // The window goes before the content does, which may wait for work to end.
        let Host { window, content, .. } = host;
        drop(window);
        let _ = conn.flush();
        drop(content);
        Ok(())
    }
}

/// The controls drawn the same in both windows; coordinates are logical, `s` the scale.
#[derive(Clone, Copy)]
pub struct Pen<'a> {
    pub font: Option<&'a Font>,
    pub s: f32,
}

impl Pen<'_> {
    pub fn text(self, target: &mut PixmapMut, text: &str, x: f32, middle: f32, size: f32, color: [f32; 4]) {
        if let Some(font) = self.font {
            font.draw(target, text, x * self.s, middle * self.s, size * self.s, color);
        }
    }

    pub fn width(self, label: &str, size: f32) -> f32 {
        self.font.map_or(0.0, |f| f.width(label, size))
    }

    /// The size narrowed rather than let the label run into the next thing.
    pub fn fit(self, label: &str, size: f32, room: f32) -> f32 {
        size * self.font.map_or(1.0, |f| (room / f.width(label, size)).min(1.0))
    }

    pub fn rect(self, x: f32, y: f32, w: f32, h: f32) -> [f32; 4] {
        [x * self.s, y * self.s, w * self.s, h * self.s]
    }

    /// A switch ending at `right`, with "On" or "Off" beside it.
    pub fn switch(self, target: &mut PixmapMut, right: f32, middle: f32, on: bool, [r, g, b]: [f32; 3], fade: f32) {
        let s = self.s;
        let left = right - 38.0;
        let track = if on { [r, g, b, fade] } else { [1.0, 1.0, 1.0, 0.18 * fade] };
        draw::fill(target, self.rect(left, middle - 10.0, 38.0, 20.0), 10.0 * s, track);
        let knob = if on { left + 21.0 } else { left + 3.0 };
        let color = if on { [DARK[0], DARK[1], DARK[2], fade] } else { [1.0, 1.0, 1.0, 0.85 * fade] };
        draw::fill(target, self.rect(knob, middle - 7.0, 14.0, 14.0), 7.0 * s, color);
        let word = if on { "On" } else { "Off" };
        self.text(target, word, left - 10.0 - self.width(word, 12.0), middle, 12.0, [1.0, 1.0, 1.0, 0.7 * fade]);
    }

    /// A button from `left` to `right`, 28 high: `face` behind a label in `ink`.
    #[allow(clippy::too_many_arguments)]
    pub fn button(self, target: &mut PixmapMut, label: &str, left: f32, right: f32, middle: f32, face: [f32; 4], ink: [f32; 4]) {
        draw::fill(target, self.rect(left, middle - 14.0, right - left, 28.0), 9.0 * self.s, face);
        let size = self.fit(label, 12.0, right - left - 10.0);
        self.text(target, label, (left + right - self.width(label, size)) / 2.0, middle, size, ink);
    }

    /// The close cross and title of our own title bar, `width` wide.
    fn title_bar(self, target: &mut PixmapMut, title: &str, width: i32) {
        let middle = HEADER as f32 / 2.0;
        self.text(target, title, 16.0, middle, 13.0, [1.0, 1.0, 1.0, 0.9]);
        cross(target, (width - HEADER / 2) as f32 * self.s, middle * self.s, 5.0 * self.s);
    }
}

fn cross(target: &mut PixmapMut, x: f32, y: f32, r: f32) {
    let mut path = PathBuilder::new();
    path.move_to(x - r, y - r);
    path.line_to(x + r, y + r);
    path.move_to(x + r, y - r);
    path.line_to(x - r, y + r);
    if let Some(path) = path.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 220);
        let stroke = Stroke { width: r / 3.0, line_cap: LineCap::Round, ..Default::default() };
        target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// The window's glass and title bar with its content over it.
pub fn render(content: &dyn Content, theme: &Theme, font: Option<&Font>, background: &Pixmap, scale: u32) -> Pixmap {
    let mut pixels = background.clone();
    if content.header() {
        Pen { font, s: scale as f32 }.title_bar(&mut pixels.as_mut(), content.title(), content.size().0);
    }
    content.paint(&mut pixels.as_mut(), font, theme, scale);
    pixels
}

/// The window's glass, painted once per scale.
pub fn background(content: &dyn Content, theme: &Theme, scale: u32) -> Option<Pixmap> {
    let (w, h) = content.size();
    let header = content.header();
    let radius = if header { 14.0 } else { 0.0 };
    let panel = draw::Panel { size: (w, h), rect: [0.0, 0.0, w as f32, h as f32], radius, reach: 0.0, drop: 0.0, zoom: 1.0 };
    // The system's own tint: the window is not one of the pills.
    let mut look = theme.look(&Config::default(), true);
    (look.opacity, look.border) = (0.9, if header { 1.0 } else { 0.0 });
    panel.paint(&look, scale)
}

struct Host {
    qh: QueueHandle<Host>,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    effects: BackgroundEffectState,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    window: Toplevel,
    activation: Option<ActivationState>,
    /// Handed to us by the pill, to get the focus.
    token: Option<String>,
    font: Option<Font>,
    theme: Theme,
    content: Box<dyn Content>,
    background: Option<(u32, Pixmap)>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    inhibitors: Option<Inhibitors>,
    /// Only while recording; gone with the window in any case.
    inhibitor: Option<Inhibitor>,
    scale: u32,
    configured: bool,
    frame_pending: bool,
    dirty: bool,
    exit: bool,
}

impl Host {
    /// Take the compositor's shortcuts while the content records one, and give them back after.
    fn inhibit(&mut self) {
        if !self.content.recording() {
            if let Some(inhibitor) = self.inhibitor.take() {
                inhibitor.destroy();
            }
        } else if self.inhibitor.is_none()
            && let (Some(manager), Some(seat)) = (&self.inhibitors, self.seats.seats().next())
        {
            self.inhibitor = Some(manager.inhibit_shortcuts(self.window.wl_surface(), &seat, &self.qh, Quiet));
        }
    }

    /// Draw at most once per frame.
    fn draw_if_dirty(&mut self) {
        if !self.dirty || self.frame_pending || !self.configured {
            return;
        }
        self.dirty = false;
        if let Err(e) = self.try_draw() {
            eprintln!("smooth-linux: cannot draw: {e}");
            self.exit = true;
        }
    }

    fn try_draw(&mut self) -> Result<(), Box<dyn Error>> {
        if self.background.as_ref().is_none_or(|(scale, _)| *scale != self.scale) {
            let background = background(&*self.content, &self.theme, self.scale).ok_or("empty window")?;
            self.background = Some((self.scale, background));
        }
        let Some((_, background)) = &self.background else { return Ok(()) };
        let pixels = render(&*self.content, &self.theme, self.font.as_ref(), background, self.scale);
        let (w, h) = (pixels.width() as i32, pixels.height() as i32);
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        for (out, &[r, g, b, a]) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(pixels.data().as_chunks::<4>().0) {
            *out = [b, g, r, a];
        }
        let surface = self.window.wl_surface();
        if let Some(effect) = &self.effect {
            let region = Region::new(&self.compositor)?;
            let radius = if self.content.header() { 14 } else { 0 };
            let (width, height) = self.content.size();
            for [x, y, w, h] in draw::rounded_rows([0, 0, width, height], radius) {
                region.add(x, y, w, h);
            }
            let blurs = self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur));
            effect.set_blur_region(blurs.then(|| region.wl_region()));
        }
        surface.set_buffer_scale(self.scale as i32);
        surface.damage_buffer(0, 0, w, h);
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        buffer.attach_to(surface)?;
        self.window.commit();
        Ok(())
    }
}

impl WindowHandler for Host {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Toplevel) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Toplevel, configure: WindowConfigure, _: u32) {
        let header = configure.decoration_mode == DecorationMode::Client;
        if header != self.content.header() {
            self.content.set_header(header);
            self.background = None;
            let (w, h) = self.content.size();
            window.set_min_size(Some((w as u32, h as u32)));
            window.set_max_size(Some((w as u32, h as u32)));
        }
        self.configured = true;
        self.dirty = true;
        if let (Some(activation), Some(token)) = (&self.activation, self.token.take()) {
            activation.activate::<Self>(window.wl_surface(), token);
        }
    }
}

impl PointerHandler for Host {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let (x, y) = (event.position.0 as f32, event.position.1 as f32);
            let changed = match event.kind {
                PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                    self.dirty = true;
                    let bar = self.content.header() && y < HEADER as f32;
                    if bar && x >= (self.content.size().0 - HEADER) as f32 {
                        self.exit = true;
                        false
                    } else if bar {
                        if let Some(seat) = self.seats.seats().next() {
                            self.window.move_(&seat, serial);
                        }
                        false
                    } else {
                        self.content.press(x, y)
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } => {
                    self.content.release();
                    false
                }
                PointerEventKind::Motion { .. } => self.content.drag(x),
                PointerEventKind::Axis { vertical, .. } => {
                    // A wheel notch arrives as 120ths; touchpads as distance.
                    let steps = if vertical.value120 != 0 { vertical.value120 as f32 / 120.0 } else { (vertical.absolute / 10.0) as f32 };
                    let steps = if steps == 0.0 { 0.0 } else { steps.signum() };
                    self.content.scroll(x, y, steps)
                }
                _ => false,
            };
            if changed {
                self.dirty = true;
                self.content.changed();
            }
        }
    }
}

/// For what we are not told anything by.
struct Quiet;

impl Dispatch2<Inhibitors, Host> for Quiet {
    fn event(&self, _: &mut Host, _: &Inhibitors, _: <Inhibitors as wayland_client::Proxy>::Event, _: &Connection, _: &QueueHandle<Host>) {}
}

impl Dispatch2<Inhibitor, Host> for Quiet {
    fn event(&self, _: &mut Host, _: &Inhibitor, _: <Inhibitor as wayland_client::Proxy>::Event, _: &Connection, _: &QueueHandle<Host>) {}
}

/// Controls go by the key's code, which is where it is on every layout; recording by its symbol.
impl KeyboardHandler for Host {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        self.content.focused();
        self.dirty = true;
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.content.unfocused();
        self.dirty = true;
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.content.recording() {
            self.content.record(event.keysym, &self.modifiers, true);
        } else {
            match self.content.key(event.raw_code, self.modifiers.shift) {
                Some(true) => self.content.changed(),
                Some(false) => {}
                None => self.exit = true,
            }
        }
        self.dirty = true;
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.content.recording() {
            self.content.record(event.keysym, &self.modifiers, false);
            self.dirty = true;
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl SeatHandler for Host {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seats.get_keyboard(qh, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(e) => eprintln!("smooth-linux: no keyboard: {e}"),
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for Host {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if surface == self.window.wl_surface() {
            self.scale = factor.max(1) as u32;
            self.dirty = true;
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Host {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl BackgroundEffectHandler for Host {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {
        self.dirty = true;
    }
}

impl ActivationHandler for Host {
    type RequestUdata = ();
    fn new_token(&mut self, _: String, _: &RequestData<()>) {}
}

impl ShmHandler for Host {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Host {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Host);
smithay_client_toolkit::delegate_dispatch2!(Host);
