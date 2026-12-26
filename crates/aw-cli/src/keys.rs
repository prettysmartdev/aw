//! Reading keys from the terminal, until it is gone.
//!
//! crossterm does not say that a terminal was closed. Its read then gives an
//! end of file at once, which crossterm takes for no key yet: it tries again
//! until its timeout, or for ever without one. So every key is waited for
//! here, a while at a time, and each wait looks first whether the terminal
//! still exists.

use std::io;
use std::time::Duration;

use aw_command::TerminalError;
use crossterm::event::{self, Event};

/// How long [`read`] waits before it looks at the terminal again. A key ends
/// the wait at once.
const WAIT: Duration = Duration::from_millis(200);

/// Whether the terminal on standard input is gone: its window was closed, or
/// the connection to it ended. Only to be asked when a terminal was there.
pub(crate) fn closed() -> bool {
    #[cfg(unix)]
    {
        closed_fd(&io::stdin())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn closed_fd(terminal: &impl std::os::fd::AsFd) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [PollFd::new(terminal, PollFlags::IN)];
    let now = Timespec { tv_sec: 0, tv_nsec: 0 };
    poll(&mut fds, Some(&now)).is_ok() && fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR)
}

/// Waits up to `wait` for something [`event::read`] returns at once. Fails
/// when the terminal is gone.
pub(crate) fn ready(wait: Duration) -> io::Result<bool> {
    if closed() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            TerminalError::Closed.to_string(),
        ));
    }
    event::poll(wait)
}

/// Waits for the next event. Fails when the terminal is gone.
pub(crate) fn read() -> io::Result<Event> {
    while !ready(WAIT)? {}
    event::read()
}

/// What a failure to read the terminal, or to change its mode, means.
pub(crate) fn failed(error: &io::Error) -> TerminalError {
    if error.kind() == io::ErrorKind::UnexpectedEof || gone(error) || closed() {
        TerminalError::Closed
    } else {
        TerminalError::Io(error.to_string())
    }
}

/// Whether `error`, from reading or writing a terminal, says that it is
/// gone.
pub(crate) fn gone(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        use rustix::io::Errno;
        [Errno::IO, Errno::NXIO]
            .iter()
            .any(|gone| error.raw_os_error() == Some(gone.raw_os_error()))
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn a_terminal_is_gone_once_its_other_side_is() {
        // A socket pair hangs up as a pseudo-terminal does.
        let (terminal, window) = UnixStream::pair().unwrap();
        assert!(!closed_fd(&terminal), "nothing typed yet");
        io::Write::write_all(&mut &window, b"y").unwrap();
        assert!(!closed_fd(&terminal), "a key waits");
        drop(window);
        assert!(closed_fd(&terminal));
    }

    #[test]
    fn only_the_errors_of_a_gone_terminal_say_it_is() {
        use rustix::io::Errno;
        for (errno, expected) in [
            (Errno::IO, true),
            (Errno::NXIO, true),
            (Errno::PIPE, false),
            (Errno::INTR, false),
        ] {
            assert_eq!(gone(&errno.into()), expected, "{errno}");
        }
        assert!(!gone(&io::Error::other("an error of aw's own")));
    }
}
