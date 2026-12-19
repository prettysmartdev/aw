//! Status lines on the terminal: drawn under the input while the user types
//! and under the last line written during a turn, with the turn's input row
//! and the lines queued from it above them.
//!
//! The engine decides which lines there are; this module only draws them.
//! While the line editor reads, the lines are part of its hint, so it
//! redraws them with the input. Otherwise they are drawn below the cursor:
//! each write erases them, writes its text and draws them again in the same
//! burst, and changes to the lines are drawn at most every
//! [`REDRAW_INTERVAL`], however often they come. Every write to the screen
//! happens while the block's lock is held, so writes from the redraw thread,
//! the turn input's key reader and the session never interleave.
//!
//! Below the cursor the block draws live lines in manifest order, queued
//! lines, the input row ([`crate::turninput`]), and the status lines. The
//! terminal's cursor stays where the next write goes, hidden while the input
//! row shows its own cursor. A question hides the live and queued lines
//! along with the input row.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use aw_command::{OutputStyle, StatusColor, StatusLine, StatusSpan, TerminalStream};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::turninput::{HIDE_CURSOR, LineBuffer, SHOW_CURSOR};

/// The least time between two drawings of changed lines.
pub(crate) const REDRAW_INTERVAL: Duration = Duration::from_millis(50);

/// How long the input row stays hidden after a question is answered, so a
/// picker that asks key after key does not make it flicker.
const QUESTION_LINGER: Duration = Duration::from_millis(150);

/// Erases from the cursor to the end of the screen.
const ERASE_BELOW: &str = "\x1b[J";

/// The status lines, and where they are on the screen.
pub(crate) struct StatusBlock {
    style: OutputStyle,
    /// Whether standard output is the same kind of terminal as standard
    /// error, so writing to it moves the cursor over the lines.
    output_terminal: bool,
    state: Mutex<State>,
    /// Held while the turn input reads a key, so a question can wait until
    /// it no longer does.
    keys: Mutex<()>,
}

/// A line sent during the turn and not taken yet, as shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct QueuedLine {
    /// The line as sent.
    pub(crate) text: String,
    /// What the slash command it starts with does, as its input hook says.
    pub(crate) summary: Option<String>,
}

/// The input row of a running turn.
struct InputRow {
    /// The prompt, styled.
    prompt: String,
    line: LineBuffer,
}

#[derive(Default)]
struct State {
    lines: Vec<StatusLine>,
    live: Vec<(String, Vec<String>)>,
    /// How many rows are drawn below the cursor's line.
    drawn: usize,
    /// The cursor's column.
    column: usize,
    /// Whether the line editor owns the screen.
    reading: bool,
    /// When the lines were last drawn.
    last_draw: Option<Instant>,
    /// Whether a drawing of changed lines is waiting for its turn.
    pending: bool,
    /// Whether aw asks the user something, so hooks' progress on stderr
    /// waits.
    held: bool,
    /// Permanent hook output on stderr that arrived during a host approval.
    deferred: String,
    /// The turn's input row, while it is open.
    input: Option<InputRow>,
    /// The lines sent during the turn and not taken yet.
    queued: Vec<QueuedLine>,
    /// How many questions read keys now.
    asking: usize,
    /// Until when the input row stays hidden after a question.
    quiet_until: Option<Instant>,
    /// Whether the terminal is in raw mode for the input row, so a line
    /// feed does not return the cursor to the start of the line.
    raw: bool,
    /// Whether the block hid the terminal's cursor.
    cursor_hidden: bool,
}

impl State {
    /// Whether the live and queued lines and the input row are shown.
    fn input_shown(&self) -> bool {
        !self.reading && !self.held && self.asking == 0 && self.quiet_until.is_none_or(|until| Instant::now() >= until)
    }

    /// Whether there is anything above the status lines to draw.
    fn has_foreground(&self) -> bool {
        self.input.is_some() || !self.queued.is_empty() || self.live.iter().any(|(_, lines)| !lines.is_empty())
    }
}

#[derive(Clone, Copy)]
struct Screen {
    columns: usize,
    rows: usize,
}

impl Screen {
    fn current() -> Self {
        let (columns, rows) = crossterm::terminal::size().unwrap_or((80, 1));
        Self {
            columns: usize::from(columns),
            rows: usize::from(rows),
        }
    }
}

impl StatusBlock {
    /// A block drawn on standard error with `style`; it draws nothing when
    /// standard error is not a terminal.
    pub(crate) fn new(style: OutputStyle, output_terminal: bool) -> Arc<Self> {
        Arc::new(Self {
            style,
            output_terminal,
            state: Mutex::new(State::default()),
            keys: Mutex::new(()),
        })
    }

    /// Holds hooks' writes to stderr, such as a tool call's spinner, while
    /// aw itself asks the user something, and hides the input row; `false`
    /// lets them through again and shows it.
    pub(crate) fn hold(&self, held: bool) {
        let mut state = self.lock();
        let text = self.set_held(&mut state, held);
        write_stderr(&text);
    }

    /// What the screen needs when `held` changes: the hooks' writes held
    /// back while aw asked, then the lines drawn again.
    fn set_held(&self, state: &mut State, held: bool) -> String {
        if state.held == held {
            return String::new();
        }
        state.held = held;
        if !held && !state.deferred.is_empty() {
            let deferred = std::mem::take(&mut state.deferred);
            let (erase, text, draw) = self.compose(state, &deferred, false, Screen::current());
            return format!("{erase}{text}{draw}");
        }
        if state.has_foreground() {
            return self.refresh(state);
        }
        String::new()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shows `lines` in place of the lines shown before.
    pub(crate) fn set(self: &Arc<Self>, lines: Vec<StatusLine>) {
        if !self.style.terminal {
            return;
        }
        let mut state = self.lock();
        state.lines = lines;
        self.schedule_redraw(state);
    }

    /// Puts the slots in manifest order, keeping the lines of hooks still present.
    pub(crate) fn set_live_order(self: &Arc<Self>, hooks: Vec<String>) {
        let mut state = self.lock();
        let old = std::mem::take(&mut state.live);
        let redraw = old.iter().any(|(_, lines)| !lines.is_empty());
        let mut old: BTreeMap<_, _> = old.into_iter().collect();
        state.live = hooks
            .into_iter()
            .map(|hook| {
                let lines = old.remove(&hook).unwrap_or_default();
                (hook, lines)
            })
            .collect();
        if redraw {
            self.schedule_redraw(state);
        }
    }

    /// Replaces the live lines in the calling hook's slot.
    pub(crate) fn set_live(self: &Arc<Self>, hook: &str, lines: Vec<String>) {
        let mut state = self.lock();
        let Some((_, slot)) = state.live.iter_mut().find(|(name, _)| name == hook) else {
            return;
        };
        if *slot != lines {
            *slot = lines;
            self.schedule_redraw(state);
        }
    }

    /// Clears the live region for the turn that just ended.
    pub(crate) fn clear_live(self: &Arc<Self>) {
        let mut state = self.lock();
        for (_, lines) in &mut state.live {
            lines.clear();
        }
        self.schedule_redraw(state);
    }

    fn schedule_redraw(self: &Arc<Self>, mut state: MutexGuard<'_, State>) {
        if !self.style.terminal || state.reading || state.pending {
            return;
        }
        let wait = state
            .last_draw
            .map_or(Duration::ZERO, |last| REDRAW_INTERVAL.saturating_sub(last.elapsed()));
        if wait.is_zero() {
            let text = self.refresh(&mut state);
            write_stderr(&text);
            return;
        }
        state.pending = true;
        drop(state);
        let block = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("aw-status".to_string())
            .spawn(move || {
                std::thread::sleep(wait);
                let mut state = block.lock();
                state.pending = false;
                if !state.reading {
                    let text = block.refresh(&mut state);
                    write_stderr(&text);
                }
            });
        if spawned.is_err() {
            self.lock().pending = false;
        }
    }

    /// Writes `text` to `stream`, keeping the lines under it.
    pub(crate) fn write(&self, stream: TerminalStream, text: &str) -> io::Result<()> {
        self.write_from(stream, text, false, false)
    }

    /// Writes a hook's `text` to `stream`. While aw itself asks the user
    /// something, a hook's writes to stderr, such as a tool call's final
    /// line, wait until the question is answered.
    pub(crate) fn write_hook(&self, stream: TerminalStream, text: &str) -> io::Result<()> {
        // A hook may be about to show a question. What was typed while
        // nothing read the terminal was not typed at it, so it goes before
        // the text is shown: whatever is typed once the question is on
        // screen stays.
        if self.style.terminal && self.unread() {
            discard_typed_ahead();
        }
        self.write_from(stream, text, false, true)
    }

    /// Writes `text` to `stream` from the start of a line: after a newline
    /// when the cursor is not at the start of one.
    pub(crate) fn write_line(&self, stream: TerminalStream, text: &str) -> io::Result<()> {
        self.write_from(stream, text, true, false)
    }

    fn write_from(&self, stream: TerminalStream, text: &str, line_start: bool, hook: bool) -> io::Result<()> {
        let on_screen = match stream {
            TerminalStream::Output => self.output_terminal,
            TerminalStream::Status => true,
        };
        if !self.style.terminal || !on_screen {
            return write_to(stream, text);
        }
        let screen = Screen::current();
        let mut state = self.lock();
        if hook && stream == TerminalStream::Status && state.held {
            // Bound what a hook can accumulate while the user is away.
            if state.deferred.len().saturating_add(text.len()) > 1024 * 1024 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            state.deferred.push_str(text);
            return Ok(());
        }
        let (erase, text, draw) = self.compose(&mut state, text, line_start, screen);
        match stream {
            TerminalStream::Status => write_to(stream, &format!("{erase}{text}{draw}")),
            TerminalStream::Output => {
                write_stderr(erase);
                write_to(stream, &text)?;
                write_stderr(&draw);
                Ok(())
            }
        }
    }

    /// What a write of `text` puts on the screen: the erasing of the lines,
    /// the text as the terminal needs it, and the lines drawn again.
    fn compose<'t>(
        &self,
        state: &mut State,
        text: &'t str,
        line_start: bool,
        screen: Screen,
    ) -> (&'static str, Cow<'t, str>, String) {
        let erase = erase(state);
        let mut text = Cow::Borrowed(text);
        if line_start && state.column > 0 {
            text = Cow::Owned(format!("\n{text}"));
        }
        if state.raw && text.contains('\n') {
            // Raw mode: a line feed only moves down.
            text = Cow::Owned(text.replace("\r\n", "\n").replace('\n', "\r\n"));
        }
        state.column = advance(state.column, &text, screen.columns);
        if screen.columns > 0 && state.column == screen.columns {
            // At the right margin the terminal defers wrapping until the
            // next character, and cursor movement cancels that wrap. Make it
            // explicit before a redraw can erase the end of the line.
            text.to_mut().push_str("\r\n");
            state.column = 0;
        }
        let draw = if state.reading {
            String::new()
        } else {
            self.redraw(state, screen)
        };
        (erase, text, draw)
    }

    /// Hands the screen to the line editor: erases the lines, which the
    /// editor shows in its hint from now on.
    pub(crate) fn begin_read(&self) {
        let mut state = self.lock();
        state.reading = true;
        let mut text = erase(&mut state).to_string();
        if std::mem::take(&mut state.cursor_hidden) {
            text.push_str(SHOW_CURSOR);
        }
        write_stderr(&text);
    }

    /// Takes the screen back after a line was read, the cursor at the start
    /// of a new line, and draws the lines under it.
    pub(crate) fn end_read(&self) {
        if !self.style.terminal {
            return;
        }
        let mut state = self.lock();
        state.reading = false;
        state.column = 0;
        state.drawn = 0;
        let text = format!("{ERASE_BELOW}{}", self.redraw(&mut state, Screen::current()));
        write_stderr(&text);
    }

    /// Opens the turn's input row with `prompt` and `text`, writing `setup`
    /// first; the terminal is in raw mode from now on.
    pub(crate) fn begin_input(&self, prompt: &str, text: &str, setup: &str) {
        let mut state = self.lock();
        state.raw = true;
        state.input = Some(InputRow {
            prompt: prompt.to_string(),
            line: LineBuffer::new(text),
        });
        let text = format!("{setup}{}", self.refresh(&mut state));
        write_stderr(&text);
    }

    /// Closes the input row, writing `teardown` after it is erased, and
    /// returns its text, and whether a question still reads keys.
    pub(crate) fn end_input(&self, teardown: &str) -> (String, bool) {
        let mut state = self.lock();
        let text = state
            .input
            .take()
            .map(|mut input| input.line.take())
            .unwrap_or_default();
        state.raw = state.asking > 0;
        let erase = erase(&mut state);
        let draw = if state.reading {
            String::new()
        } else {
            self.redraw(&mut state, Screen::current())
        };
        let mut out = format!("{erase}{teardown}{draw}");
        if std::mem::take(&mut state.cursor_hidden) {
            out.push_str(SHOW_CURSOR);
        }
        write_stderr(&out);
        (text, state.asking > 0)
    }

    /// Whether the input row is open.
    pub(crate) fn input_open(&self) -> bool {
        self.lock().input.is_some()
    }

    /// Applies `edit` to the input row's line and draws it again; `None`
    /// when no row is open.
    pub(crate) fn edit_input<R>(&self, edit: impl FnOnce(&mut LineBuffer) -> R) -> Option<R> {
        let mut state = self.lock();
        let result = edit(&mut state.input.as_mut()?.line);
        let text = self.refresh(&mut state);
        write_stderr(&text);
        Some(result)
    }

    /// Whether the input row takes keys now: it is open and shown.
    pub(crate) fn takes_keys(&self) -> bool {
        let state = self.lock();
        state.input.is_some() && state.input_shown()
    }

    /// Held by the input row's reader while it waits for and reads a key.
    pub(crate) fn key_gate(&self) -> MutexGuard<'_, ()> {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shows `lines` as queued, in place of those shown before.
    pub(crate) fn set_queued(&self, lines: Vec<QueuedLine>) {
        if !self.style.terminal {
            return;
        }
        let mut state = self.lock();
        if state.queued == lines {
            return;
        }
        state.queued = lines;
        let text = self.refresh(&mut state);
        write_stderr(&text);
    }

    /// Whether nothing reads the terminal now: no line editor, no input
    /// row, and no question, nor one answered a moment ago (a picker asks
    /// key after key and redraws in between). What is typed then is typed
    /// ahead of whatever reads next.
    pub(crate) fn unread(&self) -> bool {
        let state = self.lock();
        !state.reading
            && state.input.is_none()
            && state.asking == 0
            && state.quiet_until.is_none_or(|until| Instant::now() >= until)
    }

    /// A question reads keys from now on: the input row is hidden, and
    /// this returns once its reader no longer reads, so every key goes to
    /// the question. Returns whether an input row is open, so raw mode
    /// stays on after the question.
    pub(crate) fn begin_question(&self) -> bool {
        let open = {
            let mut state = self.lock();
            state.asking += 1;
            state.raw = true;
            if state.has_foreground() {
                let text = self.refresh(&mut state);
                write_stderr(&text);
            }
            state.input.is_some()
        };
        drop(self.key_gate());
        open
    }

    /// The question is answered: the input row comes back, with its text,
    /// unless another question follows soon. Returns whether an input row
    /// is open.
    pub(crate) fn end_question(self: &Arc<Self>) -> bool {
        let mut state = self.lock();
        state.asking = state.asking.saturating_sub(1);
        state.raw = state.asking > 0 || state.input.is_some();
        state.quiet_until = Some(Instant::now() + QUESTION_LINGER);
        if state.asking > 0 {
            return state.input.is_some();
        }
        let open = state.input.is_some();
        drop(state);
        let block = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("aw-status".to_string())
            .spawn(move || {
                std::thread::sleep(QUESTION_LINGER);
                let mut state = block.lock();
                if state.has_foreground() && state.input_shown() {
                    let text = block.refresh(&mut state);
                    write_stderr(&text);
                }
            });
        open
    }

    /// Writes `sequence`, which moves no cursor, such as a terminal's state,
    /// to standard error between the block's own writes, so it never lands
    /// inside one.
    pub(crate) fn report(&self, sequence: &str) {
        let _state = self.lock();
        write_stderr(sequence);
    }

    /// The editor's hint: the lines under the input, each on its own row.
    pub(crate) fn hint(&self) -> Option<String> {
        if !self.style.terminal {
            return None;
        }
        let state = self.lock();
        if state.lines.is_empty() {
            return None;
        }
        let width = Screen::current().columns.saturating_sub(1);
        Some(
            state
                .lines
                .iter()
                .map(|line| format!("\n{}", render(line, self.style, width)))
                .collect(),
        )
    }

    /// Erases what is drawn below the cursor and draws it again, unless the
    /// line editor owns the screen.
    fn refresh(&self, state: &mut State) -> String {
        let erase = erase(state);
        if state.reading {
            return erase.to_string();
        }
        format!("{erase}{}", self.redraw(state, Screen::current()))
    }

    /// The text that draws the rows below the cursor and puts the cursor
    /// back, and the state after it.
    fn redraw(&self, state: &mut State, screen: Screen) -> String {
        state.last_draw = Some(Instant::now());
        let width = screen.columns.saturating_sub(1);
        let mut rows = Vec::new();
        let input_shown = state.input_shown();
        if input_shown {
            for queued in &state.queued {
                rows.push(render(&queued_line(queued, self.style), self.style, width));
            }
            if let Some(input) = &state.input {
                rows.extend(input_rows(input, self.style, width));
            }
        }
        rows.extend(state.lines.iter().map(|line| render(line, self.style, width)));
        if input_shown {
            // Leave room to return to the cursor's original row even on a
            // short screen with several live slots and a multiline input.
            let available = screen.rows.saturating_sub(1 + rows.len());
            let live = state
                .live
                .iter()
                .flat_map(|(_, lines)| lines)
                .flat_map(|line| render_live(line, self.style, width))
                .take(available);
            rows.splice(..0, live);
        }
        let mut text = String::new();
        // The input row draws its own cursor; the terminal's stays where
        // the next write goes.
        let hide = input_shown && state.input.is_some();
        if hide != state.cursor_hidden {
            state.cursor_hidden = hide;
            text.push_str(if hide { HIDE_CURSOR } else { SHOW_CURSOR });
        }
        text.push_str(&place(&rows, state.column));
        state.drawn = rows.len();
        text
    }
}

/// Renders the engine's SGR-only line as rows at most `width` columns wide:
/// wrapped, not cut, so nothing in it is hidden. Escape sequences take no
/// room, and are dropped without colour. Styling carries over each break: a
/// row that ends styled is reset, and the next starts with the styling again.
fn render_live(line: &str, style: OutputStyle, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut columns = 0;
    // The SGR sequences in effect, to start the next row with.
    let mut styling = String::new();
    let mut chars = line.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c == '\x1b' {
            let Some((end, _)) = chars.by_ref().find(|&(_, c)| c == 'm') else {
                break;
            };
            if style.color {
                let sequence = &line[start..=end];
                if sequence == "\x1b[0m" || sequence == "\x1b[m" {
                    styling.clear();
                } else if styling.len() + sequence.len() <= 128 {
                    styling.push_str(sequence);
                } else {
                    // A hook can send arbitrarily many SGRs. Replaying all
                    // of them on each row would grow a line quadratically.
                    styling.clear();
                    styling.push_str("\x1b[0m");
                }
                row.push_str(sequence);
            }
            continue;
        }
        // Variation selectors and combining marks can change the preceding
        // character's width. Keep them on the row of that character.
        let mut end = start + c.len_utf8();
        while let Some((index, mark)) = chars.next_if(|&(_, c)| c.width() == Some(0)) {
            end = index + mark.len_utf8();
        }
        let cell = &line[start..end];
        let cell_width = cell.width().max(c.width().unwrap_or(0));
        if columns + cell_width > width && columns > 0 {
            if !styling.is_empty() {
                row.push_str("\x1b[0m");
            }
            rows.push(std::mem::take(&mut row));
            row.push_str(&styling);
            columns = 0;
        }
        row.push_str(cell);
        columns += cell_width;
    }
    if !styling.is_empty() {
        // Styling left on would spill into the rows drawn after.
        row.push_str("\x1b[0m");
    }
    rows.push(row);
    rows
}

/// A queued line as a dim status line: `queued · <line>`, then the summary
/// of its slash command, if it has one. The line's newlines show as `↵`
/// (`/` without Unicode) and its control characters are removed.
fn queued_line(queued: &QueuedLine, style: OutputStyle) -> StatusLine {
    let (dot, newline) = if style.unicode {
        (" · ", " ↵ ")
    } else {
        (" - ", " / ")
    };
    let text: String = queued
        .text
        .trim_end()
        .replace('\n', newline)
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let muted = |text: String| StatusSpan {
        text,
        color: StatusColor::Muted,
        bold: false,
    };
    let mut spans = vec![muted(format!("queued{dot}{text}"))];
    if let Some(summary) = &queued.summary {
        let summary: String = summary.chars().filter(|c| !c.is_control()).collect();
        spans.push(muted(format!("  {summary}")));
    }
    StatusLine { spans }
}

/// The input row, a row per line of its text: the prompt before the first,
/// as much room before the others. Each is cut to `width`; the cursor's
/// line scrolls so the cursor, drawn in reverse video, shows.
fn input_rows(input: &InputRow, style: OutputStyle, width: usize) -> Vec<String> {
    let prompt_width = text_width(&crate::console::visible(&input.prompt));
    let room = width.saturating_sub(prompt_width).max(1);
    let (text, cursor) = (input.line.text(), input.line.cursor());
    let mut rows = Vec::new();
    let mut start = 0;
    for (index, part) in text.split('\n').enumerate() {
        let end = start + part.len();
        let prefix = if index == 0 {
            input.prompt.clone()
        } else {
            " ".repeat(prompt_width)
        };
        let at = (start..=end).contains(&cursor).then(|| cursor - start);
        rows.push(format!("{prefix}{}", window(part, at, room, style)));
        start = end + 1;
    }
    rows
}

/// `part` in `room` columns: with the cursor at byte `at`, the columns
/// around it; without, its start, cut with `…` (`~` without Unicode).
fn window(part: &str, at: Option<usize>, room: usize, style: OutputStyle) -> String {
    let Some(at) = at else {
        if text_width(part) <= room {
            return part.to_string();
        }
        let mut out = String::new();
        let mut left = room.saturating_sub(1);
        for c in part.chars() {
            let width = c.width().unwrap_or(0);
            if width > left {
                break;
            }
            left -= width;
            out.push(c);
        }
        out.push(if style.unicode { '…' } else { '~' });
        return out;
    };
    let (before, rest) = part.split_at(at);
    let mut after = rest.chars();
    let under = after.next().unwrap_or(' ');
    let mut left = room.saturating_sub(under.width().unwrap_or(1).max(1));
    // As much as fits before the cursor, nearest first.
    let mut shown_before: Vec<char> = Vec::new();
    for c in before.chars().rev() {
        let width = c.width().unwrap_or(0);
        if width > left {
            break;
        }
        left -= width;
        shown_before.push(c);
    }
    let mut out: String = shown_before.into_iter().rev().collect();
    out.push_str(&format!("\x1b[7m{under}\x1b[27m"));
    for c in after {
        let width = c.width().unwrap_or(0);
        if width > left {
            break;
        }
        left -= width;
        out.push(c);
    }
    out
}

/// Erases the lines when they are drawn.
fn erase(state: &mut State) -> &'static str {
    if std::mem::take(&mut state.drawn) > 0 {
        ERASE_BELOW
    } else {
        ""
    }
}

fn write_to(stream: TerminalStream, text: &str) -> io::Result<()> {
    match stream {
        TerminalStream::Output => {
            let mut stdout = io::stdout().lock();
            stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush())
        }
        TerminalStream::Status => {
            let mut stderr = io::stderr().lock();
            stderr.write_all(text.as_bytes()).and_then(|()| stderr.flush())
        }
    }
}

fn write_stderr(text: &str) {
    if !text.is_empty() {
        let _ = write_to(TerminalStream::Status, text);
    }
}

/// Draws `lines` below the cursor's row, each cut to `columns - 1` so none
/// wraps, then moves the cursor back to `column` of its row.
#[cfg(test)]
fn draw(lines: &[StatusLine], style: OutputStyle, columns: usize, column: usize) -> String {
    let width = columns.saturating_sub(1);
    let rows: Vec<String> = lines.iter().map(|line| render(line, style, width)).collect();
    place(&rows, column)
}

/// Draws `rows`, which must not wrap, below the cursor's row, then moves the
/// cursor back to `column` of its row.
fn place(rows: &[String], column: usize) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for row in rows {
        out.push_str("\n\r\x1b[2K");
        out.push_str(row);
    }
    out.push_str(&format!("\x1b[{}A\r", rows.len()));
    if column > 0 {
        out.push_str(&format!("\x1b[{column}C"));
    }
    out
}

/// One line, styled, cut to `width` columns with `…` (`~` without Unicode)
/// where it was cut.
pub(crate) fn render(line: &StatusLine, style: OutputStyle, width: usize) -> String {
    let total: usize = line.spans.iter().map(|span| text_width(&span.text)).sum();
    let mut room = if total > width { width.saturating_sub(1) } else { width };
    let mut out = String::new();
    for span in &line.spans {
        if room == 0 {
            break;
        }
        let mut text = String::new();
        for c in span.text.chars() {
            let width = c.width().unwrap_or(0);
            if width > room {
                room = 0;
                break;
            }
            room -= width;
            text.push(c);
        }
        out.push_str(&paint(&text, span.color, span.bold, style));
    }
    if total > width && width > 0 {
        out.push_str(if style.unicode { "…" } else { "~" });
    }
    out
}

fn paint(text: &str, color: StatusColor, bold: bool, style: OutputStyle) -> String {
    if !style.color || text.is_empty() {
        return text.to_string();
    }
    let color = match color {
        StatusColor::Accent => Some("36"),
        StatusColor::Success => Some("32"),
        StatusColor::Warning => Some("33"),
        StatusColor::Error => Some("31"),
        StatusColor::Muted => Some("2"),
        _ => None,
    };
    let codes: Vec<&str> = bold.then_some("1").into_iter().chain(color).collect();
    if codes.is_empty() {
        text.to_string()
    } else {
        format!("\x1b[{}m{text}\x1b[0m", codes.join(";"))
    }
}

fn text_width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// The cursor's column after `text` is written at `column` on a terminal
/// `columns` wide: `\n` and `\r` go back to the start, escape sequences take
/// no room and long lines wrap. A line that ends at the right margin leaves
/// the column at `columns`, where the terminal waits to wrap.
pub(crate) fn advance(mut column: usize, text: &str, columns: usize) -> usize {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\r' => column = 0,
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\x08' => column = column.saturating_sub(1),
            c if c.is_control() => {}
            c => {
                let width = c.width().unwrap_or(0);
                if columns > 0 && column + width > columns {
                    column = 0;
                }
                column += width;
            }
        }
    }
    column
}

/// Discards what was typed at the terminal and not read yet, without
/// touching its modes. Best effort: nothing happens when stdin is not a
/// terminal.
pub(crate) fn discard_typed_ahead() {
    #[cfg(unix)]
    {
        let _ = rustix::termios::tcflush(std::io::stdin(), rustix::termios::QueueSelector::IFlush);
    }
}

#[cfg(test)]
mod tests {
    use aw_command::StatusSpan;

    use super::*;
    const SCREEN: Screen = Screen { columns: 80, rows: 24 };

    fn span(text: &str, color: StatusColor, bold: bool) -> StatusSpan {
        StatusSpan {
            text: text.into(),
            color,
            bold,
        }
    }

    fn usage() -> StatusLine {
        StatusLine {
            spans: vec![
                span("fable-5-2", StatusColor::Accent, true),
                span(" · 41k in / 5.2k out · ", StatusColor::Default, false),
                span("ctx 18%", StatusColor::Muted, false),
            ],
        }
    }

    fn style(color: bool, unicode: bool) -> OutputStyle {
        OutputStyle {
            color,
            terminal: true,
            unicode,
        }
    }

    #[test]
    fn lines_are_styled_from_the_palette() {
        assert_eq!(
            render(&usage(), style(true, true), 80),
            "\x1b[1;36mfable-5-2\x1b[0m · 41k in / 5.2k out · \x1b[2mctx 18%\x1b[0m"
        );
        assert_eq!(
            render(&usage(), style(false, true), 80),
            "fable-5-2 · 41k in / 5.2k out · ctx 18%"
        );
        let error = StatusLine {
            spans: vec![span("failed", StatusColor::Error, false)],
        };
        assert_eq!(render(&error, style(true, true), 80), "\x1b[31mfailed\x1b[0m");
    }

    #[test]
    fn lines_are_cut_to_the_width() {
        assert_eq!(render(&usage(), style(false, true), 12), "fable-5-2 ·…");
        assert_eq!(render(&usage(), style(false, false), 12), "fable-5-2 ·~");
        assert_eq!(
            render(&usage(), style(true, true), 12),
            "\x1b[1;36mfable-5-2\x1b[0m ·…",
            "styles end before the cut"
        );
        let wide = StatusLine {
            spans: vec![span("日本語テキスト", StatusColor::Default, false)],
        };
        assert_eq!(render(&wide, style(false, true), 6), "日本…");
        assert_eq!(render(&usage(), style(false, true), 0), "");
    }

    #[test]
    fn drawing_goes_below_the_cursor_and_comes_back() {
        let lines = [usage(), StatusLine::default()];
        assert_eq!(
            draw(&lines, style(false, true), 80, 4),
            "\n\r\x1b[2Kfable-5-2 · 41k in / 5.2k out · ctx 18%\n\r\x1b[2K\x1b[2A\r\x1b[4C"
        );
        assert_eq!(
            draw(&lines[..1], style(false, true), 80, 0)
                .matches("\x1b[1A\r")
                .count(),
            1
        );
        assert_eq!(draw(&[], style(false, true), 80, 3), "");
    }

    #[test]
    fn the_cursor_column_follows_what_is_written() {
        assert_eq!(advance(0, "hello", 80), 5);
        assert_eq!(advance(5, " world\nnext", 80), 4);
        assert_eq!(advance(9, "\r\x1b[2K● read_file  \x1b[2m⠙\x1b[0m", 80), 14);
        assert_eq!(advance(0, "日本", 80), 4);
        assert_eq!(advance(78, "abcd", 80), 2);
        assert_eq!(advance(3, "\x08", 80), 2);
        assert_eq!(advance(75, "abcde", 80), 80, "the terminal waits to wrap");
        assert_eq!(advance(75, "abcdef", 80), 1);
        assert_eq!(advance(79, "日", 80), 2, "a wide character wraps whole");
    }

    #[test]
    fn a_write_that_ends_at_the_right_margin_wraps_before_the_redraw() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.lines = vec![usage()];
        let screen = Screen { columns: 5, ..SCREEN };
        let (_, text, _) = block.compose(&mut state, "12345", false, screen);
        assert_eq!(text, "12345\r\n", "the last column is kept");
        assert_eq!(state.column, 0);
    }

    #[test]
    fn a_host_approval_defers_hook_lines_until_the_answer() {
        let block = StatusBlock::new(style(false, true), true);
        block.lock().held = true;
        assert!(block.write_hook(TerminalStream::Status, "one\n").is_ok());
        assert!(block.write_hook(TerminalStream::Status, "two\n").is_ok());
        let mut state = block.lock();
        assert!(block.set_held(&mut state, false).starts_with("one\ntwo\n"));
        assert!(state.deferred.is_empty());
        assert_eq!(block.set_held(&mut state, false), "");
    }

    #[test]
    fn writes_keep_the_lines_below_them() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.lines = vec![usage()];
        state.column = 2;
        let first = block.redraw(&mut state, SCREEN);
        assert!(first.starts_with("\n\r\x1b[2Kfable-5-2"), "{first:?}");
        assert!(first.ends_with("\x1b[1A\r\x1b[2C"), "{first:?}");
        assert_eq!(state.drawn, 1);
        assert_eq!(erase(&mut state), ERASE_BELOW);
        assert_eq!(erase(&mut state), "", "erased once");
    }

    #[test]
    fn the_editor_hint_puts_each_line_on_its_own_row() {
        let block = StatusBlock::new(style(false, true), true);
        assert_eq!(block.hint(), None);
        block.lock().lines = vec![usage(), usage()];
        let hint = block.hint().unwrap();
        assert_eq!(hint.matches('\n').count(), 2);
        assert!(hint.starts_with("\nfable-5-2"), "{hint:?}");

        let plain = StatusBlock::new(
            OutputStyle {
                color: false,
                terminal: false,
                unicode: false,
            },
            false,
        );
        plain.set(vec![usage()]);
        assert_eq!(plain.hint(), None, "nothing is drawn without a terminal");
    }

    fn input(prompt: &str, text: &str) -> Option<InputRow> {
        Some(InputRow {
            prompt: prompt.into(),
            line: LineBuffer::new(text),
        })
    }

    fn queued(text: &str, summary: Option<&str>) -> QueuedLine {
        QueuedLine {
            text: text.into(),
            summary: summary.map(Into::into),
        }
    }

    /// The rows `draw` puts below the cursor, without their line starts.
    fn rows(draw: &str) -> Vec<&str> {
        let count = draw.matches("\n\r\x1b[2K").count();
        let drawn = draw
            .rsplit_once(&format!("\x1b[{count}A"))
            .map_or(draw, |(rows, _)| rows);
        drawn.split("\n\r\x1b[2K").skip(1).collect()
    }

    #[test]
    fn live_lines_are_drawn_before_queued_input_and_status_rows_on_each_write() {
        let block = StatusBlock::new(style(false, true), true);
        block.set_live_order(vec!["outer".into(), "inner".into()]);
        block.lock().pending = true;
        block.set_live("inner", vec!["inner work".into()]);
        block.set_live("outer", vec!["outer work".into()]);
        let mut state = block.lock();
        state.lines = vec![usage()];
        state.queued = vec![queued("run the tests again", None)];
        state.input = input("› ", "next");
        let (erase, text, draw) = block.compose(&mut state, "streamed text", false, SCREEN);
        assert_eq!(erase, "", "nothing was drawn yet");
        assert_eq!(text, "streamed text");
        assert!(draw.starts_with(HIDE_CURSOR), "the row draws its own cursor: {draw:?}");
        let drawn = rows(&draw);
        assert_eq!(drawn.len(), 5, "{draw:?}");
        assert_eq!(
            &drawn[..4],
            [
                "outer work",
                "inner work",
                "queued · run the tests again",
                "› next\x1b[7m \x1b[27m"
            ]
        );
        assert!(drawn[4].starts_with("fable-5-2"), "{draw:?}");
        assert!(
            draw.ends_with("\x1b[5A\r\x1b[13C"),
            "the cursor goes back to the end of the text: {draw:?}"
        );
        assert_eq!(state.drawn, 5);

        let (erase, _, draw) = block.compose(&mut state, " and more", false, SCREEN);
        assert_eq!(erase, ERASE_BELOW, "each write erases the rows first");
        assert!(!draw.contains(HIDE_CURSOR), "hidden once");
        assert_eq!(rows(&draw), drawn);
    }

    #[test]
    fn live_lines_wrap_instead_of_being_cut() {
        let plain = style(false, true);
        assert_eq!(render_live("gh issue list", plain, 80), ["gh issue list"]);
        assert_eq!(render_live("abcdefgh", plain, 3), ["abc", "def", "gh"]);
        assert_eq!(render_live("", plain, 3), [""]);
        assert!(render_live("abc", plain, 0).is_empty());
        assert_eq!(
            render_live("日本語", plain, 3),
            ["日", "本", "語"],
            "a wide character is not split"
        );
        assert_eq!(
            render_live("❤️❤️❤️", plain, 4),
            ["❤️❤️", "❤️"],
            "marks stay with their character"
        );
        let line = "\x1b[38:2::1:2:3m日本abc";
        assert_eq!(
            render_live(line, plain, 5),
            ["日本a", "bc"],
            "no styling without colour"
        );
        assert_eq!(
            render_live("\x1b[36mabcd\x1b[0m ef", style(true, true), 3),
            ["\x1b[36mabc\x1b[0m", "\x1b[36md\x1b[0m e", "f"],
            "styling carries over each break and ends with its row"
        );
        assert_eq!(
            render_live("\x1b[2mdim", style(true, true), 80),
            ["\x1b[2mdim\x1b[0m"],
            "never left on"
        );
        let hostile = "\x1b[2m".repeat(1000) + &"a".repeat(1000);
        let wrapped = render_live(&hostile, style(true, true), 1);
        assert!(wrapped.iter().skip(1).all(|row| row.len() <= 128 + 1 + 4));
    }

    #[test]
    fn live_rows_leave_room_for_the_cursor_and_status_on_a_short_screen() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.live = vec![("output".into(), vec!["first".into(), "second".into()])];
        state.lines = vec![usage()];
        let draw = block.redraw(&mut state, Screen { rows: 3, ..SCREEN });
        assert_eq!(rows(&draw), ["first", "fable-5-2 · 41k in / 5.2k out · ctx 18%"]);
        let draw = block.redraw(&mut state, SCREEN);
        assert_eq!(
            rows(&draw),
            ["first", "second", "fable-5-2 · 41k in / 5.2k out · ctx 18%"]
        );
    }

    #[test]
    fn clearing_live_lines_erases_their_rows_with_other_rows_preserved() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.pending = true;
        state.live = vec![("output".into(), vec!["working".into()])];
        state.lines = vec![usage()];
        assert_eq!(rows(&block.redraw(&mut state, SCREEN)).len(), 2);
        drop(state);

        block.clear_live();
        let (erase, _, draw) = block.compose(&mut block.lock(), "", false, SCREEN);
        assert_eq!(erase, ERASE_BELOW);
        assert_eq!(rows(&draw), ["fable-5-2 · 41k in / 5.2k out · ctx 18%"]);
    }

    #[test]
    fn a_multi_line_input_takes_a_row_per_line() {
        let row = input("\x1b[1m›\x1b[0m ", "first\nsecond").unwrap_or_else(|| unreachable!());
        assert_eq!(
            input_rows(&row, style(false, true), 79),
            ["\x1b[1m›\x1b[0m first", "  second\x1b[7m \x1b[27m"]
        );
    }

    #[test]
    fn a_long_input_line_scrolls_to_the_cursor() {
        let unicode = style(false, true);
        assert_eq!(window("abcdefgh", Some(8), 4, unicode), "fgh\x1b[7m \x1b[27m");
        assert_eq!(window("abcdefgh", Some(2), 4, unicode), "ab\x1b[7mc\x1b[27md");
        assert_eq!(window("abcdefgh", None, 4, unicode), "abc…");
        assert_eq!(window("abcdefgh", None, 4, style(false, false)), "abc~");
        assert_eq!(window("日本語", Some(0), 4, unicode), "\x1b[7m日\x1b[27m本");
    }

    #[test]
    fn raw_mode_writes_end_lines_with_crlf() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.raw = true;
        let (_, text, _) = block.compose(&mut state, "one\ntwo\r\nthree", false, SCREEN);
        assert_eq!(text, "one\r\ntwo\r\nthree");
        let (_, text, _) = block.compose(&mut state, "› sent\n", true, SCREEN);
        assert_eq!(text, "\r\n› sent\r\n", "a user line starts on a line of its own");
        let (_, text, _) = block.compose(&mut state, "› again\n", true, SCREEN);
        assert_eq!(text, "› again\r\n", "already at the start of one");

        state.raw = false;
        let (_, text, _) = block.compose(&mut state, "one\ntwo", false, SCREEN);
        assert_eq!(text, "one\ntwo", "the terminal does it outside raw mode");
    }

    #[test]
    fn a_question_hides_live_lines_and_input_then_restores_them() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.lines = vec![usage()];
        state.queued = vec![queued("and then this", None)];
        state.input = input("› ", "half typed");
        state.live = vec![("output".into(), vec!["still working".into()])];
        let shown = block.redraw(&mut state, SCREEN);
        assert!(shown.contains("› half typed"), "{shown:?}");

        state.held = true;
        let held = block.redraw(&mut state, SCREEN);
        assert!(held.starts_with(SHOW_CURSOR), "the question gets the cursor: {held:?}");
        assert_eq!(rows(&held).len(), 1, "only the status line: {held:?}");
        assert!(!held.contains("half typed") && !held.contains("queued"), "{held:?}");

        state.held = false;
        state.asking = 1;
        assert_eq!(
            rows(&block.redraw(&mut state, SCREEN)).len(),
            1,
            "a key question hides it too"
        );
        state.asking = 0;
        state.quiet_until = Some(Instant::now() + Duration::from_secs(60));
        assert_eq!(
            rows(&block.redraw(&mut state, SCREEN)).len(),
            1,
            "and for a moment after"
        );
        state.quiet_until = Some(Instant::now());

        let back = block.redraw(&mut state, SCREEN);
        assert!(back.starts_with(HIDE_CURSOR), "{back:?}");
        assert_eq!(
            rows(&back),
            [
                "still working",
                "queued · and then this",
                "› half typed\x1b[7m \x1b[27m",
                "fable-5-2 · 41k in / 5.2k out · ctx 18%"
            ]
        );
    }

    #[test]
    fn the_terminal_is_unread_unless_something_reads_or_a_question_was_just_answered() {
        let block = StatusBlock::new(style(false, true), true);
        assert!(block.unread());
        block.begin_question();
        assert!(!block.unread(), "a question reads keys");
        block.end_question();
        assert!(!block.unread(), "the next key of a picker is the same question");
        block.lock().quiet_until = Some(Instant::now());
        assert!(block.unread(), "a moment later nothing reads");
        block.lock().input = input("› ", "");
        assert!(!block.unread(), "an open input row takes what is typed");
        block.lock().input = None;
        block.lock().reading = true;
        assert!(!block.unread(), "the line editor takes what is typed");
    }

    #[test]
    fn the_input_row_does_not_take_keys_while_hidden() {
        let block = StatusBlock::new(style(false, true), true);
        assert!(!block.takes_keys(), "no row");
        block.lock().input = input("› ", "");
        assert!(block.takes_keys());
        block.lock().asking = 1;
        assert!(!block.takes_keys(), "a question reads them");
        block.lock().asking = 0;
        block.lock().reading = true;
        assert!(!block.takes_keys(), "the line editor reads them");
    }

    #[test]
    fn queued_lines_are_dim_with_their_commands_summary() {
        let color = style(true, true);
        assert_eq!(
            render(&queued_line(&queued("/quit", Some("end the chat")), color), color, 80),
            "\x1b[2mqueued · /quit\x1b[0m\x1b[2m  end the chat\x1b[0m"
        );
        let plain = style(false, false);
        assert_eq!(
            render(&queued_line(&queued("/nope x", None), plain), plain, 80),
            "queued - /nope x"
        );
        assert_eq!(
            render(
                &queued_line(&queued("one\ntwo\x1b\n", None), style(false, true)),
                style(false, true),
                80
            ),
            "queued · one ↵ two",
            "one row, controls removed"
        );
    }
}
