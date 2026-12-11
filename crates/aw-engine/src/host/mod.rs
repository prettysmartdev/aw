//! The `aw:host` interfaces: what only the host can provide.

pub(crate) mod log;
mod state;

pub use log::LogRecord;
pub(crate) use log::LogSink;
pub(crate) use state::StateStore;
