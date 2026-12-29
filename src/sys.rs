//! One turn of an event loop: Wayland, a few more file descriptors and a timer, without polling.
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{error::Error, os::fd::BorrowedFd, time::Duration};
use wayland_client::{EventQueue, backend::WaylandError};

/// Whether it went through; false when the socket was not ready, which passes: a compositor that is
/// busy for a moment reads no requests.
fn ready<T>(result: Result<T, WaylandError>) -> Result<bool, WaylandError> {
    match result {
        Ok(_) => Ok(true),
        Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
        Err(e) => Err(e),
    }
}

/// Handle what is there, or sleep until something is. Returns whether any of `extra` has data.
pub fn dispatch<D>(queue: &mut EventQueue<D>, state: &mut D, extra: &[BorrowedFd], timeout: Option<Duration>) -> Result<bool, Box<dyn Error>> {
    if queue.dispatch_pending(state)? > 0 {
        return Ok(false);
    }
    // What could not be sent yet goes on the next turn, once there is room.
    let sent = ready(queue.flush())?;
    let Some(guard) = queue.prepare_read() else {
        return Ok(false);
    };
    let timeout = timeout.and_then(|t| Timespec::try_from(t).ok());
    let wayland = guard.connection_fd();
    let mut fds = vec![PollFd::new(&wayland, if sent { PollFlags::IN } else { PollFlags::IN | PollFlags::OUT })];
    fds.extend(extra.iter().map(|fd| PollFd::new(fd, PollFlags::IN)));
    match poll(&mut fds, timeout.as_ref()) {
        Ok(_) | Err(rustix::io::Errno::INTR) => {}
        Err(e) => return Err(e.into()),
    }
    let readable = fds[0].revents().intersects(!PollFlags::OUT);
    let extra = fds[1..].iter().any(|fd| !fd.revents().is_empty());
    drop(fds);
    if readable {
        ready(guard.read())?;
    }
    queue.dispatch_pending(state)?;
    Ok(extra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn a_busy_compositor_is_waited_for_and_a_gone_one_is_not() {
        assert!(ready(Ok(3)).unwrap());
        assert!(!ready::<()>(Err(WaylandError::Io(Error::from(ErrorKind::WouldBlock)))).unwrap());
        assert!(ready::<()>(Err(WaylandError::Io(Error::from(ErrorKind::BrokenPipe)))).is_err());
    }
}
