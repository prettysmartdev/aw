//! Tool call lines: `● read_file src/main.rs  ✓ 0.1s`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aw::prelude::*;
use aw::terminal;

use crate::style::{CLEAR_LINE, Style, seconds};

/// How many lines of a failed result are shown beneath its line.
const FAILURE_LINES: usize = 3;

/// The spinner of a running tool call, redrawing its line until stopped.
pub struct Ticker {
    running: Rc<Cell<bool>>,
}

impl Ticker {
    /// Draws `line` with a spinner after it until [`Ticker::stop`].
    pub fn start(style: Style, line: String) -> Self {
        let running = Rc::new(Cell::new(true));
        let still_running = Rc::clone(&running);
        aw::spawn(async move {
            let mut tick = 0;
            while still_running.get() {
                let frame = style.dim(style.spinner(tick));
                if terminal::write_status(&format!("{CLEAR_LINE}{line}  {frame}"))
                    .await
                    .is_err()
                {
                    return;
                }
                aw::sleep(Duration::from_millis(100)).await;
                tick += 1;
            }
        });
        Self { running }
    }

    /// Stops redrawing; the caller draws the line's final form.
    pub fn stop(self) {
        self.running.set(false);
    }
}

/// The line of a call, without its result.
pub fn started(style: Style, width: Option<usize>, call: &ToolCall) -> String {
    let mut line = format!("{} {}", style.bullet(), style.cyan(&call.name));
    if let Some(summary) = call.summary() {
        let room = width.map_or(usize::MAX, |width| {
            width.saturating_sub(call.name.chars().count() + 16).max(10)
        });
        line.push(' ');
        line.push_str(&shorten(&summary, room));
    }
    line
}

/// The final form of the line of a call that finished or was refused, with
/// the first lines of a failure beneath it.
pub fn ended(style: Style, width: Option<usize>, activity: &ToolActivity) -> String {
    let (call, mark, detail, failure) = match activity {
        ToolActivity::Started(call) => return format!("{}\n", started(style, width, call)),
        ToolActivity::Finished(run) if run.result.is_error => (
            &run.call,
            style.red(style.cross()),
            seconds(run.duration_ms),
            Some(run.result.content.as_str()),
        ),
        ToolActivity::Finished(run) => (&run.call, style.green(style.tick()), seconds(run.duration_ms), None),
        ToolActivity::Refused(refusal) => (
            &refusal.call,
            style.red(style.cross()),
            format!("refused: {}", refusal.reason),
            None,
        ),
    };
    let mut out = format!(
        "{CLEAR_LINE}{}  {mark} {}\n",
        started(style, width, call),
        style.dim(&detail)
    );
    for line in failure.into_iter().flat_map(first_lines) {
        let room = width.map_or(usize::MAX, |width| width.saturating_sub(4).max(10));
        out.push_str(&format!("  {}\n", style.dim(&shorten(line, room))));
    }
    out
}

/// The plain line of a call that finished or was refused, for stderr that is
/// not a terminal.
pub fn plain(activity: &ToolActivity) -> Option<String> {
    let describe = |call: &ToolCall| match call.summary() {
        Some(summary) => format!("{} {summary}", call.name),
        None => call.name.clone(),
    };
    let line = match activity {
        ToolActivity::Started(_) => return None,
        ToolActivity::Finished(run) => {
            let outcome = if run.result.is_error { "failed" } else { "ok" };
            let mut line = format!("{}: {outcome} ({})\n", describe(&run.call), seconds(run.duration_ms));
            if run.result.is_error {
                for failure in first_lines(&run.result.content) {
                    line.push_str(&format!("  {failure}\n"));
                }
            }
            line
        }
        ToolActivity::Refused(refusal) => format!("{}: refused: {}\n", describe(&refusal.call), refusal.reason),
    };
    Some(line)
}

fn first_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|line| !line.trim().is_empty()).take(FAILURE_LINES)
}

/// `text` cut to `room` characters, marking the cut.
fn shorten(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.to_string();
    }
    let mut short: String = text.chars().take(room.saturating_sub(3)).collect();
    short.push_str("...");
    short
}

#[cfg(test)]
mod tests {
    use aw::{ToolRefusal, ToolRun};

    use super::*;

    const PLAIN: Style = Style {
        color: false,
        unicode: true,
    };

    fn call() -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"src/main.rs"}"#.into(),
        }
    }

    fn finished(content: &str, is_error: bool) -> ToolActivity {
        ToolActivity::Finished(ToolRun {
            call: call(),
            result: ToolResult {
                call_id: "1".into(),
                content: content.into(),
                is_error,
                status: None,
            },
            duration_ms: 120,
        })
    }

    #[test]
    fn lines_show_the_call_and_its_outcome() {
        assert_eq!(started(PLAIN, None, &call()), "● read_file src/main.rs");
        assert_eq!(
            ended(PLAIN, None, &finished("fn main", false)),
            "\r\x1b[2K● read_file src/main.rs  ✓ 0.1s\n"
        );
        assert_eq!(
            ended(PLAIN, None, &finished("could not read\n\nsecond\nthird\nfourth", true)),
            "\r\x1b[2K● read_file src/main.rs  ✗ 0.1s\n  could not read\n  second\n  third\n"
        );
        let refused = ToolActivity::Refused(ToolRefusal {
            call: call(),
            reason: "the user said no".into(),
        });
        assert_eq!(
            ended(PLAIN, None, &refused),
            "\r\x1b[2K● read_file src/main.rs  ✗ refused: the user said no\n"
        );
    }

    #[test]
    fn plain_lines_use_words() {
        assert_eq!(
            plain(&finished("x", false)).unwrap(),
            "read_file src/main.rs: ok (0.1s)\n"
        );
        assert_eq!(
            plain(&finished("boom", true)).unwrap(),
            "read_file src/main.rs: failed (0.1s)\n  boom\n"
        );
        assert_eq!(plain(&ToolActivity::Started(call())), None);
    }

    #[test]
    fn long_summaries_are_shortened() {
        assert_eq!(shorten("abcdefghijklmnop", 10), "abcdefg...");
        assert!(started(PLAIN, Some(30), &call()).chars().count() <= 30);
    }
}
