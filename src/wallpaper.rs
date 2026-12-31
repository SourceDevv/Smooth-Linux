//! The wallpaper of each screen while plasmashell is not there. It has a thread and a connection
//! to the compositor of its own.
use crate::media::bus_call;
use crate::{draw, icons, notifier, osd, setup, sys, theme};
use dbus::Message;
use dbus::channel::Channel;
use resvg::tiny_skia::{Color, FilterQuality, Pixmap, PixmapPaint, Transform};
use rustix::fs::inotify;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface},
};
use wayland_protocols_plasma::output_order::v1::client::kde_output_order_v1::{self, KdeOutputOrderV1};

const PLASMA: &str = "org.kde.plasmashell";
const TIMEOUT: Duration = Duration::from_millis(500);
/// KWin takes a surface of this scope for the desktop: Show Desktop and the overview keep it.
const SCOPE: &str = "desktop";
/// The chosen picture, in our own directory.
const CHOSEN: &str = "wallpaper";
const APPLETS: &str = "plasma-org.kde.plasma.desktop-appletsrc";
/// The user's own pictures: far past an 8K or a 108 megapixel photo, short of using up the memory.
const FILE_LIMIT: u64 = 128 << 20;
const SIDE: u32 = 12288;
const DARK: [u8; 3] = [20, 22, 28];

/// What a screen shows.
#[derive(Clone, Debug, PartialEq)]
enum Wall {
    /// A picture file or a wallpaper package.
    Picture(PathBuf),
    Color([u8; 3]),
}

/// What Plasma's settings say for each screen, by the number Plasma gives it.
fn plasma(appletsrc: &str) -> BTreeMap<u32, Wall> {
    #[derive(Default)]
    struct Containment<'a> {
        screen: Option<u32>,
        plugin: &'a str,
        wallpaper: &'a str,
        panel: bool,
        image: &'a str,
        color: &'a str,
    }
    let mut all: BTreeMap<u32, Containment> = BTreeMap::new();
    let mut at = None;
    for line in appletsrc.lines().map(str::trim) {
        if line.starts_with('[') {
            at = line.strip_prefix("[Containments][").and_then(|l| l.split_once(']')).and_then(|(id, rest)| Some((id.parse::<u32>().ok()?, rest)));
            continue;
        }
        let (Some((id, group)), Some((key, value))) = (at, line.split_once('=')) else { continue };
        let containment = all.entry(id).or_default();
        match (group, key) {
            ("", "lastScreen") => containment.screen = value.parse().ok(),
            ("", "plugin") => containment.plugin = value,
            ("", "wallpaperplugin") => containment.wallpaper = value,
            // Panels and the tray's own containment also name a screen and a wallpaper.
            ("", "formfactor") => containment.panel |= value == "2" || value == "3",
            ("", "activityId") => containment.panel |= value.is_empty(),
            ("[Wallpaper][org.kde.image][General]", "Image") => containment.image = value,
            ("[Wallpaper][org.kde.color][General]", "Color") => containment.color = value,
            _ => {}
        }
    }
    let mut screens = BTreeMap::new();
    // shortcut: with several activities the first one's wallpaper is taken, follow the current one
    // if activities are ever used.
    for c in all.values().filter(|c| !c.panel && c.plugin != "org.kde.panel") {
        let wall = match c.wallpaper {
            "org.kde.image" => notifier::local_path(c.image).map(Wall::Picture),
            "org.kde.color" => draw::rgb(c.color).map(|rgb| Wall::Color(rgb.map(|v| (v * 255.0).round() as u8))),
            _ => None,
        };
        if let (Some(screen), Some(wall)) = (c.screen, wall) {
            screens.entry(screen).or_insert(wall);
        }
    }
    screens
}

/// Of a package's pictures the smallest that covers the screen, or else the largest.
fn choose(sizes: &[(u32, u32)], screen: (u32, u32)) -> Option<usize> {
    let area = |i: &usize| u64::from(sizes[*i].0) * u64::from(sizes[*i].1);
    let covers = |i: &usize| sizes[*i].0 >= screen.0 && sizes[*i].1 >= screen.1;
    (0..sizes.len()).filter(covers).min_by_key(area).or_else(|| (0..sizes.len()).max_by_key(area))
}

/// The file to read for `path` on a screen of that size: itself, or one of a package's.
fn file_for(path: &Path, screen: (u32, u32)) -> Option<PathBuf> {
    if !path.is_dir() {
        return Some(path.into());
    }
    let (sizes, mut files): (Vec<_>, Vec<_>) = fs::read_dir(path.join("contents/images"))
        .ok()?
        .filter_map(|entry| {
            let file = entry.ok()?.path();
            let kind = file.extension()?.to_str()?.to_ascii_lowercase();
            let (w, h) = file.file_stem()?.to_str()?.split_once('x')?;
            let size = (w.parse().ok()?, h.parse().ok()?);
            matches!(kind.as_str(), "png" | "jpg" | "jpeg" | "webp").then_some((size, file))
        })
        .unzip();
    Some(files.swap_remove(choose(&sizes, screen)?))
}

fn read(file: &Path) -> Option<Pixmap> {
    notifier::decode_within(icons::read_regular(file, FILE_LIMIT)?, SIDE, SIDE)
}

/// The scale and the corner that make `image` cover `screen`, centred.
fn cover(image: (u32, u32), screen: (u32, u32)) -> (f32, f32, f32) {
    let ((w, h), (sw, sh)) = ((image.0 as f32, image.1 as f32), (screen.0 as f32, screen.1 as f32));
    let k = (sw / w).max(sh / h);
    (k, (sw - w * k) / 2.0, (sh - h * k) / 2.0)
}

/// Half as wide and high, each pixel the average of four.
fn halve(image: &Pixmap) -> Option<Pixmap> {
    let mut out = Pixmap::new(image.width() / 2, image.height() / 2)?;
    let (from, row, width) = (image.data(), image.width() as usize * 4, out.width() as usize);
    for (i, pixel) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let at = i / width * 2 * row + i % width * 8;
        for (c, v) in pixel.iter_mut().enumerate() {
            let sum: u16 = [at, at + 4, at + row, at + row + 4].iter().map(|&p| u16::from(from[p + c])).sum();
            *v = ((sum + 2) / 4) as u8;
        }
    }
    Some(out)
}

/// The screen's picture: `image` covering it, on the plain colour.
fn paint(image: Option<&Pixmap>, plain: [u8; 3], screen: (u32, u32)) -> Option<Pixmap> {
    let mut out = Pixmap::new(screen.0, screen.1)?;
    out.fill(Color::from_rgba8(plain[0], plain[1], plain[2], 255));
    let Some(image) = image else { return Some(out) };
    // Bicubic alone aliases below half size.
    let mut small: Option<Pixmap> = None;
    loop {
        let from = small.as_ref().unwrap_or(image);
        if cover((from.width(), from.height()), screen).0 > 0.5 || from.width() < 2 || from.height() < 2 {
            break;
        }
        small = halve(from);
    }
    let from = small.as_ref().unwrap_or(image);
    let (k, x, y) = cover((from.width(), from.height()), screen);
    let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
    out.draw_pixmap(0, 0, from.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, x, y), None);
    Some(out)
}

fn chosen_file() -> Option<PathBuf> {
    Some(theme::config_dir()?.join("smooth-linux").join(CHOSEN))
}

/// `--wallpaper`: that picture on every screen, or with none Plasma's again.
pub fn set(picture: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let file = chosen_file().ok_or("HOME is not set")?;
    let Some(picture) = picture else {
        return match fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {}: {e}", file.display()).into()),
            _ => Ok(()),
        };
    };
    let picture = std::path::absolute(picture)?;
    if file_for(&picture, (1920, 1080)).and_then(|f| read(&f)).is_none() {
        return Err(format!("cannot read {} as a PNG, JPEG or WebP picture", picture.display()).into());
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    // In one step, so the shell never reads half a path.
    let temporary = file.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&temporary, picture.as_os_str().as_bytes())?;
    fs::rename(temporary, file)?;
    Ok(())
}

/// The session bus, for whether Plasma's shell is there.
struct Bus(Channel);

impl Bus {
    fn open() -> Result<(Bus, bool), Box<dyn Error>> {
        let mut bus = osd::session()?;
        let ask = |method| bus_call(method).ok_or("no bus call");
        // Watched before asked, so no change falls between the two.
        let rule = format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{PLASMA}'");
        bus.send_with_reply_and_block(ask("AddMatch")?.append1(rule), TIMEOUT)?;
        let owned: Option<bool> = bus.send_with_reply_and_block(ask("NameHasOwner")?.append1(PLASMA), TIMEOUT)?.get1();
        bus.set_watch_enabled(true);
        Ok((Bus(bus), owned.ok_or("no answer about Plasma's shell")?))
    }

    fn fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the connection owns this descriptor and outlives the borrow of `self`.
        unsafe { BorrowedFd::borrow_raw(self.0.watch().fd) }
    }

    /// The login splash waits for Plasma's shell to say the desktop is up: say it in its place.
    fn desktop_is_up(&self) {
        if let Some(call) = splash_call() {
            let _ = self.0.send(call);
            self.0.flush();
        }
    }

    /// Whether the shell is there, if that changed; an error once the bus is gone.
    fn changed(&self) -> Result<Option<bool>, Box<dyn Error>> {
        if self.0.read_write(Some(Duration::ZERO)).is_err() || !self.0.is_connected() {
            return Err("the session bus is gone".into());
        }
        Ok(std::iter::from_fn(|| self.0.pop_message()).filter_map(|m| owner(&m)).last())
    }
}

fn splash_call() -> Option<Message> {
    let mut call = Message::new_method_call("org.kde.KSplash", "/KSplash", "org.kde.KSplash", "setStage").ok()?.append1("desktop");
    // No splash, none started.
    call.set_auto_start(false);
    call.set_no_reply(true);
    Some(call)
}

/// Whether the signal says Plasma's shell has come or gone.
fn owner(signal: &Message) -> Option<bool> {
    let (name, _, new) = signal.get3::<&str, &str, &str>();
    (signal.member().is_some_and(|m| &*m == "NameOwnerChanged") && name == Some(PLASMA)).then(|| new.is_some_and(|n| !n.is_empty()))
}

struct Screen {
    output: wl_output::WlOutput,
    layer: LayerSurface,
    /// Logical size, once configured.
    size: Option<(u32, u32)>,
    scale: u32,
    /// What is on it, and at what size in pixels.
    drawn: Option<((u32, u32), Option<Wall>)>,
}

struct Wallpaper {
    qh: QueueHandle<Wallpaper>,
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    screens: Vec<Screen>,
    /// Connector names in Plasma's order, and the list being received.
    order: Vec<String>,
    listed: Vec<String>,
    plasma_there: bool,
    /// Something changed that may change what a screen shows.
    dirty: bool,
}

impl Wallpaper {
    /// A surface for every screen without Plasma's shell, none with it.
    fn sync(&mut self) {
        if self.plasma_there {
            self.screens.clear();
            return;
        }
        for output in self.outputs.outputs() {
            if self.screens.iter().any(|s| s.output == output) {
                continue;
            }
            let surface = self.compositor.create_surface(&self.qh);
            let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Background, Some(SCOPE), Some(&output));
            layer.set_anchor(Anchor::all());
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            if let Ok(nowhere) = Region::new(&self.compositor) {
                layer.wl_surface().set_input_region(Some(nowhere.wl_region()));
            }
            layer.commit();
            // shortcut: whole scales only, as the rest of the shell; a fractional one is drawn larger
            // and scaled down by KWin. Use wp_viewporter if that looks soft.
            let scale = self.outputs.info(&output).map_or(1, |i| i.scale_factor.max(1) as u32);
            self.screens.push(Screen { output, layer, size: None, scale, drawn: None });
        }
    }

    /// The number Plasma gives that screen.
    fn number(&self, output: &wl_output::WlOutput) -> u32 {
        let info = self.outputs.info(output);
        let listed = info.as_ref().and_then(|i| i.name.as_ref()).and_then(|name| self.order.iter().position(|n| n == name));
        // shortcut: without kde_output_order_v1, the order the screens were announced in.
        let announced = || self.outputs.outputs().filter_map(|o| self.outputs.info(&o)).filter(|i| info.as_ref().is_some_and(|own| i.id < own.id)).count();
        listed.unwrap_or_else(announced) as u32
    }

    /// Draw the screens that do not show what they should. A picture is read once for those that
    /// share it, and dropped at the end.
    fn draw(&mut self) {
        if !std::mem::take(&mut self.dirty) || self.screens.is_empty() {
            return;
        }
        let chosen = chosen_file().and_then(|f| fs::read(f).ok()).map(|path| Wall::Picture(OsString::from_vec(path).into()));
        let screens = match chosen {
            Some(_) => BTreeMap::new(),
            None => theme::config_dir().and_then(|d| fs::read_to_string(d.join(APPLETS)).ok()).map(|text| plasma(&text)).unwrap_or_default(),
        };
        let mut read_last: Option<(PathBuf, Option<Pixmap>)> = None;
        for i in 0..self.screens.len() {
            let screen = &self.screens[i];
            let Some((w, h)) = screen.size else { continue };
            let pixels = (w * screen.scale, h * screen.scale);
            let wall = chosen.clone().or_else(|| screens.get(&self.number(&screen.output)).or_else(|| screens.values().next()).cloned());
            let shown = Some((pixels, wall.clone()));
            if screen.drawn == shown {
                continue;
            }
            let (mut plain, mut image) = (DARK, None);
            match &wall {
                Some(Wall::Color(color)) => plain = *color,
                Some(Wall::Picture(path)) => {
                    let file = file_for(path, pixels).unwrap_or_else(|| path.clone());
                    if read_last.as_ref().is_none_or(|(last, _)| *last != file) {
                        // The one before goes first: never two in memory.
                        drop(read_last.take());
                        let picture = read(&file);
                        if picture.is_none() {
                            eprintln!("smooth-linux: cannot read the wallpaper {}", file.display());
                        }
                        read_last = Some((file, picture));
                    }
                    image = read_last.as_ref().and_then(|(_, picture)| picture.as_ref());
                }
                None => eprintln!("smooth-linux: no wallpaper is set for this screen"),
            }
            match self.show(&self.screens[i], paint(image, plain, pixels)) {
                Ok(()) => self.screens[i].drawn = shown,
                Err(e) => eprintln!("smooth-linux: cannot draw the wallpaper: {e}"),
            }
        }
    }

    fn show(&self, screen: &Screen, picture: Option<Pixmap>) -> Result<(), Box<dyn Error>> {
        let mut picture = picture.ok_or("empty screen")?;
        crate::swap_red_blue(picture.data_mut());
        let (w, h) = (picture.width() as i32, picture.height() as i32);
        // A pool of its own, gone with this call: the memory is freed once KWin releases the buffer.
        let mut pool = SlotPool::new(picture.data().len(), &self.shm)?;
        let (buffer, canvas) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888)?;
        canvas[..picture.data().len()].copy_from_slice(picture.data());
        let surface = screen.layer.wl_surface();
        let opaque = Region::new(&self.compositor)?;
        opaque.add(0, 0, w, h);
        surface.set_opaque_region(Some(opaque.wl_region()));
        surface.set_buffer_scale(screen.scale as i32);
        surface.damage_buffer(0, 0, w, h);
        buffer.attach_to(surface)?;
        screen.layer.commit();
        Ok(())
    }

    fn screen(&mut self, surface: &wl_surface::WlSurface) -> Option<&mut Screen> {
        self.screens.iter_mut().find(|s| s.layer.wl_surface() == surface)
    }
}

/// Run the wallpaper on a thread of its own. Without what it needs it says so and ends.
pub fn start() {
    let thread = std::thread::Builder::new().name("wallpaper".into()).spawn(|| {
        if let Err(e) = run() {
            eprintln!("smooth-linux: no wallpaper: {e}");
        }
    });
    if let Err(e) = thread {
        eprintln!("smooth-linux: no wallpaper: {e}");
    }
}

/// Whether the chosen picture was set or removed since the last look.
fn chosen_changed(watcher: &OwnedFd) -> bool {
    let mut buffer = [MaybeUninit::uninit(); 1024];
    let mut events = inotify::Reader::new(watcher, &mut buffer);
    let mut changed = false;
    while let Ok(event) = events.next() {
        changed |= event.file_name().is_some_and(|n| n.to_bytes() == CHOSEN.as_bytes());
    }
    changed
}

fn run() -> Result<(), Box<dyn Error>> {
    let (bus, plasma_there) = Bus::open()?;
    let watcher = chosen_file().and_then(|f| f.parent().map(crate::watch)).transpose().unwrap_or_else(|e| {
        eprintln!("smooth-linux: a new wallpaper is not noticed: {e}");
        None
    });
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Wallpaper>(&conn)?;
    let qh = queue.handle();
    let _order: Option<KdeOutputOrderV1> = globals.bind(&qh, 1..=1, Order).ok();
    let mut wallpaper = Wallpaper {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh)?,
        shm: Shm::bind(&globals, &qh)?,
        screens: Vec::new(),
        order: Vec::new(),
        listed: Vec::new(),
        plasma_there,
        dirty: true,
        qh,
    };
    // Learn the screens and their order.
    queue.roundtrip(&mut wallpaper)?;
    wallpaper.sync();
    let mut told = false;
    loop {
        if let Some(there) = bus.changed()? {
            wallpaper.plasma_there = there;
            wallpaper.sync();
            wallpaper.dirty = true;
        }
        if watcher.as_ref().is_some_and(chosen_changed) {
            // The same path may hold another picture now.
            wallpaper.screens.iter_mut().for_each(|s| s.drawn = None);
            wallpaper.dirty = true;
        }
        wallpaper.draw();
        if !told && wallpaper.screens.iter().any(|s| s.drawn.is_some()) && setup::plasma_off() {
            told = true;
            bus.desktop_is_up();
        }
        let mut extra = vec![bus.fd()];
        extra.extend(watcher.as_ref().map(|w| w.as_fd()));
        sys::dispatch(&mut queue, &mut wallpaper, &extra, None)?;
    }
}

/// Marks the screen order's events.
struct Order;

impl Dispatch2<KdeOutputOrderV1, Wallpaper> for Order {
    fn event(&self, state: &mut Wallpaper, _: &KdeOutputOrderV1, event: kde_output_order_v1::Event, _: &Connection, _: &QueueHandle<Wallpaper>) {
        match event {
            kde_output_order_v1::Event::Output { output_name } => state.listed.push(output_name),
            kde_output_order_v1::Event::Done => {
                state.order = std::mem::take(&mut state.listed);
                state.dirty = true;
            }
            _ => {}
        }
    }
}

impl CompositorHandler for Wallpaper {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if let Some(screen) = self.screen(surface) {
            screen.scale = factor.max(1) as u32;
            self.dirty = true;
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Wallpaper {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        // Made again when a screen comes or Plasma's shell goes.
        self.screens.retain(|s| s.layer.wl_surface() != layer.wl_surface());
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        let size = configure.new_size;
        if let Some(screen) = self.screen(layer.wl_surface()).filter(|_| size.0 > 0 && size.1 > 0) {
            screen.size = Some(size);
            self.dirty = true;
        }
    }
}

impl OutputHandler for Wallpaper {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.sync();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.dirty = true;
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.screens.retain(|s| s.output != output);
        self.dirty = true;
    }
}

impl ShmHandler for Wallpaper {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Wallpaper {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(Wallpaper);
smithay_client_toolkit::delegate_dispatch2!(Wallpaper);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_screens_desktop_is_read_and_panels_are_not() {
        let text = "\
[Containments][4][Wallpaper][org.kde.image][General]
Image=/nothing/without/a/screen.png

[Containments][2]
activityId=
formfactor=2
lastScreen=0
plugin=org.kde.panel
wallpaperplugin=org.kde.image

[Containments][2][Wallpaper][org.kde.image][General]
Image=/panel.png

[Containments][3]
activityId=
formfactor=0
lastScreen=0
plugin=org.kde.plasma.systemtray
wallpaperplugin=org.kde.image

[Containments][3][Wallpaper][org.kde.image][General]
Image=/tray.png

[Containments][43]
activityId=a
formfactor=0
lastScreen=0
plugin=org.kde.plasma.folder
wallpaperplugin=org.kde.image

[Containments][43][General]
Image=/not/the/wallpaper.png

[Containments][43][Wallpaper][org.kde.image][General]
Image=file:///home/u/Im%C3%A1genes/Mi%20foto.jpg

[Containments][50]
activityId=a
lastScreen=2
plugin=org.kde.plasma.folder
wallpaperplugin=org.kde.color

[Containments][50][Wallpaper][org.kde.color][General]
Color=10,20,30

[Containments][60]
activityId=a
lastScreen=3
plugin=org.kde.plasma.folder
wallpaperplugin=org.kde.slideshow

[ScreenMapping]
lastScreen=1
";
        let screens = plasma(text);
        assert_eq!(screens.get(&0), Some(&Wall::Picture("/home/u/Imágenes/Mi foto.jpg".into())));
        assert_eq!(screens.get(&2), Some(&Wall::Color([10, 20, 30])));
        assert_eq!(screens.keys().copied().collect::<Vec<_>>(), [0, 2], "screens 1 and 3 have nothing: they take the lowest's");
    }

    #[test]
    fn a_package_gives_the_smallest_picture_that_covers_the_screen() {
        let sizes = [(5120, 2880), (1920, 1080), (2560, 1440), (1440, 2960)];
        assert_eq!(choose(&sizes, (2560, 1440)), Some(2));
        assert_eq!(choose(&sizes, (2000, 1100)), Some(2));
        assert_eq!(choose(&sizes, (7680, 4320)), Some(0), "none covers it: the largest");
        assert_eq!(choose(&[], (1, 1)), None);
        let dir = crate::pins::scratch("wallpaper-package");
        fs::create_dir_all(dir.join("contents/images")).unwrap();
        for name in ["1920x1080.jpg", "3840x2160.png", "9000x9000.svg", "readme.txt"] {
            fs::write(dir.join("contents/images").join(name), "").unwrap();
        }
        assert_eq!(file_for(&dir, (2560, 1440)), Some(dir.join("contents/images/3840x2160.png")));
        assert_eq!(file_for(&dir.join("a.png"), (1, 1)), Some(dir.join("a.png")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_picture_covers_the_screen_centred() {
        assert_eq!(cover((4000, 2000), (1000, 1000)), (0.5, -500.0, 0.0));
        assert_eq!(cover((1000, 2000), (2000, 1000)), (2.0, 0.0, -1500.0));
        assert_eq!(cover((1920, 1080), (1920, 1080)), (1.0, 0.0, 0.0));
    }

    #[test]
    fn a_much_larger_picture_is_averaged_not_sampled() {
        // One pixel black, the next white: sampling a few of them does not give grey everywhere.
        let mut fine = Pixmap::new(1024, 512).unwrap();
        for (i, pixel) in fine.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = if (i % 1024 + i / 1024) % 2 == 0 { 0 } else { 255 };
            *pixel = [v, v, v, 255];
        }
        let small = paint(Some(&fine), DARK, (100, 50)).unwrap();
        assert!(small.data().as_chunks::<4>().0.iter().all(|p| p[0].abs_diff(128) <= 2 && p[3] == 255));
        assert_eq!(paint(None, [1, 2, 3], (2, 1)).unwrap().data(), [1, 2, 3, 255, 1, 2, 3, 255]);
    }

    #[test]
    fn the_splash_is_told_without_being_started_or_answering() {
        let call = splash_call().unwrap();
        assert_eq!(call.member().as_deref(), Some("setStage"));
        assert_eq!(call.get1::<&str>(), Some("desktop"));
        assert!(!call.get_auto_start() && call.get_no_reply());
    }

    #[test]
    fn only_plasmas_shell_coming_or_going_counts() {
        let signal = |name: &str, new: &str| Message::new_signal("/org/freedesktop/DBus", "org.freedesktop.DBus", "NameOwnerChanged").unwrap().append3(name, "", new);
        assert_eq!(owner(&signal(PLASMA, ":1.5")), Some(true));
        assert_eq!(owner(&signal(PLASMA, "")), Some(false));
        assert_eq!(owner(&signal("org.other", ":1.5")), None);
    }
}
