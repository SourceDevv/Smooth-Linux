//! Sound, Wi-Fi, Bluetooth, screens, night light, battery, power, drives, the phone, the camera,
//! keyboard layouts and the weather, on a worker thread: it owns every connection and child,
//! publishes a `State` and wakes the main loop through a descriptor.
//! Passwords and the names of networks and devices are never logged.

use crate::services::bluetooth::{self, ADAPTER, BLUEZ, Bluetooth, DEVICE};
use crate::services::camera;
use crate::services::drives::{self, Drives, UDISKS};
use crate::services::media::bus_call;
use crate::services::pairing;
use crate::services::phone::{self, KDECONNECT, Phone};
use crate::services::weather::{self, City, Weather};
use dbus::arg::{PropMap, RefArg, Variant, prop_cast};
use dbus::channel::{BusType, Channel};
use dbus::{Message, MessageType, Path};
use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Stdio};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const TIMEOUT: Duration = Duration::from_secs(2);
/// How long a commanded value stands against what is read back.
const HOLD: Duration = Duration::from_millis(500);
/// The least time between two rounds of writes, so that a dragged slider does not flood.
const PACE: Duration = Duration::from_millis(40);
/// How long KWin keeps a preview that nothing ends.
const PREVIEW: Duration = Duration::from_secs(15);
/// How long the warmth rests before it is written to the settings. KWin drops the preview when it
/// reads them again, which by day fades back, so only just before it would end by itself.
const REST: Duration = Duration::from_secs(14);
/// When a warmth preview was last sent, as KWin announces each with a text of its own.
pub static PREVIEWED: Mutex<Option<Instant>> = Mutex::new(None);
/// How long joining a network, or connecting a device, may take.
const JOIN: Duration = Duration::from_secs(45);
const SCAN_EVERY: Duration = Duration::from_secs(15);

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NM_SAVED: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const UPOWER_DEVICE: &str = "org.freedesktop.UPower.Device";
/// Name, path; the interface is the name. The newer one first.
const PROFILES: [(&str, &str); 2] = [
    ("org.freedesktop.UPower.PowerProfiles", "/org/freedesktop/UPower/PowerProfiles"),
    ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles"),
];
const SCREENS: &str = "org.kde.ScreenBrightness";
const SCREENS_PATH: &str = "/org/kde/ScreenBrightness";
const NIGHT: &str = "org.kde.KWin.NightLight";
const NIGHT_PATH: &str = "/org/kde/KWin/NightLight";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const KEYBOARD: &str = "org.kde.keyboard";
const LAYOUTS_PATH: &str = "/Layouts";
const LAYOUTS: &str = "org.kde.KeyboardLayouts";
/// How often the weather is fetched, how old it may be when its page opens, and how long after a
/// failure it is tried again.
const WEATHER_EVERY: Duration = Duration::from_secs(30 * 60);
const WEATHER_STALE: Duration = Duration::from_secs(10 * 60);
const WEATHER_RETRY: Duration = Duration::from_secs(5 * 60);

/// Text that came from a device, a drive, a program or the web: no control characters nor ones
/// that turn the direction of writing, and no longer than `most`.
pub fn clean(text: &str, most: usize) -> String {
    let harmless = |c: &char| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().filter(harmless).take(most).collect::<String>().trim().to_string()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keyboard {
    /// The short name in capitals, and the long one.
    pub layouts: Vec<(String, String)>,
    pub current: usize,
}

/// From what `getLayoutsList` and `getLayout` say; only two layouts or more are worth showing.
fn keyboard(list: Vec<(String, String, String)>, current: u32) -> Option<Keyboard> {
    let layouts: Vec<(String, String)> = list
        .into_iter()
        .map(|(code, short, long)| {
            let short = if short.is_empty() { code } else { short };
            (clean(&short, 3).to_uppercase(), clean(&long, 40))
        })
        .collect();
    let current = (current as usize).min(layouts.len().saturating_sub(1));
    (layouts.len() > 1).then_some(Keyboard { layouts, current })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub sound: Option<Sound>,
    pub wifi: Option<Wifi>,
    /// `None` without an adapter.
    pub bluetooth: Option<Bluetooth>,
    /// The search for new devices, while its page is open.
    pub pairing: pairing::Search,
    pub displays: Vec<Display>,
    pub night: Option<Night>,
    pub battery: Option<Battery>,
    pub power: Option<Power>,
    pub drives: Drives,
    /// `None` while KDE Connect does not run.
    pub phone: Option<Phone>,
    /// The programs using the camera.
    pub camera: Vec<String>,
    /// `None` with one layout.
    pub keyboard: Option<Keyboard>,
    pub weather: Option<Weather>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sound {
    /// Of the default output; 1 is full, and it can be above.
    pub volume: f32,
    pub muted: bool,
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
    pub mic: Option<Mic>,
    pub streams: Vec<Stream>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    /// What `UseOutput` and `UseInput` take.
    pub id: String,
    pub description: String,
    pub headphones: bool,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mic {
    pub volume: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stream {
    pub id: u32,
    pub name: String,
    pub icon: Option<String>,
    pub volume: f32,
    pub muted: bool,
    /// The program that plays it, and its file name, to tell which app's it is.
    pub pid: Option<u32>,
    pub binary: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wifi {
    pub enabled: bool,
    pub hardware_enabled: bool,
    /// There is a Wi-Fi device.
    pub present: bool,
    /// The primary connection is ethernet.
    pub wired: bool,
    pub online: bool,
    pub networks: Vec<Network>,
    /// The `id` of the network being joined.
    pub joining: Option<Vec<u8>>,
    pub failed: Option<(Vec<u8>, Failure)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Network {
    /// The SSID as it is, which commands take.
    pub id: Vec<u8>,
    /// The SSID to show.
    pub ssid: String,
    pub strength: u8,
    pub secured: bool,
    pub known: bool,
    pub connected: bool,
    pub enterprise: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Also a secured new network joined without a password.
    WrongPassword,
    /// Enterprise and WEP networks that are not saved yet.
    NeedsSettings,
    Other,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub id: String,
    pub label: String,
    pub internal: bool,
    pub level: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Night {
    pub available: bool,
    pub enabled: bool,
    pub on: bool,
    /// The night temperature, in kelvin.
    pub temperature: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Battery {
    /// 0 to 100.
    pub percent: f32,
    pub charging: bool,
    pub full: bool,
    /// Until empty, or until full while charging.
    pub minutes: Option<u32>,
    pub health: Option<f32>,
    pub watts: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    PowerSaver,
    Balanced,
    Performance,
}

impl Profile {
    fn name(self) -> &'static str {
        match self {
            Profile::PowerSaver => "power-saver",
            Profile::Balanced => "balanced",
            Profile::Performance => "performance",
        }
    }

    fn from_name(name: &str) -> Option<Profile> {
        [Profile::PowerSaver, Profile::Balanced, Profile::Performance].into_iter().find(|p| p.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Power {
    pub profiles: Vec<Profile>,
    pub active: Profile,
    /// Why performance is held back, if it is.
    pub degraded: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    Lock,
    Logout,
    Restart,
    Shutdown,
    Sleep,
}

/// A password: it cannot be printed, and is wiped when dropped.
pub struct Secret(String);

impl Secret {
    pub fn new(password: String) -> Secret {
        Secret(password)
    }

    pub fn text(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: zeros are valid UTF-8.
        unsafe { self.0.as_bytes_mut() }.fill(0);
        std::hint::black_box(&self.0);
    }
}

#[derive(Debug)]
pub enum Command {
    SetVolume(f32),
    Mute(bool),
    SetMicVolume(f32),
    MuteMic(bool),
    UseOutput(String),
    UseInput(String),
    StreamVolume(u32, f32),
    StreamMute(u32, bool),
    Wifi(bool),
    Scan,
    Connect { ssid: Vec<u8>, password: Option<Secret> },
    Disconnect,
    Forget(Vec<u8>),
    Bluetooth(bool),
    BluetoothConnect(String),
    BluetoothDisconnect(String),
    Pair(String),
    /// Yes to the question of the pairing, with the code if one was asked for.
    PairAnswer(Option<Secret>),
    PairCancel,
    Brightness(String, f32),
    Night(bool),
    Warmth(u32),
    Profile(Profile),
    Session(Session),
    /// Mount a filesystem if needed and show it, by its block device.
    DriveOpen(String),
    /// Unmount all of a drive and make it safe to unplug.
    DriveEject(String),
    Phone(phone::Action, String),
    Layout(u32),
    SearchCity(String),
    City(City),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Sound,
    Wifi,
    Screen,
    Battery,
    Pairing,
    Drives,
    Weather,
}

enum Order {
    Do(Command),
    Watch(Option<Page>),
    /// From the pairing thread.
    Pairing(pairing::Search),
    /// A drive was opened or ejected: its block device or drive, its name, and why not.
    Drive { eject: bool, id: String, name: String, failed: Option<&'static str> },
    Forecast(City, Option<weather::Forecast>),
    Cities(u64, Option<Vec<City>>),
    Quit,
}

pub struct System {
    orders: Sender<Order>,
    wake: Arc<OwnedFd>,
    ready: Arc<OwnedFd>,
    latest: Arc<Mutex<Option<State>>>,
    state: State,
}

impl System {
    pub fn start() -> std::io::Result<System> {
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        let wake = Arc::new(eventfd(0, flags)?);
        let ready = Arc::new(eventfd(0, flags)?);
        let latest = Arc::new(Mutex::new(None));
        let (orders, receiver) = channel();
        let mut worker = Worker::new(receiver, wake.clone(), ready.clone(), latest.clone());
        worker.tell = Some(orders.clone());
        std::thread::Builder::new().name("system".into()).spawn(move || worker.run())?;
        Ok(System { orders, wake, ready, latest, state: State::default() })
    }

    /// Readable when a new state is there.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.ready.as_fd()
    }

    /// Take the newest state; true when it differs.
    pub fn dispatch(&mut self) -> bool {
        let _ = rustix::io::read(&*self.ready, &mut [0_u8; 8]);
        match self.latest.lock().ok().and_then(|mut latest| latest.take()) {
            Some(state) if state != self.state => {
                self.state = state;
                true
            }
            _ => false,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn send(&self, command: Command) {
        self.order(Order::Do(command));
    }

    /// What says which page is open.
    pub fn watcher(&self) -> Watcher {
        Watcher { orders: self.orders.clone(), wake: self.wake.clone() }
    }

    fn order(&self, order: Order) {
        if self.orders.send(order).is_ok() {
            let _ = rustix::io::write(&*self.wake, &1_u64.to_ne_bytes());
        }
    }
}

/// Says which page is open, as Wi-Fi is scanned, and new Bluetooth devices searched for, only
/// while their page is. Gone, none is.
pub struct Watcher {
    orders: Sender<Order>,
    wake: Arc<OwnedFd>,
}

impl Watcher {
    pub fn page(&self, page: Option<Page>) {
        if self.orders.send(Order::Watch(page)).is_ok() {
            let _ = rustix::io::write(&*self.wake, &1_u64.to_ne_bytes());
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.page(None);
    }
}

impl Drop for System {
    fn drop(&mut self) {
        self.order(Order::Quit);
    }
}

/// A connection that may not be there.
struct Bus {
    kind: BusType,
    channel: Option<Channel>,
    rules: Vec<String>,
}

impl Bus {
    fn new(kind: BusType, senders: &[&str]) -> Bus {
        let rules = senders.iter().flat_map(|name| {
            [
                format!("type='signal',sender='{name}'"),
                format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{name}'"),
            ]
        });
        Bus { kind, channel: None, rules: rules.collect() }
    }

    fn connect(&mut self) -> bool {
        let open = || -> Result<Channel, dbus::Error> {
            let mut channel = Channel::get_private(self.kind)?;
            channel.register()?;
            channel.set_watch_enabled(true);
            for rule in &self.rules {
                if let Some(call) = bus_call("AddMatch") {
                    channel.send_with_reply_and_block(call.append1(rule), TIMEOUT)?;
                }
            }
            Ok(channel)
        };
        self.channel = open().ok();
        self.channel.is_some()
    }

    fn fd(&self) -> Option<BorrowedFd<'_>> {
        let fd: RawFd = self.channel.as_ref()?.watch().fd;
        // SAFETY: the connection owns this descriptor and outlives the borrow of `self`.
        Some(unsafe { BorrowedFd::borrow_raw(fd) })
    }

    /// What has arrived; a closed connection is dropped.
    fn messages(&mut self) -> Vec<Message> {
        let Some(channel) = &self.channel else { return Vec::new() };
        let alive = channel.read_write(Some(Duration::ZERO)).is_ok() && channel.is_connected();
        let messages = std::iter::from_fn(|| channel.pop_message()).collect();
        if !alive {
            self.channel = None;
        }
        messages
    }

    fn call(&self, message: Result<Message, String>) -> Option<Message> {
        self.channel.as_ref()?.send_with_reply_and_block(message.ok()?, TIMEOUT).ok()
    }

    /// Without waiting for the answer; its serial.
    fn send(&self, message: Result<Message, String>) -> Option<u32> {
        let channel = self.channel.as_ref()?;
        let serial = channel.send(message.ok()?).ok()?;
        channel.flush();
        Some(serial)
    }

    fn get_all(&self, name: &str, path: &str, interface: &str) -> Option<PropMap> {
        self.call(Message::new_method_call(name, path, PROPERTIES, "GetAll").map(|m| m.append1(interface)))?.get1()
    }

    fn set(&self, name: &str, path: &str, interface: &str, property: &str, value: impl RefArg + 'static) -> Option<u32> {
        let value: Box<dyn RefArg> = Box::new(value);
        self.send(Message::new_method_call(name, path, PROPERTIES, "Set").map(|m| m.append3(interface, property, Variant(value))))
    }
}

/// `pactl subscribe`, which ends with the worker.
struct Events {
    child: Child,
    out: ChildStdout,
    rest: Vec<u8>,
    since: Instant,
}

impl Events {
    fn spawn() -> Option<Events> {
        let mut command = std::process::Command::new("pactl");
        command.arg("subscribe").env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // SAFETY: prctl is safe to call between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = command.spawn().ok()?;
        let out = child.stdout.take()?;
        Some(Events { child, out, rest: Vec::new(), since: Instant::now() })
    }

    /// Read what is there: whether any of it concerns the sound, or `None` when the child is gone.
    fn read(&mut self) -> Option<bool> {
        let mut buffer = [0; 4096];
        let n = self.out.read(&mut buffer).ok().filter(|&n| n > 0)?;
        self.rest.extend_from_slice(&buffer[..n]);
        let Some(end) = self.rest.iter().rposition(|&b| b == b'\n') else { return Some(false) };
        let lines: Vec<u8> = self.rest.drain(..=end).collect();
        Some(String::from_utf8_lossy(&lines).lines().any(concerns_sound))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pactl(args: &[&str]) -> Option<String> {
    run("pactl", args)
}

/// Run a program, giving it the usual time; what it printed, if it succeeded.
fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command.args(args).env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let end = Instant::now() + TIMEOUT;
    let mut text = Vec::new();
    let mut buffer = [0; 8192];
    let done = loop {
        let left = Timespec::try_from(end.saturating_duration_since(Instant::now())).ok();
        match poll(&mut [PollFd::new(&out, PollFlags::IN)], left.as_ref()) {
            Ok(0) => break false,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break false,
            Ok(_) => {}
        }
        match out.read(&mut buffer) {
            Ok(0) => break true,
            Ok(n) => text.extend_from_slice(&buffer[..n]),
            Err(_) => break false,
        }
    };
    if !done {
        let _ = child.kill();
    }
    let success = child.wait().is_ok_and(|status| status.success());
    (done && success).then(|| String::from_utf8_lossy(&text).into_owned())
}

/// A line of `pactl subscribe`. Clients come and go with every `pactl` run, so they do not count.
fn concerns_sound(line: &str) -> bool {
    [" on sink #", " on source #", " on sink-input #", " on server", " on card #"].iter().any(|what| line.contains(what))
}

/// One object of a `pactl list`.
struct Entry<'a> {
    index: u32,
    /// Lines indented once, as "key: value".
    fields: HashMap<&'a str, &'a str>,
    /// Lines of the property list, unquoted.
    properties: HashMap<&'a str, String>,
    ports: Vec<&'a str>,
}

fn entries(text: &str) -> Vec<Entry<'_>> {
    let mut all: Vec<Entry> = Vec::new();
    for line in text.lines() {
        if !line.starts_with(['\t', ' ']) {
            if let Some(index) = line.split_once('#').and_then(|(_, n)| n.trim().parse().ok()) {
                all.push(Entry { index, fields: HashMap::new(), properties: HashMap::new(), ports: Vec::new() });
            }
            continue;
        }
        let Some(entry) = all.last_mut() else { continue };
        if let Some(inner) = line.strip_prefix("\t\t") {
            if let Some((key, value)) = inner.split_once(" = ") {
                let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
                entry.properties.insert(key, value.replace("\\\"", "\"").replace("\\\\", "\\"));
            } else if inner.contains("(type: ") {
                entry.ports.push(inner);
            }
        } else if let Some((key, value)) = line.trim_start().split_once(": ") {
            entry.fields.insert(key, value);
        }
    }
    all
}

impl Entry<'_> {
    fn field(&self, key: &str) -> &str {
        self.fields.get(key).copied().unwrap_or_default()
    }

    /// The loudest channel; 1 is 100 %.
    fn volume(&self) -> f32 {
        let percents = self.field("Volume").split('/').filter_map(|part| part.trim().strip_suffix('%')?.parse::<f32>().ok());
        percents.fold(0.0, f32::max) / 100.0
    }

    fn muted(&self) -> bool {
        self.field("Mute") == "yes"
    }
}

/// The sinks or sources to offer: no monitors, and none with nothing plugged in unless in use.
fn devices(list: &[Entry], default: &str) -> Vec<Device> {
    let devices = list.iter().filter_map(|entry| {
        let id = entry.field("Name");
        let monitor = entry.fields.get("Monitor of Sink").is_some_and(|of| *of != "n/a");
        let active = id == default;
        let unplugged = !entry.ports.is_empty() && entry.ports.iter().all(|p| p.ends_with(", not available)"));
        if id.is_empty() || monitor || (unplugged && !active) {
            return None;
        }
        let port = entry.fields.get("Active Port").and_then(|active| {
            entry.ports.iter().find(|p| p.split_once(": ").is_some_and(|(name, _)| name.trim() == *active))
        });
        let form = entry.properties.get("device.form_factor").map(String::as_str);
        let headphones = matches!(form, Some("headphone" | "headset"))
            || port.is_some_and(|p| p.contains("(type: Headphones,") || p.contains("(type: Headset,"));
        let description = entry.fields.get("Description").copied().unwrap_or(id);
        Some(Device { id: id.to_string(), description: description.to_string(), headphones, active })
    });
    devices.collect()
}

fn parse_sound(info: &str, sinks: &str, sources: &str, inputs: &str) -> Sound {
    let default = |key: &str| info.lines().find_map(|line| line.strip_prefix(key)).unwrap_or_default().trim();
    let (sink, source) = (default("Default Sink:"), default("Default Source:"));
    let (sinks, sources) = (entries(sinks), entries(sources));
    let mut sound = Sound { outputs: devices(&sinks, sink), inputs: devices(&sources, source), ..Sound::default() };
    if let Some(entry) = sinks.iter().find(|e| e.field("Name") == sink) {
        (sound.volume, sound.muted) = (entry.volume(), entry.muted());
    }
    // Without a microphone the default source is a monitor.
    if sound.inputs.iter().any(|d| d.active) {
        sound.mic = sources.iter().find(|e| e.field("Name") == source).map(|e| Mic { volume: e.volume(), muted: e.muted() });
    }
    sound.streams = entries(inputs)
        .iter()
        .map(|entry| {
            let property = |key: &str| entry.properties.get(key).filter(|v| !v.is_empty()).cloned();
            Stream {
                id: entry.index,
                name: property("application.name").or_else(|| property("node.name")).unwrap_or_else(|| "Unknown".into()),
                icon: property("application.icon_name"),
                volume: entry.volume(),
                muted: entry.muted(),
                pid: property("application.process.id").and_then(|p| p.parse().ok()),
                binary: property("application.process.binary"),
            }
        })
        .collect();
    sound
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Security {
    Open,
    /// Encrypted, without a password.
    Owe,
    Wep,
    Psk,
    Sae,
    Enterprise,
}

/// From the flags of an access point.
fn security(flags: u32, wpa: u32, rsn: u32) -> Security {
    let keys = wpa | rsn;
    if keys & 0x100 != 0 {
        Security::Psk
    } else if keys & 0x400 != 0 {
        Security::Sae
    } else if keys & (0x200 | 0x2000) != 0 {
        Security::Enterprise
    } else if keys & (0x800 | 0x1000) != 0 {
        Security::Owe
    } else if flags & 1 != 0 {
        Security::Wep
    } else {
        Security::Open
    }
}

/// An access point as read: its path, SSID, strength and security.
struct Point {
    path: Path<'static>,
    ssid: Vec<u8>,
    strength: u8,
    security: Security,
    active: bool,
}

/// One network for each SSID, the strongest point standing for it; hidden ones are left out.
/// Sorted by connected, known and strength.
fn networks(points: &[Point], known: &[&[u8]]) -> Vec<Network> {
    let mut order: Vec<&Point> = points.iter().filter(|p| p.ssid.iter().any(|&b| b != 0)).collect();
    order.sort_by_key(|p| std::cmp::Reverse(p.strength));
    let mut all: Vec<Network> = Vec::new();
    for point in order {
        if let Some(network) = all.iter_mut().find(|n| n.id == point.ssid) {
            network.connected |= point.active;
            continue;
        }
        all.push(Network {
            id: point.ssid.clone(),
            ssid: String::from_utf8_lossy(&point.ssid).into_owned(),
            strength: point.strength,
            secured: !matches!(point.security, Security::Open | Security::Owe),
            known: known.contains(&point.ssid.as_slice()),
            connected: point.active,
            enterprise: point.security == Security::Enterprise,
        });
    }
    all.sort_by(|a, b| (!a.connected, !a.known, u8::MAX - a.strength, &a.id).cmp(&(!b.connected, !b.known, u8::MAX - b.strength, &b.id)));
    all
}

/// The value of `key` in `[group]` of a KDE settings file.
fn setting<'a>(text: &'a str, group: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in text.lines() {
        match line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            Some(name) => inside = name == group,
            None if inside => match line.split_once('=') {
                Some((name, value)) if name.trim() == key => return Some(value.trim()),
                _ => {}
            },
            None => {}
        }
    }
    None
}

/// Take a warmth that was not sent yet out of the pending commands.
fn unsent_warmth(pending: &mut Vec<Command>) -> Option<u32> {
    let i = pending.iter().position(|c| matches!(c, Command::Warmth(_)))?;
    match pending.remove(i) {
        Command::Warmth(temperature) => Some(temperature),
        _ => None,
    }
}

fn night_temperature() -> u32 {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let config = config.or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    let text = config.and_then(|dir| std::fs::read_to_string(dir.join("kwinrc")).ok()).unwrap_or_default();
    setting(&text, "NightColor", "NightTemperature").and_then(|v| v.parse().ok()).unwrap_or(4500)
}

fn flag(map: &PropMap, key: &str) -> bool {
    prop_cast::<bool>(map, key).copied().unwrap_or(false)
}

fn number<T: Copy + Default + 'static>(map: &PropMap, key: &str) -> T {
    prop_cast::<T>(map, key).copied().unwrap_or_default()
}

fn text<'a>(map: &'a PropMap, key: &str) -> &'a str {
    prop_cast::<String>(map, key).map_or("", String::as_str)
}

fn object(map: &PropMap, key: &str) -> Option<Path<'static>> {
    prop_cast::<Path<'static>>(map, key).filter(|p| &***p != "/").cloned()
}

/// The command in bounds.
fn bounded(command: Command) -> Command {
    let unit = |v: f32, low: f32| if v.is_finite() { v.clamp(low, 1.0) } else { low };
    match command {
        Command::SetVolume(v) => Command::SetVolume(unit(v, 0.0)),
        Command::SetMicVolume(v) => Command::SetMicVolume(unit(v, 0.0)),
        // One that is above full stays so while it is turned down.
        Command::StreamVolume(id, v) => Command::StreamVolume(id, if v.is_finite() { v.clamp(0.0, 4.0) } else { 0.0 }),
        Command::Brightness(id, v) => Command::Brightness(id, unit(v, 0.01)),
        Command::Warmth(t) => Command::Warmth(t.clamp(2000, 6000)),
        other => other,
    }
}

/// What a command sets: a newer one for the same takes its place.
fn target(command: &Command) -> (std::mem::Discriminant<Command>, String) {
    let id = match command {
        Command::StreamVolume(id, _) | Command::StreamMute(id, _) => id.to_string(),
        Command::Brightness(id, _) => id.clone(),
        _ => String::new(),
    };
    (std::mem::discriminant(command), id)
}

/// Show in the state what a command asks for.
fn apply(command: &Command, state: &mut State) {
    if let Some(sound) = &mut state.sound {
        match command {
            Command::SetVolume(v) => sound.volume = *v,
            Command::Mute(m) => sound.muted = *m,
            Command::SetMicVolume(v) => sound.mic.iter_mut().for_each(|mic| mic.volume = *v),
            Command::MuteMic(m) => sound.mic.iter_mut().for_each(|mic| mic.muted = *m),
            Command::UseOutput(id) => sound.outputs.iter_mut().for_each(|d| d.active = d.id == *id),
            Command::UseInput(id) => sound.inputs.iter_mut().for_each(|d| d.active = d.id == *id),
            Command::StreamVolume(id, v) => sound.streams.iter_mut().filter(|s| s.id == *id).for_each(|s| s.volume = *v),
            Command::StreamMute(id, m) => sound.streams.iter_mut().filter(|s| s.id == *id).for_each(|s| s.muted = *m),
            _ => {}
        }
    }
    match command {
        Command::Wifi(on) => state.wifi.iter_mut().for_each(|w| w.enabled = *on),
        Command::Bluetooth(on) => state.bluetooth.iter_mut().for_each(|b| b.on = *on),
        Command::Brightness(id, v) => state.displays.iter_mut().filter(|d| d.id == *id).for_each(|d| d.level = *v),
        Command::Night(on) => state.night.iter_mut().for_each(|n| n.on = *on),
        Command::Warmth(t) => state.night.iter_mut().for_each(|n| n.temperature = *t),
        Command::Profile(p) => state.power.iter_mut().for_each(|power| power.active = *p),
        _ => {}
    }
}

/// A part of the state, to be read again.
#[derive(Clone, Copy, Debug)]
enum Part {
    Sound,
    Wifi,
    Bluetooth,
    Screens,
    Night,
    Battery,
    Power,
    Drives,
    Phone,
    Keyboard,
}

const PARTS: [Part; 10] = [Part::Sound, Part::Wifi, Part::Bluetooth, Part::Screens, Part::Night, Part::Battery, Part::Power, Part::Drives, Part::Phone, Part::Keyboard];

fn part(command: &Command) -> Part {
    match command {
        Command::Wifi(_) => Part::Wifi,
        Command::Bluetooth(_) => Part::Bluetooth,
        Command::Brightness(..) => Part::Screens,
        Command::Night(_) | Command::Warmth(_) => Part::Night,
        Command::Profile(_) => Part::Power,
        _ => Part::Sound,
    }
}

/// Joining a network.
struct Attempt {
    ssid: Vec<u8>,
    device: Path<'static>,
    /// Of the call that started it, until answered.
    serial: Option<u32>,
    /// The profile is ours to delete if joining fails.
    new: bool,
    profile: Option<Path<'static>>,
    with_password: bool,
    deadline: Instant,
}

/// Connecting a device.
struct Link {
    id: String,
    /// Of the call, which is answered when it is done.
    serial: u32,
    deadline: Instant,
}

struct Worker {
    orders: Receiver<Order>,
    /// To ourselves, for the pairing thread.
    tell: Option<Sender<Order>>,
    pairing: Option<pairing::Session>,
    wake: Arc<OwnedFd>,
    ready: Arc<OwnedFd>,
    latest: Arc<Mutex<Option<State>>>,
    state: State,
    published: State,
    system: Bus,
    session: Bus,
    reconnect: Option<Instant>,
    due: [Option<Instant>; 10],
    /// The page that is open.
    page: Option<Page>,
    /// Block devices being opened, and drives being ejected.
    opening: HashSet<String>,
    ejecting: HashSet<String>,
    camera: Option<camera::Watch>,
    /// When to see who holds the camera.
    looking: Option<Instant>,
    weather_due: Option<Instant>,
    fetching: bool,
    fetched: Option<SystemTime>,
    /// The number of the last search, so that answers to older ones are dropped.
    searches: u64,
    /// Writes waiting, in the order last asked.
    pending: Vec<Command>,
    written: Instant,
    held: Vec<(Command, Instant)>,
    events: Option<Events>,
    restart: Option<Instant>,
    backoff: Duration,
    /// The Wi-Fi device, its points by SSID, and the saved profiles with theirs.
    device: Option<Path<'static>>,
    points: Vec<Point>,
    saved: HashMap<Path<'static>, Option<Vec<u8>>>,
    attempt: Option<Attempt>,
    failed: Option<(Vec<u8>, Failure)>,
    /// Calls whose attempt was given up before the new profile's path was known.
    orphans: Vec<u32>,
    scan: Option<Instant>,
    /// The Bluetooth adapter in use.
    adapter: Option<Path<'static>>,
    linking: Vec<Link>,
    /// Devices that could not be connected.
    unlinked: HashSet<String>,
    /// Of the call to turn the adapter on, and whether it is the second one.
    powering: Option<(u32, bool)>,
    /// When to try again, the radio's block lifted.
    repower: Option<Instant>,
    /// The adapter would not turn on.
    dark: bool,
    /// The profiles service that answered.
    profiles: (&'static str, &'static str),
    /// Of our inhibition of the night light.
    cookie: Option<u32>,
    warmth: Option<(u32, Instant)>,
    /// Until when KWin holds a preview of ours.
    previewing: Option<Instant>,
}

impl Worker {
    fn new(orders: Receiver<Order>, wake: Arc<OwnedFd>, ready: Arc<OwnedFd>, latest: Arc<Mutex<Option<State>>>) -> Worker {
        let now = Instant::now();
        Worker {
            orders,
            tell: None,
            pairing: None,
            wake,
            ready,
            latest,
            state: State::default(),
            published: State::default(),
            system: Bus::new(BusType::System, &[NM, UPOWER, BLUEZ, PROFILES[0].0, PROFILES[1].0, UDISKS]),
            session: Bus::new(BusType::Session, &[SCREENS, NIGHT, KDECONNECT, KEYBOARD]),
            reconnect: Some(now),
            due: [Some(now); 10],
            page: None,
            opening: HashSet::new(),
            ejecting: HashSet::new(),
            camera: None,
            looking: None,
            weather_due: None,
            fetching: false,
            fetched: None,
            searches: 0,
            pending: Vec::new(),
            written: now,
            held: Vec::new(),
            events: None,
            restart: Some(now),
            backoff: Duration::from_secs(1),
            device: None,
            points: Vec::new(),
            saved: HashMap::new(),
            attempt: None,
            failed: None,
            orphans: Vec::new(),
            scan: None,
            adapter: None,
            linking: Vec::new(),
            unlinked: HashSet::new(),
            powering: None,
            repower: None,
            dark: false,
            profiles: PROFILES[0],
            cookie: None,
            warmth: None,
            previewing: None,
        }
    }

    fn run(mut self) {
        self.camera = camera::Watch::new();
        self.looking = self.camera.as_ref().map(|_| Instant::now());
        let city = weather::path().and_then(|p| weather::read_city(&p));
        self.weather_due = city.as_ref().map(|_| Instant::now());
        self.state.weather = Some(Weather { city, ..Default::default() });
        loop {
            if !self.take_orders() {
                self.leave_warmth();
                return;
            }
            self.timers();
            // Blocking calls may have queued messages, which do not wake the poll.
            self.messages();
            self.publish();
            self.wait();
        }
    }

    fn take_orders(&mut self) -> bool {
        let _ = rustix::io::read(&*self.wake, &mut [0_u8; 8]);
        loop {
            match self.orders.try_recv() {
                Ok(Order::Do(command)) => self.command(bounded(command)),
                Ok(Order::Pairing(search)) => {
                    if self.pairing.is_some() {
                        self.state.pairing = search;
                    }
                }
                Ok(Order::Drive { eject, id, name, failed }) => self.drive_done(eject, id, &name, failed),
                Ok(Order::Forecast(city, forecast)) => self.forecast(city, forecast),
                Ok(Order::Cities(search, found)) => {
                    if let Some(weather) = self.state.weather.as_mut().filter(|_| search == self.searches) {
                        weather.search = found.map_or(weather::Search::Failed, weather::Search::Found);
                    }
                }
                Ok(Order::Watch(page)) => {
                    self.watch_page(page);
                    let pair = page == Some(Page::Pairing);
                    if pair != self.pairing.is_some() {
                        self.state.pairing = Default::default();
                        self.pairing = self.tell.clone().filter(|_| pair).and_then(|tell| {
                            let wake = self.wake.clone();
                            pairing::Session::start(move |search| {
                                if tell.send(Order::Pairing(search)).is_ok() {
                                    let _ = rustix::io::write(&*wake, &1_u64.to_ne_bytes());
                                }
                            })
                        });
                    }
                    if page != Some(Page::Screen) {
                        self.leave_warmth();
                    }
                    self.scan = (page == Some(Page::Wifi)).then(Instant::now);
                    if self.scan.is_some() {
                        self.mark(Part::Wifi, Duration::ZERO);
                    }
                }
                Ok(Order::Quit) | Err(TryRecvError::Disconnected) => return false,
                Err(TryRecvError::Empty) => return true,
            }
        }
    }

    /// What the pages of drives and weather need when they open and close.
    fn watch_page(&mut self, page: Option<Page>) {
        let old = std::mem::replace(&mut self.page, page);
        if old == Some(Page::Drives) && page != old {
            self.state.drives.notice = None;
        }
        if old == Some(Page::Weather) && page != old {
            self.searches += 1;
            self.state.weather.iter_mut().for_each(|w| w.search = weather::Search::Idle);
        }
        let stale = self.fetched.is_none_or(|at| at.elapsed().is_ok_and(|age| age > WEATHER_STALE));
        if page == Some(Page::Weather) && stale && self.state.weather.as_ref().is_some_and(|w| w.city.is_some()) {
            self.weather_due = Some(Instant::now());
        }
    }

    /// Run something slow on a thread of its own, which hands back what came of it.
    fn job(&self, work: impl FnOnce(&dyn Fn(Order)) + Send + 'static) -> bool {
        let Some(tell) = self.tell.clone() else { return false };
        let wake = self.wake.clone();
        let done = move |order| {
            if tell.send(order).is_ok() {
                let _ = rustix::io::write(&*wake, &1_u64.to_ne_bytes());
            }
        };
        std::thread::Builder::new().name("job".into()).spawn(move || work(&done)).is_ok()
    }

    fn drive(&mut self, eject: bool, id: String) {
        let found = self.state.drives.list.iter().find(|d| if eject { d.drive == id } else { d.id == id });
        let Some(found) = found.cloned() else { return };
        // A second click does nothing meanwhile.
        let busy = self.ejecting.contains(&found.drive)
            || if eject { self.state.drives.list.iter().any(|d| d.drive == id && self.opening.contains(&d.id)) } else { self.opening.contains(&id) };
        if busy {
            return;
        }
        self.state.drives.notice = None;
        let (name, target) = (found.name, id.clone());
        let started = self.job(move |done| {
            if eject {
                let failed = drives::eject(&target).err();
                done(Order::Drive { eject, id: target, name, failed });
            } else {
                let mounted = drives::mount(&target);
                done(Order::Drive { eject, id: target, name, failed: mounted.as_ref().err().copied() });
                if let Ok(at) = mounted {
                    drives::show(at);
                }
            }
        });
        if started {
            if eject { &mut self.ejecting } else { &mut self.opening }.insert(id);
        }
    }

    fn drive_done(&mut self, eject: bool, id: String, name: &str, failed: Option<&'static str>) {
        if eject { &mut self.ejecting } else { &mut self.opening }.remove(&id);
        self.state.drives.notice = match failed {
            Some(why) => Some((format!("Could not {} {name}: {why}", if eject { "eject" } else { "open" }), false)),
            None => eject.then(|| (format!("{name} can be unplugged"), true)),
        };
        self.mark(Part::Drives, Duration::ZERO);
    }

    fn search(&mut self, query: &str) {
        let query = clean(query, 64);
        let Some(weather) = &mut self.state.weather else { return };
        if query.is_empty() {
            return;
        }
        weather.search = weather::Search::Searching;
        self.searches += 1;
        let number = self.searches;
        if !self.job(move |done| done(Order::Cities(number, weather::search(&query)))) {
            self.state.weather.iter_mut().for_each(|w| w.search = weather::Search::Failed);
        }
    }

    fn choose(&mut self, city: City) {
        if weather::path().is_none_or(|p| weather::write_city(&p, &city).is_err()) {
            eprintln!("smooth-linux: the city could not be kept");
        }
        self.searches += 1;
        self.state.weather = Some(Weather { city: Some(city), ..Default::default() });
        self.fetched = None;
        self.weather_due = Some(Instant::now());
    }

    fn fetch(&mut self) {
        let Some(city) = self.state.weather.as_ref().and_then(|w| w.city.clone()) else { return };
        // One at a time: what comes back says when the next one is.
        if !self.fetching {
            self.fetching = self.job(move |done| {
                let forecast = weather::fetch(&city);
                done(Order::Forecast(city, forecast));
            });
        }
    }

    fn forecast(&mut self, city: City, forecast: Option<weather::Forecast>) {
        self.fetching = false;
        let Some(weather) = &mut self.state.weather else { return };
        // Another city was chosen meanwhile.
        if weather.city.as_ref() != Some(&city) {
            self.weather_due = Some(Instant::now());
            return;
        }
        let wait = if forecast.is_some() { WEATHER_EVERY } else { WEATHER_RETRY };
        self.weather_due = Some(Instant::now() + wait);
        // A failure keeps the last values.
        if let Some(forecast) = forecast {
            weather.forecast = Some(forecast);
            self.fetched = Some(SystemTime::now());
        }
    }

    fn mark(&mut self, part: Part, after: Duration) {
        let at = Instant::now() + after;
        let due = &mut self.due[part as usize];
        *due = Some(due.map_or(at, |due| due.min(at)));
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Scan => self.scan_now(),
            Command::Connect { ssid, password } => self.connect(ssid, password),
            Command::Disconnect => self.disconnect(),
            Command::Forget(ssid) => self.forget(&ssid),
            Command::BluetoothConnect(id) => self.link(id),
            Command::BluetoothDisconnect(id) => self.unlink(&id),
            Command::Session(session) => self.end(session),
            Command::Pair(id) => self.pairing.iter().for_each(|p| p.pair(id.clone())),
            Command::PairAnswer(code) => {
                if let Some(pairing) = &self.pairing {
                    pairing.answer(code);
                }
            }
            Command::PairCancel => self.pairing.iter().for_each(pairing::Session::cancel),
            Command::DriveOpen(id) => self.drive(false, id),
            Command::DriveEject(id) => self.drive(true, id),
            Command::Phone(action, id) => {
                self.session.send(phone::call(&id, action));
                self.mark(Part::Phone, Duration::from_millis(300));
            }
            Command::Layout(index) => {
                let call = Message::new_method_call(KEYBOARD, LAYOUTS_PATH, LAYOUTS, "setLayout");
                self.session.send(call.map(|m| m.append1(index)));
                self.mark(Part::Keyboard, Duration::from_millis(300));
            }
            Command::SearchCity(query) => self.search(&query),
            Command::City(city) => self.choose(city),
            command => {
                apply(&command, &mut self.state);
                let key = target(&command);
                self.held.retain(|(held, _)| target(held) != key);
                self.pending.retain(|pending| target(pending) != key);
                // The held copy and the pending one are the same; none of these carries a password.
                if let Some(copy) = copy(&command) {
                    self.held.push((copy, Instant::now() + HOLD));
                }
                self.pending.push(command);
            }
        }
    }

    fn write(&mut self, command: Command) {
        let percent = |v: f32| format!("{}%", (v * 100.0).round() as u32);
        let on = |m: bool| if m { "1" } else { "0" };
        let run = |args: &[&str]| drop(pactl(args));
        match command {
            Command::SetVolume(v) => run(&["set-sink-volume", "@DEFAULT_SINK@", &percent(v)]),
            Command::Mute(m) => run(&["set-sink-mute", "@DEFAULT_SINK@", on(m)]),
            Command::SetMicVolume(v) => run(&["set-source-volume", "@DEFAULT_SOURCE@", &percent(v)]),
            Command::MuteMic(m) => run(&["set-source-mute", "@DEFAULT_SOURCE@", on(m)]),
            Command::UseOutput(id) => run(&["set-default-sink", &id]),
            Command::UseInput(id) => run(&["set-default-source", &id]),
            Command::StreamVolume(id, v) => run(&["set-sink-input-volume", &id.to_string(), &percent(v)]),
            Command::StreamMute(id, m) => run(&["set-sink-input-mute", &id.to_string(), on(m)]),
            Command::Wifi(enabled) => {
                self.system.set(NM, NM_PATH, NM, "WirelessEnabled", enabled);
            }
            Command::Bluetooth(on) => self.power(on, false),
            Command::Brightness(id, level) => {
                let path = format!("{SCREENS_PATH}/{id}");
                let interface = "org.kde.ScreenBrightness.Display";
                let Some(map) = self.session.get_all(SCREENS, &path, interface) else { return };
                let max = number::<i32>(&map, "MaxBrightness");
                let least = (max as f32 * 0.01).ceil() as i32;
                let value = ((level * max as f32).round() as i32).max(least).max(1);
                // The flag keeps the on-screen indicator away.
                let call = Message::new_method_call(SCREENS, path, interface, "SetBrightness");
                self.session.send(call.map(|m| m.append2(value, 1_u32)));
            }
            Command::Night(on) => self.night(on),
            Command::Warmth(temperature) => {
                let call = Message::new_method_call(NIGHT, NIGHT_PATH, NIGHT, "preview");
                // Set first: the indicator's thread may read KWin's text at once.
                *PREVIEWED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                self.session.send(call.map(|m| m.append1(temperature)));
                self.previewing = Some(Instant::now() + PREVIEW);
                self.warmth = Some((temperature, Instant::now() + REST));
            }
            Command::Profile(profile) => {
                let (name, path) = self.profiles;
                self.system.set(name, path, name, "ActiveProfile", profile.name().to_string());
            }
            _ => {}
        }
    }

    fn night(&mut self, on: bool) {
        let Some(night) = self.state.night else { return };
        let call = |method: &str| Message::new_method_call(NIGHT, NIGHT_PATH, NIGHT, method);
        if on {
            if let Some(cookie) = self.cookie.take() {
                self.session.send(call("uninhibit").map(|m| m.append1(cookie)));
            }
            if !night.enabled {
                self.configure("Active", "bool", "true");
            }
        } else if night.enabled && self.cookie.is_none() {
            self.cookie = self.session.call(call("inhibit")).and_then(|reply| reply.get1());
        }
    }

    fn write_warmth(&mut self) {
        if let Some((temperature, _)) = self.warmth.take() {
            self.configure("NightTemperature", "int", &temperature.to_string());
        }
    }

    /// The slider is gone: write what it last said and end our preview of it.
    fn leave_warmth(&mut self) {
        if let Some(temperature) = unsent_warmth(&mut self.pending) {
            self.warmth = Some((temperature, Instant::now()));
        }
        self.write_warmth();
        if self.previewing.take().is_some_and(|until| Instant::now() < until) {
            self.session.send(Message::new_method_call(NIGHT, NIGHT_PATH, NIGHT, "stopPreview"));
        }
    }

    /// Write a night light setting. `--notify` has KWin's night light read it; `reconfigure` would
    /// reload all of KWin, which blinks some screens.
    fn configure(&self, key: &str, kind: &str, value: &str) {
        let args = ["--notify", "--file", "kwinrc", "--group", "NightColor", "--key", key, "--type", kind, value];
        if run("kwriteconfig6", &args).is_none() {
            eprintln!("smooth-linux: the night light setting could not be written");
        }
    }

    fn end(&mut self, session: Session) {
        let (bus, name, path, interface, method) = match session {
            Session::Lock => (&self.session, "org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver", "Lock"),
            Session::Logout => (&self.session, "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logout"),
            Session::Restart => (&self.session, "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logoutAndReboot"),
            Session::Shutdown => (&self.session, "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logoutAndShutdown"),
            Session::Sleep => (&self.system, "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager", "Suspend"),
        };
        let mut call = Message::new_method_call(name, path, interface, method);
        if session == Session::Sleep {
            // Not interactive: no password prompt.
            call = call.map(|m| m.append1(false));
        }
        bus.send(call);
    }

    fn scan_now(&mut self) {
        let Some(device) = &self.device else { return };
        let call = Message::new_method_call(NM, device, NM_WIRELESS, "RequestScan");
        self.system.send(call.map(|m| m.append1(PropMap::new())));
    }

    fn connect(&mut self, ssid: Vec<u8>, password: Option<Secret>) {
        self.give_up();
        self.failed = None;
        self.mark(Part::Wifi, Duration::ZERO);
        let Some(device) = self.device.clone() else { return };
        let point = self.points.iter().filter(|p| p.ssid == ssid).max_by_key(|p| p.strength);
        let Some((point, security)) = point.map(|p| (p.path.clone(), p.security)) else {
            self.failed = Some((ssid, Failure::Other));
            return;
        };
        let profile = self.saved.iter().find(|(_, saved)| saved.as_deref() == Some(&ssid[..])).map(|(path, _)| path.clone());
        let new = profile.is_none();
        let with_password = new && password.is_some();
        let call = match profile {
            Some(profile) => Message::new_method_call(NM, NM_PATH, NM, "ActivateConnection").map(|m| m.append3(profile, device.clone(), point)),
            None => {
                let keys = match security {
                    Security::Psk => Some("wpa-psk"),
                    Security::Sae => Some("sae"),
                    Security::Owe => Some("owe"),
                    Security::Open => None,
                    Security::Wep | Security::Enterprise => {
                        self.failed = Some((ssid, Failure::NeedsSettings));
                        return;
                    }
                };
                let mut settings: HashMap<&str, PropMap> = HashMap::new();
                if let Some(keys) = keys {
                    let mut wireless = PropMap::new();
                    wireless.insert("key-mgmt".into(), Variant(Box::new(keys.to_string())));
                    if matches!(security, Security::Psk | Security::Sae) {
                        let Some(password) = &password else {
                            self.failed = Some((ssid, Failure::WrongPassword));
                            return;
                        };
                        wireless.insert("psk".into(), Variant(Box::new(password.0.clone())));
                    }
                    settings.insert("802-11-wireless-security", wireless);
                }
                Message::new_method_call(NM, NM_PATH, NM, "AddAndActivateConnection").map(|m| m.append3(settings, device.clone(), point))
            }
        };
        drop(password);
        match self.system.send(call) {
            Some(serial) => {
                let deadline = Instant::now() + JOIN;
                self.attempt = Some(Attempt { ssid, device, serial: Some(serial), new, profile: None, with_password, deadline });
            }
            None => self.failed = Some((ssid, Failure::Other)),
        }
    }

    fn delete(&self, profile: &Path) {
        self.system.send(Message::new_method_call(NM, profile, NM_SAVED, "Delete"));
    }

    /// End the attempt without success: a profile made for it goes.
    fn give_up(&mut self) -> Option<Vec<u8>> {
        let attempt = self.attempt.take()?;
        if attempt.new {
            match (&attempt.profile, attempt.serial) {
                (Some(profile), _) => self.delete(profile),
                (None, Some(serial)) => self.orphans.push(serial),
                (None, None) => {}
            }
        }
        Some(attempt.ssid)
    }

    fn fail(&mut self, failure: Failure) {
        self.failed = self.give_up().map(|ssid| (ssid, failure));
        self.mark(Part::Wifi, Duration::ZERO);
    }

    fn disconnect(&mut self) {
        self.give_up();
        if let Some(device) = &self.device {
            self.system.send(Message::new_method_call(NM, device, NM_DEVICE, "Disconnect"));
        }
        self.mark(Part::Wifi, Duration::ZERO);
    }

    fn forget(&mut self, ssid: &[u8]) {
        if self.attempt.as_ref().is_some_and(|a| a.ssid == ssid) {
            self.give_up();
        }
        for (profile, saved) in &self.saved {
            if saved.as_deref() == Some(ssid) {
                self.delete(profile);
            }
        }
        self.failed = self.failed.take().filter(|(failed, _)| failed != ssid);
        self.mark(Part::Wifi, Duration::ZERO);
    }

    fn power(&mut self, on: bool, again: bool) {
        (self.dark, self.powering, self.repower) = (false, None, None);
        let Some(adapter) = &self.adapter else { return };
        let serial = self.system.set(BLUEZ, adapter, ADAPTER, "Powered", on);
        self.powering = serial.filter(|_| on).map(|serial| (serial, again));
    }

    /// The answer takes a while, so it is not waited for.
    fn link(&mut self, id: String) {
        self.unlinked.remove(&id);
        self.mark(Part::Bluetooth, Duration::ZERO);
        if self.linking.iter().any(|link| link.id == id) {
            return;
        }
        match self.system.send(Message::new_method_call(BLUEZ, id.clone(), DEVICE, "Connect")) {
            Some(serial) => self.linking.push(Link { id, serial, deadline: Instant::now() + JOIN }),
            None => drop(self.unlinked.insert(id)),
        }
    }

    fn unlink(&mut self, id: &str) {
        self.linking.retain(|link| link.id != id);
        self.unlinked.remove(id);
        self.system.send(Message::new_method_call(BLUEZ, id, DEVICE, "Disconnect"));
        self.mark(Part::Bluetooth, Duration::ZERO);
    }

    /// Whether the answer was to a call to BlueZ.
    fn bluetooth_answer(&mut self, serial: u32, failed: bool) -> bool {
        if let Some((_, again)) = self.powering.filter(|p| p.0 == serial) {
            self.powering = None;
            // A blocked radio is the usual reason: lift the block and try once more.
            if failed && !again && bluetooth::unblock() {
                self.repower = Some(Instant::now() + Duration::from_secs(1));
            } else if failed {
                self.dark = true;
                self.held.retain(|held| !matches!(held.0, Command::Bluetooth(_)));
            }
        } else if let Some(at) = self.linking.iter().position(|link| link.serial == serial) {
            let link = self.linking.remove(at);
            if failed {
                self.unlinked.insert(link.id);
            }
        } else {
            return false;
        }
        self.mark(Part::Bluetooth, Duration::ZERO);
        true
    }

    /// The answer to a call that was not waited for.
    fn answer(&mut self, mut message: Message) {
        let Some(serial) = message.get_reply_serial() else { return };
        if self.bluetooth_answer(serial, message.msg_type() == MessageType::Error) {
            return;
        }
        let ours = self.attempt.as_ref().is_some_and(|a| a.serial == Some(serial));
        let orphan = self.orphans.contains(&serial);
        self.orphans.retain(|&o| o != serial);
        if !ours && !orphan {
            return;
        }
        match message.as_result() {
            Ok(reply) => {
                let new = orphan || self.attempt.as_ref().is_some_and(|a| a.new);
                // AddAndActivateConnection answers with the profile first.
                let profile = new.then(|| reply.get1::<Path>()).flatten().map(Path::into_static);
                if orphan {
                    profile.iter().for_each(|p| self.delete(p));
                } else if let Some(attempt) = &mut self.attempt {
                    attempt.serial = None;
                    attempt.profile = profile;
                }
            }
            Err(error) if ours => {
                let password = error.message().is_some_and(|m| m.contains(".psk"));
                if let Some(attempt) = &mut self.attempt {
                    attempt.serial = None;
                }
                self.fail(if password { Failure::WrongPassword } else { Failure::Other });
            }
            Err(_) => {}
        }
    }

    /// A state change of the device being used to join.
    fn device_state(&mut self, new: u32, reason: u32) {
        // Until the call is answered, what changes belongs to what went before.
        let Some(attempt) = self.attempt.as_ref().filter(|a| a.serial.is_none()) else { return };
        // No secrets, or the supplicant gave up on the handshake.
        let refused = matches!(reason, 7 | 8);
        match new {
            // Asked for a password again although we gave one.
            60 if attempt.with_password && refused => self.fail(Failure::WrongPassword),
            100 => {
                self.attempt = None;
                self.mark(Part::Wifi, Duration::ZERO);
            }
            120 => {
                let secured = self.points.iter().any(|p| p.ssid == attempt.ssid && !matches!(p.security, Security::Open | Security::Owe));
                let wrong = secured && (refused || reason == 11);
                self.fail(if wrong { Failure::WrongPassword } else { Failure::Other });
            }
            _ => {}
        }
    }

    fn messages(&mut self) {
        for message in self.system.messages() {
            self.message(message);
        }
        for message in self.session.messages() {
            self.message(message);
        }
        if (self.system.channel.is_none() || self.session.channel.is_none()) && self.reconnect.is_none() {
            self.reconnect = Some(Instant::now() + Duration::from_secs(5));
            PARTS.into_iter().for_each(|part| self.mark(part, Duration::ZERO));
        }
    }

    fn message(&mut self, message: Message) {
        if matches!(message.msg_type(), MessageType::MethodReturn | MessageType::Error) {
            return self.answer(message);
        }
        let (Some(path), Some(member)) = (message.path(), message.member()) else { return };
        let (path, member) = (path.to_string(), member.to_string());
        let soon = Duration::from_millis(100);
        if member == "NameOwnerChanged" {
            let Some(name) = message.get1::<String>() else { return };
            match name.as_str() {
                NM => {
                    self.saved.clear();
                    self.attempt = None;
                    self.orphans.clear();
                    self.mark(Part::Wifi, soon);
                }
                UPOWER => self.mark(Part::Battery, soon),
                BLUEZ => {
                    self.linking.clear();
                    self.unlinked.clear();
                    self.mark(Part::Bluetooth, soon);
                }
                SCREENS => self.mark(Part::Screens, soon),
                NIGHT => {
                    // The inhibition went with the old KWin.
                    self.cookie = None;
                    self.mark(Part::Night, soon);
                }
                UDISKS => self.mark(Part::Drives, soon),
                KDECONNECT => self.mark(Part::Phone, soon),
                KEYBOARD => self.mark(Part::Keyboard, soon),
                _ => self.mark(Part::Power, soon),
            }
        } else if PROFILES.iter().any(|p| p.1 == path) {
            self.mark(Part::Power, soon);
        // Before the rest of `/org/freedesktop`, which is NetworkManager's.
        } else if path.starts_with(drives::PATH) {
            self.mark(Part::Drives, soon);
        } else if path.starts_with(phone::PATH) {
            self.mark(Part::Phone, soon);
        } else if path == LAYOUTS_PATH {
            self.mark(Part::Keyboard, soon);
        // Objects that come and go are announced at the root, by BlueZ alone.
        } else if path == "/" || path.starts_with("/org/bluez") {
            self.mark(Part::Bluetooth, soon);
        } else if path.starts_with(UPOWER_PATH) {
            self.mark(Part::Battery, soon);
        } else if path.starts_with(SCREENS_PATH) {
            self.mark(Part::Screens, soon);
        } else if path == NIGHT_PATH {
            self.mark(Part::Night, soon);
        } else if path.starts_with("/org/freedesktop") {
            if member == "StateChanged" && self.attempt.as_ref().is_some_and(|a| *a.device == *path)
                && let (Some(new), Some(_), Some(reason)) = message.get3::<u32, u32, u32>()
            {
                self.device_state(new, reason);
            }
            if member == "Updated" {
                self.saved.retain(|saved, _| **saved != *path);
            }
            // Signal strengths change all the time: they are read at leisure.
            let strength = path.contains("/AccessPoint/") && member == "PropertiesChanged";
            let after = match (strength, self.scan.is_some()) {
                (false, _) => soon,
                (true, true) => Duration::from_secs(1),
                (true, false) => Duration::from_secs(10),
            };
            self.mark(Part::Wifi, after);
        }
    }

    fn timers(&mut self) {
        let now = Instant::now();
        let passed = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if passed(self.reconnect) {
            self.reconnect = None;
            for bus in [&mut self.system, &mut self.session] {
                if bus.channel.is_none() && !bus.connect() {
                    self.reconnect = Some(now + Duration::from_secs(5));
                }
            }
        }
        if passed(self.restart) {
            self.restart = None;
            self.events = Events::spawn();
            if self.events.is_none() {
                self.lost_events();
            }
            self.mark(Part::Sound, Duration::from_millis(200));
        }
        if !self.pending.is_empty() && self.written + PACE <= now {
            for command in std::mem::take(&mut self.pending) {
                self.write(command);
            }
            self.written = Instant::now();
        }
        if self.warmth.is_some_and(|(_, at)| at <= now) {
            self.write_warmth();
        }
        if passed(self.attempt.as_ref().map(|a| a.deadline)) {
            self.fail(Failure::Other);
        }
        if passed(self.repower) {
            self.power(true, true);
        }
        for link in self.linking.extract_if(.., |link| link.deadline <= now) {
            self.unlinked.insert(link.id);
        }
        if passed(self.looking) {
            self.looking = None;
            self.state.camera = camera::holders(std::path::Path::new("/proc"));
        }
        if passed(self.weather_due) {
            self.weather_due = None;
            self.fetch();
        }
        if passed(self.scan) {
            self.scan_now();
            self.scan = Some(now + SCAN_EVERY);
        }
        let expired: Vec<Part> = self.held.iter().filter(|h| h.1 <= now).map(|h| part(&h.0)).collect();
        self.held.retain(|h| h.1 > now);
        expired.into_iter().for_each(|part| self.mark(part, Duration::ZERO));
        let mut read = false;
        for part in PARTS {
            if passed(self.due[part as usize]) {
                self.due[part as usize] = None;
                self.read(part);
                read = true;
            }
        }
        if read {
            for (command, _) in &self.held {
                apply(command, &mut self.state);
            }
        }
    }

    fn lost_events(&mut self) {
        let lived = self.events.take().map(|events| events.since.elapsed());
        if lived.is_some_and(|lived| lived > Duration::from_secs(10)) {
            self.backoff = Duration::from_secs(1);
        }
        self.restart = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(Duration::from_secs(60));
        self.mark(Part::Sound, Duration::from_millis(100));
    }

    fn publish(&mut self) {
        if let Some(wifi) = &mut self.state.wifi {
            wifi.joining = self.attempt.as_ref().map(|a| a.ssid.clone());
            wifi.failed = self.failed.clone();
        }
        if let Some(bluetooth) = &mut self.state.bluetooth {
            bluetooth.failed = self.dark;
            for device in &mut bluetooth.devices {
                device.connecting = self.linking.iter().any(|link| link.id == device.id);
                device.failed = !device.connecting && !device.connected && self.unlinked.contains(&device.id);
            }
        }
        for drive in &mut self.state.drives.list {
            drive.opening = self.opening.contains(&drive.id);
            drive.ejecting = self.ejecting.contains(&drive.drive);
        }
        if self.state == self.published {
            return;
        }
        self.published = self.state.clone();
        if let Ok(mut latest) = self.latest.lock() {
            *latest = Some(self.published.clone());
        }
        let _ = rustix::io::write(&*self.ready, &1_u64.to_ne_bytes());
    }

    /// Sleep until there is something to do.
    fn wait(&mut self) {
        let timers = [
            self.reconnect,
            self.restart,
            (!self.pending.is_empty()).then(|| self.written + PACE),
            self.warmth.map(|w| w.1),
            self.attempt.as_ref().map(|a| a.deadline),
            self.scan,
            self.repower,
            self.linking.iter().map(|link| link.deadline).min(),
            self.looking,
            self.weather_due,
        ];
        let next = timers.into_iter().chain(self.due).chain(self.held.iter().map(|h| Some(h.1))).flatten().min();
        let timeout = next.and_then(|at| Timespec::try_from(at.saturating_duration_since(Instant::now())).ok());
        let (events, camera) = {
            let mut fds = vec![PollFd::new(&*self.wake, PollFlags::IN)];
            if let Some(camera) = &self.camera {
                fds.push(PollFd::new(&camera.fd, PollFlags::IN));
            }
            let buses = [self.system.fd(), self.session.fd()];
            fds.extend(buses.iter().flatten().map(|fd| PollFd::new(fd, PollFlags::IN)));
            if let Some(events) = &self.events {
                fds.push(PollFd::new(&events.out, PollFlags::IN));
            }
            let _ = poll(&mut fds, timeout.as_ref());
            let events = self.events.is_some() && fds.last().is_some_and(|fd| !fd.revents().is_empty());
            (events, self.camera.is_some() && !fds[1].revents().is_empty())
        };
        if camera && self.camera.as_ref().is_some_and(camera::Watch::read) {
            // Programs open and close it several times while they set it up.
            self.looking.get_or_insert(Instant::now() + Duration::from_millis(200));
        }
        if events {
            match self.events.as_mut().and_then(Events::read) {
                Some(true) => self.mark(Part::Sound, Duration::from_millis(60)),
                Some(false) => {}
                None => self.lost_events(),
            }
        }
        // Signals that arrived are taken in before the next round's timers.
        self.messages();
    }

    fn read(&mut self, part: Part) {
        match part {
            Part::Sound => self.state.sound = read_sound(),
            Part::Wifi => self.state.wifi = self.read_wifi(),
            Part::Bluetooth => self.state.bluetooth = self.read_bluetooth(),
            Part::Screens => self.state.displays = self.read_screens(),
            Part::Night => self.state.night = self.read_night(),
            Part::Battery => self.state.battery = self.read_battery(),
            Part::Power => self.state.power = self.read_power(),
            Part::Drives => {
                let call = Message::new_method_call(UDISKS, drives::PATH, "org.freedesktop.DBus.ObjectManager", "GetManagedObjects");
                let objects: Option<drives::Objects> = self.system.call(call).and_then(|reply| reply.get1());
                self.state.drives.list = objects.as_ref().map(drives::read).unwrap_or_default();
            }
            Part::Phone => self.state.phone = phone::read(|call| self.session.call(call)),
            Part::Keyboard => self.state.keyboard = self.read_keyboard(),
        }
    }

    fn read_keyboard(&self) -> Option<Keyboard> {
        let ask = |method: &str| self.session.call(Message::new_method_call(KEYBOARD, LAYOUTS_PATH, LAYOUTS, method));
        let list: Vec<(String, String, String)> = ask("getLayoutsList")?.get1()?;
        keyboard(list, ask("getLayout")?.get1()?)
    }

    fn read_wifi(&mut self) -> Option<Wifi> {
        type Objects = HashMap<Path<'static>, HashMap<String, PropMap>>;
        let call = Message::new_method_call(NM, "/org/freedesktop", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects");
        let objects: Option<Objects> = self.system.call(call).and_then(|reply| reply.get1());
        self.points.clear();
        self.device = None;
        let Some(objects) = objects else {
            self.saved.clear();
            return None;
        };
        let manager = objects.iter().find(|(path, _)| &***path == NM_PATH)?.1.get(NM)?;

        // Saved profiles: only their type and SSID are asked for, never their secrets.
        let saved: Vec<&Path> = objects.iter().filter(|(_, o)| o.contains_key(NM_SAVED)).map(|(path, _)| path).collect();
        self.saved.retain(|path, _| saved.contains(&path));
        for path in saved {
            if self.saved.contains_key(path) {
                continue;
            }
            let call = Message::new_method_call(NM, path, NM_SAVED, "GetSettings");
            let Some(settings) = self.system.call(call).and_then(|r| r.get1::<HashMap<String, PropMap>>()) else { continue };
            let ssid = settings.get("802-11-wireless").and_then(|w| prop_cast::<Vec<u8>>(w, "ssid")).cloned();
            self.saved.insert(path.clone(), ssid);
        }

        let devices = objects.iter().filter_map(|(path, o)| Some((path, o.get(NM_DEVICE)?, o.get(NM_WIRELESS)?)));
        // A usable one before an unmanaged one, then always the same.
        let device = devices.min_by_key(|(path, device, _)| (number::<u32>(device, "State") < 30, path.to_string()));
        if let Some((path, device, wireless)) = device {
            self.device = Some(path.clone());
            let active = object(wireless, "ActiveAccessPoint").filter(|_| number::<u32>(device, "State") == 100);
            let listed = prop_cast::<Vec<Path<'static>>>(wireless, "AccessPoints").cloned().unwrap_or_default();
            self.points = listed
                .into_iter()
                .filter_map(|path| {
                    let map = objects.get(&path)?.get(NM_AP)?;
                    Some(Point {
                        ssid: prop_cast::<Vec<u8>>(map, "Ssid")?.clone(),
                        strength: number(map, "Strength"),
                        security: security(number(map, "Flags"), number(map, "WpaFlags"), number(map, "RsnFlags")),
                        active: active.as_ref() == Some(&path),
                        path,
                    })
                })
                .collect();
        }
        let known: Vec<&[u8]> = self.saved.values().flatten().map(Vec::as_slice).collect();
        let networks = networks(&self.points, &known);
        if let Some((failed, _)) = &self.failed
            && networks.iter().any(|n| n.connected && n.id == *failed)
        {
            self.failed = None;
        }
        Some(Wifi {
            enabled: flag(manager, "WirelessEnabled"),
            hardware_enabled: flag(manager, "WirelessHardwareEnabled"),
            present: self.device.is_some(),
            wired: text(manager, "PrimaryConnectionType") == "802-3-ethernet",
            online: number::<u32>(manager, "State") == 70,
            networks,
            joining: None,
            failed: None,
        })
    }

    fn read_bluetooth(&mut self) -> Option<Bluetooth> {
        let call = Message::new_method_call(BLUEZ, "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects");
        let objects: Option<bluetooth::Objects> = self.system.call(call).and_then(|reply| reply.get1());
        let read = objects.as_ref().and_then(bluetooth::read);
        self.adapter = read.as_ref().map(|r| r.0.clone());
        let bluetooth = read?.1;
        // Connected after all, or by other means.
        self.unlinked.retain(|id| !bluetooth.devices.iter().any(|d| d.connected && d.id == *id));
        self.dark &= !bluetooth.on;
        Some(bluetooth)
    }

    fn read_screens(&mut self) -> Vec<Display> {
        let root = self.session.get_all(SCREENS, SCREENS_PATH, SCREENS);
        let names = root.as_ref().and_then(|map| prop_cast::<Vec<String>>(map, "DisplaysDBusNames"));
        let displays = names.into_iter().flatten().filter_map(|id| {
            let map = self.session.get_all(SCREENS, &format!("{SCREENS_PATH}/{id}"), "org.kde.ScreenBrightness.Display")?;
            let max = number::<i32>(&map, "MaxBrightness");
            (max > 0).then(|| Display {
                id: id.clone(),
                label: text(&map, "Label").to_string(),
                internal: flag(&map, "IsInternal"),
                level: (number::<i32>(&map, "Brightness") as f32 / max as f32).clamp(0.0, 1.0),
            })
        });
        displays.collect()
    }

    fn read_night(&mut self) -> Option<Night> {
        let map = self.session.get_all(NIGHT, NIGHT_PATH, NIGHT)?;
        let enabled = flag(&map, "enabled");
        Some(Night {
            available: flag(&map, "available"),
            enabled,
            on: enabled && flag(&map, "running") && !flag(&map, "inhibited"),
            // One not written yet is newer than the file.
            temperature: self.warmth.map_or_else(night_temperature, |w| w.0),
        })
    }

    fn read_battery(&mut self) -> Option<Battery> {
        let shown = self.system.get_all(UPOWER, "/org/freedesktop/UPower/devices/DisplayDevice", UPOWER_DEVICE)?;
        // 2 is a battery.
        if !flag(&shown, "IsPresent") || number::<u32>(&shown, "Type") != 2 {
            return None;
        }
        let state = number::<u32>(&shown, "State");
        let charging = state == 1;
        let seconds = number::<i64>(&shown, if charging { "TimeToFull" } else { "TimeToEmpty" });
        let mut battery = Battery {
            percent: number::<f64>(&shown, "Percentage") as f32,
            charging,
            full: state == 4,
            minutes: u32::try_from(seconds / 60).ok().filter(|&m| m > 0),
            health: None,
            watts: None,
        };
        let call = Message::new_method_call(UPOWER, UPOWER_PATH, UPOWER, "EnumerateDevices");
        let mut paths: Vec<Path> = self.system.call(call).and_then(|r| r.get1()).unwrap_or_default();
        paths.sort_by_key(ToString::to_string);
        let real = paths.iter().find_map(|path| {
            let map = self.system.get_all(UPOWER, path, UPOWER_DEVICE)?;
            (number::<u32>(&map, "Type") == 2 && flag(&map, "PowerSupply")).then_some(map)
        });
        if let Some(map) = real {
            let (full, design) = (number::<f64>(&map, "EnergyFull"), number::<f64>(&map, "EnergyFullDesign"));
            battery.health = (full > 0.0 && design > 0.0).then_some((full / design) as f32);
            battery.watts = Some(number::<f64>(&map, "EnergyRate") as f32).filter(|&w| w > 0.0);
        }
        Some(battery)
    }

    fn read_power(&mut self) -> Option<Power> {
        let (name, path, map) = PROFILES.into_iter().find_map(|(name, path)| Some((name, path, self.system.get_all(name, path, name)?)))?;
        self.profiles = (name, path);
        let mut offered = Vec::new();
        for entry in map.get("Profiles").and_then(|v| v.0.as_iter()).into_iter().flatten() {
            strings(entry, &mut offered);
        }
        let mut profiles: Vec<Profile> = Vec::new();
        for pair in offered.windows(2).filter(|pair| pair[0] == "Profile") {
            profiles.extend(Profile::from_name(&pair[1]).filter(|p| !profiles.contains(p)));
        }
        Some(Power {
            profiles,
            active: Profile::from_name(text(&map, "ActiveProfile"))?,
            degraded: Some(text(&map, "PerformanceDegraded")).filter(|d| !d.is_empty()).map(str::to_string),
        })
    }
}

/// Every string of a value, keys and values alike, in order.
fn strings(value: &dyn RefArg, out: &mut Vec<String>) {
    match value.as_str() {
        Some(s) => out.push(s.to_string()),
        None => value.as_iter().into_iter().flatten().for_each(|v| strings(v, out)),
    }
}

/// A second copy of a command that writes a value; the others are not held.
fn copy(command: &Command) -> Option<Command> {
    Some(match command {
        Command::SetVolume(v) => Command::SetVolume(*v),
        Command::Mute(m) => Command::Mute(*m),
        Command::SetMicVolume(v) => Command::SetMicVolume(*v),
        Command::MuteMic(m) => Command::MuteMic(*m),
        Command::UseOutput(id) => Command::UseOutput(id.clone()),
        Command::UseInput(id) => Command::UseInput(id.clone()),
        Command::StreamVolume(id, v) => Command::StreamVolume(*id, *v),
        Command::StreamMute(id, m) => Command::StreamMute(*id, *m),
        Command::Wifi(on) => Command::Wifi(*on),
        Command::Bluetooth(on) => Command::Bluetooth(*on),
        Command::Brightness(id, v) => Command::Brightness(id.clone(), *v),
        Command::Night(on) => Command::Night(*on),
        Command::Warmth(t) => Command::Warmth(*t),
        Command::Profile(p) => Command::Profile(*p),
        Command::Scan | Command::Connect { .. } | Command::Disconnect | Command::Forget(_) | Command::BluetoothConnect(_) | Command::BluetoothDisconnect(_) | Command::Pair(_) | Command::PairAnswer(_) | Command::PairCancel | Command::Session(_) => return None,
        Command::DriveOpen(_) | Command::DriveEject(_) | Command::Phone(..) | Command::Layout(_) | Command::SearchCity(_) | Command::City(_) => return None,
    })
}

fn read_sound() -> Option<Sound> {
    let info = pactl(&["info"])?;
    Some(parse_sound(&info, &pactl(&["list", "sinks"])?, &pactl(&["list", "sources"])?, &pactl(&["list", "sink-inputs"])?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsent_warmth_is_taken_out_to_be_written() {
        let mut pending = vec![Command::Mute(true), Command::Warmth(3000)];
        assert_eq!(unsent_warmth(&mut pending), Some(3000));
        assert_eq!(pending.len(), 1);
        assert_eq!(unsent_warmth(&mut pending), None);
    }

    const INFO: &str = "Server Name: PulseAudio (on PipeWire 1.6.12)\nDefault Sink: alsa_output.speaker\nDefault Source: alsa_input.mic\n";
    const SINKS: &str = "Sink #53\n\tName: alsa_output.hdmi\n\tDescription: HDMI Output\n\tMute: no\n\tVolume: front-left: 65536 / 100% / 0.00 dB,   front-right: 65536 / 100% / 0.00 dB\n\t        balance 0.00\n\tPorts:\n\t\t[Out] HDMI1: HDMI (type: HDMI, priority: 500, availability group: HDMI, not available)\n\tActive Port: [Out] HDMI1\nSink #56\n\tName: alsa_output.speaker\n\tDescription: Built-in Audio\n\tMute: yes\n\tVolume: front-left: 26214 /  40% / -23.88 dB,   front-right: 36045 /  55% / -15.00 dB\n\tProperties:\n\t\tdevice.class = \"sound\"\n\tPorts:\n\t\t[Out] Speaker: Speaker (type: Speaker, priority: 100, availability unknown)\n\t\t[Out] Phones: Headphones (type: Headphones, priority: 200, available)\n\tActive Port: [Out] Phones\n\tFormats:\n\t\tpcm\n";
    const SOURCES: &str = "Source #53\n\tName: alsa_output.speaker.monitor\n\tDescription: Monitor of Built-in Audio\n\tMonitor of Sink: alsa_output.speaker\nSource #57\n\tName: alsa_input.mic\n\tDescription: Microphone\n\tMute: no\n\tVolume: mono: 98304 / 150% / 10.57 dB\n\tMonitor of Sink: n/a\n";
    const INPUTS: &str = "Sink Input #1618\n\tMute: no\n\tVolume: front-left: 32768 /  50% / -18.06 dB\n\tProperties:\n\t\tapplication.name = \"The \\\"Player\\\"\"\n\t\tapplication.icon_name = \"player\"\n\t\tapplication.process.id = \"4321\"\n\t\tapplication.process.binary = \"player-bin\"\n";

    #[test]
    fn reads_pactl() {
        let sound = parse_sound(INFO, SINKS, SOURCES, INPUTS);
        assert_eq!((sound.volume, sound.muted), (0.55, true));
        assert_eq!(sound.outputs.len(), 1);
        assert!(sound.outputs[0].active && sound.outputs[0].headphones);
        assert_eq!(sound.inputs.iter().map(|d| d.description.as_str()).collect::<Vec<_>>(), ["Microphone"]);
        assert_eq!(sound.mic, Some(Mic { volume: 1.5, muted: false }));
        let stream = Stream { id: 1618, name: "The \"Player\"".into(), icon: Some("player".into()), volume: 0.5, muted: false, pid: Some(4321), binary: Some("player-bin".into()) };
        assert_eq!(sound.streams, [stream]);
    }

    #[test]
    fn client_events_are_ignored() {
        assert!(!concerns_sound("Event 'new' on client #1633"));
        for line in ["Event 'change' on sink #53", "Event 'new' on sink-input #4", "Event 'change' on server", "Event 'change' on card #1"] {
            assert!(concerns_sound(line), "{line}");
        }
    }

    #[test]
    fn access_point_flags() {
        assert_eq!(security(0, 0, 0), Security::Open);
        assert_eq!(security(1, 0, 0), Security::Wep);
        assert_eq!(security(1, 0, 0x188), Security::Psk);
        assert_eq!(security(1, 0, 0x588), Security::Psk);
        assert_eq!(security(1, 0, 0x488), Security::Sae);
        assert_eq!(security(1, 0, 0x288), Security::Enterprise);
        assert_eq!(security(0, 0, 0x800), Security::Owe);
    }

    #[test]
    fn networks_are_merged_and_sorted() {
        let point = |ssid: &[u8], strength, active| Point { path: Path::from("/a"), ssid: ssid.to_vec(), strength, security: Security::Psk, active };
        let points = [
            point(b"loud", 90, false),
            point(b"home", 20, true),
            point(b"home", 70, false),
            point(b"saved", 10, false),
            point(b"", 99, false),
            point(b"\0\0", 99, false),
            point(b"\xff", 5, false),
        ];
        let all = networks(&points, &[b"saved"]);
        assert_eq!(all.iter().map(|n| (&n.id[..], n.strength)).collect::<Vec<_>>(), [(&b"home"[..], 70), (b"saved", 10), (b"loud", 90), (b"\xff", 5)]);
        assert!(all[0].connected && all[1].known && all[3].ssid == "\u{fffd}");
    }

    #[test]
    fn reads_a_setting() {
        let file = "[Other]\nNightTemperature=1000\n[NightColor]\nActive=true\nNightTemperature=3400\n";
        assert_eq!(setting(file, "NightColor", "NightTemperature"), Some("3400"));
        assert_eq!(setting(file, "NightColor", "Mode"), None);
    }

    #[test]
    fn commands_are_bounded_and_replaced() {
        let Command::Brightness(_, level) = bounded(Command::Brightness("d".into(), 0.0)) else { panic!() };
        assert_eq!(level, 0.01);
        assert_eq!(target(&Command::SetVolume(0.1)), target(&Command::SetVolume(0.9)));
        assert_ne!(target(&Command::StreamVolume(1, 0.1)), target(&Command::StreamVolume(2, 0.1)));
        assert_ne!(target(&Command::SetVolume(0.1)), target(&Command::Mute(true)));
    }

    #[test]
    fn a_refused_connection_and_a_refused_switch_show() {
        let fd = || Arc::new(eventfd(0, EventfdFlags::NONBLOCK).unwrap());
        // Never connected to a bus.
        let mut worker = Worker::new(channel().1, fd(), fd(), Arc::default());
        let device = bluetooth::Paired { id: "/d".into(), ..Default::default() };
        worker.state.bluetooth = Some(Bluetooth { devices: vec![device], ..Default::default() });
        let refusal = |serial| {
            let mut call = Message::new_method_call(BLUEZ, "/d", DEVICE, "Connect").unwrap();
            call.set_serial(serial);
            call.error(&"org.bluez.Error.Failed".into(), c"no")
        };
        worker.linking.push(Link { id: "/d".into(), serial: 7, deadline: Instant::now() + JOIN });
        worker.publish();
        assert!(worker.state.bluetooth.as_ref().unwrap().devices[0].connecting);
        worker.message(refusal(7));
        // The second try, so that the radio is not touched.
        worker.powering = Some((8, true));
        worker.message(refusal(8));
        worker.publish();
        let bluetooth = worker.state.bluetooth.unwrap();
        assert!(bluetooth.failed && bluetooth.devices[0].failed && !bluetooth.devices[0].connecting);
    }

    #[test]
    fn layouts_show_only_from_two() {
        let layout = |code: &str, short: &str| (code.to_string(), short.to_string(), format!("{code} long"));
        assert_eq!(keyboard(vec![layout("us", "")], 0), None);
        let two = keyboard(vec![layout("us", ""), layout("latam", "es")], 1).unwrap();
        assert_eq!((two.layouts[0].0.as_str(), two.layouts[1].0.as_str(), two.current), ("US", "ES", 1));
    }

    #[test]
    fn untrusted_text_loses_controls_and_is_cut() {
        assert_eq!(clean(" a\nb\u{202e}c\u{2066}d\u{7}e ", 40), "abcde");
        assert_eq!(clean("ññññ", 2), "ññ");
    }

    #[test]
    fn a_second_click_on_a_busy_drive_does_nothing() {
        let fd = || Arc::new(eventfd(0, EventfdFlags::NONBLOCK).unwrap());
        // Without `tell` no job can start, so nothing is touched.
        let mut worker = Worker::new(channel().1, fd(), fd(), Arc::default());
        worker.state.drives.list = vec![drives::Drive { id: "/b".into(), drive: "/d".into(), ..Default::default() }];
        worker.ejecting.insert("/d".into());
        worker.state.drives.notice = Some(("kept".into(), true));
        worker.command(Command::DriveOpen("/b".into()));
        worker.publish();
        assert!(worker.state.drives.notice.is_some() && worker.opening.is_empty() && worker.state.drives.list[0].ejecting);
        worker.drive_done(true, "/d".into(), "Stick", Some("it is in use"));
        assert!(worker.ejecting.is_empty());
        assert_eq!(worker.state.drives.notice, Some(("Could not eject Stick: it is in use".into(), false)));
    }

    #[test]
    fn a_password_does_not_print() {
        let command = Command::Connect { ssid: b"x".to_vec(), password: Some(Secret::new("hunter22".into())) };
        assert!(!format!("{command:?}").contains("hunter"));
    }
}
