//! What commands tell their frontends. Every word shown to the user is
//! chosen here; frontends only lay it out and style it.

use std::time::Duration;

use aw_data::LogLevel;

use crate::error::AwError;

/// A line of progress or a summary, shown on stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// What kind of line it is.
    pub kind: StatusKind,
    /// The hook or file the line is about, styled as a name.
    pub subject: Option<String>,
    /// The text.
    pub text: String,
    /// Secondary detail, such as a duration, styled dim.
    pub detail: Option<String>,
}

/// The kind of a [`Status`] line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    /// Work that has started and shows a spinner until a [`StatusKind::Progress`]
    /// line with the same subject says it finished.
    Working,
    /// Work in progress.
    Progress,
    /// Work finished, marked as success.
    Done,
    /// Secondary information, shown dim.
    Info,
}

/// Something that happened that the command continued after.
#[derive(Debug)]
pub enum Notice {
    /// An error inside a session that did not end it.
    Error(AwError),
    /// A log record from a hook, at or above the stderr level.
    Log {
        /// Its severity.
        level: LogLevel,
        /// The hook that wrote it, or `aw`.
        source: String,
        /// The message.
        message: String,
    },
}

/// What every command's frontend shows.
pub trait Frontend {
    /// Shows a progress or summary line.
    fn status(&mut self, status: Status);
    /// Shows something the command continued after.
    fn notice(&mut self, notice: Notice);
}

/// A duration as a user reads it: `0.4s`, `2.4s`, `1m 3s`.
pub(crate) fn seconds(duration: Duration) -> String {
    let tenths = duration.as_millis().div_ceil(100);
    if tenths < 600 {
        format!("{}.{}s", tenths / 10, tenths % 10)
    } else {
        let seconds = duration.as_secs();
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

/// `count` and `noun`, plural unless the count is one: `1 pin`, `2 pins`.
pub(crate) fn count(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(seconds(Duration::from_millis(0)), "0.0s");
        assert_eq!(seconds(Duration::from_millis(2_350)), "2.4s");
        assert_eq!(seconds(Duration::from_secs(63)), "1m 3s");
    }

    #[test]
    fn counts() {
        assert_eq!(count(1, "pin"), "1 pin");
        assert_eq!(count(3, "hook"), "3 hooks");
    }
}
