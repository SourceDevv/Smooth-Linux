//! One turn of an event loop: Wayland, a few more file descriptors and a timer, without polling.
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{error::Error, os::fd::BorrowedFd, time::Duration};
use wayland_client::EventQueue;

/// Handle what is there, or sleep until something is. Returns whether any of `extra` has data.
pub fn dispatch<D>(queue: &mut EventQueue<D>, state: &mut D, extra: &[BorrowedFd], timeout: Option<Duration>) -> Result<bool, Box<dyn Error>> {
    if queue.dispatch_pending(state)? > 0 {
        return Ok(false);
    }
    queue.flush()?;
    let Some(guard) = queue.prepare_read() else {
        return Ok(false);
    };
    let timeout = timeout.and_then(|t| Timespec::try_from(t).ok());
    let wayland = guard.connection_fd();
    let mut fds = vec![PollFd::new(&wayland, PollFlags::IN)];
    fds.extend(extra.iter().map(|fd| PollFd::new(fd, PollFlags::IN)));
    match poll(&mut fds, timeout.as_ref()) {
        Ok(_) | Err(rustix::io::Errno::INTR) => {}
        Err(e) => return Err(e.into()),
    }
    let readable = !fds[0].revents().is_empty();
    let extra = fds[1..].iter().any(|fd| !fd.revents().is_empty());
    drop(fds);
    if readable {
        guard.read()?;
    }
    queue.dispatch_pending(state)?;
    Ok(extra)
}
