//! One shell per screen, each on a thread with its own connection to the compositor. The main
//! thread only follows the screens; [`Link`] is what the shells have in common.
use crate::sys;
use crate::timer::Timer;
use rustix::pipe::{PipeFlags, pipe_with};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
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

    /// What the others said since last asked: whether a panel opened, and whether the timer changed.
    pub fn heard(&self) -> (bool, bool) {
        let (mut panel, mut timer, mut said) = (false, false, [0; 64]);
        while let Ok(n @ 1..) = rustix::io::read(&self.wake, &mut said) {
            panel |= said[..n].contains(&PANEL);
            timer |= said[..n].contains(&TIMER);
        }
        (panel, timer)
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
        self.shared().peers.remove(&self.id);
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
        assert_eq!((a.heard(), b.heard(), b.heard()), ((false, false), (true, false), (false, false)));
        let timer = Timer::start(1, 0);
        a.set_timer(Some(timer));
        assert_eq!((b.heard(), b.timer()), ((false, true), Some(timer)));
        assert!(b.ring(timer) && !a.ring(timer), "once");
        assert_eq!((a.heard(), a.timer()), ((false, true), None));
        drop(b);
        a.tell(PANEL);
        assert_eq!(a.shared().peers.len(), 1);
    }
}
