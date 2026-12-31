//! The phone and other devices of KDE Connect, which is never started from here.

use crate::services::system::clean;
use dbus::arg::{PropMap, RefArg};
use dbus::Message;

pub const KDECONNECT: &str = "org.kde.kdeconnect";
pub const PATH: &str = "/modules/kdeconnect";
const DAEMON: &str = "org.kde.kdeconnect.daemon";
const DEVICE: &str = "org.kde.kdeconnect.device";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Phone {
    pub devices: Vec<Device>,
    /// `kdeconnect-app` is installed.
    pub app: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub reachable: bool,
    pub paired: bool,
    /// We asked it to pair.
    pub requested: bool,
    /// It asks to pair.
    pub asking: bool,
    pub key: String,
    /// Percentage, and whether it is charging.
    pub battery: Option<(u8, bool)>,
    pub ring: bool,
    pub browse: bool,
    pub clipboard: bool,
}

/// What can be asked of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Ring,
    Browse,
    Clipboard,
    Pair,
    Accept,
    Reject,
}

impl Action {
    /// The object under the device, the interface's last part and the method.
    fn target(self) -> (&'static str, &'static str) {
        match self {
            Action::Ring => ("findmyphone", "ring"),
            Action::Browse => ("sftp", "startBrowsing"),
            Action::Clipboard => ("clipboard", "sendClipboard"),
            Action::Pair => ("", "requestPairing"),
            Action::Accept => ("", "acceptPairing"),
            Action::Reject => ("", "cancelPairing"),
        }
    }
}

/// How a device's row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Asking,
    Requested,
    Ready,
    /// Paired, out of reach.
    Away,
    Unpaired,
}

impl Device {
    pub fn row(&self) -> Row {
        match self {
            d if d.asking => Row::Asking,
            d if d.requested => Row::Requested,
            d if d.paired && d.reachable => Row::Ready,
            d if d.paired => Row::Away,
            _ => Row::Unpaired,
        }
    }
}

impl Phone {
    /// The paired device in reach, which the tile is about.
    pub fn connected(&self) -> Option<&Device> {
        self.devices.iter().find(|d| d.paired && d.reachable)
    }
}

/// A method call that does not start the daemon.
fn method(path: &str, interface: &str, member: &str) -> Result<Message, String> {
    let mut message = Message::new_method_call(KDECONNECT, path, interface, member)?;
    message.set_auto_start(false);
    Ok(message)
}

/// The call for an action on the device `id`.
pub fn call(id: &str, action: Action) -> Result<Message, String> {
    let (object, member) = action.target();
    if object.is_empty() {
        method(&format!("{PATH}/devices/{id}"), DEVICE, member)
    } else {
        method(&format!("{PATH}/devices/{id}/{object}"), &format!("{DEVICE}.{object}"), member)
    }
}

/// A property of whatever type that reads as true or false.
fn flag(map: &PropMap, key: &str) -> bool {
    map.get(key).and_then(|v| v.0.as_i64()).is_some_and(|n| n != 0)
}

fn device(id: String, map: &PropMap, plugins: &[String], key: &str, battery: Option<&PropMap>) -> Device {
    let has = |plugin: &str| plugins.iter().any(|p| p == plugin);
    let name = clean(map.get("name").and_then(|v| v.0.as_str()).unwrap_or_default(), 40);
    let battery = battery.and_then(|b| {
        let charge = b.get("charge").and_then(|v| v.0.as_i64()).filter(|c| (0..=100).contains(c))?;
        Some((charge as u8, flag(b, "isCharging")))
    });
    Device {
        id,
        name: if name.is_empty() { "Device".into() } else { name },
        reachable: flag(map, "isReachable"),
        paired: flag(map, "isPaired"),
        requested: flag(map, "isPairRequested"),
        asking: flag(map, "isPairRequestedByPeer"),
        key: clean(key, 80),
        battery,
        ring: has("kdeconnect_findmyphone"),
        browse: has("kdeconnect_sftp"),
        clipboard: has("kdeconnect_clipboard"),
    }
}

/// The devices that are paired or in reach; `None` without the daemon. `ask` makes a call.
pub fn read(ask: impl Fn(Result<Message, String>) -> Option<Message>) -> Option<Phone> {
    let ids: Vec<String> = ask(method(PATH, DAEMON, "devices").map(|m| m.append2(false, false)))?.get1()?;
    let get_all = |path: &str, interface: &str| -> Option<PropMap> { ask(method(path, "org.freedesktop.DBus.Properties", "GetAll").map(|m| m.append1(interface)))?.get1() };
    let mut devices: Vec<Device> = ids
        .into_iter()
        .filter_map(|id| {
            // The object may not be there yet.
            let path = format!("{PATH}/devices/{id}");
            let map = get_all(&path, DEVICE)?;
            if !flag(&map, "isPaired") && !flag(&map, "isReachable") {
                return None;
            }
            let plugins: Vec<String> = ask(method(&path, DEVICE, "loadedPlugins")).and_then(|r| r.get1()).unwrap_or_default();
            let mut key = map.get("verificationKey").and_then(|v| v.0.as_str()).unwrap_or_default().to_string();
            if key.is_empty() && (flag(&map, "isPairRequested") || flag(&map, "isPairRequestedByPeer")) {
                key = ask(method(&path, DEVICE, "verificationKey")).and_then(|r| r.get1()).unwrap_or_default();
            }
            let battery = plugins.iter().any(|p| p == "kdeconnect_battery").then(|| get_all(&format!("{path}/battery"), &format!("{DEVICE}.battery"))).flatten();
            Some(device(id, &map, &plugins, &key, battery.as_ref()))
        })
        .take(8)
        .collect();
    devices.sort_by(|a, b| (!a.asking, !a.reachable, !a.paired, &a.name, &a.id).cmp(&(!b.asking, !b.reachable, !b.paired, &b.name, &b.id)));
    let app = std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("kdeconnect-app").is_file()));
    Some(Phone { devices, app })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::Variant;

    fn map(entries: Vec<(&str, Box<dyn RefArg>)>) -> PropMap {
        entries.into_iter().map(|(k, v)| (k.to_string(), Variant(v))).collect()
    }

    fn of(flags: &[&str]) -> Device {
        let mut props = map(vec![("name", Box::new("Pho\u{7}ne".to_string()))]);
        props.extend(map(flags.iter().map(|&f| (f, Box::new(true) as Box<dyn RefArg>)).collect()));
        device("a".into(), &props, &["kdeconnect_findmyphone".into()], "", None)
    }

    #[test]
    fn a_row_follows_the_state_of_its_device() {
        assert_eq!(of(&["isPaired", "isReachable"]).row(), Row::Ready);
        assert_eq!(of(&["isPaired"]).row(), Row::Away);
        assert_eq!(of(&["isReachable"]).row(), Row::Unpaired);
        assert_eq!(of(&["isReachable", "isPairRequested"]).row(), Row::Requested);
        assert_eq!(of(&["isReachable", "isPairRequestedByPeer"]).row(), Row::Asking);
        let device = of(&[]);
        assert!(device.name == "Phone" && device.ring && !device.browse && !device.clipboard);
    }

    #[test]
    fn a_battery_is_read_loosely_and_an_unknown_one_left_out() {
        let read = |charge: i32| {
            let battery = map(vec![("charge", Box::new(charge)), ("isCharging", Box::new(true))]);
            device("a".into(), &PropMap::new(), &[], "", Some(&battery)).battery
        };
        assert_eq!((read(80), read(-1)), (Some((80, true)), None));
    }
}
