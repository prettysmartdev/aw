//! The hook supplies one logical line per call, followed by the last lines
//! of the call's output. The host pins these below ordinary writes and above
//! the input row, and does all cursor movement.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use aw::{Deadline, ToolActivity, ToolCall, ToolProgress, ToolUpdate, terminal};
use futures::future::{AbortHandle, abortable};
use futures::{FutureExt, pin_mut, select_biased};

use crate::activity::Line;
use crate::style::Style;
use crate::tail::{self, Tail};

const GRACE: Duration = Duration::from_millis(80);
const TICK: Duration = Duration::from_millis(100);

struct Running {
    call: ToolCall,
    line: Line,
    since: Instant,
    progress: Progress,
}

/// What a running call reported, as its live lines show it.
#[derive(Default)]
struct Progress {
    status: Option<String>,
    done: Option<f64>,
    /// The last deadline, and when it arrived.
    deadline: Option<(Instant, Deadline)>,
    /// The last lines of its output, at most `live_lines`.
    tail: Tail,
}

impl Progress {
    fn update(&mut self, progress: ToolProgress, live_lines: usize, now: Instant) {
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
            self.deadline = Some((now, deadline));
        }
        for chunk in progress.output {
            self.tail.push(chunk, live_lines);
        }
    }

    /// How long the call has before it is killed, once that is a fifth of
    /// its limit or less, counted from when the deadline arrived.
    fn left(&self, now: Instant) -> Option<Duration> {
        let (received, deadline) = self.deadline?;
        let left = Duration::from_millis(deadline.left_ms).saturating_sub(now.saturating_duration_since(received));
        (left <= Duration::from_millis(deadline.limit_ms) / 5).then_some(left)
    }
}

#[derive(Default)]
struct Lines {
    /// Keep the order of starts, even when finishes come in another order.
    running: Vec<Running>,
    style: Style,
    live: bool,
    /// The terminal's width at the last redraw, to cut output lines to.
    width: Option<usize>,
    visible: bool,
    asking: usize,
    /// A call may finish while another asks a question. Write its final
    /// line only once the answer has ended the prompt's line.
    pending: String,
}

impl Lines {
    fn remove(&mut self, call: &ToolCall) -> Option<Running> {
        // A middleware's rewritten call can be refused under the same id
        // as the driver's still-running call.
        let at = self.running.iter().position(|entry| entry.call == *call)?;
        Some(self.running.remove(at))
    }

    fn update(&mut self, activity: ToolActivity, style: Style, live: bool, live_lines: usize, now: Instant) {
        self.live = live;
        self.style = style;
        let text = match activity {
            ToolActivity::Started(call) => {
                let line = Line::new(&call, style, live);
                let text = line.started();
                self.running.push(Running {
                    call,
                    line,
                    since: now,
                    progress: Progress::default(),
                });
                text
            }
            ToolActivity::Progress(ToolUpdate { call_id, progress, .. }) => {
                // Without live lines there is nowhere to show it.
                if live && let Some(entry) = self.running.iter_mut().find(|entry| entry.call.id == call_id) {
                    entry.progress.update(progress, live_lines, now);
                }
                return;
            }
            ToolActivity::Finished(run) => {
                // Ignore a late result after the interrupt backstop fired.
                let Some(entry) = self.remove(&run.call) else { return };
                entry.line.finished(&run.result, run.duration_ms)
            }
            ToolActivity::Refused(refusal) => {
                // Old drivers announced the call before the gate decided.
                self.remove(&refusal.call);
                Line::new(&refusal.call, style, live).refused(&refusal.reason)
            }
            _ => return,
        };
        self.pending.push_str(&text);
    }

    /// Only for calls abandoned without a host-supplied duration.
    fn interrupt(&mut self, now: Instant) {
        for entry in self.running.drain(..) {
            let millis = u64::try_from(now.duration_since(entry.since).as_millis()).unwrap_or(u64::MAX);
            self.pending.push_str(&entry.line.interrupted(millis));
        }
    }

    /// No update during a prompt or a fast call, except to remove a block
    /// that was previously visible.
    fn frames(&mut self, now: Instant) -> Option<Vec<String>> {
        let mut lines = Vec::new();
        if self.live && self.asking == 0 {
            for entry in &self.running {
                if let Some(elapsed) = now.duration_since(entry.since).checked_sub(GRACE) {
                    let tick = elapsed.as_millis() / TICK.as_millis();
                    let progress = &entry.progress;
                    let detail = entry.line.progress(
                        now.duration_since(entry.since),
                        progress.left(now),
                        progress.status.as_deref(),
                        progress.done,
                    );
                    lines.push(format!("{}{detail}", entry.line.frame(tick as usize)));
                    lines.extend(progress.tail.render(self.style, self.width));
                }
            }
        }
        let was_visible = std::mem::replace(&mut self.visible, !lines.is_empty());
        (was_visible || self.visible).then_some(lines)
    }

    /// A new start must not delay the first frame of an earlier call.
    fn next_tick(&self, now: Instant) -> Duration {
        self.running
            .iter()
            .map(|entry| now.duration_since(entry.since))
            .filter(|&elapsed| elapsed < GRACE)
            .map(|elapsed| GRACE - elapsed)
            .min()
            .unwrap_or(TICK)
    }

    fn redraw(&mut self) -> aw::Result<()> {
        if let Some(lines) = self.frames(Instant::now()) {
            terminal::set_live(&lines)?;
        }
        Ok(())
    }

    fn take_output(&mut self) -> String {
        if self.asking == 0 {
            std::mem::take(&mut self.pending)
        } else {
            String::new()
        }
    }
}

#[derive(Default)]
pub struct Ticker {
    lines: Rc<RefCell<Lines>>,
    task: RefCell<Option<AbortHandle>>,
}

impl Ticker {
    pub async fn show(
        &self,
        activity: ToolActivity,
        style: Style,
        live: bool,
        live_lines: usize,
        width: Option<usize>,
    ) -> aw::Result<()> {
        self.lines.borrow_mut().width = width;
        let started = matches!(activity, ToolActivity::Started(_));
        self.lines
            .borrow_mut()
            .update(activity, style, live, live_lines, Instant::now());
        if self.lines.borrow().running.is_empty() {
            self.stop();
        } else if started {
            // Restart the wait so this call gets its own full grace period,
            // even if it starts between two ticks of an earlier call.
            self.stop();
            let lines = Rc::clone(&self.lines);
            let (watch, handle) = abortable(async move { watch(&lines, live).await });
            *self.task.borrow_mut() = Some(handle);
            aw::spawn(async move {
                let _ = watch.await;
            });
        }
        self.flush().await
    }

    fn stop(&self) {
        if let Some(handle) = self.task.borrow_mut().take() {
            handle.abort();
        }
    }

    /// The host sends interrupted results before ending a turn. Discard
    /// any stale calls left by an older driver.
    pub async fn clear(&self) -> aw::Result<()> {
        self.stop();
        self.lines.borrow_mut().running.clear();
        self.flush().await
    }

    pub fn pause(&self) -> aw::Result<Pause<'_>> {
        self.lines.borrow_mut().asking += 1;
        let pause = Pause(&self.lines);
        self.lines.borrow_mut().redraw()?;
        Ok(pause)
    }

    pub async fn flush(&self) -> aw::Result<()> {
        flush(&self.lines).await
    }
}

/// Release the pause even if the prompt future is cancelled.
pub struct Pause<'a>(&'a RefCell<Lines>);

impl Drop for Pause<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().asking -= 1;
    }
}

async fn watch(lines: &RefCell<Lines>, live: bool) -> aw::Result<()> {
    let interrupted = terminal::interrupted().fuse();
    pin_mut!(interrupted);
    if live {
        loop {
            let tick = aw::sleep(lines.borrow().next_tick(Instant::now())).fuse();
            pin_mut!(tick);
            select_biased! {
                () = interrupted => break,
                () = tick => {
                    let mut lines = lines.borrow_mut();
                    lines.width = terminal::info().status.columns.map(usize::from);
                    lines.redraw()?;
                }
            }
        }
    } else {
        interrupted.await;
    }
    // Give the host's Finished event (and its measured time) priority.
    let now = Instant::now();
    aw::sleep(TICK).await;
    lines.borrow_mut().interrupt(now);
    flush(lines).await
}

async fn flush(lines: &RefCell<Lines>) -> aw::Result<()> {
    let text = {
        let mut lines = lines.borrow_mut();
        lines.redraw()?;
        lines.take_output()
    };
    if !text.is_empty() {
        terminal::write_status(&text).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use aw::{OutputStream, ToolCall, ToolRefusal, ToolResult, ToolRun};

    use super::*;

    const STYLE: Style = Style {
        color: false,
        unicode: true,
    };

    fn start(id: &str) -> ToolActivity {
        ToolActivity::Started(ToolCall::new(id, id, "{}"))
    }

    fn finish(id: &str, millis: u64) -> ToolActivity {
        ToolActivity::Finished(ToolRun::new(
            ToolCall::new(id, id, "{}"),
            ToolResult::ok(id, ""),
            millis,
        ))
    }

    #[test]
    fn fast_calls_never_publish_a_spinner() {
        let mut lines = Lines::default();
        let now = Instant::now();
        lines.update(start("list"), STYLE, true, 5, now);
        assert_eq!(lines.take_output(), "");
        assert_eq!(lines.frames(now + Duration::from_millis(79)), None);
        lines.update(finish("list", 50), STYLE, true, 5, now + GRACE);
        assert_eq!(lines.frames(now + TICK), None);
        assert_eq!(lines.take_output(), "✓ list  0.0s\n");
    }

    #[test]
    fn concurrent_calls_have_independent_frames_and_host_timings() {
        let mut lines = Lines::default();
        let now = Instant::now();
        let later = now + Duration::from_millis(50);
        lines.update(start("first"), STYLE, true, 5, now);
        lines.update(start("second"), STYLE, true, 5, later);
        assert_eq!(lines.next_tick(later), Duration::from_millis(30));
        assert_eq!(lines.frames(now + GRACE).unwrap(), ["⠋ first  0s"]);
        assert_eq!(lines.next_tick(now + GRACE), Duration::from_millis(50));
        assert_eq!(lines.frames(later + GRACE).unwrap(), ["⠋ first  0s", "⠋ second  0s"]);
        let tick = now + GRACE + TICK;
        assert_eq!(lines.frames(tick).unwrap(), ["⠙ first  0s", "⠋ second  0s"]);
        lines.update(finish("second", 1250), STYLE, true, 5, tick);
        assert_eq!(lines.frames(tick).unwrap(), ["⠙ first  0s"]);
        assert_eq!(lines.take_output(), "✓ second  1.2s\n");
        lines.update(finish("first", 4000), STYLE, true, 5, tick + TICK);
        assert_eq!(lines.frames(tick + TICK), Some(Vec::new()));
        assert_eq!(lines.take_output(), "✓ first  4.0s\n");
    }

    #[test]
    fn no_terminal_never_publishes_a_frame() {
        let mut lines = Lines::default();
        let now = Instant::now();
        lines.update(start("list"), STYLE, false, 5, now);
        assert_eq!(lines.take_output(), "list: started\n");
        assert_eq!(lines.frames(now + TICK), None);
        lines.update(finish("list", 6000), STYLE, false, 5, now + TICK);
        assert_eq!(lines.take_output(), "list: ok (6.0s)\n");
        assert_eq!(lines.frames(now + TICK), None);
    }

    #[test]
    fn refusals_need_no_start_and_do_not_clear_other_calls() {
        let mut lines = Lines::default();
        let now = Instant::now();
        lines.update(start("other"), STYLE, true, 5, now);
        let denied = ToolRefusal::new(ToolCall::new("1", "write", r#"{"path":"a"}"#), "no");
        lines.update(ToolActivity::Refused(denied), STYLE, true, 5, now);
        assert_eq!(lines.take_output(), "✗ write path = \"a\"  refused: no\n");
        assert_eq!(lines.frames(now + TICK).unwrap(), ["⠋ other  0s"]);
    }

    #[test]
    fn a_refused_rewrite_does_not_end_the_original_call() {
        let mut lines = Lines::default();
        let now = Instant::now();
        lines.update(start("probe"), STYLE, true, 5, now);
        let rewrite = ToolCall::new("probe", "probe", r#"{"n":2}"#);
        let refusal = ToolActivity::Refused(ToolRefusal::new(rewrite, "no"));
        lines.update(refusal, STYLE, true, 5, now);
        assert_eq!(lines.take_output(), "✗ probe n = 2  refused: no\n");
        assert_eq!(lines.frames(now + TICK).unwrap(), ["⠋ probe  0s"]);
        lines.update(finish("probe", 200), STYLE, true, 5, now + TICK * 2);
        assert_eq!(lines.take_output(), "✓ probe  0.2s\n");
    }

    #[test]
    fn old_driver_refusals_remove_only_the_matching_id() {
        let mut lines = Lines::default();
        let now = Instant::now();
        let first = ToolCall::new("1", "shell", r#"{"command":"pwd"}"#);
        let second = ToolCall::new("2", "shell", r#"{"command":"ls"}"#);
        lines.update(ToolActivity::Started(first.clone()), STYLE, true, 5, now);
        lines.update(ToolActivity::Started(second), STYLE, true, 5, now);
        let refusal = ToolActivity::Refused(ToolRefusal::new(first, "no"));
        lines.update(refusal, STYLE, true, 5, now);
        assert_eq!(lines.frames(now + TICK).unwrap(), ["⠋ shell ls  0s"]);
        assert_eq!(lines.take_output(), "✗ shell pwd  refused: no\n");
    }

    #[test]
    fn turn_cleanup_discards_unfinished_calls_and_late_results() {
        let ticker = Ticker::default();
        let now = Instant::now();
        ticker.lines.borrow_mut().update(start("stale"), STYLE, true, 5, now);
        futures::executor::block_on(ticker.clear()).unwrap();
        let mut lines = ticker.lines.borrow_mut();
        assert_eq!(lines.frames(now + TICK), None);
        lines.update(finish("stale", 500), STYLE, true, 5, now + TICK);
        assert_eq!(lines.take_output(), "");
    }

    #[test]
    fn a_prompt_hides_frames_and_defers_results_until_the_answer() {
        let ticker = Ticker::default();
        let now = Instant::now();
        ticker.lines.borrow_mut().update(start("first"), STYLE, true, 5, now);
        ticker.lines.borrow_mut().update(start("second"), STYLE, true, 5, now);
        let pause = ticker.pause().unwrap();
        {
            let mut lines = ticker.lines.borrow_mut();
            assert_eq!(lines.frames(now + TICK), None);
            lines.update(finish("first", 1200), STYLE, true, 5, now + TICK);
            assert_eq!(lines.take_output(), "");
            assert_eq!(lines.frames(now + TICK * 2), None);
        }
        drop(pause);
        let mut lines = ticker.lines.borrow_mut();
        assert_eq!(lines.take_output(), "✓ first  1.2s\n");
        assert_eq!(lines.frames(now + TICK * 2).unwrap(), ["⠙ second  0s"]);
        lines.asking += 1;
        assert_eq!(lines.frames(now + TICK * 3), Some(Vec::new()));
        assert_eq!(lines.frames(now + TICK * 4), None);
    }

    #[test]
    fn progress_draws_beneath_its_own_call_and_only_while_it_runs() {
        let mut lines = Lines::default();
        let now = Instant::now();
        lines.update(start("first"), STYLE, true, 2, now);
        lines.update(start("second"), STYLE, true, 2, now);
        let progress = ToolProgress::new()
            .with_status("3/4 tests")
            .with_done(0.5)
            .with_deadline(Deadline::new(1_000, 300_000))
            .with_output(OutputStream::Stdout, "one\ntwo\nthree\n");
        let update = |id: &str| ToolActivity::Progress(ToolUpdate::new(id, progress.clone()));
        lines.update(update("first"), STYLE, true, 2, now);
        lines.update(update("unknown"), STYLE, true, 2, now);
        assert_eq!(
            lines.frames(now + TICK).unwrap(),
            [
                "⠋ first  0s · 1s left · 3/4 tests · 50%",
                "  │ two",
                "  │ three",
                "⠋ second  0s"
            ]
        );
        lines.update(finish("first", 300), STYLE, true, 2, now + TICK);
        assert_eq!(lines.frames(now + TICK).unwrap(), ["⠋ second  0s"]);
        lines.update(update("first"), STYLE, true, 2, now + TICK);
        assert_eq!(lines.frames(now + TICK).unwrap(), ["⠋ second  0s"]);
    }

    #[test]
    fn interrupt_backstop_ends_only_unfinished_calls_once() {
        let now = Instant::now();
        let mut lines = Lines::default();
        lines.update(start("first"), STYLE, true, 5, now);
        lines.update(start("second"), STYLE, true, 5, now + TICK);
        assert_eq!(lines.frames(now + TICK * 2).unwrap().len(), 2);
        let run = ToolRun::new(
            ToolCall::new("first", "first", "{}"),
            ToolResult::interrupted("first"),
            700,
        );
        lines.update(ToolActivity::Finished(run), STYLE, true, 5, now + TICK * 4);
        lines.interrupt(now + TICK * 4);
        assert_eq!(
            lines.take_output(),
            "✗ first  interrupted · 0.7s\n✗ second  interrupted · 0.3s\n"
        );
        assert_eq!(lines.frames(now + TICK * 5), Some(Vec::new()));
        lines.update(finish("second", 6000), STYLE, true, 5, now + TICK * 6);
        assert_eq!(lines.take_output(), "");
    }
}
