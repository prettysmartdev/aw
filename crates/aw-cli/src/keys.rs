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
        terminal::closed(&io::stdin())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether the terminal on standard input, in raw mode, gives an end of
/// file, as only one that is gone does. Only for the one reader of keys, as
/// a key someone else takes in the meantime looks like that too.
fn ended() -> bool {
    #[cfg(unix)]
    {
        terminal::ended(&io::stdin())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// What the system says of a terminal that is gone. Systems differ, and one
/// of them says different things over time: closing a window hangs the
/// terminal up, which `poll` reports. On macOS the end of the shell that
/// leads the terminal's session then revokes it, or does so first. Nothing
/// can be asked of a revoked terminal: it has no modes. `poll` calls it
/// invalid, but macOS says that of an open terminal too when stdin is
/// `/dev/tty` (`aw < /dev/tty`), which its `poll` does not support. So
/// "invalid" alone says nothing, and the modes decide.
#[cfg(unix)]
mod terminal {
    use std::os::fd::AsFd;

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::termios::{LocalModes, tcgetattr};

    pub(super) fn closed(terminal: &impl AsFd) -> bool {
        waiting(terminal).is_some_and(says_gone) || tcgetattr(terminal).is_err()
    }

    pub(super) fn says_gone(waiting: PollFlags) -> bool {
        waiting.intersects(PollFlags::HUP | PollFlags::ERR)
    }

    /// Whether a read would return no bytes. Only in raw mode does that mean
    /// the terminal is gone: outside it, Ctrl-D reads so too.
    pub(super) fn ended(terminal: &impl AsFd) -> bool {
        waiting(terminal).is_some_and(|waiting| waiting.contains(PollFlags::IN))
            && tcgetattr(terminal).is_ok_and(|modes| !modes.local_modes.contains(LocalModes::ICANON))
            && rustix::io::ioctl_fionread(terminal).is_ok_and(|bytes| bytes == 0)
    }

    /// What `poll` says of `terminal` now, reading nothing.
    fn waiting(terminal: &impl AsFd) -> Option<PollFlags> {
        let mut fds = [PollFd::new(terminal, PollFlags::IN)];
        let now = Timespec { tv_sec: 0, tv_nsec: 0 };
        poll(&mut fds, Some(&now)).ok()?;
        Some(fds[0].revents())
    }
}

/// Waits up to `wait`, in raw mode, for something [`event::read`] returns at
/// once. Fails when the terminal is gone.
pub(crate) fn ready(wait: Duration) -> io::Result<bool> {
    let gone = || io::Error::new(io::ErrorKind::UnexpectedEof, TerminalError::Closed.to_string());
    if closed() {
        return Err(gone());
    }
    let ready = event::poll(wait)?;
    if !ready && ended() {
        return Err(gone());
    }
    Ok(ready)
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
    use std::os::fd::OwnedFd;

    use rustix::event::PollFlags;
    use rustix::fs::{Mode, OFlags};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};

    use super::*;

    /// A terminal, and the window it is in.
    fn open(raw: bool) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
        let window = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        grantpt(&window)?;
        unlockpt(&window)?;
        let name = ptsname(&window, Vec::new())?;
        let terminal = rustix::fs::open(name, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())?;
        if raw {
            let mut modes = tcgetattr(&terminal)?;
            modes.make_raw();
            tcsetattr(&terminal, OptionalActions::Now, &modes)?;
        }
        Ok((terminal, window))
    }

    /// Types `keys` in `window`, and waits until `terminal` has them.
    fn press(keys: &[u8], terminal: &OwnedFd, window: &OwnedFd) {
        use rustix::event::{PollFd, Timespec, poll};
        assert_eq!(rustix::io::write(window, keys), Ok(keys.len()));
        let limit = Timespec { tv_sec: 10, tv_nsec: 0 };
        let waiting = poll(&mut [PollFd::new(terminal, PollFlags::IN)], Some(&limit));
        assert_eq!(waiting, Ok(1), "{keys:?} arrived");
    }

    #[test]
    fn a_terminal_is_gone_once_its_window_is() {
        for raw in [false, true] {
            // Ctrl-D ends the input of a terminal outside raw mode, not the
            // terminal.
            for typed in ["", "y\n", "\x04"] {
                let (terminal, window) = open(raw).unwrap();
                let case = format!("raw {raw}, typed {typed:?}");
                assert!(!terminal::closed(&terminal), "{case}: open");
                assert!(!terminal::ended(&terminal), "{case}: open");
                if !typed.is_empty() {
                    press(typed.as_bytes(), &terminal, &window);
                    assert!(!terminal::closed(&terminal), "{case}: keys wait");
                    assert!(!terminal::ended(&terminal), "{case}: keys wait");
                    let mut read = [0; 8];
                    let read_all = rustix::io::read(&terminal, &mut read).unwrap();
                    let expected = if !raw && typed == "\x04" { "" } else { typed };
                    assert_eq!(&read[..read_all], expected.as_bytes(), "{case}: looking took no key");
                    press(typed.as_bytes(), &terminal, &window);
                }
                drop(window);
                assert!(terminal::closed(&terminal), "{case}: window closed");
            }
        }
    }

    #[test]
    fn a_terminal_no_mode_can_be_asked_of_is_gone() {
        // As a revoked terminal on macOS, whatever `poll` says of it.
        let (nothing, _writer) = std::io::pipe().unwrap();
        assert!(terminal::closed(&nothing));
        for gone in [PollFlags::HUP, PollFlags::ERR] {
            assert!(terminal::says_gone(PollFlags::IN | gone), "{gone:?}");
        }
        // What `poll` says of an open `/dev/tty` on macOS.
        assert!(!terminal::says_gone(PollFlags::NVAL));
        assert!(!terminal::says_gone(PollFlags::IN));
        assert!(!terminal::says_gone(PollFlags::empty()));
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
