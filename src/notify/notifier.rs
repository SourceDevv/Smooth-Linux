//! The notification server: `org.freedesktop.Notifications`, the portal backend for sandboxed
//! apps and, in `jobs`, the file jobs. A thread of its own on a connection of its own keeps
//! `notices::board()` up to date. Everything read from the bus comes from other programs: it is
//! bounded, and the text of a notification is never logged.

use crate::launcher::apps::Catalog;
use crate::config;
use crate::notify::jobs::{self, Job};
use crate::services::media::{bus_call, percent_decode};
use crate::notify::notices::{self, KEPT, Leave, Notice, Reply, State};
use crate::services::tray::{entity, entries, values};
use crate::{paint::icons, launcher::pins, paint::theme};
use dbus::arg::{ArgType, Iter, PropMap, RefArg, Variant};
use dbus::channel::{BusType, Channel, default_reply};
use dbus::strings::{BusName, ErrorName};
use dbus::{Message, MessageType};
use resvg::tiny_skia::{FilterQuality, IntSize, Pixmap, PixmapPaint, Transform};
use resvg::usvg;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::HashMap;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const DBUS: &str = "org.freedesktop.DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const PORTAL: &str = "org.freedesktop.impl.portal.Notification";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// Who may use the portal interface.
const FRONTEND: &str = "org.freedesktop.portal.Desktop";
const NAMES: [&str; 4] = [NOTIFICATIONS, "org.kde.JobViewServer", "org.kde.kuiserver", "org.freedesktop.impl.portal.desktop.plasmanotify"];

const TITLE: usize = 200;
const BODY: usize = 2000;
const LABEL: usize = 60;
const APP: usize = 80;
const ACTIONS: usize = 8;
/// Longer keys of actions are not ones an app would use.
const KEY: usize = 500;
const PER_SENDER: usize = 20;
pub const ICON: u32 = 96;
const PICTURE: u32 = 768;
/// A raster up to this wide, and about square, is a face.
const FACE: u32 = 128;
const SIDE: u32 = 4096;
const FILE_LIMIT: u64 = 20 << 20;

// ---- What is kept of each notice beside what is shown ----

pub struct Portal {
    app: String,
    id: String,
    /// The default action and its target.
    default: Option<(String, Option<Box<dyn RefArg>>)>,
    /// Of the buttons, keyed "0", "1" and so on.
    buttons: Vec<(String, Option<Box<dyn RefArg>>)>,
}

pub enum Kind {
    App,
    Portal(Portal),
    /// A job's, with the folder it left its files in once done.
    Job(Option<PathBuf>),
}

pub struct Note {
    /// The sender's connection; empty once it left or was told the notice is closed.
    pub from: String,
    pub desktop: Option<PathBuf>,
    /// Using an action does not close it.
    pub resident: bool,
    /// The app has a default action.
    pub default: bool,
    pub kind: Kind,
}

/// A notification as it came in, before it has an id.
struct Post {
    replaces: u32,
    notice: Notice,
    note: Note,
}

pub struct Server {
    pub notes: HashMap<u32, Note>,
    pub jobs: Vec<Job>,
    /// Who asked for quiet, by cookie.
    cookies: HashMap<u32, String>,
    cookie: u32,
    next: u32,
    serial: u64,
    /// What `Inhibited` last said.
    inhibited: bool,
    /// The connection of the portal's front.
    portal: Option<String>,
    pub catalog: Option<Catalog>,
    quiet_file: Option<PathBuf>,
    /// To be sent, and to be run with their activation token.
    send: Vec<Message>,
    run: Vec<(Command, Option<String>)>,
}

pub fn unix_time() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Server {
    /// `seed` differs between runs, so a restarted shell does not answer for old ids.
    pub fn new(seed: u32) -> Server {
        Server {
            notes: HashMap::new(),
            jobs: Vec::new(),
            cookies: HashMap::new(),
            cookie: 0,
            next: seed & 0x3fff_ffff,
            serial: 0,
            inhibited: false,
            portal: None,
            catalog: None,
            quiet_file: None,
            send: Vec::new(),
            run: Vec::new(),
        }
    }

    pub fn id(&mut self, state: &State) -> u32 {
        loop {
            self.next = self.next.wrapping_add(1);
            if self.next != 0 && state.find(self.next).is_none() {
                return self.next;
            }
        }
    }

    pub fn serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    fn quietened(state: &State) -> bool {
        state.quiet || state.hushed
    }

    /// Take down the popups that show, if there is to be quiet.
    fn hush(state: &mut State) {
        if Self::quietened(state) {
            for notice in state.list.iter_mut().filter(|n| n.popup && !n.urgent) {
                let notice = Arc::make_mut(notice);
                (notice.popup, notice.missed) = (false, notice.progress.is_none());
            }
        }
    }

    /// Put a notice in front, popping up unless it is to be quiet, and drop what is too much.
    pub fn show(&mut self, state: &mut State, mut notice: Notice, note: Note) {
        if Self::quietened(state) && !notice.urgent {
            // A running job is not missed: it is there to be looked at.
            (notice.popup, notice.missed) = (false, notice.progress.is_none());
        }
        let id = notice.id;
        state.list.retain(|n| n.id != id);
        state.list.insert(0, Arc::new(notice));
        self.notes.insert(id, note);
        self.trim(state);
    }

    fn trim(&mut self, state: &mut State) {
        let sender = |note: &Note| match &note.kind {
            Kind::Portal(portal) => portal.app.clone(),
            _ => note.from.clone(),
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut over = Vec::new();
        for (i, notice) in state.list.iter().enumerate() {
            let count = self.notes.get(&notice.id).map(sender).filter(|s| !s.is_empty()).map_or(0, |s| {
                let count = counts.entry(s).or_default();
                *count += 1;
                *count
            });
            if notice.progress.is_none() && (count > PER_SENDER || i >= KEPT) {
                over.push(notice.id);
            }
        }
        for id in over {
            self.close(state, id, 4);
        }
    }

    fn post(&mut self, state: &mut State, mut post: Post) -> u32 {
        let group = &post.notice.group;
        let same = |id: &u32, note: &Note| match (&note.kind, &post.note.kind) {
            (Kind::Portal(old), Kind::Portal(new)) => old.app == new.app && old.id == new.id,
            (Kind::App, Kind::App) => {
                *id == post.replaces && (note.from == post.note.from || state.find(*id).is_some_and(|n| n.group == *group))
            }
            _ => false,
        };
        let old = self.notes.iter().find(|(id, note)| same(id, note)).map(|(&id, _)| id);
        post.notice.id = old.unwrap_or_else(|| self.id(state));
        post.notice.serial = self.serial();
        let id = post.notice.id;
        self.show(state, post.notice, post.note);
        id
    }

    pub fn signal<A: dbus::arg::AppendAll>(&mut self, path: &str, interface: &str, member: &str, to: &str, args: A) {
        // Only the one it is about; nobody at all once it left.
        let (Ok(mut signal), Ok(to)) = (Message::new_signal(path, interface, member), BusName::new(to)) else { return };
        signal.set_destination(Some(to));
        args.append(&mut dbus::arg::IterAppend::new(&mut signal));
        self.send.push(signal);
    }

    fn closed(&mut self, id: u32, note: &Note, reason: u32) {
        if matches!(note.kind, Kind::App) {
            self.signal(PATH, NOTIFICATIONS, "NotificationClosed", &note.from, (id, reason));
        }
    }

    pub fn close(&mut self, state: &mut State, id: u32, reason: u32) {
        state.list.retain(|n| n.id != id);
        if let Some(note) = self.notes.remove(&id) {
            self.closed(id, &note, reason);
        }
    }

    fn update(state: &mut State, id: u32, change: impl FnOnce(&mut Notice)) {
        if let Some(notice) = state.list.iter_mut().find(|n| n.id == id) {
            change(Arc::make_mut(notice));
        }
    }

    fn command(&mut self, state: &mut State, command: notices::Command) {
        use notices::Command as C;
        match command {
            C::Expired(id) => self.expired(state, id),
            C::Close(id) => match state.find(id) {
                Some(n) if n.progress.is_some() => Self::update(state, id, |n| n.popup = false),
                Some(_) => self.close(state, id, 2),
                None => {}
            },
            C::Open(id, token) => self.act(state, id, None, token),
            C::Press(id, key, token) => self.act(state, id, Some(key), token),
            C::Reply(id, text) => {
                let Some(note) = self.notes.get(&id).filter(|_| state.find(id).is_some_and(|n| n.reply.is_some())) else { return };
                let (from, resident) = (note.from.clone(), note.resident);
                self.signal(PATH, NOTIFICATIONS, "NotificationReplied", &from, (id, text));
                if !resident {
                    self.close(state, id, 2);
                }
            }
            C::Pause(id, pause) => self.ask_job(id, if pause { "suspendRequested" } else { "resumeRequested" }),
            C::Cancel(id) => self.ask_job(id, "cancelRequested"),
            C::Clear => {
                let ids: Vec<u32> = state.list.iter().filter(|n| n.progress.is_none()).map(|n| n.id).collect();
                for id in ids {
                    self.close(state, id, 2);
                }
            }
            C::Quiet(quiet) => {
                state.quiet = quiet;
                Self::hush(state);
                if let Some(file) = &self.quiet_file {
                    let saved = match quiet {
                        true => file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(file, "")),
                        false => std::fs::remove_file(file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
                    };
                    if let Err(e) = saved {
                        eprintln!("smooth-linux: cannot remember do not disturb: {e}");
                    }
                }
            }
            C::Seen => {
                for notice in state.list.iter_mut().filter(|n| n.missed) {
                    Arc::make_mut(notice).missed = false;
                }
            }
        }
    }

    fn expired(&mut self, state: &mut State, id: u32) {
        let Some(notice) = state.find(id).filter(|n| n.popup) else { return };
        let (own_time, transient) = (matches!(notice.leave, Leave::After(_)), notice.transient);
        let running = notice.progress.is_some();
        Self::update(state, id, |n| (n.popup, n.missed) = (false, !running));
        if transient {
            self.close(state, id, 1);
        } else if own_time && let Some(mut note) = self.notes.remove(&id) {
            self.closed(id, &note, 1);
            // Closed for the app: it hears no more of it.
            if matches!(note.kind, Kind::App) {
                (note.from, note.default) = (String::new(), false);
                Self::update(state, id, |n| {
                    n.buttons.clear();
                    (n.opens, n.reply) = (false, None);
                });
            }
            self.notes.insert(id, note);
        }
    }

    /// A click on the card (no key) or on a button of it.
    fn act(&mut self, state: &mut State, id: u32, key: Option<String>, token: Option<String>) {
        let (Some(notice), Some(note)) = (state.find(id), self.notes.get(&id)) else { return };
        let known = match &key {
            Some(key) => notice.buttons.iter().any(|b| b.0 == *key),
            None => notice.opens,
        };
        if !known {
            return;
        }
        let launch = note.desktop.clone().filter(|_| key.is_none() && !note.default);
        let resident = note.resident;
        match &note.kind {
            Kind::Job(folder) => {
                if let Some(folder) = folder {
                    let mut open = Command::new("xdg-open");
                    open.arg(folder);
                    self.run.push((open, token));
                }
                return self.close(state, id, 2);
            }
            _ if launch.is_some() => {
                let mut open = Command::new("kioclient");
                open.arg("exec").args(launch);
                self.run.push((open, token));
            }
            Kind::App => {
                let from = note.from.clone();
                if let Some(token) = token {
                    self.signal(PATH, NOTIFICATIONS, "ActivationToken", &from, (id, token.replace('\0', "")));
                }
                self.signal(PATH, NOTIFICATIONS, "ActionInvoked", &from, (id, key.unwrap_or_else(|| "default".into())));
            }
            Kind::Portal(portal) => {
                let action = match &key {
                    Some(key) => key.parse::<usize>().ok().and_then(|i| portal.buttons.get(i)),
                    None => portal.default.as_ref(),
                };
                let Some((action, target)) = action else { return };
                let mut parameter: Vec<Variant<Box<dyn RefArg>>> = target.iter().map(|t| Variant(t.box_clone())).collect();
                if let Some(token) = token {
                    let data = PropMap::from([("activation-token".to_string(), Variant(Box::new(token.replace('\0', "")) as Box<dyn RefArg>))]);
                    parameter.push(Variant(Box::new(data)));
                }
                let (app, own, action, from) = (portal.app.clone(), portal.id.clone(), action.clone(), note.from.clone());
                self.signal(PORTAL_PATH, PORTAL, "ActionInvoked", &from, (app, own, action, parameter));
            }
        }
        if !resident {
            self.close(state, id, 2);
        }
    }

    /// A connection left the bus.
    fn left(&mut self, state: &mut State, name: &str) {
        self.cookies.retain(|_, owner| owner != name);
        state.hushed = !self.cookies.is_empty();
        self.drop_jobs(state, name);
        for (&id, note) in self.notes.iter_mut().filter(|(_, n)| n.from == name) {
            (note.from, note.default) = (String::new(), false);
            let opens = note.desktop.is_some();
            Self::update(state, id, |n| {
                n.buttons.clear();
                (n.opens, n.reply) = (opens, None);
            });
        }
    }

    fn knows(&self, name: &str) -> bool {
        self.cookies.values().any(|o| o == name) || self.notes.values().any(|n| n.from == name) || self.jobs.iter().any(|j| j.owner == name)
    }

    /// Say so when `Inhibited` changed.
    fn settle(&mut self, state: &State) {
        let now = Self::quietened(state);
        if now != self.inhibited {
            self.inhibited = now;
            let changed = PropMap::from([("Inhibited".to_string(), Variant(Box::new(now) as Box<dyn RefArg>))]);
            if let Ok(signal) = Message::new_signal(PATH, PROPERTIES, "PropertiesChanged") {
                self.send.push(signal.append3(NOTIFICATIONS, changed, Vec::<String>::new()));
            }
        }
    }

    pub fn change<T>(&mut self, change: impl FnOnce(&mut Server, &mut State) -> T) -> T {
        notices::board().change(|state| {
            let done = change(self, state);
            self.settle(state);
            done
        })
    }

    // ---- What apps send ----

    /// What a desktop entry says, by its id.
    pub fn entry(&self, id: &str) -> (Option<PathBuf>, Option<String>, Option<String>) {
        let id = id.strip_suffix(".desktop").unwrap_or(id);
        let path = self.catalog.as_ref().and_then(|c| c.find(id, id));
        let value = |key| path.as_deref().and_then(|p| pins::desktop_value(p, key));
        let (name, icon) = (value("Name"), value("Icon"));
        (path, name, icon)
    }

    /// The picture of an icon name, a path or a `file://` URL, at icon size. Nothing is fetched.
    pub fn icon(&self, name: &str) -> Option<Arc<Pixmap>> {
        let image = match local_path(name) {
            Some(path) => square(&picture_file(&path, ICON)?)?,
            // A name with a slash is a URL or a relative path: neither is looked up.
            None if name.is_empty() || name.contains('/') => return None,
            None => {
                let mut image = icons::load(&self.catalog.as_ref()?.icon(name)?, ICON)?;
                crate::panels::quick::whiten_dark(&mut image);
                image
            }
        };
        Some(Arc::new(image))
    }

    fn inhibit(&mut self, from: &str) -> u32 {
        self.cookie = self.cookie.wrapping_add(1).max(1);
        self.cookies.insert(self.cookie, from.to_string());
        self.cookie
    }

    /// The arguments of `Notify`.
    fn parse_notify(&self, message: &Message) -> Option<Post> {
        let from = message.sender()?.to_string();
        let mut args = message.iter_init();
        let app_name: &str = args.read().ok()?;
        let replaces: u32 = args.read().ok()?;
        let app_icon: &str = args.read().ok()?;
        let summary: &str = args.read().ok()?;
        let body: &str = args.read().ok()?;
        let mut actions = args.recurse(ArgType::Array)?;
        args.next();
        let hints = args.recurse(ArgType::Array)?;
        args.next();
        let expire: i32 = args.read().ok()?;

        let (mut urgency, mut transient, mut resident) = (1, false, false);
        let (mut desktop_entry, mut category, mut display, mut placeholder) = ("", "", "", "");
        let (mut data, mut old_data, mut path) = (None, None, "");
        for (name, mut value) in entries(Some(hints)) {
            match name {
                "urgency" => urgency = number(&mut value).unwrap_or(1),
                "transient" => transient = truth(&mut value),
                "resident" => resident = truth(&mut value),
                "desktop-entry" => desktop_entry = value.get().unwrap_or(""),
                "category" => category = value.get().unwrap_or(""),
                "x-kde-display-appname" => display = value.get().unwrap_or(""),
                "x-kde-reply-placeholder-text" => placeholder = value.get().unwrap_or(""),
                "image-data" | "image_data" => data = raw_hint(&mut value),
                "icon_data" => old_data = raw_hint(&mut value),
                "image-path" | "image_path" => path = value.get().unwrap_or(""),
                _ => {}
            }
        }

        let (desktop, entry_name, entry_icon) = self.entry(desktop_entry);
        let (mut default, mut reply, mut buttons) = (false, None, Vec::new());
        let mut pairs = 0;
        while let Some(key) = actions.get::<&str>().filter(|_| pairs < 32) {
            actions.next();
            let Some(label) = actions.get::<&str>() else { break };
            actions.next();
            pairs += 1;
            let label = line(label, LABEL);
            match key {
                "default" => default = true,
                "inline-reply" => {
                    let label = if label.is_empty() { "Reply".into() } else { label };
                    reply = Some(Reply { label, placeholder: line(placeholder, LABEL) });
                }
                _ if key.len() <= KEY && buttons.len() < ACTIONS => buttons.push((key.to_string(), label)),
                _ => {}
            }
        }

        let mut icon = self.icon(app_icon).or_else(|| self.icon(entry_icon.as_deref()?));
        let mut picture = None;
        // The raster it sent, or else the file or icon it named.
        let raster = data.or_else(|| picture_file(&local_path(path)?, PICTURE)).or(old_data);
        match raster {
            Some(image) if face(image.width(), image.height(), category) => icon = square(&image).map(Arc::new).or(icon),
            Some(image) => picture = fit(&image, PICTURE).map(Arc::new),
            None if local_path(path).is_none() => icon = self.icon(path).or(icon),
            None => {}
        }

        let app = [display, entry_name.as_deref().unwrap_or(""), app_name].into_iter().map(|n| line(n, APP)).find(|n| !n.is_empty()).unwrap_or_default();
        let urgent = urgency >= 2;
        let leave = match expire {
            _ if urgent => Leave::Never,
            0 => Leave::Never,
            1.. => Leave::After(Duration::from_millis(u64::from(expire.unsigned_abs()).max(1000))),
            _ => Leave::Default,
        };
        let notice = Notice {
            group: group(desktop_entry, &app),
            app,
            title: line(summary, TITLE),
            body: markup(body),
            icon,
            picture,
            urgent,
            buttons,
            opens: default || desktop.is_some(),
            reply,
            leave,
            transient,
            ..blank()
        };
        Some(Post { replaces, notice, note: Note { from, desktop, resident, default, kind: Kind::App } })
    }

    /// The arguments of the portal's `AddNotification`.
    fn parse_portal(&self, message: &Message) -> Option<Post> {
        let from = message.sender()?.to_string();
        let mut args = message.iter_init();
        let app_id: &str = args.read().ok()?;
        let id: &str = args.read().ok()?;
        let (mut title, mut body, mut urgent) = ("", "", false);
        let (mut default, mut target, mut buttons, mut kept) = (None, None, Vec::new(), Vec::new());
        let (mut themed, mut raster) = (Vec::new(), None);
        for (name, mut value) in entries(args.recurse(ArgType::Array)) {
            match name {
                "title" => title = value.get().unwrap_or(""),
                "body" => body = value.get().unwrap_or(""),
                "priority" => urgent = value.get::<&str>() == Some("urgent"),
                "default-action" => default = value.get::<&str>().filter(|a| a.len() <= KEY),
                "default-action-target" => target = value.get_refarg(),
                "icon" => {
                    // ("themed", <names>) or ("bytes", <ay>)
                    let Some(mut fields) = value.recurse(ArgType::Struct) else { continue };
                    let kind = fields.get::<&str>();
                    fields.next();
                    let Some(mut inner) = fields.recurse(ArgType::Variant) else { continue };
                    match kind {
                        Some("themed") => themed = inner.recurse(ArgType::Array).into_iter().flat_map(values).take(8).filter_map(|mut n| n.get::<&str>()).collect(),
                        Some("bytes") => raster = inner.get::<&[u8]>().and_then(|data| decode(data.to_vec(), PICTURE)),
                        _ => {}
                    }
                }
                "buttons" => {
                    for mut button in value.recurse(ArgType::Array).into_iter().flat_map(values).take(ACTIONS) {
                        let (mut label, mut action, mut target) = (String::new(), None, None);
                        for (name, mut value) in entries(button.recurse(ArgType::Array)) {
                            match name {
                                "label" => label = value.get::<&str>().map(|l| line(l, LABEL)).unwrap_or_default(),
                                "action" => action = value.get::<&str>().filter(|a| a.len() <= KEY),
                                "target" => target = value.get_refarg(),
                                _ => {}
                            }
                        }
                        if let Some(action) = action {
                            buttons.push((kept.len().to_string(), label));
                            kept.push((action.to_string(), target));
                        }
                    }
                }
                _ => {}
            }
        }
        let (desktop, entry_name, entry_icon) = self.entry(app_id);
        let mut icon = themed.iter().find_map(|n| self.icon(n)).or_else(|| self.icon(entry_icon.as_deref()?));
        let mut picture = None;
        match raster {
            Some(image) if face(image.width(), image.height(), "") => icon = square(&image).map(Arc::new).or(icon),
            Some(image) => picture = fit(&image, PICTURE).map(Arc::new),
            None => {}
        }
        let app = [entry_name.as_deref().unwrap_or(""), app_id].into_iter().map(|n| line(n, APP)).find(|n| !n.is_empty()).unwrap_or_default();
        let notice = Notice {
            group: group(app_id, &app),
            app,
            title: line(title, TITLE),
            body: text(body.chars().take(BODY * 4).map(|c| (c, false)), BODY, true),
            icon,
            picture,
            urgent,
            buttons,
            opens: default.is_some() || desktop.is_some(),
            leave: if urgent { Leave::Never } else { Leave::Default },
            ..blank()
        };
        let portal = Portal { app: app_id.into(), id: id.into(), default: default.map(|a| (a.to_string(), target)), buttons: kept };
        let note = Note { from, desktop, resident: false, default: portal.default.is_some(), kind: Kind::Portal(portal) };
        Some(Post { replaces: 0, notice, note })
    }

    // ---- Calls made to us ----

    fn serve(&mut self, message: &Message) {
        let (path, interface, member) = (message.path(), message.interface(), message.member());
        let (path, interface, member) = (path.as_deref().unwrap_or(""), interface.as_deref().unwrap_or(""), member.as_deref().unwrap_or(""));
        let reply = if interface == INTROSPECTABLE && member == "Introspect" {
            Some(message.method_return().append1(introspection(path)))
        } else if interface == PROPERTIES {
            self.property(message, path, member)
        } else if path == PATH && matches!(interface, NOTIFICATIONS | "") {
            self.notifications(message, member)
        } else if path == PORTAL_PATH && matches!(interface, PORTAL | "") {
            self.portal_call(message, member)
        } else {
            self.job_call(message, path, interface, member)
        };
        let reply = reply.or_else(|| default_reply(message)).or_else(|| error(message, "UnknownMethod", c"Unknown method"));
        // Before the signals the call caused.
        if let Some(reply) = reply {
            self.send.insert(0, reply);
        }
    }

    fn property(&self, message: &Message, path: &str, member: &str) -> Option<Message> {
        let (name, value): (&str, Box<dyn RefArg>) = match path {
            PATH => ("Inhibited", Box::new(self.inhibited)),
            PORTAL_PATH => ("version", Box::new(1_u32)),
            _ => return None,
        };
        match member {
            "Get" => (message.get2::<&str, &str>().1 == Some(name)).then(|| message.method_return().append1(Variant(value))),
            "GetAll" => Some(message.method_return().append1(PropMap::from([(name.to_string(), Variant(value))]))),
            _ => None,
        }
    }

    fn notifications(&mut self, message: &Message, member: &str) -> Option<Message> {
        let reply = message.method_return();
        Some(match member {
            "GetCapabilities" => {
                reply.append1(vec!["body", "body-markup", "actions", "persistence", "inline-reply", "icon-static", "x-kde-display-appname", "inhibitions"])
            }
            "GetServerInformation" => reply.append3("smooth-linux", "smooth-linux", env!("CARGO_PKG_VERSION")).append1("1.2"),
            "Notify" => match self.parse_notify(message) {
                Some(post) => reply.append1(self.change(|server, state| server.post(state, post))),
                None => return error(message, "InvalidArgs", c"Bad arguments"),
            },
            "CloseNotification" => {
                let Some(id) = message.get1::<u32>() else { return error(message, "InvalidArgs", c"Bad arguments") };
                self.change(|server, state| {
                    if server.notes.get(&id).is_some_and(|n| matches!(n.kind, Kind::App)) {
                        server.close(state, id, 3);
                    }
                });
                reply
            }
            "Inhibit" => {
                let from = message.sender()?.to_string();
                reply.append1(self.change(|server, state| {
                    let cookie = server.inhibit(&from);
                    state.hushed = true;
                    Self::hush(state);
                    cookie
                }))
            }
            "UnInhibit" => {
                let (cookie, from): (u32, _) = (message.get1()?, message.sender()?);
                self.change(|server, state| {
                    if server.cookies.get(&cookie).is_some_and(|owner| *owner == *from) {
                        server.cookies.remove(&cookie);
                        state.hushed = !server.cookies.is_empty();
                    }
                });
                reply
            }
            _ => return None,
        })
    }

    fn portal_call(&mut self, message: &Message, member: &str) -> Option<Message> {
        if !matches!(member, "AddNotification" | "RemoveNotification") {
            return None;
        }
        if self.portal.is_none() || self.portal.as_deref() != message.sender().as_deref() {
            return error(message, "AccessDenied", c"Only the portal may call this");
        }
        if member == "AddNotification" {
            let Some(post) = self.parse_portal(message) else { return error(message, "InvalidArgs", c"Bad arguments") };
            self.change(|server, state| server.post(state, post));
        } else {
            let (Some(app), Some(id)) = message.get2::<&str, &str>() else { return error(message, "InvalidArgs", c"Bad arguments") };
            let old = self.notes.iter().find(|(_, n)| matches!(&n.kind, Kind::Portal(p) if p.app == app && p.id == id)).map(|(&id, _)| id);
            if let Some(old) = old {
                self.change(|server, state| server.close(state, old, 3));
            }
        }
        Some(message.method_return())
    }

    #[cfg(test)]
    pub fn command_for_tests(&mut self, state: &mut State, command: notices::Command) {
        self.command(state, command);
    }

    #[cfg(test)]
    pub fn take_sent(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.send)
    }

    /// Run what was asked for and send what is waiting.
    fn flush(&mut self, bus: &Channel) {
        for message in self.send.drain(..) {
            let _ = bus.send(message);
        }
        for (command, token) in self.run.drain(..) {
            crate::spawn(command, token);
        }
    }

    fn handle(&mut self, message: Message) {
        match message.msg_type() {
            MessageType::MethodCall => self.serve(&message),
            MessageType::Signal if message.sender().as_deref() == Some(DBUS) && message.member().as_deref() == Some("NameOwnerChanged") => {
                let (Some(name), Some(_), Some(new)) = message.get3::<&str, &str, &str>() else { return };
                if name == FRONTEND {
                    self.portal = Some(new.to_string()).filter(|n| !n.is_empty());
                } else if new.is_empty() && self.knows(name) {
                    self.change(|server, state| server.left(state, name));
                }
            }
            _ => {}
        }
    }
}

fn error(message: &Message, name: &str, text: &std::ffi::CStr) -> Option<Message> {
    let name = ErrorName::new(format!("org.freedesktop.DBus.Error.{name}")).ok()?;
    Some(message.error(&name, text))
}

/// With the types, for clients that take them from here.
const SPEC: &str = "<interface name=\"org.freedesktop.Notifications\">\
<method name=\"GetCapabilities\"><arg type=\"as\" direction=\"out\"/></method>\
<method name=\"GetServerInformation\"><arg type=\"s\" direction=\"out\"/><arg type=\"s\" direction=\"out\"/><arg type=\"s\" direction=\"out\"/><arg type=\"s\" direction=\"out\"/></method>\
<method name=\"Notify\"><arg type=\"s\"/><arg type=\"u\"/><arg type=\"s\"/><arg type=\"s\"/><arg type=\"s\"/><arg type=\"as\"/><arg type=\"a{sv}\"/><arg type=\"i\"/><arg type=\"u\" direction=\"out\"/></method>\
<method name=\"CloseNotification\"><arg type=\"u\"/></method>\
<method name=\"Inhibit\"><arg type=\"s\"/><arg type=\"s\"/><arg type=\"a{sv}\"/><arg type=\"u\" direction=\"out\"/></method>\
<method name=\"UnInhibit\"><arg type=\"u\"/></method>\
<property name=\"Inhibited\" type=\"b\" access=\"read\"/>\
</interface>";

fn introspection(path: &str) -> String {
    let names: &[&str] = match path {
        PATH => return format!("<node>{SPEC}</node>"),
        PORTAL_PATH => &[PORTAL],
        jobs::PATH => &["org.kde.JobViewServer", "org.kde.JobViewServerV2", "org.kde.kuiserver"],
        _ if path.starts_with(jobs::PATH) => &["org.kde.JobViewV2", "org.kde.JobViewV3"],
        _ => &[],
    };
    let interfaces: String = names.iter().map(|n| format!("<interface name=\"{n}\"/>")).collect();
    let children = if path == "/" { "<node name=\"org\"/><node name=\"JobViewServer\"/>" } else { "" };
    format!("<node>{interfaces}{children}</node>")
}

// ---- Text ----

pub fn blank() -> Notice {
    Notice {
        id: 0,
        serial: 0,
        group: String::new(),
        app: String::new(),
        title: String::new(),
        body: Vec::new(),
        icon: None,
        picture: None,
        urgent: false,
        buttons: Vec::new(),
        opens: false,
        reply: None,
        progress: None,
        at: unix_time(),
        leave: Leave::Default,
        transient: false,
        popup: true,
        missed: false,
    }
}

/// What notices of one app are stacked by.
pub fn group(desktop_entry: &str, app: &str) -> String {
    let id = desktop_entry.strip_suffix(".desktop").unwrap_or(desktop_entry);
    let name = if id.is_empty() { app } else { id };
    name.chars().take(APP).collect::<String>().to_lowercase()
}

/// Text from another program, made safe: no control or direction overriding characters, runs of
/// white space as one (a new line if it had one and `lines` may), at most `max` characters.
fn text(chars: impl Iterator<Item = (char, bool)>, max: usize, lines: bool) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let (mut left, mut space) = (max, None);
    for (c, bold) in chars {
        if c.is_whitespace() {
            let newline = lines && (c == '\n' || space == Some('\n'));
            space = Some(if newline { '\n' } else { ' ' });
            continue;
        }
        if c.is_control() || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        let space = space.take().filter(|_| !out.is_empty());
        if left < 1 + usize::from(space.is_some()) {
            break;
        }
        for c in space.into_iter().chain([c]) {
            left -= 1;
            match out.last_mut() {
                // White space stays with what came before it.
                Some((piece, was)) if *was == bold || c.is_whitespace() => piece.push(c),
                _ => out.push((c.to_string(), bold)),
            }
        }
    }
    out
}

/// One line of plain text.
pub fn line(raw: &str, max: usize) -> String {
    text(raw.chars().take(max * 4).map(|c| (c, false)), max, false).into_iter().map(|p| p.0).collect()
}

/// A body with its markup: bold and new lines stay, other tags go and keep their text.
fn markup(raw: &str) -> Vec<(String, bool)> {
    // More than this can only be tags and space.
    let end = raw.char_indices().nth(BODY * 8).map_or(raw.len(), |(at, _)| at);
    let mut rest = &raw[..end];
    let (mut out, mut bold) = (Vec::new(), 0_u32);
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
            && let Some(end) = rest[1..].find(['<', '>']).map(|at| at + 1).filter(|&at| rest.as_bytes()[at] == b'>')
        {
            let tag = rest[1..end].to_ascii_lowercase();
            let name = tag.trim_start_matches('/').split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
            match name {
                "br" => out.push(('\n', false)),
                "b" | "strong" if tag.starts_with('/') => bold = bold.saturating_sub(1),
                "b" | "strong" if !tag.ends_with('/') => bold += 1,
                _ => {}
            }
            rest = &rest[end + 1..];
            continue;
        }
        if c == '&'
            && let Some(end) = rest.bytes().take(12).position(|b| b == b';')
            && let Some(decoded) = entity(&rest[1..end])
        {
            out.push((decoded, bold > 0));
            rest = &rest[end + 1..];
            continue;
        }
        out.push((c, bold > 0));
        rest = &rest[c.len_utf8()..];
    }
    text(out.into_iter(), BODY, true)
}

// ---- Pictures ----

fn number(value: &mut Iter) -> Option<i64> {
    use ArgType::{Byte, Int16, Int32, Int64, UInt16, UInt32, UInt64};
    matches!(value.arg_type(), Byte | Int16 | UInt16 | Int32 | UInt32 | Int64 | UInt64).then(|| value.get_refarg()?.as_i64()).flatten()
}

fn truth(value: &mut Iter) -> bool {
    value.get::<bool>().unwrap_or_else(|| number(value).is_some_and(|n| n != 0))
}

/// The path of an absolute path or a local `file://` URL.
pub fn local_path(name: &str) -> Option<PathBuf> {
    let path = match name.strip_prefix("file://") {
        Some(url) => PathBuf::from(percent_decode(url.strip_prefix("localhost").unwrap_or(url))),
        None => PathBuf::from(name),
    };
    (path.is_absolute() && !path.to_string_lossy().contains('\0')).then_some(path)
}

/// The `(iiibiiay)` of an `image-data` hint.
fn raw_hint(value: &mut Iter) -> Option<Pixmap> {
    let mut fields = value.recurse(ArgType::Struct)?;
    let width = fields.read::<i32>().ok()?;
    let height = fields.read::<i32>().ok()?;
    let stride = fields.read::<i32>().ok()?;
    let alpha = fields.read::<bool>().ok()?;
    let bits = fields.read::<i32>().ok()?;
    let channels = fields.read::<i32>().ok()?;
    raw_image([width, height, stride, bits, channels], alpha, fields.get::<&[u8]>()?)
}

fn raw_image([width, height, stride, bits, channels]: [i32; 5], alpha: bool, data: &[u8]) -> Option<Pixmap> {
    let side = |n: i32| u32::try_from(n).ok().filter(|n| (1..=SIDE).contains(n));
    let (width, height) = (side(width)?, side(height)?);
    if bits != 8 || channels != if alpha { 4 } else { 3 } {
        return None;
    }
    let (stride, channels) = (usize::try_from(stride).ok()?, channels as usize);
    let row = (width as usize).checked_mul(channels)?;
    // The last row may come without its padding.
    let needed = stride.checked_mul(height as usize - 1)?.checked_add(row)?;
    if stride < row || data.len() < needed {
        return None;
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for line in data.chunks(stride).take(height as usize) {
        for pixel in line[..row].chunks(channels) {
            let a = if alpha { pixel[3] } else { 255 };
            let scaled = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            rgba.extend([scaled(pixel[0]), scaled(pixel[1]), scaled(pixel[2]), a]);
        }
    }
    Pixmap::from_vec(rgba, IntSize::from_wh(width, height)?)
}

/// A PNG, JPEG, GIF or WebP, no larger than `max` once drawn. Its size is read from its header, and
/// one too large is not decoded.
fn decode(data: Vec<u8>, max: u32) -> Option<Pixmap> {
    decode_within(data, SIDE, max)
}

/// The same for a picture that may be up to `side` wide and high: the user's own, not one that
/// arrives from outside.
pub(crate) fn decode_within(data: Vec<u8>, side: u32, max: u32) -> Option<Pixmap> {
    let data = Arc::new(data);
    let kind = match &data[..] {
        [0x89, b'P', b'N', b'G', ..] => usvg::ImageKind::PNG(data),
        [0xff, 0xd8, 0xff, ..] => usvg::ImageKind::JPEG(data),
        [b'G', b'I', b'F', b'8', ..] => usvg::ImageKind::GIF(data),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => usvg::ImageKind::WEBP(data),
        _ => return None,
    };
    let mut resolvers = usvg::Resolvers::default();
    resolvers.image_href.resolve_string = Box::new(move |_, _, _| Some(kind.clone()));
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'><image href='it'/></svg>";
    let tree = usvg::Tree::from_data(svg.as_bytes(), &Default::default(), &resolvers).ok()?;
    let size = image_size(tree.root())?;
    let (width, height) = (size.width(), size.height());
    if width > side as f32 || height > side as f32 {
        return None;
    }
    let scale = (max as f32 / width.max(height)).min(1.0);
    let side = |n: f32| ((n * scale).round() as u32).max(1);
    let mut out = Pixmap::new(side(width), side(height))?;
    resvg::render(&tree, Transform::from_scale(out.width() as f32 / width, out.height() as f32 / height), &mut out.as_mut());
    out.data().iter().any(|&b| b != 0).then_some(out)
}

fn image_size(group: &usvg::Group) -> Option<usvg::Size> {
    group.children().iter().find_map(|node| match node {
        usvg::Node::Image(image) => Some(image.size()),
        usvg::Node::Group(inner) => image_size(inner),
        _ => None,
    })
}

/// A picture file that is local, regular and of a sane size.
fn picture_file(path: &Path, max: u32) -> Option<Pixmap> {
    let data = icons::read_regular(path, FILE_LIMIT)?;
    // The rest may be a drawing.
    decode(data, max).or_else(|| icons::load(path, max.min(ICON * 2)))
}

fn face(width: u32, height: u32, category: &str) -> bool {
    let square = width.min(height) * 5 >= width.max(height) * 4;
    category.starts_with("im.") || category == "im" || (square && width.max(height) <= FACE)
}

/// Drawn anew at `width` x `height`, filling it.
fn scaled(image: &Pixmap, width: u32, height: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(width, height)?;
    let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
    let k = (width as f32 / image.width() as f32).min(height as f32 / image.height() as f32);
    let (x, y) = ((width as f32 - image.width() as f32 * k) / 2.0, (height as f32 - image.height() as f32 * k) / 2.0);
    out.draw_pixmap(0, 0, image.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, x, y), None);
    Some(out)
}

/// Shrunk to fit `max`, keeping its shape.
fn fit(image: &Pixmap, max: u32) -> Option<Pixmap> {
    let longest = image.width().max(image.height());
    if longest <= max {
        return Some(image.clone());
    }
    let side = |n: u32| ((u64::from(n) * u64::from(max) / u64::from(longest)) as u32).max(1);
    scaled(image, side(image.width()), side(image.height()))
}

fn square(image: &Pixmap) -> Option<Pixmap> {
    scaled(image, ICON, ICON)
}

// ---- The thread ----

pub fn start() {
    jobs::listen_in_every_language();
    let thread = std::thread::Builder::new().name("notifier".into()).spawn(|| {
        let mut serving = false;
        if let Err(e) = run(&mut serving) {
            eprintln!("smooth-linux: no notifications: {e}");
            // Its names went with it, and Plasma does not take them by itself: the service starts
            // the shell again.
            if serving {
                std::process::exit(1);
            }
        }
    });
    if let Err(e) = thread {
        eprintln!("smooth-linux: no notifications: {e}");
    }
}

/// Take the names, queueing behind their owners, or give them back.
fn claim(bus: &Channel, on: bool) {
    for name in NAMES {
        let Some(call) = bus_call(if on { "RequestName" } else { "ReleaseName" }) else { continue };
        let mut call = if on { call.append2(name, 0_u32) } else { call.append1(name) };
        call.set_no_reply(true);
        let _ = bus.send(call);
    }
    bus.flush();
}

fn run(serving: &mut bool) -> Result<(), Box<dyn std::error::Error>> {
    let path = config::path().ok_or("HOME is not set")?;
    let watcher = crate::watch(path.parent().ok_or("no config directory")?)?;
    let enabled = || crate::setup::keeps_notifications(&config::load(&path).0);
    let board = notices::board();
    let asked = board.listen()?;

    // The names first: plasmashell starts right after this, and would keep them. What comes in waits.
    let mut bus = Channel::get_private(BusType::Session)?;
    bus.register()?;
    bus.set_watch_enabled(true);
    *serving = true;
    let mut on = enabled();
    if on {
        claim(&bus, true);
    }

    let mut server = Server::new(unix_time() as u32);
    server.catalog = Catalog::new(&theme::load().icons).map_err(|e| eprintln!("smooth-linux: notifications without app icons: {e}")).ok();
    server.quiet_file = crate::panels::finder::chosen_file().map(|p| p.with_file_name("quiet"));
    let quiet = server.quiet_file.as_ref().is_some_and(|f| f.exists());
    server.change(|_, state| state.quiet = quiet);

    if let Some(call) = bus_call("AddMatch") {
        let _ = bus.send(call.append1(format!("type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged'")));
    }
    if let Some(call) = bus_call("GetNameOwner") {
        // No portal yet is no error.
        let owner = bus.send_with_reply_and_block(call.append1(FRONTEND), Duration::from_secs(2));
        server.portal = owner.ok().and_then(|reply| reply.get1::<String>());
    }
    while bus.is_connected() {
        while let Some(message) = bus.pop_message() {
            server.handle(message);
        }
        let commands = board.commands();
        if !commands.is_empty() {
            server.change(|server, state| {
                for command in commands {
                    server.command(state, command);
                }
            });
        }
        server.tick(Instant::now());
        server.flush(&bus);

        let wait = server.next_tick().map(|at| at.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
        let wait = wait.and_then(|w| Timespec::try_from(w).ok());
        let watch = bus.watch();
        // SAFETY: the connection owns this descriptor and outlives the poll.
        let socket = unsafe { BorrowedFd::borrow_raw(watch.fd) };
        let mut flags = PollFlags::IN;
        if bus.has_messages_to_send() {
            flags |= PollFlags::OUT;
        }
        let mut fds = [PollFd::new(&socket, flags), PollFd::new(&asked, PollFlags::IN), PollFd::new(&watcher, PollFlags::IN)];
        match poll(&mut fds, wait.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        let changed = !fds[2].revents().is_empty();
        notices::drain(&asked);
        if bus.read_write(Some(Duration::ZERO)).is_err() {
            break;
        }
        if changed {
            let mut events = [0_u8; 1024];
            while rustix::io::read(&watcher, &mut events).is_ok_and(|n| n > 0) {}
            if enabled() != on {
                on = !on;
                claim(&bus, on);
                if let Err(e) = crate::setup::pass_on(on) {
                    eprintln!("smooth-linux: Plasma takes or leaves the notifications when it next starts: {e}");
                }
            }
        }
    }
    Err("the session bus is gone".into())
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::notices::Command as C;

    fn notify_call(from: &str, replaces: u32, actions: &[&str], hints: PropMap, expire: i32) -> Message {
        let mut message = Message::new_method_call(NOTIFICATIONS, PATH, NOTIFICATIONS, "Notify")
            .unwrap()
            .append3("app", replaces, "")
            .append3("Title", "Body", actions.to_vec())
            .append2(hints, expire);
        message.set_sender(Some(BusName::new(from).unwrap()));
        message.set_serial(1);
        message
    }

    fn notify(server: &mut Server, state: &mut State, from: &str, replaces: u32, actions: &[&str], hints: PropMap, expire: i32) -> u32 {
        let post = server.parse_notify(&notify_call(from, replaces, actions, hints, expire)).unwrap();
        server.post(state, post)
    }

    fn hint(name: &str, value: impl RefArg + 'static) -> PropMap {
        PropMap::from([(name.to_string(), Variant(Box::new(value) as Box<dyn RefArg>))])
    }

    /// Member, destination and first number of each signal since last asked.
    fn sent(server: &mut Server) -> Vec<(String, String, u32)> {
        server.send.drain(..).map(|m| (m.member().unwrap().to_string(), m.destination().map(|d| d.to_string()).unwrap_or_default(), m.get1().unwrap_or(0))).collect()
    }

    fn closed(to: &str, id: u32) -> (String, String, u32) {
        ("NotificationClosed".into(), to.into(), id)
    }

    fn setup() -> (Server, State) {
        (Server::new(100), State::default())
    }

    #[test]
    fn text_is_cleaned_and_cut() {
        assert_eq!(line(" a\u{202e}b\u{2066}\u{7}\n\t c ", 80), "ab c");
        assert_eq!(line(&"x".repeat(300), TITLE).len(), 200);
        assert_eq!(line("ab cd", 3), "ab", "no space left at the end");
    }

    #[test]
    fn markup_keeps_bold_and_new_lines_only() {
        let got = markup("a <b>bold</b> <i>it</i><br/><a href='x'>link</a> &lt;&amp;&#65;&#x42;> x < y & z <br> <strong>s");
        let plain: Vec<(&str, bool)> = got.iter().map(|p| (&*p.0, p.1)).collect();
        assert_eq!(plain, [("a ", false), ("bold ", true), ("it\nlink <&AB> x < y & z\n", false), ("s", true)]);
        for odd in ["<", "&", "<b", "&#999999999;", "<<b>>", "é<é&é;", "</b></b>"] {
            markup(odd);
        }
        assert_eq!(markup(&"a".repeat(5000))[0].0.len(), BODY);
    }

    #[test]
    fn raw_pictures_are_checked_before_use() {
        let data = [255, 0, 0, 0, 255, 0, 9, 9, 0, 0, 255, 0, 0, 0];
        assert!(raw_image([2, 2, 8, 8, 3], false, &data).is_some(), "the last row lacks its padding");
        for (size, alpha, len) in [([0, 2, 8, 8, 3], false, 14), ([2, 2, 8, 16, 3], false, 14), ([2, 2, 8, 8, 4], false, 14), ([2, 2, 5, 8, 3], false, 14), ([2, 2, 8, 8, 3], false, 13), ([5000, 1, 15000, 8, 3], false, 14), ([2, i32::MAX, i32::MAX, 8, 3], false, 14), ([2, -1, 8, 8, 3], false, 14)] {
            assert!(raw_image(size, alpha, &data[..len]).is_none(), "{size:?}");
        }
    }

    #[test]
    fn only_sound_picture_files_are_decoded() {
        let dir = crate::launcher::pins::scratch("notice-pictures");
        let mut big = Pixmap::new(1000, 500).unwrap();
        big.fill(resvg::tiny_skia::Color::WHITE);
        let png = big.encode_png().unwrap();
        let fitted = decode(png.clone(), PICTURE).unwrap();
        assert_eq!((fitted.width(), fitted.height()), (768, 384));
        let mut wide = png.clone();
        wide[16..20].copy_from_slice(&100_000_u32.to_be_bytes());
        assert!(decode(wide, PICTURE).is_none() && decode(b"junk".to_vec(), PICTURE).is_none());
        let mut long = Pixmap::new(SIDE + 1, 1).unwrap();
        long.fill(resvg::tiny_skia::Color::WHITE);
        let long = long.encode_png().unwrap();
        const { assert!(SIDE == 4096 && PICTURE == 768 && FILE_LIMIT == 20 << 20) };
        assert!(decode(long.clone(), PICTURE).is_none() && decode_within(long, 8192, 8192).is_some(), "a larger limit is only for who asks");
        std::fs::write(dir.join("a.png"), png).unwrap();
        assert!(picture_file(&dir.join("a.png"), ICON).is_some());
        let pipe = dir.join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert!(picture_file(&pipe, ICON).is_none(), "and it does not wait for a writer");
        assert!(picture_file(&dir, ICON).is_none() && picture_file(Path::new("/dev/zero"), ICON).is_none());
        assert_eq!(local_path("file:///a%20b"), Some("/a b".into()));
        assert_eq!((local_path("https://x/y.png"), local_path("icon-name")), (None, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_small_square_or_a_chat_picture_is_a_face() {
        assert!(face(128, 110, "") && face(600, 300, "im.received"));
        assert!(!face(129, 129, "") && !face(128, 60, ""));
    }

    #[test]
    fn hints_and_actions_are_read() {
        let (mut server, mut state) = setup();
        let mut hints = hint("urgency", 2_i32);
        hints.extend(hint("x-kde-display-appname", "Shown".to_string()));
        let actions = ["default", "Open", "inline-reply", "", "yes", "Yes"];
        let id = notify(&mut server, &mut state, ":1.1", 0, &actions, hints, 3000);
        let n = state.find(id).unwrap();
        assert!(n.urgent && n.leave == Leave::Never && n.opens);
        assert_eq!((&*n.app, &*n.group, &n.buttons), ("Shown", "shown", &vec![("yes".to_string(), "Yes".to_string())]));
        assert_eq!(n.reply.as_ref().unwrap().label, "Reply");
        let many: Vec<&str> = (0..12).flat_map(|_| ["k", "l"]).collect();
        let id = notify(&mut server, &mut state, ":1.1", 0, &many, PropMap::new(), 1);
        let n = state.find(id).unwrap();
        assert_eq!((n.buttons.len(), n.leave, n.opens), (8, Leave::After(Duration::from_secs(1)), false));
    }

    #[test]
    fn replacing_keeps_the_id_only_for_the_same_sender_or_app() {
        let (mut server, mut state) = setup();
        let id = notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        assert_eq!(id, 101, "ids start from the seed");
        let other = notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        let serial = state.find(id).unwrap().serial;
        assert_eq!(notify(&mut server, &mut state, ":1.2", id, &[], PropMap::new(), -1), id, "same app");
        assert_eq!(state.list.iter().map(|n| n.id).collect::<Vec<_>>(), [id, other]);
        assert!(state.list[0].serial > serial && state.list[0].popup);
        let stranger = notify(&mut server, &mut state, ":1.3", id, &[], hint("desktop-entry", "other".to_string()), -1);
        assert_ne!(stranger, id);
        assert_eq!(notify(&mut server, &mut state, ":1.3", 9999, &[], PropMap::new(), -1), stranger + 1, "gone id");
    }

    #[test]
    fn the_oldest_go_past_the_limits_but_no_running_job() {
        let (mut server, mut state) = setup();
        let running = Notice { id: 5, progress: Some(notices::Progress { percent: None, paused: false, can_pause: false, can_cancel: false }), ..blank() };
        server.show(&mut state, running, Note { from: ":1.1".into(), desktop: None, resident: false, default: false, kind: Kind::Job(None) });
        let first = notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        for _ in 0..PER_SENDER {
            notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        }
        assert_eq!((state.list.len(), state.find(5).is_some(), state.find(first).is_some()), (21, true, false));
        assert_eq!(sent(&mut server), [closed(":1.1", first)]);
        for i in 0..KEPT {
            notify(&mut server, &mut state, &format!(":2.{i}"), 0, &[], PropMap::new(), -1);
        }
        assert_eq!((state.list.len(), state.find(5).is_some()), (KEPT + 1, true));
    }

    #[test]
    fn expiry_closes_for_the_app_only_when_it_gave_a_time() {
        let (mut server, mut state) = setup();
        let kept = notify(&mut server, &mut state, ":1.1", 0, &["a", "A"], PropMap::new(), -1);
        let timed = notify(&mut server, &mut state, ":1.1", 0, &["a", "A"], PropMap::new(), 2000);
        let brief = notify(&mut server, &mut state, ":1.1", 0, &[], hint("transient", true), -1);
        for id in [kept, timed, brief] {
            server.command(&mut state, C::Expired(id));
            server.command(&mut state, C::Expired(id));
        }
        assert_eq!(sent(&mut server), [closed(":1.1", timed), closed(":1.1", brief)]);
        let (kept, timed) = (state.find(kept).unwrap(), state.find(timed).unwrap());
        assert!(!kept.popup && kept.missed && kept.buttons.len() == 1);
        assert!(!timed.popup && timed.missed && timed.buttons.is_empty() && state.find(brief).is_none());
        let id = timed.id;
        server.command(&mut state, C::Close(id));
        assert_eq!(sent(&mut server), [], "it was told already");
    }

    #[test]
    fn actions_reach_the_sender_and_close_unless_resident() {
        let (mut server, mut state) = setup();
        let id = notify(&mut server, &mut state, ":1.1", 0, &["default", "", "a", "A"], PropMap::new(), -1);
        server.command(&mut state, C::Press(id, "nope".into(), None));
        assert_eq!(sent(&mut server), []);
        server.command(&mut state, C::Open(id, Some("tok".into())));
        let members: Vec<_> = sent(&mut server).into_iter().map(|s| (s.0, s.1)).collect();
        assert_eq!(members, ["ActivationToken", "ActionInvoked", "NotificationClosed"].map(|m| (m.to_string(), ":1.1".to_string())));
        assert!(state.list.is_empty());
        let id = notify(&mut server, &mut state, ":1.1", 0, &["inline-reply", "R"], hint("resident", true), -1);
        server.command(&mut state, C::Reply(id, "hi".into()));
        assert_eq!(sent(&mut server), [("NotificationReplied".to_string(), ":1.1".to_string(), id)]);
        assert!(state.find(id).is_some());
    }

    #[test]
    fn clear_and_close_tell_the_app_and_seen_forgets_the_missed() {
        let (mut server, mut state) = setup();
        let a = notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        server.command(&mut state, C::Expired(a));
        server.command(&mut state, C::Seen);
        assert_eq!(state.missed(), 0);
        let b = notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        server.command(&mut state, C::Close(a));
        server.command(&mut state, C::Clear);
        assert_eq!(sent(&mut server), [closed(":1.1", a), closed(":1.1", b)]);
        assert!(state.list.is_empty() && server.notes.is_empty());
    }

    #[test]
    fn quiet_hides_popups_but_urgent_ones_and_is_remembered() {
        let (mut server, mut state) = setup();
        let dir = crate::launcher::pins::scratch("quiet");
        server.quiet_file = Some(dir.join("state/quiet"));
        server.command(&mut state, C::Quiet(true));
        assert!(dir.join("state/quiet").exists());
        let id = notify(&mut server, &mut state, ":1.1", 0, &[], PropMap::new(), -1);
        let urgent = notify(&mut server, &mut state, ":1.1", 0, &[], hint("urgency", 2_u8), -1);
        assert!(!state.find(id).unwrap().popup && state.find(id).unwrap().missed && state.find(urgent).unwrap().popup);
        server.settle(&state);
        server.settle(&state);
        assert_eq!(sent(&mut server).iter().map(|s| &*s.0).collect::<Vec<_>>(), ["PropertiesChanged"]);
        server.command(&mut state, C::Quiet(false));
        assert!(!dir.join("state/quiet").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_app_that_leaves_takes_its_cookies_and_buttons() {
        let (mut server, mut state) = setup();
        server.inhibit(":1.1");
        state.hushed = true;
        let id = notify(&mut server, &mut state, ":1.1", 0, &["default", "", "a", "A", "inline-reply", "R"], PropMap::new(), -1);
        assert!(!state.find(id).unwrap().popup, "hushed");
        assert!(server.knows(":1.1") && !server.knows(":1.9"));
        server.left(&mut state, ":1.1");
        let n = state.find(id).unwrap();
        assert!(!state.hushed && n.buttons.is_empty() && n.reply.is_none() && !n.opens);
        server.command(&mut state, C::Close(id));
        assert_eq!(sent(&mut server), [], "nobody to tell");
    }

    #[test]
    fn the_portal_replaces_by_app_and_id_and_hears_its_actions() {
        let (mut server, mut state) = setup();
        let add = |server: &mut Server, state: &mut State, id: &str| {
            let button = PropMap::from([
                ("label".to_string(), Variant(Box::new("Go".to_string()) as Box<dyn RefArg>)),
                ("action".to_string(), Variant(Box::new("app.go".to_string()) as Box<dyn RefArg>)),
                ("target".to_string(), Variant(Box::new(7_i32) as Box<dyn RefArg>)),
            ]);
            let mut what = hint("title", "T".to_string());
            what.extend(hint("priority", "urgent".to_string()));
            what.extend(hint("buttons", vec![button]));
            let mut m = Message::new_method_call("a.b", PORTAL_PATH, PORTAL, "AddNotification").unwrap().append3("org.example.App", id, what);
            m.set_sender(Some(BusName::new(":1.5").unwrap()));
            let post = server.parse_portal(&m).unwrap();
            server.post(state, post)
        };
        let id = add(&mut server, &mut state, "one");
        assert_eq!(add(&mut server, &mut state, "one"), id);
        assert_ne!(add(&mut server, &mut state, "two"), id);
        let n = state.find(id).unwrap();
        assert_eq!((n.urgent, &*n.app, &*n.buttons[0].1, n.opens), (true, "org.example.App", "Go", false));
        server.command(&mut state, C::Press(id, "0".into(), None));
        let signal = server.send.pop().unwrap();
        let (app, own, action): (Option<&str>, Option<&str>, Option<&str>) = signal.get3();
        assert_eq!((app, own, action), (Some("org.example.App"), Some("one"), Some("app.go")));
        assert!(format!("{:?}", signal.get_items()).contains('7') && state.find(id).is_none());
    }

    #[test]
    fn only_the_portal_may_use_its_interface() {
        let mut server = Server::new(0);
        server.portal = Some(":1.5".into());
        let mut m = Message::new_method_call("a.b", PORTAL_PATH, PORTAL, "AddNotification").unwrap();
        m.set_sender(Some(BusName::new(":1.6").unwrap()));
        m.set_serial(1);
        server.serve(&m);
        let mut reply = server.send.pop().unwrap();
        assert_eq!(reply.as_result().err().and_then(|e| e.name().map(str::to_string)).as_deref(), Some("org.freedesktop.DBus.Error.AccessDenied"));
    }
}
