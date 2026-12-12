//! The bytes that tell the terminal the session's state: OSC 9;4 progress
//! and the window title, as [`TerminalSignal`]s say.
//!
//! aw remembers what it changed, so [`reset`] can put the terminal back on
//! every way out of the process: a normal exit, an error, an interrupt or a
//! panic.

use std::io::Write;
use std::sync::{Mutex, PoisonError};

use aw_command::{Progress, TerminalSignal, TitleChange};

/// String terminator.
const ST: &str = "\x1b\\";

/// What aw changed on the terminal and has not put back.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Changed {
    /// Progress shows.
    progress: bool,
    /// The title the terminal showed is saved on its stack.
    title: bool,
}

static CHANGED: Mutex<Changed> = Mutex::new(Changed {
    progress: false,
    title: false,
});

/// The bytes for `signal`, remembering what they change so [`reset`] can
/// undo it.
pub(crate) fn sequence(signal: &TerminalSignal) -> String {
    let mut changed = CHANGED.lock().unwrap_or_else(PoisonError::into_inner);
    encode(signal, &mut changed)
}

fn encode(signal: &TerminalSignal, changed: &mut Changed) -> String {
    let mut text = String::new();
    for change in &signal.title {
        match change {
            TitleChange::Push => {
                text.push_str("\x1b[22;0t");
                changed.title = true;
            }
            TitleChange::Set(title) => {
                text.push_str("\x1b]2;");
                text.extend(title.chars().filter(|c| !c.is_control()));
                text.push_str(ST);
            }
            TitleChange::Pop => {
                text.push_str("\x1b[23;0t");
                changed.title = false;
            }
        }
    }
    if let Some(progress) = signal.progress {
        text.push_str(&progress_sequence(progress));
        changed.progress = progress != Progress::Clear;
    }
    text
}

fn progress_sequence(progress: Progress) -> String {
    let state = match progress {
        Progress::Clear => 0,
        Progress::Error => 2,
        Progress::Busy => 3,
        Progress::Paused => 4,
    };
    format!("\x1b]9;4;{state};0{ST}")
}

/// The bytes that undo what aw changed, and forgets it changed them.
fn undo(changed: &mut Changed) -> String {
    let mut text = String::new();
    if std::mem::take(&mut changed.progress) {
        text.push_str(&progress_sequence(Progress::Clear));
    }
    if std::mem::take(&mut changed.title) {
        text.push_str("\x1b[23;0t");
    }
    text
}

/// Puts the terminal back as it was before aw told it anything: clears
/// progress and restores the title. Does nothing when aw changed nothing,
/// so it is safe to call on every exit and from a panic hook.
pub fn reset() {
    let text = {
        // A panic while the lock was held leaves what it guards whole: the
        // flags are plain values.
        let mut changed = CHANGED.lock().unwrap_or_else(PoisonError::into_inner);
        undo(&mut changed)
    };
    if !text.is_empty() {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(text.as_bytes()).and_then(|()| stderr.flush());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw_command::TerminalState;

    fn signal(progress: Option<Progress>, title: Vec<TitleChange>) -> TerminalSignal {
        TerminalSignal {
            state: TerminalState::Working,
            progress,
            title,
        }
    }

    #[test]
    fn progress_is_osc_9_4() {
        let mut changed = Changed::default();
        let cases = [
            (Progress::Busy, "\x1b]9;4;3;0\x1b\\"),
            (Progress::Paused, "\x1b]9;4;4;0\x1b\\"),
            (Progress::Error, "\x1b]9;4;2;0\x1b\\"),
            (Progress::Clear, "\x1b]9;4;0;0\x1b\\"),
        ];
        for (progress, expected) in cases {
            assert_eq!(encode(&signal(Some(progress), vec![]), &mut changed), expected);
        }
        assert_eq!(changed, Changed::default());
    }

    #[test]
    fn titles_are_pushed_set_and_popped() {
        let mut changed = Changed::default();
        let text = encode(
            &signal(
                None,
                vec![TitleChange::Push, TitleChange::Set("aw · working\x07".into())],
            ),
            &mut changed,
        );
        assert_eq!(text, "\x1b[22;0t\x1b]2;aw · working\x1b\\");
        assert!(changed.title);
        assert_eq!(
            encode(&signal(None, vec![TitleChange::Pop]), &mut changed),
            "\x1b[23;0t"
        );
        assert!(!changed.title);
    }

    #[test]
    fn undo_clears_progress_and_restores_the_title_once() {
        let mut changed = Changed::default();
        encode(&signal(Some(Progress::Busy), vec![TitleChange::Push]), &mut changed);
        assert_eq!(undo(&mut changed), "\x1b]9;4;0;0\x1b\\\x1b[23;0t");
        assert_eq!(undo(&mut changed), "");
    }
}
