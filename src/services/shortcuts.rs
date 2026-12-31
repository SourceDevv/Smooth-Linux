//! The keys that work anywhere, through KGlobalAccel, so System Settings can change them. One
//! thread for the process listens and hands each press to the shell of the active screen.
use crate::services::media::bus_call;
use crate::services::clipboard;
use crate::screens::{self, Shared};
use crate::pills::systempill::Part;
use crate::Pill;
use dbus::Message;
use dbus::arg::{AppendAll, IterAppend, ReadAll};
use dbus::channel::{BusType, Channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERVICE: &str = "org.kde.kglobalaccel";
const COMPONENT: &str = "smooth-linux";
const TIMEOUT: Duration = Duration::from_secs(2);
/// Qt's key code of the Super key alone, and its modifier.
const SUPER: i32 = 16_777_250;
const META: i32 = 0x1000_0000;
/// `SetPresent` and `IsDefault` of KGlobalAccel's flags.
const PRESENT: u32 = 2;
const DEFAULT: u32 = 8;

/// Component, action, and the friendly name of each.
pub type Id = [String; 4];
/// Key sequences as they travel, each a struct of four keys.
pub type Keys = Vec<(Vec<i32>,)>;
/// `globalShortcutsByKey`: action, its name, component, its name, context, its name, keys, defaults.
type Info = (String, String, String, String, String, String, Vec<i32>, Vec<i32>);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Start,
    /// The Nth app of the taskbar, from 1.
    App(u8),
    System,
    Clock,
    Clipboard,
}

pub const ALL: [Action; 13] = {
    use Action::*;
    [Start, App(1), App(2), App(3), App(4), App(5), App(6), App(7), App(8), App(9), System, Clock, Clipboard]
};

impl Action {
    fn name(self) -> String {
        match self {
            Action::Start => "start".into(),
            Action::App(n) => format!("app-{n}"),
            Action::System => "system".into(),
            Action::Clock => "clock".into(),
            Action::Clipboard => "clipboard".into(),
        }
    }

    fn friendly(self) -> String {
        match self {
            Action::Start => "Start menu".into(),
            Action::App(n) => format!("Taskbar app {n}"),
            Action::System => "Quick settings".into(),
            Action::Clock => "Time panel".into(),
            Action::Clipboard => "Clipboard history".into(),
        }
    }

    /// The key it has by default.
    pub fn key(self) -> i32 {
        match self {
            Action::Start => SUPER,
            Action::App(n) => META | i32::from(b'0' + n),
            Action::System => META | i32::from(b'S'),
            Action::Clock => META | i32::from(b'C'),
            Action::Clipboard => META | i32::from(b'V'),
        }
    }

    pub fn key_name(self) -> String {
        match self {
            Action::Start => "Super".into(),
            Action::App(n) => format!("Meta+{n}"),
            Action::System => "Meta+S".into(),
            Action::Clock => "Meta+C".into(),
            Action::Clipboard => "Meta+V".into(),
        }
    }

    pub fn id(self) -> Id {
        [COMPONENT.into(), self.name(), "Smooth Linux".into(), self.friendly()]
    }

    fn named(name: &str) -> Option<Action> {
        ALL.into_iter().find(|a| a.name() == name)
    }

    /// What goes down a shell's pipe.
    pub fn byte(self) -> u8 {
        match self {
            Action::Start => b'S',
            Action::App(n) => b'0' + n,
            Action::System => b's',
            Action::Clock => b'c',
            Action::Clipboard => b'v',
        }
    }

    pub fn from_byte(byte: u8) -> Option<Action> {
        ALL.into_iter().find(|a| a.byte() == byte)
    }
}

fn sequence(key: i32) -> (Vec<i32>,) {
    (vec![key, 0, 0, 0],)
}

/// The sequences but the one that is `key` alone, and the empty ones.
pub fn without(mut keys: Keys, key: i32) -> Keys {
    keys.retain(|s| *s != sequence(key) && s.0.iter().any(|&k| k != 0));
    keys
}

/// The sequences, with `key` alone among them.
pub fn with(keys: Keys, key: i32) -> Keys {
    let mut keys = without(keys, key);
    keys.push(sequence(key));
    keys
}

/// Who else holds a key, of all those that hold it.
fn others(holders: Vec<Info>) -> Vec<Id> {
    holders.into_iter().filter(|h| h.2 != COMPONENT).map(|h| [h.2, h.0, h.3, h.1]).collect()
}

/// A connection to KGlobalAccel.
pub struct Accel(Channel);

impl Accel {
    pub fn connect() -> Result<Accel, dbus::Error> {
        let mut bus = Channel::get_private(BusType::Session)?;
        bus.register()?;
        Ok(Accel(bus))
    }

    fn call<R: ReadAll>(&self, method: &str, args: impl AppendAll) -> Result<R, dbus::Error> {
        let mut message = Message::new_method_call(SERVICE, "/kglobalaccel", "org.kde.KGlobalAccel", method).map_err(|e| dbus::Error::new_failed(&e))?;
        args.append(&mut IterAppend::new(&mut message));
        self.0.send_with_reply_and_block(message, TIMEOUT)?.read_all()
    }

    /// Those other than the shell that hold `key`.
    pub fn others(&self, key: i32) -> Result<Vec<Id>, dbus::Error> {
        // 0 asks for that sequence and no longer or shorter one.
        let (holders,): (Vec<Info>,) = self.call("globalShortcutsByKey", (sequence(key), (0_i32,)))?;
        Ok(others(holders))
    }

    pub fn keys(&self, id: &Id) -> Result<Keys, dbus::Error> {
        let (keys,): (Keys,) = self.call("shortcutKeys", (&id[..],))?;
        Ok(keys)
    }

    pub fn register(&self, id: &Id) -> Result<(), dbus::Error> {
        self.call("doRegister", (&id[..],))
    }

    /// Set the keys of any action, as System Settings does.
    pub fn assign(&self, id: &Id, keys: Keys) -> Result<(), dbus::Error> {
        self.call("setForeignShortcutKeys", (&id[..], keys))
    }

    /// Say the shell's shortcuts are there. A key the user changed or cleared stays so, and one
    /// that another holds is not asked for.
    fn register_all(&self) -> Result<(), dbus::Error> {
        for action in ALL {
            let (id, key) = (action.id(), action.key());
            self.register(&id)?;
            let active = if self.others(key)?.is_empty() { vec![sequence(key)] } else { Keys::new() };
            let _: (Keys,) = self.call("setShortcutKeys", (&id[..], active, PRESENT))?;
            let _: (Keys,) = self.call("setShortcutKeys", (&id[..], vec![sequence(key)], DEFAULT))?;
        }
        Ok(())
    }

    /// The connector name of the screen KWin takes to be in use.
    fn active_screen(&self) -> Option<String> {
        let call = Message::new_method_call("org.kde.KWin", "/KWin", "org.kde.KWin", "activeOutputName").ok()?;
        self.0.send_with_reply_and_block(call, TIMEOUT).ok()?.get1()
    }
}

fn listen(shared: &Mutex<Shared>) -> Result<(), dbus::Error> {
    let accel = Accel::connect()?;
    for rule in [
        format!("type='signal',interface='org.kde.kglobalaccel.Component',member='globalShortcutPressed',arg0='{COMPONENT}'"),
        format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{SERVICE}'"),
    ] {
        if let Some(call) = bus_call("AddMatch") {
            accel.0.send_with_reply_and_block(call.append1(rule), TIMEOUT)?;
        }
    }
    let register = || {
        if let Err(e) = accel.register_all() {
            eprintln!("smooth-linux: no global shortcuts: {e}");
        }
    };
    register();
    loop {
        while let Some(message) = accel.0.pop_message() {
            match message.member().as_deref() {
                Some("globalShortcutPressed") => {
                    if let (Some(COMPONENT), Some(name)) = message.get2::<&str, &str>()
                        && let Some(action) = Action::named(name)
                    {
                        // The history is one for all screens and has a thread of its own.
                        match action {
                            Action::Clipboard => clipboard::press(),
                            _ => screens::press(shared, accel.active_screen().as_deref(), action.byte()),
                        }
                    }
                }
                // It was started again and knows nothing of us.
                Some("NameOwnerChanged") if message.get3::<&str, &str, &str>().2.is_some_and(|new| !new.is_empty()) => register(),
                _ => {}
            }
        }
        // Sleeps until something arrives.
        accel.0.read_write(None).map_err(|_| dbus::Error::new_failed("the session bus closed"))?;
    }
}

/// Listen for the shortcuts from now on.
pub fn start(shared: Arc<Mutex<Shared>>) {
    let run = move || {
        if let Err(e) = listen(&shared) {
            eprintln!("smooth-linux: no global shortcuts: {e}");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("shortcuts".into()).spawn(run) {
        eprintln!("smooth-linux: no global shortcuts: {e}");
    }
}

/// The entry `app-n` stands for among `len`; the Start icon and the separator are not counted.
fn app_index(n: u8, len: usize) -> Option<usize> {
    usize::from(n).checked_sub(1).filter(|&i| i < len)
}

impl Pill {
    /// Do what a click would.
    pub(crate) fn shortcut(&mut self, action: Action) {
        if self.organize.is_some() {
            return;
        }
        // What a key opens takes the place of a menu or a preview.
        self.menu = None;
        self.preview_dismiss();
        match action {
            Action::Start => self.start_clicked(),
            Action::Clock => self.toggle_panel(),
            // Never sent to a shell.
            Action::Clipboard => {}
            Action::System => self.system_click(Part::Rest),
            Action::App(n) => {
                if let Some(i) = app_index(n, self.apps.len()).filter(|&i| self.launches.opening(&self.apps[i].key).is_none()) {
                    // No click, so no serial to ask a token with.
                    self.activate_app(i, 0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_as_qt_codes_them() {
        assert_eq!(ALL.map(Action::key)[..3], [16_777_250, 0x1000_0031, 0x1000_0032]);
        assert_eq!((Action::App(9).key(), Action::System.key(), Action::Clock.key()), (0x1000_0039, 0x1000_0053, 0x1000_0043));
    }

    #[test]
    fn a_name_and_a_byte_say_which_action() {
        for action in ALL {
            assert_eq!((Action::named(&action.name()), Action::from_byte(action.byte())), (Some(action), Some(action)));
            assert!(![screens::PANEL, screens::TIMER].contains(&action.byte()));
        }
        assert_eq!((Action::named("app-10"), Action::named("app-0")), (None, None));
        // What KGlobalAccel and the user already know stays as it was.
        assert_eq!(ALL.map(Action::name)[9..], ["app-9", "system", "clock", "clipboard"]);
        assert_eq!(ALL.map(Action::byte), *b"S123456789scv");
        assert_eq!((Action::Clipboard.key(), Action::Clipboard.key_name()), (0x1000_0056, "Meta+V".into()));
        assert_eq!((app_index(1, 3), app_index(3, 3), app_index(4, 3), app_index(1, 0)), (Some(0), Some(2), None, None));
    }

    #[test]
    fn one_sequence_goes_and_the_rest_stay() {
        let (alt_f1, meta) = (sequence(0x0900_0030), sequence(SUPER));
        assert_eq!(without(vec![alt_f1.clone(), meta.clone()], SUPER), vec![alt_f1.clone()]);
        assert_eq!(without(vec![meta.clone()], SUPER), Keys::new());
        assert_eq!(with(vec![sequence(0)], SUPER), vec![meta.clone()]);
        assert_eq!(with(vec![meta.clone(), alt_f1.clone()], SUPER), vec![alt_f1, meta]);
    }

    #[test]
    fn only_what_others_hold_is_to_take() {
        let info = |component: &str, action: &str| -> Info {
            (action.into(), "Name".into(), component.into(), "Component".into(), "default".into(), "Default".into(), vec![SUPER], Vec::new())
        };
        let taken = others(vec![info(COMPONENT, "start"), info("plasmashell", "activate application launcher")]);
        assert_eq!(taken, [["plasmashell", "activate application launcher", "Component", "Name"].map(String::from)]);
        assert!(others(vec![info(COMPONENT, "start")]).is_empty());
    }
}
