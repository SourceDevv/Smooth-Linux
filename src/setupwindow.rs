//! The setup window (`smooth-linux --setup`): the steps of [`setup`], as switches and buttons.
use crate::setup::{self, Job, Paths, State, Step};
use crate::paint::theme::{self, Theme};
use crate::paint::window::{self, Content, DARK, HEADER, Pen, Turn, key};
use crate::{paint::draw, paint::text, paint::text::Font};
use resvg::tiny_skia::PixmapMut;
use std::error::Error;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

/// Also the name of the menu entry's file, so the window gets its icon.
const APP_ID: &str = "smooth-linux-setup";
const TITLE: &str = "Smooth Linux Setup";

const WIDTH: i32 = 560;
const HEIGHT: i32 = 440;
const MARGIN: i32 = 12;
const CARD: i32 = 62;
const STEP: i32 = 70;
/// Where the first row starts.
const ROWS: i32 = 68;
/// Kept for a row's switch or button.
const SIDE: i32 = 90;
const TEXT_WIDTH: f32 = (WIDTH - 2 * MARGIN - 28 - SIDE - 16) as f32;
const ROW_TEXT: f32 = 11.5;
const RIGHT: i32 = WIDTH - MARGIN;
const WORKING: &str = "Working\u{2026}";

/// Yes, yes, no, no: the terminal's defaults, in the order of [`setup::ORDER`].
const DEFAULTS: [bool; 4] = [true, false, true, false];

/// What can have the focus, in the order Tab takes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Control {
    Main,
    Row(Step),
    Settings,
    Remove,
}

/// The order of the rows, which is the specification's, not the steps'.
const ROW_ORDER: [Step; 4] = [Step::Keys, Step::Notifications, Step::WithoutPlasma, Step::Panels];
const CONTROLS: [Control; 7] = [Control::Main, Control::Row(Step::Keys), Control::Row(Step::Notifications), Control::Row(Step::WithoutPlasma), Control::Row(Step::Panels), Control::Settings, Control::Remove];

#[derive(Debug, PartialEq)]
enum Want {
    Run(Job),
    Settings,
}

fn index(step: Step) -> usize {
    setup::ORDER.iter().position(|&s| s == step).unwrap_or(0)
}

/// The window and its state, without any Wayland.
struct Form {
    /// `None` until it has been read.
    state: Option<State>,
    choices: [bool; 4],
    /// The control whose work is being done.
    busy: Option<Control>,
    /// What waits for a yes.
    confirm: Option<Job>,
    /// In the question, the focus is on the button that goes ahead.
    yes: bool,
    focus: Control,
    keyboard: bool,
    header: bool,
    /// The last result, and whether it is a failure.
    result: Option<(String, bool)>,
    wanted: Option<Want>,
    /// The config directory as shown, `~` for the home.
    config: String,
}

impl Form {
    fn new(config: String) -> Form {
        Form { state: None, choices: DEFAULTS, busy: None, confirm: None, yes: false, focus: Control::Main, keyboard: false, header: false, result: None, wanted: None, config }
    }

    fn top(&self) -> i32 {
        if self.header { HEADER } else { 0 }
    }

    fn status(&self) -> &'static str {
        match &self.state {
            _ if matches!(self.busy, Some(Control::Main | Control::Remove)) => WORKING,
            None => "Checking\u{2026}",
            Some(s) if !s.installed => "Not installed",
            Some(s) if s.other => "This is another version than the installed one",
            Some(s) if s.running => "Installed and running",
            Some(_) => "Installed, not running",
        }
    }

    /// The main button's label and what it does; none when there is nothing to do.
    fn main_action(&self) -> Option<(&'static str, Job)> {
        let state = self.state.as_ref()?;
        match (state.installed, state.other, state.running) {
            (false, ..) => Some(("Install", Job::Install(self.choices))),
            (true, true, _) => Some(("Update", Job::Update)),
            (true, false, false) => Some(("Start", Job::Start)),
            (true, false, true) => None,
        }
    }

    fn visible(&self, control: Control) -> bool {
        match control {
            Control::Main => self.main_action().is_some(),
            Control::Row(Step::Panels) => self.state.as_ref().is_some_and(|s| !s.off && s.panels.is_some()),
            _ => true,
        }
    }

    /// The keys are the shell's: they cannot be given back from here.
    fn done(&self, step: Step) -> bool {
        step == Step::Keys && self.state.as_ref().is_some_and(|s| s.installed && s.held.as_ref().is_some_and(Vec::is_empty))
    }

    fn enabled(&self, control: Control) -> bool {
        let Some(state) = &self.state else { return false };
        if self.busy.is_some() || !self.visible(control) {
            return false;
        }
        // Once installed, nothing is taken from Plasma for a shell that is not running.
        let ready = !state.installed || state.running;
        let without = !state.installed && self.choices[index(Step::WithoutPlasma)];
        match control {
            Control::Main | Control::Settings => true,
            Control::Remove => state.installed,
            Control::Row(Step::Keys) => ready && !self.done(Step::Keys) && state.held.is_some(),
            // The way back is always open.
            Control::Row(Step::WithoutPlasma) => state.off || ready,
            Control::Row(Step::Notifications) => !state.off && !without && ready,
            Control::Row(Step::Panels) => !without && ready,
        }
    }

    /// Whether a row's switch is on.
    fn on(&self, step: Step) -> bool {
        let Some(state) = &self.state else { return false };
        let choice = !state.installed && self.choices[index(step)];
        match step {
            Step::WithoutPlasma => state.off || choice,
            Step::Notifications if state.installed => state.off || (state.running && state.notifications),
            Step::Notifications => state.off || self.choices[index(Step::WithoutPlasma)] || choice,
            Step::Keys | Step::Panels => choice,
        }
    }

    fn name(step: Step) -> &'static str {
        match step {
            Step::Keys => "Super key and shortcuts",
            Step::Notifications => "Notifications",
            Step::WithoutPlasma => "Run without Plasma's shell",
            Step::Panels => "Clear Plasma's panels",
        }
    }

    /// The line under a row's name.
    fn description(&self, step: Step) -> String {
        if self.busy == Some(Control::Row(step)) {
            return WORKING.into();
        }
        let Some(state) = &self.state else { return String::new() };
        let stopped = state.installed && !state.running;
        let without = !state.installed && self.choices[index(Step::WithoutPlasma)];
        match step {
            Step::Keys if self.done(step) => "The shell has its keys. Change them in System Settings > Keyboard > Shortcuts.",
            Step::Keys if state.held.is_none() => "KDE did not say who holds them.",
            Step::Keys if stopped => "Start the shell first. It then takes them from whoever holds them, after a backup.",
            Step::Keys => "Takes them from Plasma or whoever else holds them, after a backup.",
            Step::Notifications if state.off || without => "Always on without Plasma's shell: nobody else can show them.",
            Step::Notifications if stopped => "Start the shell first, for it to show them instead of Plasma.",
            Step::Notifications => "The shell shows them instead of Plasma. Plasma's desktop may restart once: it goes dark for a moment.",
            Step::WithoutPlasma if state.off => "Plasma's panels, widgets and desktop icons are gone. This switch brings them back.",
            Step::WithoutPlasma if stopped => "Start the shell first, or there would be no shell at all.",
            Step::WithoutPlasma => "Plasma's panels, widgets, desktop icons and other tray tools go with it. This switch brings them back.",
            Step::Panels if without => "They go away with Plasma's shell.",
            Step::Panels if stopped => "Start the shell first.",
            Step::Panels => {
                return state.panels.as_ref().map_or(String::new(), |plan| match (plan.remove.len(), plan.keep) {
                    (0, _) => "The panel with the system tray hides itself. A backup is made first.".into(),
                    (n, None) => format!("Removes {n} of Plasma's panels and their widgets, after a backup."),
                    (n, Some(_)) => format!("Removes {n} of Plasma's panels and their widgets, after a backup. The tray's panel stays, hidden."),
                });
            }
        }
        .into()
    }

    /// The question a job asks first: title, explanation and the button that goes ahead.
    fn question(&self, job: Job) -> Option<(&'static str, String, &'static str)> {
        let state = self.state.as_ref()?;
        let backups = format!("{}/smooth-linux/", self.config);
        let without = "Plasma's panels, widgets and desktop icons go with it, and so do the tray tools this shell does not have.";
        let panels = |plan: &setup::Plan| {
            let stays = if plan.keep.is_some() { " The one with the system tray stays and hides itself." } else { "" };
            format!("Panels of Plasma that would be removed, with their widgets: {}.{stays}", plan.remove.len())
        };
        match job {
            Job::Install(choices) => {
                let going = if choices[index(Step::WithoutPlasma)] && !state.off {
                    format!("Plasma's shell is turned off. {without}")
                } else if choices[index(Step::Panels)] && !state.off {
                    panels(state.panels.as_ref()?)
                } else {
                    return None;
                };
                Some(("Install?", format!("{going}\nBackups go to {backups}."), "Install"))
            }
            Job::Turn(Step::WithoutPlasma, true) => Some(("Run without Plasma's shell?", format!("{without}\nPlasma's settings are first copied to {backups}.\nThis switch, or smooth-linux --plasma, brings it back."), "Turn off")),
            Job::Turn(Step::Panels, true) => Some(("Clear Plasma's panels?", format!("{}\nThe panel settings are first copied to {backups}. The commands to restore them go to the terminal or the journal.", panels(state.panels.as_ref()?)), "Clear")),
            Job::Remove => {
                let back = if state.off { "Plasma's shell comes back first. " } else { "" };
                Some(("Remove Smooth Linux?", format!("{back}Plasma gets the notifications and its indicator back, and the program, its service and its menu entry are deleted.\nThe settings file and the backups in {backups} stay."), "Remove"))
            }
            _ => None,
        }
    }

    fn start(&mut self, control: Control, job: Job) {
        (self.busy, self.result) = (Some(control), None);
        self.wanted = Some(Want::Run(job));
    }

    /// Ask, or do at once.
    fn request(&mut self, control: Control, job: Job) {
        if self.question(job).is_some() {
            (self.confirm, self.yes) = (Some(job), false);
        } else {
            self.start(control, job);
        }
    }

    fn activate(&mut self, control: Control) {
        if !self.enabled(control) {
            return;
        }
        let Some(state) = &self.state else { return };
        match control {
            Control::Main => {
                if let Some((_, job)) = self.main_action() {
                    self.request(control, job);
                }
            }
            Control::Settings => self.wanted = Some(Want::Settings),
            Control::Remove => self.request(control, Job::Remove),
            Control::Row(step) => {
                if !state.installed && !(step == Step::WithoutPlasma && state.off) {
                    self.choices[index(step)] ^= true;
                } else {
                    let on = step == Step::Panels || !self.on(step);
                    self.request(control, Job::Turn(step, on));
                }
            }
        }
    }

    fn answer(&mut self, yes: bool) {
        let Some(job) = self.confirm.take() else { return };
        if yes {
            let control = match job {
                Job::Turn(step, _) => Control::Row(step),
                Job::Remove => Control::Remove,
                _ => Control::Main,
            };
            self.start(control, job);
        }
    }

    /// The work ended: how things are now and what to say.
    fn finished(&mut self, state: State, result: (String, bool)) {
        if self.busy == Some(Control::Remove) && !state.installed {
            self.choices = DEFAULTS;
        }
        (self.state, self.busy, self.result) = (Some(state), None, Some(result));
    }

    fn key(&mut self, code: u32, shift: bool) -> Option<bool> {
        self.keyboard = true;
        if self.confirm.is_some() {
            match code {
                key::ESC => self.confirm = None,
                key::TAB | key::UP | key::DOWN => self.yes = !self.yes,
                key::LEFT => self.yes = false,
                key::RIGHT => self.yes = true,
                key::SPACE | key::ENTER | key::KP_ENTER => self.answer(self.yes),
                _ => {}
            }
            return Some(false);
        }
        match code {
            key::ESC => return None,
            key::TAB | key::UP | key::DOWN => {
                let back = code == key::UP || (code == key::TAB && shift);
                let n = CONTROLS.len();
                let mut i = CONTROLS.iter().position(|&c| c == self.focus).unwrap_or(0);
                for _ in 0..n {
                    i = (i + if back { n - 1 } else { 1 }) % n;
                    if self.enabled(CONTROLS[i]) {
                        self.focus = CONTROLS[i];
                        break;
                    }
                }
            }
            key::LEFT | key::RIGHT => {
                if let Control::Row(step) = self.focus
                    && !(step == Step::Panels && self.state.as_ref().is_some_and(|s| s.installed))
                    && self.on(step) != (code == key::RIGHT)
                {
                    self.activate(self.focus);
                }
            }
            key::SPACE | key::ENTER | key::KP_ENTER => self.activate(self.focus),
            _ => {}
        }
        Some(false)
    }

    /// Where a control is: left, top, width and height.
    fn area(&self, control: Control) -> [i32; 4] {
        let bottom = self.top() + HEIGHT - MARGIN - 32;
        match control {
            Control::Main => [RIGHT - 14 - 110, self.top() + 20, 110, 30],
            Control::Row(step) => {
                let row = ROW_ORDER.iter().position(|&s| s == step).unwrap_or(0) as i32;
                [MARGIN, self.top() + ROWS + STEP * row, RIGHT - MARGIN, CARD]
            }
            Control::Settings => [MARGIN, bottom, 120, 32],
            Control::Remove => [RIGHT - 120, bottom, 120, 32],
        }
    }

    /// The question's two buttons.
    fn answers(&self) -> [[i32; 4]; 2] {
        let y = self.top() + HEIGHT - MARGIN - 46;
        [[RIGHT - 14 - 230, y, 110, 30], [RIGHT - 14 - 110, y, 110, 30]]
    }

    fn press(&mut self, x: f32, y: f32) -> bool {
        self.keyboard = false;
        let inside = |[left, top, w, h]: [i32; 4]| (left..left + w).contains(&(x as i32)) && (top..top + h).contains(&(y as i32));
        if self.confirm.is_some() {
            if let Some(i) = self.answers().into_iter().position(inside) {
                self.answer(i == 1);
            }
            return true;
        }
        let Some(control) = CONTROLS.into_iter().find(|&c| self.enabled(c) && inside(self.area(c))) else { return false };
        // The button of an installed row is what acts, not its whole card.
        let button = control == Control::Row(Step::Panels) && self.state.as_ref().is_some_and(|s| s.installed);
        if !button || x >= (RIGHT - 14 - SIDE) as f32 {
            self.focus = control;
            self.activate(control);
        }
        true
    }

    fn lines(pen: Pen, said: &str, width: f32, size: f32, max: usize) -> Vec<text::Line> {
        text::wrap(&[(said.to_string(), false)], width, max, |t, _| pen.width(t, size))
    }

    fn paint(&self, target: &mut PixmapMut, font: Option<&Font>, theme: &Theme, scale: u32) {
        let pen = Pen { font, s: scale as f32 };
        let s = pen.s;
        let accent = theme.accent;
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        let tint = |a: f32| [accent[0], accent[1], accent[2], a];
        let rect = |[x, y, w, h]: [i32; 4]| pen.rect(x as f32, y as f32, w as f32, h as f32);
        let ring = |target: &mut PixmapMut, at: [i32; 4], radius: f32| draw::ring(target, rect(at), radius * s, 2.0 * s, tint(1.0));
        let paragraph = |target: &mut PixmapMut, said: &str, x: f32, middle: f32, width: f32, size: f32, step: f32, max: usize, color: [f32; 4]| {
            let lines = Form::lines(pen, said, width, size, max);
            for (i, line) in lines.iter().enumerate() {
                for (piece, _, at) in line {
                    pen.text(target, piece, x + at, middle + step * i as f32, size, color);
                }
            }
        };
        let button = |target: &mut PixmapMut, label: &str, [x, y, w, h]: [i32; 4], face: [f32; 4], ink: [f32; 4]| {
            pen.button(target, label, x as f32, (x + w) as f32, y as f32 + h as f32 / 2.0, face, ink);
        };
        let top = self.top() as f32;
        let left = (MARGIN + 14) as f32;

        pen.text(target, "Smooth Linux", left, top + 26.0, 18.0, white(0.96));
        pen.text(target, self.status(), left, top + 48.0, 12.0, white(0.7));

        if let Some(job) = self.confirm {
            let Some((title, body, yes)) = self.question(job) else { return };
            let card = [MARGIN, self.top() + ROWS, RIGHT - MARGIN, HEIGHT - ROWS - MARGIN];
            draw::fill(target, rect(card), 14.0 * s, white(0.065));
            pen.text(target, title, left, top + ROWS as f32 + 24.0, 15.0, white(0.96));
            paragraph(target, &body, left, top + ROWS as f32 + 54.0, (RIGHT - MARGIN - 28) as f32, 12.5, 20.0, 12, white(0.82));
            let [no, go] = self.answers();
            button(target, "Cancel", no, white(0.12), white(0.95));
            button(target, yes, go, tint(1.0), DARK);
            if self.keyboard {
                ring(target, if self.yes { go } else { no }, 9.0);
            }
            return;
        }

        let focus = |target: &mut PixmapMut, control: Control, radius: f32| {
            if self.keyboard && self.focus == control && self.enabled(control) {
                ring(target, self.area(control), radius);
            }
        };
        if let Some((label, _)) = self.main_action() {
            let fade = if self.enabled(Control::Main) { 1.0 } else { 0.35 };
            button(target, label, self.area(Control::Main), tint(fade), DARK);
            focus(target, Control::Main, 9.0);
        }
        for step in ROW_ORDER {
            let control = Control::Row(step);
            if !self.visible(control) {
                continue;
            }
            let area = self.area(control);
            let y = area[1] as f32;
            let middle = y + CARD as f32 / 2.0;
            let fade = if self.enabled(control) || self.done(step) || self.busy == Some(control) { 1.0 } else { 0.45 };
            draw::fill(target, rect(area), 14.0 * s, white(0.065));
            focus(target, control, 14.0);
            pen.text(target, Form::name(step), left, y + 16.0, 13.0, white(0.92 * fade));
            paragraph(target, &self.description(step), left, y + 34.0, TEXT_WIDTH, ROW_TEXT, 16.0, 2, white(0.6 * fade));
            let end = (RIGHT - 14) as f32;
            if self.done(step) {
                pen.text(target, "Done", end - pen.width("Done", 12.0), middle, 12.0, tint(1.0));
            } else if step == Step::Panels && self.state.as_ref().is_some_and(|s| s.installed) {
                pen.button(target, "Clear\u{2026}", end - SIDE as f32, end, middle, tint(fade), DARK);
            } else if self.state.is_some() {
                pen.switch(target, end, middle, self.on(step), accent, fade);
            }
        }
        if let Some((said, failed)) = &self.result {
            let color = if *failed { [1.0, 0.62, 0.55, 1.0] } else { white(0.82) };
            paragraph(target, said, left, top + 354.0, (RIGHT - MARGIN - 28) as f32, ROW_TEXT, 16.0, 3, color);
        }
        for (control, label) in [(Control::Settings, "Settings"), (Control::Remove, "Remove")] {
            let fade = if self.enabled(control) { 1.0 } else { 0.35 };
            button(target, label, self.area(control), white(0.09 * fade), white(0.92 * fade));
            focus(target, control, 9.0);
        }
    }
}

/// The last line of a job: what was done, where the backup is, or what went wrong.
fn summary(job: Job, outcome: &Result<(), String>, said: &[String], config: &str, home: &str) -> (String, bool) {
    let short = |path: &str| match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    };
    let backups: Vec<&str> = said.iter().filter_map(|l| l.strip_prefix("Backup: ")).filter_map(|l| l.lines().next()).collect();
    let backup = match backups.as_slice() {
        [] => String::new(),
        [one] => format!(" Backup: {}", short(one)),
        _ => format!(" Backups are in {config}/smooth-linux/."),
    };
    let text = match outcome {
        Err(e) => e.lines().next().unwrap_or_default().to_string(),
        Ok(()) => match job {
            Job::Install(_) => "Installed and running.",
            Job::Update => "Updated and running.",
            Job::Start => "Started.",
            Job::Turn(Step::Keys, _) => "The shell has its keys.",
            Job::Turn(Step::Notifications, true) => "The shell shows the notifications.",
            Job::Turn(Step::Notifications, false) => "Plasma shows the notifications.",
            Job::Turn(Step::WithoutPlasma, true) => "Plasma's shell is off.",
            Job::Turn(Step::WithoutPlasma, false) => "Plasma's shell is back.",
            Job::Turn(Step::Panels, _) => "Plasma's panels were cleared.",
            Job::Remove => "Removed. The settings file and the backups stay. To get the Super key back, reset the \"plasmashell\" shortcuts in System Settings.",
        }
        .into(),
    };
    (text + &backup, outcome.is_err())
}

enum Message {
    /// A reading asked for before the last job is out of date.
    Read(u64, State),
    Done(State, (String, bool)),
}

/// The thread doing a job. Waited for when the window goes, so no step is left half done.
#[derive(Default)]
struct Worker(Option<JoinHandle<()>>);

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

struct Panel {
    form: Form,
    paths: Paths,
    send: Sender<Message>,
    received: Receiver<Message>,
    /// A byte here wakes the window's loop.
    waker: UnixStream,
    woken: UnixStream,
    worker: Worker,
    reading: bool,
    jobs: u64,
}

impl Panel {
    /// Do `work` on a thread of its own, which wakes the loop with what it sends.
    fn spawn(&self, work: impl FnOnce() -> Message + Send + 'static) -> Option<JoinHandle<()>> {
        let (send, waker) = (self.send.clone(), self.waker.try_clone());
        let spawned = std::thread::Builder::new().spawn(move || {
            if send.send(work()).is_ok()
                && let Ok(mut waker) = waker
            {
                let _ = waker.write(&[1]);
            }
        });
        spawned.inspect_err(|e| eprintln!("smooth-linux: cannot start a thread: {e}")).ok()
    }

    fn read(&mut self) {
        if self.reading || self.form.busy.is_some() {
            return;
        }
        let (paths, jobs) = (self.paths.clone(), self.jobs);
        self.reading = self.spawn(move || Message::Read(jobs, setup::read(&paths))).is_some();
    }

    fn run(&mut self, job: Job) {
        let (paths, config) = (self.paths.clone(), self.form.config.clone());
        self.jobs += 1;
        self.reading = false;
        self.worker = Worker(self.spawn(move || {
            let mut said = Vec::new();
            let outcome = setup::perform(&paths, job, &mut |line| {
                setup::say(line);
                said.push(line.to_string());
            });
            if let Err(e) = &outcome {
                setup::say(e);
            }
            let home = std::env::var("HOME").unwrap_or_default();
            Message::Done(setup::read(&paths), summary(job, &outcome, &said, &config, &home))
        }));
        if self.worker.0.is_none() {
            self.form.busy = None;
            self.form.result = Some(("Nothing was done: no thread could be started.".into(), true));
        }
    }

    fn settings() {
        match Command::new(setup::RUNNING).arg("--settings").spawn() {
            // Reap it, so it does not stay behind as a zombie.
            Ok(mut child) => drop(std::thread::Builder::new().spawn(move || child.wait())),
            Err(e) => eprintln!("smooth-linux: cannot open the settings: {e}"),
        }
    }
}

impl Content for Panel {
    fn title(&self) -> &'static str {
        TITLE
    }
    fn size(&self) -> (i32, i32) {
        (WIDTH, self.form.top() + HEIGHT)
    }
    fn set_header(&mut self, header: bool) {
        self.form.header = header;
    }
    fn header(&self) -> bool {
        self.form.header
    }
    fn paint(&self, target: &mut PixmapMut, font: Option<&Font>, theme: &Theme, scale: u32) {
        self.form.paint(target, font, theme, scale);
    }
    fn press(&mut self, x: f32, y: f32) -> bool {
        self.form.press(x, y)
    }
    fn key(&mut self, code: u32, shift: bool) -> Option<bool> {
        self.form.key(code, shift)
    }
    fn focused(&mut self) {
        self.read();
    }
    fn wake(&self) -> Option<BorrowedFd<'_>> {
        Some(self.woken.as_fd())
    }
    fn turn(&mut self) -> Turn {
        let mut turn = Turn::default();
        match self.form.wanted.take() {
            Some(Want::Run(job)) => self.run(job),
            Some(Want::Settings) => Panel::settings(),
            None => {}
        }
        let mut bytes = [0_u8; 16];
        while (&self.woken).read(&mut bytes).is_ok_and(|n| n > 0) {}
        while let Ok(message) = self.received.try_recv() {
            match message {
                Message::Read(jobs, state) if jobs == self.jobs => {
                    self.reading = false;
                    self.form.state = Some(state);
                }
                Message::Read(..) => continue,
                Message::Done(state, result) => self.form.finished(state, result),
            }
            turn.redraw = true;
        }
        turn
    }
}

/// The window, or the terminal's questions when there can be none.
pub fn run() -> Result<(), Box<dyn Error>> {
    let open = || -> Result<_, Box<dyn Error>> {
        // Held until the process ends: one setup window per session.
        let Some(lock) = window::lock("setup")? else { return Ok(None) };
        let paths = Paths::find()?;
        let config = paths.config.to_string_lossy().into_owned();
        let config = match std::env::var("HOME").ok().and_then(|home| config.strip_prefix(&home).map(str::to_string)) {
            Some(rest) => format!("~{rest}"),
            None => config,
        };
        let (send, received) = channel();
        let (waker, woken) = UnixStream::pair()?;
        woken.set_nonblocking(true)?;
        let mut panel = Panel { form: Form::new(config), paths, send, received, waker, woken, worker: Worker::default(), reading: false, jobs: 0 };
        panel.read();
        Ok(Some((window::open(APP_ID, theme::load(), panel)?, lock)))
    };
    match open() {
        Ok(Some((window, _lock))) => window.run(),
        Ok(None) => Ok(()),
        Err(e) => {
            eprintln!("smooth-linux: no window ({e}); asking here instead");
            setup::run()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::Plan;

    fn state(installed: bool, running: bool) -> State {
        State { installed, running, held: Some(vec!["Super".into()]), panels: Some(Plan { keep: Some(1), remove: vec![2, 3] }), ..State::default() }
    }

    fn form(state: State) -> Form {
        let mut form = Form::new("~/.config".into());
        form.state = Some(state);
        form
    }

    const KEYS: Control = Control::Row(Step::Keys);
    const NOTICES: Control = Control::Row(Step::Notifications);
    const WITHOUT: Control = Control::Row(Step::WithoutPlasma);
    const PANELS: Control = Control::Row(Step::Panels);

    fn usable(form: &Form) -> Vec<Control> {
        CONTROLS.into_iter().filter(|&c| form.enabled(c)).collect()
    }

    fn centre(form: &Form, control: Control) -> (f32, f32) {
        let [x, y, w, h] = form.area(control);
        ((x + w / 2) as f32, (y + h / 2) as f32)
    }

    #[test]
    fn each_state_has_its_line_button_and_controls() {
        let mut checking = Form::new("~/.config".into());
        assert_eq!((checking.status(), usable(&checking)), ("Checking\u{2026}", vec![]));
        assert_eq!(checking.key(key::SPACE, false), Some(false));
        assert_eq!(checking.wanted, None);

        let fresh = form(state(false, false));
        assert_eq!((fresh.status(), fresh.main_action().map(|m| m.0)), ("Not installed", Some("Install")));
        assert_eq!(usable(&fresh), [Control::Main, KEYS, NOTICES, WITHOUT, PANELS, Control::Settings]);

        let running = form(state(true, true));
        assert_eq!((running.status(), running.main_action()), ("Installed and running", None));
        assert_eq!(usable(&running), [KEYS, NOTICES, WITHOUT, PANELS, Control::Settings, Control::Remove]);

        let stopped = form(state(true, false));
        assert_eq!((stopped.status(), stopped.main_action().map(|m| m.0)), ("Installed, not running", Some("Start")));
        assert_eq!(usable(&stopped), [Control::Main, Control::Settings, Control::Remove], "nothing is taken for a shell that is not there");

        let other = form(State { other: true, ..state(true, true) });
        assert_eq!((other.status(), other.main_action()), ("This is another version than the installed one", Some(("Update", Job::Update))));

        let off = form(State { off: true, held: Some(vec![]), ..state(true, false) });
        assert!(off.on(Step::Notifications) && !off.enabled(NOTICES) && off.on(Step::WithoutPlasma));
        assert!(off.enabled(WITHOUT), "the way back is always open");
        assert!(!off.visible(PANELS));
        assert!(off.done(Step::Keys) && !off.enabled(KEYS), "keys held are not given back");
        assert!(!form(State { panels: None, ..state(true, true) }).visible(PANELS));
    }

    #[test]
    fn a_first_install_starts_from_the_terminals_defaults() {
        let mut fresh = form(state(false, false));
        assert_eq!(setup::ORDER.map(|s| fresh.on(s)), [true, false, true, false]);
        fresh.activate(KEYS);
        fresh.activate(Control::Main);
        assert_eq!(fresh.wanted, Some(Want::Run(Job::Install([false, false, true, false]))));

        let mut without = form(state(false, false));
        without.activate(WITHOUT);
        assert!(without.on(Step::Notifications) && !without.enabled(NOTICES) && !without.enabled(PANELS));
        without.activate(Control::Main);
        assert_eq!((without.wanted, without.confirm), (None, Some(Job::Install([true, true, true, false]))));
    }

    #[test]
    fn what_takes_something_away_asks_first_and_escape_does_nothing() {
        for (control, job) in [(WITHOUT, Job::Turn(Step::WithoutPlasma, true)), (PANELS, Job::Turn(Step::Panels, true)), (Control::Remove, Job::Remove)] {
            let mut form = form(state(true, true));
            form.focus = control;
            assert_eq!(form.key(key::ENTER, false), Some(false));
            assert_eq!((form.confirm, form.yes, &form.wanted), (Some(job), false, &None));
            assert!(form.question(job).is_some_and(|q| q.1.contains("~/.config/smooth-linux/")));
            assert_eq!(form.key(key::ESC, false), Some(false), "the question closes, not the window");
            assert_eq!((form.confirm, &form.wanted, form.busy), (None, &None, None));
            // The safe button has the focus.
            form.key(key::ENTER, false);
            form.key(key::ENTER, false);
            assert_eq!((form.confirm, &form.wanted), (None, &None));
            form.key(key::ENTER, false);
            form.key(key::TAB, false);
            form.key(key::SPACE, false);
            assert_eq!((form.wanted, form.busy), (Some(Want::Run(job)), Some(control)));
        }
        let mut form = form(state(true, true));
        form.activate(Control::Remove);
        let [no, go] = form.answers();
        form.press(no[0] as f32 + 5.0, no[1] as f32 + 5.0);
        assert_eq!((form.confirm, &form.wanted), (None, &None));
        form.activate(Control::Remove);
        form.press(go[0] as f32 + 5.0, go[1] as f32 + 5.0);
        assert_eq!(form.wanted, Some(Want::Run(Job::Remove)));
    }

    #[test]
    fn the_rest_acts_at_once() {
        for (state, control, job) in [
            (state(true, true), KEYS, Job::Turn(Step::Keys, true)),
            (state(true, true), NOTICES, Job::Turn(Step::Notifications, true)),
            (State { notifications: true, ..state(true, true) }, NOTICES, Job::Turn(Step::Notifications, false)),
            (State { off: true, ..state(true, false) }, WITHOUT, Job::Turn(Step::WithoutPlasma, false)),
            (State { off: true, ..state(false, false) }, WITHOUT, Job::Turn(Step::WithoutPlasma, false)),
            (state(true, false), Control::Main, Job::Start),
        ] {
            let mut form = form(state);
            let (x, y) = centre(&form, control);
            assert!(form.press(x, y));
            assert_eq!((form.wanted, form.confirm), (Some(Want::Run(job)), None));
        }
        let mut form = form(state(true, true));
        let (x, y) = centre(&form, PANELS);
        form.press(x, y);
        assert_eq!(form.confirm, None, "only the button clears");
        form.press((RIGHT - 30) as f32, y);
        assert!(form.confirm.is_some());
    }

    #[test]
    fn controls_are_off_while_working() {
        let mut form = form(state(true, true));
        form.activate(KEYS);
        assert_eq!(usable(&form), []);
        assert_eq!(form.description(Step::Keys), WORKING);
        form.wanted = None;
        let (x, y) = centre(&form, NOTICES);
        assert!(!form.press(x, y));
        assert_eq!(form.wanted, None);
        assert_eq!(form.key(key::ESC, false), None, "the window can still close");
        form.finished(state(true, true), ("Done".into(), false));
        assert!(form.enabled(KEYS));
    }

    #[test]
    fn says_what_was_done_where_the_backup_is_or_what_failed() {
        let said = ["Backup: /home/me/.config/smooth-linux/plasma-backup-1".to_string(), "Took".into()];
        let of = |job, outcome: Result<(), String>, said: &[String]| summary(job, &outcome, said, "~/.config", "/home/me");
        assert_eq!(of(Job::Turn(Step::WithoutPlasma, true), Ok(()), &said), ("Plasma's shell is off. Backup: ~/.config/smooth-linux/plasma-backup-1".into(), false));
        let two = [said[0].clone(), "Backup: /x\nTo restore it:".into()];
        assert_eq!(of(Job::Install([true; 4]), Ok(()), &two).0, "Installed and running. Backups are in ~/.config/smooth-linux/.");
        assert_eq!(of(Job::Start, Err("Not started: no\nmore".into()), &[]), ("Not started: no".into(), true));
    }

    #[test]
    fn every_text_fits() {
        let Some(font) = Font::load("Noto Sans") else { return };
        let pen = Pen { font: Some(&font), s: 1.0 };
        let whole = |said: &str, width: f32, size: f32, max: usize| {
            let lines = Form::lines(pen, said, width, size, max);
            assert!(!lines.iter().flatten().any(|p| p.0.ends_with('\u{2026}')), "{said}");
        };
        for (installed, running, off, held, chosen) in (0..32).map(|i| (i & 1 != 0, i & 2 != 0, i & 4 != 0, i & 8 != 0, i & 16 != 0)) {
            let mut form = form(State { off, held: Some(if held { vec!["Super".into()] } else { vec![] }), ..state(installed, running) });
            form.choices = [chosen; 4];
            for step in ROW_ORDER {
                whole(&form.description(step), TEXT_WIDTH, ROW_TEXT, 2);
            }
            for job in [Job::Install(form.choices), Job::Turn(Step::WithoutPlasma, true), Job::Turn(Step::Panels, true), Job::Remove] {
                if let Some((_, body, _)) = form.question(job) {
                    whole(&body, (RIGHT - MARGIN - 28) as f32, 12.5, 12);
                }
            }
        }
    }
}
