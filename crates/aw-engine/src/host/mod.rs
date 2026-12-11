//! The `aw:host` interfaces: what only the host can provide.

pub(crate) mod log;
mod process;
mod state;
mod terminal;

pub use log::LogRecord;
pub(crate) use log::LogSink;
pub use process::Child;
pub(crate) use process::ProcessPolicy;
pub(crate) use state::StateStore;
pub(crate) use terminal::NoTerminal;
pub use terminal::{Key, StreamInfo, Terminal, TerminalError, TerminalInfo, TerminalStream};
