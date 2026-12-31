//! The clipboard history, in place of Klipper: every copy is read through data control, and Meta+V
//! opens the list. It has a thread and a connection to the compositor of its own. No pipe to an app
//! is ever waited on, and nothing of what was copied is logged or written to disk.
use crate::panels::cliplist::{self, Ask, History, List, Offered, Parts};
use crate::paint::draw::{self, Geometry, Panel};
use crate::paint::ease::Eases;
use crate::panels::home::Key;
use crate::panels::panel::MENU_ZOOM;
use crate::{notify::osd, sys};
use dbus::Message;
use dbus::channel::Channel;
use resvg::tiny_skia::{PixmapPaint, Transform};
use rustix::event::{EventfdFlags, eventfd, epoll};
use rustix::io::Errno;
use smithay_client_toolkit::{
    background_effect::{BackgroundEffectHandler, BackgroundEffectState},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{BTN_LEFT, CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::error::Error;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    backend::ObjectData,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::Capability as Effect,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self as device, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::{self as manager, ExtDataControlManagerV1},
    ext_data_control_offer_v1::{self as offer, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self as source, ExtDataControlSourceV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::{self, WpViewport},
    wp_viewporter::{self, WpViewporter},
};

/// How long an app may take to hand over a copy, and to take one.
const READ: Duration = Duration::from_secs(2);
const WRITE: Duration = Duration::from_secs(10);
/// The most copies being read, and pastes being written, at once.
const READS: usize = 4;
const WRITES: usize = 32;
const FADE: Duration = Duration::from_millis(150);

/// Wakes the thread when the shortcut is pressed.
static PRESSED: OnceLock<OwnedFd> = OnceLock::new();

/// Open the panel, or close it.
pub fn press() {
    if let Some(wake) = PRESSED.get() {
        let _ = rustix::io::write(wake, &1_u64.to_ne_bytes());
    }
}

/// Take what there is of a pipe that does not block. Whether it has ended; `None` to give it up,
/// as when it holds more than `limit`.
fn drain(fd: &OwnedFd, data: &mut Vec<u8>, limit: usize) -> Option<bool> {
    let mut chunk = [0; 1 << 16];
    loop {
        match rustix::io::read(fd, &mut chunk) {
            Ok(0) => return Some(true),
            Ok(n) if data.len() + n > limit => return None,
            Ok(n) => data.extend_from_slice(&chunk[..n]),
            Err(Errno::AGAIN) => return Some(false),
            Err(Errno::INTR) => {}
            Err(_) => return None,
        }
    }
}

/// Write what fits in a pipe that does not block; whether that is the end of it, also because the
/// app closed it. Rust ignores SIGPIPE, so that is only an error here.
fn feed(fd: &OwnedFd, data: &[u8], at: &mut usize) -> bool {
    while *at < data.len() {
        match rustix::io::write(fd, &data[*at..]) {
            Ok(n) => *at += n,
            Err(Errno::AGAIN) => return false,
            Err(Errno::INTR) => {}
            Err(_) => return true,
        }
    }
    true
}

fn nonblocking(fd: &OwnedFd) -> rustix::io::Result<()> {
    rustix::fs::fcntl_setfl(fd, rustix::fs::fcntl_getfl(fd)? | rustix::fs::OFlags::NONBLOCK)
}

struct Source {
    mime: &'static str,
    /// Gone once it has ended.
    fd: Option<OwnedFd>,
    data: Vec<u8>,
}

/// A copy being read from the app that has it.
struct Read {
    seq: u64,
    until: Instant,
    pipes: Vec<Source>,
}

/// A paste being written to an app.
struct Write {
    fd: OwnedFd,
    data: Arc<[u8]>,
    at: usize,
    until: Instant,
}

/// The data of our objects without any of their own.
struct Control;
struct OfferData(Mutex<Offered>);
struct SourceData(Parts);

struct Shown {
    layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    /// Clear surfaces over every screen, under the panel: a click on one is a click outside.
    outside: Vec<(LayerSurface, WpViewport)>,
    output: wl_output::WlOutput,
    style: osd::Style,
    geo: Geometry,
    /// Distance of the panel from the bottom of the screen's free area.
    lift: i32,
    scale: u32,
    list: List,
    size: (i32, i32),
    fade: Eases<()>,
    closing: bool,
    configured: bool,
    frame_pending: bool,
}

struct Clipboard {
    qh: QueueHandle<Clipboard>,
    conn: Connection,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    effects: BackgroundEffectState,
    viewporter: WpViewporter,
    pool: SlotPool,
    /// To ask which screen is active and whether Klipper runs.
    bus: Option<Channel>,
    manager: ExtDataControlManagerV1,
    device: Option<ExtDataControlDeviceV1>,
    history: History,
    /// The offer of what is on the clipboard now, and whether there is nothing on it.
    offer: Option<ExtDataControlOfferV1>,
    empty: bool,
    /// Our source while the clipboard is ours, and the number of the entry it serves.
    owned: Option<(ExtDataControlSourceV1, u64)>,
    reads: Vec<Read>,
    writes: Vec<Write>,
    /// Holds every pipe, so that one descriptor says when any of them is ready.
    pipes: Rc<OwnedFd>,
    shown: Option<Shown>,
    pointer: Option<ThemedPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    repeat: Option<(Duration, Duration)>,
    held: Option<(KeyEvent, Instant)>,
}

impl Clipboard {
    fn watch(&self, fd: &OwnedFd, flags: epoll::EventFlags) -> bool {
        epoll::add(&self.pipes, fd, epoll::EventData::new_u64(0), flags).is_ok()
    }

    /// The app may hold on to the other end, so closing alone would not take it out.
    fn forget(pipes: &OwnedFd, fd: &OwnedFd) {
        let _ = epoll::delete(pipes, fd);
    }

    fn selected(&mut self, offer: Option<ExtDataControlOfferV1>) {
        if let Some(old) = self.offer.take() {
            old.destroy();
        }
        self.empty = offer.is_none();
        let Some(offer) = offer else { return self.offer_again() };
        if let Some(data) = offer.data::<OfferData>() {
            let (own, wanted) = {
                let offered = data.0.lock().unwrap_or_else(|e| e.into_inner());
                (offered.own(), offered.wanted())
            };
            if !own {
                let seq = self.history.copied();
                self.read(&offer, seq, wanted);
            }
        }
        self.offer = Some(offer);
    }

    fn read(&mut self, offer: &ExtDataControlOfferV1, seq: u64, wanted: Vec<&'static str>) {
        let mut pipes = Vec::new();
        for mime in wanted {
            let Ok((read, write)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC) else { return };
            if nonblocking(&read).is_err() || !self.watch(&read, epoll::EventFlags::IN) {
                return;
            }
            offer.receive(mime.into(), write.as_fd());
            pipes.push(Source { mime, fd: Some(read), data: Vec::new() });
        }
        if pipes.is_empty() {
            return;
        }
        if self.reads.len() == READS {
            self.drop_read(0);
        }
        self.reads.push(Read { seq, until: Instant::now() + READ, pipes });
    }

    fn drop_read(&mut self, i: usize) -> Read {
        let read = self.reads.remove(i);
        read.pipes.iter().filter_map(|p| p.fd.as_ref()).for_each(|fd| Clipboard::forget(&self.pipes, fd));
        read
    }

    /// Move what the pipes are ready for, and keep the copies that have arrived whole.
    fn pump(&mut self, now: Instant) {
        let mut i = 0;
        let mut arrived = false;
        while i < self.reads.len() {
            let mut failed = now >= self.reads[i].until;
            for pipe in &mut self.reads[i].pipes {
                let Some(fd) = &pipe.fd else { continue };
                match drain(fd, &mut pipe.data, cliplist::limit(pipe.mime)) {
                    Some(true) => {
                        Clipboard::forget(&self.pipes, fd);
                        pipe.fd = None;
                    }
                    Some(false) => {}
                    None => failed = true,
                }
            }
            if failed {
                self.drop_read(i);
            } else if self.reads[i].pipes.iter().all(|p| p.fd.is_none()) {
                let read = self.drop_read(i);
                self.history.keep(read.seq, read.pipes.into_iter().map(|p| (p.mime, p.data.into())).collect());
                arrived = true;
            } else {
                i += 1;
            }
        }
        self.writes.retain_mut(|w| {
            let done = feed(&w.fd, &w.data, &mut w.at) || now >= w.until;
            if done {
                Clipboard::forget(&self.pipes, &w.fd);
            }
            !done
        });
        if arrived {
            self.offer_again();
            self.update();
        }
    }

    fn write(&mut self, fd: OwnedFd, data: Arc<[u8]>) {
        let mut at = 0;
        if nonblocking(&fd).is_err() || feed(&fd, &data, &mut at) || !self.watch(&fd, epoll::EventFlags::OUT) {
            return;
        }
        if self.writes.len() == WRITES {
            Clipboard::forget(&self.pipes, &self.writes.remove(0).fd);
        }
        self.writes.push(Write { fd, data, at, until: Instant::now() + WRITE });
    }

    fn klipper(&self) -> bool {
        let call = Message::new_method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner").ok();
        let reply = self.bus.as_ref().zip(call).and_then(|(bus, call)| bus.send_with_reply_and_block(call.append1("org.kde.klipper"), Duration::from_millis(500)).ok());
        reply.and_then(|r| r.get1()).unwrap_or(false)
    }

    /// The app that had the clipboard went: put the last copy back, unless Klipper does.
    fn offer_again(&mut self) {
        if !self.empty {
            return;
        }
        if let Some((seq, parts)) = self.history.reoffer()
            && !self.klipper()
        {
            self.serve(seq, parts);
        }
    }

    fn serve(&mut self, seq: u64, parts: Parts) {
        let Some(device) = &self.device else { return };
        let names: Vec<&str> = parts.iter().flat_map(|p| cliplist::names(p.0)).chain([cliplist::marker()]).collect();
        let source = self.manager.create_data_source(&self.qh, SourceData(parts));
        names.into_iter().for_each(|name| source.offer(name.into()));
        device.set_selection(Some(&source));
        // The one before is destroyed when it hears it was replaced.
        self.owned = Some((source, seq));
        self.empty = false;
    }

    fn unset(&mut self) {
        if let (Some(_), Some(device)) = (self.owned.take(), &self.device) {
            device.set_selection(None);
        }
    }

    fn ask(&mut self, ask: Ask) {
        match ask {
            Ask::Pick(seq) => {
                if let Some((seq, parts)) = self.history.pick(seq) {
                    self.serve(seq, parts);
                }
                return self.close();
            }
            Ask::Remove(seq) => {
                self.history.remove(seq);
                if self.owned.as_ref().is_some_and(|o| o.1 == seq) {
                    self.unset();
                }
            }
            Ask::Clear => {
                // What is still being read was copied before this.
                while !self.reads.is_empty() {
                    self.drop_read(0);
                }
                self.history.clear();
                self.unset();
            }
            Ask::Close => return self.close(),
        }
        self.update();
    }

    fn toggle(&mut self) {
        if self.shown.as_ref().is_some_and(|s| !s.closing) {
            self.close();
        } else {
            self.shown = None;
            self.open();
        }
    }

    fn open(&mut self) {
        let active = self.bus.as_ref().and_then(osd::active_screen);
        let Some(output) = osd::output_named(&self.outputs, active) else { return };
        let Some(style) = osd::Style::load() else {
            eprintln!("smooth-linux: no font for the clipboard");
            return;
        };
        let info = self.outputs.info(&output);
        let screen = info.as_ref().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let zoom = draw::zoom(screen, 0, 0, [0.0; crate::pills::place::PILLS], &style.config);
        let geo = Geometry::new(zoom, 0, &style.config);
        // Clear of the apps bar, where the volume capsule goes.
        let lift = geo.gap + geo.height + (24.0 * zoom).round() as i32;
        let unit = zoom * MENU_ZOOM;
        let list = List::new(unit, (screen.1 - lift - geo.gap) as f32 / unit);
        // Made first, so the panel lies over them.
        let outside = self.outputs.outputs().map(|output| {
            let surface = self.compositor.create_surface(&self.qh);
            let view = self.viewporter.get_viewport(&surface, &self.qh, Control);
            let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(crate::NAMESPACE), Some(&output));
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.commit();
            (layer, view)
        });
        let outside = outside.collect();
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(crate::NAMESPACE), Some(&output));
        layer.set_anchor(Anchor::BOTTOM);
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        let scale = info.map_or(1, |i| i.scale_factor.max(1) as u32);
        let mut fade = Eases::new();
        fade.animate = style.theme.animate;
        self.shown = Some(Shown { layer, effect, outside, output, style, geo, lift, scale, list, size: (0, 0), fade, closing: false, configured: false, frame_pending: false });
        // Gives the panel its size; it is drawn once configured.
        self.update();
    }

    /// Fade out, with the keyboard and the pointer given back at once.
    fn close(&mut self) {
        self.held = None;
        let Some(shown) = self.shown.as_mut().filter(|s| !s.closing) else { return };
        shown.closing = true;
        for (_, view) in &shown.outside {
            view.destroy();
        }
        shown.outside.clear();
        shown.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        if shown.configured {
            self.draw();
        } else {
            self.shown = None;
        }
    }

    /// Build the list from the history again and show it.
    fn update(&mut self) {
        let Some(shown) = self.shown.as_mut().filter(|s| !s.closing) else { return };
        shown.list.build(&self.history.entries, &shown.style.regular);
        let size = shown.list.size();
        if size == shown.size {
            return self.draw();
        }
        shown.size = size;
        shown.configured = false;
        let reach = shown.geo.reach;
        shown.layer.set_size((size.0 + reach * 2) as u32, (size.1 + reach * 2) as u32);
        shown.layer.set_margin(0, 0, shown.lift - reach, 0);
        shown.layer.commit();
    }

    fn draw(&mut self) {
        if let Err(e) = self.try_draw() {
            eprintln!("smooth-linux: cannot draw the clipboard: {e}");
            self.shown = None;
        }
    }

    fn try_draw(&mut self) -> Result<(), Box<dyn Error>> {
        let blur = self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur));
        let Some(shown) = self.shown.as_mut().filter(|s| s.configured) else { return Ok(()) };
        let now = Instant::now();
        shown.fade.tick(now);
        shown.list.stage.eases.animate = shown.style.theme.animate;
        shown.list.stage.eases.tick(now);
        let alpha = shown.fade.from((), 0.0, if shown.closing { 0.0 } else { 1.0 }, FADE);
        if shown.closing && alpha <= 0.0 {
            self.shown = None;
            return Ok(());
        }
        let blur = blur && shown.effect.is_some();
        let look = shown.style.theme.look(&shown.style.config, blur);
        let (w, h) = shown.size;
        let (reach, scale) = (shown.geo.reach, shown.scale);
        let radius = shown.geo.radius.min(h / 2);
        let panel = Panel {
            size: (w + reach * 2, h + reach * 2),
            rect: [reach as f32, reach as f32, w as f32, h as f32],
            radius: radius as f32,
            reach: reach as f32,
            drop: shown.geo.drop as f32,
            zoom: shown.geo.zoom,
        };
        let mut pixels = panel.paint(&look, scale).ok_or("empty panel")?;
        let content = shown.list.paint((&shown.style.regular, &shown.style.bold), shown.style.theme.accent, scale).ok_or("empty list")?;
        let at = reach * scale as i32;
        pixels.draw_pixmap(at, at, content.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        // Premultiplied, so fading is scaling every byte.
        if alpha < 1.0 {
            pixels.data_mut().iter_mut().for_each(|v| *v = (f32::from(*v) * alpha).round() as u8);
        }
        crate::swap_red_blue(pixels.data_mut());
        let (bw, bh) = (pixels.width() as i32, pixels.height() as i32);
        let (buffer, canvas) = self.pool.create_buffer(bw, bh, bw * 4, wl_shm::Format::Argb8888)?;
        canvas[..pixels.data().len()].copy_from_slice(pixels.data());
        let surface = shown.layer.wl_surface();
        if let Some(effect) = &shown.effect {
            let area = Region::new(&self.compositor)?;
            for [x, y, w, h] in draw::rounded_rows([reach, reach, w, h], radius) {
                area.add(x, y, w, h);
            }
            effect.set_blur_region(blur.then(|| area.wl_region()));
        }
        // The shadow's room is outside.
        let touch = Region::new(&self.compositor)?;
        if !shown.closing {
            touch.add(reach, reach, w, h);
        }
        surface.set_input_region(Some(touch.wl_region()));
        surface.set_buffer_scale(scale as i32);
        surface.damage_buffer(0, 0, bw, bh);
        let moving = shown.closing || alpha < 1.0 || shown.list.stage.moving();
        if moving && !shown.frame_pending {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            shown.frame_pending = true;
        }
        buffer.attach_to(surface)?;
        shown.layer.commit();
        Ok(())
    }

    /// One clear pixel stretched over a whole screen.
    fn cover(&mut self, i: usize, (w, h): (u32, u32)) -> Result<(), Box<dyn Error>> {
        let Some((layer, view)) = self.shown.as_ref().and_then(|s| s.outside.get(i)) else { return Ok(()) };
        let (buffer, canvas) = self.pool.create_buffer(1, 1, 4, wl_shm::Format::Argb8888)?;
        canvas[..4].fill(0);
        view.set_destination(w.max(1) as i32, h.max(1) as i32);
        buffer.attach_to(layer.wl_surface())?;
        layer.commit();
        Ok(())
    }

    fn typed(&mut self, event: &KeyEvent) {
        let text = event.utf8.clone().unwrap_or_default();
        let key = match event.keysym {
            Keysym::Tab | Keysym::ISO_Left_Tab => Key::Tab,
            Keysym::Return | Keysym::KP_Enter => Key::Enter,
            Keysym::Escape => Key::Escape,
            Keysym::Delete => Key::Delete,
            Keysym::Up => Key::Up,
            Keysym::Down => Key::Down,
            _ => Key::Text(&text),
        };
        let shift = self.modifiers.shift;
        let Some(shown) = self.shown.as_mut().filter(|s| !s.closing) else { return };
        match shown.list.key(key, shift) {
            Some(ask) => self.ask(ask),
            None => self.update(),
        }
    }

    /// Everything that is due now, and how long to sleep.
    fn tick(&mut self) -> Option<Duration> {
        let now = Instant::now();
        self.pump(now);
        if let Some((event, at)) = self.held.clone()
            && at <= now
        {
            self.held = self.repeat.map(|r| (event.clone(), now + r.1));
            self.typed(&event);
        }
        let next = self.reads.iter().map(|r| r.until).chain(self.writes.iter().map(|w| w.until)).chain(self.held.as_ref().map(|h| h.1)).min();
        next.map(|at| at.saturating_duration_since(now))
    }
}

/// Run the history on a thread of its own. Without what it needs it says so and ends.
pub fn start() {
    match eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK) {
        Ok(wake) => drop(PRESSED.set(wake)),
        Err(e) => return eprintln!("smooth-linux: no clipboard history: {e}"),
    }
    let thread = std::thread::Builder::new().name("clipboard".into()).spawn(|| {
        if let Err(e) = run() {
            eprintln!("smooth-linux: no clipboard history: {e}");
        }
    });
    if let Err(e) = thread {
        eprintln!("smooth-linux: no clipboard history: {e}");
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let wake = PRESSED.get().ok_or("no wake")?;
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Clipboard>(&conn)?;
    let qh = queue.handle();
    let shm = Shm::bind(&globals, &qh)?;
    let pipes = Rc::new(epoll::create(epoll::CreateFlags::CLOEXEC)?);
    let mut clipboard = Clipboard {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh)?,
        effects: BackgroundEffectState::new(&globals, &qh),
        viewporter: globals.bind(&qh, 1..=1, Control)?,
        manager: globals.bind(&qh, 1..=1, Control)?,
        pool: SlotPool::new(1 << 20, &shm)?,
        shm,
        bus: osd::session().ok(),
        device: None,
        history: History::default(),
        offer: None,
        empty: false,
        owned: None,
        reads: Vec::new(),
        writes: Vec::new(),
        pipes: pipes.clone(),
        shown: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        repeat: None,
        held: None,
        conn: conn.clone(),
        qh,
    };
    loop {
        let timeout = clipboard.tick();
        sys::dispatch(&mut queue, &mut clipboard, &[wake.as_fd(), pipes.as_fd()], timeout)?;
        // Presses since the last look, in one number.
        let mut presses = [0; 8];
        if rustix::io::read(wake, &mut presses).is_ok() && u64::from_ne_bytes(presses) % 2 == 1 {
            clipboard.toggle();
        }
    }
}

impl Dispatch2<ExtDataControlManagerV1, Clipboard> for Control {
    fn event(&self, _: &mut Clipboard, _: &ExtDataControlManagerV1, _: manager::Event, _: &Connection, _: &QueueHandle<Clipboard>) {}
}

impl Dispatch2<WpViewporter, Clipboard> for Control {
    fn event(&self, _: &mut Clipboard, _: &WpViewporter, _: wp_viewporter::Event, _: &Connection, _: &QueueHandle<Clipboard>) {}
}

impl Dispatch2<WpViewport, Clipboard> for Control {
    fn event(&self, _: &mut Clipboard, _: &WpViewport, _: wp_viewport::Event, _: &Connection, _: &QueueHandle<Clipboard>) {}
}

impl Dispatch2<ExtDataControlDeviceV1, Clipboard> for Control {
    fn event(&self, state: &mut Clipboard, proxy: &ExtDataControlDeviceV1, event: device::Event, _: &Connection, _: &QueueHandle<Clipboard>) {
        match event {
            device::Event::Selection { id } => state.selected(id),
            // The middle-click selection is not kept.
            device::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
            device::Event::Finished => {
                proxy.destroy();
                state.device = None;
            }
            _ => {}
        }
    }

    fn event_created_child(_: u16, qh: &QueueHandle<Clipboard>) -> Arc<dyn ObjectData> {
        // The only object this one makes is an offer.
        qh.make_data::<ExtDataControlOfferV1, _>(OfferData(Mutex::default()))
    }
}

impl Dispatch2<ExtDataControlOfferV1, Clipboard> for OfferData {
    fn event(&self, _: &mut Clipboard, _: &ExtDataControlOfferV1, event: offer::Event, _: &Connection, _: &QueueHandle<Clipboard>) {
        if let offer::Event::Offer { mime_type } = event {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).add(&mime_type);
        }
    }
}

impl Dispatch2<ExtDataControlSourceV1, Clipboard> for SourceData {
    fn event(&self, state: &mut Clipboard, proxy: &ExtDataControlSourceV1, event: source::Event, _: &Connection, _: &QueueHandle<Clipboard>) {
        match event {
            source::Event::Send { mime_type, fd } => {
                if let Some(data) = cliplist::data(&self.0, &mime_type) {
                    state.write(fd, data.clone());
                }
            }
            source::Event::Cancelled => {
                proxy.destroy();
                state.owned.take_if(|o| &o.0 == proxy);
            }
            _ => {}
        }
    }
}

impl PointerHandler for Clipboard {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let Some(shown) = self.shown.as_mut().filter(|s| !s.closing) else { return };
            if shown.outside.iter().any(|o| o.0.wl_surface() == &event.surface) {
                if matches!(event.kind, PointerEventKind::Enter { .. }) {
                    let _ = self.pointer.as_ref().map(|p| p.set_cursor(&self.conn, CursorIcon::Default));
                }
                if matches!(event.kind, PointerEventKind::Press { .. }) {
                    self.close();
                }
                continue;
            }
            if shown.layer.wl_surface() != &event.surface {
                continue;
            }
            let reach = shown.geo.reach as f32;
            let at = (event.position.0 as f32 - reach, event.position.1 as f32 - reach);
            let changed = shown.list.motion((!matches!(event.kind, PointerEventKind::Leave { .. })).then_some(at));
            if changed || matches!(event.kind, PointerEventKind::Enter { .. }) {
                let cursor = if shown.list.over() { CursorIcon::Pointer } else { CursorIcon::Default };
                let _ = self.pointer.as_ref().map(|p| p.set_cursor(&self.conn, cursor));
            }
            match event.kind {
                PointerEventKind::Press { button: BTN_LEFT, .. } => shown.list.press(),
                PointerEventKind::Release { button: BTN_LEFT, .. } => {
                    if let Some(ask) = shown.list.release() {
                        self.ask(ask);
                        continue;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if shown.list.wheel(vertical.absolute as f32) {
                        self.update();
                    }
                    continue;
                }
                _ if !changed => continue,
                _ => {}
            }
            self.update();
        }
    }
}

impl KeyboardHandler for Clipboard {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        self.held = None;
        if self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == surface) {
            self.close();
        }
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let repeats = matches!(event.keysym, Keysym::Up | Keysym::Down | Keysym::Tab | Keysym::ISO_Left_Tab);
        self.held = self.repeat.filter(|_| repeats).map(|(delay, _)| (event.clone(), Instant::now() + delay));
        self.typed(&event);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if matches!(event.keysym, Keysym::Up | Keysym::Down | Keysym::Tab | Keysym::ISO_Left_Tab) {
            self.typed(&event);
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.held.as_ref().is_some_and(|h| h.0.raw_code == event.raw_code) {
            self.held = None;
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.modifiers = modifiers;
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: RepeatInfo) {
        self.repeat = match info {
            RepeatInfo::Repeat { rate, delay } => Some((Duration::from_millis(delay.into()), Duration::from_millis(u64::from(1000 / rate).max(1)))),
            RepeatInfo::Disable => None,
        };
    }
}

impl SeatHandler for Clipboard {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if self.device.is_none() {
            self.device = Some(self.manager.get_data_device(&seat, qh, Control));
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seats.get_keyboard(qh, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(e) => eprintln!("smooth-linux: no keyboard: {e}"),
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let cursor = self.compositor.create_surface(qh);
            match self.seats.get_pointer_with_theme::<Self, ()>(qh, &seat, self.shm.wl_shm(), cursor, ThemeSpec::default()) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(e) => eprintln!("smooth-linux: no pointer: {e}"),
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
            self.held = None;
        }
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.pointer().release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for Clipboard {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if let Some(shown) = self.shown.as_mut().filter(|s| s.layer.wl_surface() == surface) {
            shown.scale = factor.max(1) as u32;
            self.draw();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(shown) = self.shown.as_mut().filter(|s| s.layer.wl_surface() == surface) {
            shown.frame_pending = false;
            self.draw();
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Clipboard {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == layer.wl_surface()) {
            self.shown = None;
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        let Some(shown) = self.shown.as_mut() else { return };
        if shown.layer.wl_surface() == layer.wl_surface() {
            shown.configured = true;
            self.draw();
        } else if let Some(i) = shown.outside.iter().position(|o| o.0.wl_surface() == layer.wl_surface())
            && let Err(e) = self.cover(i, configure.new_size)
        {
            eprintln!("smooth-linux: cannot draw the clipboard: {e}");
        }
    }
}

impl OutputHandler for Clipboard {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        if self.shown.as_ref().is_some_and(|s| s.output == output) {
            self.shown = None;
        }
    }
}

impl BackgroundEffectHandler for Clipboard {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {
        self.draw();
    }
}

impl ShmHandler for Clipboard {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Clipboard {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Clipboard);
smithay_client_toolkit::delegate_dispatch2!(Clipboard);

#[cfg(test)]
mod tests {
    use super::*;

    fn pipe() -> (OwnedFd, OwnedFd) {
        // Closed on exec, as other tests start programs.
        let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).unwrap();
        nonblocking(&read).unwrap();
        nonblocking(&write).unwrap();
        (read, write)
    }

    #[test]
    fn a_read_is_bounded_and_never_waits() {
        let (read, write) = pipe();
        let mut data = Vec::new();
        assert_eq!(drain(&read, &mut data, 4), Some(false));
        rustix::io::write(&write, b"abcd").unwrap();
        assert_eq!(drain(&read, &mut data, 4), Some(false));
        rustix::io::write(&write, b"e").unwrap();
        assert_eq!(drain(&read, &mut data, 4), None, "over the limit");
        drop(write);
        // A program another test is starting may hold the other end for a moment.
        while drain(&read, &mut data, 4) == Some(false) {}
        assert_eq!((drain(&read, &mut data, 4), data.as_slice()), (Some(true), &b"abcd"[..]));
    }

    #[test]
    fn a_write_waits_for_room_and_survives_a_closed_pipe() {
        let (read, write) = pipe();
        let data = vec![7; 1 << 21];
        let mut at = 0;
        assert!(!feed(&write, &data, &mut at), "the pipe is full");
        assert!(at > 0 && at < data.len());
        let mut got = Vec::new();
        while !feed(&write, &data, &mut at) {
            drain(&read, &mut got, data.len()).unwrap();
        }
        drain(&read, &mut got, data.len()).unwrap();
        assert!(got == data);
        drop(read);
        // An error ends it, and the process is still here.
        while !feed(&write, &data, &mut 0) {}
    }
}
