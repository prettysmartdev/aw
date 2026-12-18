//! One tool call, from its spinner to its permanent line in the scrollback.
//! The host owns wrapping, even when the line is taller than the screen.

use aw::display::{CallView, Limits, escape};
use aw::{ToolCall, ToolResult};

use std::time::Duration;

use crate::style::{Style, seconds};

/// How many lines of a failed result are shown beneath its line.
const FAILURE_LINES: usize = 3;

/// Format the call only once, reusing its title for every frame.
pub struct Line {
    title: String,
    style: Style,
    live: bool,
}

impl Line {
    pub fn new(call: &ToolCall, mut style: Style, live: bool) -> Self {
        style.color &= live;
        let view = CallView::new(call);
        let mut title = style.cyan(view.name());
        let summary = view.summary(&Limits::LINE.unicode(style.unicode));
        if !summary.is_empty() {
            title.push(' ');
            title.push_str(&summary);
        }
        Self { title, style, live }
    }

    pub fn started(&self) -> String {
        if self.live {
            String::new()
        } else {
            format!("{}: started\n", self.title)
        }
    }

    pub fn frame(&self, tick: usize) -> String {
        format!("{} {}", self.style.dim(self.style.spinner(tick)), self.title)
    }

    pub fn refused(&self, reason: &str) -> String {
        let detail = format!("refused: {}", escape(reason));
        if self.live {
            self.ended(false, &detail)
        } else {
            format!("{}: {detail}\n", self.title)
        }
    }

    pub fn interrupted(&self, millis: u64) -> String {
        if self.live {
            let duration = duration(millis);
            self.ended(false, &format!("interrupted{}{duration}", self.style.separator()))
        } else {
            format!("{}: interrupted ({})\n", self.title, seconds(millis))
        }
    }

    pub fn finished(&self, result: &ToolResult, millis: u64) -> String {
        // A driver's own result may say so only in its status.
        if result.is_interrupted() || (result.is_error && result.status.as_deref() == Some("interrupted")) {
            return self.interrupted(millis);
        }
        let mut detail = String::new();
        if let Some(status) = &result.status {
            detail.push_str(&escape(status));
            detail.push_str(if self.live { self.style.separator() } else { ", " });
        }
        detail.push_str(&if self.live { duration(millis) } else { seconds(millis) });
        let mut out = if self.live {
            self.ended(!result.is_error, &detail)
        } else {
            let outcome = if result.is_error { "failed" } else { "ok" };
            format!("{}: {outcome} ({detail})\n", self.title)
        };
        if result.is_error {
            for line in result
                .text()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(FAILURE_LINES)
            {
                out.push_str(&format!("  {}\n", self.style.dim(&escape(line))));
            }
        }
        out
    }

    /// What follows a running call's spinner and title: how long it has
    /// run; once a fifth or less of its time limit is left, how long it has
    /// before it is killed; and the status and share done it reported last.
    pub fn progress(
        &self,
        elapsed: Duration,
        left: Option<Duration>,
        status: Option<&str>,
        done: Option<f64>,
    ) -> String {
        let separator = self.style.separator();
        let mut time = whole_seconds(elapsed.as_secs());
        if let Some(left) = left {
            let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
            time.push_str(&format!("{separator}{} left", whole_seconds(seconds)));
        }
        let mut detail = String::new();
        if let Some(status) = status.filter(|status| !status.is_empty()) {
            detail.push_str(separator);
            detail.push_str(status);
        }
        if let Some(done) = done {
            detail.push_str(&format!("{separator}{:.0}%", done * 100.0));
        }
        let time = if left.is_some() {
            self.style.warning(&time)
        } else {
            self.style.dim(&time)
        };
        let detail = if detail.is_empty() {
            detail
        } else {
            self.style.dim(&detail)
        };
        format!("  {time}{detail}")
    }

    fn ended(&self, success: bool, detail: &str) -> String {
        let mark = if success {
            self.style.green(self.style.tick())
        } else {
            self.style.red(self.style.cross())
        };
        format!("{mark} {}  {}\n", self.title, self.style.dim(detail))
    }
}

/// A final duration: `0.1s` under a minute, `4m 12s` from one.
fn duration(millis: u64) -> String {
    if millis < 60_000 {
        seconds(millis)
    } else {
        whole_seconds(millis / 1000)
    }
}

/// `55s`, or `4m 12s` from a minute.
fn whole_seconds(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNICODE: Style = Style {
        color: false,
        unicode: true,
    };
    const ASCII: Style = Style {
        color: false,
        unicode: false,
    };
    const COLOR: Style = Style {
        color: true,
        unicode: true,
    };

    #[test]
    fn no_colour_keeps_marks_and_details_in_both_alphabets() {
        let call = ToolCall::new("1", "shell", r#"{"command":"cargo test"}"#);
        for (style, spinner, tick, cross, sep) in [(UNICODE, "⠋", "✓", "✗", " · "), (ASCII, "|", "+", "x", " - ")]
        {
            let line = Line::new(&call, style, true);
            assert_eq!(line.frame(0), format!("{spinner} shell cargo test"));
            assert_ne!(line.frame(0), line.frame(1));
            assert_eq!(
                line.finished(&ToolResult::ok("1", "hidden"), 1300),
                format!("{tick} shell cargo test  1.3s\n")
            );
            let failed = ToolResult::error("1", "one\n\ntwo\nthree\nfour").with_status("exit 101");
            assert_eq!(
                line.finished(&failed, 4250),
                format!("{cross} shell cargo test  exit 101{sep}4.2s\n  one\n  two\n  three\n")
            );
            assert_eq!(
                line.refused("the user said no"),
                format!("{cross} shell cargo test  refused: the user said no\n")
            );
            assert_eq!(
                line.finished(&ToolResult::interrupted("1"), 2100),
                format!("{cross} shell cargo test  interrupted{sep}2.1s\n")
            );
        }
    }

    #[test]
    fn colours_are_limited_to_the_spinner_name_mark_and_details() {
        let line = Line::new(&ToolCall::new("1", "server__list", "{}"), COLOR, true);
        assert_eq!(line.frame(1), "\x1b[2m⠙\x1b[0m \x1b[36mserver/list\x1b[0m");
        assert_eq!(
            line.finished(&ToolResult::ok("1", "hidden").with_status("neutral"), 120),
            "\x1b[32m✓\x1b[0m \x1b[36mserver/list\x1b[0m  \x1b[2mneutral · 0.1s\x1b[0m\n"
        );
        assert_eq!(
            line.finished(&ToolResult::error("1", "boom"), 0),
            "\x1b[31m✗\x1b[0m \x1b[36mserver/list\x1b[0m  \x1b[2m0.0s\x1b[0m\n  \x1b[2mboom\x1b[0m\n"
        );
    }

    #[test]
    fn logs_are_plain_even_with_colour_enabled() {
        let call = ToolCall::new("1", "gh", r#"{"args":["issue","list","--label","needs triage",""]}"#);
        let line = Line::new(&call, COLOR, false);
        let title = "gh issue list --label 'needs triage' ''";
        assert_eq!(line.started(), format!("{title}: started\n"));
        assert_eq!(
            line.finished(&ToolResult::ok("1", "hidden"), 1320),
            format!("{title}: ok (1.3s)\n")
        );
        let failed = ToolResult::error("1", "bad\x1b[2K").with_status("exit 1\r");
        assert_eq!(
            line.finished(&failed, 200),
            format!("{title}: failed (exit 1\\r, 0.2s)\n  bad\\e[2K\n")
        );
        assert_eq!(line.refused("no\nthanks"), format!("{title}: refused: no\\nthanks\n"));
        assert_eq!(
            line.finished(&ToolResult::interrupted("1"), 220),
            format!("{title}: interrupted (0.2s)\n")
        );
    }

    #[test]
    fn the_same_escaped_arguments_reach_every_line() {
        let call = ToolCall::new(
            "1",
            "read\nfile",
            r#"{"path":"a\r\u001b[2K","range":{"from":4,"to":8}}"#,
        );
        let title = r#"read\nfile path = "a\r\e[2K", range = {"from": 4, "to": 8}"#;
        let line = Line::new(&call, UNICODE, true);
        assert_eq!(line.frame(0), format!("⠋ {title}"));
        assert_eq!(line.finished(&ToolResult::ok("1", ""), 0), format!("✓ {title}  0.0s\n"));
        assert_eq!(
            Line::new(&call, UNICODE, false).started(),
            format!("{title}: started\n")
        );
    }

    #[test]
    fn only_the_shared_limits_shorten_arguments() {
        let command = "echo abc; ".repeat(20) + "echo last";
        let call = ToolCall::new("1", "shell", format!(r#"{{"command":"{command}"}}"#));
        let line = Line::new(&call, ASCII, true);
        assert_eq!(line.frame(0), format!("| shell {command}"));
        assert_eq!(
            line.finished(&ToolResult::ok("1", ""), 120),
            format!("+ shell {command}  0.1s\n")
        );
        let call = ToolCall::new(
            "1",
            "write",
            format!(
                r#"{{"text":"{}","image":"{}"}}"#,
                "a".repeat(500),
                "abcDEF12".repeat(20)
            ),
        );
        assert_eq!(
            Line::new(&call, ASCII, true).frame(1),
            format!(
                "/ write text = \"{}...\" (500 bytes, truncated), image = <base64, 160 bytes>",
                "a".repeat(80)
            )
        );
    }
}
