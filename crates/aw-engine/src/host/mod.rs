//! The `aw:host` interfaces: what only the host can provide.

mod commands;
mod conversation;
pub(crate) mod log;
mod manifest;
mod process;
pub(crate) mod rate;
mod state;
mod status;
mod stdio;
mod terminal;
pub(crate) mod text;
mod turn;

pub(crate) use conversation::ConversationStore;
pub use log::LogRecord;
pub(crate) use log::LogSink;
pub use process::Child;
pub(crate) use process::{EndProcesses, KillHandle, ProcessPolicy, Processes, process_denials};
pub(crate) use state::StateStore;
pub(crate) use status::StatusBoard;
pub use status::{StatusColor, StatusLine, StatusSpan};
pub use stdio::{MAX_STDIO_LINE, StdioError};
pub(crate) use terminal::NoTerminal;
pub use terminal::{Key, NamedKey, StreamInfo, Terminal, TerminalError, TerminalInfo, TerminalStream};
pub(crate) use text::cut;
