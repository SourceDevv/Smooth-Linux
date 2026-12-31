//! The tray: StatusNotifierItem icons and their dbusmenu menus.
//!
//! A worker thread owns its own connection and never makes a blocking call, so an item that does
//! not answer holds up nothing. It publishes snapshots and wakes the main loop through a pipe.
//! Everything read from the bus comes from other programs: it is read type by type (never through
//! `RefArg`, which can panic on odd input) and bounded. Titles are never logged.

use crate::services::media::bus_call;
use dbus::arg::{ArgType, Iter, PropMap, Variant};
use dbus::channel::{BusType, Channel, default_reply};
use dbus::strings::{BusName, ErrorName};
use dbus::{Message, MessageType, Path};
use resvg::tiny_skia::{IntSize, Pixmap};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::pipe::{PipeFlags, pipe_with};
use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const DBUS: &str = "org.freedesktop.DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_FDO: &str = "org.freedesktop.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const DBUSMENU: &str = "com.canonical.dbusmenu";

/// How long an item has to answer.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Signals closer together than this are read once.
const COALESCE: Duration = Duration::from_millis(50);
/// How long nobody has to own the watcher name before we take it: kded may still be starting.
const CLAIM_AFTER: Duration = Duration::from_secs(5);
const MAX_ITEMS: usize = 64;
const MAX_DEPTH: usize = 8;
const MAX_ENTRIES: usize = 500;
const MAX_SIDE: i32 = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Status {
    Passive,
    #[default]
    Active,
    NeedsAttention,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Icon {
    /// A theme name or an absolute path; see `icon_file`.
    Name { name: String, theme_path: Option<PathBuf> },
    Pixels(Arc<Pixmap>),
    #[default]
    None,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// Bus name and object path.
    pub key: String,
    pub title: String,
    /// The tooltip as plain text, else the title.
    pub tip: String,
    pub status: Status,
    pub icon: Icon,
    pub item_is_menu: bool,
    pub has_menu: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub key: String,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Toggle {
    Check(bool),
    Radio(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub toggle: Option<Toggle>,
    /// Opens `children`, which may only arrive after `Command::AboutToShow`.
    pub submenu: bool,
    pub children: Vec<Entry>,
    pub icon: Icon,
}

/// `x` and `y` are screen coordinates, as the item's own windows use them.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Activate { key: String, x: i32, y: i32, token: Option<String> },
    Secondary { key: String, x: i32, y: i32 },
    OpenMenu { key: String, x: i32, y: i32 },
    /// Before showing the submenu `id` of the open menu.
    AboutToShow { key: String, id: i32 },
    Choose { key: String, id: i32 },
    CloseMenu,
    Scroll { key: String, delta: i32, horizontal: bool },
}

#[derive(Clone, Default, PartialEq)]
struct Snapshot {
    items: Vec<Item>,
    menu: Option<Menu>,
}

type Mailbox = Arc<Mutex<Option<Snapshot>>>;

pub struct Tray {
    commands: Sender<Command>,
    /// Wakes the worker; closing it ends the thread.
    poke: OwnedFd,
    wake: OwnedFd,
    mailbox: Mailbox,
    now: Snapshot,
}

fn host_name() -> String {
    static HOSTS: AtomicU32 = AtomicU32::new(0);
    format!("org.kde.StatusNotifierHost-{}-{}", std::process::id(), HOSTS.fetch_add(1, Ordering::Relaxed))
}

impl Tray {
    pub fn start() -> std::io::Result<Tray> {
        let mut bus = Channel::get_private(BusType::Session).map_err(std::io::Error::other)?;
        bus.register().map_err(std::io::Error::other)?;
        bus.set_watch_enabled(true);
        let (wake, wake_in) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        let (poke_out, poke) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        let (commands, received) = channel();
        let mailbox = Mailbox::default();
        let worker = Worker::new(bus, received, poke_out, mailbox.clone(), wake_in);
        std::thread::Builder::new().name("tray".into()).spawn(move || worker.run())?;
        Ok(Tray { commands, poke, wake, mailbox, now: Snapshot::default() })
    }

    /// The descriptor that turns readable when something was published.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    /// Take the newest snapshot; true when something differs.
    pub fn dispatch(&mut self) -> bool {
        drain(&self.wake);
        let Some(next) = self.mailbox.lock().ok().and_then(|mut m| m.take()) else { return false };
        let changed = next != self.now;
        self.now = next;
        changed
    }

    /// In the order they were registered.
    pub fn items(&self) -> &[Item] {
        &self.now.items
    }

    /// The menu last asked for, once it arrived. `Activate` can open one too.
    pub fn menu(&self) -> Option<&Menu> {
        self.now.menu.as_ref()
    }

    pub fn send(&self, command: Command) {
        if self.commands.send(command).is_ok() {
            // A full pipe already wakes the worker.
            let _ = rustix::io::write(&self.poke, &[0]);
        }
    }
}

/// The file for an `Icon::Name`: the item's own theme directory first, then the icon theme.
pub fn icon_file(name: &str, theme_path: Option<&std::path::Path>, themed: impl FnOnce(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let own = theme_path.filter(|p| p.is_absolute() && !name.contains('/')).and_then(|dir| {
        let mut left = 2000;
        let mut best = None;
        search(dir, name, 0, &mut left, &mut best);
        best.map(|(_, path)| path)
    });
    own.or_else(|| themed(name))
}

/// Theme directories have no fixed layout, so look through all of one: SVG first, then the largest.
fn search(dir: &std::path::Path, name: &str, size: u32, left: &mut u32, best: &mut Option<((bool, u32), PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Some(rest) = left.checked_sub(1) else { return };
        *left = rest;
        let (path, Ok(kind)) = (entry.path(), entry.file_type()) else { continue };
        if kind.is_dir() {
            // "48x48" or "48"; links are not followed, so this ends.
            let named = entry.file_name().to_str().and_then(|n| n.split('x').next()?.parse().ok());
            search(&path, name, named.unwrap_or(size), left, best);
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext, "svg" | "png") || path.file_stem().and_then(|s| s.to_str()) != Some(name) {
            continue;
        }
        let score = (ext == "svg", size);
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            *best = Some((score, path));
        }
    }
}

fn drain(fd: &OwnedFd) -> bool {
    let mut buffer = [0u8; 64];
    loop {
        match rustix::io::read(fd, &mut buffer) {
            Ok(0) => return false,
            Ok(_) => {}
            Err(_) => return true,
        }
    }
}

// ---- The worker ----

/// What a reply is for.
enum Call {
    /// Who owns the watcher name.
    Owner,
    Claim,
    List,
    Props { key: String, fdo: bool },
    Activate { key: String, x: i32, y: i32 },
    Layout { key: String },
    AboutToShow,
}

struct Entered {
    item: Item,
    bus: String,
    path: String,
    /// The unique name behind `bus`, known from the first reply.
    owner: Option<String>,
    menu: Option<String>,
    fdo: bool,
    loaded: bool,
    /// Read the properties at this time.
    due: Option<Instant>,
    busy: bool,
}

struct Open {
    key: String,
    path: String,
    theme_path: Option<PathBuf>,
    /// Submenus told "opened", to be told "closed".
    shown: Vec<i32>,
    entries: Option<Vec<Entry>>,
    due: Option<Instant>,
}

struct Worker {
    bus: Channel,
    commands: Receiver<Command>,
    poke: OwnedFd,
    mailbox: Mailbox,
    wake: OwnedFd,
    last: Snapshot,
    calls: HashMap<u32, (Call, Instant)>,
    items: Vec<Entered>,
    open: Option<Open>,
    /// The unique name of the watcher.
    watcher: Option<String>,
    /// Take the watcher name at this time.
    claim_at: Option<Instant>,
    /// The name we are a host by; each screen has a tray of its own.
    host: String,
}

impl Worker {
    fn new(bus: Channel, commands: Receiver<Command>, poke: OwnedFd, mailbox: Mailbox, wake: OwnedFd) -> Worker {
        Worker { bus, commands, poke, mailbox, wake, last: Snapshot::default(), calls: HashMap::new(), items: Vec::new(), open: None, watcher: None, claim_at: None, host: host_name() }
    }

    fn run(mut self) {
        for rule in [
            format!("type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged'"),
            format!("type='signal',interface='{WATCHER}'"),
            format!("type='signal',interface='{ITEM}'"),
            format!("type='signal',interface='{ITEM_FDO}'"),
            format!("type='signal',interface='{PROPERTIES}',member='PropertiesChanged',arg0='{ITEM}'"),
            format!("type='signal',interface='{PROPERTIES}',member='PropertiesChanged',arg0='{ITEM_FDO}'"),
            format!("type='signal',interface='{DBUSMENU}'"),
        ] {
            if let Some(call) = bus_call("AddMatch") {
                let _ = self.bus.send(call.append1(rule));
            }
        }
        if let Some(call) = bus_call("GetNameOwner") {
            self.call(call.append1(WATCHER), Call::Owner);
        }
        while self.bus.is_connected() {
            while let Some(message) = self.bus.pop_message() {
                self.handle(message);
            }
            self.timers();
            self.publish();

            let next = self.calls.values().map(|c| c.1)
                .chain(self.items.iter().filter(|i| !i.busy).filter_map(|i| i.due))
                .chain(self.open.iter().filter_map(|o| o.due))
                .chain(self.claim_at)
                .min();
            let timeout = next.and_then(|at| Timespec::try_from(at.saturating_duration_since(Instant::now()) + Duration::from_millis(1)).ok());
            let watch = self.bus.watch();
            // SAFETY: the connection owns this descriptor and outlives the poll.
            let socket = unsafe { BorrowedFd::borrow_raw(watch.fd) };
            let mut flags = PollFlags::IN;
            if self.bus.has_messages_to_send() {
                flags |= PollFlags::OUT;
            }
            let mut fds = [PollFd::new(&socket, flags), PollFd::new(&self.poke, PollFlags::IN)];
            match poll(&mut fds, timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(_) => break,
            }
            let poked = !fds[1].revents().is_empty();
            if self.bus.read_write(Some(Duration::ZERO)).is_err() {
                break;
            }
            if poked {
                if !drain(&self.poke) {
                    return; // The `Tray` is gone.
                }
                while let Ok(command) = self.commands.try_recv() {
                    self.command(command);
                }
            }
        }
        // No bus, no tray.
        self.items.clear();
        self.open = None;
        self.publish();
    }

    fn publish(&mut self) {
        let next = Snapshot {
            items: self.items.iter().filter(|i| i.loaded).map(|i| i.item.clone()).collect(),
            menu: self.open.as_ref().and_then(|o| Some(Menu { key: o.key.clone(), entries: o.entries.clone()? })),
        };
        if next != self.last {
            self.last = next.clone();
            if let Ok(mut mailbox) = self.mailbox.lock() {
                *mailbox = Some(next);
            }
            let _ = rustix::io::write(&self.wake, &[0]);
        }
    }

    fn call(&mut self, message: Message, call: Call) {
        if let Ok(serial) = self.bus.send(message) {
            self.calls.insert(serial, (call, Instant::now() + TIMEOUT));
        }
    }

    /// Send without caring for the answer.
    fn tell(&self, message: Option<Message>) {
        if let Some(mut message) = message {
            message.set_no_reply(true);
            let _ = self.bus.send(message);
        }
    }

    fn timers(&mut self) {
        let now = Instant::now();
        let late: Vec<u32> = self.calls.iter().filter(|(_, c)| c.1 <= now).map(|(&serial, _)| serial).collect();
        for serial in late {
            if let Some((Call::Props { key, .. }, _)) = self.calls.remove(&serial)
                && let Some(entered) = self.entered(&key)
            {
                entered.busy = false;
            }
        }
        let due: Vec<(String, String, String, bool)> = self.items.iter_mut()
            .filter(|i| !i.busy && i.due.is_some_and(|at| at <= now))
            .map(|i| {
                (i.due, i.busy) = (None, true);
                (i.item.key.clone(), i.bus.clone(), i.path.clone(), i.fdo)
            })
            .collect();
        for (key, bus, path, fdo) in due {
            if let Some(call) = method(&bus, &path, PROPERTIES, "GetAll") {
                self.call(call.append1(if fdo { ITEM_FDO } else { ITEM }), Call::Props { key, fdo });
            }
        }
        if self.open.as_ref().is_some_and(|o| o.due.is_some_and(|at| at <= now)) {
            self.layout();
        }
        if self.claim_at.is_some_and(|at| at <= now) {
            self.claim_at = None;
            self.claim();
        }
    }

    /// Be the watcher, on desktops that have none. Others may take the name over.
    fn claim(&mut self) {
        // Plasma's own only starts late, and would be locked out of the name.
        if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "KDE")) {
            return;
        }
        if let Some(call) = bus_call("RequestName") {
            self.call(call.append2(WATCHER, 1u32 | 4), Call::Claim);
        }
    }

    fn register_host(&mut self) {
        let host = self.host.clone();
        if let Some(call) = bus_call("RequestName") {
            self.tell(Some(call.append2(&host, 4u32)));
        }
        self.tell(method(WATCHER, WATCHER_PATH, WATCHER, "RegisterStatusNotifierHost").map(|m| m.append1(host)));
        if let Some(call) = method(WATCHER, WATCHER_PATH, PROPERTIES, "Get") {
            self.call(call.append2(WATCHER, "RegisteredStatusNotifierItems"), Call::List);
        }
    }

    fn watcher_is(&mut self, owner: &str) {
        self.claim_at = None;
        self.watcher = Some(owner.to_string());
        if self.bus.unique_name() != Some(owner) {
            self.register_host();
        }
    }

    fn serving(&self) -> bool {
        self.watcher.is_some() && self.watcher.as_deref() == self.bus.unique_name()
    }

    fn emit(&self, member: &str, key: Option<&str>) {
        let Ok(signal) = Message::new_signal(WATCHER_PATH, WATCHER, member) else { return };
        let _ = self.bus.send(match key {
            Some(key) => signal.append1(key),
            None => signal,
        });
    }

    fn entered(&mut self, key: &str) -> Option<&mut Entered> {
        self.items.iter_mut().find(|i| i.item.key == key)
    }

    fn add(&mut self, address: &str) {
        let Some((bus, path)) = parse_address(address) else { return };
        let key = format!("{bus}{path}");
        // Registering again means: read me again.
        if let Some(entered) = self.entered(&key) {
            entered.due = Some(Instant::now());
            return;
        }
        if self.items.len() >= MAX_ITEMS {
            return;
        }
        if self.serving() {
            self.emit("StatusNotifierItemRegistered", Some(&key));
        }
        let item = Item { key, ..Default::default() };
        self.items.push(Entered { item, bus, path, owner: None, menu: None, fdo: false, loaded: false, due: Some(Instant::now()), busy: false });
    }

    fn remove(&mut self, gone: impl Fn(&Entered) -> bool) {
        let keys: Vec<String> = self.items.iter().filter(|i| gone(i)).map(|i| i.item.key.clone()).collect();
        for key in keys {
            self.items.retain(|i| i.item.key != key);
            if self.open.as_ref().is_some_and(|o| o.key == key) {
                self.open = None;
            }
            if self.serving() {
                self.emit("StatusNotifierItemUnregistered", Some(&key));
            }
        }
    }

    fn handle(&mut self, message: Message) {
        match message.msg_type() {
            MessageType::MethodReturn | MessageType::Error => {
                if let Some((call, _)) = message.get_reply_serial().and_then(|s| self.calls.remove(&s)) {
                    self.reply(call, message);
                }
            }
            MessageType::Signal => self.signal(&message),
            MessageType::MethodCall => self.serve(&message),
        }
    }

    fn reply(&mut self, call: Call, mut message: Message) {
        let error = message.as_result().err().map(|e| e.name().unwrap_or_default().to_string());
        let ok = error.is_none();
        match call {
            Call::Owner => match message.get1::<&str>().filter(|_| ok) {
                Some(owner) => self.watcher_is(owner),
                None => self.claim_at = Some(Instant::now() + CLAIM_AFTER),
            },
            // 1: it is ours now.
            Call::Claim => {
                if ok && message.get1::<u32>() == Some(1) {
                    self.watcher = self.bus.unique_name().map(str::to_string);
                    for key in self.items.iter().map(|i| i.item.key.clone()).collect::<Vec<_>>() {
                        self.emit("StatusNotifierItemRegistered", Some(&key));
                    }
                    self.emit("StatusNotifierHostRegistered", None);
                }
            }
            Call::List => {
                let list = message.iter_init().recurse(ArgType::Variant).and_then(|mut v| v.recurse(ArgType::Array));
                for address in list.into_iter().flat_map(values).take(MAX_ITEMS) {
                    if let Some(address) = { address }.get::<&str>() {
                        self.add(address);
                    }
                }
            }
            Call::Props { key, fdo } => {
                let sender = message.sender().map(|s| s.to_string());
                let Some(entered) = self.entered(&key) else { return };
                entered.busy = false;
                if !ok {
                    // Some only know the freedesktop name.
                    if !fdo && !entered.loaded {
                        (entered.fdo, entered.due) = (true, Some(Instant::now()));
                    }
                    return;
                }
                entered.owner = sender;
                let (item, menu) = parse_item(key, message.iter_init());
                (entered.item, entered.menu, entered.loaded) = (item, menu, true);
            }
            Call::Activate { key, x, y } => {
                if error.as_deref() == Some("org.freedesktop.DBus.Error.UnknownMethod") {
                    self.open_menu(&key, x, y);
                }
            }
            Call::Layout { key } => {
                let Some(open) = self.open.as_mut().filter(|o| o.key == key) else { return };
                if ok {
                    open.entries = Some(parse_layout(message.iter_init(), open.theme_path.as_ref()));
                }
            }
            Call::AboutToShow => {
                if ok && message.get1::<bool>() == Some(true) {
                    self.layout();
                }
            }
        }
    }

    fn signal(&mut self, message: &Message) {
        let (Some(sender), Some(interface), Some(member), Some(path)) = (message.sender(), message.interface(), message.member(), message.path()) else { return };
        match &*interface {
            DBUS if &*sender == DBUS && &*member == "NameOwnerChanged" => {
                let (Some(name), Some(old), Some(new)) = message.get3::<&str, &str, &str>() else { return };
                if name == WATCHER {
                    if new.is_empty() {
                        self.watcher = None;
                        self.claim_at = Some(Instant::now() + CLAIM_AFTER);
                    } else {
                        self.watcher_is(new);
                    }
                } else if new.is_empty() {
                    self.remove(|i| i.bus == name || i.owner.as_deref() == Some(name));
                } else if !old.is_empty() {
                    // The name moved to another connection.
                    for i in self.items.iter_mut().filter(|i| i.bus == name) {
                        (i.owner, i.due) = (None, Some(Instant::now()));
                    }
                }
            }
            WATCHER if self.watcher.as_deref() == Some(&*sender) && !self.serving() => {
                let Some(address) = message.get1::<&str>() else { return };
                match &*member {
                    "StatusNotifierItemRegistered" => self.add(address),
                    "StatusNotifierItemUnregistered" => {
                        if let Some((bus, path)) = parse_address(address) {
                            self.remove(|i| i.bus == bus && i.path == path);
                        }
                    }
                    _ => {}
                }
            }
            ITEM | ITEM_FDO | PROPERTIES => {
                for i in &mut self.items {
                    if i.path == *path && (i.owner.as_deref() == Some(&*sender) || i.bus == *sender) && i.due.is_none() {
                        i.due = Some(Instant::now() + COALESCE);
                    }
                }
            }
            DBUSMENU if matches!(&*member, "LayoutUpdated" | "ItemsPropertiesUpdated") => {
                let Some(open) = &self.open else { return };
                let ours = open.path == *path && self.items.iter().any(|i| i.item.key == open.key && i.owner.as_deref() == Some(&*sender));
                if ours && let Some(open) = &mut self.open {
                    open.due.get_or_insert(Instant::now() + COALESCE);
                }
            }
            _ => {}
        }
    }

    /// Calls made to us: we are only asked anything as the watcher.
    fn serve(&mut self, message: &Message) {
        let (path, interface, member) = (message.path(), message.interface(), message.member());
        let (path, interface, member) = (path.as_deref().unwrap_or(""), interface.as_deref().unwrap_or(""), member.as_deref().unwrap_or(""));
        let reply = if self.serving() && path == WATCHER_PATH {
            match (interface, member) {
                (WATCHER | "", "RegisterStatusNotifierItem") => {
                    if let (Some(service), Some(sender)) = (message.get1::<&str>(), message.sender()) {
                        // A path is on the caller's own connection.
                        let address = if service.starts_with('/') { format!("{}{service}", &*sender) } else { service.to_string() };
                        self.add(&address);
                    }
                    Some(message.method_return())
                }
                (WATCHER | "", "RegisterStatusNotifierHost") => {
                    self.emit("StatusNotifierHostRegistered", None);
                    Some(message.method_return())
                }
                (PROPERTIES, "Get") => message.get2::<&str, &str>().1.and_then(|name| {
                    let value = self.watcher_properties().remove(name)?;
                    Some(message.method_return().append1(value))
                }),
                (PROPERTIES, "GetAll") => Some(message.method_return().append1(self.watcher_properties())),
                _ => None,
            }
        } else {
            None
        };
        let reply = reply.or_else(|| default_reply(message)).or_else(|| {
            let name = ErrorName::new("org.freedesktop.DBus.Error.UnknownMethod").ok()?;
            Some(message.error(&name, c"Unknown method"))
        });
        if let Some(reply) = reply {
            let _ = self.bus.send(reply);
        }
    }

    fn watcher_properties(&self) -> PropMap {
        let keys: Vec<String> = self.items.iter().map(|i| i.item.key.clone()).collect();
        PropMap::from([
            ("RegisteredStatusNotifierItems".to_string(), Variant(Box::new(keys) as _)),
            ("IsStatusNotifierHostRegistered".to_string(), Variant(Box::new(true) as _)),
            ("ProtocolVersion".to_string(), Variant(Box::new(0i32) as _)),
        ])
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Activate { key, x, y, token } => {
                let Some(i) = self.entered(&key) else { return };
                if i.item.item_is_menu {
                    return self.open_menu(&key, x, y);
                }
                let (bus, path, interface) = (i.bus.clone(), i.path.clone(), if i.fdo { ITEM_FDO } else { ITEM });
                if let Some(token) = token {
                    // Messages arrive in order, so no need to wait; not every item knows this.
                    self.tell(method(&bus, &path, interface, "ProvideXdgActivationToken").map(|m| m.append1(token.replace('\0', ""))));
                }
                if let Some(call) = method(&bus, &path, interface, "Activate") {
                    self.call(call.append2(x, y), Call::Activate { key, x, y });
                }
            }
            Command::Secondary { key, x, y } => self.on_item(&key, "SecondaryActivate", |m| m.append2(x, y)),
            Command::Scroll { key, delta, horizontal } => {
                self.on_item(&key, "Scroll", |m| m.append2(delta, if horizontal { "horizontal" } else { "vertical" }));
            }
            Command::OpenMenu { key, x, y } => self.open_menu(&key, x, y),
            Command::AboutToShow { key, id } => {
                let Some(open) = self.open.as_mut().filter(|o| o.key == key) else { return };
                open.shown.push(id);
                self.about_to_show(id);
            }
            Command::Choose { key, id } => {
                if let Some(open) = self.open.as_ref().filter(|o| o.key == key) {
                    let (path, key) = (open.path.clone(), key.clone());
                    self.event(&key, &path, id, "clicked");
                }
            }
            Command::CloseMenu => self.close_menu(),
        }
    }

    fn on_item(&mut self, key: &str, name: &str, args: impl FnOnce(Message) -> Message) {
        let Some(i) = self.items.iter().find(|i| i.item.key == key) else { return };
        self.tell(method(&i.bus, &i.path, if i.fdo { ITEM_FDO } else { ITEM }, name).map(args));
    }

    fn open_menu(&mut self, key: &str, x: i32, y: i32) {
        self.close_menu();
        let Some(i) = self.items.iter().find(|i| i.item.key == key) else { return };
        let Some(path) = i.menu.clone() else {
            return self.on_item(key, "ContextMenu", |m| m.append2(x, y));
        };
        let theme_path = match &i.item.icon {
            Icon::Name { theme_path, .. } => theme_path.clone(),
            _ => None,
        };
        self.open = Some(Open { key: key.to_string(), path, theme_path, shown: vec![0], entries: None, due: None });
        self.about_to_show(0);
        self.layout();
    }

    fn about_to_show(&mut self, id: i32) {
        let Some((key, path)) = self.open.as_ref().map(|o| (o.key.clone(), o.path.clone())) else { return };
        if let Some(call) = self.menu_call(&key, &path, "AboutToShow") {
            self.call(call.append1(id), Call::AboutToShow);
        }
        self.event(&key, &path, id, "opened");
    }

    fn layout(&mut self) {
        let Some(open) = &mut self.open else { return };
        open.due = None;
        let (key, path) = (open.key.clone(), open.path.clone());
        if let Some(call) = self.menu_call(&key, &path, "GetLayout") {
            self.call(call.append3(0i32, -1i32, Vec::<&str>::new()), Call::Layout { key });
        }
    }

    fn close_menu(&mut self) {
        if let Some(open) = self.open.take() {
            for &id in open.shown.iter().rev() {
                self.event(&open.key, &open.path, id, "closed");
            }
        }
    }

    fn menu_call(&self, key: &str, path: &str, name: &str) -> Option<Message> {
        let i = self.items.iter().find(|i| i.item.key == key)?;
        method(&i.bus, path, DBUSMENU, name)
    }

    fn event(&self, key: &str, path: &str, id: i32, what: &str) {
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        self.tell(self.menu_call(key, path, "Event").map(|m| m.append3(id, what, Variant(0i32)).append1(time)));
    }
}

fn method(bus: &str, path: &str, interface: &str, name: &str) -> Option<Message> {
    Message::new_method_call(bus, path, interface, name).ok()
}

// ---- Reading what others send ----

/// The bus name and path of a registered item: "name/path", or a name alone.
fn parse_address(address: &str) -> Option<(String, String)> {
    let (bus, path) = match address.find('/') {
        Some(at) => address.split_at(at),
        None => (address, ITEM_PATH),
    };
    BusName::new(bus).ok()?;
    Path::new(path).ok()?;
    (address.len() <= 512 && !address.contains('\0')).then(|| (bus.to_string(), path.to_string()))
}

/// The elements of an array or struct.
pub(crate) fn values(mut iter: Iter<'_>) -> impl Iterator<Item = Iter<'_>> {
    std::iter::from_fn(move || {
        (iter.arg_type() != ArgType::Invalid).then(|| {
            let here = iter;
            iter.next();
            here
        })
    })
}

/// The names and values of an `a{sv}`.
pub(crate) fn entries(array: Option<Iter<'_>>) -> impl Iterator<Item = (&str, Iter<'_>)> {
    array.into_iter().flat_map(values).take(64).filter_map(|mut entry| {
        let mut pair = entry.recurse(ArgType::DictEntry)?;
        let name = pair.get::<&str>()?;
        pair.next();
        Some((name, pair.recurse(ArgType::Variant)?))
    })
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Width, height and the ARGB bytes of each entry of an `a(iiay)`.
fn pixmaps(value: &mut Iter) -> Option<Arc<Pixmap>> {
    let list: Vec<(i32, i32, &[u8])> = value.recurse(ArgType::Array).into_iter().flat_map(values).take(32)
        .filter_map(|mut one| {
            let mut fields = one.recurse(ArgType::Struct)?;
            let width = fields.get::<i32>()?;
            fields.next();
            let height = fields.get::<i32>()?;
            fields.next();
            Some((width, height, fields.get::<&[u8]>()?))
        })
        .collect();
    best_pixmap(&list)
}

/// The smallest that is at least 48 px, else the largest, as premultiplied RGBA.
fn best_pixmap(list: &[(i32, i32, &[u8])]) -> Option<Arc<Pixmap>> {
    let sound = |&&(w, h, data): &&(i32, i32, &[u8])| {
        (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) && data.len() == w as usize * h as usize * 4
    };
    let side = |&&(w, h, _): &&(i32, i32, &[u8])| w.max(h);
    let &(width, height, argb) = list.iter().filter(sound).filter(|p| side(p) >= 48).min_by_key(side)
        .or_else(|| list.iter().filter(sound).max_by_key(side))?;
    let rgba = argb.as_chunks::<4>().0.iter().flat_map(|&[a, r, g, b]| {
        let scaled = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        [scaled(r), scaled(g), scaled(b), a]
    });
    Pixmap::from_vec(rgba.collect(), IntSize::from_wh(width as u32, height as u32)?).map(Arc::new)
}

/// An item from its `GetAll` reply, and the path of its menu.
fn parse_item(key: String, mut reply: Iter) -> (Item, Option<String>) {
    let mut item = Item { key, ..Default::default() };
    let (mut id, mut title, mut tip, mut menu) = (String::new(), String::new(), String::new(), None);
    let (mut name, mut attention, mut theme_path) = (String::new(), String::new(), None);
    let (mut pixels, mut attention_pixels) = (None, None);
    for (property, mut value) in entries(reply.recurse(ArgType::Array)) {
        let text = || { value }.get::<&str>().map(|s| clip(s, 4096)).unwrap_or_default();
        match property {
            "Id" => id = clip(&text(), 200),
            "Title" => title = clip(&text(), 200),
            "Status" => {
                item.status = match text().as_str() {
                    "Passive" => Status::Passive,
                    "NeedsAttention" => Status::NeedsAttention,
                    _ => Status::Active,
                }
            }
            "IconName" => name = text(),
            "AttentionIconName" => attention = text(),
            "IconThemePath" => theme_path = Some(PathBuf::from(text())).filter(|p| p.is_absolute()),
            "IconPixmap" => pixels = pixmaps(&mut value),
            "AttentionIconPixmap" => attention_pixels = pixmaps(&mut value),
            "ItemIsMenu" => item.item_is_menu = value.get::<bool>().unwrap_or(false),
            "Menu" => {
                let path = value.get::<Path>().map(|p| p.to_string());
                menu = path.filter(|p| p != "/" && p != "/NO_DBUSMENU");
            }
            // (icon name, icon pixmaps, title, text)
            "ToolTip" => {
                if let Some(mut fields) = value.recurse(ArgType::Struct) {
                    fields.next();
                    fields.next();
                    let head = fields.get::<&str>().map(|s| plain(&clip(s, 500))).unwrap_or_default();
                    fields.next();
                    let body = fields.get::<&str>().map(|s| plain(&clip(s, 2000))).unwrap_or_default();
                    tip = [head, body].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
                }
            }
            _ => {}
        }
    }
    let named = |name: String| (!name.is_empty()).then(|| Icon::Name { name, theme_path: theme_path.clone() });
    let attention = (item.status == Status::NeedsAttention)
        .then(|| named(attention).or_else(|| attention_pixels.map(Icon::Pixels)))
        .flatten();
    item.icon = attention.or_else(|| named(name)).or_else(|| pixels.map(Icon::Pixels)).unwrap_or_default();
    item.title = if title.is_empty() { id } else { title };
    item.tip = if tip.is_empty() { item.title.clone() } else { tip };
    item.has_menu = menu.is_some();
    (item, menu)
}

/// Tooltip markup as plain text: tags go, entities are decoded.
fn plain(markup: &str) -> String {
    let mut out = String::new();
    let mut rest = markup;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
            && let Some(end) = rest.find('>')
        {
            let tag = rest[1..end].to_ascii_lowercase();
            if tag.starts_with("br") || matches!(&*tag, "/p" | "/div" | "/li" | "/tr") {
                out.push('\n');
            }
            rest = &rest[end + 1..];
            continue;
        }
        if c == '&'
            && let Some(end) = rest.bytes().take(12).position(|b| b == b';')
            && let Some(decoded) = entity(&rest[1..end])
        {
            out.push(decoded);
            rest = &rest[end + 1..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out.trim().to_string()
}

pub(crate) fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code).filter(|&c| c != '\0')?
        }
    })
}

/// A label without its mnemonic underscores; "__" is one underscore.
fn label(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().take(200);
    while let Some(c) = chars.next() {
        match c {
            '_' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// A menu icon sent as PNG, if it is of a reasonable size.
fn png(data: &[u8]) -> Option<Icon> {
    // Width and height stand right after the signature and the header's own start.
    let side = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let max = MAX_SIDE as u32;
    let fits = data.len() <= 1 << 20 && data.starts_with(b"\x89PNG") && side(16)? <= max && side(20)? <= max;
    fits.then(|| Pixmap::decode_png(data).ok()).flatten().map(|p| Icon::Pixels(Arc::new(p)))
}

/// The entries below the root of a `GetLayout` reply: (revision, (id, properties, children)).
fn parse_layout(mut reply: Iter, theme_path: Option<&PathBuf>) -> Vec<Entry> {
    reply.next();
    let mut left = MAX_ENTRIES;
    let root = reply.recurse(ArgType::Struct);
    root.map(|root| parse_node(root, theme_path, 0, &mut left).1).unwrap_or_default()
}

/// The entry at these struct fields, if visible, and its children.
fn parse_node(mut fields: Iter, theme_path: Option<&PathBuf>, depth: usize, left: &mut usize) -> (Option<Entry>, Vec<Entry>) {
    let Some(id) = fields.get::<i32>() else { return (None, Vec::new()) };
    fields.next();
    let mut entry = Entry { id, label: String::new(), enabled: true, separator: false, toggle: None, submenu: false, children: Vec::new(), icon: Icon::None };
    let (mut visible, mut radio, mut on) = (true, None, false);
    for (property, mut value) in entries(fields.recurse(ArgType::Array)) {
        match property {
            "label" => entry.label = value.get::<&str>().map(label).unwrap_or_default(),
            "enabled" => entry.enabled = value.get::<bool>().unwrap_or(true),
            "visible" => visible = value.get::<bool>().unwrap_or(true),
            "type" => entry.separator = value.get::<&str>() == Some("separator"),
            "toggle-type" => {
                radio = match value.get::<&str>() {
                    Some("checkmark") => Some(false),
                    Some("radio") => Some(true),
                    _ => None,
                }
            }
            "toggle-state" => on = value.get::<i32>() == Some(1),
            "children-display" => entry.submenu = value.get::<&str>() == Some("submenu"),
            "icon-name" => {
                if let Some(name) = value.get::<&str>().filter(|n| !n.is_empty()) {
                    entry.icon = Icon::Name { name: clip(name, 512), theme_path: theme_path.cloned() };
                }
            }
            // A name, if given, wins.
            "icon-data" if entry.icon == Icon::None => entry.icon = value.get::<&[u8]>().and_then(png).unwrap_or_default(),
            _ => {}
        }
    }
    entry.toggle = radio.map(|radio| if radio { Toggle::Radio(on) } else { Toggle::Check(on) });
    fields.next();
    let mut children = Vec::new();
    if depth < MAX_DEPTH {
        for mut child in fields.recurse(ArgType::Array).into_iter().flat_map(values) {
            if *left == 0 {
                break;
            }
            *left -= 1;
            let Some(fields) = child.recurse(ArgType::Variant).and_then(|mut v| v.recurse(ArgType::Struct)) else { continue };
            if let (Some(mut entry), inner) = parse_node(fields, theme_path, depth + 1, left) {
                entry.submenu |= !inner.is_empty();
                entry.children = inner;
                children.push(entry);
            }
        }
    }
    (visible.then_some(entry), children)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::RefArg;

    #[test]
    fn pixmaps_are_chosen_converted_and_checked() {
        let data = |w: usize, h: usize| [128, 255, 100, 0].repeat(w * h);
        let (small, fits, big) = (data(22, 22), data(48, 48), data(64, 64));
        let side = |list: &[(i32, i32, &[u8])]| best_pixmap(list).map(|p| p.width());
        assert_eq!(side(&[(64, 64, &big), (22, 22, &small), (48, 48, &fits)]), Some(48));
        assert_eq!(side(&[(22, 22, &small), (64, 64, &big)]), Some(64));
        assert_eq!(side(&[(22, 22, &small)]), Some(22));
        // Premultiplied, red first.
        assert_eq!(&best_pixmap(&[(22, 22, &small)]).unwrap().data()[..4], [128, 50, 0, 128]);
        // Short data, no size, negative and huge sizes.
        let huge = data(513, 1);
        assert_eq!(side(&[(48, 48, &small), (0, 0, &[]), (-22, -22, &small), (513, 1, &huge), (i32::MAX, i32::MAX, &small)]), None);
    }

    #[test]
    fn tooltips_become_plain_text() {
        assert_eq!(plain("<b>Up</b> &amp; running<br/>2 &lt; 3 &#65;&#x42;"), "Up & running\n2 < 3 AB");
        assert_eq!(plain("a < b > c & d &nope; é<"), "a < b > c & d &nope; é<");
        assert_eq!(plain("<html><body><p>x</p></body></html>"), "x");
    }

    #[test]
    fn mnemonics_are_removed() {
        assert_eq!(label("_File"), "File");
        assert_eq!(label("Save _As"), "Save As");
        assert_eq!(label("a__b_"), "a_b");
    }

    #[test]
    fn addresses_are_split_and_checked() {
        let parsed = |a| parse_address(a).map(|(b, p)| format!("{b} {p}"));
        assert_eq!(parsed(":1.5/org/ayatana/x").as_deref(), Some(":1.5 /org/ayatana/x"));
        assert_eq!(parsed("org.kde.StatusNotifierItem-1-1").as_deref(), Some("org.kde.StatusNotifierItem-1-1 /StatusNotifierItem"));
        for bad in ["", "/only/a/path", "no dots", ":1.5//x", ":1.5/a b", "a.b/\0"] {
            assert_eq!(parse_address(bad), None, "{bad:?}");
        }
    }

    type Node = (i32, PropMap, Vec<Variant<Box<dyn RefArg>>>);

    fn node(id: i32, properties: &[(&str, Box<dyn RefArg>)], children: Vec<Node>) -> Node {
        let properties = properties.iter().map(|(k, v)| (k.to_string(), Variant(v.box_clone()))).collect();
        (id, properties, children.into_iter().map(|c| Variant(Box::new(c) as Box<dyn RefArg>)).collect())
    }

    fn parsed(root: Node) -> Vec<Entry> {
        let message = Message::new_signal("/m", "a.b", "C").unwrap().append2(1u32, root);
        parse_layout(message.iter_init(), None)
    }

    #[test]
    fn layouts_are_read() {
        let text = |s: &str| Box::new(s.to_string()) as Box<dyn RefArg>;
        let entries = parsed(node(0, &[], vec![
            node(1, &[("label", text("_Open")), ("toggle-type", text("radio")), ("toggle-state", Box::new(1i32))], vec![]),
            node(2, &[("type", text("separator"))], vec![]),
            node(3, &[("visible", Box::new(false))], vec![]),
            node(4, &[("enabled", Box::new(false)), ("children-display", text("submenu"))], vec![node(5, &[], vec![])]),
            // Wrong types are ignored, not trusted.
            node(6, &[("label", Box::new(7i32)), ("enabled", text("no"))], vec![]),
        ]));
        assert_eq!(entries.iter().map(|e| e.id).collect::<Vec<_>>(), [1, 2, 4, 6]);
        assert_eq!((entries[0].label.as_str(), entries[0].toggle), ("Open", Some(Toggle::Radio(true))));
        assert!(entries[1].separator);
        assert!(!entries[2].enabled && entries[2].submenu && entries[2].children[0].id == 5);
        assert!(entries[3].enabled && entries[3].label.is_empty());
    }

    #[test]
    fn layouts_are_bounded() {
        let wide = parsed(node(0, &[], (1..700).map(|i| node(i, &[], vec![])).collect()));
        assert_eq!(wide.len(), MAX_ENTRIES);
        // libdbus limits nesting, so go only a little past our own bound.
        let deep = (0..12).rev().fold(node(99, &[], vec![]), |inner, i| node(i, &[], vec![inner]));
        let mut level = parsed(deep);
        let mut depth = 0;
        while let Some(entry) = level.pop() {
            (depth, level) = (depth + 1, entry.children);
        }
        assert_eq!(depth, MAX_DEPTH);
        // Not a layout at all.
        let message = Message::new_signal("/m", "a.b", "C").unwrap().append2("x", 3i32);
        assert!(parse_layout(message.iter_init(), None).is_empty());
    }

    #[test]
    fn finds_an_icon_in_the_items_own_theme_path() {
        let root = crate::launcher::pins::scratch("tray-icons");
        for file in ["flat/app.png", "themed/hicolor/16x16/apps/app.png", "themed/hicolor/48x48/apps/app.png"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let look = |dir: &str| icon_file("app", Some(&root.join(dir)), |_| None);
        assert_eq!(look("flat"), Some(root.join("flat/app.png")));
        assert_eq!(look("themed"), Some(root.join("themed/hicolor/48x48/apps/app.png")));
        assert_eq!(look("gone"), None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
