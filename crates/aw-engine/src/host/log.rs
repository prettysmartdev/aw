//! `aw:host/log`: structured records from every hook into one JSONL log, and
//! to the frontend by level.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use aw_data::LogLevel;
use serde_json::{Map, Value};

use crate::bindings::log::{self, Level};
use crate::events::EventSender;
use crate::host::rate::{Admit, Burst};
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
            "time": aw_data::rfc3339_millis(self.time),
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
    events: EventSender,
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
        events: EventSender,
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

    /// Whether a record at `level` goes anywhere: to the file or to the
    /// frontend.
    pub(crate) fn keeps(&self, level: LogLevel) -> bool {
        level >= self.file_level || level >= self.stderr_level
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

/// How many records one instance of a hook may log in each
/// [`LOG_WINDOW`]: a hook needs no grant to log, so a loop must not fill
/// the log file or the screen. The rest are dropped and counted.
pub(crate) const LOG_BURST: u32 = 200;

/// The window [`LOG_BURST`] is counted in.
pub(crate) const LOG_WINDOW: Duration = Duration::from_secs(1);

/// The limiter of one instance's records.
pub(crate) const fn log_burst() -> Burst {
    Burst::new(LOG_BURST, LOG_WINDOW)
}

/// The one record that stands for `dropped` records of `hook`.
fn dropped_lines(hook: &str, dropped: u64) -> LogRecord {
    let lines = if dropped == 1 {
        "1 log line of hook".to_string()
    } else {
        format!("{dropped} log lines of hook")
    };
    let were = if dropped == 1 { "was" } else { "were" };
    let mut record = LogRecord::new(
        LogLevel::Warn,
        HOST,
        format!("{lines} `{hook}` {were} dropped: it logged more than {LOG_BURST} lines in a second"),
    );
    record.fields.insert("hook".to_string(), hook.into());
    record.fields.insert("dropped".to_string(), dropped.into());
    record
}

/// Writes `hook`'s record to `sink` if it fits `burst` at `now`, saying
/// first how many records before it did not; a record that does not fit
/// is dropped and counted. A record no level keeps costs nothing: it is
/// neither parsed nor counted.
fn write_limited(
    sink: &LogSink,
    burst: &mut Burst,
    hook: &str,
    now: Instant,
    level: LogLevel,
    record: impl FnOnce() -> LogRecord,
) {
    if !sink.keeps(level) {
        return;
    }
    match burst.admit(now) {
        Admit::Hold { .. } => return,
        Admit::Pass { held: 0 } => {}
        Admit::Pass { held } => sink.write(dropped_lines(hook, held)),
    }
    sink.write(record());
}

/// Says how many of `hook`'s records were dropped and not yet reported,
/// when its instance ends.
pub(crate) fn flush_dropped(sink: &LogSink, burst: &mut Burst, hook: &str) {
    match burst.take_held() {
        0 => {}
        held => sink.write(dropped_lines(hook, held)),
    }
}

impl log::Host for HookCtx {
    fn log(&mut self, level: Level, message: String, fields: String) {
        let level = log_level(level);
        let hook = self.hook.name.clone();
        write_limited(
            &self.services.log,
            &mut self.log_rate,
            &hook,
            Instant::now(),
            level,
            || {
                let (message, fields) = (capped(message), capped(fields));
                let mut record = LogRecord::new(level, &hook, message);
                record.fields = match serde_json::from_str(&fields) {
                    Ok(Value::Object(fields)) => fields,
                    _ if fields.is_empty() => Map::new(),
                    _ => Map::from_iter([("fields".to_string(), Value::String(fields))]),
                };
                record
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventReceiver;

    fn sink(dir: &std::path::Path) -> (LogSink, EventReceiver) {
        let (tx, rx) = crate::events::channel();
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
    fn a_flood_of_records_is_dropped_with_one_marker() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, mut events) = sink(dir.path());
        let mut burst = log_burst();
        let start = Instant::now();
        let flood = LOG_BURST as usize + 5000;
        for index in 0..flood {
            write_limited(&sink, &mut burst, "noisy", start, LogLevel::Warn, || {
                LogRecord::new(LogLevel::Warn, "noisy", format!("line {index}"))
            });
        }
        let lines = || std::fs::read_to_string(sink.path()).unwrap().lines().count();
        assert_eq!(lines(), LOG_BURST as usize, "the burst is written, the rest dropped");
        // Records no level keeps are free: neither built nor counted.
        write_limited(&sink, &mut burst, "noisy", start, LogLevel::Trace, || {
            panic!("a record below every level is not built")
        });

        // The next second's first record says once what was left out.
        let later = start + LOG_WINDOW;
        for index in 0..2 {
            write_limited(&sink, &mut burst, "noisy", later, LogLevel::Warn, || {
                LogRecord::new(LogLevel::Warn, "noisy", format!("later {index}"))
            });
        }
        let text = std::fs::read_to_string(sink.path()).unwrap();
        let written: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(written.len(), LOG_BURST as usize + 3);
        let marker = &written[LOG_BURST as usize];
        assert_eq!(marker["hook"], HOST);
        assert_eq!(marker["level"], "warn");
        assert_eq!(
            marker["message"],
            "5000 log lines of hook `noisy` were dropped: it logged more than 200 lines in a second"
        );
        assert_eq!(marker["fields"]["dropped"], 5000);
        assert_eq!(written[LOG_BURST as usize + 1]["message"], "later 0");
        assert_eq!(written[LOG_BURST as usize + 2]["message"], "later 1");

        // The frontend saw the burst, the marker and the two, no more.
        let mut shown = 0;
        while events.try_recv().is_ok() {
            shown += 1;
        }
        assert_eq!(shown, LOG_BURST as usize + 3);
    }

    #[test]
    fn records_dropped_last_are_reported_when_the_instance_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (sink, _events) = sink(dir.path());
        let mut burst = log_burst();
        let start = Instant::now();
        for _ in 0..=LOG_BURST {
            write_limited(&sink, &mut burst, "noisy", start, LogLevel::Info, || {
                LogRecord::new(LogLevel::Info, "noisy", "line")
            });
        }
        flush_dropped(&sink, &mut burst, "noisy");
        flush_dropped(&sink, &mut burst, "noisy");
        let text = std::fs::read_to_string(sink.path()).unwrap();
        assert_eq!(text.lines().count(), LOG_BURST as usize + 1, "one marker, once");
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(
            last["message"],
            "1 log line of hook `noisy` was dropped: it logged more than 200 lines in a second"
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
