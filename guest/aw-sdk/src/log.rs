//! Structured logging into the session log through `aw:host/log`.
//!
//! The host adds the hook's name, the session and a timestamp, writes every
//! record to the session's JSONL log and shows records at or above the
//! manifest's stderr level (`warn` by default) to the user.

pub use crate::bindings::aw::host::log::Level;

/// Writes one record. Prefer the [`log!`](crate::log!) macro.
pub fn write(level: Level, message: &str, fields: &serde_json::Value) {
    let fields = if fields.is_null() {
        String::new()
    } else {
        fields.to_string()
    };
    crate::bindings::aw::host::log::log(level, message, &fields);
}

/// Logs a message at a level, with optional structured fields.
///
/// The level is one of `trace`, `debug`, `info`, `warn` and `error`. Fields,
/// when given, are a JSON object in braces before the message.
///
/// ```no_run
/// let path = "src/main.rs";
/// aw::log!(info, "read {path}");
/// aw::log!(warn, { "attempt": 2, "of": 3 }, "retrying after {}ms", 500);
/// ```
#[macro_export]
macro_rules! log {
    ($level:ident, { $($fields:tt)* }, $($message:tt)+) => {
        $crate::log::write(
            $crate::__log_level!($level),
            &::std::format!($($message)+),
            &$crate::__private::json!({ $($fields)* }),
        )
    };
    ($level:ident, $($message:tt)+) => {
        $crate::log::write(
            $crate::__log_level!($level),
            &::std::format!($($message)+),
            &$crate::__private::json!(null),
        )
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_level {
    (trace) => {
        $crate::log::Level::Trace
    };
    (debug) => {
        $crate::log::Level::Debug
    };
    (info) => {
        $crate::log::Level::Info
    };
    (warn) => {
        $crate::log::Level::Warn
    };
    (error) => {
        $crate::log::Level::Error
    };
}
