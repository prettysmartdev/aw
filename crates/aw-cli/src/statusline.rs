//! Status lines on the terminal: drawn under the input while the user types
//! and under the last line written during a turn.
//!
//! The engine decides which lines there are; this module only draws them.
//! While the line editor reads, the lines are part of its hint, so it
//! redraws them with the input. Otherwise they are drawn below the cursor:
//! each write erases them, writes its text and draws them again in the same
//! burst, and changes to the lines are drawn at most every
//! [`REDRAW_INTERVAL`], however often they come. Every write to the screen
//! happens while the block's lock is held, so writes from the redraw thread
//! and the session never interleave.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use aw_command::{OutputStyle, StatusColor, StatusLine, TerminalStream};
use unicode_width::UnicodeWidthChar;

/// The least time between two drawings of changed lines.
pub(crate) const REDRAW_INTERVAL: Duration = Duration::from_millis(50);

/// Erases from the cursor to the end of the screen.
const ERASE_BELOW: &str = "\x1b[J";

/// The status lines, and where they are on the screen.
pub(crate) struct StatusBlock {
    style: OutputStyle,
    /// Whether standard output is the same kind of terminal as standard
    /// error, so writing to it moves the cursor over the lines.
    output_terminal: bool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    lines: Vec<StatusLine>,
    /// How many lines are drawn below the cursor's line.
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
}

impl StatusBlock {
    /// A block drawn on standard error with `style`; it draws nothing when
    /// standard error is not a terminal.
    pub(crate) fn new(style: OutputStyle, output_terminal: bool) -> Arc<Self> {
        Arc::new(Self {
            style,
            output_terminal,
            state: Mutex::new(State::default()),
        })
    }

    /// Holds hooks' writes to stderr, such as a tool call's spinner, while
    /// aw itself asks the user something; `false` lets them through again.
    pub(crate) fn hold(&self, held: bool) {
        self.lock().held = held;
    }

    /// Whether hooks' writes to stderr are held.
    pub(crate) fn held(&self) -> bool {
        self.lock().held
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn columns() -> usize {
        crossterm::terminal::size().map_or(80, |(columns, _)| usize::from(columns))
    }

    /// Shows `lines` in place of the lines shown before.
    pub(crate) fn set(self: &Arc<Self>, lines: Vec<StatusLine>) {
        if !self.style.terminal {
            return;
        }
        let mut state = self.lock();
        state.lines = lines;
        if state.reading || state.pending {
            return;
        }
        let wait = state
            .last_draw
            .map_or(Duration::ZERO, |last| REDRAW_INTERVAL.saturating_sub(last.elapsed()));
        if wait.is_zero() {
            let text = format!("{}{}", erase(&mut state), self.redraw(&mut state, Self::columns()));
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
                    let text = format!("{}{}", erase(&mut state), block.redraw(&mut state, Self::columns()));
                    write_stderr(&text);
                }
            });
        if spawned.is_err() {
            self.lock().pending = false;
        }
    }

    /// Writes `text` to `stream`, keeping the lines under it.
    pub(crate) fn write(&self, stream: TerminalStream, text: &str) -> io::Result<()> {
        let on_screen = match stream {
            TerminalStream::Output => self.output_terminal,
            TerminalStream::Status => true,
        };
        if !self.style.terminal || !on_screen {
            return write_to(stream, text);
        }
        let columns = Self::columns();
        let mut state = self.lock();
        let erase = erase(&mut state);
        state.column = advance(state.column, text, columns);
        let draw = if state.reading {
            String::new()
        } else {
            self.redraw(&mut state, columns)
        };
        match stream {
            TerminalStream::Status => write_to(stream, &format!("{erase}{text}{draw}")),
            TerminalStream::Output => {
                write_stderr(erase);
                write_to(stream, text)?;
                write_stderr(&draw);
                Ok(())
            }
        }
    }

    /// Hands the screen to the line editor: erases the lines, which the
    /// editor shows in its hint from now on.
    pub(crate) fn begin_read(&self) {
        let mut state = self.lock();
        state.reading = true;
        let erase = erase(&mut state);
        write_stderr(erase);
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
        let text = format!("{ERASE_BELOW}{}", self.redraw(&mut state, Self::columns()));
        write_stderr(&text);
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
        let width = Self::columns().saturating_sub(1);
        Some(
            state
                .lines
                .iter()
                .map(|line| format!("\n{}", render(line, self.style, width)))
                .collect(),
        )
    }

    /// The text that draws the lines below the cursor and puts the cursor
    /// back, and the state after it.
    fn redraw(&self, state: &mut State, columns: usize) -> String {
        state.last_draw = Some(Instant::now());
        let text = draw(&state.lines, self.style, columns, state.column);
        state.drawn = state.lines.len();
        text
    }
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
pub(crate) fn draw(lines: &[StatusLine], style: OutputStyle, columns: usize, column: usize) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let width = columns.saturating_sub(1);
    let mut out = String::new();
    for line in lines {
        out.push_str("\n\r\x1b[2K");
        out.push_str(&render(line, style, width));
    }
    out.push_str(&format!("\x1b[{}A\r", lines.len()));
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
/// no room and long lines wrap.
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
            c => column += c.width().unwrap_or(0),
        }
    }
    if columns > 0 && column >= columns {
        column % columns
    } else {
        column
    }
}

#[cfg(test)]
mod tests {
    use aw_command::StatusSpan;

    use super::*;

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
    }

    #[test]
    fn writes_keep_the_lines_below_them() {
        let block = StatusBlock::new(style(false, true), true);
        let mut state = block.lock();
        state.lines = vec![usage()];
        state.column = 2;
        let first = block.redraw(&mut state, 80);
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
}
