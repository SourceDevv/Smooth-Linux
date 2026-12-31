//! Pairing a new device, on its own thread with its own connection to the system bus: BlueZ asks
//! the agent of the connection that called `Pair`. It runs only while its page is open; when the
//! connection closes, BlueZ stops the search and drops the agent. Names, addresses and codes are
//! never logged.

use crate::services::bluetooth::{self, ADAPTER, BLUEZ, DEVICE, Found, Kind};
use crate::services::media::bus_call;
use crate::services::system::Secret;
use dbus::arg::Variant;
use dbus::channel::{BusType, Channel};
use dbus::strings::ErrorName;
use dbus::{Message, MessageType, Path};
use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use std::os::fd::{BorrowedFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const AGENT: &str = "org.bluez.Agent1";
const MANAGER: &str = "org.bluez.AgentManager1";
const AGENT_PATH: &str = "/smooth_linux/agent";
const TIMEOUT: Duration = Duration::from_secs(2);
/// How long pairing may take: a code is read and typed meanwhile.
const PAIR: Duration = Duration::from_secs(90);
const CONNECT: Duration = Duration::from_secs(45);
/// The least time between two readings: signal strengths change all the time.
const PACE: Duration = Duration::from_secs(1);

/// What the page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Search {
    pub searching: bool,
    /// The search could not be started.
    pub failed: bool,
    pub found: Vec<Found>,
    pub attempt: Option<Attempt>,
}

/// The one device the user is pairing.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub stage: Stage,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Pairing,
    /// Does the device show these digits?
    Confirm(String),
    Authorize,
    /// The device's PIN, or with `digits` its passkey, is to be typed here.
    Enter { digits: bool },
    /// To be typed on the device.
    Show(String),
    Connecting,
    Done,
    Failed(&'static str),
}

impl Stage {
    /// Not over yet.
    pub fn busy(&self) -> bool {
        !matches!(self, Stage::Done | Stage::Failed(_))
    }
}

/// What BlueZ asks of the agent about a device.
#[derive(Debug)]
pub enum Request {
    Confirm(u32),
    Authorize,
    Service,
    PinCode,
    Passkey,
    Show(String),
}

#[derive(Debug, PartialEq)]
pub enum Reply {
    Accept,
    Reject,
    /// Answered when the user has.
    Wait,
    Pin(String),
    Passkey(u32),
}

/// Whether what was typed can be sent: a passkey is up to six digits, a PIN up to 16 characters.
pub fn valid(digits: bool, code: &str) -> bool {
    if digits { (1..=6).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_digit()) } else { (1..=16).contains(&code.chars().count()) }
}

/// What may happen while pairing, apart from the bus.
#[derive(Default)]
pub struct Machine {
    pub attempt: Option<Attempt>,
}

impl Machine {
    fn stage(&self) -> Option<&Stage> {
        self.attempt.as_ref().map(|a| &a.stage)
    }

    fn to(&mut self, stage: Stage) {
        if let Some(attempt) = &mut self.attempt {
            attempt.stage = stage;
        }
    }

    /// The user chose a device; false while another is being paired.
    pub fn begin(&mut self, device: &Found) -> bool {
        if self.stage().is_some_and(Stage::busy) {
            return false;
        }
        self.attempt = Some(Attempt { id: device.id.clone(), name: device.name.clone(), kind: device.kind, stage: Stage::Pairing });
        true
    }

    /// Only the device being paired is answered for; anything else is turned down.
    pub fn request(&mut self, device: &str, request: Request) -> Reply {
        let Some(stage) = self.attempt.as_ref().filter(|a| a.id == device).map(|a| a.stage.clone()) else { return Reply::Reject };
        if matches!(request, Request::Service) {
            return if stage.busy() { Reply::Accept } else { Reply::Reject };
        }
        if !matches!(stage, Stage::Pairing | Stage::Show(_)) {
            return Reply::Reject;
        }
        let (stage, reply) = match request {
            Request::Confirm(passkey) => (Stage::Confirm(format!("{passkey:06}")), Reply::Wait),
            Request::Authorize => (Stage::Authorize, Reply::Wait),
            Request::PinCode => (Stage::Enter { digits: false }, Reply::Wait),
            Request::Passkey => (Stage::Enter { digits: true }, Reply::Wait),
            Request::Show(code) => (Stage::Show(code), Reply::Accept),
            Request::Service => return Reply::Reject,
        };
        self.to(stage);
        reply
    }

    /// The user's yes, with the code if one was asked for. `None` when nothing waits for it.
    pub fn answer(&mut self, code: Option<&str>) -> Option<Reply> {
        let reply = match (self.stage()?, code) {
            (Stage::Confirm(_) | Stage::Authorize, None) => Reply::Accept,
            (&Stage::Enter { digits }, Some(code)) if valid(digits, code) => {
                if digits {
                    Reply::Passkey(code.parse().ok()?)
                } else {
                    Reply::Pin(code.to_string())
                }
            }
            _ => return None,
        };
        self.to(Stage::Pairing);
        Some(reply)
    }

    /// BlueZ took its question back.
    pub fn withdrawn(&mut self) {
        if matches!(self.stage(), Some(Stage::Confirm(_) | Stage::Authorize | Stage::Enter { .. } | Stage::Show(_))) {
            self.to(Stage::Pairing);
        }
    }

    /// The answer to `Pair`, or the name of its error. True when the device is to be connected.
    pub fn paired(&mut self, error: Option<&str>) -> bool {
        if !self.stage().is_some_and(Stage::busy) {
            return false;
        }
        let words = match error.map(|e| e.trim_start_matches("org.bluez.Error.")) {
            None | Some("AlreadyExists") => {
                self.to(Stage::Connecting);
                return true;
            }
            Some("AuthenticationFailed") => "Wrong code",
            Some("AuthenticationRejected" | "AuthenticationCanceled") => "Pairing was refused",
            Some("AuthenticationTimeout") => "It did not answer in time",
            Some("ConnectionAttemptFailed") => "Could not reach it",
            Some(_) => "Could not pair",
        };
        self.to(Stage::Failed(words));
        false
    }

    pub fn connected(&mut self, ok: bool) {
        if self.stage() == Some(&Stage::Connecting) {
            self.to(if ok { Stage::Done } else { Stage::Failed("Paired, but could not connect") });
        }
    }

    /// Give up. True when BlueZ is still pairing and has to be told.
    pub fn cancel(&mut self) -> bool {
        let pairing = self.stage().is_some_and(|s| s.busy() && *s != Stage::Connecting);
        self.attempt = None;
        pairing
    }
}

enum Order {
    Pair(String),
    /// Yes, with the code if one was asked for.
    Answer(Option<Secret>),
    Cancel,
    Quit,
}

/// The thread, while the page is open.
pub struct Session {
    orders: Sender<Order>,
    wake: Arc<OwnedFd>,
}

impl Session {
    pub fn start(report: impl Fn(Search) + Send + 'static) -> Option<Session> {
        let wake = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).ok()?);
        let (orders, receiver) = channel();
        let woken = wake.clone();
        std::thread::Builder::new()
            .name("pairing".into())
            .spawn(move || match Agent::connect() {
                Some(agent) => agent.run(receiver, &woken, report),
                None => report(Search { failed: true, ..Default::default() }),
            })
            .ok()?;
        Some(Session { orders, wake })
    }

    fn order(&self, order: Order) {
        if self.orders.send(order).is_ok() {
            let _ = rustix::io::write(&*self.wake, &1_u64.to_ne_bytes());
        }
    }

    pub fn pair(&self, id: String) {
        self.order(Order::Pair(id));
    }

    pub fn answer(&self, code: Option<Secret>) {
        self.order(Order::Answer(code));
    }

    pub fn cancel(&self) {
        self.order(Order::Cancel);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.order(Order::Quit);
    }
}

struct Agent {
    bus: Channel,
    /// The bus name that owns `org.bluez`: nobody else is listened to.
    owner: Option<String>,
    registered: bool,
    adapter: Option<Path<'static>>,
    search: Search,
    machine: Machine,
    /// The question of BlueZ that waits for the user.
    asked: Option<Message>,
    /// Of the call to pair or connect, and when to give it up.
    call: Option<(u32, Instant)>,
    /// When to read the devices again.
    due: Option<Instant>,
}

fn rejected(message: &Message) -> Option<Message> {
    let name = ErrorName::new("org.bluez.Error.Rejected").ok()?;
    Some(message.error(&name, c"Rejected"))
}

/// A method of the agent, its device and what it asks.
fn request(message: &Message, member: &str) -> Option<(Path<'static>, Request)> {
    let request = match member {
        "RequestConfirmation" => Request::Confirm(message.get2::<Path, u32>().1?),
        "RequestAuthorization" => Request::Authorize,
        "AuthorizeService" => Request::Service,
        "RequestPinCode" => Request::PinCode,
        "RequestPasskey" => Request::Passkey,
        "DisplayPasskey" => Request::Show(format!("{:06}", message.get2::<Path, u32>().1?)),
        "DisplayPinCode" => Request::Show(message.get2::<Path, &str>().1?.chars().filter(|c| !c.is_control()).take(16).collect()),
        _ => return None,
    };
    Some((message.get1::<Path>()?.into_static(), request))
}

impl Agent {
    fn connect() -> Option<Agent> {
        let mut bus = Channel::get_private(BusType::System).ok()?;
        bus.register().ok()?;
        bus.set_watch_enabled(true);
        for rule in [format!("type='signal',sender='{BLUEZ}'"), format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{BLUEZ}'")] {
            bus.send_with_reply_and_block(bus_call("AddMatch")?.append1(rule), TIMEOUT).ok()?;
        }
        Some(Agent { bus, owner: None, registered: false, adapter: None, search: Search::default(), machine: Machine::default(), asked: None, call: None, due: Some(Instant::now()) })
    }

    fn call(&self, path: &str, interface: &str, method: &str, args: impl FnOnce(Message) -> Message) -> bool {
        let call = Message::new_method_call(BLUEZ, path, interface, method).ok();
        call.is_some_and(|call| self.bus.send_with_reply_and_block(args(call), TIMEOUT).is_ok())
    }

    /// Without waiting for the answer.
    fn send(&self, path: &str, interface: &str, method: &str) -> Option<u32> {
        let serial = self.bus.send(Message::new_method_call(BLUEZ, path, interface, method).ok()?).ok();
        self.bus.flush();
        serial
    }

    /// Register the agent, never as the default one, and search while the adapter is on.
    fn read(&mut self) {
        if self.owner.is_none() {
            let call = bus_call("GetNameOwner").and_then(|call| self.bus.send_with_reply_and_block(call.append1(BLUEZ), TIMEOUT).ok());
            self.owner = call.and_then(|reply| reply.get1());
        }
        let agent = Path::from(AGENT_PATH);
        self.registered = self.registered || self.call("/org/bluez", MANAGER, "RegisterAgent", |m| m.append2(agent, "KeyboardDisplay"));
        let call = Message::new_method_call(BLUEZ, "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects").ok();
        let objects: Option<bluetooth::Objects> = call.and_then(|call| self.bus.send_with_reply_and_block(call, TIMEOUT).ok()).and_then(|reply| reply.get1());
        let read = objects.as_ref().and_then(bluetooth::read);
        let on = read.as_ref().is_some_and(|r| r.1.on);
        self.adapter = read.map(|r| r.0);
        self.search.searching &= on;
        self.search.failed = false;
        if let Some(adapter) = &self.adapter
            && on
            && !self.search.searching
        {
            self.search.searching = self.registered && self.call(adapter, ADAPTER, "StartDiscovery", |m| m);
            self.search.failed = !self.search.searching;
            if self.search.failed {
                self.due = Some(Instant::now() + 3 * PACE);
            }
        }
        self.search.found = match (&self.adapter, &objects) {
            (Some(adapter), Some(objects)) => bluetooth::nearby(objects, adapter),
            _ => Vec::new(),
        };
    }

    /// The user said no, or left.
    fn cancel(&mut self) {
        if let Some(no) = self.asked.take().as_ref().and_then(rejected) {
            let _ = self.bus.send(no);
        }
        let id = self.machine.attempt.as_ref().map(|a| a.id.clone());
        self.call = None;
        if self.machine.cancel()
            && let Some(id) = id
        {
            self.send(&id, DEVICE, "CancelPairing");
        }
    }

    fn order(&mut self, order: Order) {
        match order {
            Order::Pair(id) => {
                let Some(device) = self.search.found.iter().find(|d| d.id == id) else { return };
                if !self.machine.begin(device) {
                    return;
                }
                self.call = self.send(&id, DEVICE, "Pair").map(|serial| (serial, Instant::now() + PAIR));
                if self.call.is_none() {
                    self.machine.paired(Some("unsent"));
                }
            }
            Order::Answer(code) => {
                let Some(reply) = self.machine.answer(code.as_ref().map(Secret::text)) else { return };
                let Some(asked) = self.asked.take() else { return };
                let reply = match reply {
                    Reply::Pin(pin) => asked.method_return().append1(pin),
                    Reply::Passkey(passkey) => asked.method_return().append1(passkey),
                    _ => asked.method_return(),
                };
                let _ = self.bus.send(reply);
                self.bus.flush();
            }
            Order::Cancel => self.cancel(),
            Order::Quit => {}
        }
    }

    /// The end of a call to pair or connect: the name of its error, if it failed.
    fn finished(&mut self, error: Option<&str>) {
        self.call = None;
        match self.machine.stage() {
            Some(Stage::Connecting) => self.machine.connected(error.is_none()),
            _ => {
                self.asked = None;
                if self.machine.paired(error)
                    && let Some(id) = self.machine.attempt.as_ref().map(|a| a.id.clone())
                {
                    self.call(&id, "org.freedesktop.DBus.Properties", "Set", |m| m.append3(DEVICE, "Trusted", Variant(true)));
                    match self.send(&id, DEVICE, "Connect") {
                        Some(serial) => self.call = Some((serial, Instant::now() + CONNECT)),
                        None => self.machine.connected(false),
                    }
                }
            }
        }
        self.due = Some(Instant::now());
    }

    fn message(&mut self, mut message: Message) {
        match message.msg_type() {
            MessageType::MethodReturn | MessageType::Error => {
                if self.call.is_some_and(|c| Some(c.0) == message.get_reply_serial()) {
                    let error = message.as_result().err().map(|e| e.name().unwrap_or("failed").to_string());
                    self.finished(error.as_deref());
                }
            }
            MessageType::MethodCall => {
                let from_bluez = self.owner.as_deref().is_some_and(|owner| message.sender().is_some_and(|s| *s == *owner));
                let ours = from_bluez && message.path().is_some_and(|p| *p == *AGENT_PATH) && message.interface().is_some_and(|i| &*i == AGENT);
                let member = message.member().map(|m| m.to_string()).unwrap_or_default();
                let reply = match member.as_str() {
                    "Cancel" | "Release" if ours => {
                        self.asked = None;
                        self.machine.withdrawn();
                        self.registered &= member != "Release";
                        Some(message.method_return())
                    }
                    _ => match request(&message, &member).filter(|_| ours) {
                        Some((device, what)) => match self.machine.request(&device, what) {
                            Reply::Wait => {
                                self.asked = Some(message);
                                return;
                            }
                            Reply::Accept => Some(message.method_return()),
                            _ => rejected(&message),
                        },
                        None => rejected(&message),
                    },
                };
                if let Some(reply) = reply {
                    let _ = self.bus.send(reply);
                    self.bus.flush();
                }
            }
            MessageType::Signal => {
                if message.member().is_some_and(|m| &*m == "NameOwnerChanged") && message.sender().is_some_and(|s| &*s == "org.freedesktop.DBus") {
                    // The agent and the search went with the old BlueZ.
                    (self.owner, self.registered, self.asked, self.call) = (None, false, None, None);
                    self.machine.cancel();
                    self.search.searching = false;
                }
                self.due.get_or_insert(Instant::now() + PACE);
            }
        }
    }

    fn run(mut self, orders: Receiver<Order>, wake: &OwnedFd, report: impl Fn(Search)) {
        let mut reported = None;
        'run: loop {
            let _ = rustix::io::read(wake, &mut [0_u8; 8]);
            while let Ok(order) = orders.try_recv() {
                if matches!(order, Order::Quit) {
                    break 'run;
                }
                self.order(order);
                // Also when nothing came of it, to take back what the page shows already.
                reported = None;
            }
            if self.call.is_some_and(|c| c.1 <= Instant::now()) {
                if let Some(id) = self.machine.attempt.as_ref().map(|a| a.id.clone()) {
                    self.send(&id, DEVICE, if self.machine.stage() == Some(&Stage::Connecting) { "Disconnect" } else { "CancelPairing" });
                }
                self.finished(Some("org.bluez.Error.AuthenticationTimeout"));
            }
            if self.due.is_some_and(|due| due <= Instant::now()) {
                self.due = None;
                self.read();
            }
            // Blocking calls may have queued messages, which do not wake the poll.
            if self.bus.read_write(Some(Duration::ZERO)).is_err() || !self.bus.is_connected() {
                report(Search { failed: true, ..Default::default() });
                return;
            }
            while let Some(message) = self.bus.pop_message() {
                self.message(message);
            }
            self.search.attempt = self.machine.attempt.clone();
            if reported.as_ref() != Some(&self.search) {
                reported = Some(self.search.clone());
                report(self.search.clone());
            }
            let next = [self.due, self.call.map(|c| c.1)].into_iter().flatten().min();
            let timeout = next.and_then(|at| Timespec::try_from(at.saturating_duration_since(Instant::now())).ok());
            let fd: RawFd = self.bus.watch().fd;
            // SAFETY: the connection owns this descriptor and outlives the borrow.
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            let _ = poll(&mut [PollFd::new(wake, PollFlags::IN), PollFd::new(&fd, PollFlags::IN)], timeout.as_ref());
        }
        self.cancel();
        if let Some(adapter) = &self.adapter
            && self.search.searching
        {
            self.call(adapter, ADAPTER, "StopDiscovery", |m| m);
        }
        if self.registered {
            self.call("/org/bluez", MANAGER, "UnregisterAgent", |m| m.append1(Path::from(AGENT_PATH)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        let mut machine = Machine::default();
        assert!(machine.begin(&Found { id: "/a".into(), name: "Phones".into(), ..Default::default() }));
        machine
    }

    #[test]
    fn only_the_device_being_paired_is_answered_for() {
        let asks = || [Request::Confirm(1), Request::Authorize, Request::Service, Request::PinCode, Request::Passkey, Request::Show("1".into())];
        for ask in asks() {
            assert_eq!(Machine::default().request("/a", ask), Reply::Reject, "nothing is being paired");
        }
        let mut m = machine();
        for ask in asks() {
            assert_eq!(m.request("/b", ask), Reply::Reject);
        }
        assert_eq!(m.stage(), Some(&Stage::Pairing));
        assert!(!m.begin(&Found { id: "/b".into(), ..Default::default() }), "one at a time");
        assert_eq!(m.request("/a", Request::Service), Reply::Accept);
        m.paired(Some("org.bluez.Error.AuthenticationFailed"));
        for ask in asks() {
            assert_eq!(m.request("/a", ask), Reply::Reject, "over");
        }
    }

    #[test]
    fn a_passkey_waits_for_the_user() {
        let mut m = machine();
        assert_eq!(m.answer(None), None, "nothing asked");
        assert_eq!(m.request("/a", Request::Confirm(42)), Reply::Wait);
        assert_eq!(m.stage(), Some(&Stage::Confirm("000042".into())));
        assert_eq!(m.request("/a", Request::Authorize), Reply::Reject, "one question at a time");
        assert_eq!(m.answer(None), Some(Reply::Accept));
        assert_eq!(m.request("/a", Request::Authorize), Reply::Wait);
        m.withdrawn();
        assert_eq!(m.answer(None), None);
        assert_eq!(m.stage(), Some(&Stage::Pairing));
        assert!(m.paired(None));
        m.connected(true);
        assert_eq!(m.stage(), Some(&Stage::Done));
    }

    #[test]
    fn typed_codes_are_checked() {
        let mut m = machine();
        assert_eq!(m.request("/a", Request::Passkey), Reply::Wait);
        for wrong in [None, Some(""), Some("12a"), Some("1234567")] {
            assert_eq!(m.answer(wrong), None, "{wrong:?}");
        }
        assert_eq!(m.answer(Some("000123")), Some(Reply::Passkey(123)));
        assert_eq!(m.request("/a", Request::PinCode), Reply::Wait);
        assert_eq!(m.answer(Some("0000")), Some(Reply::Pin("0000".into())));
        assert_eq!(m.request("/a", Request::Show("001234".into())), Reply::Accept);
        assert_eq!(m.stage(), Some(&Stage::Show("001234".into())));
    }

    #[test]
    fn cancel_clears_and_stops_bluez_only_while_pairing() {
        let mut m = machine();
        m.request("/a", Request::Confirm(1));
        assert!(m.cancel() && m.attempt.is_none());
        assert_eq!(m.request("/a", Request::Service), Reply::Reject);
        let mut m = machine();
        m.paired(None);
        assert!(!m.cancel());
        let mut m = machine();
        m.paired(Some("org.bluez.Error.ConnectionAttemptFailed"));
        assert_eq!(m.stage(), Some(&Stage::Failed("Could not reach it")));
        assert!(!m.cancel());
    }
}
