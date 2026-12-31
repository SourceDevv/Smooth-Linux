//! What Plasma's shell is asked over D-Bus, answered in its place while it is off: the name to
//! take, the calls about the wallpaper, and the file that keeps the choice. The wallpaper thread
//! owns the connection; nothing here touches the bus.
use crate::notify::notifier;
use crate::services::wallpaper::{Wall, readable};
use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::channel::default_reply;
use dbus::strings::ErrorName;
use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

const SHELL: &str = "org.kde.PlasmaShell";
const OSD: &str = "org.kde.osdService";
const IMAGE: &str = "org.kde.image";
const COLOR: &str = "org.kde.color";

/// Whether someone else has the name: Plasma's shell, as far as we care.
pub fn plasma_there(owner: &str, me: &str) -> bool {
    !owner.is_empty() && owner != me
}

#[derive(Debug, PartialEq)]
pub enum Name {
    Request,
    Release,
    Keep,
}

/// What to do about the name. `off` is the mask; `owner` is empty when nobody has it.
pub fn name_step(off: bool, owner: &str, me: &str) -> Name {
    match off {
        true if owner.is_empty() => Name::Request,
        // plasmashell cannot start while another has it.
        false if owner == me => Name::Release,
        _ => Name::Keep,
    }
}

/// What a call asks for.
pub enum Call {
    /// Show this: on the screen of that number, or with none on every screen.
    Set(Option<u32>, Wall),
    Get(u32),
    /// Nothing to do but answer.
    Answer(Option<Message>),
}

pub fn error(message: &Message, name: &str, text: &CStr) -> Option<Message> {
    let name = ErrorName::new(format!("org.freedesktop.DBus.Error.{name}")).ok()?;
    Some(message.error(&name, text))
}

pub fn call(message: &Message) -> Call {
    let (path, interface, member) = (message.path(), message.interface(), message.member());
    let (path, interface, member) = (path.as_deref().unwrap_or(""), interface.as_deref().unwrap_or(""), member.as_deref().unwrap_or(""));
    let bad = |text| Call::Answer(error(message, "InvalidArgs", text));
    if interface == "org.freedesktop.DBus.Introspectable" && member == "Introspect" {
        return Call::Answer(Some(message.method_return().append1(introspection(path))));
    }
    if path == "/org/kde/osdService" && matches!(interface, OSD | "") {
        return Call::Answer(Some(message.method_return()));
    }
    if path == "/PlasmaShell" && matches!(interface, SHELL | "") {
        match member {
            "setWallpaper" => {
                let Ok((plugin, parameters, screen)) = message.read3::<&str, PropMap, u32>() else { return bad(c"Bad arguments") };
                return match wall(plugin, &parameters) {
                    Some(wall) => Call::Set(Some(screen), wall),
                    None => bad(c"Not a picture that can be read, or a colour"),
                };
            }
            "wallpaper" => return message.get1().map_or_else(|| bad(c"Bad arguments"), Call::Get),
            "evaluateScript" => {
                return match message.get1::<&str>().and_then(script).and_then(|image| picture(&image)) {
                    Some(wall) => Call::Set(None, wall),
                    None => Call::Answer(error(message, "NotSupported", c"Only setting a picture as the wallpaper is understood")),
                };
            }
            _ => {}
        }
    }
    Call::Answer(default_reply(message).or_else(|| error(message, "UnknownMethod", c"Unknown method")))
}

fn picture(image: &str) -> Option<Wall> {
    notifier::local_path(image).filter(|path| readable(path)).map(Wall::Picture)
}

/// What the parameters of `setWallpaper` ask to show.
fn wall(plugin: &str, parameters: &PropMap) -> Option<Wall> {
    // A string, or one in a list.
    let text = |key| {
        let value = &parameters.get(key)?.0;
        value.as_str().or_else(|| value.as_iter()?.next()?.as_str())
    };
    match plugin {
        IMAGE => picture(text("Image")?),
        // The settings page sends a structure of one number, 0xAARRGGBB.
        COLOR => text("Color")
            .and_then(color)
            .or_else(|| {
                let [_, r, g, b] = u32::try_from(parameters.get("Color")?.0.as_iter()?.next()?.as_u64()?).ok()?.to_be_bytes();
                Some([r, g, b])
            })
            .map(Wall::Color),
        _ => None,
    }
}

/// `#rrggbb`, `#aarrggbb`, or KDE's `r,g,b`.
fn color(text: &str) -> Option<[u8; 3]> {
    let Some(hex) = text.strip_prefix('#') else {
        return crate::paint::draw::rgb(text).map(|rgb| rgb.map(|v| (v * 255.0).round() as u8));
    };
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let at = |i| u8::from_str_radix(&hex[hex.len() - 6..][i..i + 2], 16).ok();
    Some([at(0)?, at(2)?, at(4)?])
}

/// A JavaScript string at the start of `text`, and what follows it.
fn quoted(text: &str) -> Option<(String, &str)> {
    let text = text.trim_start();
    let mut chars = text.char_indices();
    let quote = chars.next().map(|c| c.1).filter(|c| matches!(c, '\'' | '"'))?;
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?.1),
            c if c == quote => return Some((out, &text[i + 1..])),
            c => out.push(c),
        }
    }
    None
}

/// The picture a script of `plasma-apply-wallpaperimage` or Dolphin sets. No script is run: only
/// this is looked for, and any other script is not understood.
fn script(script: &str) -> Option<String> {
    if !script.contains(IMAGE) || !script.contains("desktops") {
        return None;
    }
    script.split("writeConfig").skip(1).find_map(|after| {
        let (key, rest) = quoted(after.trim_start().strip_prefix('(')?)?;
        let (value, rest) = quoted(rest.trim_start().strip_prefix(',')?)?;
        (key == "Image" && rest.trim_start().starts_with(')')).then_some(value)
    })
}

/// A `file://` URL that `local_path` and Plasma read back as `path`, and that a KConfig line
/// keeps as it is.
pub fn file_url(path: &str) -> String {
    let escaped: String = path
        .chars()
        .map(|c| if matches!(c, '%' | '#' | '?' | '\\' | ' ') || c.is_ascii_control() { format!("%{:02X}", c as u32) } else { c.into() })
        .collect();
    format!("file://{escaped}")
}

/// What `wallpaper()` says about a screen showing `wall`.
pub fn answer(wall: &Wall) -> PropMap {
    let (plugin, key, value) = match wall {
        Wall::Picture(path) => (IMAGE, "Image", file_url(&path.to_string_lossy())),
        Wall::Color([r, g, b]) => (COLOR, "Color", format!("#{r:02x}{g:02x}{b:02x}")),
    };
    [("wallpaperPlugin", plugin.to_string()), (key, value)].into_iter().map(|(k, v)| (k.to_string(), Variant(Box::new(v) as Box<dyn RefArg>))).collect()
}

fn introspection(path: &str) -> String {
    let inside = match path {
        "/" => "<node name=\"PlasmaShell\"/><node name=\"org\"/>",
        "/org" => "<node name=\"kde\"/>",
        "/org/kde" => "<node name=\"osdService\"/>",
        "/org/kde/osdService" => "<interface name=\"org.kde.osdService\"/>",
        "/PlasmaShell" => {
            "<interface name=\"org.kde.PlasmaShell\">\
<method name=\"evaluateScript\"><arg name=\"script\" type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"out\"/></method>\
<method name=\"wallpaper\"><arg name=\"screenNum\" type=\"u\" direction=\"in\"/><arg type=\"a{sv}\" direction=\"out\"/></method>\
<method name=\"setWallpaper\"><arg name=\"wallpaperPlugin\" type=\"s\" direction=\"in\"/><arg name=\"parameters\" type=\"a{sv}\" direction=\"in\"/><arg name=\"screenNum\" type=\"u\" direction=\"in\"/></method>\
<signal name=\"wallpaperChanged\"><arg name=\"screenNum\" type=\"u\"/></signal>\
</interface>"
        }
        _ => "",
    };
    format!("<node>{inside}</node>")
}

/// The user's choice: a picture for all screens, and what single screens show instead.
#[derive(Debug, Default, PartialEq)]
pub struct Chosen {
    pub all: Option<PathBuf>,
    /// By connector name.
    pub screens: BTreeMap<String, Wall>,
}

impl Chosen {
    /// A first line that is a path, then `<connector> <path or #rrggbb>`. Paths are bytes.
    pub fn read(file: &[u8]) -> Chosen {
        let mut chosen = Chosen::default();
        let path = |bytes: &[u8]| bytes.starts_with(b"/").then(|| PathBuf::from(OsStr::from_bytes(bytes)));
        for (i, line) in file.split(|&b| b == b'\n').enumerate() {
            if i == 0 && line.starts_with(b"/") {
                chosen.all = path(line);
                continue;
            }
            let Some(space) = line.iter().position(|&b| b == b' ') else { continue };
            let (name, value) = (&line[..space], &line[space + 1..]);
            let wall = match value.first() {
                Some(b'#') => std::str::from_utf8(value).ok().and_then(color).map(Wall::Color),
                _ => path(value).map(Wall::Picture),
            };
            if let (Ok(name), Some(wall)) = (std::str::from_utf8(name), wall) {
                chosen.screens.insert(name.into(), wall);
            }
        }
        chosen
    }

    pub fn write(&self) -> Vec<u8> {
        let mut lines: Vec<Vec<u8>> = self.all.iter().map(|p| p.as_os_str().as_bytes().to_vec()).collect();
        for (name, wall) in &self.screens {
            let value = match wall {
                Wall::Picture(path) => path.as_os_str().as_bytes().to_vec(),
                Wall::Color([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}").into_bytes(),
            };
            lines.push([name.as_bytes(), b" ", &value].concat());
        }
        lines.join(&b'\n')
    }

    /// What the user chose for that screen, if anything.
    pub fn wall(&self, name: Option<&str>) -> Option<Wall> {
        name.and_then(|n| self.screens.get(n).cloned()).or_else(|| self.all.clone().map(Wall::Picture))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn shell(path: &str, interface: &str, member: &str) -> Message {
        let mut message = Message::new_method_call("org.kde.plasmashell", path, interface, member).unwrap();
        message.set_serial(1);
        message
    }

    fn set(plugin: &str, key: &str, value: impl RefArg + 'static) -> Message {
        let parameters = PropMap::from([(key.to_string(), Variant(Box::new(value) as Box<dyn RefArg>))]);
        shell("/PlasmaShell", SHELL, "setWallpaper").append3(plugin, parameters, 1_u32)
    }

    /// The error a call is refused with.
    fn refused(message: &Message) -> String {
        match call(message) {
            Call::Answer(Some(mut reply)) => reply.as_result().err().and_then(|e| e.name().map(String::from)).unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn png(dir: &Path, name: &str) -> PathBuf {
        let file = dir.join(name);
        let mut picture = resvg::tiny_skia::Pixmap::new(2, 2).unwrap();
        picture.fill(resvg::tiny_skia::Color::WHITE);
        fs::write(&file, picture.encode_png().unwrap()).unwrap();
        file
    }

    #[test]
    fn the_name_is_taken_only_with_plasma_off_and_let_go_with_it_on() {
        assert_eq!(name_step(true, "", ":1.1"), Name::Request);
        assert_eq!(name_step(true, ":1.2", ":1.1"), Name::Keep, "plasmashell is still leaving");
        assert_eq!(name_step(true, ":1.1", ":1.1"), Name::Keep);
        assert_eq!(name_step(false, ":1.1", ":1.1"), Name::Release);
        assert_eq!(name_step(false, "", ":1.1"), Name::Keep);
        assert_eq!(name_step(false, ":1.2", ":1.1"), Name::Keep);
    }

    #[test]
    fn our_own_name_is_not_plasmas_shell() {
        assert!(!plasma_there(":1.1", ":1.1"));
        assert!(!plasma_there("", ":1.1"));
        assert!(plasma_there(":1.2", ":1.1"));
    }

    #[test]
    fn set_wallpaper_takes_a_readable_picture_or_a_colour() {
        let dir = crate::launcher::pins::scratch("plasmaname-set");
        let file = png(&dir, "a b.png");
        let url = format!("file://{}", file.display().to_string().replace(' ', "%20"));
        for image in [file.display().to_string(), url.clone()] {
            assert!(matches!(call(&set(IMAGE, "Image", image)), Call::Set(Some(1), Wall::Picture(p)) if p == file));
        }
        assert!(matches!(call(&set(IMAGE, "Image", vec![url])), Call::Set(Some(1), Wall::Picture(p)) if p == file));
        for color in ["#0a141e", "#ff0a141e", "10,20,30"] {
            assert!(matches!(call(&set(COLOR, "Color", color.to_string())), Call::Set(Some(1), Wall::Color([10, 20, 30]))), "{color}");
        }
        let number = |n: u32| std::collections::VecDeque::from([Box::new(n) as Box<dyn RefArg>]);
        assert!(matches!(call(&set(COLOR, "Color", number(0xff0a_141e))), Call::Set(Some(1), Wall::Color([10, 20, 30]))));
        let invalid = "org.freedesktop.DBus.Error.InvalidArgs";
        fs::write(dir.join("not.png"), "text").unwrap();
        assert_eq!(refused(&set(IMAGE, "Image", dir.join("not.png").display().to_string())), invalid);
        assert_eq!(refused(&set(IMAGE, "Image", "relative.png".to_string())), invalid);
        assert_eq!(refused(&set("org.kde.slideshow", "Image", file.display().to_string())), invalid);
        assert_eq!(refused(&set(COLOR, "Color", "#zzzzzz".to_string())), invalid);
        assert_eq!(refused(&shell("/PlasmaShell", SHELL, "setWallpaper")), invalid);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_two_known_scripts_are_understood_and_none_is_run() {
        let apply = "for (var key in desktops()) {var d = desktops()[key];d.wallpaperPlugin = 'org.kde.image';d.currentConfigGroup = ['Wallpaper', 'org.kde.image', 'General'];d.writeConfig('Image', 'file:///p/a \"b\".png');d.writeConfig('FillMode', 2);}";
        assert_eq!(script(apply).as_deref(), Some("file:///p/a \"b\".png"));
        let dolphin = "const allDesktops = desktopsForActivity(currentActivity()); for (i=0; i<allDesktops.length; i++) {    d = allDesktops[i];    d.wallpaperPlugin = \"org.kde.image\";    d.currentConfigGroup = Array(\"Wallpaper\", \"org.kde.image\", \"General\");    d.writeConfig(\"Image\", \"file:///p/it's \\\"x\\\".png\")}";
        assert_eq!(script(dolphin).as_deref(), Some("file:///p/it's \"x\".png"));
        for unknown in [
            "panels().forEach(function (p) { p.remove(); });",
            "desktops()[0].writeConfig('Image', '/p.png')",
            "desktops() 'org.kde.image' writeConfig('FillMode', '2')",
            "desktops() 'org.kde.image' writeConfig('Image', path)",
            "desktops() 'org.kde.image' writeConfig('Image', 'a' + b)",
            "desktops() 'org.kde.image' writeConfig('Image', 'open",
        ] {
            assert_eq!(script(unknown), None, "{unknown}");
        }
        let dir = crate::launcher::pins::scratch("plasmaname-script");
        let file = png(&dir, "a.png");
        let evaluate = |script: String| shell("/PlasmaShell", SHELL, "evaluateScript").append1(script);
        assert!(matches!(call(&evaluate(apply.replace("/p/a \"b\".png", &file.display().to_string()))), Call::Set(None, Wall::Picture(p)) if p == file));
        for bad in [apply.to_string(), "print(1)".to_string()] {
            assert_eq!(refused(&evaluate(bad)), "org.freedesktop.DBus.Error.NotSupported");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wallpaper_says_what_a_screen_shows() {
        let text = |map: &PropMap, key: &str| map[key].0.as_str().unwrap().to_string();
        let picture = answer(&Wall::Picture("/p/100%25.png".into()));
        assert_eq!((text(&picture, "wallpaperPlugin"), text(&picture, "Image")), (IMAGE.into(), "file:///p/100%2525.png".into()));
        assert_eq!(notifier::local_path(&text(&picture, "Image")), Some("/p/100%25.png".into()));
        let plain = answer(&Wall::Color([10, 20, 30]));
        assert_eq!((text(&plain, "wallpaperPlugin"), text(&plain, "Color")), (COLOR.into(), "#0a141e".into()));
        let asked = shell("/PlasmaShell", SHELL, "wallpaper").append1(3_u32);
        assert!(matches!(call(&asked), Call::Get(3)));
    }

    #[test]
    fn the_indicators_calls_get_an_empty_answer_and_others_an_error() {
        let Call::Answer(Some(reply)) = call(&shell("/org/kde/osdService", OSD, "volumeChanged").append1(50)) else { panic!("no answer") };
        assert_eq!(reply.msg_type(), dbus::MessageType::MethodReturn);
        assert!(reply.get_items().is_empty());
        assert_eq!(refused(&shell("/PlasmaShell", SHELL, "toggleDashboard")), "org.freedesktop.DBus.Error.UnknownMethod");
        let Call::Answer(Some(xml)) = call(&shell("/PlasmaShell", "org.freedesktop.DBus.Introspectable", "Introspect")) else { panic!("no answer") };
        assert!(xml.get1::<&str>().unwrap().contains("setWallpaper"));
    }

    #[test]
    fn the_old_file_is_still_all_screens() {
        let chosen = Chosen::read(b"/p/my picture.png");
        assert_eq!(chosen, Chosen { all: Some("/p/my picture.png".into()), ..Chosen::default() });
        assert_eq!(chosen.write(), b"/p/my picture.png");
        assert_eq!(Chosen::read(b""), Chosen::default());
    }

    #[test]
    fn a_screens_own_line_wins_and_both_of_two_are_kept() {
        let mut chosen = Chosen::read(b"/all.png");
        chosen.screens.insert("DP-1".into(), Wall::Picture("/one two.png".into()));
        chosen.screens.insert("HDMI-A-1".into(), Wall::Color([10, 20, 30]));
        let file = chosen.write();
        assert_eq!(file, b"/all.png\nDP-1 /one two.png\nHDMI-A-1 #0a141e");
        assert_eq!(Chosen::read(&file), chosen);
        assert_eq!(chosen.wall(Some("DP-1")), Some(Wall::Picture("/one two.png".into())));
        assert_eq!(chosen.wall(Some("DP-2")), Some(Wall::Picture("/all.png".into())));
        assert_eq!(chosen.wall(None), Some(Wall::Picture("/all.png".into())));
        let only = Chosen::read(b"DP-1 /one.png");
        assert_eq!((only.all.as_ref(), only.wall(Some("DP-2"))), (None, None));
    }
}
