//! `smooth-linux --setup`: install the shell as a user service that starts at login.
use crate::config::{self, Config, Key};
use crate::services::shortcuts::{self, Accel, Id};
use dbus::blocking::Connection;
use std::error::Error;
use std::fs;
use std::io::{BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SERVICE: &str = "smooth-linux.service";
const ENTRY: &str = "smooth-linux-setup.desktop";

const UNIT: &str = "[Unit]
Description=smooth-linux, a glass shell for KDE Plasma
PartOf=graphical-session.target
# Before plasmashell, which would take the notifications and never give them up.
After=plasma-kwin_wayland.service
Before=plasma-plasmashell.service

[Service]
ExecStart=%h/.local/bin/smooth-linux
# plasmashell does not take the notifications back by itself.
ExecStopPost=-%h/.local/bin/smooth-linux --hand-back
Restart=always
RestartSec=2
# Apps opened from the shell are its children: they must outlive it.
KillMode=process
OOMPolicy=continue

[Install]
WantedBy=plasma-workspace.target
";

const PLASMA: &str = "plasma-plasmashell.service";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";

const APPLETS: &str = "plasma-org.kde.plasma.desktop-appletsrc";
const SHELL_RC: &str = "plasmashellrc";
const KEYS: &str = "kglobalshortcutsrc";
const PLASMA_RC: &str = "plasmarc";

/// One line per panel: id, screen, hiding, and whether notifications come from it.
const REPORT: &str = r#"panels().forEach(function (p) {
    var tray = p.widgets().some(function (w) {
        return w.type === "org.kde.plasma.systemtray" || w.type === "org.kde.plasma.notifications";
    });
    print(p.id + " " + p.screen + " " + p.hiding + " " + tray + "\n");
});"#;

#[derive(Debug, PartialEq)]
struct Panel {
    id: u32,
    screen: i32,
    hiding: String,
    tray: bool,
}

/// What to do to Plasma's panels.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Stays and hides itself.
    pub keep: Option<u32>,
    pub remove: Vec<u32>,
}

/// `None` when any line is not understood: half a report could remove the wrong panel.
fn parse(report: &str) -> Option<Vec<Panel>> {
    let lines = report.lines().filter(|l| !l.trim().is_empty());
    lines
        .map(|line| {
            let [id, screen, hiding, tray] = line.split_whitespace().collect::<Vec<_>>().try_into().ok()?;
            Some(Panel { id: id.parse().ok()?, screen: screen.parse().ok()?, hiding: hiding.into(), tray: tray.parse().ok()? })
        })
        .collect()
}

/// Keep one panel with notifications, on the lowest screen (no screen last); `None` when nothing would change.
fn decide(panels: &[Panel]) -> Option<Plan> {
    let kept = panels.iter().filter(|p| p.tray).min_by_key(|p| (p.screen < 0, p.screen, p.id));
    let keep = kept.map(|p| p.id);
    let remove: Vec<u32> = panels.iter().map(|p| p.id).filter(|&id| Some(id) != keep).collect();
    let change = !remove.is_empty() || kept.is_some_and(|p| p.hiding != "autohide");
    change.then_some(Plan { keep, remove })
}

/// Acts only on the ids in the plan.
fn script(plan: &Plan) -> String {
    let keep = plan.keep.map_or(String::new(), |id| format!("\n    else if (p.id === {id}) p.hiding = \"autohide\";"));
    format!("panels().forEach(function (p) {{\n    if ({:?}.indexOf(p.id) >= 0) p.remove();{keep}\n}});", plan.remove)
}

fn evaluate(script: &str) -> Result<String, dbus::Error> {
    let connection = Connection::new_session()?;
    let plasma = connection.with_proxy("org.kde.plasmashell", "/PlasmaShell", Duration::from_secs(5));
    let (printed,): (String,) = plasma.method_call("org.kde.PlasmaShell", "evaluateScript", (script,))?;
    Ok(printed)
}

/// End of input is always no, so a closed terminal changes nothing.
fn ask(question: &str, default: bool) -> std::io::Result<bool> {
    print!("{question} {} ", if default { "[Y/n]" } else { "[y/N]" });
    std::io::stdout().flush()?;
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer)? == 0 {
        println!();
        return Ok(false);
    }
    Ok(match answer.trim().to_ascii_lowercase().as_str() {
        "" => default,
        answer => matches!(answer, "y" | "yes"),
    })
}

/// Put `program` at `to` in one step, so a running copy can be replaced.
fn place(program: &Path, to: &Path) -> std::io::Result<()> {
    if let (Ok(from), Ok(there)) = (program.canonicalize(), to.canonicalize())
        && from == there
    {
        return Ok(());
    }
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = to.with_extension(format!("tmp{}", std::process::id()));
    let copied = fs::copy(program, &temporary)
        .and_then(|_| fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755)))
        .and_then(|_| fs::rename(&temporary, to));
    if copied.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    copied
}

/// Copy Plasma's panel files into a new directory under `config`.
fn backup(config: &Path, seconds: u64) -> Result<PathBuf, Box<dyn Error>> {
    copy_aside(config, &format!("plasma-backup-{seconds}"), APPLETS, &[SHELL_RC])
}

/// Copy `needed`, and what there is of `more`, from `config` into its new directory `name`.
fn copy_aside(config: &Path, name: &str, needed: &str, more: &[&str]) -> Result<PathBuf, Box<dyn Error>> {
    let first = config.join(needed);
    if !first.is_file() {
        return Err(format!("no {} to back up", first.display()).into());
    }
    let dir = config.join("smooth-linux").join(name);
    fs::create_dir_all(config.join("smooth-linux"))?;
    // Fails if it is there: an older backup is never overwritten.
    fs::create_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    fs::copy(first, dir.join(needed))?;
    for file in more {
        if config.join(file).exists() {
            fs::copy(config.join(file), dir.join(file))?;
        }
    }
    Ok(dir)
}

fn systemctl(args: &[&str]) -> Result<(), Box<dyn Error>> {
    let command = format!("systemctl --user {}", args.join(" "));
    let output = Command::new("systemctl").arg("--user").args(args).output().map_err(|e| format!("`{command}`: {e}"))?;
    if !output.status.success() {
        return Err(format!("`{command}` failed: {}", String::from_utf8_lossy(&output.stderr).trim()).into());
    }
    Ok(())
}

/// Switch Plasma's volume and brightness indicator off, so the shell's own is the one shown.
fn plasma_indicator_off() -> Result<(), Box<dyn Error>> {
    let status = Command::new("kwriteconfig6").args(["--notify", "--file", "plasmarc", "--group", "OSD", "--key", "Enabled", "--type", "bool", "false"]).status()?;
    if !status.success() {
        return Err(format!("kwriteconfig6 ended with {status}").into());
    }
    Ok(())
}

fn seconds() -> Result<u64, Box<dyn Error>> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// The process that has the notifications.
fn notifier() -> Result<Option<u32>, Box<dyn Error>> {
    let conn = Connection::new_session()?;
    let bus = conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", Duration::from_secs(2));
    let (owned,): (bool,) = bus.method_call("org.freedesktop.DBus", "NameHasOwner", (NOTIFICATIONS,))?;
    if !owned {
        return Ok(None);
    }
    let (pid,): (u32,) = bus.method_call("org.freedesktop.DBus", "GetConnectionUnixProcessID", (NOTIFICATIONS,))?;
    Ok(Some(pid))
}

/// Restart plasmashell, if it runs: it only takes the notifications, or lets them go, when it
/// starts. Refused while the session ends, as it is being stopped then.
pub fn restart_plasma() -> Result<(), Box<dyn Error>> {
    systemctl(&["--no-block", "--job-mode=fail", "try-restart", PLASMA])
}

/// Whether Plasma's shell is off: masked for this user. Nothing else records it.
fn masked(config: &Path) -> bool {
    fs::read_link(config.join("systemd/user").join(PLASMA)).is_ok_and(|to| to == Path::new("/dev/null"))
}

pub fn plasma_off() -> bool {
    crate::paint::theme::config_dir().is_some_and(|config| masked(&config))
}

/// With Plasma's shell off there is no one else to show the notifications.
pub fn keeps_notifications(settings: &Config) -> bool {
    settings.on(Key::Notifications) || plasma_off()
}

/// Copy what Plasma's shell keeps, before it is turned off.
fn backup_plasma(config: &Path, seconds: u64) -> Result<PathBuf, Box<dyn Error>> {
    let there: Vec<&str> = [APPLETS, SHELL_RC, KEYS, PLASMA_RC].into_iter().filter(|f| config.join(f).is_file()).collect();
    let (first, more) = there.split_first().ok_or("none of Plasma's settings to back up")?;
    copy_aside(config, &format!("plasma-backup-{seconds}"), first, more)
}

/// The shell has Plasma's name while it is off, and plasmashell cannot start until it lets go,
/// which it does on seeing the mask go. Given up on after 2 s: the start says what is wrong.
fn name_let_go() {
    let Ok(conn) = Connection::new_session() else { return };
    let bus = conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", Duration::from_secs(2));
    for _ in 0..40 {
        let owned: Result<(bool,), _> = bus.method_call("org.freedesktop.DBus", "NameHasOwner", ("org.kde.plasmashell",));
        if !matches!(owned, Ok((true,))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Unmask and start, both harmless when it is on already. `wait` is false inside the service's
/// own stop, which the start is ordered after.
fn start_plasma(wait: bool) -> Result<(), Box<dyn Error>> {
    systemctl(&["unmask", PLASMA])?;
    // Not waiting, the shell's process has ended and the name with it.
    if !wait {
        return systemctl(&["--no-block", "start", PLASMA]);
    }
    name_let_go();
    systemctl(&["start", PLASMA])
}

/// `--plasma`: bring Plasma's shell back.
pub fn plasma_back() -> Result<(), Box<dyn Error>> {
    bring_back(&mut say)
}

fn bring_back(say: Say) -> Result<(), Box<dyn Error>> {
    let was_off = plasma_off();
    systemctl(&["unmask", PLASMA])?;
    // The shell holds the notifications it only kept for want of Plasma: it has to let go first.
    if was_off
        && config::path().is_some_and(|path| !config::load(&path).0.on(Key::Notifications))
        && let Err(e) = systemctl(&["try-restart", SERVICE])
    {
        say(&format!("The shell keeps the notifications until it restarts: {e}"));
    }
    start_plasma(true)?;
    say(if was_off { "Plasma's shell is back." } else { "Plasma's shell was on already; it is running." });
    Ok(())
}

fn way_back(say: Say) {
    say("To bring it back:  smooth-linux --plasma");
    say("Without the program:");
    say(&format!("  systemctl --user unmask {PLASMA}"));
    say(&format!("  systemctl --user start {PLASMA}"));
}

/// Back Plasma's settings up and turn its shell off.
fn without_plasma(config: &Path, say: Say) -> Result<(), Box<dyn Error>> {
    let dir = backup_plasma(config, seconds()?)?;
    say(&format!("Backup: {}", dir.display()));
    if let Err(e) = systemctl(&["mask", "--now", PLASMA]) {
        // Masked but not stopped is half a change.
        if masked(config) {
            start_plasma(true)?;
        }
        return Err(e);
    }
    way_back(say);
    // Started with the setting off, it has not asked for the notifications.
    if config::path().is_some_and(|path| !config::load(&path).0.on(Key::Notifications))
        && let Err(e) = systemctl(&["restart", SERVICE])
    {
        say(&format!("Restart the shell for it to show the notifications: {e}"));
    }
    Ok(())
}

/// Whether the shell is gone for good, or as good as: stopped rather than restarted, or crashing
/// right after it starts. `job` is what systemd is doing to the service, if anything.
fn gone(job: Option<&str>, lived: Duration) -> bool {
    match job {
        Some(job) => job == "stop",
        None => lived < Duration::from_secs(5),
    }
}

/// Whether the session stays: its target is up or coming up, and nothing is taking it down.
/// `jobs` is `systemctl list-jobs`, `state` what `is-active graphical-session.target` says.
fn session_goes_on(jobs: &str, state: &str) -> bool {
    const TARGET: &str = "graphical-session.target";
    let mut starting = false;
    for job in jobs.lines() {
        let mut words = job.split_whitespace().skip(1);
        let (Some(unit), Some(kind)) = (words.next(), words.next()) else { continue };
        let session = unit == TARGET || unit == "plasma-workspace.target";
        if (session && kind == "stop") || (kind == "start" && (unit.ends_with("shutdown.target") || unit == "exit.target")) {
            return false;
        }
        starting |= unit == TARGET && kind == "start";
    }
    starting || matches!(state.trim(), "active" | "activating" | "reloading")
}

#[derive(Debug, PartialEq)]
enum HandBack {
    Nothing,
    Notifications,
    Plasma,
}

/// What the end of the service calls for. With Plasma's shell off it comes back, but not at
/// logout, or the trial would end there.
fn owed(off: bool, jobs: &str, state: &str, lived: Duration) -> HandBack {
    let job = jobs.lines().map(|l| l.split_whitespace().collect::<Vec<_>>()).find(|w| w.get(1) == Some(&SERVICE)).and_then(|w| w.get(2).copied());
    match (gone(job, lived), off) {
        (false, _) => HandBack::Nothing,
        (true, false) => HandBack::Notifications,
        (true, true) if session_goes_on(jobs, state) => HandBack::Plasma,
        (true, true) => HandBack::Nothing,
    }
}

/// `--hand-back`: the service ended, and Plasma takes over again if the shell will not return.
pub fn hand_back() -> Result<(), Box<dyn Error>> {
    let read = |args: &[&str]| -> Result<String, Box<dyn Error>> { Ok(String::from_utf8(Command::new("systemctl").arg("--user").args(args).output()?.stdout)?) };
    // "1219 smooth-linux.service restart running"
    let jobs = read(&["list-jobs", "--no-legend"])?;
    let state = read(&["is-active", "graphical-session.target"])?;
    let times = read(&["show", "--value", "-p", "ExecMainStartTimestampMonotonic", "-p", "ExecMainExitTimestampMonotonic", SERVICE])?;
    let mut times = times.split_whitespace().filter_map(|t| t.parse::<u64>().ok());
    let lived = times.next().zip(times.next()).map_or(0, |(a, b)| a.abs_diff(b));
    match owed(plasma_off(), &jobs, &state, Duration::from_micros(lived)) {
        HandBack::Plasma => start_plasma(false)?,
        HandBack::Notifications if notifier()?.is_none() => restart_plasma()?,
        _ => {}
    }
    Ok(())
}

/// The setting changed: plasmashell has to start again to take the notifications or let them go,
/// unless they already are where they should be.
pub fn pass_on(ours: bool) -> Result<(), Box<dyn Error>> {
    match notifier()? {
        Some(pid) if !ours || pid == std::process::id() => Ok(()),
        None if ours => Ok(()),
        _ => restart_plasma(),
    }
}

/// Whether plasmashell is the one showing the notifications.
fn theirs() -> Result<bool, Box<dyn Error>> {
    Ok(notifier()?.and_then(|pid| fs::read_to_string(format!("/proc/{pid}/comm")).ok()).is_some_and(|name| name.trim() == "plasmashell"))
}

/// Give the notifications to the shell, or back to Plasma. The shell follows the setting by itself;
/// Plasma's shell is restarted only when it still has them though the setting says otherwise.
fn notifications(on: bool, say: Say) -> Result<(), Box<dyn Error>> {
    let path = config::path().ok_or("HOME is not set")?;
    let (mut settings, clean) = config::load(&path);
    if settings.on(Key::Notifications) != on {
        settings.set(Key::Notifications, f32::from(u8::from(on)));
        config::save(&path, &settings, clean)?;
    }
    if !on {
        say("Plasma keeps them. Settings > Behavior > Notifications changes that.");
    } else if theirs()? {
        restart_plasma()?;
        // Joins that restart and waits for it: the panels are asked about next.
        systemctl(&["start", PLASMA])?;
        say("To give them back to Plasma: Settings > Behavior > Notifications, or `systemctl --user stop smooth-linux`.");
    }
    Ok(())
}

/// The keys of the shell's shortcuts that others hold.
fn taken(accel: &Accel) -> Result<Vec<(shortcuts::Action, Vec<Id>)>, dbus::Error> {
    let mut taken = Vec::new();
    for action in shortcuts::ALL {
        let holders = accel.others(action.key())?;
        if !holders.is_empty() {
            taken.push((action, holders));
        }
    }
    Ok(taken)
}

/// Back the shortcuts up and give the shell the ones others hold.
fn take_keys(config: &Path, say: Say) -> Result<(), Box<dyn Error>> {
    let accel = Accel::connect()?;
    let taken = taken(&accel)?;
    if taken.is_empty() {
        return Ok(());
    }
    let dir = copy_aside(config, &format!("shortcuts-backup-{}", seconds()?), KEYS, &[])?;
    say(&format!("Backup: {}", dir.display()));
    for (action, holders) in taken {
        let (ours, key) = (action.id(), action.key());
        accel.register(&ours)?;
        for id in holders {
            accel.assign(&id, shortcuts::without(accel.keys(&id)?, key))?;
            say(&format!("Took {} from {}: {}", action.key_name(), id[2], id[3]));
        }
        accel.assign(&ours, shortcuts::with(accel.keys(&ours)?, key))?;
    }
    say("To give them back when uninstalling, reset the \"plasmashell\" shortcuts to default.");
    Ok(())
}

/// What clearing the panels would do now: an error when Plasma does not say what it has.
fn plan() -> Result<Option<Plan>, Box<dyn Error>> {
    let panels = evaluate(REPORT).ok().and_then(|report| parse(&report)).ok_or("Plasma did not say what panels it has, so they were left alone.")?;
    Ok(decide(&panels))
}

fn clear_panels(config: &Path, plan: &Plan, say: Say) -> Result<(), Box<dyn Error>> {
    let dir = backup(config, seconds()?)?;
    let done = evaluate(&script(plan));
    let files: Vec<String> = [APPLETS, SHELL_RC].iter().map(|f| dir.join(f)).filter(|f| f.exists()).map(|f| format!("\"{}\"", f.display())).collect();
    say(&format!("Backup: {}\nTo restore it:", dir.display()));
    say("  systemctl --user stop plasma-plasmashell.service");
    say(&format!("  cp {} \"{}/\"", files.join(" "), config.display()));
    say("  systemctl --user start plasma-plasmashell.service");
    done?;
    Ok(())
}

/// Where a line to the user goes.
pub type Say<'a> = &'a mut dyn FnMut(&str);

/// A line to the terminal or, started from the menu, the journal. Never a panic: a terminal closed
/// in the middle of a step must not end it there.
pub fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// What is chosen besides installing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Keys,
    WithoutPlasma,
    Notifications,
    Panels,
}

/// The order both versions go through them.
pub const ORDER: [Step; 4] = [Step::Keys, Step::WithoutPlasma, Step::Notifications, Step::Panels];

impl Step {
    /// Without Plasma's shell there is no one to give the notifications to, and no panels to ask about.
    fn applies(self, off: bool) -> bool {
        !(off && matches!(self, Step::Notifications | Step::Panels))
    }

    /// What a failure of this step is introduced with.
    fn failed(self) -> &'static str {
        match self {
            Step::Keys => "The shortcuts were not set up",
            Step::WithoutPlasma => "Plasma's shell was left on",
            Step::Notifications => "The notifications were left as they are",
            Step::Panels => "The panels were left as they are",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Job {
    /// The first install, with what was chosen, in the order of [`ORDER`].
    Install([bool; 4]),
    /// Copy this program over the installed one and restart the shell.
    Update,
    Start,
    Turn(Step, bool),
    Remove,
}

/// The steps a first install goes on to, and whether each is turned on or left to Plasma.
fn chosen(choices: [bool; 4], off: bool) -> impl Iterator<Item = (Step, bool)> {
    ORDER.into_iter().zip(choices).filter(move |&(step, on)| step.applies(off) && (on || step == Step::Notifications))
}

/// Do one job. An error is one sentence; what went before it has been said already.
pub fn perform(paths: &Paths, job: Job, say: Say) -> Result<(), String> {
    match job {
        Job::Install(choices) => {
            install(paths, say).map_err(|e| format!("Not installed: {e}"))?;
            let mut failed = None;
            for step in ORDER {
                // Looked at again before each: turning Plasma off takes the later ones away.
                if let Some((_, on)) = chosen(choices, plasma_off()).find(|(s, _)| *s == step)
                    && let Err(e) = apply(paths, step, on, say)
                {
                    let text = format!("{}: {e}", step.failed());
                    say(&text);
                    failed.get_or_insert(text);
                }
            }
            failed.map_or(Ok(()), |text| Err(format!("Installed and running, but not all of it. {text}")))
        }
        Job::Update => install(paths, say).map_err(|e| format!("Not updated: {e}")),
        Job::Start => start(say).map_err(|e| format!("Not started: {e}")),
        Job::Turn(step, on) => apply(paths, step, on, say).map_err(|e| format!("{}: {e}", step.failed())),
        Job::Remove => remove(paths, say),
    }
}

fn apply(paths: &Paths, step: Step, on: bool, say: Say) -> Result<(), Box<dyn Error>> {
    match (step, on) {
        (Step::Keys, true) => take_keys(&paths.config, say),
        (Step::WithoutPlasma, true) => without_plasma(&paths.config, say),
        (Step::WithoutPlasma, false) => bring_back(say),
        (Step::Notifications, on) => notifications(on, say),
        (Step::Panels, true) => plan()?.map_or(Ok(()), |plan| clear_panels(&paths.config, &plan, say)),
        // Keys cannot be given back, nor panels put back, from here.
        (Step::Keys | Step::Panels, false) => Ok(()),
    }
}

/// The installed program, its unit and its menu entry, and the config directory.
#[derive(Clone)]
pub struct Paths {
    pub config: PathBuf,
    program: PathBuf,
    unit: PathBuf,
    entry: PathBuf,
}

impl Paths {
    pub fn find() -> Result<Paths, Box<dyn Error>> {
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
        let config = crate::paint::theme::config_dir().ok_or("HOME is not set")?;
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/share"));
        Ok(Paths {
            program: home.join(".local/bin/smooth-linux"),
            unit: config.join("systemd/user").join(SERVICE),
            entry: data.join("applications").join(ENTRY),
            config,
        })
    }
}

/// This program's file, even once it has been deleted.
pub const RUNNING: &str = "/proc/self/exe";

/// The menu entry of the setup window of the program at `program`.
fn entry(program: &str) -> String {
    // Quoted as an argument, then escaped as a string value.
    let mut quoted = String::new();
    for c in program.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.extend(['\\', c]),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    let quoted = quoted.replace('\\', "\\\\");
    format!("[Desktop Entry]\nType=Application\nName=Smooth Linux Setup\nComment=Install, update or remove Smooth Linux\nExec=\"{quoted}\" --setup\nIcon=preferences-system\nTerminal=false\nCategories=Settings;System;\n")
}

/// Start the installed service and see that it stays up.
fn restart() -> Result<(), Box<dyn Error>> {
    systemctl(&["enable", SERVICE])?;
    systemctl(&["restart", SERVICE])?;
    std::thread::sleep(Duration::from_secs(1));
    systemctl(&["is-active", SERVICE]).map_err(|e| format!("the shell did not stay up ({e}); see `journalctl --user -u smooth-linux`"))?;
    Ok(())
}

fn start(say: Say) -> Result<(), Box<dyn Error>> {
    restart()?;
    say("Started.");
    Ok(())
}

/// Copy the program, add its service and menu entry, and start it.
fn install(paths: &Paths, say: Say) -> Result<(), Box<dyn Error>> {
    let Paths { program, unit, entry: desktop, config } = paths;
    place(Path::new(RUNNING), program).map_err(|e| format!("cannot copy to {}: {e}", program.display()))?;
    fs::create_dir_all(config.join("systemd/user"))?;
    fs::write(unit, UNIT).map_err(|e| format!("cannot write {}: {e}", unit.display()))?;
    let written = desktop.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(desktop, entry(&program.to_string_lossy())));
    if let Err(e) = written {
        say(&format!("There is no menu entry: cannot write {}: {e}", desktop.display()));
    }
    systemctl(&["daemon-reload"])?;
    restart()?;
    say("Installed and running.");
    if let Err(e) = plasma_indicator_off() {
        say(&format!("Plasma's volume and brightness indicator is still on: {e}"));
    }
    Ok(())
}

/// Plasma first, so that stopping the service leaves a desktop behind.
fn remove(paths: &Paths, say: Say) -> Result<(), String> {
    let stopped = |at: &str, e: &dyn std::fmt::Display| format!("Removing stopped at {at}: {e}");
    if masked(&paths.config) {
        bring_back(say).map_err(|e| stopped("bringing Plasma's shell back", &e))?;
    }
    let indicator = Command::new("kwriteconfig6").args(["--notify", "--file", PLASMA_RC, "--group", "OSD", "--key", "Enabled", "--delete"]).status();
    match indicator {
        Ok(status) if status.success() => {}
        Ok(status) => return Err(stopped("Plasma's indicator", &status)),
        Err(e) => return Err(stopped("Plasma's indicator", &e)),
    }
    // Stopping it gives the notifications back to Plasma.
    systemctl(&["disable", "--now", SERVICE]).map_err(|e| stopped("disabling the service", &e))?;
    for file in [&paths.program, &paths.unit, &paths.entry] {
        match fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(stopped(&format!("deleting {}", file.display()), &e)),
            _ => {}
        }
    }
    systemctl(&["daemon-reload"]).map_err(|e| stopped("reloading systemd", &e))?;
    say("Removed. The settings file and the backups stay.");
    say("To give the Super key and shortcuts back, reset the \"plasmashell\" shortcuts in System Settings.");
    Ok(())
}

/// How things are, for the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub installed: bool,
    pub running: bool,
    /// The installed program is not this one.
    pub other: bool,
    /// The keys others hold; `None` when KDE did not say.
    pub held: Option<Vec<String>>,
    /// The shell shows the notifications.
    pub notifications: bool,
    /// Plasma's shell is off.
    pub off: bool,
    /// What clearing Plasma's panels would do, if anything.
    pub panels: Option<Plan>,
}

fn same(a: &Path, b: &Path) -> bool {
    let size = |p: &Path| fs::metadata(p).map(|m| m.len()).ok();
    size(a) == size(b) && matches!((fs::read(a), fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

/// Changes nothing. Asks systemd, KDE and the bus, so it takes a moment.
pub fn read(paths: &Paths) -> State {
    let installed = paths.unit.exists();
    let off = masked(&paths.config);
    let held = Accel::connect().and_then(|accel| taken(&accel)).ok();
    let setting = config::path().is_none_or(|path| config::load(&path).0.on(Key::Notifications));
    State {
        installed,
        running: installed && systemctl(&["is-active", SERVICE]).is_ok(),
        other: installed && !same(Path::new(RUNNING), &paths.program),
        held: held.map(|taken| taken.iter().map(|(action, _)| action.key_name()).collect()),
        notifications: off || (setting && !theirs().unwrap_or(false)),
        off,
        panels: if off { None } else { plan().ok().flatten() },
    }
}

/// `--setup --terminal`, or `--setup` alone: whether to ask in the terminal.
pub fn in_terminal(argument: Option<&str>) -> Result<bool, String> {
    match argument {
        None => Ok(false),
        Some("--terminal") => Ok(true),
        Some(other) => Err(format!("unknown argument {other}; --setup takes only --terminal")),
    }
}

/// Ask about one step and do it.
fn offer(paths: &Paths, step: Step) -> Result<(), Box<dyn Error>> {
    match step {
        Step::Keys => {
            let taken = taken(&Accel::connect()?)?;
            if taken.is_empty() {
                return Ok(());
            }
            let held: Vec<String> = taken.iter().map(|(action, _)| action.key_name()).collect();
            println!("\nPlasma or another program holds {}.", held.join(", "));
            if ask("Use the Super key for the shell?", true)? {
                apply(paths, step, true, &mut say)?;
            } else {
                println!("Those shortcuts of the shell were left without a key.");
            }
            println!("Change them in System Settings > Keyboard > Shortcuts.");
        }
        Step::WithoutPlasma => {
            if plasma_off() {
                println!("\nPlasma's shell is off.");
                way_back(&mut say);
                return Ok(());
            }
            println!("\nPlasma's own shell can be turned off as a trial. Its panels, widgets and desktop icons go with it, and so do the tray tools this shell does not have. It can be undone.");
            if ask("Run without Plasma's shell?", false)? {
                apply(paths, step, true, &mut say)?;
            }
        }
        Step::Notifications => {
            let path = config::path().ok_or("HOME is not set")?;
            if !config::load(&path).0.on(Key::Notifications) || !theirs()? {
                return Ok(());
            }
            println!("\nPlasma still shows the notifications. For the shell to show them, Plasma's desktop restarts once: it goes dark for a moment, and open windows stay.");
            let yes = ask("Show notifications with the shell?", true)?;
            apply(paths, step, yes, &mut say)?;
        }
        Step::Panels => {
            let plan = match plan() {
                Ok(Some(plan)) => plan,
                Ok(None) => return Ok(()),
                Err(e) => {
                    println!("{e}");
                    return Ok(());
                }
            };
            println!("\nPlasma's own panels: {} would be removed.", plan.remove.len());
            if plan.keep.is_some() {
                println!("The one with the system tray stays and hides itself, because the clipboard and Plasma's other tray tools live in it.");
            }
            println!("Widgets on removed panels go with them. A backup of the panel settings is made first.");
            if ask("Clear Plasma's panels?", false)? {
                // The plan that was just shown, not one read again.
                clear_panels(&paths.config, &plan, &mut say)?;
            }
        }
    }
    Ok(())
}

/// Setup asked in the terminal.
pub fn run() -> Result<(), Box<dyn Error>> {
    let paths = Paths::find()?;
    let Paths { program, unit, entry, .. } = &paths;

    println!("smooth-linux setup\n");
    println!("  1. Copy the program to {}", program.display());
    println!("  2. Add a user service that starts it at login and restarts it if it stops");
    println!("  3. Show the shell's volume and brightness indicator instead of Plasma's");
    println!("  4. Optionally use the Super key and Meta shortcuts (asked separately)");
    println!("  5. Optionally run without Plasma's shell (asked separately)");
    println!("  6. Optionally show the notifications instead of Plasma (asked separately)");
    println!("  7. Optionally clear Plasma's own panels (asked separately)\n");
    println!("Close any copy you started by hand first, or two will show.\n");
    if unit.exists() {
        println!("It is already installed: updating it and restarting the shell.");
    } else if !ask("Install?", true)? {
        println!("Nothing was changed.");
        return Ok(());
    }

    install(&paths, &mut say)?;
    // After the shell is known to run, so no key is left with nothing behind it.
    for step in ORDER {
        if step.applies(plasma_off())
            && let Err(e) = offer(&paths, step)
        {
            if step == Step::Panels {
                return Err(e);
            }
            println!("{}: {e}", step.failed());
        }
    }

    println!("\nUpdate:  run setup again");
    println!("Log:     journalctl --user -u smooth-linux");
    println!("Stop:    systemctl --user stop smooth-linux");
    println!("Remove:  systemctl --user disable --now smooth-linux");
    println!("         rm \"{}\" \"{}\" \"{}\"", program.display(), unit.display(), entry.display());
    println!("         kwriteconfig6 --notify --file plasmarc --group OSD --key Enabled --delete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_install_takes_the_choices_in_the_terminals_order() {
        use Step::{Keys, Notifications, Panels, WithoutPlasma};
        let steps = |choices, off| chosen(choices, off).collect::<Vec<_>>();
        assert_eq!(steps([true; 4], false), [(Keys, true), (WithoutPlasma, true), (Notifications, true), (Panels, true)]);
        assert_eq!(steps([true, true, false, false], false), [(Keys, true), (WithoutPlasma, true), (Notifications, false)]);
        assert_eq!(steps([false; 4], false), [(Notifications, false)], "the setting is written when refused");
        assert_eq!(steps([true; 4], true), [(Keys, true), (WithoutPlasma, true)], "nothing left to give or clear");
    }

    #[test]
    fn the_menu_entry_runs_the_setup_of_any_path() {
        for path in ["/home/me/.local/bin/smooth-linux", "/home/a b/\"q\" `x` $HOME \\ 100/smooth-linux"] {
            let text = entry(path);
            let exec = text.lines().find_map(|l| l.strip_prefix("Exec=")).unwrap();
            assert_eq!(crate::launcher::exec::parse(exec, &crate::launcher::exec::Fields::default()).unwrap(), [path, "--setup"], "{exec}");
        }
        // Launchers undo this even inside quotes.
        assert!(entry("/a/100%/b").contains("/a/100%%/b"));
    }

    #[test]
    fn setup_asks_in_the_terminal_only_when_told() {
        assert_eq!(in_terminal(None), Ok(false));
        assert_eq!(in_terminal(Some("--terminal")), Ok(true));
        assert!(in_terminal(Some("--termnal")).is_err());
    }

    fn panel(id: u32, screen: i32, hiding: &str, tray: bool) -> Panel {
        Panel { id, screen, hiding: hiding.into(), tray }
    }

    #[test]
    fn the_notifications_go_back_only_when_the_shell_does_not_return() {
        let (short, long) = (Duration::from_secs(1), Duration::from_secs(60));
        assert!(gone(Some("stop"), long));
        assert!(!gone(Some("restart"), short), "an update");
        assert!(!gone(None, long), "a crash: systemd starts it again");
        assert!(gone(None, short), "it cannot start");
    }

    #[test]
    fn plasma_comes_back_when_the_shell_ends_but_the_session_goes_on() {
        use HandBack::{Nothing, Notifications, Plasma};
        let (short, long) = (Duration::from_secs(1), Duration::from_secs(60));
        let job = |unit: &str, kind: &str| format!("7 {unit} {kind} waiting\n");
        let stop = job(SERVICE, "stop");
        assert_eq!(owed(true, &stop, "active\n", long), Plasma, "the user stops it");
        assert_eq!(owed(true, "", "active\n", short), Plasma, "crash loop");
        let early = job("graphical-session.target", "start");
        assert_eq!(owed(true, &early, "inactive\n", short), Plasma, "crash loop at login");
        assert_eq!(owed(true, &job(SERVICE, "restart"), "active\n", short), Nothing, "update");
        assert_eq!(owed(true, "", "active\n", long), Nothing, "one crash");
        for (unit, kind) in [("graphical-session.target", "stop"), ("plasma-workspace.target", "stop"), ("shutdown.target", "start"), ("plasma-shutdown.target", "start"), ("exit.target", "start")] {
            assert_eq!(owed(true, &(stop.clone() + &job(unit, kind)), "active\n", long), Nothing, "{unit}");
        }
        for state in ["deactivating\n", "inactive\n", ""] {
            assert_eq!(owed(true, &stop, state, long), Nothing, "{state}");
        }
        // With Plasma on, as before: the session does not matter here.
        assert_eq!(owed(false, &stop, "inactive\n", long), Notifications);
        assert_eq!(owed(false, "", "active\n", short), Notifications);
        assert_eq!(owed(false, &job(SERVICE, "restart"), "active\n", short), Nothing);
        assert_eq!(owed(false, "", "active\n", long), Nothing);
    }

    #[test]
    fn plasma_is_off_only_when_masked_and_is_backed_up_first() {
        let dir = crate::launcher::pins::scratch("setup-plasma");
        assert!(!masked(&dir));
        fs::create_dir_all(dir.join("systemd/user")).unwrap();
        let unit = dir.join("systemd/user").join(PLASMA);
        fs::write(&unit, "").unwrap();
        assert!(!masked(&dir), "a unit of the user's own");
        fs::remove_file(&unit).unwrap();
        std::os::unix::fs::symlink("/dev/null", &unit).unwrap();
        assert!(masked(&dir));
        assert!(backup_plasma(&dir, 1).is_err(), "nothing to back up");
        for file in [SHELL_RC, KEYS, PLASMA_RC] {
            fs::write(dir.join(file), file).unwrap();
        }
        let copy = backup_plasma(&dir, 2).unwrap();
        for file in [SHELL_RC, KEYS, PLASMA_RC] {
            assert_eq!(fs::read_to_string(copy.join(file)).unwrap(), file);
        }
        assert!(!copy.join(APPLETS).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_the_tray_panel_on_the_lowest_screen() {
        let panels = [panel(1, -1, "none", true), panel(2, 1, "none", true), panel(3, 0, "none", true)];
        assert_eq!(decide(&panels), Some(Plan { keep: Some(3), remove: vec![1, 2] }));
    }

    #[test]
    fn removes_every_panel_when_none_has_the_tray() {
        let panels = [panel(1, 0, "none", false), panel(2, 1, "autohide", false)];
        assert_eq!(decide(&panels), Some(Plan { keep: None, remove: vec![1, 2] }));
    }

    #[test]
    fn leaves_a_lone_hidden_tray_panel_alone() {
        assert_eq!(decide(&[panel(1, 0, "autohide", true)]), None);
        assert_eq!(decide(&[]), None);
    }

    #[test]
    fn reads_the_panel_report_or_none_of_it() {
        assert_eq!(parse("2 0 none true\n\n7 -1 autohide false\n"), Some(vec![panel(2, 0, "none", true), panel(7, -1, "autohide", false)]));
        assert_eq!(parse("2 0 none true\nTypeError: x\n"), None);
    }

    #[test]
    fn replaces_the_program_in_place() {
        let dir = crate::launcher::pins::scratch("setup-place");
        let (new, old) = (dir.join("new"), dir.join("bin/smooth-linux"));
        fs::write(&new, "new").unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        fs::write(&old, "old").unwrap();
        place(&new, &old).unwrap();
        place(&old, &old).unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"new");
        assert_eq!(fs::metadata(&old).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_dir(dir.join("bin")).unwrap().count(), 1, "no temporary file left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backs_up_both_files_and_never_over_an_older_backup() {
        let dir = crate::launcher::pins::scratch("setup-backup");
        assert!(backup(&dir, 1).is_err(), "no appletsrc");
        fs::write(dir.join(APPLETS), "a").unwrap();
        fs::write(dir.join(SHELL_RC), "b").unwrap();
        let copy = backup(&dir, 1).unwrap();
        assert_eq!((fs::read(copy.join(APPLETS)).unwrap(), fs::read(copy.join(SHELL_RC)).unwrap()), (b"a".to_vec(), b"b".to_vec()));
        fs::write(dir.join(APPLETS), "changed").unwrap();
        assert!(backup(&dir, 1).is_err());
        assert_eq!(fs::read(copy.join(APPLETS)).unwrap(), b"a");
        fs::remove_dir_all(dir).unwrap();
    }
}
