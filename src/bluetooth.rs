//! What BlueZ says of the adapters and the paired devices, and the radio switch of the kernel.
//! The calls are made by the worker in `system.rs`. Names and addresses are never logged.

use dbus::Path;
use dbus::arg::{PropMap, prop_cast};
use std::collections::HashMap;
use std::io::Write;

pub const BLUEZ: &str = "org.bluez";
pub const ADAPTER: &str = "org.bluez.Adapter1";
pub const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";

/// What `GetManagedObjects` answers.
pub type Objects = HashMap<Path<'static>, HashMap<String, PropMap>>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bluetooth {
    pub on: bool,
    /// The paired devices of the adapter, the connected ones first.
    pub devices: Vec<Paired>,
    /// It was asked to turn on and would not.
    pub failed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paired {
    /// What the commands to connect and disconnect take.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub battery: Option<u8>,
    pub connected: bool,
    pub connecting: bool,
    /// The last attempt to connect did not work.
    pub failed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    Headphones,
    Speaker,
    #[default]
    Other,
}

/// The adapter in use, the first powered one or else the first, and what it has. `None` without an
/// adapter.
pub fn read(objects: &Objects) -> Option<(Path<'static>, Bluetooth)> {
    let flag = |map: &PropMap, key: &str| prop_cast::<bool>(map, key).copied().unwrap_or(false);
    let text = |map: &PropMap, key: &str| prop_cast::<String>(map, key).cloned().unwrap_or_default();
    let adapters = objects.iter().filter_map(|(path, o)| Some((path, flag(o.get(ADAPTER)?, "Powered"))));
    let (adapter, on) = adapters.min_by_key(|&(path, on)| (!on, path.to_string()))?;
    let mut devices: Vec<Paired> = objects
        .iter()
        .filter_map(|(path, o)| {
            let map = o.get(DEVICE)?;
            let ours = prop_cast::<Path<'static>>(map, "Adapter") == Some(adapter);
            (ours && flag(map, "Paired")).then(|| Paired {
                id: path.to_string(),
                name: text(map, "Alias"),
                kind: match text(map, "Icon").as_str() {
                    "audio-headphones" | "audio-headset" => Kind::Headphones,
                    "audio-card" | "audio-speakers" => Kind::Speaker,
                    _ => Kind::Other,
                },
                battery: o.get(BATTERY).and_then(|b| prop_cast::<u8>(b, "Percentage")).copied(),
                connected: flag(map, "Connected"),
                connecting: false,
                failed: false,
            })
        })
        .collect();
    devices.sort_by(|a, b| (!a.connected, &a.name, &a.id).cmp(&(!b.connected, &b.name, &b.id)));
    Some((adapter.clone(), Bluetooth { on, devices, failed: false }))
}

/// Lift the software block on every Bluetooth radio, as KDE's bluedevil does: `/dev/rfkill` is
/// open to the user at the desk, so no rights are asked for.
pub fn unblock() -> bool {
    // struct rfkill_event: index, type (2 is Bluetooth), operation (3 changes all), soft, hard.
    let event = [0, 0, 0, 0, 2, 3, 0, 0];
    std::fs::OpenOptions::new().write(true).open("/dev/rfkill").and_then(|mut file| file.write_all(&event)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::{RefArg, Variant};

    fn props(all: Vec<(&str, Box<dyn RefArg>)>) -> PropMap {
        all.into_iter().map(|(key, value)| (key.to_string(), Variant(value))).collect()
    }

    #[test]
    fn reads_the_powered_adapter_and_its_paired_devices() {
        let adapter = |path: &'static str, on: bool| (Path::from(path), HashMap::from([(ADAPTER.to_string(), props(vec![("Powered", Box::new(on))]))]));
        let device = |path: &'static str, of: &'static str, name: &str, icon: &str, paired: bool, connected: bool, battery: Option<u8>| {
            let map = props(vec![
                ("Adapter", Box::new(Path::from(of))),
                ("Alias", Box::new(name.to_string())),
                ("Icon", Box::new(icon.to_string())),
                ("Paired", Box::new(paired)),
                ("Connected", Box::new(connected)),
            ]);
            let mut all = HashMap::from([(DEVICE.to_string(), map)]);
            if let Some(percent) = battery {
                all.insert(BATTERY.to_string(), props(vec![("Percentage", Box::new(percent))]));
            }
            (Path::from(path), all)
        };
        assert_eq!(read(&Objects::new()), None, "no adapter");
        let objects: Objects = [
            adapter("/org/bluez/hci0", false),
            adapter("/org/bluez/hci1", true),
            device("/org/bluez/hci1/a", "/org/bluez/hci1", "Keys", "input-keyboard", true, false, None),
            device("/org/bluez/hci1/b", "/org/bluez/hci1", "Phones", "audio-headset", true, true, Some(80)),
            device("/org/bluez/hci1/c", "/org/bluez/hci1", "Box", "audio-card", true, false, None),
            device("/org/bluez/hci1/d", "/org/bluez/hci1", "Seen", "phone", false, false, None),
            device("/org/bluez/hci0/e", "/org/bluez/hci0", "Elsewhere", "phone", true, false, None),
        ]
        .into_iter()
        .collect();
        let (chosen, bluetooth) = read(&objects).unwrap();
        assert_eq!((&*chosen, bluetooth.on), ("/org/bluez/hci1", true));
        let shown: Vec<_> = bluetooth.devices.iter().map(|d| (d.name.as_str(), d.kind, d.battery, d.connected)).collect();
        assert_eq!(shown, [("Phones", Kind::Headphones, Some(80), true), ("Box", Kind::Speaker, None, false), ("Keys", Kind::Other, None, false)]);
        let off: Objects = [adapter("/org/bluez/hci1", false), adapter("/org/bluez/hci0", false)].into_iter().collect();
        assert_eq!(read(&off).map(|(path, b)| (path.to_string(), b.on)), Some(("/org/bluez/hci0".into(), false)), "else the first");
    }
}
