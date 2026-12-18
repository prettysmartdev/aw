//! The user's terminal through `aw:host/terminal`, for input, prompt and
//! output hooks.
//!
//! The host owns the terminal: it edits lines, knows the width and colour
//! support of each stream, and turns Ctrl-C into [`interrupted`]. Of what a
//! hook writes it keeps only styling and line redraws; [`Style`] and
//! [`CLEAR_LINE`] write exactly those.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bindings::aw::host::terminal as host;

mod style;

pub use style::{CLEAR_LINE, Sgr, Style};

/// How text written to one stream may be decorated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StreamInfo {
    /// Whether the stream is a terminal. Spinners, cursor movement and
    /// redrawing are allowed only then.
    pub terminal: bool,
    /// Whether to use colour.
    pub color: bool,
    /// The width to wrap text at, when the stream is a terminal.
    pub columns: Option<u16>,
}

/// What the user's terminal supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Info {
    /// Standard output, where [`write()`] goes.
    pub output: StreamInfo,
    /// Standard error, where [`write_status`] goes.
    pub status: StreamInfo,
    /// Whether symbols may use Unicode rather than their ASCII fallbacks.
    pub unicode: bool,
    /// Whether a person can answer [`read_key`]. False when input comes from
    /// a pipe.
    pub interactive: bool,
    /// Whether the user chats: [`read_line`] reads from the person at the
    /// terminal. False for a one-shot run, where a failed turn ends the run.
    pub chat: bool,
    /// Whether the session runs until its input ends, a failed turn shown
    /// and the next one read: in a chat and in stdio mode (`aw -s`); false
    /// for a one-shot run.
    pub live: bool,
}

/// A key the user pressed. Give a `match` on it a `_` arm: later versions
/// add keys.
///
/// ```
/// use aw::terminal::Key;
///
/// /// Moves a picker's selection.
/// fn step(selected: usize, count: usize, key: &Key) -> usize {
///     match key {
///         Key::Down | Key::Tab => (selected + 1) % count,
///         Key::Up => (selected + count - 1) % count,
///         key if key.is_named("home") => 0,
///         _ => selected,
///     }
/// }
/// assert_eq!(step(0, 3, &Key::Up), 2);
/// assert_eq!(step(2, 3, &Key::named("home")), 0);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Key {
    /// A character.
    Char(char),
    /// Enter.
    Enter,
    /// Escape, or Ctrl-D.
    Escape,
    /// Tab.
    Tab,
    /// The up arrow.
    Up,
    /// The down arrow.
    Down,
    /// The left arrow.
    Left,
    /// The right arrow.
    Right,
    /// Any other key, by name: `backspace`, `delete`, `home`, `end`,
    /// `page-up`, `page-down`, `back-tab`, `insert` or `f1` to `f12`. Later
    /// versions may name more keys.
    Named(String),
}

impl Key {
    /// The key named `name`, such as `backspace`.
    pub fn named(name: impl Into<String>) -> Self {
        Key::Named(name.into())
    }

    /// Whether this is the key named `name`.
    pub fn is_named(&self, name: &str) -> bool {
        matches!(self, Key::Named(named) if named == name)
    }
}

impl From<host::StreamInfo> for StreamInfo {
    fn from(info: host::StreamInfo) -> Self {
        Self {
            terminal: info.terminal,
            color: info.color,
            columns: info.columns,
        }
    }
}

impl From<host::Info> for Info {
    fn from(info: host::Info) -> Self {
        Self {
            output: info.output.into(),
            status: info.status.into(),
            unicode: info.unicode,
            interactive: info.interactive,
            chat: info.chat,
            live: info.live,
        }
    }
}

impl From<host::Key> for Key {
    fn from(key: host::Key) -> Self {
        match key {
            host::Key::Char(c) => Key::Char(c),
            host::Key::Enter => Key::Enter,
            host::Key::Escape => Key::Escape,
            host::Key::Tab => Key::Tab,
            host::Key::Up => Key::Up,
            host::Key::Down => Key::Down,
            host::Key::Left => Key::Left,
            host::Key::Right => Key::Right,
            host::Key::Named(name) => Key::Named(name),
        }
    }
}

/// Why a terminal operation failed.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalError {
    /// The user pressed Ctrl-C.
    Interrupted,
    /// The terminal could not be read or written.
    Io(String),
}

impl fmt::Display for TerminalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TerminalError::Interrupted => f.write_str("interrupted"),
            TerminalError::Io(message) => write!(f, "terminal: {message}"),
        }
    }
}

impl std::error::Error for TerminalError {}

impl From<TerminalError> for crate::Error {
    fn from(error: TerminalError) -> Self {
        crate::Error::Backend(error.to_string())
    }
}

/// What the terminal supports: whether each stream is a terminal, its width
/// and colour, Unicode, and whether a person can answer questions.
pub fn info() -> Info {
    host::get_info().into()
}

/// Reads one line with the host's line editor, showing `prompt`, as the
/// user typed it: slash commands such as `/help` come back like any other
/// line, for the hook to dispatch. `None` means the input has ended and the
/// session should end.
pub async fn read_line(prompt: &str) -> Result<Option<String>, TerminalError> {
    host::read_line(prompt.to_string()).await
}

/// The lines the user sent during the turn that nothing has read yet,
/// oldest first. [`read_line`] returns the first of them at once, without
/// reading. Empty when the user is not chatting, or without the grant
/// `permissions = { terminal = true }`, which these functions need like
/// [`read_line`].
///
/// An input hook answers [`Input::take_waiting`](crate::Input::take_waiting)
/// with them: it looks at the queue, then takes the plain messages before
/// the first slash command, which stays queued for [`read_line`] at the
/// turn boundary.
///
/// ```no_run
/// # fn demo() -> Vec<String> {
/// let plain = aw::terminal::queued()
///     .iter()
///     .take_while(|line| !line.trim_start().starts_with('/'))
///     .count();
/// aw::terminal::take_queued(plain)
/// # }
/// ```
pub fn queued() -> Vec<String> {
    host::queued()
}

/// Removes and returns the first `count` queued lines, or every queued line
/// when fewer are queued. Lines queued since a call to [`queued`] stay
/// queued behind them.
pub fn take_queued(count: usize) -> Vec<String> {
    host::take_queued(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Completes when a line is queued, at once if one is. It never completes
/// when the user is not chatting, or without the terminal grant.
pub async fn line_queued() {
    host::line_queued().await;
}

/// Reads a single keypress. If nobody can answer, the host ends the session
/// with an error telling the user to run in a terminal.
pub async fn read_key() -> Result<Key, TerminalError> {
    host::read_key().await.map(Into::into)
}

/// Writes `text` to standard output: the answer.
pub async fn write(text: &str) -> Result<(), TerminalError> {
    host::write(text.to_string()).await
}

/// Writes `text` to standard error: progress, status and questions.
pub async fn write_status(text: &str) -> Result<(), TerminalError> {
    host::write_status(text.to_string()).await
}

/// Shows `lines` as this hook's live lines, in place of those it showed
/// before; none removes them. Live lines are progress redrawn in place, such
/// as a line with a spinner per running tool call: the host keeps them under
/// everything written with [`write`] and [`write_status`] and above the
/// turn's input row and the status lines, wraps a line wider than the
/// terminal, shows at most 20 lines, hides them while a question reads keys
/// and removes them when the turn ends. They are not part of the
/// scrollback: write a line's final form with [`write_status`] and leave it
/// out of the next call.
///
/// It needs the `terminal` grant. Each line keeps styling only; line breaks
/// and every other control character are removed. When standard error is
/// not a terminal ([`Info::status`]) nothing is drawn: write plain lines
/// instead.
///
/// ```no_run
/// # async fn demo() -> Result<(), aw::terminal::TerminalError> {
/// aw::terminal::set_live(&["⠼ gh issue list".to_string()])?;
/// // … the call returns …
/// aw::terminal::set_live(&[])?;
/// aw::terminal::write_status("✓ gh issue list  1.3s\n").await?;
/// # Ok(())
/// # }
/// ```
pub fn set_live(lines: &[String]) -> Result<(), TerminalError> {
    host::set_live(lines)
}

/// Suggests `text` as the user's next message: the next [`read_line`] shows
/// it as a dim placeholder the user takes with Tab and sends with Enter, or
/// replaces by typing. It needs the grant `permissions = { suggest = true }`;
/// ask for it with `permissions(suggest)`.
///
/// The last call before that line wins, and the suggestion is gone once the
/// line is read. The host keeps plain text, cut at the first newline and to
/// 200 characters, and ignores it when the user is not chatting.
///
/// ```no_run
/// # fn demo() -> Result<(), aw::terminal::TerminalError> {
/// aw::terminal::suggest("run the tests again")?;
/// # Ok(())
/// # }
/// ```
pub fn suggest(text: &str) -> Result<(), TerminalError> {
    host::suggest(text)
}

/// Completes when the user interrupts the current turn with Ctrl-C.
pub async fn interrupted() {
    host::interrupted().await;
}
