//! aw's own diagnostics in stdio mode (`aw -s`): one JSON object per line
//! on stderr, in the shape of the session log's records, so a program
//! driving aw never parses prose.
//!
//! Each record has `time`, `level`, `hook` (`aw` for aw itself, or the
//! hook a log record came from), `message`, and `fields`: an error's
//! `code` and `help`, a status line's `kind`, `subject` and `detail`.

use std::time::SystemTime;

use aw_data::{LogLevel, ProcessEnv};
use serde_json::{Map, Value, json};

use crate::error::AwError;
use crate::frontend::{Notice, Status, StatusKind};

/// The hook name of aw's own records.
const AW: &str = "aw";

/// `notice` as one JSON line, with its newline.
pub fn notice_line(notice: &Notice, env: &ProcessEnv) -> String {
    match notice {
        Notice::Error(error) => error_line(error, env),
        Notice::Warning(text) => record(LogLevel::Warn, AW, text, Map::new()),
        Notice::Log { level, source, message } => record(*level, source, message, Map::new()),
    }
}

/// `error` as one JSON line, with its newline: its code, message and fix.
pub fn error_line(error: &AwError, env: &ProcessEnv) -> String {
    let report = error.report(env);
    let mut fields = Map::new();
    fields.insert("code".into(), json!(report.code));
    if let Some(help) = report.help {
        fields.insert("help".into(), json!(help));
    }
    if let Some(location) = report.location {
        fields.insert(
            "location".into(),
            json!({ "path": location.path, "line": location.line, "column": location.column }),
        );
    }
    if !report.causes.is_empty() {
        fields.insert("causes".into(), json!(report.causes));
    }
    record(LogLevel::Error, AW, &report.message, fields)
}

/// `status` as one JSON line, with its newline; `None` for work in
/// progress, which a program has no use for line by line.
pub fn status_line(status: &Status) -> Option<String> {
    let level = if status.kind == StatusKind::Failed {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    let kind = match status.kind {
        StatusKind::Working | StatusKind::Transfer { .. } => return None,
        StatusKind::Progress => "progress",
        StatusKind::Done => "done",
        StatusKind::Failed => "failed",
        StatusKind::Info | StatusKind::Plain => "info",
        StatusKind::Reloaded => "reloaded",
        StatusKind::Forked => "forked",
    };
    let mut fields = Map::new();
    fields.insert("kind".into(), json!(kind));
    if let Some(subject) = &status.subject {
        fields.insert("subject".into(), json!(subject));
    }
    if let Some(detail) = &status.detail {
        fields.insert("detail".into(), json!(detail));
    }
    Some(record(level, AW, &status.text, fields))
}

fn record(level: LogLevel, hook: &str, message: &str, fields: Map<String, Value>) -> String {
    let line = json!({
        "time": aw_data::rfc3339_millis(SystemTime::now()),
        "level": level.as_str(),
        "hook": hook,
        "message": message,
        "fields": fields,
    });
    format!("{line}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::UsageError;

    fn parse(line: &str) -> Value {
        assert!(line.ends_with('\n') && !line.trim_end().contains('\n'), "{line:?}");
        serde_json::from_str(line).unwrap()
    }

    #[test]
    fn errors_carry_their_code_and_fix() {
        let error = AwError::Usage(UsageError::EmptyPrompt);
        let record = parse(&error_line(&error, &ProcessEnv::default()));
        assert_eq!(record["level"], "error");
        assert_eq!(record["hook"], "aw");
        assert_eq!(record["fields"]["code"], "AW0500");
        assert!(record["fields"]["help"].as_str().is_some());
        assert!(record["time"].as_str().is_some());
    }

    #[test]
    fn notices_and_status_lines_are_records() {
        let env = ProcessEnv::default();
        let warning = parse(&notice_line(&Notice::Warning("careful".into()), &env));
        assert_eq!(
            (warning["level"].as_str(), warning["message"].as_str()),
            (Some("warn"), Some("careful"))
        );
        let log = parse(&notice_line(
            &Notice::Log {
                level: LogLevel::Error,
                source: "llm".into(),
                message: "boom".into(),
            },
            &env,
        ));
        assert_eq!(log["hook"], "llm");
        let session = Status {
            kind: StatusKind::Info,
            subject: None,
            text: "session".into(),
            detail: Some("0190".into()),
        };
        let session = parse(&status_line(&session).unwrap());
        assert_eq!(session["fields"]["detail"], "0190");
        let forked = Status {
            kind: StatusKind::Forked,
            subject: None,
            text: "forked aw.toml as proj-fork-1".into(),
            detail: None,
        };
        let forked = parse(&status_line(&forked).unwrap());
        assert_eq!(forked["fields"]["kind"], "forked");
        let working = Status {
            kind: StatusKind::Working,
            subject: None,
            text: "fetching".into(),
            detail: None,
        };
        assert_eq!(status_line(&working), None);
    }
}
