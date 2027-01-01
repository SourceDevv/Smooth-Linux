//! A glass pill with the pinned apps of the Plasma task manager.
mod config;
mod date;
mod launcher;
mod notify;
mod paint;
mod panels;
mod pills;
mod protocols;
mod screens;
mod services;
mod settings;
mod setup;
mod setupwindow;
mod store;
mod sys;

use launcher::apps::{App, Catalog};
use pills::autohide::AutoHide;
use config::{Config, Key};
use paint::draw::{Item, Sprite};
use launcher::launch::{Hold, Launches};
use panels::menu::Menu;
use pills::place::{BAR, CLOCK, DESKTOPS, Place, SYSTEM};
use std::rc::Rc;
use resvg::tiny_skia::{Pixmap, PixmapMut};
use rustix::fs::inotify;
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    background_effect::{BackgroundEffectHandler, BackgroundEffectState},
    data_device_manager::DataDeviceManagerState,
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    output::{OutputData, OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{BTN_LEFT, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        xdg::{
            XdgPositioner, XdgShell,
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, error::Error, fs, process::ExitCode};
use paint::theme::Theme;
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::Capability as Effect,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor as Edge, ConstraintAdjustment, Gravity};
use services::windows::{Click, Windows, WindowsHandler};

/// Time step of an animation's first frame, about one refresh.
const FIRST_STEP: f32 = 0.008;

/// Start a program detached from the pill, with the token that lets it take the focus.
fn spawn(mut command: Command, token: Option<String>) {
    if let Some(token) = token {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    let program = command.get_program().to_owned();
    if let Err(e) = start_detached(command) {
        eprintln!("smooth-linux: cannot run {program:?}: {e}");
    }
}

/// [`spawn`] without a token, for a caller that has its own say when it fails.
fn start_detached(mut command: Command) -> std::io::Result<()> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).process_group(0).spawn()?;
    // Reap it, so it does not stay behind as a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The name of every layer surface. KWin tells the kind of window from it, and any it does not know is
/// a normal one, which its Scale effect animates when it opens and closes: a ghost of the pill as a
/// panel ends. Those of Plasma's own panels are left alone.
const NAMESPACE: &str = "dock";

/// A program waiting for its activation token.
type Start = Mutex<Option<Pending>>;

/// What waits for an activation token.
enum Pending {
    Run(Command),
    Tray { key: String, x: i32, y: i32 },
    /// A notification's button with this key, or without one the notification itself.
    Notice { id: u32, key: Option<String> },
}

fn notice_command(id: u32, key: Option<String>, token: Option<String>) -> notify::notices::Command {
    match key {
        Some(key) => notify::notices::Command::Press(id, key, token),
        None => notify::notices::Command::Open(id, token),
    }
}

/// What the cached glass was painted for.
type Key_ = (paint::draw::Geometry, i32, paint::draw::Look, u32, bool);
/// Where the regions were put: slide offset, hidden, how it hides, edge left free, capsule width,
/// lifted panels and the island's capsule.
type Regions = (i32, bool, [bool; 3], i32, [bool; 2], [i32; 4]);

struct Pill {
    qh: QueueHandle<Pill>,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    effects: BackgroundEffectState,
    conn: Connection,
    layer_shell: LayerShell,
    panel: panels::panel::State,
    /// Sound, network, displays and battery; none if its thread cannot start.
    system: Option<services::system::System>,
    /// The icons other programs keep in the tray.
    tray: Option<services::tray::Tray>,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    layer: LayerSurface,
    xdg: Option<XdgShell>,
    pointer: Option<ThemedPointer>,
    catalog: Catalog,
    pin_file: PathBuf,
    stored: launcher::pinfile::Stored,
    /// The .desktop file of each unpinned app seen, by its key.
    desktops: HashMap<String, Option<PathBuf>>,
    apps: Vec<App>,
    /// How many of `apps` are pins.
    pins: usize,
    geo: paint::draw::Geometry,
    /// The screen this shell is on.
    output: wl_output::WlOutput,
    /// The name its clock pill was last told under, to take it back.
    spot_name: Option<String>,
    /// What it shares with the shells of the other screens.
    link: screens::Link,
    config_path: PathBuf,
    config: Config,
    theme: Theme,
    /// Icons and glass are kept in the byte order of the shared buffer, so frames are plain copies.
    sprite_sizes: (u32, u32),
    glass: Option<(Key_, Pixmap)>,
    /// The capsule's width right now, and the width its glass was painted for.
    width: f32,
    glass_width: i32,
    drawn_width: i32,
    launches: Launches,
    hold: Option<Hold>,
    press_serial: u32,
    preview: panels::preview::State,
    /// A window dragged out of the preview.
    haul: panels::haul::State,
    /// How far the pill has slid away, 0 to 1.
    slide: f32,
    hidden: bool,
    auto_hide: AutoHide,
    drawn_offset: i32,
    regions: Option<Regions>,
    /// The bar's last picture without the island's wave, to draw the next step of the wave on.
    still: Vec<u8>,
    windows: Windows,
    reported: HashSet<String>,
    activation: Option<ActivationState>,
    seat: Option<wl_seat::WlSeat>,
    menu: Option<Menu>,
    scale: u32,
    configured: bool,
    /// Horizontal position of the pointer while it is over the pill.
    at: Option<f32>,
    /// The app the button went down on.
    pressed: Option<String>,
    /// A button is down on the pill.
    held: bool,
    gesture: launcher::drag::Gesture,
    clock: pills::clock::Closed,
    system_pill: pills::systempill::SystemPill,
    /// The usage and temperature pills.
    meters: pills::meters::Meters,
    island: pills::island::Island,
    /// The hardware pill the left button went down on, in the bar's surface.
    meter_pressed: Option<usize>,
    /// The desktops pill.
    dots: pills::desktops::Dots,
    /// The side pills' own surfaces, while they are placed apart; by pill, none for the bar.
    sides: [Option<pills::sidepill::SidePill>; pills::place::PILLS],
    /// The strips along the bottom and top edges that call a marked group.
    edges: [pills::sidepill::Edge; 2],
    /// The Start icon's state on screen, and whether the button went down on it.
    start_item: Item,
    start_pressed: bool,
    /// The overlay where the pills are arranged.
    organize: Option<Box<pills::organize::Open>>,
    /// The left button went down on the time pill.
    clock_pressed: bool,
    frame_pending: bool,
    last_frame: Option<u32>,
    cursor: Option<CursorIcon>,
    exit: bool,
    /// The bar can no longer be drawn, which ends this shell as a failure.
    broken: bool,
}

impl Pill {
    fn load_icons(&mut self) {
        let rest = self.geo.icon as u32 * self.scale;
        let large = (rest as f32 * self.geo.peak).ceil() as u32;
        let all = self.sprite_sizes != (rest, large);
        self.sprite_sizes = (rest, large);
        for app in self.apps.iter_mut().filter(|a| all || a.sprite.is_none()) {
            let load = |size| {
                let icon = app.icon.as_deref().and_then(|path| paint::icons::load(path, size));
                icon.or_else(|| paint::draw::tile(size)).map(|mut p| {
                    swap_red_blue(p.data_mut());
                    p
                })
            };
            app.sprite = load(rest).zip(load(large)).map(|(rest, large)| Sprite { rest, large });
        }
    }

    fn screen(&self) -> Option<smithay_client_toolkit::output::OutputInfo> {
        self.outputs.info(&self.output)
    }

    /// Let shortcuts find this shell by the name of its screen.
    fn name_screen(&self) {
        if let Some(name) = self.screen().and_then(|i| i.name) {
            self.link.name(name);
        }
    }

    /// The sizes that suit the screen, by which side pills the bar holds. All have every pill's
    /// width.
    fn sizes(&self) -> pills::organize::Sizes {
        let n = self.apps.len();
        let screen = self.screen();
        // With no screen to measure, assume an ordinary one, as wide as it takes.
        let size = screen.as_ref().and_then(|i| i.logical_size).unwrap_or((i32::MAX, 1080));
        let widths: [f32; pills::place::PILLS] = std::array::from_fn(|i| self.side_width(i));
        let (config, pins) = (self.config.clone(), self.pins);
        let fit = move |with: [bool; pills::place::PILLS]| {
            let held = std::array::from_fn(|i| if with[i] { widths[i] } else { 0.0 });
            let zoom = paint::draw::zoom(size, n, pins, held, &config);
            let geo = paint::draw::Geometry::new(zoom, n, &config).pinned(pins).started();
            (0..pills::place::PILLS).fold(geo, |geo, i| geo.with(i, widths[i]))
        };
        pills::organize::Sizes { fit: Rc::new(fit), screen: size.0 }
    }

    /// The bar's sizes and place, with the side pills it holds.
    fn fitting(&self) -> paint::draw::Geometry {
        let sizes = self.sizes();
        let places = Place::all(&self.config);
        let with_bar = sizes.joined(places);
        let held = |geo: paint::draw::Geometry| (0..pills::place::PILLS).fold(geo, |geo, i| geo.with(i, if with_bar[i] { self.side_width(i) } else { 0.0 }));
        let mut geo = held(sizes.geo(places));
        (geo.top, geo.align) = (places[BAR].top, places[BAR].align);
        // Spare room for apps to come, so the surface rarely has to be resized.
        let n = self.apps.len();
        let mut room = held(paint::draw::Geometry::new(geo.zoom, (n / 6 + 1) * 6, &self.config).pinned(self.pins).started()).surface_size().0;
        if sizes.screen != i32::MAX {
            // Centred, the compositor must land on the pixel the overlay shows.
            room = pills::place::parity(room.min(sizes.screen).max(geo.surface_size().0), sizes.screen);
        }
        geo.room = room;
        geo
    }

    /// The geometry as it is on screen, with the capsule at its animated width.
    fn shown(&self) -> paint::draw::Geometry {
        let mut geo = self.geo;
        geo.room = self.geo.surface_size().0;
        let width = (self.width.round() as i32).min(geo.room - geo.reach * 2 - geo.before() - geo.after());
        geo.extra = width - self.geo.width();
        geo
    }

    fn place(&self) {
        let (w, h) = self.geo.surface_size();
        self.layer.set_size(w as u32, h as u32);
        pills::place::pin(&self.layer, Place { top: self.geo.top, align: self.geo.align }, &self.geo);
    }

    /// Follow a change of screen or settings.
    fn refit(&mut self) {
        let geo = self.fitting();
        let moved = self.sides_move(geo);
        // The island comes and goes by itself, which closes nothing.
        let held = |geo: &paint::draw::Geometry| {
            let mut held = pills::place::held(geo);
            held[pills::place::ISLAND] = false;
            held
        };
        let was = (self.geo.top, self.geo.align, held(&self.geo), self.geo.order);
        if moved || was != (geo.top, geo.align, held(&geo), geo.order) {
            // What hangs from a pill cannot follow it elsewhere.
            if self.panel.drop_open() {
                self.clock.changed = true;
            }
            self.menu = None;
            self.preview_dismiss();
        }
        if geo != self.geo {
            self.apply(geo);
        }
        self.sides_sync();
    }

    fn apply(&mut self, geo: paint::draw::Geometry) {
        let resized = geo.surface_size() != self.geo.surface_size();
        let first = self.sprite_sizes == (0, 0);
        self.geo = geo;
        if first || !self.theme.animate {
            self.width = geo.width() as f32;
        }
        eprintln!("smooth-linux: capsule {}x{}, icons {}", geo.width(), geo.height, geo.icon);
        self.load_icons();
        self.place();
        if resized {
            // Draw again once the compositor has configured the new size.
            self.configured = false;
            self.layer.commit();
        }
    }

    fn reload_config(&mut self) {
        let (config, _) = config::load(&self.config_path);
        if config != self.config {
            self.config = config;
            self.theme.accent = self.theme.accent_for(&self.config);
            self.dots_update();
            services::sensors::board().want(services::sensors::Want::of(&self.config));
            self.meters_changed();
            services::media::board().want(self.config.on(Key::Island) && self.config.on(Key::IslandMedia));
            self.refit();
            self.tick();
            self.redraw();
            // What hangs open keeps its own picture of the old look.
            self.draw_menu();
            self.preview_repaint();
            self.notices_changed();
            for kind in panels::panel::KINDS {
                self.panel_refresh(kind);
            }
        }
    }

    /// Settings asked for the overlay, by leaving a file next to the config with the screen it was
    /// opened from. Only one shell takes it: that screen's, or any when there is no such screen.
    fn reorganize_asked(&self) -> bool {
        let file = self.config_path.with_file_name("reorganize");
        let Ok(asked) = fs::read_to_string(&file) else { return false };
        let elsewhere = self.screen().and_then(|i| i.name).is_none_or(|mine| mine != asked)
            && self.outputs.outputs().any(|o| self.outputs.info(&o).and_then(|i| i.name).is_some_and(|n| n == asked));
        !elsewhere && fs::remove_file(file).is_ok()
    }

    fn blurs(&self) -> bool {
        self.effect.is_some() && self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur))
    }

    fn look(&self, blur: bool) -> paint::draw::Look {
        self.theme.look(&self.config, blur)
    }

    /// The pin a window belongs to: by its names, or because its .desktop file is the pinned one.
    fn pinned_of(&self, window: &services::windows::Window) -> Option<usize> {
        let pins = &self.apps[..self.pins];
        pin_of(pins, window).or_else(|| {
            let file = self.desktops.get(&unpinned_key(window))?.as_ref()?;
            pins.iter().position(|a| a.path.as_ref() == Some(file))
        })
    }

    /// The entry a window belongs to.
    fn entry_of(&self, window: &services::windows::Window) -> Option<usize> {
        self.pinned_of(window).or_else(|| {
            let key = unpinned_key(window);
            self.apps.iter().skip(self.pins).position(|a| a.key == key).map(|i| i + self.pins)
        })
    }

    /// The open windows of entry `i`, oldest first.
    fn windows_of(&self, i: usize) -> impl Iterator<Item = &services::windows::Window> {
        self.windows.list.iter().filter(move |w| w.shown() && self.entry_of(w) == Some(i))
    }

    fn index_of(&self, key: &str) -> Option<usize> {
        self.apps.iter().position(|a| a.key == key)
    }

    fn attention(&self) -> bool {
        self.windows.list.iter().any(|w| w.attention && w.shown() && self.entry_of(w).is_some())
    }

    /// A sound for each window of the bar that starts to ask for attention, unless it is to be
    /// quiet.
    fn sound_attention(&self) {
        let mut due = false;
        for window in self.windows.list.iter().filter(|w| w.shown() && self.entry_of(w).is_some()) {
            due |= self.link.hear(&window.uuid, window.attention);
        }
        if due && !notify::notices::board().look(|s| s.quiet || s.hushed) {
            notify::chime::play();
        }
    }

    /// Add and remove the entries of unpinned apps as their windows come and go.
    fn sync_apps(&mut self) {
        let mut open: Vec<String> = Vec::new();
        let mut first = Vec::new();
        for window in self.windows.list.iter().filter(|w| w.shown()) {
            let catalog = &self.catalog;
            self.desktops.entry(unpinned_key(window)).or_insert_with(|| catalog.find(&window.app_id, &window.resource));
        }
        for window in &self.windows.list {
            if window.shown() && self.pinned_of(window).is_none() {
                let key = unpinned_key(window);
                if key != "app:" && !open.contains(&key) {
                    open.push(key);
                    first.push(window);
                }
            }
        }
        let catalog = &self.catalog;
        let changed = launcher::apps::sync(&mut self.apps, self.pins, &open, |a| &a.key, |key| {
            let window = open.iter().position(|k| k == key).map(|i| first[i]);
            let (id, resource, icon) = window.map_or(("", "", ""), |w| (&w.app_id, &w.resource, &w.icon_name));
            let mut app = catalog.unpinned(key, id, resource, icon);
            app.item.appear = 0.0;
            app
        });
        if changed {
            self.load_icons();
            self.refit();
            self.redraw();
        }
    }

    /// Take the pins from our file, or Plasma's list, if the file changed.
    fn reload_pins(&mut self) {
        let stored = launcher::pinfile::read(&self.pin_file);
        if stored == self.stored {
            return;
        }
        let plasma = match self.catalog.plasma() {
            Ok(plasma) => plasma,
            Err(e) if !matches!(stored, launcher::pinfile::Stored::List(_)) => return eprintln!("smooth-linux: {e}"),
            Err(_) => Vec::new(),
        };
        let mut apps = self.catalog.pins(&launcher::pinfile::shown(&stored, &plasma));
        self.stored = stored;
        let mut old = std::mem::take(&mut self.apps);
        for app in &mut apps {
            // One that was already on the bar, pinned or not, just moves.
            match old.iter().position(|o| o.path == app.path) {
                Some(i) => {
                    let before = old.remove(i);
                    (app.sprite, app.item) = (before.sprite, before.item);
                }
                None => app.item.appear = 0.0,
            }
        }
        let pins = apps.len();
        apps.extend(old.into_iter().filter(|o| o.key.starts_with("app:")));
        (self.apps, self.pins) = (apps, pins);
        self.sync_apps();
        self.load_icons();
        self.refit();
        self.redraw();
        self.targets_changed();
    }

    /// Pin or unpin the app with this key.
    fn set_pinned(&mut self, key: &str, pin: bool) {
        let Some(path) = self.index_of(key).and_then(|i| self.apps[i].path.clone()) else { return };
        self.change_pins(|catalog, stored, plasma| launcher::pinfile::change(stored, plasma, pin, &catalog.entry_for(&path), &path, |e| catalog.resolve(e)));
    }

    /// Write what `change` makes of the pins, and show it.
    fn change_pins(&mut self, change: impl FnOnce(&Catalog, &launcher::pinfile::Stored, &[String]) -> Option<Vec<String>>) {
        let stored = launcher::pinfile::read(&self.pin_file);
        let plasma = match self.catalog.plasma() {
            Ok(plasma) => plasma,
            // Without it, the first change would lose Plasma's list.
            Err(e) if stored == launcher::pinfile::Stored::Missing => return eprintln!("smooth-linux: {e}"),
            Err(_) => Vec::new(),
        };
        let Some(list) = change(&self.catalog, &stored, &plasma) else {
            return eprintln!("smooth-linux: {} cannot be read, so it is not replaced", self.pin_file.display());
        };
        match launcher::pinfile::write(&self.pin_file, &list) {
            Ok(()) => self.reload_pins(),
            Err(e) => eprintln!("smooth-linux: cannot save {}: {e}", self.pin_file.display()),
        }
    }

    /// What every item is heading for.
    fn targets(&self, now: Instant) -> Vec<Item> {
        let geo = self.shown();
        let under = self.under_pointer();
        let dragged = self.gesture.drag.as_ref();
        let plan = self.plan(geo);
        (0..self.apps.len())
            .map(|i| {
                let key = self.apps[i].key.as_str();
                let near = self.near(&geo, geo.icon_center(i));
                // The pressed icon dips while the pointer stays on it.
                let size = if self.pressed.as_deref() == Some(key) && under == Some(i) { near * 0.92 } else { near };
                let open = self.windows_of(i).count();
                let active = self.windows_of(i).any(|w| w.active);
                let attention = self.windows_of(i).any(|w| w.attention);
                let mut item = Item::marked(size, open, active, attention, self.theme.accent);
                if let Some(since) = self.launches.opening(key) {
                    if open == 0 {
                        (item.dot, item.color) = (4.0, [1.0, 1.0, 1.0, 0.8]);
                    }
                    if self.theme.animate {
                        let turn = now.saturating_duration_since(since).as_secs_f32() * std::f32::consts::TAU;
                        item.pulse = 0.25 + 0.75 * (0.5 + 0.5 * turn.cos());
                    }
                }
                if let Some(hold) = self.hold.as_ref().filter(|h| h.key == key && !h.fired) {
                    item.ring = hold.progress(now);
                }
                if let Some(drag) = dragged {
                    if drag.key == key {
                        let ends = geo.icon_center(0)..=geo.icon_center(self.apps.len() - 1);
                        item.shift = drag.centre().clamp(*ends.start(), *ends.end()) - geo.icon_center(i);
                        item.lift = 1.0;
                    } else if let Some((order, pins)) = &plan
                        && let Some(to) = order.iter().position(|&from| from == i)
                    {
                        // Make room: head for the slot it would have after the drop.
                        let after = geo.pinned(*pins);
                        item.shift = after.icon_center(to) - geo.icon_center(i) + (geo.origin().0 - after.origin().0) as f32;
                    }
                }
                item
            })
            .collect()
    }

    /// The magnification of an icon centred at `centre`; none while something is dragged.
    fn near(&self, geo: &paint::draw::Geometry, centre: f32) -> f32 {
        let at = self.at.filter(|_| self.gesture.drag.is_none());
        at.map_or(1.0, |x| launcher::magnify::scale_at((x - centre) / geo.slot as f32, geo.peak))
    }

    /// What the Start icon is heading for: marked while its menu is open, and dipped while pressed.
    fn start_target(&self) -> Item {
        let geo = self.shown();
        let near = self.near(&geo, geo.start_center());
        let size = if self.start_pressed { near * 0.92 } else { near };
        let highlight = if self.panel.showing(panels::panel::Kind::Start) { 1.0 } else { 0.0 };
        Item { size, highlight, ..Item::REST }
    }

    /// The Start icon was clicked.
    fn start_clicked(&mut self) {
        let geo = self.shown();
        let bar = self.pill_rect(BAR);
        let [x, y, w, h] = geo.start_rect();
        let (ox, oy) = geo.origin();
        self.start_toggle([bar[0] + x - ox, bar[1] + y - oy, w, h], bar, Place::bar(&self.config));
    }

    /// Where the entries would go if the dragged one were dropped now.
    fn plan(&self, geo: paint::draw::Geometry) -> Option<(Vec<usize>, usize)> {
        let drag = self.gesture.drag.as_ref()?;
        // Without a .desktop file there is nothing to pin.
        self.apps.get(self.index_of(&drag.key)?)?.path.as_ref()?;
        let keys: Vec<&str> = self.apps.iter().map(|a| a.key.as_str()).collect();
        let left = geo.apps_left() as f32;
        launcher::drag::plan(&keys, self.pins, &drag.key, drag.centre(), left, geo.slot as f32, geo.sep as f32)
    }

    /// Where each entry is on screen, by its .desktop file or, without one, its key.
    fn positions(&self) -> Vec<((Option<PathBuf>, String), f32)> {
        let geo = self.shown();
        let id = |a: &App| (a.path.clone(), if a.path.is_some() { String::new() } else { a.key.clone() });
        self.apps.iter().enumerate().map(|(i, a)| (id(a), geo.icon_center(i) + a.item.shift)).collect()
    }

    /// Let go of the dragged icon: save its new place, and glide every icon from where it is.
    fn drop_drag(&mut self) {
        let geo = self.shown();
        let plan = self.plan(geo);
        let Some(drag) = self.gesture.end() else { return };
        let Some((order, pins)) = plan else { return };
        let Some(to) = order.iter().position(|&i| self.apps[i].key == drag.key) else { return };
        let Some(file) = self.apps[order[to]].path.clone() else { return };
        let before = order[to + 1..pins].first().and_then(|&i| self.apps[i].path.clone());
        let was = self.positions();
        self.change_pins(|catalog, stored, plasma| {
            launcher::pinfile::place(stored, plasma, &catalog.entry_for(&file), &file, before.as_deref(), |e| catalog.resolve(e))
        });
        let now = self.positions();
        for (i, (id, centre)) in now.into_iter().enumerate() {
            if let Some((_, from)) = was.iter().find(|(w, _)| *w == id) {
                self.apps[i].item.shift = from - centre;
                // The dropped one comes down as it glides.
                self.apps[i].item.lift = if self.apps[i].path.as_ref() == Some(&file) { 1.0 } else { 0.0 };
            }
        }
        self.redraw();
    }

    fn under_pointer(&self) -> Option<usize> {
        let at = self.at?;
        self.geo.slot_at(f64::from(at), f64::from(self.geo.origin().1))
    }

    fn slide_target(&self) -> f32 {
        if self.hidden { 1.0 } else { 0.0 }
    }

    fn settled(&self) -> bool {
        let now = Instant::now();
        // The side pills' own surfaces move on their own.
        self.slide == self.slide_target()
            && self.width == self.geo.width() as f32
            && (!self.theme.animate || self.launches.deadline().is_none())
            && !self.hold.as_ref().is_some_and(|h| h.filling(now))
            && self.targets(now).iter().zip(&self.apps).all(|(to, a)| *to == a.item)
            && self.start_target() == self.start_item
            && (!self.in_bar(SYSTEM) || self.system_pill.turn == self.turn_target())
            && (!self.in_bar(DESKTOPS) || self.dots.settled())
            && (!self.in_bar(pills::place::ISLAND) || !self.island.animating())
    }

    fn step(&mut self, dt: f32) {
        let targets = self.targets(Instant::now());
        let animate = self.theme.animate;
        let ease = |a, b| if animate { launcher::magnify::ease(a, b, dt) } else { b };
        for (app, to) in self.apps.iter_mut().zip(targets) {
            app.item = app.item.toward(to, ease);
        }
        self.slide = ease(self.slide, self.slide_target());
        self.width = launcher::magnify::pixels(self.width, self.geo.width() as f32, ease);
        let start = self.start_target();
        self.start_item = self.start_item.toward(start, ease);
        if self.in_bar(SYSTEM) {
            self.system_turn(dt);
        }
        if self.in_bar(DESKTOPS) {
            self.dots.step(dt, animate);
        }
    }

    /// The pointer, the windows or hiding changed. While a frame is pending the next one picks it up.
    fn targets_changed(&mut self) {
        if !self.frame_pending && !self.settled() {
            self.last_frame = None;
            self.step(FIRST_STEP);
            self.draw(true);
        }
    }

    /// Run the timers, then decide whether the pill hides or shows.
    fn tick(&mut self) {
        let now = Instant::now();
        let opening: Vec<(String, HashSet<String>)> =
            self.apps.iter().enumerate().filter(|(_, a)| self.launches.opening(&a.key).is_some()).map(|(i, a)| (a.key.clone(), self.uuids(i))).collect();
        self.launches.update(|key| opening.iter().find(|(k, _)| k == key).map(|(_, ids)| ids.clone()).unwrap_or_default(), now);
        if self.hold.as_mut().is_some_and(|h| h.fire(now)) {
            self.held_long();
        }
        self.haul.tick(now);
        self.preview_update(now);
        let menu = self.menu.as_ref().is_some_and(|m| m.side.is_none());
        // Panels of the side pills only hold the bar while they grow out of it; the bar stays
        // under its own Start menu.
        let system = self.panel.open(panels::panel::Kind::System) || self.panel.open(panels::panel::Kind::Tray);
        let panel = (self.panel.open(panels::panel::Kind::Clock) && self.in_bar(CLOCK)) || (system && self.in_bar(SYSTEM)) || self.panel.open(panels::panel::Kind::Start);
        let restored = self.auto_hide.restore(now);
        let at = self.auto_hide.pointer(self.at.is_some(), !self.auto_hides(BAR) && self.hidden, now);
        let keep = at || self.held || menu || self.preview.open() || panel || self.attention();
        let delay = Duration::from_millis(self.config.get(Key::HideDelay) as u64);
        self.hides_tick(keep, delay, now);
        if restored {
            self.redraw();
        }
        // While hidden the time is left alone, and read again before it shows.
        self.clock.ticker.set(!self.side_hidden(CLOCK) || self.panel.open(panels::panel::Kind::Clock));
        self.panel_tick();
        self.island_tick();
    }

    /// When the loop has to wake without any event.
    fn deadline(&self) -> Option<Instant> {
        let hold = self.hold.as_ref().and_then(|h| h.deadline(Instant::now()));
        let sides = self.sides.iter().flatten().filter_map(|s| s.auto_hide.deadline()).min();
        let edges = self.edges.iter().filter_map(|e| e.auto_hide.deadline()).min();
        [self.auto_hide.deadline(), sides, edges, self.launches.deadline(), hold, self.preview.deadline(), self.haul.deadline(), self.panel.deadline(), self.island_deadline()].into_iter().flatten().min()
    }

    fn uuids(&self, i: usize) -> HashSet<String> {
        self.windows_of(i).map(|w| w.uuid.clone()).collect()
    }

    /// The button stayed down long enough: open another window.
    fn held_long(&mut self) {
        let Some(i) = self.hold.as_ref().and_then(|h| self.index_of(&h.key)) else { return };
        if self.theme.animate {
            self.apps[i].item.pop = 1.0;
        }
        self.apps[i].item.ring = 0.0;
        self.launch(i, self.press_serial, true);
    }

    /// The left button was released on the app it was pressed on.
    fn activate_app(&mut self, i: usize, serial: u32) {
        let windows: Vec<_> = self.windows_of(i).collect();
        let state: Vec<(bool, u64)> = windows.iter().map(|w| (w.active, w.used)).collect();
        match services::windows::click(&state) {
            Click::Activate(k) => windows[k].activate(),
            Click::Minimize(k) => windows[k].minimize(),
            Click::Launch => self.launch(i, serial, false),
        }
    }

    /// Open the app, or with `another` a further window of it, unless it is already opening.
    fn launch(&mut self, i: usize, serial: u32, another: bool) {
        let app = &self.apps[i];
        let Some(path) = &app.path else { return };
        let command = another.then(|| app.new_window()).flatten().unwrap_or_else(|| {
            let mut command = Command::new("kioclient");
            command.arg("exec").arg(path);
            command
        });
        let (key, known) = (app.key.clone(), self.uuids(i));
        if self.launches.start(&key, known, Instant::now()) {
            self.start(command, serial);
        }
    }

    /// Start a program, asking for an activation token first when the compositor hands them out.
    fn start(&mut self, command: Command, serial: u32) {
        match (&self.activation, &self.seat) {
            // 0 is no click at all, as for a shortcut: a token asked for without one is no good.
            (Some(activation), Some(seat)) if serial != 0 => activation.request_token(
                &self.qh,
                RequestData { app_id: None, seat_and_serial: Some((seat.clone(), serial)), surface: Some(self.layer.wl_surface().clone()), udata: Mutex::new(Some(Pending::Run(command))) },
            ),
            _ => spawn(command, None),
        }
    }

    /// Open the settings, at `category` when they are not already open.
    fn open_settings(&mut self, serial: u32, category: Option<&str>) {
        // shortcut: an open window keeps its category; tell it which once it listens for that.
        match self.windows.list.iter().find(|w| w.app_id == settings::APP_ID) {
            Some(window) => window.activate(),
            None => {
                let mut command = Command::new(env::current_exe().unwrap_or_else(|_| "smooth-linux".into()));
                command.arg("--settings").args(category).env(screens::SCREEN, self.screen().and_then(|i| i.name).unwrap_or_default());
                self.start(command, serial);
            }
        }
    }

    /// The row a popup hangs from on a pill's surface, which way it opens, and the sign of its
    /// offset: away from the screen edge.
    fn popup_side(geo: &paint::draw::Geometry) -> (i32, Edge, Gravity, f32) {
        let oy = geo.origin().1;
        if geo.top { (oy + geo.height - 1, Edge::Bottom, Gravity::Bottom, 1.0) } else { (oy, Edge::Top, Gravity::Top, -1.0) }
    }

    /// Open the menu beside a pill at `x`, holding the pointer until it closes. `side` is the pill
    /// whose own surface it hangs from.
    fn open_menu(&mut self, x: f64, serial: u32, key: Option<String>, side: Option<usize>) {
        let (Some(xdg), Some(seat)) = (&self.xdg, &self.seat) else { return };
        let zoom = self.geo.height as f32 / 40.0;
        // The font is dropped again as soon as the label is drawn.
        let font = paint::text::Font::load(&self.theme.font);
        let app = key.as_deref().and_then(|k| self.index_of(k)).map(|i| (i < self.pins, self.apps[i].path.is_some(), self.windows_of(i).next().is_some()));
        let entries = panels::menu::entries(app);
        let Some((layout, content)) = panels::menu::content(font.as_ref(), zoom, self.scale, &entries) else { return };
        let Ok(positioner) = XdgPositioner::new(xdg) else { return };
        let (w, h) = layout.size();
        positioner.set_size(layout.width, layout.height);
        let parent = side.and_then(|i| self.sides[i].as_ref().map(|s| (i, s)));
        let (geo, width) = parent.map_or((self.geo, self.geo.surface_size().0), |(i, s)| (self.side_geo(i), s.width()));
        let (row, anchor, gravity, away) = Self::popup_side(&geo);
        positioner.set_anchor_rect((x as i32).clamp(0, width - 1), row, 1, 1);
        positioner.set_anchor(anchor);
        positioner.set_gravity(gravity);
        positioner.set_offset(0, (away * 6.0 * zoom).round() as i32);
        positioner.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::FlipY);
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let Ok(popup) = Popup::from_surface(None, &positioner, &self.qh, surface, xdg) else { return };
        parent.map_or(&self.layer, |(_, s)| &s.layer).get_popup(popup.xdg_popup());
        popup.xdg_popup().grab(seat, serial);
        popup.xdg_surface().set_window_geometry(layout.margin, layout.margin, w - layout.margin * 2, h - layout.margin * 2);
        popup.wl_surface().commit();
        self.menu = Some(Menu { popup, effect, layout, content, entries, key, scale: self.scale, hover: None, pressed: None, configured: false, side });
    }

    fn close_menu(&mut self) {
        self.menu = None;
        self.tick();
    }

    fn draw_menu(&mut self) {
        let blur = self.blurs();
        let look = self.look(blur);
        let Some(menu) = self.menu.as_ref().filter(|m| m.configured) else { return };
        let result = (|| -> Result<(), Box<dyn Error>> {
            let mut pixels = panels::menu::render(menu.layout, &menu.content, &look, menu.scale, menu.hover).ok_or("empty menu")?;
            swap_red_blue(pixels.data_mut());
            let (w, h) = (pixels.width() as i32, pixels.height() as i32);
            let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
            canvas[..pixels.data().len()].copy_from_slice(pixels.data());
            let surface = menu.popup.wl_surface();
            let card = Region::new(&self.compositor)?;
            let m = menu.layout.margin;
            let radius = (paint::ui::MENU_RADIUS * menu.layout.zoom).round() as i32;
            for [x, y, w, h] in paint::draw::rounded_rows([m, m, menu.layout.width, menu.layout.height], radius) {
                card.add(x, y, w, h);
            }
            surface.set_input_region(Some(card.wl_region()));
            if let Some(effect) = &menu.effect {
                effect.set_blur_region(blur.then(|| card.wl_region()));
            }
            surface.set_buffer_scale(menu.scale as i32);
            surface.damage_buffer(0, 0, w, h);
            buffer.attach_to(surface)?;
            surface.commit();
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("smooth-linux: cannot draw the menu: {e}");
            self.menu = None;
        }
    }

    fn redraw(&mut self) {
        let callback = !self.frame_pending && !self.settled();
        self.draw(callback);
        self.sides_draw();
    }

    fn draw(&mut self, callback: bool) {
        if !self.configured {
            return;
        }
        if let Err(e) = self.try_draw(callback) {
            eprintln!("smooth-linux: cannot draw: {e}");
            (self.exit, self.broken) = (true, true);
        }
    }

    fn try_draw(&mut self, callback: bool) -> Result<(), Box<dyn Error>> {
        // The overlay shows the pills itself while it is open.
        let waiting = self.organize_hides();
        self.organize_stale();
        let blur = self.blurs() && !waiting;
        let look = self.look(blur);
        let geo = self.shown();
        // While the width animates the glass keeps the widest one it needs, and is cut narrower.
        self.glass_width = if geo.width() == self.geo.width() { geo.width() } else { self.glass_width.max(self.geo.width()).max(geo.width()) };
        let glass_width = self.glass_width.min(geo.surface_size().0 - geo.reach * 2 - geo.before() - geo.after());
        let key = (self.geo, glass_width, look, self.scale, waiting);
        let repaint = self.glass.as_ref().is_none_or(|(k, _)| *k != key);
        let painted = paint::draw::Geometry { extra: glass_width - self.geo.width(), ..geo };
        if repaint {
            let (w, h) = painted.surface_size();
            let mut glass = if waiting {
                Pixmap::new(w as u32 * self.scale, h as u32 * self.scale)
            } else {
                paint::draw::glass(&look, painted, self.scale)
            }
            .ok_or("empty surface")?;
            swap_red_blue(glass.data_mut());
            self.glass = Some((key, glass));
        }
        let held = pills::sidepill::SIDES.into_iter().filter(|&i| geo.sides[i] > 0 && !self.pill_lifted(i)).collect::<Vec<_>>();
        let buffer_scale = self.scale;
        let faces: Vec<(i32, Pixmap)> = held.into_iter().filter_map(|i| Some((geo.rect(i)[0], self.pill_face(i, geo.side(false), look, buffer_scale)?.clone()))).collect();
        let Some((_, glass)) = &self.glass else { return Ok(()) };
        let (w, h) = (glass.width() as i32, glass.height() as i32);
        let scale = self.scale as i32;
        let after = self.plan(geo).map_or(geo.pins, |(_, pins)| pins);
        // Slid away completely, the far end of the shadow is at the edge.
        let offset = (self.slide * (geo.travel() * scale) as f32).round() as i32;
        let gone = self.slide >= 1.0;
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        // Every buffer gets the whole image, whatever it held before.
        let canvas = &mut canvas[..glass.data().len()];
        let rows = geo.rows(offset, scale, h);
        let cut = (glass_width != geo.width()).then(|| {
            let span = |g: paint::draw::Geometry| ((g.origin().0 - g.reach) * scale, (g.width() + g.reach * 2) * scale);
            (span(painted), span(geo))
        });
        if offset == 0 && cut.is_none() {
            canvas.copy_from_slice(glass.data());
        } else {
            canvas.fill(0);
            let row = w as usize * 4;
            for y in rows.start.max(offset)..rows.end.min(h + offset) {
                let from = &glass.data()[(y - offset) as usize * row..][..row];
                let to = &mut canvas[y as usize * row..][..row];
                match cut {
                    None => to.copy_from_slice(from),
                    Some((from_span, to_span)) => paint::draw::narrow(from, to, from_span, to_span),
                }
            }
        }
        if !waiting && !gone {
            let visible = &mut canvas[(rows.start * w * 4) as usize..(rows.end * w * 4) as usize];
            let mut target = PixmapMut::from_bytes(visible, w as u32, rows.len() as u32).ok_or("bad buffer")?;
            let dy = offset - rows.start;
            for (x, face) in &faces {
                let left = (x - geo.reach) * scale;
                target.draw_pixmap(left, dy, face.as_ref(), &Default::default(), Default::default(), None);
            }
            let entries = self.apps.iter().map(|a| (a.sprite.as_ref(), &a.item));
            paint::draw::items(&mut target, geo, entries, self.theme.accent, self.scale, true, dy, after);
            paint::draw::start(&mut target, geo, &self.start_item, self.theme.accent, self.scale, true, dy);
        }
        self.still.clear();
        if !waiting && !gone && geo.sides[pills::place::ISLAND] > 0 && self.island.has_wave() {
            self.still.extend_from_slice(canvas);
            self.island.paint_wave(canvas, (w, h), geo.rect(pills::place::ISLAND), (geo.align, geo.side_zoom()), self.scale, offset, self.theme.accent);
        }

        let surface = self.layer.wl_surface();
        let (auto, hides, off) = (self.auto_hides(BAR), self.hides(BAR), self.auto_hide.strip_off());
        let island = self.pill_shape(pills::place::ISLAND, geo.rect(pills::place::ISLAND), geo.align);
        let regions = (offset, self.hidden, [auto, hides, off], geo.width(), [panels::panel::Kind::Clock, panels::panel::Kind::System].map(|k| self.panel.lifted(k)), island);
        if repaint || self.regions != Some(regions) {
            self.regions = Some(regions);
            let ox = geo.origin().0;
            let width = geo.width();
            // Every pill here, and the gaps between them, along the edge.
            let (left, all) = (ox - geo.before(), width + geo.before() + geo.after());
            let sides = pills::sidepill::SIDES.into_iter().filter(|&i| !self.pill_lifted(i)).map(|i| self.pill_shape(i, geo.rect(i), geo.align));
            let sides = sides.flat_map(|rect| paint::draw::rounded_rows(rect, geo.radius)).filter(|r| r[2] > 0);
            let shape: Vec<[i32; 4]> = geo.capsule_rows().into_iter().chain(sides).collect();
            let input = Region::new(&self.compositor)?;
            if hides && self.hidden {
                // Only a strip at the edge, to call the pill back; covered, one row, as the
                // window's tabs are right there.
                let (top, height) = geo.strip(if auto { 2 } else { 1 });
                if !off {
                    input.add(left, top, all, height);
                }
            } else {
                for &[x, y, w, h] in &shape {
                    input.add(x, y, w, h);
                }
                if hides {
                    // Out to the edge, or resting the pointer there would hide it again.
                    let (top, height) = geo.strip(geo.gap.max(geo.radius));
                    input.add(left, top, all, height);
                }
            }
            // Clicks anywhere else pass through.
            surface.set_input_region(Some(input.wl_region()));
            if let Some(effect) = &self.effect {
                let area = Region::new(&self.compositor)?;
                let down = offset / scale;
                for &[x, y, w, h] in &shape {
                    let (top, bottom) = if offset == 0 { (y, y + h) } else { geo.clip(y + down, y + h + down) };
                    if bottom > top && !gone {
                        area.add(x, top, w, bottom - top);
                    }
                }
                effect.set_blur_region(blur.then(|| area.wl_region()));
            }
        }
        // A lifted icon leaves the band that usually changes.
        let lifted = self.apps.iter().any(|a| a.item.lift > 0.0);
        let faces = std::mem::take(&mut self.clock.changed) | std::mem::take(&mut self.system_pill.changed) | std::mem::take(&mut self.dots.changed) | std::mem::take(&mut self.meters.changed) | std::mem::take(&mut self.island.changed);
        if repaint || faces || lifted || offset != self.drawn_offset || geo.width() != self.drawn_width {
            (self.drawn_offset, self.drawn_width) = (offset, geo.width());
            surface.set_buffer_scale(scale);
            surface.damage_buffer(0, 0, w, h);
        } else {
            let (top, height) = self.geo.band();
            surface.damage_buffer(0, top * scale + offset, w, height * scale);
        }
        if callback {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        }
        buffer.attach_to(surface)?;
        self.layer.commit();
        Ok(())
    }

    /// A step of the wave of an island in the bar's surface: the pixels as they were, with new
    /// bars, and only those damaged. False when the bar has to be painted whole.
    fn bar_wave(&mut self) -> bool {
        if !self.configured || self.slide != 0.0 || !self.settled() {
            return false;
        }
        let geo = self.shown();
        let Some((_, glass)) = &self.glass else { return false };
        let (w, h) = (glass.width() as i32, glass.height() as i32);
        if self.still.len() != (w * h * 4) as usize {
            return false;
        }
        let Ok((buffer, canvas)) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return false };
        let canvas = &mut canvas[..self.still.len()];
        canvas.copy_from_slice(&self.still);
        let Some([x, y, wide, tall]) = self.island.paint_wave(canvas, (w, h), geo.rect(pills::place::ISLAND), (geo.align, geo.side_zoom()), self.scale, 0, self.theme.accent) else { return false };
        let surface = self.layer.wl_surface();
        if buffer.attach_to(surface).is_err() {
            return false;
        }
        surface.damage_buffer(x, y, wide, tall);
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        self.layer.commit();
        true
    }

    fn pill_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        // Hidden under a window, a click on the edge is for the window.
        if self.hidden && !self.auto_hides(BAR) {
            if matches!(event.kind, PointerEventKind::Press { .. }) {
                self.auto_hide.press(Instant::now());
                self.at = None;
                self.edge_press(usize::from(self.geo.top));
                self.redraw();
                return;
            }
            if self.auto_hide.strip_off() && !matches!(event.kind, PointerEventKind::Leave { .. }) {
                self.at = None;
                return;
            }
        }
        let (x, y) = event.position;
        let slot = self.geo.slot_at(x, y);
        let over = slot.map(|i| self.apps[i].key.clone());
        let shown = self.shown();
        let on = |pill: usize| {
            let [px, py, pw, ph] = shown.rect(pill).map(f64::from);
            (px..px + pw).contains(&x) && (py..py + ph).contains(&y)
        };
        let (on_clock, on_system, on_desktops) = (on(CLOCK), on(SYSTEM), on(DESKTOPS));
        let on_meter = pills::meters::METERS.into_iter().find(|&i| on(i));
        let capsule = self.pill_shape(pills::place::ISLAND, shown.rect(pills::place::ISLAND), shown.align);
        let on_island = {
            let [px, py, pw, ph] = capsule.map(f64::from);
            (px..px + pw).contains(&x) && (py..py + ph).contains(&y)
        };
        let pointed = (on_island && !matches!(event.kind, PointerEventKind::Leave { .. })).then(|| (x - f64::from(capsule[0])) as f32);
        self.island_point(pointed, capsule[2], self.geo.side_zoom());
        let on_start = shown.on_start(x, y);
        let part = on_system.then(|| self.system_pill.part(x - f64::from(shown.rect(SYSTEM)[0]), self.geo.side_zoom()));
        let dot = on_desktops.then(|| self.dots.at((x - f64::from(shown.rect(DESKTOPS)[0])) as f32, self.geo.side_zoom())).flatten();
        match event.kind {
            PointerEventKind::Leave { .. } => {
                (self.at, self.pressed, self.hold, self.cursor, self.held) = (None, None, None, None, false);
                self.gesture.end();
                (self.clock_pressed, self.start_pressed, self.system_pill.pressed) = (false, false, None);
                self.meter_pressed = None;
                self.island.pressed = None;
                self.dots.leave();
                self.system_hover(None);
                return;
            }
            PointerEventKind::Motion { .. } if self.held => {
                if self.gesture.motion(x as f32, self.geo.zoom) {
                    (self.pressed, self.hold) = (None, None);
                    self.preview_dismiss();
                }
            }
            PointerEventKind::Enter { .. } => self.cursor = None,
            PointerEventKind::Press { button, serial, .. } => {
                self.preview_dismiss();
                if self.menu.is_some() {
                    self.close_menu();
                } else if button == BTN_LEFT {
                    self.held = true;
                    (self.clock_pressed, self.start_pressed, self.system_pill.pressed) = (on_clock, on_start, part);
                    self.dots.pressed = dot;
                    self.meter_pressed = on_meter;
                    self.island_press(true);
                    if let Some(i) = slot {
                        self.gesture.press(&self.apps[i].key, x as f32, self.shown().icon_center(i));
                    }
                    // Clicks on an app that is opening are ignored.
                    if let Some(key) = over.clone().filter(|k| self.launches.opening(k).is_none()) {
                        let launchable = slot.is_some_and(|i| self.apps[i].path.is_some());
                        self.hold = launchable.then(|| Hold::new(key.clone(), Instant::now()));
                        (self.pressed, self.press_serial) = (Some(key), serial);
                    }
                } else {
                    // Another button calls the hold and the drag off.
                    let dragging = self.gesture.end().is_some();
                    let cancelled = self.pressed.take().is_some() || dragging;
                    self.hold = None;
                    self.start_pressed = false;
                    if button == BTN_RIGHT && !cancelled {
                        self.open_menu(x, serial, over.clone(), None);
                    }
                }
            }
            PointerEventKind::Release { button: BTN_LEFT, serial, .. } => {
                self.held = false;
                self.drop_drag();
                if std::mem::take(&mut self.clock_pressed) && on_clock {
                    self.toggle_panel();
                }
                if std::mem::take(&mut self.start_pressed) && on_start {
                    self.start_clicked();
                }
                if let Some(pressed) = self.system_pill.pressed.take().filter(|&p| part == Some(p)) {
                    self.system_click(pressed);
                }
                self.desktops_click(dot);
                self.island_release();
                if self.meter_pressed.take().is_some_and(|p| on_meter == Some(p)) {
                    self.open_settings(serial, Some("hardware"));
                }
                let fired = self.hold.take().is_some_and(|h| h.fired);
                if let Some(key) = self.pressed.take()
                    && !fired
                    && over.as_ref() == Some(&key)
                    && let Some(i) = slot
                {
                    self.activate_app(i, serial);
                }
            }
            PointerEventKind::Axis { vertical, .. } if on_system => self.system_wheel(vertical),
            PointerEventKind::Axis { horizontal, vertical, .. } if on_desktops => self.desktops_wheel(horizontal, vertical),
            _ => {}
        }
        // Leaving the Start icon calls its click off.
        self.start_pressed &= on_start;
        self.system_hover(part);
        // Leaving the icon calls the click and the hold off.
        if self.pressed.is_some() && self.pressed != over {
            (self.pressed, self.hold) = (None, None);
        }
        self.at = Some(x as f32);
        let icon = if self.gesture.drag.is_some() { CursorIcon::Grabbing } else if slot.is_some() || on_clock || on_start || on_system || on_desktops || on_meter.is_some() || on_island { CursorIcon::Pointer } else { CursorIcon::Default };
        self.set_cursor(conn, icon);
    }

    fn set_cursor(&mut self, conn: &Connection, icon: CursorIcon) {
        if self.cursor != Some(icon)
            && let Some(pointer) = &self.pointer
            && pointer.set_cursor(conn, icon).is_ok()
        {
            self.cursor = Some(icon);
        }
    }

    fn menu_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        let Some(menu) = &mut self.menu else { return };
        let on = menu.layout.row_at(event.position.0, event.position.1).filter(|&i| {
            !matches!(event.kind, PointerEventKind::Leave { .. }) && menu.entries[i].enabled
        });
        let mut chosen = None;
        match event.kind {
            PointerEventKind::Press { .. } => menu.pressed = on,
            PointerEventKind::Release { serial, .. } => {
                if let Some(row) = menu.pressed.take().filter(|&p| on == Some(p)) {
                    chosen = Some((menu.entries[row].action, menu.key.take(), serial));
                }
            }
            PointerEventKind::Enter { .. } => self.cursor = None,
            _ => {}
        }
        let changed = menu.hover != on;
        menu.hover = on;
        if let Some((action, key, serial)) = chosen {
            self.close_menu();
            match (action, key) {
                (panels::menu::Action::Settings, _) => self.open_settings(serial, None),
                // Polite requests to all of them, on every desktop and screen.
                (panels::menu::Action::Close, Some(key)) => {
                    if let Some(i) = self.index_of(&key) {
                        self.windows_of(i).for_each(services::windows::Window::close);
                    }
                }
                (action, Some(key)) => self.set_pinned(&key, action == panels::menu::Action::Pin),
                (_, None) => {}
            }
            return;
        }
        if !matches!(event.kind, PointerEventKind::Leave { .. }) {
            self.set_cursor(conn, if on.is_some() { CursorIcon::Pointer } else { CursorIcon::Default });
        }
        if changed {
            self.draw_menu();
        }
    }
}

/// The key of the entry an app without a pin gets.
fn unpinned_key(window: &services::windows::Window) -> String {
    let id = if window.app_id.is_empty() { &window.resource } else { &window.app_id };
    format!("app:{}", id.to_lowercase())
}

fn pin_of(apps: &[App], window: &services::windows::Window) -> Option<usize> {
    services::windows::pin_of(apps.iter().map(|a| &a.names), &window.app_id, &window.resource)
}

/// tiny-skia writes RGBA, `wl_shm` wants BGRA. Blending does not care about the order.
fn swap_red_blue(pixels: &mut [u8]) {
    for p in pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

impl PointerHandler for Pill {
    fn pointer_frame(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            if &event.surface == self.layer.wl_surface() {
                self.pill_pointer(conn, event);
            } else if self.menu.as_ref().is_some_and(|m| m.popup.wl_surface() == &event.surface) {
                self.menu_pointer(conn, event);
            } else if self.preview.owns(&event.surface) {
                self.preview_pointer(conn, event);
            } else if self.panel.owns(&event.surface) {
                self.panel_pointer(conn, event);
            } else if let Some(side) = self.side_of(&event.surface) {
                self.side_pointer(side, conn, event);
            } else if let Some(edge) = self.edge_of(&event.surface) {
                self.edge_pointer(edge, conn, event);
            } else if self.organize_owns(&event.surface) {
                self.organize_pointer(conn, event);
            }
        }
        self.tick();
        self.targets_changed();
        self.sides_animate();
    }
}

impl CompositorHandler for Pill {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        let factor = factor.max(1) as u32;
        self.organize_scaled(surface, factor);
        if let Some(pill) = self.side_of(surface)
            && let Some(side) = &mut self.sides[pill]
        {
            side.scale = factor;
            self.side_draw(pill);
        }
        if surface == self.layer.wl_surface() && factor != self.scale {
            self.scale = factor;
            self.load_icons();
            self.redraw();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, time: u32) {
        if self.panel.owns(surface) {
            return self.panel_frame(surface);
        }
        if self.organize_owns(surface) {
            return self.organize_frame(time);
        }
        if let Some(pill) = self.side_of(surface) {
            return self.side_frame(pill, time);
        }
        if self.haul.owns(surface) {
            return self.haul.frame(surface, &self.compositor, &self.qh);
        }
        if surface != self.layer.wl_surface() {
            self.preview_frame(surface, time);
            return;
        }
        self.frame_pending = false;
        if self.settled() {
            // Nothing left to move: ask for no more frames.
            self.last_frame = None;
            return;
        }
        // Clamped, so the first frame after a pause does not jump.
        let dt = self.last_frame.map_or(FIRST_STEP, |last| (time.wrapping_sub(last) as f32 / 1000.0).min(0.034));
        self.last_frame = Some(time);
        self.step(dt);
        self.draw(true);
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Pill {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if layer.wl_surface() == self.layer.wl_surface() {
            self.exit = true;
        } else if self.haul.owns(layer.wl_surface()) {
            self.haul.closed(layer.wl_surface());
        } else if self.organize_owns(layer.wl_surface()) {
            self.organize_abort();
        } else if let Some(pill) = self.side_of(layer.wl_surface()) {
            // Made again by the next change of screen or settings.
            self.sides[pill] = None;
        } else if let Some(edge) = self.edge_of(layer.wl_surface()) {
            self.edge_closed(edge);
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        if self.panel.owns(layer.wl_surface()) {
            return self.panel_configured(layer.wl_surface());
        }
        if self.haul.owns(layer.wl_surface()) {
            return self.haul.configured(layer.wl_surface(), configure.new_size, &self.compositor, &self.qh);
        }
        if self.organize_owns(layer.wl_surface()) {
            return self.organize_configured((configure.new_size.0 as i32, configure.new_size.1 as i32));
        }
        if let Some(pill) = self.side_of(layer.wl_surface())
            && let Some(side) = &mut self.sides[pill]
        {
            side.configured = true;
            return self.side_draw(pill);
        }
        if let Some(edge) = self.edge_of(layer.wl_surface()) {
            return self.edge_configured(edge, configure.new_size.0 as i32);
        }
        if layer.wl_surface() == self.layer.wl_surface() {
            self.configured = true;
            self.redraw();
        }
    }
}

impl PopupHandler for Pill {
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup, configure: PopupConfigure) {
        if self.preview.owns(popup.wl_surface()) {
            self.preview_configured(configure.position);
            return;
        }
        if let Some(menu) = &mut self.menu {
            menu.configured = true;
        }
        self.draw_menu();
    }
    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        if self.preview.owns(popup.wl_surface()) {
            self.preview_dismiss();
        } else {
            self.close_menu();
        }
    }
}

impl Drop for Pill {
    fn drop(&mut self) {
        if let Some(name) = &self.spot_name {
            notify::notices::board().place(name, None);
        }
    }
}

/// The pill has no toplevel windows; the xdg shell is only there for its popup.
impl WindowHandler for Pill {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {}
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, _: WindowConfigure, _: u32) {}
}

impl BackgroundEffectHandler for Pill {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {
        self.redraw();
    }
}

impl SeatHandler for Pill {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            self.keyboard_added(qh, &seat);
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.seat = Some(seat.clone());
            let cursor = self.compositor.create_surface(qh);
            match self.seats.get_pointer_with_theme::<Self, ()>(qh, &seat, self.shm.wl_shm(), cursor, ThemeSpec::default()) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(e) => eprintln!("smooth-linux: no pointer: {e}"),
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            self.keyboard_removed();
        }
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.pointer().release();
            // No leave event follows a pointer that is unplugged.
            (self.at, self.pressed, self.hold, self.cursor, self.held) = (None, None, None, None, false);
            self.gesture.end();
            self.preview.left();
            if self.haul.carried().is_some() {
                // No release will come either.
                self.preview_dismiss();
            }
            (self.start_pressed, self.system_pill.pressed) = (false, None);
            self.dots.leave();
            self.sides.iter_mut().flatten().for_each(|s| s.over = false);
            self.edges.iter_mut().for_each(pills::sidepill::Edge::left);
            self.system_hover(None);
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl OutputHandler for Pill {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.name_screen();
        self.refit();
        self.desktops_changed();
        self.redraw();
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        // Its layer surfaces are closed too; other screens coming and going are not our concern.
        self.exit |= output == self.output;
        self.haul.output_gone(&output);
    }
}

impl WindowsHandler for Pill {
    fn windows(&mut self) -> &mut Windows {
        &mut self.windows
    }

    fn windows_changed(&mut self) {
        self.sync_apps();
        if env::var_os("SMOOTH_DEBUG").is_some() {
            for window in &self.windows.list {
                let id = &window.app_id;
                if !id.is_empty() && window.shown() && self.reported.insert(id.clone()) {
                    match self.entry_of(window) {
                        Some(i) if i < self.pins => eprintln!("smooth-linux: window {id} -> {}", self.apps[i].names.stem),
                        Some(i) => eprintln!("smooth-linux: window {id} is not pinned, icon {:?}", self.apps[i].icon),
                        None => eprintln!("smooth-linux: window {id} has no entry"),
                    }
                }
            }
        }
        self.sound_attention();
        self.preview_windows_changed();
        self.desktops_changed();
        self.tick();
        self.targets_changed();
    }
}

impl ActivationHandler for Pill {
    type RequestUdata = Start;

    fn new_token(&mut self, token: String, data: &RequestData<Start>) {
        match data.udata.lock().ok().and_then(|mut c| c.take()) {
            Some(Pending::Run(command)) => spawn(command, Some(token)),
            Some(Pending::Tray { key, x, y }) => self.tray_send(services::tray::Command::Activate { key, x, y, token: Some(token) }),
            Some(Pending::Notice { id, key }) => notify::notices::board().send(notice_command(id, key, Some(token))),
            None => {}
        }
    }
}

impl ShmHandler for Pill {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Pill {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Pill);
smithay_client_toolkit::delegate_dispatch2!(Pill);

/// Watch the settings directory, so changes arrive as events.
fn watch(dir: &Path) -> Result<OwnedFd, Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    let watcher = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)?;
    let changes = inotify::WatchFlags::CLOSE_WRITE | inotify::WatchFlags::MOVED_TO | inotify::WatchFlags::DELETE;
    inotify::add_watch(&watcher, dir, changes)?;
    Ok(watcher)
}

/// The shell of one screen, until that screen goes.
fn run(id: u32, link: screens::Link) -> Result<(), Box<dyn Error>> {
    let conn = Connection::connect_to_env().map_err(|e| format!("cannot connect to Wayland: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Pill>(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|_| "the compositor does not support wlr-layer-shell (zwlr_layer_shell_v1)")?;
    let shm = Shm::bind(&globals, &qh)?;
    let effects = BackgroundEffectState::new(&globals, &qh);
    let mut theme = paint::theme::load();
    let catalog = Catalog::new(&theme.icons)?;
    let config_path = config::path().ok_or("HOME is not set")?;
    let pin_file = config_path.with_file_name("pins");
    let stored = launcher::pinfile::read(&pin_file);
    if stored == launcher::pinfile::Stored::Unreadable {
        eprintln!("smooth-linux: cannot read {}; showing Plasma's pins", pin_file.display());
    }
    let plasma = match catalog.plasma() {
        Ok(plasma) => plasma,
        Err(e) if !matches!(stored, launcher::pinfile::Stored::List(_)) => return Err(e),
        Err(_) => Vec::new(),
    };
    let apps = catalog.pins(&launcher::pinfile::shown(&stored, &plasma));
    let pins = apps.len();
    let watcher = config_path.parent().map(watch).transpose().unwrap_or_else(|e| {
        eprintln!("smooth-linux: settings are not reloaded: {e}");
        None
    });
    let (config, _) = config::load(&config_path);
    theme.accent = theme.accent_for(&config);
    let clock = pills::clock::Closed::new(&theme.font)?;
    let system_pill = pills::systempill::SystemPill::new(clock.fonts().map(|(_, bold)| bold));
    let island = pills::island::Island::new(clock.fonts());
    let meters = pills::meters::Meters::new(clock.fonts().map(|(_, bold)| bold), services::weather::fahrenheit(&services::weather::measurement_locale()));

    let outputs = OutputState::new(&globals, &qh);
    // Gone before we got to it: nothing to do.
    let Some(output) = outputs.outputs().find(|o| o.data::<OutputData>().is_some_and(|d| d.with_output_info(|i| i.id == id))) else { return Ok(()) };
    let surface = compositor.create_surface(&qh);
    let effect = effects.get_background_effect(&surface, &qh).ok();
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Top, Some(NAMESPACE), Some(&output));
    // Replaced by the screen's own sizes after the roundtrip below.
    let geo = paint::draw::Geometry::new(1.2, apps.len(), &config).started();
    let (w, h) = geo.surface_size();
    layer.set_anchor(Anchor::BOTTOM);
    // Zero keeps it above other panels without reserving space of its own.
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);

    let mut pill = Pill {
        qh: qh.clone(),
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs,
        pool: SlotPool::new((w * h * 4) as usize, &shm)?,
        compositor,
        shm,
        effects,
        conn: conn.clone(),
        panel: panels::panel::State::new(DataDeviceManagerState::bind(&globals, &qh).ok())?,
        system: services::system::System::start().map_err(|e| eprintln!("smooth-linux: no system controls: {e}")).ok(),
        tray: services::tray::Tray::start().map_err(|e| eprintln!("smooth-linux: no tray icons: {e}")).ok(),
        layer_shell,
        effect,
        layer,
        xdg: XdgShell::bind(&globals, &qh).ok(),
        pointer: None,
        catalog,
        pin_file,
        stored,
        desktops: HashMap::new(),
        apps,
        pins,
        width: geo.width() as f32,
        glass_width: 0,
        drawn_width: 0,
        launches: Launches::default(),
        hold: None,
        press_serial: 0,
        preview: panels::preview::State::new()?,
        haul: panels::haul::State::new(
            globals
                .bind(&qh, 1..=1, panels::haul::Quiet)
                .ok()
                .zip(globals.bind(&qh, 1..=1, panels::haul::Quiet).ok())
                .map(|(subcompositor, viewporter)| panels::haul::Tools { subcompositor, viewporter }),
        ),
        geo,
        output,
        spot_name: None,
        link,
        config_path,
        config,
        theme,
        sprite_sizes: (0, 0),
        glass: None,
        slide: 0.0,
        hidden: false,
        auto_hide: AutoHide::default(),
        drawn_offset: 0,
        regions: None,
        still: Vec::new(),
        windows: Windows::bind(&globals, &qh),
        reported: HashSet::new(),
        activation: ActivationState::bind(&globals, &qh).ok(),
        seat: None,
        menu: None,
        scale: 1,
        configured: false,
        at: None,
        pressed: None,
        held: false,
        gesture: launcher::drag::Gesture::default(),
        clock,
        system_pill,
        meters,
        island,
        meter_pressed: None,
        dots: Default::default(),
        sides: Default::default(),
        edges: Default::default(),
        start_item: Item::REST,
        start_pressed: false,
        organize: None,
        clock_pressed: false,
        frame_pending: false,
        last_frame: None,
        cursor: None,
        exit: false,
        broken: false,
    };
    pill.panel.timer = pill.link.timer();
    // Learn the screens before the first frame.
    queue.roundtrip(&mut pill)?;
    pill.name_screen();
    pill.geo = pill.fitting();
    pill.width = pill.geo.width() as f32;
    pill.load_icons();
    pill.place();
    pill.layer.commit();
    pill.sides_sync();
    eprintln!("smooth-linux: capsule {}x{}, icons {}", pill.geo.width(), pill.geo.height, pill.geo.icon);
    let notices = notify::notices::board().listen()?;
    pill.notices_changed();
    let sensors = services::sensors::board().listen()?;
    services::sensors::board().want(services::sensors::Want::of(&pill.config));
    pill.meters_changed();
    let media = services::media::board().listen()?;
    services::media::board().want(pill.config.on(Key::Island) && pill.config.on(Key::IslandMedia));
    while !pill.exit {
        pill.tick();
        pill.targets_changed();
        pill.sides_animate();
        pill.organize_refresh();
        pill.report_spot();
        pill.report_pills();
        let timeout = pill.deadline().map(|at| at.saturating_duration_since(Instant::now()));
        let wake = pill.preview.wake.try_clone()?;
        let mut extra = vec![wake.as_fd()];
        extra.extend(watcher.as_ref().map(|w| w.as_fd()));
        let ticker = pill.clock.ticker.fd().try_clone_to_owned()?;
        extra.push(ticker.as_fd());
        let link = pill.link.fd().try_clone_to_owned()?;
        extra.push(link.as_fd());
        extra.push(notices.as_fd());
        extra.push(sensors.as_fd());
        extra.push(media.as_fd());
        let panel: Vec<_> = pill.panel.fds().map(|fd| fd.try_clone_to_owned()).collect::<Result<_, _>>()?;
        extra.extend(panel.iter().map(|fd| fd.as_fd()));
        let services = [pill.system.as_ref().map(|s| s.fd()), pill.tray.as_ref().map(|t| t.fd())];
        let services: Vec<_> = services.into_iter().flatten().map(|fd| fd.try_clone_to_owned()).collect::<Result<_, _>>()?;
        extra.extend(services.iter().map(|fd| fd.as_fd()));
        let readable = sys::dispatch(&mut queue, &mut pill, &extra, timeout)?;
        pill.panel_wake(readable);
        if readable {
            pill.screens_heard();
            pill.clock.ticker.drain();
            pill.preview_captured();
            // Any change writes here; only another count or moon redraws.
            notify::notices::drain(&notices);
            pill.notices_changed();
            // The island looks at the song in the next round.
            notify::notices::drain(&media);
            notify::notices::drain(&sensors);
            pill.meters_changed();
            if pill.system.as_mut().is_some_and(|s| s.dispatch()) {
                pill.system_changed();
                pill.quick_changed();
            }
            if pill.tray.as_mut().is_some_and(|t| t.dispatch()) {
                pill.tray_changed();
            }
            if let Some(watcher) = &watcher {
                // Only that something changed matters.
                let mut events = [0_u8; 1024];
                let mut changed = false;
                while rustix::io::read(watcher, &mut events).is_ok_and(|n| n > 0) {
                    changed = true;
                }
                if changed {
                    pill.reload_config();
                    pill.reload_pins();
                    if pill.reorganize_asked() {
                        pill.organize_open();
                    }
                }
            }
        }
    }
    if pill.broken { Err("the bar cannot be drawn".into()) } else { Ok(()) }
}

fn main() -> ExitCode {
    let result = match env::args().nth(1).as_deref() {
        None => {
            // One left behind while the pill was not running is not a request.
            if let Some(path) = config::path() {
                let _ = fs::remove_file(path.with_file_name("reorganize"));
            }
            notify::notifier::start();
            notify::osd::start();
            services::wallpaper::start();
            services::clipboard::start();
            notify::popups::start();
            services::dynamic::start();
            screens::run(run)
        }
        Some("--settings") => settings::run(env::args().nth(2).as_deref()),
        Some("--setup") => setup::in_terminal(env::args().nth(2).as_deref()).map_err(Into::into).and_then(|terminal| if terminal { setup::run() } else { setupwindow::run() }),
        Some("--wallpaper") => services::wallpaper::set(env::args_os().nth(2).map(PathBuf::from)),
        // For the service itself, when it ends.
        Some("--hand-back") => setup::hand_back(),
        Some("--plasma") => setup::plasma_back(),
        Some(other) => Err(format!("unknown argument {other}; the options are --settings, --setup [--terminal], --wallpaper and --plasma").into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("smooth-linux: {e}");
            ExitCode::FAILURE
        }
    }
}
