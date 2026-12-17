//! Tool call lines: `● read_file src/main.rs  ✓ 0.1s`, and
//! `● shell cargo test  ✗ exit 101 · 4.2s` for a result with a status.
//! MCP tools, named `server__tool`, show as `server/tool`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use aw::prelude::*;
use aw::terminal::TerminalError;
use aw::{Deadline, ToolRun, ToolUpdate, terminal};

use crate::style::{CLEAR_LINE, Style, seconds};
use crate::tail::{self, Tail};

/// How many lines of a failed result are shown beneath its line.
const FAILURE_LINES: usize = 3;

/// The spinner of a running tool call, redrawing its line until stopped.
pub struct Ticker {
    running: Rc<RefCell<Option<Running>>>,
    started: Instant,
}

impl Ticker {
    /// Redraws the call's spinner and elapsed time until the ticker is dropped.
    pub fn start(style: Style, call: &ToolCall, live_lines: usize) -> Self {
        let started = Instant::now();
        let running = Rc::new(RefCell::new(Some(Running::new(call, live_lines))));
        let state = Rc::clone(&running);
        aw::spawn(async move {
            for tick in 0.. {
                let draw = {
                    let mut running = state.borrow_mut();
                    let Some(call) = running.as_mut() else { break };
                    if call.paused {
                        None
                    } else {
                        let width = terminal::info().status.columns.map(usize::from);
                        let line = call.line(style, width, tick, started.elapsed());
                        let tail = std::mem::take(&mut call.restore_tail).then(|| call.tail.render(style));
                        Some((line, tail))
                    }
                };
                if let Some((line, tail)) = draw {
                    if let Some(tail) = tail
                        && terminal::set_live(&tail).is_err()
                    {
                        break;
                    }
                    if terminal::write_status(&line).await.is_err() {
                        break;
                    }
                }
                aw::sleep(Duration::from_millis(100)).await;
            }
        });
        Self { running, started }
    }

    pub fn progress(&self, style: Style, update: ToolUpdate) -> aw::Result<()> {
        if let Some(call) = self.running.borrow_mut().as_mut()
            && call.update(update, self.started.elapsed())
        {
            terminal::set_live(&call.tail.render(style))?;
        }
        Ok(())
    }

    /// Lets the question replace the tool line and restores the call once
    /// the question completes or is cancelled.
    pub fn pause(&self) -> Option<Paused> {
        Paused::new(&self.running)
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.running.borrow_mut().take();
    }
}

pub struct Paused(Rc<RefCell<Option<Running>>>);

impl Paused {
    fn new(running: &Rc<RefCell<Option<Running>>>) -> Option<Self> {
        let mut state = running.borrow_mut();
        let call = state.as_mut().filter(|call| !call.paused)?;
        call.paused = true;
        Some(Self(Rc::clone(running)))
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        if let Some(call) = self.0.borrow_mut().as_mut() {
            call.paused = false;
            call.restore_tail = call.live_lines != 0;
        }
    }
}

struct Running {
    id: String,
    name: String,
    summary: String,
    status: Option<String>,
    done: Option<f64>,
    deadline: Option<(Duration, Deadline)>,
    tail: Tail,
    live_lines: usize,
    paused: bool,
    restore_tail: bool,
}

impl Running {
    fn new(call: &ToolCall, live_lines: usize) -> Self {
        Self {
            id: call.id.clone(),
            name: tail::plain(&display_name(&call.name)),
            summary: call.summary().map_or_else(String::new, |summary| tail::plain(&summary)),
            status: None,
            done: None,
            deadline: None,
            tail: Tail::default(),
            live_lines,
            paused: false,
            restore_tail: false,
        }
    }

    /// Returns whether an output update should be published now.
    fn update(&mut self, update: ToolUpdate, elapsed: Duration) -> bool {
        if update.call_id != self.id {
            return false;
        }
        let progress = update.progress;
        if let Some(status) = progress.status {
            let line = status
                .split(['\r', '\n', '\u{2028}', '\u{2029}'])
                .next()
                .unwrap_or_default();
            self.status = Some(tail::plain(line));
        }
        if let Some(done) = progress.done.filter(|done| !done.is_nan()) {
            self.done = Some(done.clamp(0.0, 1.0));
        }
        if let Some(deadline) = progress.deadline {
            self.deadline = Some((elapsed, deadline));
        }
        let changed = self.live_lines != 0 && !progress.output.is_empty();
        for chunk in progress.output {
            self.tail.push(chunk, self.live_lines);
        }
        changed && !self.paused
    }

    fn line(&self, style: Style, width: Option<usize>, tick: usize, elapsed: Duration) -> String {
        let left = self.deadline.and_then(|(received, deadline)| {
            let left = Duration::from_millis(deadline.left_ms).saturating_sub(elapsed.saturating_sub(received));
            (left <= Duration::from_millis(deadline.limit_ms) / 5).then_some(left)
        });
        let elapsed = elapsed_time(elapsed.as_secs());
        let time = match left {
            Some(left) => format!(
                "{elapsed}{}{left} left",
                style.separator(),
                left = elapsed_time(left.as_secs() + u64::from(left.subsec_nanos() != 0))
            ),
            None => elapsed,
        };
        let done = self
            .done
            .map_or_else(String::new, |done| format!("{}{:.0}%", style.separator(), done * 100.0));
        let frame = style.spinner(tick);
        let essential = frame.chars().count() + 1 + time.chars().count() + done.chars().count();
        let width = width.map_or(usize::MAX, |width| width.saturating_sub(1));
        if width <= essential {
            return format!("{CLEAR_LINE}{}", cut(&format!("{frame} {time}{done}"), width, style));
        }
        let room = width.saturating_sub(essential + 2);
        let description_width =
            2 + self.name.chars().count() + self.summary.chars().count() + usize::from(!self.summary.is_empty());
        let status_room = room.saturating_sub(description_width).max(room / 2);
        let status = self.status.as_deref().filter(|status| !status.is_empty());
        let status = status.map_or_else(String::new, |status| {
            let room = status_room.saturating_sub(style.separator().chars().count());
            if room == 0 {
                String::new()
            } else {
                format!("{}{}", style.separator(), cut(status, room, style))
            }
        });
        let room = room.saturating_sub(status.chars().count());
        let description = if room >= 3 {
            let name = cut(&self.name, room - 2, style);
            let room = room.saturating_sub(name.chars().count() + 3);
            let summary = cut(&self.summary, room, style);
            let summary = if summary.is_empty() {
                String::new()
            } else {
                format!(" {summary}")
            };
            format!("{} {}{summary}  ", style.bullet(), style.cyan(&name))
        } else {
            String::new()
        };
        let time = if left.is_some() {
            style.warning(&time)
        } else {
            style.dim(&time)
        };
        format!(
            "{CLEAR_LINE}{description}{} {time}{}",
            style.dim(frame),
            style.dim(&format!("{status}{done}"))
        )
    }
}

fn elapsed_time(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

fn cut(text: &str, room: usize, style: Style) -> String {
    if room == 0 {
        String::new()
    } else if let Some((end, _)) = text.char_indices().nth(room) {
        let cut = text[..end].char_indices().next_back().map_or(0, |(index, _)| index);
        format!("{}{ellipsis}", &text[..cut], ellipsis = style.ellipsis())
    } else {
        text.to_owned()
    }
}

/// Clears the transient tail before the final line goes into the transcript.
pub async fn draw_ended(
    activity: &ToolActivity,
    style: Option<Style>,
    width: Option<usize>,
    live: bool,
    set_live: impl FnOnce(&[String]) -> Result<(), TerminalError>,
    write_status: impl AsyncFnOnce(&str) -> Result<(), TerminalError>,
) -> Result<(), TerminalError> {
    if live {
        set_live(&[])?;
    }
    let line = match style {
        Some(style) => Some(ended(style, width, activity)),
        None => plain(activity),
    };
    if let Some(line) = line {
        write_status(&line).await?;
    }
    Ok(())
}

/// The line of a call, without its result.
pub fn started(style: Style, width: Option<usize>, call: &ToolCall) -> String {
    let name = display_name(&call.name);
    let mut line = format!("{} {}", style.bullet(), style.cyan(&name));
    if let Some(summary) = call.summary() {
        let room = width.map_or(usize::MAX, |width| {
            width.saturating_sub(name.chars().count() + 16).max(10)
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
        ToolActivity::Finished(run) if run.result.is_error && run.result.status.as_deref() == Some("interrupted") => (
            &run.call,
            style.red(style.cross()),
            outcome(run, style.separator(), elapsed_time(run.duration_ms / 1000)),
            None,
        ),
        ToolActivity::Finished(run) if run.result.is_error => (
            &run.call,
            style.red(style.cross()),
            outcome(run, style.separator(), final_time(run.duration_ms)),
            Some(run.result.text()),
        ),
        ToolActivity::Finished(run) => (
            &run.call,
            style.green(style.tick()),
            outcome(run, style.separator(), final_time(run.duration_ms)),
            None,
        ),
        ToolActivity::Refused(refusal) => (
            &refusal.call,
            style.red(style.cross()),
            format!("refused: {}", refusal.reason),
            None,
        ),
        _ => return String::new(),
    };
    let mut out = format!(
        "{CLEAR_LINE}{}  {mark} {}\n",
        started(style, width, call),
        style.dim(&detail)
    );
    for line in failure.iter().flat_map(|failure| first_lines(failure)) {
        let room = width.map_or(usize::MAX, |width| width.saturating_sub(4).max(10));
        out.push_str(&format!("  {}\n", style.dim(&shorten(line, room))));
    }
    out
}

/// The plain line of a call that finished or was refused, for stderr that is
/// not a terminal.
pub fn plain(activity: &ToolActivity) -> Option<String> {
    let describe = |call: &ToolCall| match call.summary() {
        Some(summary) => format!("{} {summary}", display_name(&call.name)),
        None => display_name(&call.name),
    };
    let line = match activity {
        ToolActivity::Started(_) => return None,
        ToolActivity::Finished(run) => {
            let ended = if run.result.is_error { "failed" } else { "ok" };
            let mut line = format!(
                "{}: {ended} ({})\n",
                describe(&run.call),
                outcome(run, ", ", seconds(run.duration_ms))
            );
            if run.result.is_error {
                for failure in first_lines(&run.result.text()) {
                    line.push_str(&format!("  {failure}\n"));
                }
            }
            line
        }
        ToolActivity::Refused(refusal) => format!("{}: refused: {}\n", describe(&refusal.call), refusal.reason),
        _ => return None,
    };
    Some(line)
}

/// How a run ended: its status, if any, and its duration, joined by
/// `separator`.
fn outcome(run: &ToolRun, separator: &str, time: String) -> String {
    match &run.result.status {
        Some(status) => format!("{status}{separator}{time}"),
        None => time,
    }
}

fn final_time(millis: u64) -> String {
    if millis < 60_000 {
        seconds(millis)
    } else {
        elapsed_time(millis / 1000)
    }
}

/// The name of a tool as the user sees it: `server/tool` for an MCP tool
/// named `server__tool`.
fn display_name(name: &str) -> String {
    match name.split_once("__") {
        Some((server, tool)) if !server.is_empty() && !tool.is_empty() => format!("{server}/{tool}"),
        _ => name.to_string(),
    }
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
    use aw::{OutputStream, ToolProgress, ToolRefusal};
    use futures::executor::block_on;

    use super::*;

    const PLAIN: Style = Style {
        color: false,
        unicode: true,
    };

    fn call() -> ToolCall {
        ToolCall::new("1", "read_file", r#"{"path":"src/main.rs"}"#)
    }

    fn finished(content: &str, is_error: bool) -> ToolActivity {
        let result = ToolResult::ok("1", content);
        let result = if is_error { result.failed() } else { result };
        ToolActivity::Finished(ToolRun::new(call(), result, 120))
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
        let refused = ToolActivity::Refused(ToolRefusal::new(call(), "the user said no"));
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
    fn a_status_shows_how_the_call_ended() {
        let ToolActivity::Finished(mut run) = finished("error[E0308]: mismatched types", true) else {
            unreachable!()
        };
        run.call.name = "shell".into();
        run.call.arguments = r#"{"command":"cargo test"}"#.into();
        run.result.status = Some("exit 101".into());
        let activity = ToolActivity::Finished(run);
        assert_eq!(
            ended(PLAIN, None, &activity),
            "\r\x1b[2K● shell cargo test  ✗ exit 101 · 0.1s\n  error[E0308]: mismatched types\n"
        );
        assert_eq!(
            plain(&activity).unwrap(),
            "shell cargo test: failed (exit 101, 0.1s)\n  error[E0308]: mismatched types\n"
        );
    }

    #[test]
    fn mcp_tools_show_their_server() {
        let mut call = call();
        call.name = "github__search_issues".into();
        call.arguments = r#"{"query":"is:open label:bug"}"#.into();
        assert_eq!(started(PLAIN, None, &call), "● github/search_issues is:open label:bug");
        assert_eq!(display_name("__private"), "__private");
        assert_eq!(display_name("read_file"), "read_file");
    }

    #[test]
    fn long_summaries_are_shortened() {
        assert_eq!(shorten("abcdefghijklmnop", 10), "abcdefg...");
        assert!(started(PLAIN, Some(30), &call()).chars().count() <= 30);
    }

    #[test]
    fn elapsed_time_counts_up_and_the_deadline_counts_down_from_receipt() {
        let mut running = Running::new(&call(), 0);
        let rich = Style { color: true, ..PLAIN };
        let line = |running: &Running, ms| running.line(rich, None, 4, Duration::from_millis(ms));
        assert!(line(&running, 12_000).contains("⠼\x1b[0m \x1b[2m12s\x1b[0m"));
        assert!(line(&running, 65_000).contains("\x1b[2m1m 05s\x1b[0m"));

        let progress = ToolProgress::new()
            .with_deadline(Deadline::new(250_000, 300_000))
            .with_status("31/40 tests")
            .with_done(0.42)
            .with_output(OutputStream::Stdout, "hidden\n");
        assert!(!running.update(ToolUpdate::new("1", progress), Duration::from_secs(50)));
        assert!(running.tail.render(PLAIN).is_empty());
        assert!(line(&running, 239_999).contains("\x1b[2m3m 59s\x1b[0m"));
        assert!(!line(&running, 239_999).contains("left"));
        assert!(line(&running, 240_000).contains("\x1b[33m4m 00s · 1m 00s left\x1b[0m"));
        assert!(line(&running, 245_000).contains("\x1b[33m4m 05s · 55s left\x1b[0m\x1b[2m · 31/40 tests · 42%"));
        assert!(line(&running, 360_000).contains("· 0s left"));
    }

    #[test]
    fn progress_belongs_to_the_running_call_and_is_restored_after_a_question() {
        let state = Rc::new(RefCell::new(Some(Running::new(&call(), 5))));
        let question = Paused::new(&state).unwrap();
        {
            let mut state = state.borrow_mut();
            let running = state.as_mut().unwrap();
            let progress = ToolProgress::new().with_output(OutputStream::Stdout, "one\n");
            assert!(!running.update(ToolUpdate::new("other", progress.clone()), Duration::ZERO));
            assert!(running.tail.render(PLAIN).is_empty());
            assert!(!running.update(ToolUpdate::new("1", progress), Duration::ZERO));
        }
        drop(question);
        let state = state.borrow();
        let running = state.as_ref().unwrap();
        assert!(!running.paused);
        assert!(running.restore_tail);
        assert_eq!(running.tail.render(PLAIN), ["  │ one"]);
    }

    #[test]
    fn the_tool_row_cuts_long_status_and_summary_to_width() {
        let mut running = Running::new(&call(), 5);
        running.summary = "a fairly long path to a file".into();
        running.update(
            ToolUpdate::new("1", ToolProgress::new().with_status("an exceptionally long status")),
            Duration::ZERO,
        );
        let line = running.line(PLAIN, Some(40), 4, Duration::ZERO);
        assert_eq!(line.strip_prefix(CLEAR_LINE).unwrap().chars().count(), 39);
        assert!(line.contains("…  ⠼ 0s · an exception…"), "{line:?}");
        assert_eq!(
            running.line(PLAIN, Some(2), 4, Duration::ZERO),
            format!("{CLEAR_LINE}…")
        );
    }

    #[test]
    fn the_tail_is_cleared_before_a_finished_or_refused_line_is_drawn() {
        for activity in [
            finished("ok", false),
            ToolActivity::Refused(ToolRefusal::new(call(), "no")),
        ] {
            let writes = RefCell::new(Vec::new());
            block_on(draw_ended(
                &activity,
                Some(PLAIN),
                None,
                true,
                |lines| {
                    assert!(lines.is_empty());
                    writes.borrow_mut().push(String::from("clear"));
                    Ok(())
                },
                async |text| {
                    writes.borrow_mut().push(text.to_owned());
                    Ok(())
                },
            ))
            .unwrap();
            assert_eq!(writes.into_inner(), ["clear".to_owned(), ended(PLAIN, None, &activity)]);
        }
    }

    #[test]
    fn without_a_terminal_only_the_plain_final_line_is_written() {
        for (activity, expected) in [
            (ToolActivity::Started(call()), None),
            (
                ToolActivity::Progress(ToolUpdate::new("1", ToolProgress::new().with_status("running"))),
                None,
            ),
            (finished("ok", false), Some("read_file src/main.rs: ok (0.1s)\n")),
        ] {
            let mut written = None;
            block_on(draw_ended(
                &activity,
                None,
                None,
                false,
                |_| panic!("live region updated without a terminal"),
                async |text| {
                    written = Some(text.to_owned());
                    Ok(())
                },
            ))
            .unwrap();
            assert_eq!(written.as_deref(), expected);
        }
    }

    #[test]
    fn interruption_shows_the_status_without_a_failure_excerpt() {
        let result = ToolResult::error("1", "[interrupted by the user]").with_status("interrupted");
        let activity = ToolActivity::Finished(ToolRun::new(call(), result, 12_345));
        assert_eq!(
            ended(PLAIN, None, &activity),
            "\r\x1b[2K● read_file src/main.rs  ✗ interrupted · 12s\n"
        );
    }

    #[test]
    fn a_long_terminal_result_uses_minutes_and_keeps_its_failure_excerpt() {
        let call = ToolCall::new("1", "shell", r#"{"command":"cargo test"}"#);
        let result = ToolResult::error("1", "test failed").with_status("exit 101");
        let activity = ToolActivity::Finished(ToolRun::new(call, result, 252_500));
        assert_eq!(
            ended(PLAIN, None, &activity),
            "\r\x1b[2K● shell cargo test  ✗ exit 101 · 4m 12s\n  test failed\n"
        );
        assert_eq!(
            plain(&activity).unwrap(),
            "shell cargo test: failed (exit 101, 252.5s)\n  test failed\n"
        );
    }
}
