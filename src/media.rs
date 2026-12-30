//! The media player, over MPRIS. Connected only while the panel is open; titles are never logged.
use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant, prop_cast};
use dbus::channel::{BusType, Channel};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;
use std::os::fd::{BorrowedFd, RawFd};
use std::time::{Duration, Instant};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct Player {
    bus: String,
    pub title: String,
    pub artist: String,
    pub art_url: String,
    pub playing: bool,
    pub can_seek: bool,
    track: Option<dbus::Path<'static>>,
    /// Microseconds, as read at `read`.
    position: i64,
    pub length: i64,
    read: Option<Instant>,
}

impl Player {
    /// Where the track is now, in microseconds.
    pub fn position(&self) -> i64 {
        let gone = self.read.filter(|_| self.playing).map_or(0, |at| at.elapsed().as_micros() as i64);
        (self.position + gone).clamp(0, self.length.max(0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Previous,
    PlayPause,
    Next,
    /// Part of the track, 0 to 1.
    Seek(f32),
}

pub struct Media {
    bus: Channel,
    pub player: Option<Player>,
}

impl Media {
    pub fn connect() -> Result<Media, dbus::Error> {
        let mut bus = Channel::get_private(BusType::Session)?;
        bus.register()?;
        bus.set_watch_enabled(true);
        let media = Media { bus, player: None };
        for rule in [
            format!("type='signal',path='{PATH}'"),
            "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0namespace='org.mpris.MediaPlayer2'".to_string(),
        ] {
            if let Some(call) = bus_call("AddMatch") {
                media.bus.send_with_reply_and_block(call.append1(rule), TIMEOUT)?;
            }
        }
        let mut media = media;
        media.refresh();
        Ok(media)
    }

    /// The descriptor that turns readable when a signal arrives.
    pub fn fd(&self) -> BorrowedFd<'_> {
        let fd: RawFd = self.bus.watch().fd;
        // SAFETY: the connection owns this descriptor and outlives the borrow of `self`.
        unsafe { BorrowedFd::borrow_raw(fd) }
    }

    /// Whether the bus is still there; a closed connection stays readable for ever.
    pub fn connected(&self) -> bool {
        self.bus.is_connected()
    }

    /// Take in what arrived; true when the player may look different.
    pub fn dispatch(&mut self) -> bool {
        if self.bus.read_write(Some(Duration::ZERO)).is_err() {
            return self.player.take().is_some();
        }
        let mut changed = false;
        // Reading a player can queue further signals, so go on until none are left, within reason.
        for _ in 0..3 {
            let mut any = false;
            while self.bus.pop_message().is_some() {
                any = true;
            }
            if !any {
                break;
            }
            changed = true;
            self.refresh();
        }
        changed
    }

    /// The one that plays, else the one shown already, else any.
    fn refresh(&mut self) {
        let names: Vec<String> = bus_call("ListNames")
            .and_then(|call| self.bus.send_with_reply_and_block(call, TIMEOUT).ok())
            .and_then(|reply| reply.get1())
            .unwrap_or_default();
        let old = self.player.take().map(|p| p.bus);
        let mut players: Vec<Player> = names.iter().filter(|n| n.starts_with(PREFIX)).take(8).filter_map(|n| self.read(n)).collect();
        players.sort_by_key(|p| (!p.playing, old.as_deref() != Some(p.bus.as_str())));
        self.player = players.into_iter().next();
    }

    fn read(&self, bus: &str) -> Option<Player> {
        let call = Message::new_method_call(bus, PATH, "org.freedesktop.DBus.Properties", "GetAll").ok()?.append1(PLAYER);
        let map: PropMap = self.bus.send_with_reply_and_block(call, TIMEOUT).ok()?.get1()?;
        // As a string however deeply the value is wrapped.
        let text = |map: &PropMap, key: &str| map.get(key).and_then(|v| v.0.as_str()).unwrap_or_default().to_string();
        let number = |map: &PropMap, key: &str| map.get(key).and_then(|v| v.0.as_i64()).unwrap_or(0);
        let mut player = Player {
            bus: bus.to_string(),
            playing: text(&map, "PlaybackStatus") == "Playing",
            can_seek: prop_cast::<bool>(&map, "CanSeek").copied().unwrap_or(false),
            position: number(&map, "Position"),
            read: Some(Instant::now()),
            ..Default::default()
        };
        if let Some(meta) = map.get("Metadata").and_then(|v| properties(&v.0)) {
            player.title = text(&meta, "xesam:title");
            let artists = meta.get("xesam:artist").and_then(|v| v.0.as_iter());
            let artists: Vec<String> = artists.into_iter().flatten().flat_map(strings).collect();
            player.artist = artists.join(", ");
            player.art_url = text(&meta, "mpris:artUrl");
            player.length = number(&meta, "mpris:length");
            let track = meta.get("mpris:trackid").and_then(|v| v.0.as_str()).map(str::to_string);
            player.track = track.and_then(|t| dbus::Path::new(t).ok());
        }
        Some(player)
    }

    pub fn send(&mut self, command: Command) {
        let Some(player) = &self.player else { return };
        let method = match command {
            Command::Previous => "Previous",
            Command::PlayPause => "PlayPause",
            Command::Next => "Next",
            Command::Seek(_) => "SetPosition",
        };
        let Ok(mut call) = Message::new_method_call(&player.bus, PATH, PLAYER, method) else { return };
        if let Command::Seek(part) = command {
            let Some(track) = player.track.clone().filter(|_| player.can_seek && player.length > 0) else { return };
            let to = (f64::from(part.clamp(0.0, 1.0)) * player.length as f64) as i64;
            call = call.append2(track, to);
        }
        // The answer comes as a signal.
        let _ = self.bus.send(call);
        self.bus.flush();
    }
}

pub(crate) fn bus_call(method: &str) -> Option<Message> {
    Message::new_method_call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", method).ok()
}

/// The strings of a value, however deeply it is wrapped.
fn strings(value: &dyn RefArg) -> Vec<String> {
    match value.as_str() {
        Some(s) => vec![s.to_string()],
        None => value.as_iter().into_iter().flatten().flat_map(strings).collect(),
    }
}

/// A dictionary inside a variant.
fn properties(value: &dyn RefArg) -> Option<PropMap> {
    let mut items = value.as_iter()?;
    let first = items.next()?;
    // A variant gives its one value first.
    if first.as_str().is_none() {
        return properties(first);
    }
    let mut map = PropMap::new();
    let mut key = first.as_str()?.to_string();
    loop {
        let value = items.next()?;
        map.insert(key, Variant(value.box_clone()));
        match items.next() {
            Some(next) => key = next.as_str()?.to_string(),
            None => return Some(map),
        }
    }
}

/// The cover, cropped to a square of `side` pixels. Only local files and inline data: nothing is
/// fetched.
pub fn art(url: &str, side: u32) -> Option<Pixmap> {
    let href = if url.starts_with("data:image/") && url.len() < 8_000_000 {
        url.to_string()
    } else {
        let path = percent_decode(url.strip_prefix("file://")?);
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() < 8_000_000)?;
        (meta.len() > 0).then_some(path)?
    };
    let escaped = href.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' width='{side}' height='{side}'><image href=\"{escaped}\" width='{side}' height='{side}' preserveAspectRatio='xMidYMid slice'/></svg>");
    let tree = usvg::Tree::from_data(svg.as_bytes(), &usvg::Options::default(), &Default::default()).ok()?;
    let mut out = Pixmap::new(side, side)?;
    resvg::render(&tree, Transform::identity(), &mut out.as_mut());
    let drawn = out.data().iter().any(|&b| b != 0);
    // The corners are cut to the rounding of the frame it sits in.
    let radius = side as f32 * 10.0 / 84.0;
    for (i, pixel) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let half = side as f32 / 2.0;
        let corner = |v: u32| ((v as f32 + 0.5 - half).abs() - (half - radius)).max(0.0);
        let (x, y) = (corner(i as u32 % side), corner(i as u32 / side));
        let cover = (0.5 + radius - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
        *pixel = pixel.map(|c| (f32::from(c) * cover).round() as u8);
    }
    drawn.then_some(out)
}

pub(crate) fn percent_decode(path: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        let hex = |d: Option<u8>| d.and_then(|d| char::from(d).to_digit(16));
        match (b == b'%').then(|| (hex(bytes.next()), hex(bytes.next()))) {
            Some((Some(high), Some(low))) => out.push((high * 16 + low) as u8),
            _ => out.push(b),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Show a desktop notification.
pub fn notify(summary: &str, body: &str) {
    let send = || -> Result<(), String> {
        let mut bus = Channel::get_private(BusType::Session).map_err(|e| e.to_string())?;
        bus.register().map_err(|e| e.to_string())?;
        let call = Message::new_method_call("org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "Notify")?
            .append3("smooth-linux", 0_u32, "alarm-symbolic")
            .append3(summary, body, Vec::<&str>::new())
            .append2(PropMap::new(), -1_i32);
        bus.send_with_reply_and_block(call, TIMEOUT).map(drop).map_err(|e| e.to_string())
    };
    if let Err(e) = send() {
        eprintln!("smooth-linux: no notification: {e}");
    }
}
