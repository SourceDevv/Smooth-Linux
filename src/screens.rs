//! One shell per screen, each on a thread with its own connection to the compositor. The main
//! thread only follows the screens; [`Link`] is what the shells have in common.
use crate::notify::chime::Ringing;
use crate::services::shortcuts::{self, Action};
use crate::sys;
use crate::pills::timer::Timer;
use rustix::pipe::{PipeFlags, pipe_with};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};

/// A panel opened on another screen.
pub const PANEL: u8 = b'p';
/// The countdown was started, paused, stopped or ran out.
pub const TIMER: u8 = b't';
/// Tells Settings which screen it was opened from, by connector name.
pub const SCREEN: &str = "SMOOTH_SCREEN";

#[derive(Default)]
pub struct Shared {
    timer: Option<Timer>,
    /// The pipe that wakes each shell, by the global name of its output.
    peers: HashMap<u32, OwnedFd>,
    /// The connector name of each, once its shell knows it.
    names: HashMap<u32, String>,
    /// Which windows ask for attention, and which were heard.
    ringing: Ringing,
    /// Where each shows its pills, in global logical pixels.
    pills: HashMap<u32, Vec<[i32; 4]>>,
}

/// A shell's end of what they share.
pub struct Link {
    id: u32,
    shared: Arc<Mutex<Shared>>,
    wake: OwnedFd,
}

impl Link {
    pub fn join(shared: &Arc<Mutex<Shared>>, id: u32) -> std::io::Result<Link> {
        let (wake, poke) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        let link = Link { id, shared: shared.clone(), wake };
        link.shared().peers.insert(id, poke);
        Ok(link)
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        // A panic aborts, so no lock is ever left poisoned.
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Readable when another shell said something.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    /// Say which screen this shell is on, so a shortcut can find it.
    pub fn name(&self, name: String) {
        self.shared().names.insert(self.id, name);
    }

    /// Say whether a window asks for attention; true for the one shell that is to sound it.
    pub fn hear(&self, uuid: &str, asking: bool) -> bool {
        self.shared().ringing.hear(uuid, asking, Instant::now())
    }

    /// Say where this shell shows its pills, for a window dragged onto another screen.
    pub fn show_pills(&self, pills: Vec<[i32; 4]>) {
        self.shared().pills.insert(self.id, pills);
    }

    /// The pills of every screen.
    pub fn pills(&self) -> Vec<[i32; 4]> {
        self.shared().pills.values().flatten().copied().collect()
    }

    /// What was said since last asked: whether a panel opened on another screen, whether the timer
    /// changed, and the shortcuts pressed for this one.
    pub fn heard(&self) -> (bool, bool, Vec<Action>) {
        let (mut panel, mut timer, mut keys, mut said) = (false, false, Vec::new(), [0; 64]);
        while let Ok(n @ 1..) = rustix::io::read(&self.wake, &mut said) {
            panel |= said[..n].contains(&PANEL);
            timer |= said[..n].contains(&TIMER);
            keys.extend(said[..n].iter().filter_map(|&b| Action::from_byte(b)));
        }
        (panel, timer, keys)
    }

    pub fn tell(&self, what: u8) {
        for (_, poke) in self.shared().peers.iter().filter(|(id, _)| **id != self.id) {
            // A full pipe belongs to a shell that has plenty to wake up for.
            let _ = rustix::io::write(poke, &[what]);
        }
    }

    pub fn timer(&self) -> Option<Timer> {
        self.shared().timer
    }

    pub fn set_timer(&self, timer: Option<Timer>) {
        self.shared().timer = timer;
        self.tell(TIMER);
    }

    /// Whether this shell is the one to say that `timer` ran out; only one is.
    pub fn ring(&self, timer: Timer) -> bool {
        let ours = self.shared().timer.take_if(|t| *t == timer).is_some();
        if ours {
            self.tell(TIMER);
        }
        ours
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let mut shared = self.shared();
        shared.peers.remove(&self.id);
        shared.names.remove(&self.id);
        shared.pills.remove(&self.id);
    }
}

/// The shell on the screen called `wanted`, or else any.
fn pick(shells: &HashMap<u32, OwnedFd>, names: &HashMap<u32, String>, wanted: Option<&str>) -> Option<u32> {
    let named = shells.keys().find(|id| wanted.is_some() && names.get(id).map(String::as_str) == wanted);
    named.or_else(|| shells.keys().min()).copied()
}

/// Hand the shortcut `what` to the shell of one screen.
pub fn press(shared: &Mutex<Shared>, screen: Option<&str>, what: u8) {
    let shared = shared.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(poke) = pick(&shared.peers, &shared.names, screen).and_then(|id| shared.peers.get(&id)) {
        let _ = rustix::io::write(poke, &[what]);
    }
}

/// The main thread's state: the list of globals keeps itself up to date.
struct Watch;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Watch {
    fn event(_: &mut Watch, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Watch>) {}
}

/// Run `shell` for every screen there is and every one that appears, until the compositor goes or
/// no screen there is can have one.
pub fn run(shell: fn(u32, Link) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let conn = Connection::connect_to_env().map_err(|e| format!("cannot connect to Wayland: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Watch>(&conn)?;
    let shared = Arc::new(Mutex::new(Shared::default()));
    shortcuts::start(shared.clone());
    let (woken, wake) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
    let wake = Arc::new(wake);
    let (fail, failures) = channel();
    let (mut started, mut failed) = (HashSet::new(), HashSet::new());
    loop {
        let outputs: HashSet<u32> = globals.contents().with_list(|list| list.iter().filter(|g| g.interface == "wl_output").map(|g| g.name).collect());
        // A screen that comes back has a new name, even while its old shell is still closing.
        started.retain(|id| outputs.contains(id));
        failed.retain(|id| outputs.contains(id));
        for &id in &outputs {
            if !started.insert(id) {
                continue;
            }
            let (link, fail, wake) = (Link::join(&shared, id)?, fail.clone(), wake.clone());
            // As much stack as a main thread has.
            std::thread::Builder::new().name(format!("screen-{id}")).stack_size(8 << 20).spawn(move || {
                if let Err(e) = shell(id, link) {
                    eprintln!("smooth-linux: {e}");
                    let _ = fail.send(id);
                    let _ = rustix::io::write(&*wake, &[0]);
                }
            })?;
        }
        if !outputs.is_empty() && outputs.iter().all(|id| failed.contains(id)) {
            return Err("no screen can show the shell".into());
        }
        sys::dispatch(&mut queue, &mut Watch, &[woken.as_fd()], None)?;
        let mut said = [0; 64];
        while let Ok(1..) = rustix::io::read(&woken, &mut said) {}
        while let Ok(id) = failures.try_recv() {
            failed.insert(id);
            // Its screen may have just gone, which is no failure to end on.
            queue.roundtrip(&mut Watch)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shells_hear_each_other_and_one_of_them_rings() {
        let shared = Arc::default();
        let (a, b) = (Link::join(&shared, 1).unwrap(), Link::join(&shared, 2).unwrap());
        a.tell(PANEL);
        let quiet = (false, false, vec![]);
        assert_eq!((a.heard(), b.heard(), b.heard()), (quiet.clone(), (true, false, vec![]), quiet));
        let timer = Timer::start(1, 0);
        a.set_timer(Some(timer));
        assert_eq!((b.heard(), b.timer()), ((false, true, vec![]), Some(timer)));
        assert!(b.ring(timer) && !a.ring(timer), "once");
        assert_eq!((a.heard(), a.timer()), ((false, true, vec![]), None));
        drop(b);
        a.tell(PANEL);
        assert_eq!(a.shared().peers.len(), 1);
    }

    #[test]
    fn a_shortcut_goes_to_the_shell_of_its_screen_or_any() {
        let shared = Arc::default();
        let (a, b) = (Link::join(&shared, 1).unwrap(), Link::join(&shared, 2).unwrap());
        a.name("eDP-1".into());
        b.name("HDMI-A-1".into());
        press(&shared, Some("HDMI-A-1"), Action::Start.byte());
        assert_eq!((a.heard().2, b.heard().2), (vec![], vec![Action::Start]));
        for unknown in [Some("DP-9"), None] {
            press(&shared, unknown, Action::App(2).byte());
            assert_eq!((a.heard().2, b.heard().2), (vec![Action::App(2)], vec![]));
        }
    }
}
