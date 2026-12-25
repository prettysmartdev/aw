//! Asking a [`Question`] at the terminal: a list of answers picked with the
//! arrow keys and Enter.

use std::io::{self, Write};

use aw_command::{AwError, Question};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::render::Painter;
use crate::statusline::advance;

/// What a key does to the picker.
enum Step {
    Move(usize),
    Pick,
    Interrupt,
}

/// Raw mode while a question is open. Dropped when the wait for the answer
/// is given up, it leaves the terminal as it was.
struct Raw {
    on: bool,
}

impl Raw {
    fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self { on: true })
    }

    fn leave(mut self) -> io::Result<()> {
        self.on = false;
        crossterm::terminal::disable_raw_mode()
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if self.on {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

/// Asks `question` on `stderr`, which must be a terminal, and returns the
/// index of the answer. The keys are read off the task, so aw can be ended
/// while the question waits.
pub(crate) async fn ask(painter: Painter, question: &Question, stderr: &mut impl Write) -> Result<usize, AwError> {
    let mut selected = question.default.min(question.options.len().saturating_sub(1));
    let raw = Raw::enter().map_err(AwError::Terminal)?;
    let result = pick(painter, question, &mut selected, stderr).await;
    let restored = raw.leave();
    let picked = result.map_err(AwError::Terminal)?;
    restored.map_err(AwError::Terminal)?;
    if !picked {
        return Err(AwError::Interrupted);
    }
    let _ = stderr.write_all(painter.answered(question, selected).as_bytes());
    Ok(selected)
}

/// Draws the picker and moves `selected` until Enter (true) or Ctrl-C
/// (false), then clears it.
async fn pick(
    painter: Painter,
    question: &Question,
    selected: &mut usize,
    stderr: &mut impl Write,
) -> io::Result<bool> {
    let last = question.options.len().saturating_sub(1);
    // Draws the question, and returns the rows it takes.
    let draw = |stderr: &mut dyn Write, selected: usize| -> io::Result<usize> {
        let columns = match crossterm::terminal::size() {
            Ok((columns, _)) if columns > 0 => usize::from(columns),
            _ => 80,
        };
        let lines = painter.question(question, selected, columns);
        write!(stderr, "{}\r\n", lines.join("\r\n"))?;
        stderr.flush()?;
        Ok(lines.iter().map(|line| rows(line, columns)).sum())
    };
    // Keys typed before the question is shown are not its answer.
    if crate::console::drain_typed_ahead(None)? {
        return Ok(false);
    }
    let mut drawn = draw(stderr, *selected)?;
    loop {
        let event = tokio::task::spawn_blocking(event::read)
            .await
            .map_err(io::Error::other)??;
        let step = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let control = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('c') if control => Step::Interrupt,
                    KeyCode::Up | KeyCode::Char('k') => Step::Move(selected.saturating_sub(1)),
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => Step::Move((*selected + 1).min(last)),
                    KeyCode::Enter => Step::Pick,
                    _ => continue,
                }
            }
            _ => continue,
        };
        write!(stderr, "\x1b[{drawn}A\r\x1b[J")?;
        match step {
            Step::Move(index) => {
                *selected = index;
                drawn = draw(stderr, index)?;
            }
            Step::Pick => return Ok(true),
            Step::Interrupt => return Ok(false),
        }
    }
}

/// The rows `line` takes on a terminal `columns` wide, where it wraps.
fn rows(line: &str, columns: usize) -> usize {
    advance(0, line, usize::MAX).div_ceil(columns.max(1)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_too_long_for_one_row_with_its_answers_stands_above_them() {
        let painter = Painter::new(aw_command::OutputStyle {
            terminal: true,
            color: false,
            unicode: true,
        });
        let question = Question {
            text: "Edit files".into(),
            options: ["Yes", "No"]
                .map(|label| aw_command::Answer {
                    label: label.into(),
                    note: None,
                })
                .into(),
            default: 0,
        };
        assert_eq!(
            painter.question(&question, 0, 19),
            ["? Edit files  › Yes", "                No"]
        );
        assert_eq!(
            painter.question(&question, 1, 18),
            ["? Edit files", "    Yes", "  › No"]
        );
    }

    #[test]
    fn a_line_wider_than_the_terminal_takes_the_rows_it_wraps_to() {
        assert_eq!(rows("", 10), 1);
        assert_eq!(rows("0123456789", 10), 1);
        assert_eq!(rows("0123456789a", 10), 2);
        assert_eq!(rows("\x1b[1m0123456789\x1b[0m", 10), 1, "styling takes no room");
    }
}
