//! USB and removable drives, from UDisks2: which filesystems to show, and how to mount and eject
//! them. Mounting and ejecting may take minutes, so they run on threads of their own.

use crate::services::system::clean;
use dbus::arg::{PropMap, prop_cast};
use dbus::channel::{BusType, Channel};
use dbus::{Message, Path};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

pub const UDISKS: &str = "org.freedesktop.UDisks2";
pub const PATH: &str = "/org/freedesktop/UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const FILESYSTEM: &str = "org.freedesktop.UDisks2.Filesystem";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
/// A slow drive writes out what it holds, and polkit may wait for a password.
const LONG: Duration = Duration::from_secs(600);

pub type Objects = HashMap<Path<'static>, HashMap<String, PropMap>>;

/// A filesystem on a removable or USB drive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drive {
    /// Of its block device; what `open` takes.
    pub id: String,
    /// Of its drive; what `eject` takes.
    pub drive: String,
    pub name: String,
    /// In bytes.
    pub size: u64,
    pub opening: bool,
    pub ejecting: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drives {
    pub list: Vec<Drive>,
    /// How the last thing went: what to say, and whether it is good news.
    pub notice: Option<(String, bool)>,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Unmount(String),
    PowerOff(String),
    Eject(String),
}

fn flag(map: &PropMap, key: &str) -> bool {
    prop_cast::<bool>(map, key).copied().unwrap_or(false)
}

fn string<'a>(map: &'a PropMap, key: &str) -> &'a str {
    map.get(key).and_then(|v| v.0.as_str()).unwrap_or_default()
}

/// Where a filesystem is mounted: `aay`, each NUL-terminated.
fn mounts(map: &PropMap) -> Vec<PathBuf> {
    let points = map.get("MountPoints").and_then(|v| v.0.as_iter()).into_iter().flatten();
    points
        .filter_map(|point| {
            let bytes: Vec<u8> = point.as_iter()?.filter_map(|b| b.as_u64()).map(|b| b as u8).take_while(|&b| b != 0).collect();
            (bytes.first() == Some(&b'/')).then(|| PathBuf::from(OsString::from_vec(bytes)))
        })
        .collect()
}

/// The drive at `path`, if it may be acted on: only a removable or a USB one.
fn external<'a>(objects: &'a Objects, path: &str) -> Option<&'a PropMap> {
    let drive = objects.iter().find(|(p, _)| &***p == path)?.1.get(DRIVE)?;
    (flag(drive, "Removable") || string(drive, "ConnectionBus") == "usb").then_some(drive)
}

/// The filesystems to show. Encrypted drives are left out, and so is what UDisks says to.
pub fn read(objects: &Objects) -> Vec<Drive> {
    let mut list: Vec<Drive> = objects
        .iter()
        .filter_map(|(path, object)| {
            let block = object.get(BLOCK)?;
            object.get(FILESYSTEM)?;
            let drive = string(block, "Drive");
            let unlocked = !matches!(string(block, "CryptoBackingDevice"), "" | "/");
            if flag(block, "HintIgnore") || flag(block, "HintSystem") || unlocked {
                return None;
            }
            let hardware = external(objects, drive)?;
            let label = clean(string(block, "IdLabel"), 40);
            let model = clean(&format!("{} {}", string(hardware, "Vendor"), string(hardware, "Model")), 40);
            let name = [label, model].into_iter().find(|n| !n.is_empty()).unwrap_or_else(|| "Drive".into());
            let size = block.get("Size").and_then(|v| v.0.as_u64()).unwrap_or(0);
            Some(Drive { id: path.to_string(), drive: drive.to_string(), name, size, opening: false, ejecting: false })
        })
        .collect();
    list.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    list
}

/// What ejecting a drive takes: every filesystem on it unmounted, then power off, or else eject.
/// `None` for a drive that is not to be touched.
pub fn plan(objects: &Objects, drive: &str) -> Option<Vec<Step>> {
    let hardware = external(objects, drive)?;
    let mut mounted: Vec<String> = objects
        .iter()
        .filter(|(_, o)| o.get(BLOCK).is_some_and(|b| string(b, "Drive") == drive) && o.get(FILESYSTEM).is_some_and(|f| !mounts(f).is_empty()))
        .map(|(path, _)| path.to_string())
        .collect();
    mounted.sort();
    let mut steps: Vec<Step> = mounted.into_iter().map(Step::Unmount).collect();
    if flag(hardware, "CanPowerOff") {
        steps.push(Step::PowerOff(drive.to_string()));
    } else if flag(hardware, "Ejectable") {
        steps.push(Step::Eject(drive.to_string()));
    }
    Some(steps)
}

/// Why it did not work, in few words.
pub fn wording(name: &str, message: &str) -> &'static str {
    if name.ends_with(".DeviceBusy") || message.contains("busy") {
        "it is in use"
    } else if name.contains(".NotAuthorized") {
        "not authorized"
    } else {
        "it did not work"
    }
}

/// A connection of its own, for one job.
struct Link(Channel);

impl Link {
    fn new() -> Result<Link, &'static str> {
        let open = || -> Result<Channel, dbus::Error> {
            let mut channel = Channel::get_private(BusType::System)?;
            channel.register()?;
            Ok(channel)
        };
        open().map(Link).map_err(|_| "it did not work")
    }

    fn call(&self, path: &str, interface: &str, method: &str) -> Result<Message, &'static str> {
        let call = Message::new_method_call(UDISKS, path, interface, method).map_err(|_| "it did not work")?;
        let failed = |e: dbus::Error| wording(e.name().unwrap_or_default(), e.message().unwrap_or_default());
        // The options, of which none is ever `force`.
        self.0.send_with_reply_and_block(call.append1(PropMap::new()), LONG).map_err(failed)
    }

    fn objects(&self) -> Result<Objects, &'static str> {
        let call = Message::new_method_call(UDISKS, PATH, "org.freedesktop.DBus.ObjectManager", "GetManagedObjects").map_err(|_| "it did not work")?;
        let reply = self.0.send_with_reply_and_block(call, Duration::from_secs(10)).map_err(|_| "it did not work")?;
        reply.get1().ok_or("it did not work")
    }
}

/// Where the filesystem is, mounting it if it is not.
pub fn mount(block: &str) -> Result<PathBuf, &'static str> {
    let link = Link::new()?;
    let objects = link.objects()?;
    // Only what is shown, as it is now.
    if !read(&objects).iter().any(|d| d.id == block) {
        return Err("it is gone");
    }
    let mounted = objects.iter().find(|(p, _)| &***p == block).and_then(|(_, o)| o.get(FILESYSTEM)).map(mounts).unwrap_or_default();
    if let Some(at) = mounted.into_iter().next() {
        return Ok(at);
    }
    let at: Option<String> = link.call(block, FILESYSTEM, "Mount")?.get1();
    at.filter(|at| at.starts_with('/')).map(PathBuf::from).ok_or("it did not work")
}

pub fn eject(drive: &str) -> Result<(), &'static str> {
    let link = Link::new()?;
    for step in plan(&link.objects()?, drive).ok_or("it is gone")? {
        match step {
            Step::Unmount(block) => link.call(&block, FILESYSTEM, "Unmount")?,
            Step::PowerOff(drive) => link.call(&drive, DRIVE, "PowerOff")?,
            Step::Eject(drive) => link.call(&drive, DRIVE, "Eject")?,
        };
    }
    Ok(())
}

/// Show a mounted filesystem in the file manager, and wait for what that starts.
pub fn show(at: PathBuf) {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new("xdg-open");
    command.arg(at).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).process_group(0);
    if let Err(e) = command.status() {
        eprintln!("smooth-linux: cannot run xdg-open: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::{RefArg, Variant};

    fn map(entries: Vec<(&str, Box<dyn RefArg>)>) -> PropMap {
        entries.into_iter().map(|(k, v)| (k.to_string(), Variant(v))).collect()
    }

    fn drive(path: &str, bus: &str, removable: bool, off: bool, eject: bool) -> (Path<'static>, HashMap<String, PropMap>) {
        let props = map(vec![
            ("ConnectionBus", Box::new(bus.to_string())),
            ("Removable", Box::new(removable)),
            ("CanPowerOff", Box::new(off)),
            ("Ejectable", Box::new(eject)),
            ("Vendor", Box::new("Acme".to_string())),
            ("Model", Box::new("Stick\u{202e}".to_string())),
        ]);
        (Path::from(path.to_string()), HashMap::from([(DRIVE.to_string(), props)]))
    }

    fn block(path: &str, drive: &str, label: &str, extra: &str, mounted: &str) -> (Path<'static>, HashMap<String, PropMap>) {
        let props = map(vec![
            ("Drive", Box::new(Path::from(drive.to_string()))),
            ("IdLabel", Box::new(label.to_string())),
            ("Size", Box::new(32_000_000_000_u64)),
            ("HintIgnore", Box::new(extra == "ignore")),
            ("HintSystem", Box::new(extra == "system")),
            ("CryptoBackingDevice", Box::new(Path::from(if extra == "crypt" { "/c" } else { "/" }.to_string()))),
        ]);
        let points: Vec<Vec<u8>> = if mounted.is_empty() { Vec::new() } else { vec![[mounted.as_bytes(), b"\0"].concat()] };
        let filesystem = map(vec![("MountPoints", Box::new(points))]);
        (Path::from(path.to_string()), HashMap::from([(BLOCK.to_string(), props), (FILESYSTEM.to_string(), filesystem)]))
    }

    fn objects() -> Objects {
        HashMap::from([
            drive("/usb", "usb", false, true, true),
            drive("/card", "sdio", true, false, true),
            drive("/internal", "sata", false, true, false),
            block("/b1", "/usb", "Backup", "", "/run/media/u/Backup"),
            block("/b2", "/usb", "", "", ""),
            block("/b3", "/usb", "esp", "ignore", "/boot/x"),
            block("/b4", "/usb", "sys", "system", ""),
            block("/b5", "/usb", "secret", "crypt", ""),
            block("/b6", "/internal", "Data", "", "/data"),
        ])
    }

    #[test]
    fn only_removable_and_usb_filesystems_show_named_by_label_or_model() {
        let shown: Vec<_> = read(&objects()).into_iter().map(|d| (d.id, d.name, d.size)).collect();
        assert_eq!(shown, [("/b2".into(), "Acme Stick".into(), 32_000_000_000), ("/b1".into(), "Backup".into(), 32_000_000_000)]);
    }

    #[test]
    fn ejecting_unmounts_every_filesystem_then_powers_off_or_ejects() {
        let all = objects();
        assert_eq!(plan(&all, "/usb"), Some(vec![Step::Unmount("/b1".into()), Step::Unmount("/b3".into()), Step::PowerOff("/usb".into())]));
        assert_eq!(plan(&all, "/card"), Some(vec![Step::Eject("/card".into())]));
        assert_eq!(plan(&all, "/internal"), None, "never an internal drive");
        assert_eq!(plan(&all, "/gone"), None);
    }

    #[test]
    fn errors_are_said_in_few_words() {
        assert_eq!(wording("org.freedesktop.UDisks2.Error.DeviceBusy", ""), "it is in use");
        assert_eq!(wording("org.freedesktop.UDisks2.Error.Failed", "target is busy"), "it is in use");
        assert_eq!(wording("org.freedesktop.UDisks2.Error.NotAuthorizedDismissed", ""), "not authorized");
        assert_eq!(wording("org.freedesktop.UDisks2.Error.Failed", "x"), "it did not work");
    }
}
