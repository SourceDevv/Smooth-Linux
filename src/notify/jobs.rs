//! File copies and downloads: `org.kde.JobViewServer` as KIO talks to it. A job becomes a notice
//! with a progress bar once it has run for a while, and then that same notice tells how it ended.

use crate::notify::notices::{Leave, Notice, Progress, State};
use crate::notify::notifier::{Kind, Note, Server, blank, group, line, local_path};
use crate::services::tray::entries;
use dbus::Message;
use dbus::arg::{ArgType, Iter, RefArg};
use resvg::tiny_skia::Pixmap;
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PATH: &str = "/JobViewServer";
/// Short jobs never show.
const DELAY: Duration = Duration::from_millis(500);
/// And what they say changes no oftener than this.
const PACE: Duration = Duration::from_millis(200);
/// KIO's error for a job the user cancelled.
const CANCELED: u32 = 1;
/// Jobs at once; more is a program gone wrong.
const MOST: usize = 64;
const VALUE: usize = 1000;

/// An amount, and how much of it there is in all.
#[derive(Clone, Copy, Default)]
struct Amount {
    done: u64,
    total: u64,
}

/// What a job last showed.
type Shown = (String, String, Progress);

pub struct Job {
    path: String,
    /// The interface its app listens to.
    view: &'static str,
    /// The connection of the app, the only one that may tell of it.
    pub owner: String,
    app: String,
    group: String,
    icon: Option<Arc<Pixmap>>,
    desktop: Option<PathBuf>,
    can_cancel: bool,
    can_pause: bool,
    title: String,
    info: String,
    percent: Option<u8>,
    paused: bool,
    bytes: Amount,
    files: Amount,
    directories: Amount,
    items: Amount,
    speed: u64,
    /// The two description fields: the file it is at, and where that goes.
    fields: [String; 2],
    /// The folder all the files seen so far come from.
    source: Option<PathBuf>,
    destination: String,
    started: Instant,
    /// Of its notice, once shown.
    id: Option<u32>,
    shown: Option<Shown>,
    published: Instant,
    dirty: bool,
}

impl Job {
    fn new(path: String, owner: String, now: Instant) -> Job {
        Job {
            path,
            view: "org.kde.JobViewV2",
            owner,
            app: String::new(),
            group: String::new(),
            icon: None,
            desktop: None,
            can_cancel: false,
            can_pause: false,
            title: String::new(),
            info: String::new(),
            percent: None,
            paused: false,
            bytes: Amount::default(),
            files: Amount::default(),
            directories: Amount::default(),
            items: Amount::default(),
            speed: 0,
            fields: Default::default(),
            source: None,
            destination: String::new(),
            started: now,
            id: None,
            shown: None,
            published: now,
            dirty: true,
        }
    }

    fn due(&self) -> Option<Instant> {
        if !self.dirty {
            return None;
        }
        Some(match self.id {
            None => self.started + DELAY,
            Some(_) => self.published + PACE,
        })
    }

    fn total(&mut self, amount: u64, unit: &str) {
        if let Some(a) = self.amount(unit) {
            a.total = amount;
        }
    }

    fn processed(&mut self, amount: u64, unit: &str) {
        if let Some(a) = self.amount(unit) {
            a.done = amount;
        }
    }

    fn amount(&mut self, unit: &str) -> Option<&mut Amount> {
        Some(match unit {
            "bytes" => &mut self.bytes,
            "files" => &mut self.files,
            "dirs" | "directories" => &mut self.directories,
            "items" => &mut self.items,
            _ => return None,
        })
    }

    /// One entry of `update`.
    fn set(&mut self, name: &str, value: &mut Iter) {
        let text = |v: &mut Iter| line(v.get::<&str>().unwrap_or(""), VALUE);
        match name {
            "title" => self.title = english(line(value.get::<&str>().unwrap_or(""), 100)),
            "infoMessage" => self.info = text(value),
            "percent" => self.percent = number(value).map(|n| n.min(100) as u8),
            "speed" => self.speed = number(value).unwrap_or(0),
            "suspended" => self.paused = value.get::<bool>().unwrap_or(false),
            "descriptionValue1" => _ = self.field(0, text(value)),
            "descriptionValue2" => _ = self.field(1, text(value)),
            "destUrl" => self.destination = url(value),
            _ => {
                if let Some(unit) = name.strip_prefix("processed") {
                    self.processed(number(value).unwrap_or(0), &unit.to_lowercase());
                } else if let Some(unit) = name.strip_prefix("total") {
                    self.total(number(value).unwrap_or(0), &unit.to_lowercase());
                }
            }
        }
    }

    /// Set a description field; false when there is none of that number.
    fn field(&mut self, number: usize, value: String) -> bool {
        if number == 0
            && !value.is_empty()
            && let Some(parent) = as_path(&value).parent()
        {
            let common = self.source.get_or_insert_with(|| parent.to_path_buf());
            while !parent.starts_with(&*common) && common.pop() {}
        }
        self.fields.get_mut(number).map(|field| *field = value).is_some()
    }

    /// The methods of `JobViewV2`, and `update` of the third.
    fn call(&mut self, member: &str, message: &Message) -> Option<Message> {
        let mut args = message.iter_init();
        match member {
            "update" => {
                for (name, mut value) in entries(args.recurse(ArgType::Array)) {
                    self.set(name, &mut value);
                }
            }
            "setTotalAmount" | "setProcessedAmount" => {
                let amount = number(&mut args)?;
                args.next();
                let unit = args.get::<&str>()?;
                match member {
                    "setTotalAmount" => self.total(amount, unit),
                    _ => self.processed(amount, unit),
                }
            }
            "setPercent" => self.percent = number(&mut args).map(|n| n.min(100) as u8),
            "setSpeed" => self.speed = number(&mut args)?,
            "setSuspended" => self.paused = args.get::<bool>()?,
            "setInfoMessage" => self.info = line(args.get::<&str>()?, VALUE),
            "setDescriptionField" | "clearDescriptionField" => {
                let number = number(&mut args)? as usize;
                args.next();
                args.next();
                let value = if member == "setDescriptionField" { line(args.get::<&str>()?, VALUE) } else { String::new() };
                let kept = self.field(number, value);
                self.dirty = true;
                let reply = message.method_return();
                return Some(if member == "setDescriptionField" { reply.append1(kept) } else { reply });
            }
            "setDestUrl" => self.destination = url(&mut args),
            "setElapsedTime" => {}
            _ => return None,
        }
        self.dirty = true;
        Some(message.method_return())
    }

    /// Seconds still to go, when the speed and what is left are known.
    fn left(&self) -> Option<u64> {
        let left = self.bytes.total.checked_sub(self.bytes.done).filter(|&l| l > 0)?;
        (self.speed > 0 && !self.paused).then(|| left.div_ceil(self.speed))
    }

    /// The count of what it works on, and the word for it.
    fn count(&self) -> (u64, &'static str) {
        let of = |a: Amount| a.total.max(a.done);
        let counts = [(of(self.files), "file"), (of(self.items), "item"), (of(self.directories), "folder")];
        counts.into_iter().find(|c| c.0 > 0).unwrap_or((0, "file"))
    }

    /// Where from and where to, as names to say. A job of several is named after their folders.
    fn ends(&self) -> (String, String) {
        let several = self.count().0 > 1;
        let from = match &self.source {
            Some(folder) if several => base(&folder.to_string_lossy()),
            _ => base(&self.fields[0]),
        };
        let mut to = as_path(if self.destination.is_empty() { &self.fields[1] } else { &self.destination });
        // A file, not the folder it goes into.
        let file = if several { self.destination.is_empty() } else { to.file_name().is_some_and(|n| n.to_string_lossy() == from) };
        if file {
            to.pop();
        }
        (from, base(&to.to_string_lossy()))
    }

    fn words(&self) -> (String, String) {
        let title = if self.title.is_empty() { "Working" } else { &self.title };
        let title = match self.count() {
            // Another title may not go before a count.
            (n @ 2.., unit) if VERBS.contains(&title) => format!("{title} {n} {unit}s"),
            _ => title.to_string(),
        };
        let (from, to) = self.ends();
        let mut body = match (from.is_empty(), to.is_empty()) {
            (false, false) => format!("{from} to {to}."),
            (false, true) => format!("{from}."),
            (true, false) => format!("To {to}."),
            (true, true) if self.info.is_empty() => String::new(),
            (true, true) => self.info.clone(),
        };
        if let Some(seconds) = self.left() {
            let (n, unit) = match seconds {
                0..60 => (seconds, "second"),
                60..5400 => ((seconds + 30) / 60, "minute"),
                _ => ((seconds + 1800) / 3600, "hour"),
            };
            let s = if n == 1 { "" } else { "s" };
            body = format!("{body} {n} {unit}{s} left.").trim_start().to_string();
        }
        (title, body)
    }

    /// The words once it is done.
    fn done(&self) -> (String, String) {
        let done = match &*self.title {
            "Copying" => "copied",
            "Moving" => "moved",
            "Deleting" => "deleted",
            "Transferring" => "transferred",
            "Downloading" => "downloaded",
            _ => "done",
        };
        let title = match self.count() {
            (0, unit) => format!("{}{} {done}", unit[..1].to_uppercase(), &unit[1..]),
            (1, unit) => format!("1 {unit} {done}"),
            (n, unit) => format!("{n} {unit}s {done}"),
        };
        let (from, to) = self.ends();
        let body = match (from.is_empty(), to.is_empty()) {
            (false, false) => format!("{from} is on {to}."),
            (false, true) => format!("{from}."),
            _ => String::new(),
        };
        (title, body)
    }

    /// The folder where the files ended up, when it is here.
    fn folder(&self) -> Option<PathBuf> {
        let to = if self.destination.is_empty() { &self.fields[1] } else { &self.destination };
        let path = local_path(to)?;
        if path.is_dir() { Some(path) } else { path.parent().filter(|p| p.is_dir()).map(PathBuf::from) }
    }

    /// A notice with these words.
    fn notice(&self, id: u32, serial: u64, (title, body): (String, String)) -> Notice {
        let body = if body.is_empty() { Vec::new() } else { vec![(body, false)] };
        Notice { id, serial, group: self.group.clone(), app: self.app.clone(), icon: self.icon.clone(), title, body, ..blank() }
    }

    fn progress(&self) -> Progress {
        Progress { percent: self.percent, paused: self.paused, can_pause: self.can_pause, can_cancel: self.can_cancel }
    }
}

/// The titles KIO gives that are turned around when the job is done.
const VERBS: [&str; 5] = ["Copying", "Moving", "Deleting", "Transferring", "Downloading"];

unsafe extern "C" {
    fn dgettext(domain: *const c_char, id: *const c_char) -> *const c_char;
    fn bind_textdomain_codeset(domain: *const c_char, codeset: *const c_char) -> *const c_char;
}

/// Have KIO's translations at hand. Call it while the process has a single thread.
pub fn listen_in_every_language() {
    // SAFETY: strings with an end, and no other thread to read the locale meanwhile.
    unsafe {
        libc::setlocale(libc::LC_MESSAGES, c"".as_ptr());
        bind_textdomain_codeset(c"kio6".as_ptr(), c"UTF-8".as_ptr());
    }
}

/// KIO sends its titles in the user's language, and the shell speaks English.
fn english(title: String) -> String {
    let said = |verb: &str| {
        // The context and the text, as gettext keeps them.
        let id = CString::new(format!("@title job\u{4}{verb}")).ok()?;
        // SAFETY: strings with an end; the answer is one too, and lives as long as `id` or for ever.
        let translated = unsafe { CStr::from_ptr(dgettext(c"kio6".as_ptr(), id.as_ptr())) };
        (translated.to_bytes() == title.as_bytes()).then(|| verb.to_string())
    };
    VERBS.iter().find_map(|verb| said(verb)).unwrap_or(title)
}

fn number(value: &mut Iter) -> Option<u64> {
    use ArgType::{Int16, Int32, Int64, UInt16, UInt32, UInt64};
    let n = matches!(value.arg_type(), Int16 | UInt16 | Int32 | UInt32 | Int64 | UInt64).then(|| value.get_refarg())??;
    // Unsigned ones answer only to the first.
    n.as_u64().or_else(|| u64::try_from(n.as_i64()?).ok())
}

/// A URL sent as a string or inside a variant.
fn url(value: &mut Iter) -> String {
    let inner = value.recurse(ArgType::Variant).and_then(|mut v| v.get::<&str>());
    let url = inner.or_else(|| value.get::<&str>()).unwrap_or("");
    url.chars().take(VALUE * 4).collect()
}

fn as_path(value: &str) -> PathBuf {
    local_path(value).unwrap_or_else(|| PathBuf::from(value))
}

/// The last part of a path or URL, to name it by.
fn base(value: &str) -> String {
    let path = as_path(value);
    path.file_name().map_or_else(|| value.to_string(), |n| n.to_string_lossy().into_owned())
}

impl Server {
    /// Calls to the job server and to the jobs' own objects.
    pub fn job_call(&mut self, message: &Message, path: &str, interface: &str, member: &str) -> Option<Message> {
        let from = message.sender()?.to_string();
        if path == PATH {
            let reply = message.method_return();
            return Some(match (interface, member) {
                (_, "requestView") => {
                    let path = self.request(message, &from, Instant::now())?;
                    reply.append1(dbus::Path::new(path).ok()?)
                }
                ("org.kde.kuiserver", "requiresJobTracker") => reply.append1(false),
                ("org.kde.kuiserver", "registeredJobContacts") => reply.append1(Vec::<String>::new()),
                ("org.kde.kuiserver", "registerService" | "emitJobUrlsChanged") => reply,
                _ => return None,
            });
        }
        let index = self.jobs.iter().position(|j| j.path == path && j.owner == from)?;
        if member == "terminate" {
            let mut args = message.iter_init();
            // The third version names the error by number, the second only says it.
            let (code, text) = match number(&mut args) {
                Some(code) => {
                    args.next();
                    (code as u32, args.get::<&str>().unwrap_or(""))
                }
                None => {
                    let text = args.get::<&str>().unwrap_or("");
                    (if text.is_empty() { 0 } else { u32::MAX }, text)
                }
            };
            let text = line(text, VALUE);
            let job = self.jobs.remove(index);
            self.change(|server, state| server.end(state, job, code, text));
            return Some(message.method_return());
        }
        if member == "setError" {
            // Only the second version: it comes before `terminate`.
            let code: u32 = message.get1()?;
            if code != 0 {
                let job = self.jobs.remove(index);
                self.change(|server, state| server.end(state, job, code, String::new()));
            }
            return Some(message.method_return());
        }
        self.jobs[index].call(member, message)
    }

    /// `requestView`: `(appName, icon, capabilities)` or `(desktopEntry, capabilities, hints)`.
    fn request(&mut self, message: &Message, from: &str, now: Instant) -> Option<String> {
        if self.jobs.len() >= MOST {
            return None;
        }
        let mut args = message.iter_init();
        let name: &str = args.read().ok()?;
        let (desktop_entry, app_icon, capabilities) = match args.arg_type() {
            ArgType::String => ("", args.read::<&str>().ok()?, args.read::<i32>().ok()?),
            _ => (name, "", args.read::<i32>().ok()?),
        };
        let path = format!("{PATH}/JobView_{}", self.serial());
        let mut job = Job::new(path.clone(), from.to_string(), now);
        if app_icon.is_empty() && !desktop_entry.is_empty() {
            job.view = "org.kde.JobViewV3";
        }
        let (desktop, entry_name, entry_icon) = self.entry(desktop_entry);
        job.app = [entry_name.as_deref().unwrap_or(""), name].into_iter().map(|n| line(n, 80)).find(|n| !n.is_empty()).unwrap_or_default();
        job.group = group(desktop_entry, &job.app);
        job.icon = self.icon(app_icon).or_else(|| self.icon(entry_icon.as_deref()?));
        job.desktop = desktop;
        (job.can_cancel, job.can_pause) = (capabilities & 1 != 0, capabilities & 2 != 0);
        // The third version says at once what the job is, and how long it has run already.
        for (name, mut value) in entries(args.recurse(ArgType::Array)) {
            match name {
                "elapsedTime" => {
                    let ran = Duration::from_millis(number(&mut value).unwrap_or(0).min(1000));
                    job.started = now.checked_sub(ran).unwrap_or(now);
                }
                _ => job.set(name, &mut value),
            }
        }
        self.jobs.push(job);
        Some(path)
    }

    pub fn next_tick(&self) -> Option<Instant> {
        self.jobs.iter().filter_map(Job::due).min()
    }

    /// Show what jobs have to show by `now`.
    pub fn tick(&mut self, now: Instant) {
        for i in 0..self.jobs.len() {
            if self.jobs[i].due().is_none_or(|at| at > now) {
                continue;
            }
            let job = &mut self.jobs[i];
            job.dirty = false;
            let (title, body) = job.words();
            let next = (title, body, job.progress());
            if job.shown.as_ref() == Some(&next) {
                continue;
            }
            (job.shown, job.published) = (Some(next.clone()), now);
            self.change(|server, state| server.publish(state, i, next));
        }
    }

    fn publish(&mut self, state: &mut State, index: usize, (title, body, progress): Shown) {
        match self.jobs[index].id {
            Some(id) => {
                // The same serial: the popup does not start again.
                if let Some(at) = state.list.iter().position(|n| n.id == id) {
                    let notice = Arc::make_mut(&mut state.list[at]);
                    notice.body = if body.is_empty() { Vec::new() } else { vec![(body, false)] };
                    (notice.title, notice.progress) = (title, Some(progress));
                }
            }
            None => {
                let (id, serial) = (self.id(state), self.serial());
                let job = &mut self.jobs[index];
                job.id = Some(id);
                let notice = Notice { progress: Some(progress), ..job.notice(id, serial, (title, body)) };
                let note = Note { from: job.owner.clone(), desktop: None, resident: false, default: false, kind: Kind::Job(None) };
                self.show(state, notice, note);
            }
        }
    }

    /// A job ended: `code` 0 is well.
    fn end(&mut self, state: &mut State, job: Job, code: u32, message: String) {
        let before = job.id.filter(|&id| state.find(id).is_some());
        if code == CANCELED || (code == 0 && before.is_none()) {
            if let Some(id) = before {
                self.close(state, id, 2);
            }
            return;
        }
        let id = before.unwrap_or_else(|| self.id(state));
        let serial = self.serial();
        let words = match code {
            0 => job.done(),
            _ => {
                let title = match &*job.title {
                    "Copying" => "Copy failed",
                    "Moving" => "Move failed",
                    "Deleting" => "Delete failed",
                    "Downloading" => "Download failed",
                    _ => "Job failed",
                };
                let message = if message.is_empty() { job.ends().0 } else { message };
                (title.to_string(), message)
            }
        };
        let folder = if code == 0 { job.folder() } else { None };
        let buttons = folder.iter().map(|_| ("open-folder".to_string(), "Open folder".to_string())).collect();
        let notice = Notice { buttons, leave: Leave::Default, ..job.notice(id, serial, words) };
        let note = Note { from: String::new(), desktop: job.desktop, resident: false, default: false, kind: Kind::Job(folder) };
        self.show(state, notice, note);
    }

    /// The app left: what it was doing is over, and nobody will say how.
    pub fn drop_jobs(&mut self, state: &mut State, owner: &str) {
        for job in self.jobs.extract_if(.., |j| j.owner == owner).collect::<Vec<_>>() {
            if let Some(id) = job.id {
                self.close(state, id, 4);
            }
        }
    }

    /// Ask the app of a running job to pause, resume or cancel.
    pub fn ask_job(&mut self, id: u32, signal: &str) {
        let Some(job) = self.jobs.iter().find(|j| j.id == Some(id)) else { return };
        let (path, owner, view) = (job.path.clone(), job.owner.clone(), job.view);
        self.signal(&path, view, signal, &owner, ());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::notices::Command as C;
    use dbus::arg::{PropMap, Variant};
    use dbus::strings::BusName;

    fn props(list: Vec<(&str, Box<dyn RefArg>)>) -> PropMap {
        list.into_iter().map(|(n, v)| (n.to_string(), Variant(v))).collect()
    }

    fn call(server: &mut Server, path: &str, interface: &str, member: &str, args: impl FnOnce(Message) -> Message) -> Option<Message> {
        let mut message = args(Message::new_method_call("a.b", path, interface, member).unwrap());
        message.set_sender(Some(BusName::new(":1.7").unwrap()));
        message.set_serial(1);
        server.job_call(&message, path, interface, member)
    }

    /// The hints and keys as a copy of a folder of 128 files sent them in KIO 6.33.
    fn start(server: &mut Server, elapsed: i64) -> String {
        let hints = props(vec![
            ("title", Box::new("Copying".to_string())),
            ("descriptionValue1", Box::new("/home/u/Photos 2026/a.jpg".to_string())),
            ("descriptionValue2", Box::new("/media/External drive/Photos 2026/a.jpg".to_string())),
            ("destUrl", Box::new("file:///media/External drive".to_string())),
            ("elapsedTime", Box::new(elapsed)),
            ("totalFiles", Box::new(128_u64)),
            ("totalBytes", Box::new(3_000_000_u64)),
        ]);
        let reply = call(server, PATH, "org.kde.JobViewServerV2", "requestView", |m| m.append3("org.kde.dolphin", 3_i32, hints)).unwrap();
        reply.get1::<dbus::Path>().unwrap().to_string()
    }

    fn update(server: &mut Server, path: &str, list: Vec<(&str, Box<dyn RefArg>)>) {
        call(server, path, "org.kde.JobViewV3", "update", |m| m.append1(props(list)));
    }

    /// The job's part of `tick`, on a board of our own.
    fn publish(server: &mut Server, state: &mut State) {
        let next = (server.jobs[0].words().0, server.jobs[0].words().1, server.jobs[0].progress());
        server.publish(state, 0, next);
    }

    #[test]
    fn titles_kio_translated_are_known_and_others_stay() {
        assert_eq!(english("Copying".into()), "Copying");
        assert_eq!(english("Extrayendo archivo".into()), "Extrayendo archivo");
    }

    #[test]
    fn a_job_waits_half_a_second_and_keeps_its_serial_while_it_runs() {
        let (mut server, mut state) = (Server::new(0), State::default());
        let path = start(&mut server, 420);
        let wait = server.next_tick().unwrap().saturating_duration_since(Instant::now());
        assert!(wait <= Duration::from_millis(80), "what KIO waited counts: {wait:?}");
        publish(&mut server, &mut state);
        let first = state.list[0].clone();
        assert_eq!((&*first.title, &*first.body[0].0), ("Copying 128 files", "Photos 2026 to External drive."));
        assert!(first.progress.as_ref().is_some_and(|p| p.can_cancel && p.can_pause));
        update(&mut server, &path, vec![("descriptionValue1", Box::new("/home/u/Photos 2026/sub/b.jpg".to_string())), ("speed", Box::new(20_000_u64)), ("processedBytes", Box::new(600_000_u64)), ("percent", Box::new(20_u32))]);
        publish(&mut server, &mut state);
        let now = &state.list[0];
        assert_eq!((now.id, now.serial), (first.id, first.serial));
        assert_eq!((&*now.body[0].0, now.progress.as_ref().unwrap().percent), ("Photos 2026 to External drive. 2 minutes left.", Some(20)));
    }

    #[test]
    fn a_job_that_ends_well_says_so_only_if_it_was_seen() {
        let (mut server, mut state) = (Server::new(0), State::default());
        let take = |server: &mut Server, path: &str| server.jobs.remove(server.jobs.iter().position(|j| j.path == path).unwrap());
        let path = start(&mut server, 0);
        let job = take(&mut server, &path);
        server.end(&mut state, job, 0, String::new());
        assert!(state.list.is_empty(), "too short to show");
        let path = start(&mut server, 0);
        publish(&mut server, &mut state);
        let before = state.list[0].serial;
        let job = take(&mut server, &path);
        server.end(&mut state, job, 0, String::new());
        let done = &state.list[0];
        assert_eq!((&*done.title, &*done.body[0].0), ("128 files copied", "Photos 2026 is on External drive."));
        assert!(done.progress.is_none() && done.serial > before && done.popup);
    }

    #[test]
    fn a_failed_job_shows_why_and_a_cancelled_one_goes() {
        let (mut server, mut state) = (Server::new(0), State::default());
        let path = start(&mut server, 0);
        call(&mut server, &path, "org.kde.JobViewV3", "terminate", |m| m.append3(2_u32, "No space <b>\u{202e}left", PropMap::new()));
        // `terminate` goes to the process's board; what it does is `end`.
        assert!(server.jobs.is_empty());
        start(&mut server, 0);
        let job = server.jobs.remove(0);
        server.end(&mut state, job, 2, "No space left".into());
        assert_eq!((&*state.list[0].title, &*state.list[0].body[0].0), ("Copy failed", "No space left"));
        state.list.clear();
        start(&mut server, 0);
        publish(&mut server, &mut state);
        let job = server.jobs.remove(0);
        server.end(&mut state, job, CANCELED, String::new());
        assert!(state.list.is_empty());
    }

    #[test]
    fn a_running_job_is_asked_by_signal_and_only_its_app_may_tell_of_it() {
        let (mut server, mut state) = (Server::new(0), State::default());
        let path = start(&mut server, 0);
        publish(&mut server, &mut state);
        let mut other = Message::new_method_call("a.b", &path, "org.kde.JobViewV2", "setPercent").unwrap().append1(9_u32);
        other.set_sender(Some(BusName::new(":1.8").unwrap()));
        other.set_serial(1);
        assert!(server.job_call(&other, &path, "org.kde.JobViewV2", "setPercent").is_none());
        let id = state.list[0].id;
        server.command_for_tests(&mut state, C::Close(id));
        assert!(state.find(id).is_some_and(|n| !n.popup), "a running job only loses its popup");
        server.command_for_tests(&mut state, C::Clear);
        assert!(state.find(id).is_some());
        for command in [C::Pause(id, true), C::Pause(id, false), C::Cancel(id)] {
            server.command_for_tests(&mut state, command);
        }
        let sent: Vec<String> = server.take_sent().iter().map(|m| format!("{} {}", &*m.member().unwrap(), &*m.destination().unwrap())).collect();
        assert_eq!(sent, ["suspendRequested :1.7", "resumeRequested :1.7", "cancelRequested :1.7"]);
        server.drop_jobs(&mut state, ":1.7");
        assert!(state.list.is_empty() && server.jobs.is_empty());
    }
}
