//! The input line kept open while a turn runs.
//!
//! The idle prompt is rustyline's (`console.rs`): it owns the terminal while
//! it reads. During a turn, other writers own the screen (streamed text, a
//! tool call's spinner, status lines), so the input line is a small row the
//! [`StatusBlock`] draws with its other lines, and its keys are read here,
//! with crossterm, on a thread of its own:
//!
//! - The terminal is in raw mode from [`TurnRow::start`] until the row is
//!   stopped, so Ctrl-C arrives as a key rather than as SIGINT. Ctrl-C at an
//!   empty row goes to [`TurnSink::interrupt`], which presses the session's
//!   interrupts as the signal would.
//! - While aw or a hook asks a question ([`StatusBlock::begin_question`],
//!   [`StatusBlock::hold`]) the row is hidden and this thread reads no keys,
//!   so they reach the question.
//! - When the terminal is gone the thread tells [`TurnSink::closed`] and
//!   ends.
//! - Stopping joins the thread, erases the row, leaves raw mode and shows
//!   the cursor before it returns, so the line editor starts on a terminal
//!   as it left it. [`restore`] does the same on every way out of aw.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use aw_command::{TerminalError, TurnInput, TurnSink};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::statusline::StatusBlock;

/// How long the reader waits for a key before it looks whether to stop.
const POLL: Duration = Duration::from_millis(50);

/// Shows the cursor and turns bracketed paste on and off.
pub(crate) const SHOW_CURSOR: &str = "\x1b[?25h";
pub(crate) const HIDE_CURSOR: &str = "\x1b[?25l";
const PASTE_ON: &str = "\x1b[?2004h";
const PASTE_OFF: &str = "\x1b[?2004l";

/// Whether a turn row or a question put the terminal in raw mode and has
/// not restored it, and whether aw restored the terminal for good, on its
/// way out. One lock for both, so a key reader that turns raw mode on
/// cannot do so after the restore (a question asked as aw is terminated).
static RAW: Mutex<RawState> = Mutex::new(RawState {
    raw: false,
    closed: false,
});

struct RawState {
    raw: bool,
    closed: bool,
}

fn raw_state() -> MutexGuard<'static, RawState> {
    RAW.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tracks raw mode for both the turn row and questions, including a
/// question that outlives the row on a forced exit. Once the terminal is
/// restored for exit ([`restore`]) raw mode stays off.
pub(crate) fn enable_raw() -> std::io::Result<()> {
    let mut state = raw_state();
    if state.closed {
        return Err(std::io::Error::other("the terminal was restored as aw exits"));
    }
    crossterm::terminal::enable_raw_mode()?;
    state.raw = true;
    Ok(())
}

pub(crate) fn disable_raw() -> std::io::Result<()> {
    let mut state = raw_state();
    crossterm::terminal::disable_raw_mode()?;
    state.raw = false;
    Ok(())
}

/// Leaves the raw mode a turn row entered and shows the cursor, if a row is
/// open: on every way out of aw, including a forced exit or a panic. Raw
/// mode cannot be turned on again after.
pub(crate) fn restore() {
    let mut state = raw_state();
    state.closed = true;
    if std::mem::replace(&mut state.raw, false) {
        let _ = crossterm::terminal::disable_raw_mode();
        let mut stderr = std::io::stderr();
        let _ = std::io::Write::write_all(&mut stderr, format!("{PASTE_OFF}{SHOW_CURSOR}").as_bytes());
        let _ = std::io::Write::flush(&mut stderr);
    }
}

/// The text of an input line and where its cursor is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LineBuffer {
    text: String,
    /// A byte offset on a character boundary of `text`.
    cursor: usize,
}

impl LineBuffer {
    /// A line holding `text`, the cursor at its end.
    pub(crate) fn new(text: &str) -> Self {
        let mut line = Self::default();
        line.insert_str(text);
        line
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Takes the text out, leaving the line empty.
    pub(crate) fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    /// Inserts `text` as typed: line endings become `\n`, a tab four
    /// spaces, and other control characters are dropped.
    pub(crate) fn insert_str(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for c in text.chars() {
            match c {
                '\n' => self.insert('\n'),
                '\t' => (0..4).for_each(|_| self.insert(' ')),
                c if c.is_control() => {}
                c => self.insert(c),
            }
        }
    }

    fn previous(&self) -> Option<usize> {
        self.text[..self.cursor].char_indices().next_back().map(|(at, _)| at)
    }

    fn next(&self) -> Option<usize> {
        self.text[self.cursor..]
            .chars()
            .next()
            .map(|c| self.cursor + c.len_utf8())
    }

    fn backspace(&mut self) {
        if let Some(at) = self.previous() {
            self.text.replace_range(at..self.cursor, "");
            self.cursor = at;
        }
    }

    fn delete(&mut self) {
        if let Some(end) = self.next() {
            self.text.replace_range(self.cursor..end, "");
        }
    }

    fn left(&mut self) {
        if let Some(at) = self.previous() {
            self.cursor = at;
        }
    }

    fn right(&mut self) {
        if let Some(at) = self.next() {
            self.cursor = at;
        }
    }

    /// Where the cursor's line starts.
    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)
    }

    fn home(&mut self) {
        self.cursor = self.line_start();
    }

    fn end(&mut self) {
        self.cursor = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |at| self.cursor + at);
    }

    /// Removes the text from the start of the cursor's line to the cursor.
    fn kill_to_start(&mut self) {
        let start = self.line_start();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }
}

/// What a key in the input row asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// Nothing, or an edit of the line.
    None,
    /// Enter: send the line.
    Submit(String),
    /// Ctrl-C at an empty line.
    Interrupt,
}

/// Applies `event` to `line`.
///
/// Enter sends; Alt-Enter and Ctrl-J insert a newline; Ctrl-C clears a line
/// that has text and interrupts at an empty one; Backspace, Delete, the
/// left and right arrows, Home and End (Ctrl-A, Ctrl-E) and Ctrl-U edit as
/// at the prompt. A paste goes in as typed. Other keys do nothing: there is
/// no history here, and no way to edit what was already sent.
pub(crate) fn apply(event: &Event, line: &mut LineBuffer) -> Action {
    let key = match event {
        Event::Paste(text) => {
            line.insert_str(text);
            return Action::None;
        }
        Event::Key(key) if key.kind != KeyEventKind::Release => key,
        _ => return Action::None,
    };
    let KeyEvent { code, modifiers, .. } = *key;
    let control = modifiers.contains(KeyModifiers::CONTROL);
    let alt = modifiers.contains(KeyModifiers::ALT);
    match code {
        KeyCode::Enter if alt => line.insert('\n'),
        KeyCode::Char('j') if control => line.insert('\n'),
        KeyCode::Enter => return Action::Submit(line.take()),
        KeyCode::Char('c') if control => {
            if line.text().is_empty() {
                return Action::Interrupt;
            }
            line.take();
        }
        KeyCode::Char('a') if control => line.home(),
        KeyCode::Char('e') if control => line.end(),
        KeyCode::Char('u') if control => line.kill_to_start(),
        KeyCode::Char(c) if !control && !alt => line.insert(c),
        KeyCode::Backspace => line.backspace(),
        KeyCode::Delete => line.delete(),
        KeyCode::Left => line.left(),
        KeyCode::Right => line.right(),
        KeyCode::Home => line.home(),
        KeyCode::End => line.end(),
        _ => {}
    }
    Action::None
}

/// What a key typed before a question opened still does to the input row.
///
/// The key was typed for the row and read by nobody yet. Text (characters
/// and pastes) goes into `line`, so nothing typed is lost; every other key
/// is dropped: an Enter typed then sends nothing, and no key edits or
/// answers anything. Whether the key was Ctrl-C, which the question takes
/// as its interrupt.
pub(crate) fn apply_typed_ahead(event: &Event, line: Option<&mut LineBuffer>) -> bool {
    match event {
        Event::Paste(text) => {
            if let Some(line) = line {
                line.insert_str(text);
            }
            false
        }
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            let control = key.modifiers.contains(KeyModifiers::CONTROL);
            let alt = key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                KeyCode::Char('c') if control => true,
                KeyCode::Char(c) if !control && !alt => {
                    if let Some(line) = line {
                        line.insert(c);
                    }
                    false
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The input row of a running turn, and the thread that reads its keys.
pub(crate) struct TurnRow {
    block: Arc<StatusBlock>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl TurnRow {
    /// Opens the row with `prompt` and `text` and starts reading keys into
    /// it. `None` when raw mode cannot be entered: there is no row then.
    pub(crate) fn start(block: Arc<StatusBlock>, prompt: &str, text: &str, sink: TurnSink) -> Option<Self> {
        enable_raw().ok()?;
        block.begin_input(prompt, text, PASTE_ON);
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (block, stop) = (Arc::clone(&block), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("aw-turn-input".to_string())
                .spawn(move || read_keys(&block, &sink, &stop))
        };
        let mut row = Self {
            block,
            stop,
            reader: reader.ok(),
        };
        if row.reader.is_none() {
            // No thread to read keys: no row.
            row.finish();
            return None;
        }
        Some(row)
    }

    /// Stops the reader, closes the row and leaves raw mode; returns the
    /// text that was not sent.
    fn finish(&mut self) -> String {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let (text, asking) = self.block.end_input(PASTE_OFF);
        // A question that still reads keys keeps raw mode until it ends.
        if !asking {
            let _ = disable_raw();
        }
        // A question can outlive the turn on a forced exit. Keep the reset
        // flag until raw mode actually ends, so reset_terminal restores it.
        text
    }
}

impl TurnInput for TurnRow {
    fn stop(mut self: Box<Self>) -> String {
        self.finish()
    }
}

impl Drop for TurnRow {
    fn drop(&mut self) {
        if !self.stop.load(Ordering::SeqCst) {
            self.finish();
        }
    }
}

/// Reads keys into the row until `stop`, sending what the user does to
/// `sink` with no lock held. Keys are read only while the row is shown, so
/// a question gets its own; when stopped, keys already read are applied
/// too, so nothing typed is lost.
fn read_keys(block: &StatusBlock, sink: &TurnSink, stop: &AtomicBool) {
    loop {
        let stopping = stop.load(Ordering::SeqCst);
        let action = {
            let gate = block.key_gate();
            if !block.takes_keys() {
                if stopping {
                    return;
                }
                drop(gate);
                std::thread::sleep(POLL / 2);
                continue;
            }
            let wait = if stopping { Duration::ZERO } else { POLL };
            match crate::keys::ready(wait) {
                // A question that began during the poll waits for the gate;
                // the key is its own, so leave it unread.
                Ok(true) if !block.takes_keys() => continue,
                Ok(true) => match event::read() {
                    Ok(event) => block.edit_input(|line| apply(&event, line)),
                    Err(_) => return,
                },
                Ok(false) if stopping => return,
                Ok(false) => continue,
                Err(error) => {
                    drop(gate);
                    if crate::keys::failed(&error) == TerminalError::Closed {
                        sink.closed();
                    }
                    return;
                }
            }
        };
        match action {
            Some(Action::Submit(line)) => sink.submit(line),
            // Stopping is the turn's end: Ctrl-C then has nothing to stop.
            Some(Action::Interrupt) if !stopping => sink.interrupt(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn typed(text: &str) -> LineBuffer {
        let mut line = LineBuffer::default();
        for c in text.chars() {
            apply(&key(KeyCode::Char(c), KeyModifiers::NONE), &mut line);
        }
        line
    }

    #[test]
    fn keys_typed_before_a_question_only_add_text_to_the_row() {
        let mut line = typed("so");
        for event in [
            key(KeyCode::Char('y'), KeyModifiers::NONE),
            key(KeyCode::Enter, KeyModifiers::NONE),
            key(KeyCode::Backspace, KeyModifiers::NONE),
            key(KeyCode::Char('u'), KeyModifiers::CONTROL),
            key(KeyCode::Char('a'), KeyModifiers::ALT),
            Event::Paste("es".into()),
        ] {
            assert!(!apply_typed_ahead(&event, Some(&mut line)));
        }
        assert_eq!(line.text(), "soyes", "Enter sends nothing and no key edits");
        // Without a row the keys are dropped; Ctrl-C is the question's.
        assert!(!apply_typed_ahead(&key(KeyCode::Char('y'), KeyModifiers::NONE), None));
        assert!(apply_typed_ahead(
            &key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(&mut line)
        ));
        assert_eq!(line.text(), "soyes");
    }

    #[test]
    fn enter_sends_the_line_and_clears_it() {
        let mut line = typed("run the tests");
        assert_eq!(
            apply(&key(KeyCode::Enter, KeyModifiers::NONE), &mut line),
            Action::Submit("run the tests".into())
        );
        assert_eq!(line.text(), "");
    }

    #[test]
    fn alt_enter_and_ctrl_j_insert_a_newline() {
        let mut line = typed("a");
        apply(&key(KeyCode::Enter, KeyModifiers::ALT), &mut line);
        apply(&key(KeyCode::Char('b'), KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Char('j'), KeyModifiers::CONTROL), &mut line);
        assert_eq!(line.text(), "a\nb\n");
    }

    #[test]
    fn ctrl_c_clears_text_then_interrupts() {
        let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let mut line = typed("half a thought");
        assert_eq!(apply(&ctrl_c, &mut line), Action::None, "text: cleared, nothing stops");
        assert_eq!(line.text(), "");
        assert_eq!(apply(&ctrl_c, &mut line), Action::Interrupt, "empty: interrupts");
    }

    #[test]
    fn editing_keys_move_and_delete_by_character() {
        let mut line = typed("héllo");
        apply(&key(KeyCode::Left, KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Left, KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Backspace, KeyModifiers::NONE), &mut line);
        assert_eq!(line.text(), "hélo");
        apply(&key(KeyCode::Delete, KeyModifiers::NONE), &mut line);
        assert_eq!(line.text(), "héo");
        apply(&key(KeyCode::Home, KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Char('>'), KeyModifiers::NONE), &mut line);
        assert_eq!(line.text(), ">héo");
        apply(&key(KeyCode::Char('e'), KeyModifiers::CONTROL), &mut line);
        apply(&key(KeyCode::Right, KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Char('!'), KeyModifiers::NONE), &mut line);
        assert_eq!(line.text(), ">héo!");
        apply(&key(KeyCode::Char('u'), KeyModifiers::CONTROL), &mut line);
        assert_eq!(line.text(), "");
        assert_eq!(line.cursor(), 0);
        apply(&key(KeyCode::Backspace, KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Left, KeyModifiers::NONE), &mut line);
        assert_eq!(line.text(), "", "nothing to delete at the start");
    }

    #[test]
    fn home_and_ctrl_u_work_on_the_cursors_line() {
        let mut line = LineBuffer::new("first\nsecond");
        apply(&key(KeyCode::Char('a'), KeyModifiers::CONTROL), &mut line);
        assert_eq!(line.cursor(), "first\n".len());
        apply(&key(KeyCode::End, KeyModifiers::NONE), &mut line);
        apply(&key(KeyCode::Char('u'), KeyModifiers::CONTROL), &mut line);
        assert_eq!(line.text(), "first\n");
    }

    #[test]
    fn a_paste_goes_in_as_typed_and_other_keys_do_nothing() {
        let mut line = LineBuffer::new("x");
        apply(&Event::Paste("a\r\nb\tc\x1b[31m".into()), &mut line);
        assert_eq!(line.text(), "xa\nb    c[31m", "line endings kept, controls dropped");
        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Esc, KeyCode::Tab] {
            assert_eq!(apply(&key(code, KeyModifiers::NONE), &mut line), Action::None);
        }
        apply(&key(KeyCode::Char('d'), KeyModifiers::CONTROL), &mut line);
        apply(&key(KeyCode::Char('x'), KeyModifiers::ALT), &mut line);
        assert_eq!(line.text(), "xa\nb    c[31m");
    }
}
