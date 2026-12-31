//! The volume and brightness indicator, in place of Plasma's. With Plasma's switched off, the
//! calls meant for it still cross the session bus; a connection that only watches that bus reads
//! them. It has a thread and a connection to the compositor of its own, and one for all screens.
use crate::config::{self, Config};
use crate::paint::draw::{self, Geometry, Look};
use crate::paint::text::Font;
use crate::paint::ui::{self, Align, Brush, El, Icon, white};
use crate::{launcher::magnify, sys, services::system, paint::theme};
use dbus::Message;
use dbus::channel::{BusType, Channel};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    background_effect::{BackgroundEffectHandler, BackgroundEffectState},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::error::Error;
use std::fs;
use std::os::fd::{BorrowedFd, RawFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::Capability as Effect,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

const RULE: &str = "type='method_call',interface='org.kde.osdService'";
const TIMEOUT: Duration = Duration::from_millis(500);
/// How long it stays after the last call, and how long it takes to fade.
const HOLD: Duration = Duration::from_millis(1500);
const FADE: Duration = Duration::from_millis(150);
/// How long after a warmth preview KWin's text about it may arrive.
const ECHO: Duration = Duration::from_millis(500);
/// The capsule's width, and its height without and with a label, at zoom 1.
const WIDTH: f32 = 260.0;
const HEIGHT: f32 = 44.0;
const LABELLED: f32 = 56.0;

/// What one call asks to be shown.
#[derive(Debug, PartialEq, Default)]
struct Show {
    icon: Option<Icon>,
    /// A percentage and the bar's full scale.
    level: Option<(i32, i32)>,
    /// The text, or the label of a level; may be empty.
    text: String,
    /// The screen it is about, by connector name.
    output: Option<String>,
}

/// `None` for a call that is not known or not understood.
fn show(call: &Message) -> Option<Show> {
    let member = call.member()?;
    let member = &*member;
    let level = |icon, percent: i32, max: i32, text: &str| Some(Show { icon: Some(icon), level: Some((percent.clamp(0, max), max)), text: text.into(), output: None });
    let said = |icon, text: &str| (!text.is_empty()).then(|| Show { icon, text: text.into(), ..Show::default() });
    let speaker = |percent: i32| match percent {
        ..=0 => Icon::VolumeMuted,
        1..=33 => Icon::Volume(1),
        34..=66 => Icon::Volume(2),
        _ => Icon::Volume(3),
    };
    match member {
        "volumeChanged" => {
            let (percent, max) = call.get2::<i32, i32>();
            let percent = percent?;
            level(speaker(percent), percent, max.unwrap_or(100).max(100), "")
        }
        "microphoneVolumeChanged" => {
            let percent: i32 = call.get1()?;
            level(if percent > 0 { Icon::Mic } else { Icon::MicMuted }, percent, 100, "")
        }
        "mediaPlayerVolumeChanged" => {
            let (percent, player) = call.get2::<i32, &str>();
            level(speaker(percent?), percent?, 100, player.unwrap_or_default())
        }
        "screenBrightnessChanged" => {
            let (percent, output, label) = call.get3::<i32, &str, &str>();
            let show = level(Icon::Sun, percent?, 100, label.unwrap_or_default())?;
            Some(Show { output: output.filter(|o| !o.is_empty()).map(Into::into), ..show })
        }
        "brightnessChanged" => level(Icon::Sun, call.get1()?, 100, ""),
        "keyboardBrightnessChanged" => level(Icon::Sun, call.get1()?, 100, "Keyboard"),
        "showText" => said(None, call.get2::<&str, &str>().1?),
        "kbdLayoutChanged" | "virtualDesktopChanged" => said(None, call.get1()?),
        "powerProfileChanged" => match call.get1::<&str>()? {
            "power-saver" => said(Some(Icon::Leaf), "Power saver"),
            "balanced" => said(Some(Icon::Speed), "Balanced"),
            "performance" => said(Some(Icon::Speed), "Performance"),
            other => said(Some(Icon::Speed), other),
        },
        _ => {
            let on: bool = call.get1()?;
            let (name, icon) = match member {
                "touchpadEnabledChanged" => ("Touchpad", None),
                "wifiEnabledChanged" => ("Wi-Fi", Some(if on { Icon::Wifi(3) } else { Icon::WifiOff })),
                "bluetoothEnabledChanged" => ("Bluetooth", Some(if on { Icon::Bluetooth } else { Icon::BluetoothOff })),
                "wwanEnabledChanged" => ("Mobile broadband", None),
                "virtualKeyboardEnabledChanged" => ("Virtual keyboard", None),
                "powerManagementInhibitedChanged" => return said(Some(Icon::Lock), if on { "Sleep and screen lock blocked" } else { "Sleep and screen lock allowed" }),
                _ => return None,
            };
            said(icon, &format!("{name} {}", if on { "on" } else { "off" }))
        }
    }
}

/// Whether this is KWin's text for a warmth preview of ours, not for Night Light turning on: both
/// have the same icon.
fn echo(call: &Message, previewed: Option<Instant>, now: Instant) -> bool {
    call.member().is_some_and(|m| &*m == "showText")
        && call.get1::<&str>() == Some("redshift-status-on")
        && previewed.is_some_and(|at| now.saturating_duration_since(at) <= ECHO)
}

/// Whether `plasmarc` says Plasma's own indicator is off.
fn plasma_off(plasmarc: &str) -> bool {
    let group = plasmarc.lines().map(str::trim).skip_while(|l| *l != "[OSD]").skip(1);
    group.take_while(|l| !l.starts_with('[')).filter_map(|l| l.split_once('=')).any(|(key, value)| key.trim() == "Enabled" && value.trim() == "false")
}

/// When it appeared and when it was last asked for.
#[derive(Clone, Copy)]
struct Timing {
    since: Instant,
    last: Instant,
}

impl Timing {
    /// Opacity, 0 to 1; a `fade` of zero switches it on and off.
    fn alpha(&self, now: Instant, fade: Duration) -> f32 {
        let part = |from: Instant| {
            let gone = now.saturating_duration_since(from);
            if fade.is_zero() { 1.0 } else { (gone.as_secs_f32() / fade.as_secs_f32()).min(1.0) }
        };
        let out = self.last + HOLD;
        if now < out { part(self.since) } else { part(self.since).min(1.0 - part(out)) }
    }

    /// Asked for again: it fades back from where it is, and its time starts over.
    fn again(&mut self, now: Instant, fade: Duration) {
        let gone = fade.mul_f32(self.alpha(now, fade));
        self.since = now.checked_sub(gone).unwrap_or(now);
        self.last = now;
    }

    fn gone(&self, now: Instant, fade: Duration) -> bool {
        now >= self.last + HOLD + fade
    }
}

/// What goes to and comes from the session bus.
struct Bus {
    /// A monitor: it receives and never sends.
    monitor: Channel,
    /// To ask KWin, as a monitor cannot.
    ask: Option<Channel>,
}

impl Bus {
    fn open() -> Result<Bus, Box<dyn Error>> {
        let mut monitor = session()?;
        let watch = Message::new_method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus.Monitoring", "BecomeMonitor");
        monitor.send_with_reply_and_block(watch?.append2(vec![RULE], 0_u32), TIMEOUT)?;
        monitor.set_watch_enabled(true);
        Ok(Bus { monitor, ask: session().ok() })
    }

    fn fd(&self) -> BorrowedFd<'_> {
        let fd: RawFd = self.monitor.watch().fd;
        // SAFETY: the connection owns this descriptor and outlives the borrow of `self`.
        unsafe { BorrowedFd::borrow_raw(fd) }
    }

    /// The calls that have arrived; `false` once the bus is gone.
    fn calls(&self) -> (Vec<Message>, bool) {
        let alive = self.monitor.read_write(Some(Duration::ZERO)).is_ok() && self.monitor.is_connected();
        let calls = std::iter::from_fn(|| self.monitor.pop_message()).filter(|m| m.interface().is_some_and(|i| &*i == "org.kde.osdService")).collect();
        (calls, alive)
    }

    fn active_screen(&self) -> Option<String> {
        active_screen(self.ask.as_ref()?)
    }
}

pub(crate) fn session() -> Result<Channel, dbus::Error> {
    let mut channel = Channel::get_private(BusType::Session)?;
    channel.register()?;
    Ok(channel)
}

/// The connector name of the screen KWin calls active.
pub(crate) fn active_screen(bus: &Channel) -> Option<String> {
    let call = Message::new_method_call("org.kde.KWin", "/KWin", "org.kde.KWin", "activeOutputName").ok()?;
    bus.send_with_reply_and_block(call, TIMEOUT).ok()?.get1()
}

/// The screen of that name, or else the first there is.
pub(crate) fn output_named(outputs: &OutputState, wanted: Option<String>) -> Option<wl_output::WlOutput> {
    let mut all = outputs.outputs();
    let first = all.next();
    let named = |o: &wl_output::WlOutput| outputs.info(o).is_some_and(|i| i.name == wanted);
    first.clone().filter(named).or_else(|| all.find(named)).or(first)
}

/// The shell's look and letters, read when it appears.
pub(crate) struct Style {
    pub config: Config,
    pub theme: theme::Theme,
    pub regular: Font,
    pub bold: Font,
}

impl Style {
    pub(crate) fn load() -> Option<Style> {
        let (config, _) = config::path().map(|p| config::load(&p)).unwrap_or_default();
        let mut theme = theme::load();
        theme.accent = theme.accent_for(&config);
        let (regular, bold) = (Font::load(&theme.font)?, Font::load(&format!("{}:semibold", theme.font))?);
        Some(Style { config, theme, regular, bold })
    }
}

/// The capsule's size in logical pixels.
fn size(show: &Show, zoom: f32) -> (i32, i32) {
    let height = if show.level.is_some() && !show.text.is_empty() { LABELLED } else { HEIGHT };
    ((WIDTH * zoom).round() as i32, (height * zoom).round() as i32)
}

/// The surface's picture, in RGBA: the glass with its shadow `geo.reach` around it, and on it the
/// icon, the bar filled to `filled` (0 to 1) and the number, or the text.
fn render(show: &Show, filled: f32, geo: Geometry, look: &Look, style: (&Font, &Font, [f32; 3]), scale: u32) -> Option<Pixmap> {
    let (regular, bold, accent) = style;
    let z = geo.zoom;
    let (w, h) = size(show, z);
    let (pad, w, h) = (geo.reach as f32, w as f32, h as f32);
    let panel = draw::Panel {
        size: (w as i32 + geo.reach * 2, h as i32 + geo.reach * 2),
        rect: [pad, pad, w, h],
        radius: (geo.radius as f32).min(h / 2.0),
        reach: geo.reach as f32,
        drop: geo.drop as f32,
        zoom: z,
    };
    let mut out = panel.paint(look, scale)?;
    let at = |x: f32, y: f32, w: f32, h: f32| [pad + x, pad + y, w, h];
    let icon = |icon, x: f32| El { rect: at(x, 0.0, 18.0 * z, h), icon: Some((icon, 17.0 * z, white(0.95))), ..El::default() };
    let mut elements: Vec<El<()>> = Vec::new();
    if let Some((percent, _)) = show.level {
        let labelled = !show.text.is_empty();
        let middle = if labelled { 37.0 * z } else { h / 2.0 };
        let (left, width, thick) = (46.0 * z, w - 98.0 * z, 6.0 * z);
        let bar = |width: f32, color| El { rect: at(left, middle - thick / 2.0, width, thick), radius: thick / 2.0, fill: Some(color), ..El::default() };
        elements.extend(show.icon.map(|i| icon(i, 16.0 * z)));
        elements.push(bar(width, white(0.16)));
        if filled > 0.0 {
            // Never less than a round dot.
            elements.push(bar(thick + (width - thick) * filled.min(1.0), [accent[0], accent[1], accent[2], 1.0]));
        }
        elements.push(El { rect: at(w - 46.0 * z, middle - 8.0 * z, 30.0 * z, 16.0 * z), label: ui::label(percent.to_string(), ui::TEXT * z, true, Align::Right, white(0.95)), ..El::default() });
        if labelled {
            elements.push(El { rect: at(left, 10.0 * z, w - left - 16.0 * z, 16.0 * z), label: ui::label(show.text.clone(), ui::SMALL * z, false, Align::Left, white(0.65)), ..El::default() });
        }
    } else {
        // The icon and the text, centred together.
        let lead = if show.icon.is_some() { 28.0 * z } else { 0.0 };
        let text = bold.width(&show.text, ui::TEXT * z).ceil().min(w - 32.0 * z - lead);
        let left = ((w - lead - text) / 2.0).round();
        elements.extend(show.icon.map(|i| icon(i, left)));
        elements.push(El { rect: at(left + lead, 0.0, text, h), label: ui::label(show.text.clone(), ui::TEXT * z, true, Align::Left, white(0.95)), ..El::default() });
    }
    let brush = Brush { regular, bold, accent, zoom: z, scale, hover: None, focus: None };
    let content = ui::paint(&elements, (panel.size.0 as f32, panel.size.1 as f32), &brush)?;
    out.draw_pixmap(0, 0, content.as_ref(), &Default::default(), Default::default(), None);
    Some(out)
}

/// The surface while it is shown.
struct Shown {
    layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    output: wl_output::WlOutput,
    show: Show,
    style: Style,
    geo: Geometry,
    /// Distance of the capsule from the bottom of the screen's free area.
    lift: i32,
    scale: u32,
    timing: Timing,
    /// How much of the bar is filled, on its way to the level.
    filled: f32,
    configured: bool,
    frame_pending: bool,
    last_frame: Option<u32>,
}

impl Shown {
    fn target(&self) -> f32 {
        self.show.level.map_or(0.0, |(percent, max)| percent as f32 / max as f32)
    }

    fn fade(&self) -> Duration {
        if self.style.theme.animate { FADE } else { Duration::ZERO }
    }

    /// Give the surface the size of what it shows now.
    fn place(&self) {
        let (w, h) = size(&self.show, self.geo.zoom);
        let reach = self.geo.reach;
        self.layer.set_size((w + reach * 2) as u32, (h + reach * 2) as u32);
        self.layer.set_margin(0, 0, self.lift - reach, 0);
        self.layer.commit();
    }
}

struct Osd {
    qh: QueueHandle<Osd>,
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    effects: BackgroundEffectState,
    pool: SlotPool,
    plasmarc: Option<PathBuf>,
    shown: Option<Shown>,
}

impl Osd {
    fn called(&mut self, show: Show, bus: &Bus) {
        let plasmarc = self.plasmarc.as_ref().and_then(|p| fs::read_to_string(p).ok());
        if !plasmarc.is_some_and(|text| plasma_off(&text)) {
            self.shown = None;
            return;
        }
        let wanted = show.output.clone().or_else(|| bus.active_screen());
        let Some(output) = output_named(&self.outputs, wanted) else { return };
        let now = Instant::now();
        if let Some(shown) = self.shown.as_mut().filter(|s| s.output == output) {
            let fade = shown.fade();
            shown.timing.again(now, fade);
            let resized = size(&shown.show, shown.geo.zoom) != size(&show, shown.geo.zoom);
            // Only a bar that was there glides to the new value.
            let glides = shown.show.level.is_some() && shown.style.theme.animate;
            shown.show = show;
            if !glides {
                shown.filled = shown.target();
            }
            if resized {
                shown.configured = false;
                shown.place();
            } else {
                self.draw();
            }
            return;
        }
        self.shown = None;
        self.appear(show, output, now);
    }

    fn appear(&mut self, show: Show, output: wl_output::WlOutput, now: Instant) {
        let Some(style) = Style::load() else {
            eprintln!("smooth-linux: no font for the indicator");
            return;
        };
        let info = self.outputs.info(&output);
        let screen = info.as_ref().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let zoom = draw::zoom(screen, 0, 0, [0.0; crate::pills::place::PILLS], &style.config);
        let geo = Geometry::new(zoom, 0, &style.config);
        // Clear of the apps bar, which may be at the bottom.
        let lift = geo.gap + geo.height + (24.0 * zoom).round() as i32;
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(crate::NAMESPACE), Some(&output));
        layer.set_anchor(Anchor::BOTTOM);
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // Clicks go through it.
        if let Ok(nowhere) = Region::new(&self.compositor) {
            layer.wl_surface().set_input_region(Some(nowhere.wl_region()));
        }
        let scale = info.map_or(1, |i| i.scale_factor.max(1) as u32);
        let timing = Timing { since: now, last: now };
        let mut shown = Shown { layer, effect, output, show, style, geo, lift, scale, timing, filled: 0.0, configured: false, frame_pending: false, last_frame: None };
        shown.filled = shown.target();
        shown.place();
        self.shown = Some(shown);
    }

    fn draw(&mut self) {
        if let Err(e) = self.try_draw() {
            eprintln!("smooth-linux: cannot draw the indicator: {e}");
            self.shown = None;
        }
    }

    fn try_draw(&mut self) -> Result<(), Box<dyn Error>> {
        let blur = self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur));
        let Some(shown) = self.shown.as_mut().filter(|s| s.configured) else { return Ok(()) };
        let now = Instant::now();
        let fade = shown.fade();
        let alpha = shown.timing.alpha(now, fade);
        let blur = blur && shown.effect.is_some();
        let look = shown.style.theme.look(&shown.style.config, blur);
        let style = (&shown.style.regular, &shown.style.bold, shown.style.theme.accent);
        let mut pixels = render(&shown.show, shown.filled, shown.geo, &look, style, shown.scale).ok_or("empty indicator")?;
        // Premultiplied, so fading is scaling every byte.
        if alpha < 1.0 {
            pixels.data_mut().iter_mut().for_each(|v| *v = (f32::from(*v) * alpha).round() as u8);
        }
        crate::swap_red_blue(pixels.data_mut());
        let (w, h) = (pixels.width() as i32, pixels.height() as i32);
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        canvas[..pixels.data().len()].copy_from_slice(pixels.data());
        let surface = shown.layer.wl_surface();
        if let Some(effect) = &shown.effect {
            let area = Region::new(&self.compositor)?;
            let (cw, ch) = size(&shown.show, shown.geo.zoom);
            for [x, y, w, h] in draw::rounded_rows([shown.geo.reach, shown.geo.reach, cw, ch], shown.geo.radius.min(ch / 2)) {
                area.add(x, y, w, h);
            }
            effect.set_blur_region(blur.then(|| area.wl_region()));
        }
        surface.set_buffer_scale(shown.scale as i32);
        surface.damage_buffer(0, 0, w, h);
        let moving = alpha < 1.0 || now >= shown.timing.last + HOLD || shown.filled != shown.target();
        if moving && !shown.frame_pending {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            shown.frame_pending = true;
        }
        buffer.attach_to(surface)?;
        shown.layer.commit();
        Ok(())
    }

    /// Drop it when its time is over, start its fade out when that is due, and say how long to
    /// sleep: for ever while nothing is shown.
    fn tick(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let shown = self.shown.as_ref()?;
        let (fade, out) = (shown.fade(), shown.timing.last + HOLD);
        if shown.timing.gone(now, fade) {
            self.shown = None;
            return None;
        }
        if now >= out && !shown.frame_pending {
            self.draw();
        }
        let next = if now < out { out } else { out + fade };
        Some(next.saturating_duration_since(now))
    }
}

/// Run the indicator on a thread of its own. Without what it needs it says so and ends.
pub fn start() {
    let thread = std::thread::Builder::new().name("osd".into()).spawn(|| {
        if let Err(e) = run() {
            eprintln!("smooth-linux: no volume indicator: {e}");
        }
    });
    if let Err(e) = thread {
        eprintln!("smooth-linux: no volume indicator: {e}");
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let bus = Bus::open()?;
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Osd>(&conn)?;
    let qh = queue.handle();
    let shm = Shm::bind(&globals, &qh)?;
    let mut osd = Osd {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh)?,
        effects: BackgroundEffectState::new(&globals, &qh),
        pool: SlotPool::new(1 << 16, &shm)?,
        shm,
        plasmarc: theme::config_dir().map(|d| d.join("plasmarc")),
        shown: None,
        qh,
    };
    // Learn the screens and what the compositor can do.
    queue.roundtrip(&mut osd)?;
    loop {
        let (calls, alive) = bus.calls();
        for call in &calls {
            let previewed = *system::PREVIEWED.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(show) = show(call).filter(|_| !echo(call, previewed, Instant::now())) {
                osd.called(show, &bus);
            }
        }
        if !alive {
            return Err("the session bus is gone".into());
        }
        let timeout = osd.tick();
        sys::dispatch(&mut queue, &mut osd, &[bus.fd()], timeout)?;
    }
}

impl CompositorHandler for Osd {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if let Some(shown) = self.shown.as_mut().filter(|s| s.layer.wl_surface() == surface) {
            shown.scale = factor.max(1) as u32;
            self.draw();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, time: u32) {
        let Some(shown) = self.shown.as_mut().filter(|s| s.layer.wl_surface() == surface) else { return };
        shown.frame_pending = false;
        let dt = shown.last_frame.map_or(crate::FIRST_STEP, |last| (time.wrapping_sub(last) as f32 / 1000.0).min(0.034));
        shown.filled = magnify::ease(shown.filled, shown.target(), dt);
        shown.last_frame = Some(time);
        // Also when nothing moves any more: the frame before this one was not yet at rest.
        self.draw();
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Osd {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.shown.as_ref().is_some_and(|s| s.layer.wl_surface() == layer.wl_surface()) {
            self.shown = None;
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, _: LayerSurfaceConfigure, _: u32) {
        if let Some(shown) = self.shown.as_mut().filter(|s| s.layer.wl_surface() == layer.wl_surface()) {
            shown.configured = true;
            self.draw();
        }
    }
}

impl OutputHandler for Osd {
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

impl BackgroundEffectHandler for Osd {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {
        self.draw();
    }
}

impl ShmHandler for Osd {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Osd {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(Osd);
smithay_client_toolkit::delegate_dispatch2!(Osd);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_text_about_our_own_preview_is_left_out() {
        let call = |member: &str, icon: &str| Message::new_method_call("org.kde.plasmashell", "/org/kde/osdService", "org.kde.osdService", member).unwrap().append2(icon, "Color temperature preview");
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let ours = call("showText", "redshift-status-on");
        assert!(echo(&ours, Some(t), at(500)));
        assert!(!echo(&ours, Some(t), at(501)), "Night Light turning on");
        assert!(!echo(&ours, None, t));
        assert!(!echo(&call("showText", "redshift-status-off"), Some(t), t));
    }

    fn call(member: &str) -> Message {
        Message::new_method_call("org.kde.plasmashell", "/org/kde/osdService", "org.kde.osdService", member).unwrap()
    }

    fn level(icon: Icon, percent: i32, max: i32, text: &str) -> Option<Show> {
        Some(Show { icon: Some(icon), level: Some((percent, max)), text: text.into(), output: None })
    }

    fn said(icon: Option<Icon>, text: &str) -> Option<Show> {
        Some(Show { icon, text: text.into(), ..Show::default() })
    }

    #[test]
    fn calls_with_a_percentage_show_a_bar() {
        assert_eq!(show(&call("volumeChanged").append1(50)), level(Icon::Volume(2), 50, 100, ""));
        assert_eq!(show(&call("volumeChanged").append1(10)), level(Icon::Volume(1), 10, 100, ""));
        assert_eq!(show(&call("volumeChanged").append1(0)), level(Icon::VolumeMuted, 0, 100, ""));
        assert_eq!(show(&call("volumeChanged").append1(-1)), level(Icon::VolumeMuted, 0, 100, ""));
        assert_eq!(show(&call("volumeChanged").append2(120, 150)), level(Icon::Volume(3), 120, 150, ""));
        assert_eq!(show(&call("volumeChanged").append2(40, 0)), level(Icon::Volume(2), 40, 100, ""), "no maximum");
        assert_eq!(show(&call("microphoneVolumeChanged").append1(30)), level(Icon::Mic, 30, 100, ""));
        assert_eq!(show(&call("microphoneVolumeChanged").append1(0)), level(Icon::MicMuted, 0, 100, ""));
        assert_eq!(show(&call("mediaPlayerVolumeChanged").append3(80, "Elisa", "elisa")), level(Icon::Volume(3), 80, 100, "Elisa"));
        assert_eq!(show(&call("brightnessChanged").append1(70)), level(Icon::Sun, 70, 100, ""));
        assert_eq!(show(&call("keyboardBrightnessChanged").append1(50)), level(Icon::Sun, 50, 100, "Keyboard"));
        let screen = show(&call("screenBrightnessChanged").append3(45, "HDMI-A-1", "HP Inc. OMEN 32c"));
        assert_eq!(screen, Some(Show { output: Some("HDMI-A-1".into()), ..level(Icon::Sun, 45, 100, "HP Inc. OMEN 32c").unwrap() }));
    }

    #[test]
    fn the_other_calls_show_a_text() {
        assert_eq!(show(&call("showText").append2("some-icon", "Hello")), said(None, "Hello"));
        assert_eq!(show(&call("kbdLayoutChanged").append1("English (US)")), said(None, "English (US)"));
        assert_eq!(show(&call("virtualDesktopChanged").append1("Desktop 2")), said(None, "Desktop 2"));
        assert_eq!(show(&call("powerProfileChanged").append1("power-saver")), said(Some(Icon::Leaf), "Power saver"));
        assert_eq!(show(&call("powerProfileChanged").append1("performance")), said(Some(Icon::Speed), "Performance"));
        assert_eq!(show(&call("touchpadEnabledChanged").append1(false)), said(None, "Touchpad off"));
        assert_eq!(show(&call("wifiEnabledChanged").append1(true)), said(Some(Icon::Wifi(3)), "Wi-Fi on"));
        assert_eq!(show(&call("bluetoothEnabledChanged").append1(false)), said(Some(Icon::BluetoothOff), "Bluetooth off"));
        assert_eq!(show(&call("wwanEnabledChanged").append1(true)), said(None, "Mobile broadband on"));
        assert_eq!(show(&call("virtualKeyboardEnabledChanged").append1(true)), said(None, "Virtual keyboard on"));
        assert_eq!(show(&call("powerManagementInhibitedChanged").append1(true)), said(Some(Icon::Lock), "Sleep and screen lock blocked"));
        assert_eq!(show(&call("powerManagementInhibitedChanged").append1(false)), said(Some(Icon::Lock), "Sleep and screen lock allowed"));
    }

    #[test]
    fn unknown_and_malformed_calls_are_ignored() {
        assert_eq!(show(&call("somethingElse").append1(1)), None);
        assert_eq!(show(&call("volumeChanged")), None);
        assert_eq!(show(&call("volumeChanged").append1("loud")), None);
        assert_eq!(show(&call("touchpadEnabledChanged").append1(1)), None);
        assert_eq!(show(&call("kbdLayoutChanged").append1("")), None, "nothing to say");
    }

    #[test]
    fn only_an_off_switch_in_the_osd_group_counts() {
        assert!(plasma_off("[Theme]\nname=x\n\n[OSD]\nEnabled=false\n"));
        for on in ["", "[OSD]\nEnabled=true\n", "[OSD]\n", "[Other]\nEnabled=false\n", "[OSD]\nx=1\n[Other]\nEnabled=false\n"] {
            assert!(!plasma_off(on), "{on:?}");
        }
    }

    #[test]
    fn fades_in_holds_and_fades_out() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut t = Timing { since: t0, last: t0 };
        let alphas: Vec<f32> = [0, 75, 150, 1500, 1575, 1650].map(|ms| t.alpha(at(ms), FADE)).to_vec();
        assert_eq!(alphas, [0.0, 0.5, 1.0, 1.0, 0.5, 0.0]);
        assert!(!t.gone(at(1649), FADE) && t.gone(at(1650), FADE));
        t.again(at(1575), FADE);
        assert_eq!((t.alpha(at(1575), FADE), t.alpha(at(1650), FADE)), (0.5, 1.0), "from where it was");
        assert!(!t.gone(at(3224), FADE) && t.gone(at(3225), FADE), "the time starts over");
        let t = Timing { since: t0, last: t0 };
        assert_eq!((t.alpha(t0, Duration::ZERO), t.alpha(at(1499), Duration::ZERO), t.alpha(at(1500), Duration::ZERO)), (1.0, 1.0, 0.0));
        assert!(t.gone(at(1500), Duration::ZERO));
    }

    #[test]
    #[ignore = "writes the indicator to a PNG to look at; run with OSD=path"]
    fn sheet() {
        let Ok(path) = std::env::var("OSD") else { return };
        let (regular, bold) = (Font::load("sans").unwrap(), Font::load("sans:semibold").unwrap());
        let config = Config::default();
        let geo = Geometry::new(1.48, 0, &config);
        let tint = theme::tints(250.0, &config);
        let look = Look { top: tint[0], bottom: tint[1], opacity: 0.36, border: 1.0, shadow: 1.0, gloss: 1.0, blur: false };
        let calls = [
            call("volumeChanged").append1(62),
            call("volumeChanged").append1(0),
            call("volumeChanged").append2(150, 150),
            call("screenBrightnessChanged").append3(45, "HDMI-A-1", "HP Inc. OMEN 32c"),
            call("bluetoothEnabledChanged").append1(false),
            call("kbdLayoutChanged").append1("Spanish (Latin American)"),
        ];
        let mut out = Pixmap::new(1100, 800).unwrap();
        out.fill(resvg::tiny_skia::Color::from_rgba8(70, 96, 130, 255));
        for (i, call) in calls.iter().enumerate() {
            let show = show(call).unwrap();
            let filled = show.level.map_or(0.0, |(p, max)| p as f32 / max as f32);
            let one = render(&show, filled, geo, &look, (&regular, &bold, [0.3, 0.6, 1.0]), 1).unwrap();
            out.draw_pixmap((i % 2 * 550) as i32 + 40, (i / 2 * 250) as i32 + 30, one.as_ref(), &Default::default(), Default::default(), None);
        }
        out.save_png(path).unwrap();
    }
}
