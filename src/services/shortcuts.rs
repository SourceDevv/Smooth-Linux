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
use rustix::event::{EventfdFlags, eventfd};
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERVICE: &str = "org.kde.kglobalaccel";
const COMPONENT: &str = "smooth-linux";
const TIMEOUT: Duration = Duration::from_secs(2);
/// Qt's key code of the Super key alone, and its modifier.
const SUPER: i32 = 16_777_250;
const META: i32 = 0x1000_0000;
const SHIFT: i32 = 0x0200_0000;
const CTRL: i32 = 0x0400_0000;
const ALT: i32 = 0x0800_0000;
const KEYPAD: i32 = 0x2000_0000;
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

    pub fn friendly(self) -> String {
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

/// Keys that type nothing: their Qt code and name.
const NAMED: [(Keysym, i32, &str); 34] = [
    (Keysym::Escape, 0x0100_0000, "Esc"),
    (Keysym::Tab, 0x0100_0001, "Tab"),
    (Keysym::ISO_Left_Tab, 0x0100_0001, "Tab"),
    (Keysym::BackSpace, 0x0100_0003, "Backspace"),
    (Keysym::Return, 0x0100_0004, "Return"),
    (Keysym::KP_Enter, 0x0100_0005, "Enter"),
    (Keysym::Insert, 0x0100_0006, "Ins"),
    (Keysym::Delete, 0x0100_0007, "Del"),
    (Keysym::Pause, 0x0100_0008, "Pause"),
    (Keysym::Print, 0x0100_0009, "Print"),
    (Keysym::Sys_Req, 0x0100_000a, "SysReq"),
    (Keysym::Home, 0x0100_0010, "Home"),
    (Keysym::End, 0x0100_0011, "End"),
    (Keysym::Left, 0x0100_0012, "Left"),
    (Keysym::Up, 0x0100_0013, "Up"),
    (Keysym::Right, 0x0100_0014, "Right"),
    (Keysym::Down, 0x0100_0015, "Down"),
    (Keysym::Page_Up, 0x0100_0016, "PgUp"),
    (Keysym::Page_Down, 0x0100_0017, "PgDown"),
    (Keysym::Menu, 0x0100_0055, "Menu"),
    (Keysym::XF86_AudioLowerVolume, 0x0100_0070, "Volume Down"),
    (Keysym::XF86_AudioMute, 0x0100_0071, "Volume Mute"),
    (Keysym::XF86_AudioRaiseVolume, 0x0100_0072, "Volume Up"),
    (Keysym::XF86_AudioPlay, 0x0100_0080, "Media Play"),
    (Keysym::XF86_AudioStop, 0x0100_0081, "Media Stop"),
    (Keysym::XF86_AudioPrev, 0x0100_0082, "Media Previous"),
    (Keysym::XF86_AudioNext, 0x0100_0083, "Media Next"),
    (Keysym::XF86_AudioPause, 0x0100_0085, "Media Pause"),
    (Keysym::XF86_Mail, 0x0100_00a0, "Launch Mail"),
    (Keysym::XF86_MonBrightnessUp, 0x0100_00b2, "Monitor Brightness Up"),
    (Keysym::XF86_MonBrightnessDown, 0x0100_00b3, "Monitor Brightness Down"),
    (Keysym::XF86_Calculator, 0x0100_00cb, "Calculator"),
    (Keysym::XF86_AudioMicMute, 0x0100_0113, "Microphone Mute"),
    (Keysym::space, 0x20, "Space"),
];
const F1: i32 = 0x0100_0030;

/// The Qt code KGlobalAccel knows the key by, with what is held; none for a key it cannot be.
pub fn code(sym: Keysym, held: &Modifiers) -> Option<i32> {
    let mut shift = held.shift;
    let raw = sym.raw();
    let key = if let Some(named) = NAMED.iter().find(|n| n.0 == sym) {
        named.1
    } else if (Keysym::F1.raw()..=Keysym::F35.raw()).contains(&raw) {
        F1 + (raw - Keysym::F1.raw()) as i32
    } else if (Keysym::KP_0.raw()..=Keysym::KP_9.raw()).contains(&raw) {
        KEYPAD | (i32::from(b'0') + (raw - Keysym::KP_0.raw()) as i32)
    } else {
        let c = sym.key_char().filter(|c| !c.is_control())?;
        // Shift that only chose another symbol is not part of the shortcut, as for Qt.
        shift &= c.is_alphabetic();
        c.to_uppercase().next()? as i32
    };
    let modifiers = [(held.logo, META), (held.ctrl, CTRL), (held.alt, ALT), (shift, SHIFT)];
    Some(modifiers.into_iter().filter(|m| m.0).fold(key, |code, m| code | m.1))
}

/// Whether the shortcut would take a key from typing.
pub fn refused(code: i32) -> bool {
    // Function, system and media keys type nothing.
    let spare = |key| (F1..F1 + 35).contains(&key) || (0x0100_0008..=0x0100_000a).contains(&key) || key == 0x0100_0055 || key >= 0x0100_0060;
    code != SUPER && code & (META | CTRL | ALT) == 0 && !spare(code & !(SHIFT | KEYPAD))
}

/// As System Settings writes it.
pub fn text(code: i32) -> String {
    if code == SUPER {
        return "Super".into();
    }
    let prefix: String = [(META, "Meta+"), (CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+"), (KEYPAD, "Num+")].into_iter().filter(|m| code & m.0 != 0).map(|m| m.1).collect();
    let key = code & !(META | CTRL | ALT | SHIFT | KEYPAD);
    let name = if let Some(named) = NAMED.iter().find(|n| n.1 == key) {
        named.2.to_string()
    } else if (F1..F1 + 35).contains(&key) {
        format!("F{}", key - F1 + 1)
    } else {
        char::from_u32(key as u32).map_or_else(|| format!("{key:#x}"), String::from)
    };
    prefix + &name
}

/// The sequences as shown, the empty ones left out.
pub fn shown(keys: &Keys) -> String {
    let all: Vec<String> = keys.iter().filter_map(|s| s.0.first().filter(|&&k| k != 0).map(|&k| text(k))).collect();
    if all.is_empty() { "None".into() } else { all.join(", ") }
}

/// Who holds a key besides `action`, by name.
fn holder(holders: Vec<Info>, action: Action) -> Option<String> {
    let other = holders.into_iter().find(|h| h.2 != COMPONENT || h.0 != action.name())?;
    // The component first, which stays when a long name is cut.
    Some(if other.2 == COMPONENT { other.1 } else { format!("{}: {}", other.3, other.1) })
}

/// What the settings ask of KGlobalAccel; actions by their place in [`ALL`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ask {
    Read,
    Set(usize, i32),
    /// Every action back to its default, but for keys others hold.
    Reset,
}

/// The keys of every action as they are now, and who holds what was refused.
#[derive(Default)]
pub struct Answer {
    pub keys: Vec<Keys>,
    pub notes: Vec<(usize, String)>,
}

impl Accel {
    fn held(&self, key: i32, action: Action) -> Result<Option<String>, dbus::Error> {
        let (holders,): (Vec<Info>,) = self.call("globalShortcutsByKey", (sequence(key), (0_i32,)))?;
        Ok(holder(holders, action))
    }

    /// Give `action` the key, unless another has it; who, then.
    fn take(&self, action: Action, key: i32) -> Result<Option<String>, dbus::Error> {
        let held = self.held(key, action)?;
        if held.is_none() {
            let id = action.id();
            self.register(&id)?;
            self.assign(&id, vec![sequence(key)])?;
        }
        Ok(held)
    }

    fn reset(&self, notes: &mut Vec<(usize, String)>) -> Result<(), dbus::Error> {
        let mut to_move = Vec::new();
        for (i, action) in ALL.into_iter().enumerate() {
            let old = self.keys(&action.id())?;
            if without(old.clone(), action.key()).is_empty() && old.contains(&sequence(action.key())) {
                continue;
            }
            match self.others(action.key())?.first() {
                Some(other) => notes.push((i, format!("{}: {}", other[2], other[3]))),
                None => to_move.push((i, action, old)),
            }
        }
        // All let go first, as two of ours may have swapped theirs.
        for (_, action, _) in &to_move {
            self.assign(&action.id(), Keys::new())?;
        }
        for (i, action, old) in to_move {
            if let Some(other) = self.take(action, action.key())? {
                notes.push((i, other));
                // It keeps what it had, if that is still free.
                if let Some(&key) = old.first().and_then(|s| s.0.first()).filter(|&&k| k != 0) {
                    self.take(action, key)?;
                }
            }
        }
        Ok(())
    }

    fn answer(&self, ask: Ask) -> Result<Answer, dbus::Error> {
        let mut answer = Answer::default();
        match ask {
            Ask::Read => {}
            Ask::Set(i, key) => answer.notes.extend(self.take(ALL[i], key)?.map(|who| (i, who))),
            Ask::Reset => self.reset(&mut answer.notes)?,
        }
        answer.keys = ALL.iter().map(|a| self.keys(&a.id())).collect::<Result<_, _>>()?;
        Ok(answer)
    }
}

/// A thread that asks, so the window never waits on the bus.
pub struct Editor {
    asks: Option<Sender<Ask>>,
    /// None when KGlobalAccel did not answer.
    answers: Receiver<Option<Answer>>,
    wake: Arc<OwnedFd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Editor {
    pub fn start() -> std::io::Result<Editor> {
        let wake = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?);
        let (asks, asked) = channel();
        let (answered, answers) = channel();
        let ready = wake.clone();
        let thread = std::thread::Builder::new().name("shortcuts".into()).spawn(move || {
            let mut accel = None;
            for ask in asked {
                if accel.is_none() {
                    accel = Accel::connect().ok();
                }
                let answer = accel.as_ref().and_then(|a| a.answer(ask).inspect_err(|e| eprintln!("smooth-linux: shortcuts: {e}")).ok());
                if answered.send(answer).is_ok() {
                    let _ = rustix::io::write(&*ready, &1_u64.to_ne_bytes());
                }
            }
        })?;
        Ok(Editor { asks: Some(asks), answers, wake, thread: Some(thread) })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    pub fn ask(&self, ask: Ask) {
        if let Some(asks) = &self.asks {
            let _ = asks.send(ask);
        }
    }

    pub fn answers(&self) -> impl Iterator<Item = Option<Answer>> {
        let _ = rustix::io::read(&*self.wake, &mut [0_u8; 8]);
        self.answers.try_iter()
    }
}

/// What was asked last is done however the window ends.
impl Drop for Editor {
    fn drop(&mut self) {
        self.asks = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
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
    fn what_is_recorded_is_coded_as_qt_does() {
        let held = |ctrl, alt, shift, logo| Modifiers { ctrl, alt, shift, logo, ..Default::default() };
        let (none, meta, shift) = (held(false, false, false, false), held(false, false, false, true), held(false, false, true, false));
        assert_eq!(code(Keysym::x, &meta), Some(0x1000_0058));
        assert_eq!(code(Keysym::X, &held(false, false, true, true)), Some(0x1200_0058));
        assert_eq!(code(Keysym::_1, &meta), Some(Action::App(1).key()));
        assert_eq!(code(Keysym::exclam, &held(false, false, true, true)), Some(META | 0x21), "the shift is in the symbol");
        assert_eq!(code(Keysym::ntilde, &held(true, true, false, false)), Some(0x0c00_00d1));
        assert_eq!(code(Keysym::F5, &none), Some(0x0100_0034));
        assert_eq!(code(Keysym::ISO_Left_Tab, &shift), Some(0x0300_0001));
        assert_eq!(code(Keysym::XF86_AudioRaiseVolume, &none), Some(0x0100_0072));
        assert_eq!(code(Keysym::KP_1, &meta), Some(0x3000_0031));
        assert_eq!(code(Keysym::Shift_L, &shift), None);
        assert_eq!([SUPER, 0x1000_0058, 0x1e00_0030 | 0x0100_0000].map(text), ["Super", "Meta+X", "Meta+Ctrl+Alt+Shift+F1"]);
        assert_eq!(shown(&vec![(vec![SUPER, 0, 0, 0],), (vec![0x0900_0030, 0, 0, 0],)]), "Super, Alt+F1");
        assert_eq!(shown(&Keys::new()), "None");
    }

    #[test]
    fn bare_keys_that_type_are_refused() {
        let none = Modifiers::default();
        let shift = Modifiers { shift: true, ..none };
        for sym in [Keysym::a, Keysym::_7, Keysym::Return, Keysym::Tab, Keysym::space, Keysym::BackSpace, Keysym::Delete, Keysym::Left] {
            assert!(refused(code(sym, &none).unwrap()), "{sym:?}");
            assert!(refused(code(sym, &shift).unwrap()), "Shift {sym:?}");
            assert!(!refused(code(sym, &Modifiers { ctrl: true, ..none }).unwrap()), "Ctrl {sym:?}");
        }
        for sym in [Keysym::F1, Keysym::F12, Keysym::Print, Keysym::XF86_AudioMute, Keysym::XF86_Calculator] {
            assert!(!refused(code(sym, &none).unwrap()), "{sym:?}");
        }
        assert!(!refused(SUPER));
    }

    #[test]
    fn a_held_key_is_said_by_name() {
        let info = |component: &str, action: &str, friendly: &str| -> Info {
            (action.into(), friendly.into(), component.into(), "Component".into(), "default".into(), "Default".into(), vec![SUPER], Vec::new())
        };
        assert_eq!(holder(vec![info(COMPONENT, "start", "Start menu")], Action::Start), None, "its own");
        assert_eq!(holder(vec![info(COMPONENT, "clock", "Time panel")], Action::Start), Some("Time panel".into()));
        assert_eq!(holder(vec![info("kwin", "Expose", "Present Windows")], Action::Start), Some("Component: Present Windows".into()));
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
