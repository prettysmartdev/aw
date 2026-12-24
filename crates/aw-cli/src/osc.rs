//! The bytes that tell the terminal the session's state: OSC 9;4 progress,
//! the window title and the OSC 7501 program status, as [`TerminalSignal`]s
//! say.
//!
//! aw remembers what it changed, so [`reset`] can put the terminal back on
//! every way out of the process: a normal exit, an error, an interrupt or a
//! panic.

use std::io::Write;
use std::sync::{Mutex, PoisonError};

use aw_command::{AskReason, ProgramStatus, Progress, SessionEnd, TerminalSignal, TerminalState, TitleChange};

/// String terminator.
const ST: &str = "\x1b\\";

/// What aw changed on the terminal and has not put back.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Changed {
    /// Progress shows.
    progress: bool,
    /// The title the terminal showed is saved on its stack.
    title: bool,
    /// The program status last reported, until the session's last one.
    program: Option<ProgramStatus>,
}

static CHANGED: Mutex<Changed> = Mutex::new(Changed {
    progress: false,
    title: false,
    program: None,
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
    if let Some(status) = signal.program {
        text.push_str(program_sequence(status));
        // The session's last report stands: there is none to follow it.
        changed.program = (!matches!(signal.state, TerminalState::Done(_))).then_some(status);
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

/// The root record of the Program Status Protocol, in fixed words only: no
/// text from a hook, a model or a manifest can reach it.
fn program_sequence(status: ProgramStatus) -> &'static str {
    match status {
        ProgramStatus::Working => "\x1b]7501;app=aw:state=working\x1b\\",
        ProgramStatus::Blocked(AskReason::Permission) => "\x1b]7501;app=aw:state=blocked:kind=permission\x1b\\",
        ProgramStatus::Blocked(AskReason::Question) => "\x1b]7501;app=aw:state=blocked:kind=question\x1b\\",
        ProgramStatus::Idle => "\x1b]7501;app=aw:state=idle\x1b\\",
        ProgramStatus::Done => "\x1b]7501;app=aw:state=done\x1b\\",
        ProgramStatus::Error => "\x1b]7501;app=aw:state=error\x1b\\",
        ProgramStatus::Clear => "\x1b]7501;state=clear\x1b\\",
    }
}

/// The bytes that undo what aw changed and report that aw ended as `end`
/// says, if it reported a status before; forgets both.
fn undo(changed: &mut Changed, end: SessionEnd) -> String {
    let mut text = String::new();
    if std::mem::take(&mut changed.progress) {
        text.push_str(&progress_sequence(Progress::Clear));
    }
    if std::mem::take(&mut changed.title) {
        text.push_str("\x1b[23;0t");
    }
    let last = end.program_status();
    if changed.program.take().is_some_and(|told| told != last) {
        text.push_str(program_sequence(last));
    }
    text
}

/// Puts the terminal back as it was before aw told it anything: clears
/// progress, restores the title and reports the last program status, as
/// `end` says, unless the session already did. Does nothing when aw changed nothing,
/// so it is safe to call on every exit and from a panic hook.
pub fn reset(end: SessionEnd) {
    let text = {
        // A panic while the lock was held leaves what it guards whole: the
        // flags are plain values.
        let mut changed = CHANGED.lock().unwrap_or_else(PoisonError::into_inner);
        undo(&mut changed, end)
    };
    if !text.is_empty() {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(text.as_bytes()).and_then(|()| stderr.flush());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn signal(progress: Option<Progress>, title: Vec<TitleChange>) -> TerminalSignal {
        TerminalSignal {
            state: TerminalState::Working,
            progress,
            title,
            program: None,
        }
    }

    fn program(state: TerminalState, status: ProgramStatus) -> TerminalSignal {
        TerminalSignal {
            state,
            program: Some(status),
            ..signal(None, vec![])
        }
    }

    #[test]
    fn program_status_is_osc_7501() {
        let mut changed = Changed::default();
        let cases = [
            (ProgramStatus::Working, "\x1b]7501;app=aw:state=working\x1b\\"),
            (
                ProgramStatus::Blocked(AskReason::Permission),
                "\x1b]7501;app=aw:state=blocked:kind=permission\x1b\\",
            ),
            (
                ProgramStatus::Blocked(AskReason::Question),
                "\x1b]7501;app=aw:state=blocked:kind=question\x1b\\",
            ),
            (ProgramStatus::Idle, "\x1b]7501;app=aw:state=idle\x1b\\"),
            (ProgramStatus::Done, "\x1b]7501;app=aw:state=done\x1b\\"),
            (ProgramStatus::Error, "\x1b]7501;app=aw:state=error\x1b\\"),
            (ProgramStatus::Clear, "\x1b]7501;state=clear\x1b\\"),
        ];
        for (status, expected) in cases {
            assert_eq!(encode(&program(TerminalState::Working, status), &mut changed), expected);
        }
    }

    #[test]
    fn the_last_program_status_is_reported_once_and_only_after_another() {
        for (end, last) in [
            (SessionEnd::Clean, "\x1b]7501;state=clear\x1b\\"),
            (SessionEnd::Failed, "\x1b]7501;app=aw:state=error\x1b\\"),
        ] {
            let mut changed = Changed::default();
            assert_eq!(undo(&mut changed, end), "", "nothing was reported");
            encode(&program(TerminalState::Working, ProgramStatus::Working), &mut changed);
            assert_eq!(undo(&mut changed, end), last);
            assert_eq!(undo(&mut changed, end), "");
            // The session reported its own end.
            encode(&program(TerminalState::Working, ProgramStatus::Working), &mut changed);
            let text = encode(&program(TerminalState::Done(end), end.program_status()), &mut changed);
            assert_eq!(text, last);
            assert_eq!(undo(&mut changed, end), "");
        }
        // A failed turn already says what a failed exit would.
        let mut changed = Changed::default();
        encode(&program(TerminalState::Error, ProgramStatus::Error), &mut changed);
        assert_eq!(undo(&mut changed, SessionEnd::Failed), "");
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
        assert_eq!(undo(&mut changed, SessionEnd::Clean), "\x1b]9;4;0;0\x1b\\\x1b[23;0t");
        assert_eq!(undo(&mut changed, SessionEnd::Clean), "");
    }
}
