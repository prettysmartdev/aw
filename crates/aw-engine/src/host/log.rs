//! `aw:host/log`: structured records from every hook into one JSONL log, and
//! to the frontend by level.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use aw_data::LogLevel;
use serde_json::{Map, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::bindings::log::{self, Level};
use crate::host::text::{Keep, sanitize};
use crate::sandbox::HookCtx;
use crate::session::SessionEvent;

/// The name records written by the host itself carry as their hook.
pub(crate) const HOST: &str = "aw";

/// One structured log record.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    /// When it was written.
    pub time: SystemTime,
    /// Its severity.
    pub level: LogLevel,
    /// The hook that wrote it, or `aw` for the host.
    pub hook: String,
    /// The message.
    pub message: String,
    /// Structured context.
    pub fields: Map<String, Value>,
}

impl LogRecord {
    pub(crate) fn new(level: LogLevel, hook: &str, message: impl Into<String>) -> Self {
        Self {
            time: SystemTime::now(),
            level,
            hook: hook.to_string(),
            message: message.into(),
            fields: Map::new(),
        }
    }

    fn to_json_line(&self, session: &str) -> String {
        let record = serde_json::json!({
            "time": humantime::format_rfc3339_millis(self.time).to_string(),
            "level": self.level.as_str(),
            "session": session,
            "hook": self.hook,
            "message": self.message,
            "fields": self.fields,
        });
        format!("{record}\n")
    }
}

/// Writes a session's records to its JSONL file and passes those at or above
/// the stderr level to the frontend.
pub(crate) struct LogSink {
    path: PathBuf,
    session: String,
    file_level: LogLevel,
    stderr_level: LogLevel,
    file: Mutex<FileState>,
    events: UnboundedSender<SessionEvent>,
}

/// The log file is opened on the first record, so quiet sessions leave no file.
enum FileState {
    Unopened,
    Open(File),
    Failed,
}

impl LogSink {
    pub(crate) fn new(
        path: PathBuf,
        session: String,
        file_level: LogLevel,
        stderr_level: LogLevel,
        events: UnboundedSender<SessionEvent>,
    ) -> Self {
        Self {
            path,
            session,
            file_level,
            stderr_level,
            file: Mutex::new(FileState::Unopened),
            events,
        }
    }

    pub(crate) fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Writes `record` to the log file, and passes it to the frontend
    /// when it is at or above the stderr level. What the frontend shows
    /// is one line with no control characters or escape sequences: the log file has
    /// the message as written, JSON-escaped.
    pub(crate) fn write(&self, mut record: LogRecord) {
        self.write_to_file(&record);
        if record.level >= self.stderr_level {
            // One line: a message cannot imitate the lines aw prints.
            record.message = sanitize(&record.message, Keep::Plain)
                .split(['\n', '\r'])
                .filter(|line| !line.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let _ = self.events.send(SessionEvent::Log(record));
        }
    }

    /// Writes `record` to the log file only, for what the frontend is told
    /// about another way.
    pub(crate) fn write_to_file(&self, record: &LogRecord) {
        if record.level >= self.file_level {
            self.append(record);
        }
    }

    fn append(&self, record: &LogRecord) {
        let mut state = self.file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let FileState::Unopened = *state {
            *state = match self.open() {
                Ok(file) => FileState::Open(file),
                Err(error) => {
                    self.warn_unwritable(&error);
                    FileState::Failed
                }
            };
        }
        if let FileState::Open(file) = &mut *state
            && let Err(error) = file.write_all(record.to_json_line(&self.session).as_bytes())
        {
            self.warn_unwritable(&error);
            *state = FileState::Failed;
        }
    }

    fn open(&self) -> std::io::Result<File> {
        if let Some(dir) = self.path.parent() {
            aw_data::create_owner_dir(dir)?;
        }
        aw_data::owner_only(&mut File::options())
            .create(true)
            .append(true)
            .open(&self.path)
    }

    fn warn_unwritable(&self, error: &std::io::Error) {
        let message = format!("could not write the log file {}: {error}", self.path.display());
        let _ = self
            .events
            .send(SessionEvent::Log(LogRecord::new(LogLevel::Warn, HOST, message)));
    }
}

fn log_level(level: Level) -> LogLevel {
    match level {
        Level::Trace => LogLevel::Trace,
        Level::Debug => LogLevel::Debug,
        Level::Info => LogLevel::Info,
        Level::Warn => LogLevel::Warn,
        Level::Error => LogLevel::Error,
    }
}

/// The most of a hook's message, and of its fields, that one record keeps:
/// a hook needs no grant to log.
const MAX_LOG_BYTES: usize = 16 << 10;

/// `text` cut to [`MAX_LOG_BYTES`] at a character boundary.
fn capped(mut text: String) -> String {
    if text.len() > MAX_LOG_BYTES {
        let mut end = MAX_LOG_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

impl log::Host for HookCtx {
    fn log(&mut self, level: Level, message: String, fields: String) {
        let (message, fields) = (capped(message), capped(fields));
        let mut record = LogRecord::new(log_level(level), &self.hook.name, message);
        record.fields = match serde_json::from_str(&fields) {
            Ok(Value::Object(fields)) => fields,
            _ if fields.is_empty() => Map::new(),
            _ => Map::from_iter([("fields".to_string(), Value::String(fields))]),
        };
        self.services.log.write(record);
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    fn sink(dir: &std::path::Path) -> (LogSink, mpsc::UnboundedReceiver<SessionEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let sink = LogSink::new(dir.join("logs/s.jsonl"), "s".into(), LogLevel::Info, LogLevel::Warn, tx);
        (sink, rx)
    }

    #[test]
    fn records_go_to_the_file_and_to_stderr_by_level() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, mut events) = sink(dir.path());
        sink.write(LogRecord::new(LogLevel::Debug, "fs", "too detailed"));
        assert!(!sink.path().exists(), "nothing written below the file level");
        sink.write(LogRecord::new(LogLevel::Info, "fs", "listed"));
        sink.write(LogRecord::new(LogLevel::Error, "fs", "failed"));

        let text = std::fs::read_to_string(sink.path()).unwrap();
        let lines: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["message"], "listed");
        assert_eq!(lines[0]["hook"], "fs");
        assert_eq!(lines[0]["session"], "s");
        assert_eq!(lines[1]["level"], "error");

        match events.try_recv().unwrap() {
            SessionEvent::Log(record) => assert_eq!(record.message, "failed"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn messages_shown_to_the_user_keep_no_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, mut events) = sink(dir.path());
        sink.write(LogRecord::new(
            LogLevel::Error,
            "fs",
            "\u{1b}[2J\u{1b}]0;title\u{7}wiped\r\u{1b}[31mfake\u{1b}[0m",
        ));
        match events.try_recv().unwrap() {
            SessionEvent::Log(record) => assert_eq!(record.message, "wipedfake"),
            other => panic!("unexpected {other:?}"),
        }
        let text = std::fs::read_to_string(sink.path()).unwrap();
        let line: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(
            line["message"],
            "\u{1b}[2J\u{1b}]0;title\u{7}wiped\r\u{1b}[31mfake\u{1b}[0m"
        );
    }

    #[test]
    fn an_unwritable_log_warns_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("logs"), "a file, not a directory").unwrap();
        let (sink, mut events) = sink(dir.path());
        sink.write(LogRecord::new(LogLevel::Info, "fs", "one"));
        sink.write(LogRecord::new(LogLevel::Info, "fs", "two"));
        assert!(
            matches!(events.try_recv(), Ok(SessionEvent::Log(record)) if record.message.contains("could not write"))
        );
        assert!(events.try_recv().is_err());
    }
}
