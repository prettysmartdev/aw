//! `aw:host/terminal`: the user's terminal, behind the [`Terminal`] trait a
//! frontend implements.

use std::sync::Arc;

use futures::future::BoxFuture;
use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::terminal::{self, Error, Info, Key as WitKey, StreamInfo as WitStreamInfo};
use crate::error::{Denial, DeniedCapability, EngineError, HookRef};
use crate::host::text::{Keep, cut, sanitize};
use crate::host::{StatusLine, StdioError};
use crate::sandbox::{HookCtx, Services};
use crate::session::{Activity, AskReason, SessionEvent};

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
    /// The terminal is gone, such as when its window was closed: nothing
    /// can be read from it or written to it any more.
    #[error("the terminal was closed")]
    Closed,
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

    /// Reads one message, showing `prompt`. `None` ends the input. Whether
    /// the terminal waits for the user or returns a line it holds is
    /// settled by this call, not when the future is polled: the session
    /// reports [`Activity::Reading`] after it.
    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>>;

    /// Reads one line for a hook that does not join the `input` stack: the
    /// answer to a question it asks, typed for this read. Such a hook never
    /// gets what is the user's next message: a terminal that queues lines
    /// sent during a turn, keeps typed text, shows a suggestion or holds a
    /// one-shot prompt leaves all of them for
    /// [`read_line`](Terminal::read_line), which only the input hook's
    /// read reaches. `None` ends the input;
    /// [`TerminalError::Unavailable`] when nobody can answer. A terminal
    /// that keeps none of those, the default, reads a line.
    fn read_answer(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        self.read_line(prompt)
    }

    /// Reads one keypress.
    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>>;

    /// The turn failed. Called before the driver can read again,
    /// so a chat can return queued lines to the editor without racing the
    /// asynchronous activity notification used for presentation.
    fn turn_failed(&self) {}

    /// The driver started a turn. Opens any turn input before the driver
    /// continues, paired with the synchronous failure notification.
    fn turn_started(&self) {}

    /// Clears the live region at a turn boundary.
    fn turn_ended(&self) {}

    /// The session received a turn boundary event. A terminal that keeps
    /// live lines can account for a newer turn already started synchronously.
    fn turn_activity(&self, activity: Activity) {
        if activity == Activity::TurnEnded {
            self.turn_ended();
        }
    }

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

    /// Whether the user has interrupted the current turn: true from before
    /// [`interrupted`](Terminal::interrupted) completes until the next
    /// [`read_line`](Terminal::read_line).
    fn turn_interrupted(&self) -> bool;

    /// Shows `lines`, every status line of the session in slot order, in
    /// place of the lines shown before; none removes them. The engine has
    /// already checked the grants and removed control characters. A
    /// terminal draws them under the input and under the spinner, and draws
    /// nothing when it is not one.
    fn status(&self, lines: Vec<StatusLine>) {
        let _ = lines;
    }

    /// The hook names in manifest order, including after a reload.
    fn live_order(&self, hooks: Vec<String>) {
        let _ = hooks;
    }

    /// Replaces one hook's live lines below the cursor. The engine has
    /// checked the grant, capped the list and kept only SGR styling.
    /// The instance identifies the owner of an update. An empty list removes
    /// its lines if it still owns the slot.
    fn live_lines(&self, hook: &str, instance: usize, lines: Vec<String>) {
        let _ = (hook, instance, lines);
    }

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

    fn turn_interrupted(&self) -> bool {
        false
    }
}

fn wit_error(error: TerminalError) -> Error {
    match error {
        TerminalError::Interrupted => Error::Interrupted,
        TerminalError::Unavailable => Error::Io("no terminal to ask".to_string()),
        TerminalError::Closed => Error::Io(error.to_string()),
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

/// Why the user is asked by the call whose code runs now. Ask before
/// anything is awaited: afterwards another call's code may run.
fn ask_reason<T>(accessor: &Accessor<T, HasSelf<HookCtx>>) -> AskReason {
    accessor.with(|mut access| access.get().calls.ask_reason())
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

const MAX_LIVE_LINES: usize = 20;

/// The most of one live line the host looks at, in bytes: the terminal
/// keeps a hook's live lines until the hook replaces them.
const MAX_LIVE_LINE: usize = 4 << 10;

/// The most of a prompt (`read-line`) the host keeps, in bytes, styles
/// included: a prompt waits with its read for as long as the user takes.
pub(crate) const MAX_PROMPT: usize = 16 << 10;

/// `prompt` as it is shown: at most [`MAX_PROMPT`] bytes of it, the cut
/// marked with `…`, and only what styles text in place. It is cut first,
/// so an escape sequence the cut falls in is dropped whole.
fn shown_prompt(mut prompt: String) -> String {
    cut(&mut prompt, MAX_PROMPT);
    sanitize(&prompt, Keep::Styled)
}

/// Keeps printable text and complete SGR sequences. String controls such as
/// OSC and DCS are discarded along with their payloads, including in C1 form.
fn live_line(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        let escape = if c == '\x1b' {
            // Leave a fresh escape to be parsed on the next iteration.
            chars.next_if(|&(_, c)| ('\x20'..='\x7e').contains(&c)).map(|(_, c)| c)
        } else {
            match c {
                '\u{90}' => Some('P'),
                '\u{98}' => Some('X'),
                '\u{9b}' => Some('['),
                '\u{9d}' => Some(']'),
                '\u{9e}' => Some('^'),
                '\u{9f}' => Some('_'),
                _ => None,
            }
        };
        match escape {
            Some('[') => {
                let mut sgr = c == '\x1b';
                while let Some((end, part)) = chars.next_if(|&(_, c)| ('\x20'..='\x7e').contains(&c)) {
                    if ('\x40'..='\x7e').contains(&part) {
                        if part == 'm' && sgr {
                            out.push_str(&line[start..=end]);
                        }
                        break;
                    }
                    sgr &= part.is_ascii_digit() || matches!(part, ';' | ':');
                }
            }
            Some(kind @ (']' | 'P' | 'X' | '^' | '_')) => {
                while let Some((_, part)) = chars.next() {
                    if part == '\u{9c}'
                        || (kind == ']' && part == '\x07')
                        || (part == '\x1b' && chars.next_if(|&(_, c)| c == '\\').is_some())
                    {
                        break;
                    }
                }
            }
            Some(' '..='/') => {
                while chars.next_if(|&(_, c)| (' '..='/').contains(&c)).is_some() {}
                chars.next_if(|&(_, c)| ('0'..='~').contains(&c));
            }
            None if !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}') => out.push(c),
            _ => {}
        }
    }
    out
}

impl Drop for HookCtx {
    fn drop(&mut self) {
        // What the instance logged past its limit and nobody was told of.
        crate::host::log::flush_dropped(&self.services.log, &mut self.log_rate, &self.hook.name);
        if self.terminal && self.services.terminal.info().status.terminal {
            self.services
                .terminal
                .live_lines(&self.hook.name, self.live_instance(), Vec::new());
        }
    }
}

impl HookCtx {
    fn live_instance(&self) -> usize {
        // Each store owns its immutable copy of the nonempty manifest name.
        // Its buffer identifies this instance even if the store data moves.
        self.hook.name.as_ptr().addr()
    }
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

    /// Needs `terminal = true`: queued lines are what the user typed. The
    /// function has no error, so a hook without the grant gets none, and
    /// the user is told as for any other refused terminal call.
    fn queued(&mut self) -> Vec<String> {
        granted(self).map(|terminal| terminal.queued()).unwrap_or_default()
    }

    /// Needs `terminal = true`, like `write-status`.
    fn set_live(&mut self, lines: Vec<String>) -> Result<(), Error> {
        let terminal = granted(self)?;
        if terminal.info().status.terminal {
            let lines = lines
                .into_iter()
                .take(MAX_LIVE_LINES)
                .map(|mut line| {
                    cut(&mut line, MAX_LIVE_LINE);
                    live_line(&line)
                })
                .collect();
            terminal.live_lines(&self.hook.name, self.live_instance(), lines);
        }
        Ok(())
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
    /// The input hook's read is the user's next message. Any other
    /// hook's read is a question it asks: it is answered by a line typed
    /// for it, never by a line the user queued, text they were typing, a
    /// suggestion or a one-shot prompt, which stay for the input hook.
    async fn read_line(accessor: &Accessor<T, Self>, prompt: String) -> Result<Option<String>, Error> {
        let reason = ask_reason(accessor);
        let (terminal, hook, services) = terminal_of(accessor)?;
        // Each read waits with its prompt for as long as the user takes,
        // so an instance has a bounded number of them, each with a
        // bounded prompt.
        let _waiting = accessor
            .with(|mut access| access.get().held.question())
            .map_err(Error::Io)?;
        let prompt = shown_prompt(prompt);
        if accessor.with(|mut access| access.get().reads_input) {
            terminal.commands(services.registry.list(&hook.name).await);
            let line = terminal.read_line(prompt);
            // After the call, so what the terminal settled is known to
            // whoever hears of the read.
            let _ = services.events.send(SessionEvent::Activity(Activity::Reading));
            return line.await.map_err(wit_error);
        }
        let _ = services.events.send(SessionEvent::Activity(Activity::Asking(reason)));
        let answer = terminal.read_answer(prompt).await;
        let _ = services.events.send(SessionEvent::Activity(Activity::Answered));
        match answer {
            Ok(answer) => Ok(answer),
            Err(error) => Err(unanswered(error, hook, &services).await),
        }
    }

    async fn read_key(accessor: &Accessor<T, Self>) -> Result<WitKey, Error> {
        let reason = ask_reason(accessor);
        let (terminal, hook, services) = terminal_of(accessor)?;
        let _ = services.events.send(SessionEvent::Activity(Activity::Asking(reason)));
        let key = terminal.read_key().await;
        let _ = services.events.send(SessionEvent::Activity(Activity::Answered));
        match key {
            Ok(key) => Ok(wit_key(key)),
            Err(error) => Err(unanswered(error, hook, &services).await),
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
        let interrupted = terminal.interrupted();
        // Known at the first poll, so a hook can ask whether the turn was
        // stopped without waiting.
        if !terminal.turn_interrupted() {
            interrupted.await;
        }
    }
}

/// What `hook` is told when its question got no answer. When nobody can
/// answer at all, the session ends with [`EngineError::NeedsTerminal`].
async fn unanswered(error: TerminalError, hook: HookRef, services: &Services) -> Error {
    if error == TerminalError::Unavailable {
        services.abort(EngineError::NeedsTerminal { hook });
        if services.aborts_end_the_session() {
            // Nobody can answer and the session is ending: the hook
            // waits until it is stopped, so nothing it would do next
            // (such as reporting a failed tool call) races the error.
            std::future::pending::<()>().await;
        }
    }
    wit_error(error)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;
    use std::sync::Mutex;

    use aw_data::{AwHome, Defaults, Manifest, ProcessEnv, ResolvedManifest};
    use tokio::sync::mpsc;

    use super::*;
    use crate::commands::Registry;
    use crate::host::{ConversationStore, LogSink, StateStore, StatusBoard};
    use crate::sandbox::Sandbox;

    struct LiveTerminal {
        tty: bool,
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl Terminal for LiveTerminal {
        fn info(&self) -> TerminalInfo {
            let mut info = NoTerminal.info();
            info.status.terminal = self.tty;
            info
        }

        fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            NoTerminal.read_line(prompt)
        }

        fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
            NoTerminal.read_key()
        }

        fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
            NoTerminal.write(stream, text)
        }

        fn interrupted(&self) -> BoxFuture<'static, ()> {
            NoTerminal.interrupted()
        }

        fn turn_interrupted(&self) -> bool {
            NoTerminal.turn_interrupted()
        }

        fn live_lines(&self, hook: &str, _instance: usize, lines: Vec<String>) {
            self.calls.lock().unwrap().push((hook.into(), lines));
        }
    }

    fn live_store(
        root: &Path,
        terminal: Arc<dyn Terminal>,
        granted: bool,
    ) -> (wasmtime::Store<HookCtx>, crate::events::EventReceiver) {
        store_of(root, terminal, "driver", granted)
    }

    /// The store of a hook named `driver` that joins `kind`.
    fn store_of(
        root: &Path,
        terminal: Arc<dyn Terminal>,
        kind: &str,
        granted: bool,
    ) -> (wasmtime::Store<HookCtx>, crate::events::EventReceiver) {
        let env = ProcessEnv::new(root.to_path_buf())
            .with_var("AW_HOME", root.join("home").to_string_lossy())
            .with_home_dir(root.join("user"));
        let home = AwHome::resolve(&env).unwrap();
        let path = root.join("aw.toml");
        std::fs::write(
            &path,
            format!(
                "[aw]\nmanifest = 1\ndefaults = false\n\n[[hook]]\nname = 'driver'\nkind = '{kind}'\npath = './driver.wasm'\npermissions = {{ terminal = {granted} }}\n"
            ),
        )
        .unwrap();
        let manifest = ResolvedManifest::builder(Manifest::load(&path).unwrap(), &env, &home)
            .defaults(Defaults::default())
            .build()
            .unwrap();
        let session_dir = root.join("session");
        let (events, receiver) = crate::events::channel();
        let log = manifest.log();
        let services = Arc::new(Services {
            _lock: aw_data::session::SessionLock::acquire(&session_dir).unwrap(),
            state: StateStore::new(session_dir.clone()).unwrap(),
            conversation: ConversationStore::new(&session_dir, Vec::new()).unwrap(),
            status: StatusBoard::new(&manifest),
            log: LogSink::new(
                session_dir.join("log.jsonl"),
                "test".into(),
                log.level,
                log.stderr,
                events.clone(),
            ),
            terminal,
            events,
            aborts: mpsc::unbounded_channel().0,
            registry: Registry::new(Default::default(), Default::default(), None),
            manifest: mpsc::unbounded_channel().0,
            running: Default::default(),
            processes: crate::host::Processes::default(),
            guard: None,
        });
        let runtime = crate::Runtime::new().unwrap();
        // With the kind its component's exports bind when it loads.
        let mut hook = manifest.hook("driver").unwrap().clone();
        hook.kinds = vec![kind.parse().unwrap()];
        let sandbox = Sandbox::new(&hook, &env).unwrap();
        (sandbox.store(runtime.engine(), services, None).unwrap(), receiver)
    }

    #[test]
    fn set_live_checks_the_terminal_grant_even_without_a_tty() {
        let home = tempfile::tempdir().unwrap();
        let terminal = Arc::new(LiveTerminal {
            tty: false,
            calls: Mutex::default(),
        });
        let (mut store, mut events) = live_store(home.path(), terminal.clone(), false);
        for _ in 0..2 {
            let result = terminal::Host::set_live(store.data_mut(), vec!["text".into()]);
            assert!(matches!(result, Err(Error::Io(message)) if message.contains("terminal = true")));
        }
        // AW0223 is the designed error for DeniedCapability::Terminal.
        assert!(matches!(
            events.try_recv(),
            Ok(SessionEvent::Denied(Denial {
                capability: DeniedCapability::Terminal,
                ..
            }))
        ));
        assert!(events.try_recv().is_err(), "only one denial per instance");
        assert!(terminal.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn set_live_caps_and_sanitizes_before_forwarding_and_clears_on_drop() {
        let home = tempfile::tempdir().unwrap();
        let terminal = Arc::new(LiveTerminal {
            tty: true,
            calls: Mutex::default(),
        });
        let (mut store, _) = live_store(home.path(), terminal.clone(), true);
        let mut lines: Vec<String> = (1..=25).map(|n| n.to_string()).collect();
        lines[0] = "\r\x1b[2K\x1b[31mfirst\x1b[0m\n".into();
        terminal::Host::set_live(store.data_mut(), lines).unwrap();
        drop(store);
        let calls = terminal.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        let (hook, lines) = &calls[0];
        assert_eq!(hook, "driver");
        assert_eq!(lines.len(), 20);
        assert_eq!(lines[0], "\x1b[31mfirst\x1b[0m");
        assert_eq!(lines[19], "20");
        assert_eq!(calls[1], ("driver".into(), vec![]));
    }

    #[test]
    fn set_live_succeeds_without_drawing_when_stderr_is_piped() {
        let home = tempfile::tempdir().unwrap();
        let terminal = Arc::new(LiveTerminal {
            tty: false,
            calls: Mutex::default(),
        });
        let (mut store, _) = live_store(home.path(), terminal.clone(), true);
        terminal::Host::set_live(store.data_mut(), vec!["text".into()]).unwrap();
        drop(store);
        assert!(terminal.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn live_lines_keep_only_sgr_and_printable_text() {
        let controls = concat!(
            "\r\n\t\x08\x0b\x0c\x7f\u{85}\u{2028}\u{2029}",
            "\x1b[2K\x1b[2J\x1b[4A\x1b[9;9H\x1b[?1049h\x1b[!m",
            "\x1b7\x1b(0\x1b#8\x1bc",
            "\x1b]52;c;clipboard\x07\x1b]0;title\x1b\\",
            "\x1bPimage\x1b\\\x1bXignored\x1b\\\x1b^ignored\x1b\\\x1b_ignored\x1b\\",
            "\u{9b}3A\u{9d}52;c;clipboard\u{9c}\u{90}image\u{9c}",
        );
        let sgr = "\x1b[1;31m警告\x1b[38:2::1:2:3m!\x1b[m";
        assert_eq!(
            live_line(&format!("before{controls}{sgr}after\x1b[")),
            format!("before{sgr}after")
        );
        assert_eq!(live_line("x\x1b[31\x1b[0my\x1b]unterminated"), "x\x1b[0my");
    }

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

    /// A chat's terminal as the engine sees it: a line the user queued for
    /// their next message, and a line typed as an answer.
    struct QueueingTerminal;

    impl Terminal for QueueingTerminal {
        fn info(&self) -> TerminalInfo {
            NoTerminal.info()
        }

        fn read_line(&self, _prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            Box::pin(async { Ok(Some("the user's queued message".to_string())) })
        }

        fn read_answer(&self, _prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            Box::pin(async { Ok(Some("typed for the question".to_string())) })
        }

        fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
            NoTerminal.read_key()
        }

        fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
            NoTerminal.write(stream, text)
        }

        fn interrupted(&self) -> BoxFuture<'static, ()> {
            NoTerminal.interrupted()
        }

        fn turn_interrupted(&self) -> bool {
            NoTerminal.turn_interrupted()
        }
    }

    async fn read_line_as(kind: &str) -> (Result<Option<String>, Error>, Vec<Activity>) {
        let home = tempfile::tempdir().unwrap();
        let (mut store, mut events) = store_of(home.path(), Arc::new(QueueingTerminal), kind, true);
        let read = store
            .run_concurrent(async |accessor| {
                <HasSelf<HookCtx> as terminal::HostWithStore<HookCtx>>::read_line(accessor, "? ".into()).await
            })
            .await
            .unwrap();
        let mut activity = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                SessionEvent::Activity(seen) => activity.push(seen),
                other => panic!("unexpected {other:?}"),
            }
        }
        (read, activity)
    }

    #[tokio::test]
    async fn only_the_input_hooks_read_gets_the_users_next_message() {
        // The input hook reads the user's next message, queued lines first.
        let (read, activity) = read_line_as("input").await;
        assert_eq!(read.unwrap().as_deref(), Some("the user's queued message"));
        assert_eq!(activity, [Activity::Reading]);

        // Any other hook's read is a question: a queued line never answers
        // it, and the session shows that a question is open.
        for kind in ["prompt", "tools", "output", "driver"] {
            let (read, activity) = read_line_as(kind).await;
            assert_eq!(read.unwrap().as_deref(), Some("typed for the question"), "{kind}");
            assert_eq!(
                activity,
                [Activity::Asking(AskReason::Question), Activity::Answered],
                "{kind}"
            );
        }
    }

    /// A terminal nobody answers at, which keeps the prompts it was given.
    #[derive(Default)]
    struct Unanswered {
        prompts: Mutex<Vec<String>>,
    }

    impl Terminal for Unanswered {
        fn info(&self) -> TerminalInfo {
            NoTerminal.info()
        }

        fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            self.prompts.lock().unwrap().push(prompt);
            Box::pin(std::future::pending())
        }

        fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
            NoTerminal.read_key()
        }

        fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
            NoTerminal.write(stream, text)
        }

        fn interrupted(&self) -> BoxFuture<'static, ()> {
            NoTerminal.interrupted()
        }

        fn turn_interrupted(&self) -> bool {
            NoTerminal.turn_interrupted()
        }
    }

    #[tokio::test]
    async fn an_instance_has_a_bounded_number_of_reads_waiting_each_with_a_bounded_prompt() {
        use futures::FutureExt;
        use futures::future::join_all;

        use crate::held::MAX_QUESTIONS;

        let home = tempfile::tempdir().unwrap();
        let terminal = Arc::new(Unanswered::default());
        let (mut store, _events) = store_of(home.path(), terminal.clone(), "tools", true);
        let prompts = terminal.clone();
        store
            .run_concurrent(async |accessor| {
                let read = |prompt: String| {
                    <HasSelf<HookCtx> as terminal::HostWithStore<HookCtx>>::read_line(accessor, prompt)
                };
                let long = format!("\x1b[1m{}", "é".repeat(MAX_PROMPT));
                let mut waiting: Vec<_> = (0..MAX_QUESTIONS).map(|_| Box::pin(read(long.clone()))).collect();
                for read in &mut waiting {
                    assert!(read.now_or_never().is_none(), "nobody answers");
                }
                let refused = read("one more? ".into()).await;
                assert!(
                    matches!(&refused, Err(Error::Io(message)) if message
                        == "hook `driver` has 32 questions waiting for the user, the most a hook may have at once"),
                    "{refused:?}"
                );
                {
                    let prompts = prompts.prompts.lock().unwrap();
                    assert_eq!(
                        prompts.len(),
                        MAX_QUESTIONS,
                        "the refused read never reached the terminal"
                    );
                    for prompt in prompts.iter() {
                        assert!(prompt.len() <= MAX_PROMPT, "{}", prompt.len());
                        assert!(
                            prompt.starts_with("\x1b[1mé") && prompt.ends_with("é…"),
                            "cut and marked"
                        );
                    }
                }
                // A read the hook gave up no longer counts.
                waiting.pop();
                let mut again = Box::pin(read("? ".into()));
                assert!(again.as_mut().now_or_never().is_none(), "it waits for the user");
                drop(again);
                drop(join_all(waiting));
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_read_is_reported_once_the_terminal_settled_it() {
        /// Notes in its first field what was reported before the read.
        #[derive(Default)]
        struct Watching(Mutex<Vec<String>>, Mutex<Option<crate::events::EventReceiver>>);
        impl Terminal for Watching {
            fn info(&self) -> TerminalInfo {
                NoTerminal.info()
            }
            fn read_line(&self, _prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
                let reported = self.1.lock().unwrap().as_mut().unwrap().try_recv();
                self.0.lock().unwrap().push(format!("{reported:?}"));
                Box::pin(async { Ok(None) })
            }
            fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
                NoTerminal.read_key()
            }
            fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
                NoTerminal.write(stream, text)
            }
            fn interrupted(&self) -> BoxFuture<'static, ()> {
                NoTerminal.interrupted()
            }
            fn turn_interrupted(&self) -> bool {
                NoTerminal.turn_interrupted()
            }
        }
        let home = tempfile::tempdir().unwrap();
        let terminal = Arc::new(Watching::default());
        let (mut store, events) = store_of(home.path(), terminal.clone(), "input", true);
        *terminal.1.lock().unwrap() = Some(events);
        store
            .run_concurrent(async |accessor| {
                <HasSelf<HookCtx> as terminal::HostWithStore<HookCtx>>::read_line(accessor, "? ".into()).await
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(terminal.0.lock().unwrap().as_slice(), ["Err(Empty)"]);
        let after = terminal.1.lock().unwrap().as_mut().unwrap().try_recv();
        assert!(
            matches!(after, Ok(SessionEvent::Activity(Activity::Reading))),
            "{after:?}"
        );
    }

    #[tokio::test]
    async fn a_terminal_that_queues_nothing_answers_a_question_with_a_line() {
        struct Lines;
        impl Terminal for Lines {
            fn info(&self) -> TerminalInfo {
                NoTerminal.info()
            }
            fn read_line(&self, _prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
                Box::pin(async { Ok(Some("a line".to_string())) })
            }
            fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
                NoTerminal.read_key()
            }
            fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
                NoTerminal.write(stream, text)
            }
            fn interrupted(&self) -> BoxFuture<'static, ()> {
                NoTerminal.interrupted()
            }

            fn turn_interrupted(&self) -> bool {
                NoTerminal.turn_interrupted()
            }
        }
        assert_eq!(Lines.read_answer("? ".into()).await, Ok(Some("a line".to_string())));
    }
}
