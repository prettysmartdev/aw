//! Asking a [`Question`] at the terminal: a list of answers picked with the
//! arrow keys and Enter.

use std::io::{self, Write};

use aw_command::{AwError, Question};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::render::Painter;

/// What a key does to the picker.
enum Step {
    Move(usize),
    Pick,
    Interrupt,
}

/// Asks `question` on `stderr`, which must be a terminal, and returns the
/// index of the answer.
pub(crate) fn ask(painter: Painter, question: &Question, stderr: &mut impl Write) -> Result<usize, AwError> {
    let mut selected = question.default.min(question.options.len().saturating_sub(1));
    crossterm::terminal::enable_raw_mode().map_err(AwError::Terminal)?;
    let result = pick(painter, question, &mut selected, stderr);
    let restored = crossterm::terminal::disable_raw_mode();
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
fn pick(painter: Painter, question: &Question, selected: &mut usize, stderr: &mut impl Write) -> io::Result<bool> {
    let lines = question.options.len().max(1);
    let draw = |stderr: &mut dyn Write, selected: usize| {
        let text = painter.question(question, selected).join("\r\n");
        write!(stderr, "{text}\r\n")?;
        stderr.flush()
    };
    let clear = |stderr: &mut dyn Write| write!(stderr, "\x1b[{lines}A\r\x1b[J");
    // Keys typed before the question is shown are not its answer.
    if crate::console::drain_typed_ahead(None)? {
        return Ok(false);
    }
    draw(stderr, *selected)?;
    loop {
        let step = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let control = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('c') if control => Step::Interrupt,
                    KeyCode::Up | KeyCode::Char('k') => Step::Move(selected.saturating_sub(1)),
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => Step::Move((*selected + 1).min(lines - 1)),
                    KeyCode::Enter => Step::Pick,
                    _ => continue,
                }
            }
            _ => continue,
        };
        clear(stderr)?;
        match step {
            Step::Move(index) => {
                *selected = index;
                draw(stderr, index)?;
            }
            Step::Pick => return Ok(true),
            Step::Interrupt => return Ok(false),
        }
    }
}
