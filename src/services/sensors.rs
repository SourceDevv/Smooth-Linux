//! What `ksystemstats` measures of the processor and the graphics cards. One thread reads it for
//! every screen, and subscribes only to what a pill shows: reading a dedicated card keeps it awake.
use crate::config::{Config, Key};
use crate::services::system::clean;
use dbus::arg::{ArgType, RefArg, Variant};
use dbus::channel::{BusType, Channel};
use dbus::{Message, MessageType};
use rustix::pipe::{PipeFlags, pipe_with};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SERVICE: &str = "org.kde.ksystemstats1";
const PATH: &str = "/org/kde/ksystemstats1";
const TIMEOUT: Duration = Duration::from_secs(5);
/// Between two values kept, and how many are kept.
const EVERY: Duration = Duration::from_secs(2);
/// How long after a service that is gone or does not answer it is asked again.
const AGAIN: Duration = Duration::from_secs(10);
pub const KEPT: usize = 30;
/// How many values every card's temperature is read for, to learn which cards have one.
const PROBES: u32 = 3;
/// The longest name of a card, in characters.
pub const NAME: usize = 64;

pub const CPU_USAGE: &str = "cpu/all/usage";
pub const CPU_TEMPERATURE: &str = "cpu/all/averageTemperature";
/// The setting that shows every card.
pub const ALL: &str = "all";

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// `gpu0`; another one after a restart, maybe.
    pub id: String,
    pub name: String,
    /// It has reported a temperature.
    pub warm: bool,
}

impl Card {
    pub fn usage(&self) -> String {
        format!("gpu/{}/usage", self.id)
    }

    pub fn temperature(&self) -> String {
        format!("gpu/{}/temperature", self.id)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// The service is there.
    pub alive: bool,
    pub cards: Vec<Card>,
    /// The last values of each sensor read, oldest first.
    pub history: HashMap<String, Vec<Option<f32>>>,
}

/// What the pills show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Want {
    pub cpu_usage: bool,
    pub gpu_usage: bool,
    pub cpu_temperature: bool,
    pub gpu_temperature: bool,
    /// A card's name, [`ALL`], or empty for automatic.
    pub gpu: String,
}

impl Want {
    pub fn of(config: &Config) -> Want {
        Want {
            cpu_usage: config.on(Key::CpuUsage),
            gpu_usage: config.on(Key::GpuUsage),
            cpu_temperature: config.on(Key::CpuTemperature),
            gpu_temperature: config.on(Key::GpuTemperature),
            gpu: config.gpu.clone(),
        }
    }

    fn any(&self) -> bool {
        self.cpu_usage || self.gpu_usage || self.cpu_temperature || self.gpu_temperature
    }
}

fn automatic(cards: &[Card], setting: &str) -> bool {
    setting != ALL && !cards.iter().any(|c| c.name == setting)
}

/// Which cards the setting stands for; one that is gone is automatic.
pub fn chosen(cards: &[Card], setting: &str) -> Vec<usize> {
    if setting == ALL {
        return (0..cards.len()).collect();
    }
    let named = cards.iter().position(|c| c.name == setting);
    named.or_else(|| cards.iter().position(|c| c.warm)).or((!cards.is_empty()).then_some(0)).into_iter().collect()
}

/// Whether every card's temperature has to be read to choose one.
fn needs_probe(want: &Want, cards: &[Card]) -> bool {
    (want.gpu_usage || want.gpu_temperature) && cards.len() > 1 && automatic(cards, &want.gpu)
}

/// The sensors to subscribe to.
fn wanted(want: &Want, cards: &[Card], probing: bool) -> Vec<String> {
    let mut all = Vec::new();
    if want.cpu_usage {
        all.push(CPU_USAGE.to_string());
    }
    if want.cpu_temperature {
        all.push(CPU_TEMPERATURE.to_string());
    }
    for i in chosen(cards, &want.gpu) {
        if want.gpu_usage {
            all.push(cards[i].usage());
        }
        if want.gpu_temperature {
            all.push(cards[i].temperature());
        }
    }
    if probing {
        let more: Vec<String> = cards.iter().map(Card::temperature).filter(|t| !all.contains(t)).collect();
        all.extend(more);
    }
    all
}

/// A sensor's value, a double or any integer. A temperature of 0 or less is none.
fn value(arg: &dyn RefArg, sensor: &str) -> Option<f32> {
    let number = arg.as_f64().or_else(|| arg.as_i64().map(|v| v as f64)).or_else(|| arg.as_u64().map(|v| v as f64))?;
    let temperature = sensor.ends_with("emperature");
    (number.is_finite() && (!temperature || number > 0.0)).then_some(number as f32)
}

/// The cards among these sensors, by number.
fn card_numbers<'a>(sensors: impl Iterator<Item = &'a str>) -> Vec<u32> {
    let mut all: Vec<u32> = sensors.filter_map(|s| s.strip_prefix("gpu/gpu")?.strip_suffix("/name")?.parse().ok()).collect();
    all.sort_unstable();
    all
}

fn card(number: u32, name: &str) -> Card {
    let name = clean(name, NAME);
    let name = if name.is_empty() { format!("GPU {number}") } else { name };
    Card { id: format!("gpu{number}"), name, warm: false }
}

/// Add the values just read, and drop what is not read any more.
fn keep(history: &mut HashMap<String, Vec<Option<f32>>>, sensors: &[String], read: &[(String, Option<f32>)]) {
    history.retain(|id, _| sensors.contains(id));
    for id in sensors {
        let all = history.entry(id.clone()).or_default();
        all.push(read.iter().find(|(r, _)| r == id).and_then(|(_, v)| *v));
        all.drain(..all.len().saturating_sub(KEPT));
    }
}

/// What the screens share. A change wakes everyone that listens.
#[derive(Default)]
pub struct Board {
    reading: Mutex<Reading>,
    listeners: Mutex<Vec<OwnedFd>>,
    /// The thread, once something was wanted, and what it was last told.
    reader: Mutex<(Option<Sender<Want>>, Want)>,
}

pub fn board() -> &'static Board {
    static BOARD: OnceLock<Board> = OnceLock::new();
    BOARD.get_or_init(Board::default)
}

impl Board {
    /// Readable after a change; empty it with [`crate::notify::notices::drain`].
    pub fn listen(&self) -> std::io::Result<OwnedFd> {
        let (wake, poke) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        self.listeners.lock().unwrap().push(poke);
        Ok(wake)
    }

    pub fn look<T>(&self, look: impl FnOnce(&Reading) -> T) -> T {
        look(&self.reading.lock().unwrap())
    }

    fn publish(&self, reading: &Reading) {
        let mut held = self.reading.lock().unwrap();
        if *held == *reading {
            return;
        }
        held.clone_from(reading);
        drop(held);
        self.listeners.lock().unwrap().retain(|poke| rustix::io::write(poke, &[0]) != Err(rustix::io::Errno::PIPE));
    }

    /// Say what the pills show. Nothing is started before something is.
    pub fn want(&'static self, want: Want) {
        let mut reader = self.reader.lock().unwrap();
        if reader.1 == want {
            return;
        }
        reader.1 = want.clone();
        if reader.0.is_none() {
            let (orders, receiver) = channel();
            match std::thread::Builder::new().name("sensors".into()).spawn(move || run(self, receiver)) {
                Ok(_) => reader.0 = Some(orders),
                Err(e) => return eprintln!("smooth-linux: no hardware pills: {e}"),
            }
        }
        if let Some(orders) = &reader.0 {
            let _ = orders.send(want);
        }
    }
}

fn run(board: &Board, orders: Receiver<Want>) {
    // Without anything to show there is no connection at all.
    while let Ok(want) = orders.recv() {
        if !want.any() {
            continue;
        }
        if let Err(e) = session(board, &orders, want) {
            eprintln!("smooth-linux: cannot read the hardware: {e}");
        }
        board.publish(&Reading::default());
    }
}

fn call(method: &str) -> Result<Message, dbus::Error> {
    Message::new_method_call(SERVICE, PATH, SERVICE, method).map_err(|e| dbus::Error::new_failed(&e))
}

fn connect() -> Result<Channel, dbus::Error> {
    let mut bus = Channel::get_private(BusType::Session)?;
    bus.register()?;
    Ok(bus)
}

type Values = Vec<(String, Variant<Box<dyn RefArg>>)>;

/// The values of these sensors, as they are now.
fn data(bus: &Channel, sensors: &[String]) -> Result<Values, dbus::Error> {
    let reply = bus.send_with_reply_and_block(call("sensorData")?.append1(sensors), TIMEOUT)?;
    reply.read1().map_err(|e| dbus::Error::new_failed(&e.to_string()))
}

/// The cards there are. Their names are known without waking them.
fn cards(bus: &Channel) -> Result<Vec<Card>, dbus::Error> {
    let reply = bus.send_with_reply_and_block(call("allSensors")?, TIMEOUT)?;
    let mut ids = Vec::new();
    let mut args = reply.iter_init();
    if let Some(mut entries) = args.recurse(ArgType::Array) {
        while let Some(mut entry) = entries.recurse(ArgType::DictEntry) {
            ids.extend(entry.read::<String>().ok());
            entries.next();
        }
    }
    let numbers = card_numbers(ids.iter().map(String::as_str));
    if numbers.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = numbers.iter().map(|n| format!("gpu/gpu{n}/name")).collect();
    let read = data(bus, &names)?;
    let name = |id: &String| read.iter().find(|(r, _)| r == id).and_then(|(_, v)| v.0.as_str()).unwrap_or_default();
    Ok(numbers.iter().zip(&names).map(|(&n, id)| card(n, name(id))).collect())
}

/// The cards' names, each once, for the settings.
pub fn card_names() -> Vec<String> {
    let mut names: Vec<String> = connect().and_then(|bus| cards(&bus)).unwrap_or_default().into_iter().map(|c| c.name).collect();
    let mut seen = Vec::new();
    names.retain(|n| !seen.contains(n) && { seen.push(n.clone()); true });
    names
}

/// Whether to ask the service again: it is wanted, was not there, and was left alone long enough.
fn ask_again(alive: bool, want: &Want, asked: Instant, now: Instant) -> bool {
    !alive && want.any() && now.duration_since(asked) >= AGAIN
}

fn discover(bus: &Channel, reading: &mut Reading) {
    let found = cards(bus);
    reading.alive = found.is_ok();
    let was = std::mem::take(&mut reading.cards);
    let mut found = found.unwrap_or_default();
    for card in &mut found {
        card.warm = was.iter().any(|w| w.warm && w.id == card.id && w.name == card.name);
    }
    reading.cards = found;
}

/// Read for as long as something is wanted.
fn session(board: &Board, orders: &Receiver<Want>, mut want: Want) -> Result<(), dbus::Error> {
    let bus = connect()?;
    for rule in [
        format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{SERVICE}'"),
        format!("type='signal',sender='{SERVICE}',member='sensorAdded'"),
        format!("type='signal',sender='{SERVICE}',member='sensorRemoved'"),
    ] {
        let add = Message::new_method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "AddMatch").map_err(|e| dbus::Error::new_failed(&e))?;
        bus.send_with_reply_and_block(add.append1(rule), TIMEOUT)?;
    }
    let tell = |method: &str, sensors: &[String]| {
        if !sensors.is_empty()
            && let Err(e) = call(method).and_then(|m| bus.send_with_reply_and_block(m.append1(sensors), TIMEOUT))
        {
            eprintln!("smooth-linux: cannot {method} to the hardware: {e}");
        }
    };
    let mut reading = Reading::default();
    discover(&bus, &mut reading);
    let (mut subscribed, mut probes) = (Vec::<String>::new(), 0);
    let mut due = Instant::now() + EVERY;
    // A change of the service's sensors, to be looked at once they stop coming.
    let mut stale: Option<Instant> = None;
    let mut asked = Instant::now();
    loop {
        loop {
            match orders.try_recv() {
                Ok(new) => want = new,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if !want.any() {
            tell("unsubscribe", &subscribed);
            return Ok(());
        }
        if ask_again(reading.alive, &want, asked, Instant::now()) {
            asked = Instant::now();
            discover(&bus, &mut reading);
        }
        if stale.is_some_and(|at| Instant::now() >= at) {
            stale = None;
            discover(&bus, &mut reading);
            probes = 0;
        }
        let probing = probes < PROBES && needs_probe(&want, &reading.cards);
        let sensors = if reading.alive { wanted(&want, &reading.cards, probing) } else { Vec::new() };
        if sensors != subscribed {
            let only = |a: &[String], b: &[String]| a.iter().filter(|s| !b.contains(s)).cloned().collect::<Vec<_>>();
            tell("subscribe", &only(&sensors, &subscribed));
            tell("unsubscribe", &only(&subscribed, &sensors));
            subscribed = sensors;
            reading.history.retain(|id, _| subscribed.contains(id));
            // The service needs a moment to have a first value.
            due = due.min(Instant::now() + Duration::from_secs(1));
        }
        if Instant::now() >= due {
            due = Instant::now() + EVERY;
            if !subscribed.is_empty() {
                match data(&bus, &subscribed) {
                    Ok(read) => {
                        let read: Vec<_> = read.into_iter().map(|(id, v)| { let v = value(&v.0, &id); (id, v) }).collect();
                        for card in &mut reading.cards {
                            let temperature = card.temperature();
                            card.warm |= read.iter().any(|(id, v)| *id == temperature && v.is_some());
                        }
                        keep(&mut reading.history, &subscribed, &read);
                        probes += u32::from(probing);
                    }
                    Err(e) => eprintln!("smooth-linux: cannot read the hardware: {e}"),
                }
            }
        }
        board.publish(&reading);
        let wait = due.saturating_duration_since(Instant::now()).min(Duration::from_millis(500));
        let Some(message) = bus.blocking_pop_message(wait)? else {
            if !bus.is_connected() {
                return Ok(());
            }
            continue;
        };
        if message.msg_type() != MessageType::Signal {
            continue;
        }
        match message.member().as_deref() {
            Some("NameOwnerChanged") => {
                if let (Some(name), Some(_), Some(owner)) = message.get3::<String, String, String>()
                    && name == SERVICE
                {
                    (reading, subscribed, probes, stale) = (Reading::default(), Vec::new(), 0, None);
                    // Gone, it is only asked again later: that starts it.
                    asked = Instant::now();
                    if !owner.is_empty() {
                        discover(&bus, &mut reading);
                    }
                }
            }
            // Only a card matters: looking again may wake the cards.
            Some("sensorAdded" | "sensorRemoved") if message.get1::<&str>().is_some_and(|s| s.starts_with("gpu/gpu")) => stale = Some(Instant::now() + Duration::from_secs(1)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cards(warm: [bool; 2]) -> Vec<Card> {
        let mut all = vec![card(0, "Big"), card(1, "Small")];
        for (card, warm) in all.iter_mut().zip(warm) {
            card.warm = warm;
        }
        all
    }

    #[test]
    fn a_service_that_is_gone_is_asked_again_only_while_something_is_wanted() {
        let asked = Instant::now();
        let wanted = Want { cpu_usage: true, ..Want::default() };
        assert!(!ask_again(false, &wanted, asked, asked + AGAIN - Duration::from_millis(1)));
        assert!(ask_again(false, &wanted, asked, asked + AGAIN));
        assert!(!ask_again(true, &wanted, asked, asked + AGAIN), "it is there");
        assert!(!ask_again(false, &Want::default(), asked, asked + AGAIN * 3), "both pills off");
    }

    #[test]
    fn a_value_is_a_double_or_any_integer_and_no_temperature_at_zero() {
        let of = |arg: Box<dyn RefArg>| value(&Variant(arg).0, CPU_USAGE);
        let all: [Box<dyn RefArg>; 7] = [Box::new(7.0_f64), Box::new(7_u8), Box::new(7_i16), Box::new(7_u16), Box::new(7_i32), Box::new(7_u32), Box::new(7_u64)];
        assert!(all.into_iter().all(|a| of(a) == Some(7.0)));
        assert_eq!(of(Box::new(7_i64)), Some(7.0));
        assert_eq!(of(Box::new(String::from("7"))), None);
        assert_eq!(of(Box::new(f64::NAN)), None);
        assert_eq!(value(&0_i32, CPU_USAGE), Some(0.0));
        assert_eq!(value(&0_i32, CPU_TEMPERATURE), None);
        assert_eq!(value(&-5.0_f64, "gpu/gpu1/temperature"), None);
        assert_eq!(value(&41_i32, "gpu/gpu1/temperature"), Some(41.0));
    }

    #[test]
    fn the_card_is_the_named_one_or_the_first_with_a_temperature() {
        assert_eq!(chosen(&cards([false, true]), ""), [1]);
        assert_eq!(chosen(&cards([true, true]), ""), [0]);
        assert_eq!(chosen(&cards([false, false]), ""), [0], "none has one");
        assert_eq!(chosen(&cards([true, false]), "Small"), [1]);
        assert_eq!(chosen(&cards([false, true]), "Unplugged"), [1], "gone: automatic");
        assert_eq!(chosen(&cards([false, true]), ALL), [0, 1]);
        assert!(chosen(&[], "").is_empty() && chosen(&[], ALL).is_empty());
    }

    #[test]
    fn only_what_is_shown_is_read() {
        let want = Want { gpu_usage: true, gpu: "Small".into(), ..Default::default() };
        assert_eq!(wanted(&want, &cards([false; 2]), false), ["gpu/gpu1/usage"]);
        assert!(!needs_probe(&want, &cards([false; 2])), "a named card is not looked for");
        assert!(wanted(&Want::default(), &cards([true; 2]), false).is_empty());
        let auto = Want { gpu: String::new(), cpu_temperature: true, ..want };
        assert!(needs_probe(&auto, &cards([false; 2])));
        assert_eq!(wanted(&auto, &cards([false; 2]), true), [CPU_TEMPERATURE, "gpu/gpu0/usage", "gpu/gpu0/temperature", "gpu/gpu1/temperature"]);
        assert_eq!(wanted(&auto, &cards([false, true]), false), [CPU_TEMPERATURE, "gpu/gpu1/usage"]);
        assert!(!needs_probe(&Want { cpu_usage: true, ..Default::default() }, &cards([false; 2])));
    }

    #[test]
    fn cards_come_by_number_with_harmless_names() {
        let ids = ["gpu/all/usage", "gpu/gpu10/name", "gpu/gpu2/name", "gpu/gpu2/usage", "cpu/all/name", "gpu/gpux/name"];
        assert_eq!(card_numbers(ids.into_iter()), [2, 10]);
        assert_eq!(card(0, "A\u{202e}\n\tB ").name, "AB");
        assert_eq!(card(3, "\u{7}").name, "GPU 3");
        assert_eq!(card(0, &"x".repeat(500)).name.len(), NAME);
    }

    #[test]
    fn the_last_thirty_values_are_kept_of_what_is_read() {
        let mut history = HashMap::new();
        let sensors = [CPU_USAGE.to_string()];
        for i in 0..40 {
            keep(&mut history, &sensors, &[(CPU_USAGE.to_string(), Some(i as f32))]);
        }
        assert_eq!((history[CPU_USAGE].len(), history[CPU_USAGE][0], history[CPU_USAGE][29]), (KEPT, Some(10.0), Some(39.0)));
        keep(&mut history, &sensors, &[]);
        assert_eq!(history[CPU_USAGE].last(), Some(&None));
        keep(&mut history, &[], &[]);
        assert!(history.is_empty());
    }
}
