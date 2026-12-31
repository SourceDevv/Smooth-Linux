//! The notifications there are, as the threads share them: `notifier` receives them, `popups` and
//! the panels of each screen show them. Kept in memory only, as they can hold private messages.
use resvg::tiny_skia::Pixmap;
use rustix::pipe::{PipeFlags, pipe_with};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// How many are kept; the oldest go first.
pub const KEPT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leave {
    /// The app left it to us.
    Default,
    Never,
    After(Duration),
}

/// How a file copy or download is going.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// 0 to 100; none while the app does not know.
    pub percent: Option<u8>,
    pub paused: bool,
    pub can_pause: bool,
    pub can_cancel: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// Of the button that opens the field.
    pub label: String,
    pub placeholder: String,
}

/// One notification. Every text is cut to a sane length already, and of one line but the body's.
#[derive(Clone)]
pub struct Notice {
    pub id: u32,
    /// Another one each time the app changes it, to notice that it has to be shown again.
    pub serial: u64,
    /// What it is stacked by: the app, however it names itself.
    pub group: String,
    pub app: String,
    pub title: String,
    /// The text in pieces, each with whether it is bold. `\n` is the only control character.
    pub body: Vec<(String, bool)>,
    /// The app's icon or the sender's face, square.
    pub icon: Option<Arc<Pixmap>>,
    /// A picture the app sent to be seen.
    pub picture: Option<Arc<Pixmap>>,
    pub urgent: bool,
    /// Key and label of each, without the default action.
    pub buttons: Vec<(String, String)>,
    /// A click on the card does something.
    pub opens: bool,
    pub reply: Option<Reply>,
    pub progress: Option<Progress>,
    /// Unix seconds.
    pub at: i64,
    pub leave: Leave,
    /// Not to be kept once its popup is gone.
    pub transient: bool,
    /// Whether it still has to be shown as a popup.
    pub popup: bool,
    /// Its popup left, or never showed, and the list was not opened since.
    pub missed: bool,
}

/// What the ones that show them ask of the notifier. An id that is gone is ignored.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Its popup's time is over.
    Expired(u32),
    /// The user closed it.
    Close(u32),
    /// The user clicked it, with a token that lets the app raise its window.
    Open(u32, Option<String>),
    /// The button with this key.
    Press(u32, String, Option<String>),
    Reply(u32, String),
    Pause(u32, bool),
    Cancel(u32),
    /// Close every one but the jobs that still run.
    Clear,
    Quiet(bool),
    /// The list was opened: none is missed any more.
    Seen,
}

/// Where a screen's clock pill rests, for the popups to come out of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spot {
    /// `[x, y, w, h]` on the screen.
    pub pill: [i32; 4],
    pub top: bool,
    pub screen: (i32, i32),
    pub zoom: f32,
    pub gap: i32,
    /// The list is open there, and shows new ones itself.
    pub listing: bool,
}

#[derive(Default)]
pub struct State {
    /// Newest first.
    pub list: Vec<Arc<Notice>>,
    /// Do not disturb, as the user set it.
    pub quiet: bool,
    /// An app asked for quiet, such as one that shares the screen.
    pub hushed: bool,
    /// By connector name.
    pub spots: HashMap<String, Spot>,
}

impl State {
    pub fn missed(&self) -> usize {
        self.list.iter().filter(|n| n.missed).count()
    }

    pub fn find(&self, id: u32) -> Option<&Arc<Notice>> {
        self.list.iter().find(|n| n.id == id)
    }
}

/// What the threads share. Changes wake everyone that listens.
#[derive(Default)]
pub struct Board {
    state: Mutex<State>,
    commands: Mutex<Vec<Command>>,
    listeners: Mutex<Vec<OwnedFd>>,
}

/// The one board of the process.
pub fn board() -> &'static Board {
    static BOARD: OnceLock<Board> = OnceLock::new();
    BOARD.get_or_init(Board::default)
}

impl Board {
    /// Readable after any change or command; empty it with [`drain`] before looking. Dropping it
    /// ends it.
    pub fn listen(&self) -> std::io::Result<OwnedFd> {
        let (wake, poke) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        self.listeners.lock().unwrap().push(poke);
        Ok(wake)
    }

    pub fn look<T>(&self, look: impl FnOnce(&State) -> T) -> T {
        look(&self.state.lock().unwrap())
    }

    /// Change it and wake the listeners.
    pub fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let done = change(&mut self.state.lock().unwrap());
        self.wake();
        done
    }

    /// Say where a screen's clock pill is; `None` when the screen goes.
    pub fn place(&self, screen: &str, spot: Option<Spot>) {
        if self.look(|s| s.spots.get(screen).copied()) != spot {
            self.change(|s| match spot {
                Some(spot) => drop(s.spots.insert(screen.into(), spot)),
                None => drop(s.spots.remove(screen)),
            });
        }
    }

    pub fn send(&self, command: Command) {
        self.commands.lock().unwrap().push(command);
        self.wake();
    }

    /// For the notifier: what was asked since last time.
    pub fn commands(&self) -> Vec<Command> {
        std::mem::take(&mut self.commands.lock().unwrap())
    }

    fn wake(&self) {
        // A full pipe is awake already; a broken one has nobody left.
        self.listeners.lock().unwrap().retain(|poke| rustix::io::write(poke, &[0]) != Err(rustix::io::Errno::PIPE));
    }
}

pub fn drain(wake: &OwnedFd) {
    let mut said = [0; 64];
    while let Ok(1..) = rustix::io::read(wake, &mut said) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listeners_wake_on_a_change_and_the_gone_are_forgotten() {
        let board = Board::default();
        let (a, b) = (board.listen().unwrap(), board.listen().unwrap());
        let awake = |fd: &OwnedFd| rustix::io::read(fd, &mut [0; 64]).is_ok_and(|n| n > 0);
        board.send(Command::Seen);
        assert!(awake(&a) && awake(&b) && !awake(&a));
        assert_eq!((board.commands(), board.commands()), (vec![Command::Seen], vec![]));
        drop(b);
        // A program another test starts holds a copy of the pipe until it runs.
        let forgotten = || {
            board.change(|s| s.quiet = true);
            awake(&a) && board.listeners.lock().unwrap().len() == 1
        };
        assert!((0..100).any(|_| forgotten() || { std::thread::sleep(Duration::from_millis(10)); false }));
        let spot = Spot { pill: [0; 4], top: true, screen: (1, 1), zoom: 1.0, gap: 8, listing: false };
        board.place("DP-1", Some(spot));
        assert!(awake(&a));
        board.place("DP-1", Some(spot));
        assert!(!awake(&a), "nothing new");
    }
}
