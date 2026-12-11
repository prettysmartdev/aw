//! `aw:host/terminal`: the user's terminal, behind the [`Terminal`] trait a
//! frontend implements.

use std::sync::Arc;

use futures::future::BoxFuture;
use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::terminal::{self, Error, Info, Key as WitKey, StreamInfo as WitStreamInfo};
use crate::error::{EngineError, HookRef};
use crate::sandbox::{HookCtx, Services};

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
}

/// A key the user pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A character key.
    Char(char),
    /// Enter.
    Enter,
    /// Escape or Ctrl-D.
    Escape,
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

    /// Writes `text` to `stream`.
    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError>;

    /// Completes when the user interrupts the current turn.
    fn interrupted(&self) -> BoxFuture<'static, ()>;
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

fn wit_stream_info(info: StreamInfo) -> WitStreamInfo {
    WitStreamInfo {
        terminal: info.terminal,
        color: info.color,
        columns: info.columns,
    }
}

/// The session's terminal and what a call needs to report through it.
fn terminal_of<T>(accessor: &Accessor<T, HasSelf<HookCtx>>) -> (Arc<dyn Terminal>, HookRef, Arc<Services>) {
    accessor.with(|mut access| {
        let ctx = access.get();
        (
            Arc::clone(&ctx.services.terminal),
            ctx.hook.clone(),
            Arc::clone(&ctx.services),
        )
    })
}

impl terminal::Host for HookCtx {
    fn get_info(&mut self) -> Info {
        let info = self.services.terminal.info();
        Info {
            output: wit_stream_info(info.output),
            status: wit_stream_info(info.status),
            unicode: info.unicode,
            interactive: info.interactive,
            chat: info.chat,
        }
    }
}

impl<T> terminal::HostWithStore<T> for HasSelf<HookCtx> {
    async fn read_line(accessor: &Accessor<T, Self>, prompt: String) -> Result<Option<String>, Error> {
        let (terminal, _, _) = terminal_of(accessor);
        terminal.read_line(prompt).await.map_err(wit_error)
    }

    async fn read_key(accessor: &Accessor<T, Self>) -> Result<WitKey, Error> {
        let (terminal, hook, services) = terminal_of(accessor);
        match terminal.read_key().await {
            Ok(Key::Char(c)) => Ok(WitKey::Char(c)),
            Ok(Key::Enter) => Ok(WitKey::Enter),
            Ok(Key::Escape) => Ok(WitKey::Escape),
            Err(TerminalError::Unavailable) => {
                services.abort(EngineError::NeedsTerminal { hook });
                Err(wit_error(TerminalError::Unavailable))
            }
            Err(error) => Err(wit_error(error)),
        }
    }

    async fn write(accessor: &Accessor<T, Self>, text: String) -> Result<(), Error> {
        let (terminal, _, _) = terminal_of(accessor);
        terminal.write(TerminalStream::Output, &text).map_err(wit_error)
    }

    async fn write_status(accessor: &Accessor<T, Self>, text: String) -> Result<(), Error> {
        let (terminal, _, _) = terminal_of(accessor);
        terminal.write(TerminalStream::Status, &text).map_err(wit_error)
    }

    async fn interrupted(accessor: &Accessor<T, Self>) {
        let (terminal, _, _) = terminal_of(accessor);
        terminal.interrupted().await;
    }
}
