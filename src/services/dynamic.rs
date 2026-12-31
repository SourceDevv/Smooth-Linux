//! Dynamic desktops, as in GNOME: always one empty virtual desktop at the end, two at the least.
//! One thread for the process, on a connection of its own, asleep until something changes.
use crate::config::{self, Key};
use crate::sys;
use crate::services::windows::{Windows, WindowsHandler};
use smithay_client_toolkit::{
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
};
use std::error::Error;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::{Duration, Instant};
use wayland_client::{Connection, QueueHandle, globals::registry_queue_init, protocol::wl_output};

/// How long nothing may change before the desktops do.
const QUIET: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Add,
    Remove(String),
}

/// What is known of the desktops: each id and whether a window is on it, those on the screens, and
/// whether every window is known.
#[derive(Clone, Default, PartialEq)]
struct Seen {
    list: Vec<(String, bool)>,
    shown: Vec<String>,
    complete: bool,
}

/// The one thing to do next, if any.
fn decide(seen: &Seen) -> Option<Step> {
    let Seen { list, shown, complete: true } = seen else { return None };
    if shown.is_empty() {
        return None;
    }
    let (last, before) = list.split_last()?;
    if before.is_empty() || last.1 {
        return Some(Step::Add);
    }
    // From the end, so that the first ones keep their names; the only empty one there stays.
    let from = if before.last().is_some_and(|d| !d.1) { &list[..] } else { before };
    // Two are the least, and one being looked at goes once it is left.
    let spare = from.iter().rfind(|(id, occupied)| !occupied && !shown.contains(id));
    spare.filter(|_| list.len() > 2).map(|(id, _)| Step::Remove(id.clone()))
}

/// A name for the desktop after `count` of them, the last called `last`, in its pattern.
fn name_after(last: &str, count: usize) -> String {
    let stem = last.trim_end_matches(|c: char| c.is_ascii_digit());
    match last[stem.len()..].parse::<u32>() {
        Ok(n) => format!("{stem}{}", n.saturating_add(1)),
        Err(_) => format!("Desktop {}", count + 1),
    }
}

struct Dynamic {
    registry: RegistryState,
    windows: Windows,
    /// The screens there are: what one that went had on it is no longer shown.
    outputs: OutputState,
}

impl WindowsHandler for Dynamic {
    fn windows(&mut self) -> &mut Windows {
        &mut self.windows
    }
    /// The loop looks after each turn.
    fn windows_changed(&mut self) {}
}

impl ProvidesRegistryState for Dynamic {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

impl OutputHandler for Dynamic {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

delegate_registry!(Dynamic);
smithay_client_toolkit::delegate_dispatch2!(Dynamic);

pub fn start() {
    let thread = std::thread::Builder::new().name("desktops".into()).spawn(|| {
        if let Err(e) = run() {
            eprintln!("smooth-linux: no dynamic desktops: {e}");
        }
    });
    if let Err(e) = thread {
        eprintln!("smooth-linux: no dynamic desktops: {e}");
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let path = config::path().ok_or("HOME is not set")?;
    let watcher = crate::watch(path.parent().ok_or("no config directory")?)?;
    let on = || config::load(&path).0.on(Key::DynamicDesktops);
    let mut enabled = on();
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Dynamic>(&conn)?;
    let qh = queue.handle();
    let mut state = Dynamic { registry: RegistryState::new(&globals), windows: Windows::bind(&globals, &qh), outputs: OutputState::new(&globals, &qh) };
    // The windows and desktops there are, then all about each.
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    let mut seen = Seen::default();
    let mut due = None;
    // The last request and the desktops it was made of: refused or unanswered, it is not repeated.
    let mut asked: Option<(Step, Vec<String>)> = None;
    loop {
        let windows = &state.windows;
        let now = if enabled {
            let list = windows.desktops.iter().map(|d| (d.id.clone(), windows.occupied(&d.id))).collect();
            let screens: Vec<String> = state.outputs.outputs().filter_map(|o| state.outputs.info(&o)?.name).collect();
            let shown = windows.shown_desktops(&screens).into_iter().map(Into::into).collect();
            Seen { list, shown, complete: windows.complete() }
        } else {
            Seen::default()
        };
        // Only what counts restarts the wait: titles change all the time.
        if now != seen {
            seen = now;
            due = Some(Instant::now() + QUIET);
            // Other desktops than a request was made of: it was heard, and may be made again.
            if asked.as_ref().is_some_and(|a| !a.1.iter().eq(seen.list.iter().map(|d| &d.0))) {
                asked = None;
            }
        }
        if due.is_some_and(|at| at <= Instant::now()) {
            due = None;
            let ids: Vec<String> = seen.list.iter().map(|d| d.0.clone()).collect();
            if let Some(step) = decide(&seen) {
                let request = Some((step.clone(), ids));
                if request != asked {
                    asked = request;
                    match step {
                        Step::Add => {
                            let count = windows.desktops.len();
                            let last = windows.desktops.last().map_or("", |d| &d.name);
                            windows.create_desktop(name_after(last, count), count as u32);
                        }
                        Step::Remove(id) => windows.remove_desktop(id),
                    }
                }
            }
        }
        let timeout = due.map(|at| at.saturating_duration_since(Instant::now()));
        let extra: [BorrowedFd; 1] = [watcher.as_fd()];
        if sys::dispatch(&mut queue, &mut state, &extra, timeout)? {
            let mut events = [0_u8; 1024];
            while rustix::io::read(&watcher, &mut events).is_ok_and(|n| n > 0) {}
            enabled = on();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `x` has a window, `.` has none; ids count from 0.
    fn seen(desktops: &str, current: usize) -> Seen {
        let list = desktops.chars().enumerate().map(|(i, c)| (i.to_string(), c == 'x')).collect();
        Seen { list, shown: vec![current.to_string()], complete: true }
    }

    fn remove(i: usize) -> Option<Step> {
        Some(Step::Remove(i.to_string()))
    }

    #[test]
    fn the_second_gets_a_window_and_a_third_appears_and_goes_when_it_is_freed() {
        assert_eq!(decide(&seen("x.", 0)), None, "two by default");
        assert_eq!(decide(&seen("xx", 1)), Some(Step::Add));
        assert_eq!(decide(&seen("xx.", 1)), None);
        assert_eq!(decide(&seen("x..", 0)), remove(2), "freed and left, the next goes");
        assert_eq!(decide(&seen("x.", 0)), None);
    }

    #[test]
    fn empties_in_the_middle_go_one_at_a_time() {
        assert_eq!(decide(&seen(".x.x.", 1)), remove(2));
        assert_eq!(decide(&seen(".xx.", 1)), remove(0));
        assert_eq!(decide(&seen("x...", 0)), remove(3));
        assert_eq!(decide(&seen("x..x", 0)), Some(Step::Add), "room at the end comes first");
    }

    #[test]
    fn the_empty_one_on_screen_stays_until_left() {
        assert_eq!(decide(&seen("x..", 1)), remove(2), "the next one goes instead");
        assert_eq!(decide(&seen(".x.x.", 0)), remove(2));
        assert_eq!(decide(&seen("x..", 2)), remove(1));
        assert_eq!(decide(&seen(".x.", 0)), None);
    }

    #[test]
    fn a_desktop_on_another_screen_stays_until_no_screen_shows_it() {
        let both = |desktops, a: usize, b: usize| Seen { shown: vec![a.to_string(), b.to_string()], ..seen(desktops, a) };
        assert_eq!(decide(&both("x...", 0, 3)), remove(2));
        assert_eq!(decide(&both("x..", 1, 2)), None);
        assert_eq!(decide(&both("x..", 0, 1)), remove(2));
        assert_eq!(decide(&both("x..", 0, 0)), remove(2), "nobody does any more");
    }

    #[test]
    fn never_fewer_than_two() {
        assert_eq!(decide(&seen(".", 0)), Some(Step::Add));
        assert_eq!(decide(&seen("x", 0)), Some(Step::Add));
        for current in 0..2 {
            assert_eq!(decide(&seen("..", current)), None);
        }
        assert_eq!(decide(&seen("...", 2)), remove(1));
    }

    #[test]
    fn nothing_on_an_incomplete_picture() {
        for desktops in ["x..x", "x...", "."] {
            assert_eq!(decide(&Seen { complete: false, ..seen(desktops, 0) }), None, "a window not yet known");
            assert_eq!(decide(&Seen { shown: Vec::new(), ..seen(desktops, 0) }), None);
        }
        assert_eq!(decide(&seen("", 0)), None, "no desktops told");
    }

    #[test]
    fn new_desktops_are_named_like_the_last() {
        assert_eq!(name_after("Desktop 2", 2), "Desktop 3");
        assert_eq!(name_after("Escritorio 3", 2), "Escritorio 4", "after one in the middle went");
        assert_eq!(name_after("Mail", 2), "Desktop 3");
        assert_eq!(name_after("", 0), "Desktop 1");
    }
}
