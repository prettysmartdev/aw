//! `aw:host/terminal`: the user's terminal, behind the [`Terminal`] trait a
//! frontend implements.

use std::sync::Arc;

use futures::future::BoxFuture;
use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::terminal::{self, Error, Info, Key as WitKey, StreamInfo as WitStreamInfo};
use crate::error::{Denial, DeniedCapability, EngineError, HookRef};
use crate::host::text::{Keep, sanitize};
use crate::host::{StatusLine, StdioError};
use crate::sandbox::{HookCtx, Services};
use crate::session::{Activity, SessionEvent};

/// How text written to one stream may be decorated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamInfo {
    /// Whether the stream is a terminal.
    pub terminal: bool,
    /// Whether to use colour.
    pub color: bool,
    /// The width to wrap at, when the stream is a terminal.
    pub columns: Option<u16>,
}

/// What the user's terminal supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalInfo {
    /// Standard output.
    pub output: StreamInfo,
    /// Standard error.
    pub status: StreamInfo,
    /// Whether symbols may use Unicode.
    pub unicode: bool,
    /// Whether a person can answer single-key questions.
    pub interactive: bool,
    /// Whether the user chats, rather than running one prompt.
    pub chat: bool,
    /// Whether the session runs until its input ends, a failed turn shown
    /// and the next one read: a chat, or stdio mode.
    pub live: bool,
    /// Whether the session is in stdio mode (`aw -s`): stdin and stdout are
    /// a line protocol, through `aw:host/stdio`.
    pub stdio: bool,
}

/// A key the user pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// A character key.
    Char(char),
    /// Enter.
    Enter,
    /// Escape or Ctrl-D.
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
    /// Any other key hooks are told about.
    Named(NamedKey),
}

/// The keys that go by name in `aw:host/terminal`: one typed list, so the
/// frontend that reads keys and the hooks that receive them agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedKey {
    /// Backspace.
    Backspace,
    /// Delete.
    Delete,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Shift-Tab.
    BackTab,
    /// Insert.
    Insert,
    /// A function key, `F1` to `F12`.
    F(u8),
}

impl NamedKey {
    /// Every named key.
    pub const ALL: [NamedKey; 20] = [
        NamedKey::Backspace,
        NamedKey::Delete,
        NamedKey::Home,
        NamedKey::End,
        NamedKey::PageUp,
        NamedKey::PageDown,
        NamedKey::BackTab,
        NamedKey::Insert,
        NamedKey::F(1),
        NamedKey::F(2),
        NamedKey::F(3),
        NamedKey::F(4),
        NamedKey::F(5),
        NamedKey::F(6),
        NamedKey::F(7),
        NamedKey::F(8),
        NamedKey::F(9),
        NamedKey::F(10),
        NamedKey::F(11),
        NamedKey::F(12),
    ];

    /// A function key; none past `F12`.
    pub fn function(number: u8) -> Option<NamedKey> {
        (1..=12).contains(&number).then_some(NamedKey::F(number))
    }

    /// Its name in `aw:host/terminal`.
    pub fn name(self) -> String {
        match self {
            NamedKey::Backspace => "backspace".into(),
            NamedKey::Delete => "delete".into(),
            NamedKey::Home => "home".into(),
            NamedKey::End => "end".into(),
            NamedKey::PageUp => "page-up".into(),
            NamedKey::PageDown => "page-down".into(),
            NamedKey::BackTab => "back-tab".into(),
            NamedKey::Insert => "insert".into(),
            NamedKey::F(number) => format!("f{number}"),
        }
    }
}

impl Key {
    /// The key a name stands for: one character, `enter`, `escape`, `tab`,
    /// an arrow (`up`, `down`, `left`, `right`) or a [`NamedKey`]'s name.
    pub fn from_name(name: &str) -> Option<Key> {
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(Key::Char(c));
        }
        match name {
            "enter" => Some(Key::Enter),
            "escape" => Some(Key::Escape),
            "tab" => Some(Key::Tab),
            "up" => Some(Key::Up),
            "down" => Some(Key::Down),
            "left" => Some(Key::Left),
            "right" => Some(Key::Right),
            named => NamedKey::ALL
                .into_iter()
                .find(|key| key.name() == named)
                .map(Key::Named),
        }
    }
}

/// Where written text goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStream {
    /// Standard output: results.
    Output,
    /// Standard error: progress and status.
    Status,
}

/// Why a terminal operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalError {
    /// The user pressed Ctrl-C.
    #[error("interrupted")]
    Interrupted,
    /// Nobody can answer: input does not come from a person at a terminal.
    /// The session ends with [`EngineError::NeedsTerminal`].
    #[error("no terminal to ask")]
    Unavailable,
    /// The terminal could not be read or written.
    #[error("{0}")]
    Io(String),
}

/// The user's terminal, as hooks reach it through `aw:host/terminal`.
///
/// Every hook of a session shares one terminal, from its own task, so methods
/// take `&self` and reads return futures that own what they need.
pub trait Terminal: Send + Sync {
    /// What the terminal supports.
    fn info(&self) -> TerminalInfo;

    /// Reads one message, showing `prompt`. `None` ends the input.
    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>>;

    /// Reads one keypress.
    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>>;

    /// The driver reported a failed turn. Called before it can read again,
    /// so a chat can return queued lines to the editor without racing the
    /// asynchronous activity notification used for presentation.
    fn turn_failed(&self) {}

    /// The driver started a turn. Opens any turn input before the driver
    /// continues, paired with the synchronous failure notification.
    fn turn_started(&self) {}

    /// The lines the user sent during the turn that nothing has read yet,
    /// oldest first. A chat terminal queues them and returns the first from
    /// [`read_line`](Terminal::read_line) without reading; a terminal that
    /// queues nothing, the default, returns none.
    fn queued(&self) -> Vec<String> {
        Vec::new()
    }

    /// Removes and returns the first `count` queued lines, or every queued
    /// line when fewer are queued. The default queues nothing.
    fn take_queued(&self, count: usize) -> Vec<String> {
        let _ = count;
        Vec::new()
    }

    /// Completes when a line is queued, at once if one is. The default
    /// queues nothing, so it never completes.
    fn line_queued(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }

    /// Writes `text` to `stream`.
    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError>;

    /// Completes when the user interrupts the current turn.
    fn interrupted(&self) -> BoxFuture<'static, ()>;

    /// Shows `lines`, every status line of the session in slot order, in
    /// place of the lines shown before; none removes them. The engine has
    /// already checked the grants and removed control characters. A
    /// terminal draws them under the input and under the spinner, and draws
    /// nothing when it is not one.
    fn status(&self, lines: Vec<StatusLine>) {
        let _ = lines;
    }

    /// Shows `lines` as the live lines of `hook`, in place of those it showed
    /// before; none removes them. Live lines are progress redrawn in place,
    /// such as a spinner per running tool call: a terminal keeps them under
    /// everything written and above the turn's input row and the status
    /// lines, wraps a line wider than the screen, shows the last rows that
    /// fit when they do not all fit, hides them while a question reads
    /// keys, and keeps each hook's lines apart. The
    /// engine has checked the grant and kept only styling in each line. A
    /// terminal that cannot redraw, the default, shows nothing.
    fn live(&self, hook: &str, lines: Vec<String>) {
        let _ = (hook, lines);
    }

    /// Removes any live lines the hooks left at the end of a turn.
    fn clear_live(&self) {}

    /// Suggests the user's next message: the next
    /// [`read_line`](Terminal::read_line) shows `text` as a placeholder the
    /// user takes with Tab, and forgets it once it returns. The last
    /// suggestion before it wins. The engine has checked the grant and made
    /// `text` one line of plain text. A terminal nobody chats at ignores
    /// it.
    fn suggest(&self, text: String) {
        let _ = text;
    }

    /// Every slash command the user can run now, given before each
    /// [`read_line`](Terminal::read_line) so the line editor can complete
    /// them. A terminal that completes nothing ignores them.
    fn commands(&self, commands: Vec<crate::CommandInfo>) {
        let _ = commands;
    }

    /// Reads the next line of stdin in stdio mode, without its line ending;
    /// `None` at the end of input. Reads are served one at a time. Outside
    /// stdio mode, [`StdioError::Unavailable`].
    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        Box::pin(async { Err(StdioError::Unavailable) })
    }

    /// Writes `line` and a newline to stdout in stdio mode and flushes it;
    /// the engine has checked it holds no line ending. Outside stdio mode,
    /// [`StdioError::Unavailable`].
    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        let _ = line;
        Err(StdioError::Unavailable)
    }
}

/// No terminal: nothing to read, writes are dropped and nobody can answer.
pub(crate) struct NoTerminal;

impl Terminal for NoTerminal {
    fn info(&self) -> TerminalInfo {
        let plain = StreamInfo {
            terminal: false,
            color: false,
            columns: None,
        };
        TerminalInfo {
            output: plain,
            status: plain,
            unicode: false,
            interactive: false,
            chat: false,
            live: false,
            stdio: false,
        }
    }

    fn read_line(&self, _prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        Box::pin(async { Ok(None) })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        Box::pin(async { Err(TerminalError::Unavailable) })
    }

    fn write(&self, _stream: TerminalStream, _text: &str) -> Result<(), TerminalError> {
        Ok(())
    }

    fn interrupted(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }
}

fn wit_error(error: TerminalError) -> Error {
    match error {
        TerminalError::Interrupted => Error::Interrupted,
        TerminalError::Unavailable => Error::Io("no terminal to ask".to_string()),
        TerminalError::Io(message) => Error::Io(message),
    }
}

fn wit_key(key: Key) -> WitKey {
    match key {
        Key::Char(c) => WitKey::Char(c),
        Key::Enter => WitKey::Enter,
        Key::Escape => WitKey::Escape,
        Key::Tab => WitKey::Tab,
        Key::Up => WitKey::Up,
        Key::Down => WitKey::Down,
        Key::Left => WitKey::Left,
        Key::Right => WitKey::Right,
        Key::Named(key) => WitKey::Named(key.name()),
    }
}

fn wit_stream_info(info: StreamInfo) -> WitStreamInfo {
    WitStreamInfo {
        terminal: info.terminal,
        color: info.color,
        columns: info.columns,
    }
}

/// A granted call's terminal, the calling hook and the session services.
pub(super) type Granted = (Arc<dyn Terminal>, HookRef, Arc<Services>);

/// The session's terminal and what a call needs to report through it, if
/// the hook is granted the terminal. A hook without the grant is refused
/// with an error naming the grant; the user is told once per instance, so a
/// hook that writes every token does not repeat the same error.
pub(super) fn terminal_of<T>(accessor: &Accessor<T, HasSelf<HookCtx>>) -> Result<Granted, Error> {
    accessor.with(|mut access| {
        let ctx = access.get();
        granted(ctx)?;
        Ok((
            Arc::clone(&ctx.services.terminal),
            ctx.hook.clone(),
            Arc::clone(&ctx.services),
        ))
    })
}

/// The session's terminal if the hook is granted it; otherwise the error
/// naming the grant, the user told once per instance.
fn granted(ctx: &mut HookCtx) -> Result<Arc<dyn Terminal>, Error> {
    if !ctx.terminal {
        let denial = Denial {
            hook: ctx.hook.clone(),
            capability: DeniedCapability::Terminal,
        };
        let message = denial.to_string();
        if !std::mem::replace(&mut ctx.terminal_denied, true) {
            let _ = ctx.services.events.send(SessionEvent::Denied(denial));
        }
        return Err(Error::Io(format!(
            "{message}; grant it with `permissions = {{ terminal = true }}`"
        )));
    }
    Ok(Arc::clone(&ctx.services.terminal))
}

/// The longest suggestion a hook may make, in characters; longer ones are
/// cut.
pub const MAX_SUGGESTION: usize = 200;

/// `text` as a suggestion: plain text, its first line only, at most
/// [`MAX_SUGGESTION`] characters, trimmed.
pub(crate) fn suggestion(text: &str) -> String {
    let plain = sanitize(text, Keep::Plain);
    let line = plain.split(['\n', '\r']).next().unwrap_or_default();
    line.trim()
        .chars()
        .take(MAX_SUGGESTION)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// `text` as one live line: its styling kept, every other control character
/// and escape sequence removed, line breaks and the erase-line a written
/// spinner uses included, and a tab shown as a space.
pub(crate) fn live_line(text: &str) -> String {
    sanitize(text, Keep::Styled)
        .replace("\x1b[2K", "")
        .chars()
        .filter(|c| !matches!(c, '\n' | '\r'))
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect()
}

/// `get-info` and `interrupted` need no grant: they show and read nothing
/// of the user's, and the driver needs both to know whether the user chats
/// and to stop a turn on Ctrl-C. `suggest` needs `suggest = true`, not the
/// terminal: it shows text the user must still take and send.
impl terminal::Host for HookCtx {
    fn suggest(&mut self, text: String) -> Result<(), Error> {
        if !self.suggest {
            let denial = Denial {
                hook: self.hook.clone(),
                capability: DeniedCapability::Suggest,
            };
            let message = denial.to_string();
            if !std::mem::replace(&mut self.suggest_denied, true) {
                let _ = self.services.events.send(SessionEvent::Denied(denial));
            }
            return Err(Error::Io(format!(
                "{message}; grant it with `permissions = {{ suggest = true }}`"
            )));
        }
        if !self.services.terminal.info().chat {
            return Ok(());
        }
        let text = suggestion(&text);
        if !text.is_empty() {
            self.services.terminal.suggest(text);
        }
        Ok(())
    }

    /// Needs `terminal = true`, as writing does. Each line keeps styling
    /// only, so no hook moves the cursor or breaks out of its lines.
    fn set_live(&mut self, lines: Vec<String>) -> Result<(), Error> {
        let terminal = granted(self)?;
        if !terminal.info().status.terminal {
            return Ok(());
        }
        let lines = lines.iter().map(|line| live_line(line)).collect();
        terminal.live(&self.hook.name, lines);
        Ok(())
    }

    /// Needs `terminal = true`: queued lines are what the user typed. The
    /// function has no error, so a hook without the grant gets none, and
    /// the user is told as for any other refused terminal call.
    fn queued(&mut self) -> Vec<String> {
        granted(self).map(|terminal| terminal.queued()).unwrap_or_default()
    }

    /// As `queued`.
    fn take_queued(&mut self, count: u32) -> Vec<String> {
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        granted(self)
            .map(|terminal| terminal.take_queued(count))
            .unwrap_or_default()
    }

    fn get_info(&mut self) -> Info {
        let info = self.services.terminal.info();
        Info {
            output: wit_stream_info(info.output),
            status: wit_stream_info(info.status),
            unicode: info.unicode,
            interactive: info.interactive,
            chat: info.chat,
            live: info.live,
        }
    }
}

impl<T> terminal::HostWithStore<T> for HasSelf<HookCtx> {
    async fn read_line(accessor: &Accessor<T, Self>, prompt: String) -> Result<Option<String>, Error> {
        let (terminal, hook, services) = terminal_of(accessor)?;
        terminal.commands(services.registry.list(&hook.name).await);
        let _ = services.events.send(SessionEvent::Activity(Activity::Reading));
        terminal
            .read_line(sanitize(&prompt, Keep::Styled))
            .await
            .map_err(wit_error)
    }

    async fn read_key(accessor: &Accessor<T, Self>) -> Result<WitKey, Error> {
        let (terminal, hook, services) = terminal_of(accessor)?;
        let _ = services.events.send(SessionEvent::Activity(Activity::Asking));
        let key = terminal.read_key().await;
        let _ = services.events.send(SessionEvent::Activity(Activity::Answered));
        match key {
            Ok(key) => Ok(wit_key(key)),
            Err(TerminalError::Unavailable) => {
                services.abort(EngineError::NeedsTerminal { hook });
                if services.aborts_end_the_session() {
                    // Nobody can answer and the session is ending: the hook
                    // waits until it is stopped, so nothing it would do next
                    // (such as reporting a failed tool call) races the error.
                    std::future::pending::<()>().await;
                }
                Err(wit_error(TerminalError::Unavailable))
            }
            Err(error) => Err(wit_error(error)),
        }
    }

    async fn write(accessor: &Accessor<T, Self>, text: String) -> Result<(), Error> {
        let (terminal, _, _) = terminal_of(accessor)?;
        terminal
            .write(TerminalStream::Output, &sanitize(&text, Keep::Styled))
            .map_err(wit_error)
    }

    async fn write_status(accessor: &Accessor<T, Self>, text: String) -> Result<(), Error> {
        let (terminal, _, _) = terminal_of(accessor)?;
        terminal
            .write(TerminalStream::Status, &sanitize(&text, Keep::Styled))
            .map_err(wit_error)
    }

    /// Needs `terminal = true`, as `queued`; without it, never completes.
    async fn line_queued(accessor: &Accessor<T, Self>) {
        match accessor.with(|mut access| granted(access.get())) {
            Ok(terminal) => terminal.line_queued().await,
            Err(_) => std::future::pending().await,
        }
    }

    async fn interrupted(accessor: &Accessor<T, Self>) {
        let terminal = accessor.with(|mut access| Arc::clone(&access.get().services.terminal));
        terminal.interrupted().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_are_one_line_of_plain_text() {
        assert_eq!(
            suggestion("  add a \x1b[31mretry\x1b[0m hook\nand more"),
            "add a retry hook"
        );
        assert_eq!(suggestion("\x07beep"), "beep");
        let long = "x".repeat(MAX_SUGGESTION + 50);
        assert_eq!(suggestion(&long).chars().count(), MAX_SUGGESTION);
        assert_eq!(suggestion("\n"), "");
    }

    #[test]
    fn live_lines_keep_only_styling() {
        assert_eq!(
            live_line("\r\x1b[2K\x1b[36mgh\x1b[0m issue\tlist\n\x1b[2J\x1b[5A\x07 x"),
            "\x1b[36mgh\x1b[0m issue list x"
        );
        assert_eq!(live_line(""), "");
    }

    #[test]
    fn keys_by_name() {
        assert_eq!(Key::from_name("y"), Some(Key::Char('y')));
        assert_eq!(Key::from_name("enter"), Some(Key::Enter));
        assert_eq!(Key::from_name("tab"), Some(Key::Tab));
        assert_eq!(Key::from_name("up"), Some(Key::Up));
        assert_eq!(Key::from_name("f12"), Some(Key::Named(NamedKey::F(12))));
        assert_eq!(Key::from_name("yes"), None);
        assert_eq!(Key::from_name(""), None);
        assert_eq!(wit_key(Key::Named(NamedKey::Home)), WitKey::Named("home".into()));
    }
}
