//! The chat around a session: where user lines come from, what Ctrl-C does,
//! and the status lines hooks show.
//!
//! The frontend provides the raw [`Console`]; [`ChatTerminal`] decides what
//! it means and is what hooks reach through `aw:host/terminal`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use aw_engine::{
    Activity, Key, StatusLine, StdioError, StreamInfo, Terminal, TerminalError, TerminalInfo, TerminalStream,
};
use futures::future::BoxFuture;
use tokio::sync::{Notify, watch};

use crate::frontend::{Status, StatusKind};

/// How soon a second Ctrl-C must follow the first to exit.
pub const DOUBLE_PRESS: Duration = Duration::from_secs(2);

/// How many lines the line editor's history keeps.
pub const HISTORY_SIZE: usize = 1000;

/// The message suggested on the first line of the chat that follows
/// first-time setup, to show what the agent can change about itself.
pub const ONBOARDING_SUGGESTION: &str = "add a model and usage status line";

/// A message suggested for the user to send, shown in the input line as a
/// dim placeholder until they type. Tab takes it as typed text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The suggested message: one line of plain text.
    pub text: String,
    /// The key that takes it, as the hint beside it names it.
    pub key: &'static str,
}

impl Suggestion {
    /// `text`, taken with Tab.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            key: "tab",
        }
    }
}

/// One slash command an input hook declares in its `aw:metadata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// As typed, with the `/`.
    pub name: String,
    /// What it does, in one line.
    pub summary: String,
}

/// The slash commands of a session, for the line editor to complete: at
/// first those its input stack's hooks declare, head first, then every
/// command the session's registry has, as the input hook reads each line.
/// The input hook dispatches them; `read-line` returns them as typed, like
/// any other line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlashCommands(Vec<SlashCommand>);

impl SlashCommands {
    /// The commands the main input stack of `manifest` declares, from the
    /// metadata in `prepared`. A name a hook nearer the head declares wins.
    pub(crate) fn of(manifest: &aw_data::ResolvedManifest, prepared: &aw_engine::Prepared) -> Self {
        let mut commands: Vec<SlashCommand> = Vec::new();
        for hook in manifest.stack(aw_data::HookKind::Input, &aw_data::StackName::main()) {
            for declared in prepared
                .metadata(&hook.name)
                .map(|metadata| &metadata.commands)
                .into_iter()
                .flatten()
            {
                let name = format!("/{}", declared.name);
                if !commands.iter().any(|known| known.name == name) {
                    commands.push(SlashCommand {
                        name,
                        summary: declared.summary.clone(),
                    });
                }
            }
        }
        Self(commands)
    }

    /// Every command, in the order declared.
    pub fn all(&self) -> &[SlashCommand] {
        &self.0
    }

    /// The commands that complete `typed`, a word starting with `/`; none
    /// for anything else.
    pub fn completing(&self, typed: &str) -> Vec<&SlashCommand> {
        if !typed.starts_with('/') || typed.contains(char::is_whitespace) {
            return Vec::new();
        }
        self.0
            .iter()
            .filter(|command| command.name.starts_with(typed))
            .collect()
    }
}

impl From<Vec<aw_engine::CommandInfo>> for SlashCommands {
    fn from(commands: Vec<aw_engine::CommandInfo>) -> Self {
        commands
            .into_iter()
            .map(|command| SlashCommand {
                name: format!("/{}", command.name),
                summary: command.summary,
            })
            .collect()
    }
}

impl FromIterator<SlashCommand> for SlashCommands {
    fn from_iter<I: IntoIterator<Item = SlashCommand>>(commands: I) -> Self {
        Self(commands.into_iter().collect())
    }
}

/// How the console reads lines for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleSettings {
    /// The file the line editor keeps its history in; its directory exists.
    pub history: std::path::PathBuf,
    /// How many lines the history keeps.
    pub history_size: usize,
    /// The slash commands to complete.
    pub commands: SlashCommands,
    /// Stdio mode (`aw -s`): stdin and stdout are a hook's line protocol,
    /// nothing is drawn, and aw's own diagnostics go to stderr as JSON
    /// lines.
    pub stdio: bool,
}

/// The user's terminal as the frontend provides it.
pub trait Console: Send + Sync {
    /// How each stream may be decorated, and whether stdin is a terminal.
    fn info(&self) -> ConsoleInfo;

    /// Reads a line with the line editor, showing `prompt`, the line
    /// started as `start` says. `None` at the end of input (Ctrl-D);
    /// [`TerminalError::Interrupted`] on Ctrl-C at an empty prompt (Ctrl-C
    /// with text in the line clears it); [`TerminalError::Closed`] once the
    /// terminal is gone, which also ends a read that waits.
    fn read_line(&self, prompt: String, start: LineStart) -> BoxFuture<'static, Result<Option<String>, TerminalError>>;

    /// Keeps an input line open while a turn runs, showing `prompt` and
    /// starting with `text` (what the user typed and did not send before),
    /// until the returned [`TurnInput`] is stopped.
    ///
    /// Each line the user sends (Enter) goes to [`TurnSink::submit`]; Ctrl-C
    /// at an empty line goes to [`TurnSink::interrupt`], and Ctrl-C with text
    /// in the line clears the text. It must return without calling `sink`,
    /// and call it with none of its own locks held: the sink calls back
    /// [`queued`](Self::queued).
    ///
    /// By default there is no input line during a turn: what was typed
    /// comes back unchanged when it is stopped.
    fn turn_input(&self, prompt: String, text: String, sink: TurnSink) -> Box<dyn TurnInput> {
        let _ = (prompt, sink);
        Box::new(NoTurnInput(text))
    }

    /// The lines the user sent during the turn that nothing took yet,
    /// oldest first, in place of those shown before: shown as queued. None
    /// clears them.
    fn queued(&self, lines: Vec<String>) {
        let _ = lines;
    }

    /// `lines` left the queue for the session, oldest first: shown in the
    /// transcript as lines the user sent at `prompt`, at this point.
    /// [`queued`](Self::queued) follows with what is still queued.
    fn taken(&self, prompt: &str, lines: Vec<String>) {
        let _ = (prompt, lines);
    }

    /// Reads one keypress. [`TerminalError::Interrupted`] on Ctrl-C;
    /// [`TerminalError::Closed`] once the terminal is gone, which also ends
    /// a read that waits.
    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>>;

    /// Reads all of stdin, when it is not a terminal.
    fn read_input(&self) -> BoxFuture<'static, io::Result<String>>;

    /// Writes `text` to `stream` as it is. [`TerminalError::Closed`] when
    /// `stream` is a terminal that is gone.
    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError>;

    /// Shows a line from aw itself, such as a hint, on stderr.
    fn status(&self, status: Status);

    /// Shows `lines`, the session's status lines, in place of those shown
    /// before: under the input while a line is read, and under the last
    /// line written otherwise. None removes them.
    fn status_lines(&self, lines: Vec<StatusLine>);

    /// The order of the hooks' live slots.
    fn live_order(&self, hooks: Vec<String>) {
        let _ = hooks;
    }

    /// Replaces one hook's lines directly under the cursor's row.
    fn live_lines(&self, hook: &str, lines: Vec<String>) {
        let _ = (hook, lines);
    }

    /// Removes all live lines at a turn boundary.
    fn clear_live_lines(&self) {}

    /// Completes `commands` from now on, in place of those of
    /// [`ConsoleSettings::commands`]: every slash command the session has
    /// now, given before each line is read.
    fn commands(&self, commands: SlashCommands) {
        let _ = commands;
    }

    /// Reads the next line of stdin, without its line ending, in stdio
    /// mode; `None` at the end of input. Reads are served one at a time,
    /// and a line longer than [`aw_engine::MAX_STDIO_LINE`] or not UTF-8
    /// is skipped with [`StdioError::InputTooLong`] or
    /// [`StdioError::InputNotUtf8`].
    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        Box::pin(async { Err(StdioError::Unavailable) })
    }

    /// Writes `line` and a newline to stdout in stdio mode, and flushes it.
    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        let _ = line;
        Err(StdioError::Unavailable)
    }
}

/// How the line editor starts a line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LineStart {
    /// An empty line.
    #[default]
    Empty,
    /// An empty line, with the suggestion as a placeholder until the user
    /// types: its key puts its text in the line, any other key replaces it.
    Suggested(Suggestion),
    /// The line holds this text, to edit and send with Enter, the cursor at
    /// its end. It may span lines (`\n`): text typed during the turn and not
    /// sent, then the queued lines a stopped or failed turn gave back, oldest
    /// first.
    Text(String),
}

/// The input line a [`Console`] keeps open while a turn runs.
pub trait TurnInput: Send {
    /// Closes the input line, and returns the text in it that was not
    /// sent; empty when there is none.
    fn stop(self: Box<Self>) -> String;
}

/// No input line during a turn.
struct NoTurnInput(String);

impl TurnInput for NoTurnInput {
    fn stop(self: Box<Self>) -> String {
        self.0
    }
}

/// Where a [`Console`]'s turn input sends what the user does.
#[derive(Clone)]
pub struct TurnSink(Weak<Shared>);

impl std::fmt::Debug for TurnSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TurnSink").finish_non_exhaustive()
    }
}

impl TurnSink {
    /// The user sent `line` (Enter): it is queued, for a hook to take or
    /// the next read to return. A line of only whitespace is dropped.
    pub fn submit(&self, line: String) {
        if let Some(shared) = self.0.upgrade() {
            shared.submit(line);
        }
    }

    /// The user pressed Ctrl-C at an empty line: like Ctrl-C during a turn,
    /// it stops the turn, and a second press within [`DOUBLE_PRESS`] ends
    /// aw. The lines still queued go back into the next prompt.
    pub fn interrupt(&self) {
        if let Some(shared) = self.0.upgrade() {
            shared.stop_turn();
            shared.interrupts.press();
        }
    }

    /// The terminal is gone: the turn stops, and the chat's input is over.
    pub fn closed(&self) {
        if let Some(shared) = self.0.upgrade() {
            shared.terminal_closed();
        }
    }
}

/// What a [`Console`] supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleInfo {
    /// Standard output.
    pub output: StreamInfo,
    /// Standard error.
    pub status: StreamInfo,
    /// Whether symbols may use Unicode.
    pub unicode: bool,
    /// Whether stdin is a terminal a person types at.
    pub input_terminal: bool,
}

/// Ctrl-C presses, as the frontend sees them while hooks work.
///
/// During a chat turn the first press stops the turn and a second within
/// [`DOUBLE_PRESS`] ends aw; at any other time, and in a one-shot run, the
/// first press ends aw.
#[derive(Debug, Clone)]
pub struct Interrupts(Arc<watch::Sender<Presses>>);

#[derive(Debug, Clone, Copy, Default)]
struct Presses {
    chatting: bool,
    /// Stdio mode: a press stops the input, and the turn running.
    stdio: bool,
    /// Whether the input of a stdio session was stopped.
    stopped: bool,
    turn: Option<Instant>,
    forced: bool,
    /// How many times the process was told to reload (`SIGHUP`).
    hang_ups: u64,
}

impl Default for Interrupts {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(Presses::default())))
    }
}

impl Interrupts {
    /// The user pressed Ctrl-C.
    pub fn press(&self) {
        self.0.send_modify(|presses| {
            let now = Instant::now();
            match presses.turn {
                Some(first) if presses.chatting && now.duration_since(first) <= DOUBLE_PRESS => presses.forced = true,
                _ if presses.chatting => presses.turn = Some(now),
                // A stdio session ends cleanly: the turn stops and no more
                // input is read. A second press ends aw.
                _ if presses.stdio && !presses.stopped => {
                    presses.stopped = true;
                    presses.turn = Some(now);
                }
                _ => presses.forced = true,
            }
        });
    }

    /// The running turn stops, as at the first press; never forces aw to
    /// end, also soon after one.
    fn stop_turn(&self) {
        self.0.send_modify(|presses| {
            presses.turn.get_or_insert_with(Instant::now);
        });
    }

    /// The process was asked to stop (`SIGTERM` on Unix): in stdio mode the
    /// session ends cleanly, as at the end of input; otherwise aw ends as
    /// on Ctrl-C.
    pub fn terminate(&self) {
        self.0.send_modify(|presses| {
            if presses.stdio && !presses.stopped {
                presses.stopped = true;
                presses.turn = Some(Instant::now());
            } else {
                presses.forced = true;
            }
        });
    }

    /// The process was told to reload its manifest (`SIGHUP` on Unix).
    pub fn hang_up(&self) {
        self.0.send_modify(|presses| presses.hang_ups += 1);
    }

    /// The reload requests from now on.
    pub(crate) fn hang_ups(&self) -> HangUps {
        let presses = self.0.subscribe();
        let seen = presses.borrow().hang_ups;
        HangUps { presses, seen }
    }

    /// Completes when Ctrl-C should end aw.
    pub fn forced(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut presses = self.0.subscribe();
        async move {
            let _ = presses.wait_for(|presses| presses.forced).await;
        }
    }

    fn chatting(&self, chatting: bool) {
        self.0.send_modify(|presses| presses.chatting = chatting);
    }

    fn stdio(&self, stdio: bool) {
        self.0.send_modify(|presses| presses.stdio = stdio);
    }

    /// Completes when a stdio session's input was stopped.
    fn stopped(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut presses = self.0.subscribe();
        async move {
            let _ = presses.wait_for(|presses| presses.stopped).await;
        }
    }

    /// A new turn starts; whether a press stopped the one before.
    fn new_turn(&self) -> Option<Instant> {
        let mut stopped = None;
        self.0.send_modify(|presses| stopped = presses.turn.take());
        stopped
    }

    fn turn_interrupted(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut presses = self.0.subscribe();
        async move {
            let _ = presses.wait_for(|presses| presses.turn.is_some()).await;
        }
    }
}

/// Reload requests (`SIGHUP`), as [`Interrupts::hang_up`] gets them.
pub(crate) struct HangUps {
    presses: watch::Receiver<Presses>,
    seen: u64,
}

impl HangUps {
    /// Waits for the next request; false once none can come.
    pub(crate) async fn next(&mut self) -> bool {
        let seen = self.seen;
        let now = match self.presses.wait_for(|presses| presses.hang_ups != seen).await {
            Ok(presses) => presses.hang_ups,
            Err(_) => return false,
        };
        self.seen = now;
        true
    }
}

/// Where user messages come from.
#[derive(Debug)]
enum Input {
    /// The person at the terminal, line by line.
    Chat { last_interrupt: Option<Instant> },
    /// One prompt, then the end of input.
    OneShot(Option<String>),
    /// All of stdin as one prompt, read when the first message is asked for.
    Piped,
    /// Stdio mode: no terminal input; a hook reads stdin as lines.
    Stdio,
}

/// The lines the user sends while a turn runs, and the input line they
/// type them in: shared by the terminal, the console's [`TurnSink`] and
/// [`ChatTurns`].
pub(crate) struct Shared {
    console: Arc<dyn Console>,
    interrupts: Interrupts,
    /// Whether the user chats: only a chat queues anything.
    chat: bool,
    queue: Mutex<Queue>,
    /// Woken when a line is queued.
    line_queued: Notify,
}

#[derive(Default)]
struct Queue {
    /// Lines nothing took yet, oldest first: the message the chat starts
    /// with, then those sent during a turn.
    lines: VecDeque<String>,
    /// Lines a stopped or failed turn gave back, oldest first: the next
    /// prompt starts with them.
    restored: Vec<String>,
    /// Text typed in the input line and not sent, for the next line.
    typed: String,
    /// Whether Ctrl-C stopped the running turn, or it failed: lines sent
    /// from now until the next prompt go back into it.
    stopped: bool,
    /// The prompt of the last line read, which the turn input shows too.
    prompt: String,
    /// The console's input line while a turn runs.
    turn_input: Option<Box<dyn TurnInput>>,
    /// Whether the console reads a line at the prompt.
    reading: bool,
    /// Whether the session is over: no turn input starts again.
    closed: bool,
    /// Whether the user's terminal is gone: the input is over.
    gone: bool,
    /// The input hook's reads [`ChatTurns::on`] has yet to see, oldest
    /// first: whether each returned a queued line without reading. A line
    /// queued since changes nothing about them.
    reads: VecDeque<bool>,
    /// How many turns started, and how many starts [`ChatTurns::on`] saw:
    /// the session's events arrive after the calls that count here.
    turns_started: u64,
    turns_seen: u64,
    /// The turns Ctrl-C stopped, by their number, whose events may still be
    /// on their way.
    interrupted: BTreeSet<u64>,
}

impl Queue {
    /// What the console shows as queued: the lines going back into the
    /// next prompt, then those still queued.
    fn shown(&self) -> Vec<String> {
        self.restored.iter().chain(&self.lines).cloned().collect()
    }

    /// Whether the next read returns the head of the queue: a line is
    /// queued and no stopped turn gives the queue back.
    fn next_is_queued(&self) -> bool {
        !self.lines.is_empty() && !self.stopped && self.restored.is_empty()
    }

    /// Ctrl-C stopped the last turn that started.
    fn interrupted(&mut self) {
        self.interrupted.insert(self.turns_started);
    }
}

impl Shared {
    fn new(console: Arc<dyn Console>, interrupts: Interrupts, chat: bool) -> Arc<Self> {
        Arc::new(Self {
            console,
            interrupts,
            chat,
            queue: Mutex::new(Queue::default()),
            line_queued: Notify::new(),
        })
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn submit(&self, line: String) {
        if !self.chat || line.trim().is_empty() {
            return;
        }
        let mut queue = self.queue();
        if queue.stopped {
            queue.restored.push(line);
        } else {
            queue.lines.push_back(line);
        }
        // Serialize queue presentation with its mutation. Otherwise a take
        // can draw the empty queue before this older snapshot is shown.
        self.console.queued(queue.shown());
        drop(queue);
        self.line_queued.notify_waiters();
    }

    /// Ctrl-C stopped the running turn.
    fn stop_turn(&self) {
        if self.chat {
            self.queue().interrupted();
            self.give_back();
        }
    }

    /// The user's terminal is gone. In a chat nobody can answer or read any
    /// more, so its input is over: the running turn stops, keeping what it
    /// produced, and the next read ends the session, as Ctrl-D does.
    fn terminal_closed(&self) {
        if !self.chat || std::mem::replace(&mut self.queue().gone, true) {
            return;
        }
        self.stop_turn();
        self.interrupts.stop_turn();
    }

    /// What a question is told when the terminal went before it was
    /// answered. In a chat it takes its default, as at Ctrl-C: a permission
    /// is declined. In a one-shot run nobody can answer it any more, as
    /// without a terminal from the start.
    fn unanswered(&self) -> TerminalError {
        self.terminal_closed();
        if self.chat {
            TerminalError::Interrupted
        } else {
            TerminalError::Unavailable
        }
    }

    /// The running turn stopped (Ctrl-C) or failed: what is queued goes
    /// back into the next prompt, and nothing can take it.
    fn give_back(&self) {
        if !self.chat {
            return;
        }
        let mut queue = self.queue();
        queue.stopped = true;
        let lines: Vec<String> = queue.lines.drain(..).collect();
        // What the console shows stays the same: restored, then queued.
        queue.restored.extend(lines);
    }

    /// The driver started a turn: the console keeps the input line open
    /// until the next read.
    fn start_turn(self: &Arc<Self>) {
        self.queue().turns_started += 1;
        self.open_turn_input(true);
    }

    /// Opens the turn's input line: for a turn that starts (`new_turn`),
    /// or again after a hook's question closed it, which never un-stops a
    /// stopped turn.
    fn open_turn_input(self: &Arc<Self>, new_turn: bool) {
        let (prompt, text) = {
            let mut queue = self.queue();
            if !self.chat || queue.closed || queue.reading || queue.turn_input.is_some() {
                return;
            }
            if new_turn {
                queue.stopped = false;
            } else if queue.stopped {
                return;
            }
            (queue.prompt.clone(), std::mem::take(&mut queue.typed))
        };
        let input = self.console.turn_input(prompt, text, TurnSink(Arc::downgrade(self)));
        let mut queue = self.queue();
        if queue.closed || queue.reading || queue.turn_input.is_some() {
            // A read started meanwhile, or the session ended: the turn is over.
            drop(queue);
            let typed = input.stop();
            append_line(&mut self.queue().typed, typed);
            return;
        }
        queue.turn_input = Some(input);
    }

    /// Closes the input line of the turn, keeping what was typed in it.
    /// Whether one was open.
    fn stop_turn_input(&self) -> bool {
        let input = self.queue().turn_input.take();
        match input {
            Some(input) => {
                let typed = input.stop();
                append_line(&mut self.queue().typed, typed);
                true
            }
            None => false,
        }
    }

    /// Whether the read the engine reported was answered from the queue: a
    /// turn starts straight from it, so aw does not wait for the user. The
    /// engine reports a read once it is settled.
    fn read_from_queue(&self) -> bool {
        self.queue().reads.pop_front().unwrap_or(false)
    }

    /// Whether the read after the turn whose end was reported returns a
    /// queued line at once: as it did, or as it would now.
    fn next_reads_from_queue(&self) -> bool {
        let queue = self.queue();
        queue.reads.front().copied().unwrap_or_else(|| queue.next_is_queued())
    }

    /// The session reported the start of a turn.
    fn turn_seen(&self) {
        let mut queue = self.queue();
        queue.turns_seen = queue.turns_started.min(queue.turns_seen + 1);
        let seen = queue.turns_seen;
        queue.interrupted.retain(|turn| *turn >= seen);
    }

    /// Whether Ctrl-C stopped the last turn whose start was reported.
    fn seen_turn_interrupted(&self) -> bool {
        let queue = self.queue();
        // A press nothing took yet is about the last turn that started.
        // The next read takes it with the queue locked, so it is never
        // missed between the two.
        let pressed = queue.turns_seen == queue.turns_started && self.interrupts.0.borrow().turn.is_some();
        pressed || queue.interrupted.contains(&queue.turns_seen)
    }

    fn take(&self, count: usize) -> Vec<String> {
        if !self.chat {
            return Vec::new();
        }
        if self.interrupts.0.borrow().turn.is_some() {
            self.stop_turn();
        }
        let mut queue = self.queue();
        let count = count.min(queue.lines.len());
        let taken: Vec<String> = queue.lines.drain(..count).collect();
        if !taken.is_empty() {
            self.console.taken(&queue.prompt, taken.clone());
            self.console.queued(queue.shown());
        }
        taken
    }
}

/// Adds `text` to `typed` as a line of its own.
fn append_line(typed: &mut String, text: String) {
    if text.is_empty() {
        return;
    }
    if !typed.is_empty() {
        typed.push('\n');
    }
    typed.push_str(&text);
}

/// Marks the console's read done when it ends, or is dropped.
struct Reading(Arc<Shared>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.queue().reading = false;
    }
}

/// Filters presentation activity for a chat: a queued read is not idle.
/// Turn input starts and failures restore the queue synchronously through
/// Terminal, independently of when these events reach the frontend.
#[derive(Clone)]
pub(crate) struct ChatTurns(Arc<Shared>);

impl ChatTurns {
    /// Ctrl-C at the host's approval prompt stops the turn just like
    /// Ctrl-C at a hook's question.
    pub(crate) fn interrupt(&self) {
        self.0.stop_turn();
        self.0.interrupts.press();
    }

    /// The terminal was gone at the host's approval prompt: as at a hook's
    /// question, the turn stops and the input is over.
    pub(crate) fn terminal_closed(&self) {
        self.0.terminal_closed();
    }

    /// Follows `activity`. False for the end of a turn followed by a
    /// queued line, and for a read answered at once from the queue: aw does
    /// not wait for the user, so the terminal is not told it is idle.
    pub(crate) fn on(&self, activity: Activity) -> bool {
        if !self.0.chat {
            return true;
        }
        match activity {
            Activity::TurnStarted => self.0.turn_seen(),
            // Turn lifecycle callbacks arrive synchronously through
            // Terminal, before reads can race these presentation events.
            Activity::Reading => return !self.0.read_from_queue(),
            // The next turn starts straight from the queue.
            Activity::TurnEnded => return !self.0.next_reads_from_queue(),
            _ => {}
        }
        true
    }

    /// Whether the user stopped the turn [`on`](Self::on) follows with
    /// Ctrl-C: once it is over, it did not finish.
    pub(crate) fn interrupted(&self) -> bool {
        self.0.chat && self.0.seen_turn_interrupted()
    }
}

/// The terminal hooks see: the console, with aw's chat behaviour.
pub struct ChatTerminal {
    console: Arc<dyn Console>,
    interrupts: Interrupts,
    input: Arc<Mutex<Input>>,
    chat: bool,
    /// The message suggested for the next line read: the last one given
    /// before it, by aw itself or a hook granted `suggest`.
    suggestion: Arc<Mutex<Option<String>>>,
    /// The lines sent during a turn.
    shared: Arc<Shared>,
    live: Mutex<LiveRegion>,
}

#[derive(Default)]
struct LiveRegion {
    owners: BTreeMap<String, usize>,
    /// Synchronous turn starts whose activity event has yet to be delivered.
    starts_pending: usize,
}

impl LiveRegion {
    fn clear(&mut self, console: &dyn Console) {
        if !self.owners.is_empty() {
            self.owners.clear();
            console.clear_live_lines();
        }
    }
}

impl ChatTerminal {
    /// A terminal reading `prompt` if given, else all of stdin when it is
    /// piped, else the person at the terminal.
    pub fn new(console: Arc<dyn Console>, interrupts: Interrupts, prompt: Option<String>) -> Self {
        let input = match prompt {
            Some(prompt) => Input::OneShot(Some(prompt)),
            None if console.info().input_terminal => Input::Chat { last_interrupt: None },
            None => Input::Piped,
        };
        let chat = matches!(input, Input::Chat { .. });
        interrupts.chatting(chat);
        Self {
            shared: Shared::new(Arc::clone(&console), interrupts.clone(), chat),
            console,
            interrupts,
            input: Arc::new(Mutex::new(input)),
            chat,
            suggestion: Arc::new(Mutex::new(None)),
            live: Mutex::default(),
        }
    }

    /// The terminal of stdio mode (`aw -s`): it reads no lines or keys,
    /// writes to stderr only, and serves stdin and stdout as lines to the
    /// hook granted `stdio`.
    pub fn stdio(console: Arc<dyn Console>, interrupts: Interrupts) -> Self {
        interrupts.chatting(false);
        interrupts.stdio(true);
        Self {
            shared: Shared::new(Arc::clone(&console), interrupts.clone(), false),
            console,
            interrupts,
            input: Arc::new(Mutex::new(Input::Stdio)),
            chat: false,
            suggestion: Arc::new(Mutex::new(None)),
            live: Mutex::default(),
        }
    }

    /// Starts the chat with `message`: it waits in the queue as a line the
    /// user already sent, so the input hook's first
    /// [`read_line`](Terminal::read_line) returns it at once, and no
    /// question takes it. Nothing without a chat.
    pub(crate) fn start_with(&self, message: String) {
        if self.chat {
            self.shared.queue().lines.push_back(message);
        }
    }

    /// What the session's activity means for the chat, to report it to.
    pub(crate) fn turns(&self) -> ChatTurns {
        ChatTurns(Arc::clone(&self.shared))
    }

    /// Reads one line for a hook that is not the input hook: the answer to
    /// a question it asks (a prompt hook's free-text question). It is
    /// always typed for this read. The lines the user sent during the turn,
    /// the text they were typing, a suggestion and a one-shot prompt are
    /// the user's next messages: they stay for the input hook's
    /// [`read_line`](Terminal::read_line) and never answer a question.
    /// Without a person at the terminal nobody can answer
    /// ([`TerminalError::Unavailable`]).
    pub fn read_answer(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        if self.is_stdio() {
            return Box::pin(async { Ok(None) });
        }
        if !self.console.info().input_terminal {
            return Box::pin(async { Err(TerminalError::Unavailable) });
        }
        // The turn's input line gives way to the question, keeping what
        // was typed in it for the next message.
        let had_turn_input = self.shared.stop_turn_input();
        self.shared.queue().reading = true;
        let reading = Reading(Arc::clone(&self.shared));
        let console = Arc::clone(&self.console);
        let interrupts = self.interrupts.clone();
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            let answer = console.read_line(prompt, LineStart::Empty).await;
            drop(reading);
            match answer {
                Err(TerminalError::Interrupted) => {
                    // As at a key question: Ctrl-C stops the turn.
                    shared.stop_turn();
                    interrupts.press();
                }
                Err(TerminalError::Closed) => return Err(shared.unanswered()),
                _ if had_turn_input => shared.open_turn_input(false),
                _ => {}
            }
            answer
        })
    }

    fn is_stdio(&self) -> bool {
        matches!(*self.input.lock().unwrap_or_else(PoisonError::into_inner), Input::Stdio)
    }

    fn live(&self) -> MutexGuard<'_, LiveRegion> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for ChatTerminal {
    fn drop(&mut self) {
        self.live().clear(&*self.console);
        self.shared.queue().closed = true;
        self.shared.stop_turn_input();
        self.interrupts.chatting(false);
        self.interrupts.stdio(false);
    }
}

fn info_line(text: String) -> Status {
    Status {
        kind: StatusKind::Info,
        subject: None,
        text,
        detail: None,
    }
}

impl Terminal for ChatTerminal {
    fn info(&self) -> TerminalInfo {
        let info = self.console.info();
        if self.is_stdio() {
            // Writes go to stderr, plain: stdout is the protocol's.
            return TerminalInfo {
                output: info.status,
                status: info.status,
                unicode: info.unicode,
                interactive: false,
                chat: false,
                live: true,
                stdio: true,
            };
        }
        TerminalInfo {
            output: info.output,
            status: info.status,
            unicode: info.unicode,
            interactive: info.input_terminal,
            chat: self.chat,
            live: self.chat,
            stdio: false,
        }
    }

    fn read_answer(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        // The inherent method: a typed line, never a queued message.
        ChatTerminal::read_answer(self, prompt)
    }

    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        let stopped = {
            let mut queue = self.shared.queue();
            let stopped = self.interrupts.new_turn();
            if stopped.is_some() {
                queue.interrupted();
            }
            stopped
        };
        // A suggestion is for this line only, taken or not.
        let suggestion = self
            .suggestion
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .map(Suggestion::new);
        {
            let mut input = self.input.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *input {
                Input::OneShot(prompt) => {
                    let prompt = prompt.take();
                    return Box::pin(async move { Ok(prompt) });
                }
                Input::Stdio => return Box::pin(async { Ok(None) }),
                Input::Piped => {
                    *input = Input::OneShot(None);
                    let console = Arc::clone(&self.console);
                    return Box::pin(async move {
                        let text = console
                            .read_input()
                            .await
                            .map_err(|error| TerminalError::Io(format!("could not read stdin: {error}")))?;
                        Ok(Some(text).filter(|text| !text.trim().is_empty()))
                    });
                }
                Input::Chat { last_interrupt } => {
                    if let Some(pressed) = stopped {
                        *last_interrupt = Some(pressed);
                    }
                }
            }
        }

        // The turn is over: its input line closes, keeping what was typed.
        self.shared.stop_turn_input();
        if self.shared.queue().gone {
            // What is queued is lost with the terminal, as at Ctrl-D.
            return Box::pin(async { Ok(None) });
        }
        let mut start = {
            let mut queue = self.shared.queue();
            queue.prompt.clone_from(&prompt);
            if stopped.is_some() || queue.stopped {
                // Ctrl-C stopped the turn, or it failed: what is queued goes
                // back into the line, and nothing goes out until Enter.
                queue.stopped = false;
                let lines: Vec<String> = queue.lines.drain(..).collect();
                queue.restored.extend(lines);
            }
            if !queue.restored.is_empty() {
                let mut text = std::mem::take(&mut queue.typed);
                for line in std::mem::take(&mut queue.restored) {
                    append_line(&mut text, line);
                }
                self.console.queued(Vec::new());
                LineStart::Text(text)
            } else if let Some(line) = queue.lines.pop_front() {
                // Sent during the turn, or the message the chat starts
                // with: returned without reading, and the suggestion, made
                // for a read, is dropped.
                queue.reads.push_back(true);
                let shown = queue.shown();
                self.console.taken(&prompt, vec![line.clone()]);
                self.console.queued(shown);
                return Box::pin(async move { Ok(Some(line)) });
            } else if !queue.typed.is_empty() {
                LineStart::Text(std::mem::take(&mut queue.typed))
            } else {
                suggestion.map_or(LineStart::Empty, LineStart::Suggested)
            }
        };
        {
            let mut queue = self.shared.queue();
            queue.reads.push_back(false);
            queue.reading = true;
        }
        let reading = Reading(Arc::clone(&self.shared));
        let console = Arc::clone(&self.console);
        let input = Arc::clone(&self.input);
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            let _reading = reading;
            loop {
                let text = match console.read_line(prompt.clone(), std::mem::take(&mut start)).await {
                    Ok(Some(text)) => text,
                    Ok(None) => return Ok(None),
                    Err(TerminalError::Closed) => {
                        shared.queue().gone = true;
                        return Ok(None);
                    }
                    Err(TerminalError::Interrupted) => {
                        let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Input::Chat { last_interrupt } = &mut *input {
                            let now = Instant::now();
                            if last_interrupt.is_some_and(|last| now.duration_since(last) <= DOUBLE_PRESS) {
                                return Ok(None);
                            }
                            *last_interrupt = Some(now);
                        }
                        console.status(info_line("Press Ctrl-C again to exit".to_string()));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                return Ok(Some(text));
            }
        })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        if !self.console.info().input_terminal || self.is_stdio() {
            return Box::pin(async { Err(TerminalError::Unavailable) });
        }
        let console = Arc::clone(&self.console);
        let interrupts = self.interrupts.clone();
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            let key = console.read_key().await;
            match key {
                Err(TerminalError::Interrupted) => {
                    shared.stop_turn();
                    interrupts.press();
                }
                Err(TerminalError::Closed) => return Err(shared.unanswered()),
                _ => {}
            }
            key
        })
    }

    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
        if self.is_stdio() {
            return self.console.write(TerminalStream::Status, text);
        }
        match self.console.write(stream, text) {
            // Nobody sees it, and the hook has nothing to do about it.
            Err(TerminalError::Closed) if self.chat => {
                self.shared.terminal_closed();
                Ok(())
            }
            written => written,
        }
    }

    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        if !self.is_stdio() {
            return Box::pin(async { Err(StdioError::Unavailable) });
        }
        let read = self.console.read_data_line();
        let stopped = self.interrupts.stopped();
        Box::pin(async move {
            // Ctrl-C or SIGTERM ends the input, also while a read waits.
            match futures::future::select(Box::pin(stopped), read).await {
                futures::future::Either::Left(((), _)) => Ok(None),
                futures::future::Either::Right((line, _)) => line,
            }
        })
    }

    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        if !self.is_stdio() {
            return Err(StdioError::Unavailable);
        }
        self.console.write_data_line(line)
    }

    fn interrupted(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.interrupts.turn_interrupted())
    }

    fn turn_interrupted(&self) -> bool {
        self.interrupts.0.borrow().turn.is_some()
    }

    fn suggest(&self, text: String) {
        if self.chat {
            *self.suggestion.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
        }
    }

    fn commands(&self, commands: Vec<aw_engine::CommandInfo>) {
        self.console.commands(commands.into());
    }

    fn status(&self, lines: Vec<StatusLine>) {
        self.console.status_lines(lines);
    }

    fn live_order(&self, hooks: Vec<String>) {
        if self.chat {
            let mut live = self.live();
            live.owners.retain(|hook, _| hooks.contains(hook));
            self.console.live_order(hooks);
        }
    }

    fn live_lines(&self, hook: &str, instance: usize, lines: Vec<String>) {
        if !self.chat {
            return;
        }
        let mut live = self.live();
        if lines.is_empty() {
            if live.owners.get(hook) != Some(&instance) {
                return;
            }
            live.owners.remove(hook);
        } else {
            live.owners.insert(hook.to_string(), instance);
        }
        self.console.live_lines(hook, lines);
    }

    fn queued(&self) -> Vec<String> {
        if self.interrupts.0.borrow().turn.is_some() {
            self.shared.stop_turn();
        }
        self.shared.queue().lines.iter().cloned().collect()
    }

    fn turn_failed(&self) {
        self.turn_ended();
        self.shared.give_back();
    }

    fn turn_started(&self) {
        if self.chat {
            let mut live = self.live();
            live.clear(&*self.console);
            live.starts_pending = live.starts_pending.saturating_add(1);
        }
        self.shared.start_turn();
    }

    fn turn_ended(&self) {
        self.live().clear(&*self.console);
    }

    fn turn_activity(&self, activity: Activity) {
        let mut live = self.live();
        match activity {
            Activity::TurnStarted => live.starts_pending = live.starts_pending.saturating_sub(1),
            // A queued turn can already have started and shown new lines
            // while the session is still delivering the old turn's events.
            Activity::TurnEnded if live.starts_pending == 0 => live.clear(&*self.console),
            _ => {}
        }
    }

    fn take_queued(&self, count: usize) -> Vec<String> {
        self.shared.take(count)
    }

    fn line_queued(&self) -> BoxFuture<'static, ()> {
        if !self.chat {
            return Box::pin(std::future::pending());
        }
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            loop {
                let notified = shared.line_queued.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                if !shared.queue().lines.is_empty() {
                    return;
                }
                notified.await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use futures::executor::block_on;

    use super::*;
    use crate::terminal_state::{StateMachine, TerminalState};

    /// A console that replays scripted lines and records what is shown.
    #[derive(Default)]
    struct Script {
        lines: Mutex<VecDeque<Result<Option<String>, TerminalError>>>,
        stdin: Option<String>,
        /// Whether the terminal was closed.
        gone: std::sync::atomic::AtomicBool,
        shown: Mutex<Vec<String>>,
        status: Mutex<Vec<String>>,
        live: Mutex<BTreeMap<String, Vec<String>>>,
        /// The suggestion each line was read with.
        suggested: Mutex<Vec<Option<String>>>,
        /// How each line was started.
        starts: Mutex<Vec<LineStart>>,
        /// The prompt and text of each turn input begun.
        turn_inputs: Mutex<Vec<(String, String)>>,
        /// The sink of the last turn input begun.
        sink: Mutex<Option<TurnSink>>,
        /// What the user has typed, unsent, in the turn input.
        typed: Arc<Mutex<String>>,
        /// How many turn inputs were stopped.
        stops: Arc<Mutex<usize>>,
        /// What was shown as queued, each time it changed.
        queued: Mutex<Vec<Vec<String>>>,
        /// The lines shown as taken from the queue.
        taken: Mutex<Vec<String>>,
        /// The prompt they were shown at, each time some were taken.
        taken_at: Mutex<Vec<String>>,
    }

    /// A scripted turn input.
    struct ScriptedTurn {
        typed: Arc<Mutex<String>>,
        stops: Arc<Mutex<usize>>,
    }

    impl TurnInput for ScriptedTurn {
        fn stop(self: Box<Self>) -> String {
            *self.stops.lock().unwrap() += 1;
            std::mem::take(&mut *self.typed.lock().unwrap())
        }
    }

    impl Console for Script {
        fn info(&self) -> ConsoleInfo {
            let plain = StreamInfo {
                terminal: false,
                color: false,
                columns: None,
            };
            ConsoleInfo {
                output: plain,
                status: plain,
                unicode: false,
                input_terminal: self.stdin.is_none(),
            }
        }

        fn read_line(
            &self,
            _prompt: String,
            start: LineStart,
        ) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            let suggestion = match &start {
                LineStart::Suggested(suggestion) => Some(suggestion.text.clone()),
                _ => None,
            };
            self.suggested.lock().unwrap().push(suggestion);
            self.starts.lock().unwrap().push(start);
            let next = if self.is_gone() {
                Err(TerminalError::Closed)
            } else {
                self.lines.lock().unwrap().pop_front().unwrap_or(Ok(None))
            };
            Box::pin(async move { next })
        }

        fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
            let gone = self.is_gone();
            Box::pin(async move {
                Err(if gone {
                    TerminalError::Closed
                } else {
                    TerminalError::Interrupted
                })
            })
        }

        fn read_input(&self) -> BoxFuture<'static, io::Result<String>> {
            let stdin = self.stdin.clone().unwrap_or_default();
            Box::pin(async move { Ok(stdin) })
        }

        fn write(&self, _stream: TerminalStream, _text: &str) -> Result<(), TerminalError> {
            if self.is_gone() {
                return Err(TerminalError::Closed);
            }
            Ok(())
        }

        fn status(&self, status: Status) {
            let line = [status.subject, Some(status.text)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            self.shown.lock().unwrap().push(line.join(" "));
        }

        fn status_lines(&self, lines: Vec<StatusLine>) {
            *self.status.lock().unwrap() = lines.iter().map(StatusLine::text).collect();
        }

        fn live_lines(&self, hook: &str, lines: Vec<String>) {
            let mut live = self.live.lock().unwrap();
            if lines.is_empty() {
                live.remove(hook);
            } else {
                live.insert(hook.into(), lines);
            }
        }

        fn clear_live_lines(&self) {
            self.live.lock().unwrap().clear();
        }

        fn turn_input(&self, prompt: String, text: String, sink: TurnSink) -> Box<dyn TurnInput> {
            self.turn_inputs.lock().unwrap().push((prompt, text.clone()));
            *self.typed.lock().unwrap() = text;
            *self.sink.lock().unwrap() = Some(sink);
            Box::new(ScriptedTurn {
                typed: Arc::clone(&self.typed),
                stops: Arc::clone(&self.stops),
            })
        }

        fn queued(&self, lines: Vec<String>) {
            self.queued.lock().unwrap().push(lines);
        }

        fn taken(&self, prompt: &str, lines: Vec<String>) {
            self.taken_at.lock().unwrap().push(prompt.to_string());
            self.taken.lock().unwrap().extend(lines);
        }
    }

    impl Script {
        fn close(&self) {
            self.gone.store(true, std::sync::atomic::Ordering::Relaxed);
        }

        fn is_gone(&self) -> bool {
            self.gone.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    fn chat(lines: Vec<Result<Option<String>, TerminalError>>) -> (Arc<Script>, ChatTerminal) {
        let script = Arc::new(Script {
            lines: Mutex::new(lines.into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None);
        (script, terminal)
    }

    fn line(text: &str) -> Result<Option<String>, TerminalError> {
        Ok(Some(text.to_string()))
    }

    #[test]
    fn lines_are_returned_as_typed() {
        let (script, terminal) = chat(vec![line("/help"), line("  /quit "), line("hello"), Ok(None)]);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("/help".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("  /quit ".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("hello".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert!(script.shown.lock().unwrap().is_empty());
        assert!(terminal.info().chat);
    }

    #[test]
    fn a_suggestion_is_shown_on_the_next_line_only_and_the_last_one_wins() {
        let (script, terminal) = chat(vec![line("a"), line("b"), line("c")]);
        terminal.suggest("first".into());
        terminal.suggest("second".into());
        block_on(terminal.read_line("> ".into())).unwrap();
        block_on(terminal.read_line("> ".into())).unwrap();
        terminal.suggest("third".into());
        block_on(terminal.read_line("> ".into())).unwrap();
        assert_eq!(
            script.suggested.lock().unwrap().as_slice(),
            [Some("second".to_string()), None, Some("third".to_string())]
        );
    }

    #[test]
    fn nothing_is_suggested_without_a_chat() {
        let script = Arc::new(Script::default());
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), Some("hi".into()));
        terminal.suggest("ignored".into());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("hi".into())));
        assert!(script.suggested.lock().unwrap().is_empty());
        assert!(terminal.suggestion.lock().unwrap().is_none());
    }

    #[test]
    fn status_lines_reach_the_console() {
        let (script, terminal) = chat(vec![]);
        let line = |text: &str| StatusLine {
            spans: vec![aw_engine::StatusSpan {
                text: text.into(),
                color: aw_engine::StatusColor::Muted,
                bold: false,
            }],
        };
        terminal.status(vec![line("41k in"), line("2 threads")]);
        assert_eq!(script.status.lock().unwrap().as_slice(), ["41k in", "2 threads"]);
        terminal.status(Vec::new());
        assert!(script.status.lock().unwrap().is_empty());
    }

    #[test]
    fn live_lines_reach_the_console_and_replace_only_their_own_slot() {
        let (script, terminal) = chat(vec![]);
        terminal.live_lines("outer", 1, vec!["first".into()]);
        terminal.live_lines("inner", 2, vec!["second".into()]);
        terminal.live_lines("outer", 3, vec!["replacement".into()]);
        terminal.live_lines("outer", 1, vec![]);
        assert_eq!(script.live.lock().unwrap()["outer"], ["replacement"]);
        assert_eq!(script.live.lock().unwrap()["inner"], ["second"]);
        terminal.live_lines("inner", 2, vec![]);
        assert_eq!(script.live.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_end_of_a_turn_clears_live_lines_without_clearing_a_newer_turn() {
        let (script, terminal) = chat(vec![]);
        terminal.turn_started();
        terminal.turn_activity(Activity::TurnStarted);
        terminal.live_lines("output", 1, vec!["first".into()]);
        // The new turn starts before the first turn's end event arrives.
        terminal.turn_started();
        assert!(script.live.lock().unwrap().is_empty());
        terminal.live_lines("output", 1, vec!["second".into()]);
        terminal.turn_activity(Activity::TurnEnded);
        assert_eq!(script.live.lock().unwrap()["output"], ["second"]);
        terminal.turn_activity(Activity::TurnStarted);
        terminal.turn_activity(Activity::TurnEnded);
        assert!(script.live.lock().unwrap().is_empty());
    }

    #[test]
    fn paths_are_not_commands() {
        let (_, terminal) = chat(vec![line("/etc/hosts: what is it?")]);
        assert_eq!(
            block_on(terminal.read_line("> ".into())),
            Ok(Some("/etc/hosts: what is it?".into()))
        );
    }

    #[test]
    fn a_second_ctrl_c_at_the_prompt_exits() {
        let (script, terminal) = chat(vec![Err(TerminalError::Interrupted), Err(TerminalError::Interrupted)]);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert_eq!(script.shown.lock().unwrap().as_slice(), ["Press Ctrl-C again to exit"]);
    }

    #[test]
    fn one_shot_prompts_are_read_once() {
        let script = Arc::new(Script::default());
        let terminal = ChatTerminal::new(script, Interrupts::default(), Some("hi".into()));
        assert_eq!(block_on(terminal.read_line(String::new())), Ok(Some("hi".into())));
        assert_eq!(block_on(terminal.read_line(String::new())), Ok(None));
        assert!(!terminal.info().chat);
    }

    #[test]
    fn piped_stdin_is_the_prompt() {
        let script = Arc::new(Script {
            stdin: Some("from a pipe\n".into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None);
        assert_eq!(
            block_on(terminal.read_line(String::new())),
            Ok(Some("from a pipe\n".into()))
        );
        assert!(!terminal.info().interactive);
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Unavailable));

        assert_eq!(block_on(terminal.read_line(String::new())), Ok(None));

        let empty = Arc::new(Script {
            stdin: Some(" \n".into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(empty, Interrupts::default(), None);
        assert_eq!(
            block_on(terminal.read_line(String::new())),
            Ok(None),
            "empty input ends the session"
        );
    }

    #[test]
    fn ctrl_c_stops_a_turn_then_exits() {
        let interrupts = Interrupts::default();
        interrupts.press();
        block_on(interrupts.forced());

        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::new(Arc::new(Script::default()), interrupts.clone(), None);
        interrupts.press();
        block_on(terminal.interrupted());
        let forced = interrupts.0.subscribe();
        assert!(!forced.borrow().forced);
        interrupts.press();
        block_on(interrupts.forced());

        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::new(Arc::new(Script::default()), interrupts.clone(), None);
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Interrupted));
        block_on(terminal.interrupted());
        drop(block_on(terminal.read_line(String::new())));
        assert!(interrupts.0.borrow().turn.is_none(), "a new turn starts clean");
    }

    #[test]
    fn stdio_mode_is_live_without_a_chat_and_stops_cleanly() {
        use futures::FutureExt;
        let script = Arc::new(Script::default());
        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::stdio(script.clone(), interrupts.clone());
        terminal.live_lines("output", 1, vec!["tool output".into()]);
        assert!(script.live.lock().unwrap().is_empty());
        let info = terminal.info();
        assert!(info.live && info.stdio && !info.chat && !info.interactive);
        assert_eq!(info.output, script.info().status);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Unavailable));
        // The console reads stdin until the session is stopped.
        assert_eq!(block_on(terminal.read_data_line()), Err(StdioError::Unavailable));
        interrupts.terminate();
        assert_eq!(block_on(terminal.read_data_line()), Ok(None));
        assert!(interrupts.forced().now_or_never().is_none());
        // A second stop ends aw.
        interrupts.press();
        assert!(interrupts.forced().now_or_never().is_some());
    }

    /// A chat whose first line, `first`, was read and whose turn started.
    fn in_turn(lines: Vec<Result<Option<String>, TerminalError>>) -> (Arc<Script>, ChatTerminal, Interrupts) {
        let interrupts = Interrupts::default();
        let script = Arc::new(Script {
            lines: Mutex::new(lines.into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), interrupts.clone(), None);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("first".into())));
        assert!(terminal.turns().on(Activity::Reading));
        terminal.turn_started();
        assert!(terminal.turns().on(Activity::TurnStarted));
        (script, terminal, interrupts)
    }

    fn sink(script: &Script) -> TurnSink {
        script.sink.lock().unwrap().clone().expect("the turn input began")
    }

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn a_line_sent_during_a_turn_is_the_next_line_read_without_reading() {
        let (script, terminal, _) = in_turn(vec![line("first")]);
        assert_eq!(
            script.turn_inputs.lock().unwrap().as_slice(),
            [("> ".into(), String::new())]
        );
        sink(&script).submit("second".into());
        assert_eq!(terminal.queued(), lines(&["second"]));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("second".into())));
        assert_eq!(
            script.starts.lock().unwrap().len(),
            1,
            "the console read only the first line"
        );
        assert_eq!(*script.stops.lock().unwrap(), 1, "the turn input stops at the read");
        assert_eq!(script.taken.lock().unwrap().as_slice(), ["second"]);
        assert_eq!(script.queued.lock().unwrap().as_slice(), [lines(&["second"]), vec![]]);
    }

    #[test]
    fn a_queued_line_never_answers_another_hooks_question() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("the answer")]);
        sink(&script).submit("my next message".into());
        *script.typed.lock().unwrap() = "half typed".into();
        terminal.suggest("try this".into());
        // A prompt hook asks during the turn: the answer is typed for it.
        assert_eq!(
            block_on(terminal.read_answer("Which file? ".into())),
            Ok(Some("the answer".into()))
        );
        assert_eq!(
            script.starts.lock().unwrap().last(),
            Some(&LineStart::Empty),
            "neither typed text nor a suggestion starts the answer"
        );
        assert!(script.taken.lock().unwrap().is_empty(), "nothing left the queue");
        assert_eq!(terminal.queued(), lines(&["my next message"]));
        assert_eq!(
            script.turn_inputs.lock().unwrap().last(),
            Some(&("> ".to_string(), "half typed".to_string())),
            "the turn's input line opens again with what was typed"
        );
        // The input hook's read then gets the queued line, without reading.
        assert_eq!(
            block_on(terminal.read_line("> ".into())),
            Ok(Some("my next message".into()))
        );
        assert_eq!(script.starts.lock().unwrap().len(), 2);
    }

    #[test]
    fn ctrl_c_at_another_hooks_question_stops_the_turn() {
        use futures::FutureExt;
        let (script, terminal, _) = in_turn(vec![line("first"), Err(TerminalError::Interrupted), line("sent")]);
        sink(&script).submit("queued".into());
        assert_eq!(
            block_on(terminal.read_answer("? ".into())),
            Err(TerminalError::Interrupted)
        );
        assert!(terminal.interrupted().now_or_never().is_some());
        assert!(terminal.queued().is_empty(), "nothing can take the queue now");
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("sent".into())));
        assert_eq!(
            script.starts.lock().unwrap().last(),
            Some(&LineStart::Text("queued".into())),
            "the queued line goes back into the prompt"
        );
    }

    #[test]
    fn the_engine_reaches_the_question_read_through_the_terminal_trait() {
        // What the engine calls for a hook that is not the input hook.
        let terminal: Arc<dyn Terminal> = {
            let script = Arc::new(Script {
                lines: Mutex::new(vec![line("typed")].into()),
                ..Script::default()
            });
            Arc::new(ChatTerminal::new(
                script,
                Interrupts::default(),
                Some("the prompt".into()),
            ))
        };
        assert_eq!(block_on(terminal.read_answer("? ".into())), Ok(Some("typed".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("the prompt".into())));
    }

    #[test]
    fn a_one_shot_prompt_never_answers_another_hooks_question() {
        let script = Arc::new(Script {
            lines: Mutex::new(vec![line("typed")].into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script, Interrupts::default(), Some("the prompt".into()));
        assert_eq!(block_on(terminal.read_answer("? ".into())), Ok(Some("typed".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("the prompt".into())));

        let piped = Arc::new(Script {
            stdin: Some("piped prompt".into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(piped, Interrupts::default(), None);
        assert_eq!(
            block_on(terminal.read_answer("? ".into())),
            Err(TerminalError::Unavailable),
            "piped stdin is the prompt, and nobody can answer"
        );
        assert_eq!(
            block_on(terminal.read_line("> ".into())),
            Ok(Some("piped prompt".into()))
        );
    }

    #[test]
    fn queued_lines_come_back_in_order() {
        let (script, terminal, _) = in_turn(vec![line("first")]);
        let sink = sink(&script);
        for text in ["a", "  ", "b", "c"] {
            sink.submit(text.into());
        }
        assert_eq!(terminal.queued(), lines(&["a", "b", "c"]), "a blank line is not queued");
        for text in ["a", "b", "c"] {
            assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some(text.into())));
        }
        assert_eq!(script.taken.lock().unwrap().as_slice(), ["a", "b", "c"]);
        assert_eq!(
            block_on(terminal.read_line("> ".into())),
            Ok(None),
            "then the console reads"
        );
    }

    #[test]
    fn a_read_answered_from_the_queue_does_not_make_the_chat_idle() {
        let (script, terminal, _) = in_turn(vec![line("first")]);
        let turns = terminal.turns();
        assert!(turns.on(Activity::TurnEnded), "with nothing queued, the chat goes idle");
        sink(&script).submit("a".into());
        sink(&script).submit("b".into());
        assert!(!turns.on(Activity::TurnEnded), "the next turn starts from the queue");
        block_on(terminal.read_line("> ".into())).unwrap();
        assert!(!turns.on(Activity::Reading));
        block_on(terminal.read_line("> ".into())).unwrap();
        assert!(!turns.on(Activity::TurnEnded), "the queued read can precede its events");
        assert!(!turns.on(Activity::Reading));
        block_on(terminal.read_line("> ".into())).unwrap();
        assert!(
            turns.on(Activity::Reading),
            "with nothing queued, aw waits for the user"
        );
    }

    #[test]
    fn a_line_queued_after_a_read_began_does_not_change_what_the_read_did() {
        let (script, terminal) = chat(vec![line("first"), line("typed")]);
        let turns = terminal.turns();
        block_on(terminal.read_line("> ".into())).unwrap();
        terminal.turn_started();
        // The first read waited for the user; its event arrives only once a
        // line is queued in the turn it started.
        sink(&script).submit("a".into());
        assert!(turns.on(Activity::Reading), "aw was idle");
        assert!(turns.on(Activity::TurnStarted));
        // So did the read after the turn, with its queued line taken by the
        // driver and another one sent before the events arrive.
        assert_eq!(terminal.take_queued(1), ["a"]);
        block_on(terminal.read_line("> ".into())).unwrap();
        terminal.turn_started();
        sink(&script).submit("b".into());
        assert!(turns.on(Activity::TurnEnded), "the turn is done");
        assert!(turns.on(Activity::Reading));
        assert!(turns.on(Activity::TurnStarted));
        // The turn that starts from the queue stays working.
        block_on(terminal.read_line("> ".into())).unwrap();
        assert!(!turns.on(Activity::TurnEnded));
        assert!(!turns.on(Activity::Reading));
    }

    #[test]
    fn a_chat_that_starts_with_a_message_sends_it_once_then_reads() {
        let (script, terminal) = chat(vec![line("more")]);
        terminal.suggest(ONBOARDING_SUGGESTION.into());
        terminal.start_with("- fix the tests".into());
        assert_eq!(
            block_on(terminal.read_line("> ".into())),
            Ok(Some("- fix the tests".into()))
        );
        assert!(script.starts.lock().unwrap().is_empty(), "the console read nothing");
        assert_eq!(script.taken.lock().unwrap().as_slice(), ["- fix the tests"]);
        assert_eq!(
            script.taken_at.lock().unwrap().as_slice(),
            ["> "],
            "shown at the prompt, though no line was read there yet"
        );
        assert!(terminal.queued().is_empty());

        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("more".into())));
        assert_eq!(
            script.starts.lock().unwrap().as_slice(),
            [LineStart::Empty],
            "the suggestion went with the message"
        );
        assert_eq!(script.taken.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_message_a_chat_starts_with_never_answers_a_question() {
        let (script, terminal) = chat(vec![line("the answer")]);
        terminal.start_with("fix it".into());
        assert_eq!(
            block_on(ChatTerminal::read_answer(&terminal, "? ".into())),
            Ok(Some("the answer".into()))
        );
        assert!(script.taken.lock().unwrap().is_empty());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("fix it".into())));
    }

    #[test]
    fn a_chat_that_starts_with_a_message_is_working_before_it_is_ever_idle() {
        use crate::terminal_state::{StateMachine, TerminalState};
        let (_, terminal) = chat(vec![]);
        terminal.start_with("fix it".into());
        let turns = terminal.turns();
        let mut machine = StateMachine::default();
        let mut states = Vec::new();
        let mut report = |activity| {
            if turns.on(activity) {
                states.extend(machine.on(activity));
            }
        };
        block_on(terminal.read_line("> ".into())).unwrap();
        report(Activity::Reading);
        terminal.turn_started();
        report(Activity::TurnStarted);
        report(Activity::TurnEnded);
        block_on(terminal.read_line("> ".into())).unwrap();
        report(Activity::Reading);
        assert_eq!(states, [TerminalState::Working, TerminalState::Finished]);
    }

    #[test]
    fn ctrl_c_before_the_first_read_gives_the_message_back_to_edit() {
        let interrupts = Interrupts::default();
        let script = Arc::new(Script::default());
        let terminal = ChatTerminal::new(script.clone(), interrupts.clone(), None);
        terminal.start_with("fix it".into());
        interrupts.press();
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert_eq!(
            script.starts.lock().unwrap().as_slice(),
            [LineStart::Text("fix it".into())]
        );
        assert!(script.taken.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stopped_turn_is_told_from_a_finished_one_however_it_was_stopped() {
        let stops: [fn(&Script, &ChatTerminal, &Interrupts); 4] = [
            // Ctrl-C in the turn's input line, as a signal, at a hook's
            // question, and as a signal the next read takes first.
            |script, _, _| sink(script).interrupt(),
            |_, _, interrupts| interrupts.press(),
            |_, terminal, _| assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Interrupted)),
            |_, terminal, interrupts| {
                interrupts.press();
                block_on(terminal.read_line("> ".into())).unwrap();
            },
        ];
        for (n, stop) in stops.into_iter().enumerate() {
            let (script, terminal, interrupts) = in_turn(vec![line("first"), line("next"), line("last")]);
            let turns = terminal.turns();
            assert!(!turns.interrupted(), "{n}");
            stop(&script, &terminal, &interrupts);
            assert!(turns.on(Activity::TurnEnded), "{n}");
            assert!(turns.interrupted(), "{n}");
            // Also when its end is reported after the next turn started.
            block_on(terminal.read_line("> ".into())).unwrap();
            terminal.turn_started();
            assert!(turns.interrupted(), "{n}");
            assert!(turns.on(Activity::TurnStarted));
            assert!(!turns.interrupted(), "{n}: the next turn runs");
        }
    }

    #[test]
    fn a_closed_terminal_stops_the_turn_and_ends_the_input_wherever_it_is_noticed() {
        use futures::FutureExt;
        let notices: [fn(&Script, &ChatTerminal); 5] = [
            |_, terminal| assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Interrupted)),
            |_, terminal| {
                assert_eq!(
                    block_on(ChatTerminal::read_answer(terminal, "? ".into())),
                    Err(TerminalError::Interrupted)
                );
            },
            |script, _| sink(script).closed(),
            |_, terminal| assert_eq!(terminal.write(TerminalStream::Output, "text"), Ok(())),
            |_, terminal| terminal.turns().terminal_closed(),
        ];
        for (n, notice) in notices.into_iter().enumerate() {
            let (script, terminal, interrupts) = in_turn(vec![line("first"), line("never read")]);
            sink(&script).submit("queued".into());
            assert!(terminal.interrupted().now_or_never().is_none(), "{n}");
            script.close();
            notice(&script, &terminal);
            assert!(terminal.turn_interrupted(), "{n}: the turn stops");
            assert!(terminal.interrupted().now_or_never().is_some(), "{n}");
            assert!(terminal.take_queued(1).is_empty(), "{n}: nothing more goes out");
            // Noticed again, also right after a Ctrl-C, it forces nothing.
            assert_eq!(terminal.write(TerminalStream::Status, "text"), Ok(()));
            assert!(interrupts.forced().now_or_never().is_none(), "{n}");
            assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None), "{n}: as at Ctrl-D");
        }
    }

    #[test]
    fn a_terminal_closed_at_the_prompt_ends_the_input() {
        let (script, terminal) = chat(vec![line("never read")]);
        script.close();
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert!(script.shown.lock().unwrap().is_empty());
    }

    #[test]
    fn a_terminal_closed_just_after_ctrl_c_does_not_force_an_exit() {
        use futures::FutureExt;
        let (script, terminal, interrupts) = in_turn(vec![line("first")]);
        sink(&script).interrupt();
        script.close();
        sink(&script).closed();
        assert!(interrupts.forced().now_or_never().is_none());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
    }

    #[test]
    fn a_question_of_a_one_shot_run_cannot_be_answered_once_the_terminal_is_closed() {
        let script = Arc::new(Script::default());
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), Some("hi".into()));
        script.close();
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Unavailable));
        assert_eq!(
            block_on(ChatTerminal::read_answer(&terminal, "? ".into())),
            Err(TerminalError::Unavailable)
        );
        assert_eq!(
            terminal.write(TerminalStream::Output, "the answer"),
            Err(TerminalError::Closed),
            "a run whose result is lost says so"
        );
    }

    #[test]
    fn a_failed_turn_was_not_stopped_by_the_user() {
        let (_, terminal, _) = in_turn(vec![line("first")]);
        terminal.turn_failed();
        assert!(!terminal.turns().interrupted());
        assert!(!terminal.turn_interrupted());
    }

    #[test]
    fn a_turn_is_interrupted_from_the_press_until_the_next_read() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("next")]);
        assert!(!terminal.turn_interrupted());
        // Known as soon as a hook could see it.
        sink(&script).interrupt();
        assert!(terminal.turn_interrupted());
        block_on(terminal.interrupted());
        assert!(terminal.turn_interrupted());
        block_on(terminal.read_line("> ".into())).unwrap();
        assert!(!terminal.turn_interrupted());
    }

    /// The states the terminal is told as the engine reports `activity`,
    /// with `turns` deciding what the chat's queue makes of it.
    fn told(turns: &ChatTurns, machine: &mut StateMachine, activity: Activity) -> Option<TerminalState> {
        if !turns.on(activity) {
            return None;
        }
        if turns.interrupted() {
            machine.stopped();
        }
        machine.on(activity)
    }

    #[test]
    fn a_chat_that_starts_with_a_queued_line_is_working_first() {
        let (_, terminal) = chat(vec![line("later")]);
        let turns = terminal.turns();
        let mut machine = StateMachine::default();
        terminal.shared.submit("hello".into());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("hello".into())));
        assert_eq!(told(&turns, &mut machine, Activity::Reading), None);
        terminal.turn_started();
        assert_eq!(
            told(&turns, &mut machine, Activity::TurnStarted),
            Some(TerminalState::Working)
        );
        assert_eq!(
            told(&turns, &mut machine, Activity::TurnEnded),
            Some(TerminalState::Finished)
        );
        assert_eq!(told(&turns, &mut machine, Activity::Reading), None);
    }

    #[test]
    fn a_turn_that_starts_from_the_queue_goes_on_working() {
        let (script, terminal, _) = in_turn(vec![line("first")]);
        let turns = terminal.turns();
        let mut machine = StateMachine::default();
        machine.on(Activity::TurnStarted);
        sink(&script).submit("second".into());
        assert_eq!(told(&turns, &mut machine, Activity::TurnEnded), None);
        block_on(terminal.read_line("> ".into())).unwrap();
        assert_eq!(told(&turns, &mut machine, Activity::Reading), None);
        terminal.turn_started();
        assert_eq!(told(&turns, &mut machine, Activity::TurnStarted), None);
        // Nothing is queued now; Ctrl-C stops this one.
        sink(&script).interrupt();
        assert_eq!(
            told(&turns, &mut machine, Activity::TurnEnded),
            Some(TerminalState::Idle)
        );
    }

    #[test]
    fn ctrl_c_in_the_turn_input_stops_the_turn_and_a_second_exits() {
        use futures::FutureExt;
        let (script, terminal, interrupts) = in_turn(vec![line("first")]);
        sink(&script).interrupt();
        block_on(terminal.interrupted());
        assert!(interrupts.forced().now_or_never().is_none());
        sink(&script).interrupt();
        assert!(interrupts.forced().now_or_never().is_some());
    }

    #[test]
    fn ctrl_c_moves_queued_lines_into_the_next_prompt() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("sent")]);
        let sink = sink(&script);
        sink.submit("a".into());
        sink.submit("b".into());
        *script.typed.lock().unwrap() = "half typed".into();
        sink.interrupt();
        assert!(terminal.queued().is_empty(), "nothing can take them now");
        assert!(terminal.take_queued(5).is_empty());
        sink.submit("c".into());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("sent".into())));
        assert_eq!(
            script.starts.lock().unwrap().last(),
            Some(&LineStart::Text("half typed\na\nb\nc".into()))
        );
        assert!(terminal.queued().is_empty());
        assert_eq!(script.queued.lock().unwrap().last(), Some(&vec![]));
        assert!(script.taken.lock().unwrap().is_empty());
    }

    #[test]
    fn ctrl_c_as_a_signal_also_gives_the_queue_back() {
        let (script, terminal, interrupts) = in_turn(vec![line("first"), line("sent")]);
        sink(&script).submit("a".into());
        interrupts.press();
        assert!(
            terminal.take_queued(1).is_empty(),
            "a signal stops taking before the next read"
        );
        assert!(terminal.queued().is_empty());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("sent".into())));
        assert_eq!(script.starts.lock().unwrap().last(), Some(&LineStart::Text("a".into())));
    }

    #[test]
    fn a_failed_turn_moves_queued_lines_into_the_next_prompt() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("sent"), line("next")]);
        sink(&script).submit("a".into());
        sink(&script).submit("b".into());
        *script.typed.lock().unwrap() = "draft".into();
        terminal.suggest("suggestion".into());
        terminal.turn_failed();
        assert!(terminal.turns().on(Activity::Reading), "the user is waited for");
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("sent".into())));
        assert_eq!(
            script.starts.lock().unwrap().last(),
            Some(&LineStart::Text("draft\na\nb".into()))
        );
        assert!(terminal.queued().is_empty());
        // The next turn starts clean.
        terminal.turn_started();
        assert!(terminal.turns().on(Activity::TurnStarted));
        // The asynchronous presentation event can arrive after the next
        // turn has started. It must not restore that turn's queue again.
        assert!(terminal.turns().on(Activity::TurnFailed));
        sink(&script).submit("next queued".into());
        assert_eq!(terminal.take_queued(1), lines(&["next queued"]));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("next".into())));
        assert_eq!(script.starts.lock().unwrap().last(), Some(&LineStart::Empty));
    }

    #[test]
    fn a_second_ctrl_c_exits_after_the_turn_returns_to_the_prompt() {
        let (script, terminal, _) = in_turn(vec![line("first"), Err(TerminalError::Interrupted), line("not sent")]);
        sink(&script).interrupt();
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert!(script.shown.lock().unwrap().is_empty(), "no third press is needed");
        assert_eq!(script.lines.lock().unwrap().len(), 1);
    }

    #[test]
    fn lines_already_taken_are_not_given_back() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("sent")]);
        let sink = sink(&script);
        for text in ["a", "b", "c"] {
            sink.submit(text.into());
        }
        assert_eq!(terminal.take_queued(2), lines(&["a", "b"]));
        assert_eq!(script.taken.lock().unwrap().as_slice(), ["a", "b"]);
        assert_eq!(script.queued.lock().unwrap().last(), Some(&lines(&["c"])));
        sink.interrupt();
        block_on(terminal.read_line("> ".into())).unwrap();
        assert_eq!(script.starts.lock().unwrap().last(), Some(&LineStart::Text("c".into())));
    }

    #[test]
    fn a_queued_read_drops_the_suggestion() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("typed")]);
        terminal.suggest("try this".into());
        sink(&script).submit("queued".into());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("queued".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("typed".into())));
        assert_eq!(script.suggested.lock().unwrap().as_slice(), [None, None]);
        assert_eq!(script.starts.lock().unwrap().last(), Some(&LineStart::Empty));
    }

    #[test]
    fn text_typed_and_not_sent_carries_over() {
        let (script, terminal, _) = in_turn(vec![line("first"), line("sent")]);
        sink(&script).submit("queued".into());
        *script.typed.lock().unwrap() = "draft".into();
        // The queued line starts a turn; the draft stays in its input line.
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("queued".into())));
        terminal.turn_started();
        assert!(terminal.turns().on(Activity::TurnStarted));
        assert_eq!(
            script.turn_inputs.lock().unwrap().last(),
            Some(&("> ".into(), "draft".into()))
        );
        // At the end of that turn the prompt starts with it.
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("sent".into())));
        assert_eq!(
            script.starts.lock().unwrap().last(),
            Some(&LineStart::Text("draft".into()))
        );
    }

    #[test]
    fn the_turn_input_runs_only_during_a_turn() {
        let script = Arc::new(Script {
            lines: Mutex::new(vec![line("first")].into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None);
        let turns = terminal.turns();
        terminal.turn_started();
        assert!(turns.on(Activity::TurnStarted));
        assert!(turns.on(Activity::TurnStarted), "a second report changes nothing");
        assert_eq!(script.turn_inputs.lock().unwrap().len(), 1);
        drop(terminal);
        assert_eq!(*script.stops.lock().unwrap(), 1, "the session's end closes it");
        turns.0.start_turn();
        assert!(turns.on(Activity::TurnStarted));
        assert_eq!(script.turn_inputs.lock().unwrap().len(), 1, "and it never opens again");
    }

    #[test]
    fn line_queued_completes_when_a_line_is_queued() {
        use futures::FutureExt;
        let (script, terminal, _) = in_turn(vec![line("first")]);
        let mut waiting = terminal.line_queued();
        assert!((&mut waiting).now_or_never().is_none());
        sink(&script).submit("a".into());
        assert!(waiting.now_or_never().is_some());
        assert!(terminal.line_queued().now_or_never().is_some(), "at once while one is");
    }

    #[test]
    fn one_shot_piped_and_stdio_runs_never_start_the_turn_input() {
        use futures::FutureExt;
        let one_shot = Arc::new(Script::default());
        let piped = Arc::new(Script {
            stdin: Some("from a pipe".into()),
            ..Script::default()
        });
        let stdio = Arc::new(Script::default());
        let terminals = [
            (
                one_shot.clone(),
                ChatTerminal::new(one_shot, Interrupts::default(), Some("hi".into())),
            ),
            (piped.clone(), ChatTerminal::new(piped, Interrupts::default(), None)),
            (stdio.clone(), ChatTerminal::stdio(stdio, Interrupts::default())),
        ];
        for (script, terminal) in terminals {
            block_on(terminal.read_line(String::new())).unwrap();
            let turns = terminal.turns();
            terminal.turn_started();
            assert!(turns.on(Activity::TurnStarted));
            assert!(turns.on(Activity::TurnFailed));
            assert!(turns.on(Activity::Reading));
            assert!(script.turn_inputs.lock().unwrap().is_empty());
            assert!(terminal.queued().is_empty());
            assert!(terminal.take_queued(1).is_empty());
            assert!(terminal.line_queued().now_or_never().is_none());
            assert!(script.starts.lock().unwrap().is_empty(), "no line editor either");
        }
    }
}
