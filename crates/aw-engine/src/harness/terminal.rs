//! A scripted terminal: lines and keys given up front, writes recorded as the
//! screen a person would see.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Notify;

use crate::{Key, StatusLine, StdioError, StreamInfo, Terminal, TerminalError, TerminalInfo, TerminalStream};
use futures::future::BoxFuture;

/// A terminal for in-process sessions. `read_line` returns the scripted lines
/// then ends the input; `read_key` returns the scripted keys.
#[derive(Clone)]
pub struct ScriptedTerminal {
    info: TerminalInfo,
    state: Arc<Mutex<State>>,
    /// Woken when a line is queued.
    queued: Arc<Notify>,
    /// Woken when the user presses Ctrl-C.
    interrupt: Arc<Notify>,
}

#[derive(Default)]
struct State {
    lines: VecDeque<String>,
    /// The lines of stdin in stdio mode.
    stdin: VecDeque<String>,
    keys: VecDeque<Key>,
    screen: Screen,
    stdout: String,
    status: Vec<Vec<String>>,
    /// The suggestion for the next line read.
    pending: Option<String>,
    /// The suggestion each line was read with, in order.
    suggested: Vec<Option<String>>,
    /// Every suggestion the host passed on, in order.
    offered: Vec<String>,
    /// Lines the user sent during a turn that nothing has read yet.
    queue: VecDeque<String>,
    /// The lines taken from the queue with `take_queued`, in order.
    taken: Vec<String>,
    /// Lines to queue when a question is asked, a batch per `read_key`.
    asked: VecDeque<Vec<String>>,
    /// Every `live` call, oldest first: the hook and the lines it showed.
    live: Vec<(String, Vec<String>)>,
    /// How many times the user pressed Ctrl-C.
    interrupts: u64,
    /// How many of them came before the last line read.
    interrupts_before: u64,
    /// Whether the user presses Ctrl-C at the next reload.
    interrupt_at_reload: bool,
}

impl ScriptedTerminal {
    /// A person chatting at a terminal 80 columns wide, typing `lines`.
    pub fn chat<S: Into<String>>(lines: impl IntoIterator<Item = S>) -> Self {
        let stream = StreamInfo {
            terminal: true,
            color: true,
            columns: Some(80),
        };
        Self {
            info: TerminalInfo {
                output: stream,
                status: stream,
                unicode: true,
                interactive: true,
                chat: true,
                live: true,
                stdio: false,
            },
            state: Arc::new(Mutex::new(State {
                lines: lines.into_iter().map(Into::into).collect(),
                ..State::default()
            })),
            queued: Arc::new(Notify::new()),
            interrupt: Arc::new(Notify::new()),
        }
    }

    /// Answers questions with `keys`, in order.
    pub fn keys(self, keys: impl IntoIterator<Item = Key>) -> Self {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys
            .extend(keys);
        self
    }

    /// Turns colour on or off on both streams.
    pub fn color(mut self, color: bool) -> Self {
        self.info.output.color = color;
        self.info.status.color = color;
        self
    }

    /// Makes standard output a pipe, as in `aw run > file`.
    pub fn piped_output(mut self) -> Self {
        self.info.output = StreamInfo {
            terminal: false,
            color: false,
            columns: None,
        };
        self
    }

    /// Makes standard error a pipe, as in `aw 2> log`: no live lines and
    /// no colour on it.
    pub fn piped_status(mut self) -> Self {
        self.info.status = StreamInfo {
            terminal: false,
            color: false,
            columns: None,
        };
        self
    }

    /// Makes the run one-shot: input is not a person, so nobody answers
    /// questions and a failed turn ends the run.
    pub fn one_shot(mut self) -> Self {
        self.info.interactive = false;
        self.info.chat = false;
        self.info.live = false;
        self
    }

    /// Stdio mode (`aw -s`): `lines` are stdin, read through
    /// `aw:host/stdio`, whose writes go to standard output and the screen.
    /// Nobody answers keys, and the session runs until stdin ends.
    pub fn stdio<S: Into<String>>(self, lines: impl IntoIterator<Item = S>) -> Self {
        let mut terminal = self.one_shot();
        terminal.info.live = true;
        terminal.info.stdio = true;
        terminal
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stdin
            .extend(lines.into_iter().map(Into::into));
        terminal
    }

    /// What the screen shows: both streams, with `⎋` for escape, after
    /// line clears are applied.
    pub fn screen(&self) -> String {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).screen.text()
    }

    /// Every status board the session drew, oldest first, each as the text
    /// of its lines.
    pub fn status(&self) -> Vec<Vec<String>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).status.clone()
    }

    /// The suggestion each `read_line` showed, oldest first: none for a
    /// line read without one.
    pub fn suggestions(&self) -> Vec<Option<String>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .suggested
            .clone()
    }

    /// Every suggestion the host passed on, shown or not, oldest first.
    pub fn offered(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .offered
            .clone()
    }

    /// Everything written to standard output.
    pub fn stdout(&self) -> String {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).stdout.clone()
    }

    /// Queues `lines` as if the user sent them while a turn runs: the next
    /// `read_line` returns the first without reading, and `take_queued`
    /// takes them. Call it at any time, also while the session runs.
    pub fn queue<S: Into<String>>(&self, lines: impl IntoIterator<Item = S>) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .queue
            .extend(lines.into_iter().map(Into::into));
        self.queued.notify_waiters();
    }

    /// Queues `lines` when the session next asks a question (`read_key`),
    /// before the key is answered: as if the user sent them while a tool
    /// call waited for approval. Each call adds one batch, queued by the
    /// next question that has none yet.
    pub fn queue_when_asked<S: Into<String>>(self, lines: impl IntoIterator<Item = S>) -> Self {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .asked
            .push_back(lines.into_iter().map(Into::into).collect());
        self
    }

    /// The lines still queued, oldest first.
    pub fn still_queued(&self) -> Vec<String> {
        Terminal::queued(self)
    }

    /// The lines `take_queued` took from the queue, oldest first.
    pub fn taken(&self) -> Vec<String> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).taken.clone()
    }

    /// Presses Ctrl-C: every wait on
    /// [`interrupted`](Terminal::interrupted) begun before now completes.
    /// Call it at any time, also while the session runs.
    pub fn interrupt(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).interrupts += 1;
        self.interrupt.notify_waiters();
    }

    /// Presses Ctrl-C when the session next offers a reload, as at the
    /// question whether to apply it. Only a session whose frontend answers
    /// reloads with [`interrupted_at_reload`](Self::interrupted_at_reload)
    /// has such a question.
    pub fn interrupt_at_reload(self) -> Self {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .interrupt_at_reload = true;
        self
    }

    /// The session offers a reload: whether the user answers it with
    /// Ctrl-C, which is then pressed.
    pub fn interrupted_at_reload(&self) -> bool {
        let pressed = std::mem::take(
            &mut self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .interrupt_at_reload,
        );
        if pressed {
            self.interrupt();
        }
        pressed
    }

    /// Every set of live lines a hook showed, oldest first, as the hook and
    /// its lines; an empty list removed them.
    pub fn live_history(&self) -> Vec<(String, Vec<String>)> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).live.clone()
    }

    /// The live lines each hook shows now, by hook, without the hooks that
    /// show none.
    pub fn live_now(&self) -> Vec<(String, Vec<String>)> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut now: Vec<(String, Vec<String>)> = Vec::new();
        for (hook, lines) in &state.live {
            now.retain(|(shown, _)| shown != hook);
            if !lines.is_empty() {
                now.push((hook.clone(), lines.clone()));
            }
        }
        now
    }
}

impl Terminal for ScriptedTerminal {
    fn info(&self) -> TerminalInfo {
        self.info
    }

    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.interrupts_before = state.interrupts;
        let suggested = state.pending.take();
        // A queued line is returned without reading: the suggestion made
        // for this read is dropped, not shown.
        if let Some(line) = state.queue.pop_front() {
            state.suggested.push(None);
            state.screen.write(&format!("{prompt}{line}\n"));
            return Box::pin(async move { Ok(Some(line)) });
        }
        state.suggested.push(suggested);
        let line = state.lines.pop_front();
        if let Some(line) = &line {
            state.screen.write(&format!("{prompt}{line}\n"));
        }
        Box::pin(async move { Ok(line) })
    }

    /// A question's answer is the next scripted line: never a queued
    /// line, which is the user's next message, and no suggestion is shown.
    fn read_answer(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let line = state.lines.pop_front();
        if let Some(line) = &line {
            state.screen.write(&format!("{prompt}{line}\n"));
        }
        Box::pin(async move { Ok(line) })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        let key = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let key = state.keys.pop_front();
            if let Some(lines) = state.asked.pop_front() {
                state.queue.extend(lines);
                drop(state);
                self.queued.notify_waiters();
            }
            key
        };
        Box::pin(async move { key.ok_or(TerminalError::Unavailable) })
    }

    fn queued(&self) -> Vec<String> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.queue.iter().cloned().collect()
    }

    fn take_queued(&self, count: usize) -> Vec<String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let count = count.min(state.queue.len());
        let taken: Vec<String> = state.queue.drain(..count).collect();
        for line in &taken {
            state.screen.write(&format!("{line}\n"));
        }
        state.taken.extend(taken.iter().cloned());
        taken
    }

    fn line_queued(&self) -> BoxFuture<'static, ()> {
        let state = Arc::clone(&self.state);
        let queued = Arc::clone(&self.queued);
        Box::pin(async move {
            loop {
                let notified = queued.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                if !state.lock().unwrap_or_else(PoisonError::into_inner).queue.is_empty() {
                    return;
                }
                notified.await;
            }
        })
    }

    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if stream == TerminalStream::Output {
            state.stdout.push_str(text);
        }
        state.screen.write(text);
        Ok(())
    }

    fn suggest(&self, text: String) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.offered.push(text.clone());
        state.pending = Some(text);
    }

    fn status(&self, lines: Vec<StatusLine>) {
        let lines = lines.iter().map(StatusLine::text).collect();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .status
            .push(lines);
    }

    fn live_lines(&self, hook: &str, _instance: usize, lines: Vec<String>) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live
            .push((hook.to_string(), lines));
    }

    fn turn_ended(&self) {
        for (hook, _) in self.live_now() {
            self.live_lines(&hook, 0, Vec::new());
        }
    }

    /// Completes at the next [`interrupt`](ScriptedTerminal::interrupt);
    /// never, when the test presses none.
    fn interrupted(&self) -> BoxFuture<'static, ()> {
        let state = Arc::clone(&self.state);
        let interrupt = Arc::clone(&self.interrupt);
        let seen = state.lock().unwrap_or_else(PoisonError::into_inner).interrupts;
        Box::pin(async move {
            loop {
                let notified = interrupt.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                if state.lock().unwrap_or_else(PoisonError::into_inner).interrupts > seen {
                    return;
                }
                notified.await;
            }
        })
    }

    fn turn_interrupted(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.interrupts > state.interrupts_before
    }

    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        let line = if self.info.stdio {
            Ok(self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stdin
                .pop_front())
        } else {
            Err(StdioError::Unavailable)
        };
        Box::pin(async move { line })
    }

    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        if !self.info.stdio {
            return Err(StdioError::Unavailable);
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.stdout.push_str(line);
        state.stdout.push('\n');
        state.screen.write(&format!("{line}\n"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_interrupt_completes_the_waits_begun_before_it() {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new());
        let waiting = terminal.interrupted();
        terminal.interrupt();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
                .await
                .is_ok(),
            "the interrupt ends the wait"
        );
        let later = terminal.interrupted();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), later)
                .await
                .is_err(),
            "a wait begun after the interrupt waits for the next one"
        );
    }

    #[test]
    fn live_lines_are_recorded_per_hook() {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new());
        Terminal::live_lines(&terminal, "ui", 0, vec!["⠋ gh issue list".to_string()]);
        Terminal::live_lines(&terminal, "other", 0, vec!["working".to_string()]);
        Terminal::live_lines(&terminal, "ui", 0, Vec::new());
        assert_eq!(terminal.live_history().len(), 3);
        assert_eq!(
            terminal.live_now(),
            [("other".to_string(), vec!["working".to_string()])]
        );
    }
}

/// The lines on screen. Only what aw's components send is understood: text,
/// newlines, `\r` and clearing the line.
#[derive(Default)]
struct Screen {
    lines: Vec<String>,
}

impl Screen {
    fn write(&mut self, text: &str) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if let Some(after) = rest.strip_prefix("\x1b[2K") {
                self.clear();
                rest = after;
                continue;
            }
            match c {
                '\n' => self.lines.push(String::new()),
                '\r' => self.clear(),
                '\x1b' => self.current().push('⎋'),
                c => self.current().push(c),
            }
            rest = &rest[c.len_utf8()..];
        }
    }

    fn current(&mut self) -> &mut String {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let last = self.lines.len() - 1;
        &mut self.lines[last]
    }

    fn clear(&mut self) {
        self.current().clear();
    }

    fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text
    }
}
