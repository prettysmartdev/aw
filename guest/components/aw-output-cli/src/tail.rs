//! A bounded tail of display lines from a call's two output streams.

use std::collections::VecDeque;

use aw::{OutputStream, ToolOutput};

use crate::style::Style;

/// A tool can send one unterminated line across many progress items.
const MAX_LINE_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub struct Tail {
    lines: VecDeque<Line>,
}

struct Line {
    stream: OutputStream,
    text: String,
    ended: bool,
    overwrite: bool,
    cut: bool,
}

impl Tail {
    pub fn push(&mut self, chunk: ToolOutput, limit: usize) {
        if limit == 0 {
            return;
        }
        let mut current = self
            .lines
            .iter()
            .rposition(|line| line.stream == chunk.stream && !line.ended);
        for part in chunk.text.split_inclusive(['\r', '\n']) {
            let end = part.as_bytes().last().copied();
            let text = part.strip_suffix(['\r', '\n']).unwrap_or(part);
            let index = match current {
                Some(index) => index,
                None => {
                    if self.lines.len() == limit {
                        self.lines.pop_front();
                    }
                    self.lines.push_back(Line {
                        stream: chunk.stream,
                        text: String::new(),
                        ended: false,
                        overwrite: false,
                        cut: false,
                    });
                    self.lines.len() - 1
                }
            };
            let line = &mut self.lines[index];
            if !text.is_empty() {
                if line.overwrite {
                    line.text.clear();
                    line.cut = false;
                }
                if !line.cut {
                    let room = MAX_LINE_BYTES - line.text.len();
                    let bytes = text.floor_char_boundary(room.min(text.len()));
                    line.text.push_str(&text[..bytes]);
                    line.cut = bytes < text.len();
                }
            }
            // A CR moves the cursor. Only later text overwrites the line,
            // so a CR immediately before LF keeps the line, even across items.
            line.overwrite = end == Some(b'\r');
            line.ended = end == Some(b'\n');
            current = (!line.ended).then_some(index);
        }
    }

    /// The lines to draw, each cut to `width` columns with an ellipsis, so
    /// that one long line of output takes one row.
    pub fn render(&self, style: Style, width: Option<usize>) -> Vec<String> {
        let room = width.map(|width| width.saturating_sub(style.gutter().chars().count() + 1).max(1));
        self.lines
            .iter()
            .map(|line| {
                let mut text = plain(&line.text);
                let mut cut = line.cut;
                if let Some(room) = room
                    && let Some((end, _)) = text.char_indices().nth(room)
                {
                    let end = text[..end].char_indices().next_back().map_or(0, |(index, _)| index);
                    text.truncate(end);
                    cut = true;
                }
                if cut {
                    text.push_str(style.ellipsis());
                }
                let text = match line.stream {
                    OutputStream::Stderr => style.warning(&text),
                    _ => style.dim(&text),
                };
                format!("{}{text}", style.gutter())
            })
            .collect()
    }
}

/// Keep live text plain so the hook controls its colour and layout. The
/// terminal host still sanitizes the rendered output at the boundary.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let escape = match c {
            '\x1b' => chars.next_if(|c| c.is_ascii_graphic()),
            '\u{9b}' => Some('['),
            '\u{9d}' => Some(']'),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => Some('P'),
            '\t' => {
                out.push_str("    ");
                None
            }
            c => {
                if !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}') {
                    out.push(c);
                }
                None
            }
        };
        match escape {
            Some('[') => {
                while chars.next_if(|c| ('\x20'..='\x3f').contains(c)).is_some() {}
                chars.next_if(|c| ('\x40'..='\x7e').contains(c));
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next() {
                    if matches!(c, '\x07' | '\u{9c}') || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Style = Style {
        color: false,
        unicode: true,
    };

    #[test]
    fn keeps_the_last_lines_and_colours_each_stream() {
        let mut tail = Tail::default();
        tail.push(ToolOutput::new(OutputStream::Stdout, "one\ntwo\n"), 2);
        tail.push(ToolOutput::new(OutputStream::Stderr, "warning\n"), 2);
        assert_eq!(
            tail.render(Style { color: true, ..PLAIN }, None),
            ["  │ \x1b[2mtwo\x1b[0m", "  │ \x1b[33mwarning\x1b[0m"]
        );
        assert_eq!(
            tail.render(
                Style {
                    unicode: false,
                    ..PLAIN
                },
                None
            ),
            ["  | two", "  | warning"]
        );
    }

    #[test]
    fn each_line_is_cut_to_the_width_with_an_ellipsis() {
        let mut tail = Tail::default();
        tail.push(ToolOutput::new(OutputStream::Stdout, "0123456789\nshort\n"), 2);
        assert_eq!(tail.render(PLAIN, Some(10)), ["  │ 0123…", "  │ short"]);
        assert_eq!(tail.render(PLAIN, Some(11)), ["  │ 01234…", "  │ short"]);
        assert_eq!(tail.render(PLAIN, Some(15)), ["  │ 0123456789", "  │ short"]);
    }

    #[test]
    fn return_replaces_the_line_even_across_items_and_interleaved_pipes() {
        let mut tail = Tail::default();
        for (stream, text) in [
            (OutputStream::Stdout, "before\n15%\r30%\r"),
            (OutputStream::Stderr, "warning\r"),
            (OutputStream::Stdout, "done"),
            (OutputStream::Stderr, "\n"),
            (OutputStream::Stdout, "!\nlast"),
        ] {
            tail.push(ToolOutput::new(stream, text), 5);
        }
        assert_eq!(
            tail.render(PLAIN, None),
            ["  │ before", "  │ done!", "  │ warning", "  │ last"]
        );
    }

    #[test]
    fn output_is_plain_and_unterminated_lines_are_bounded() {
        let mut tail = Tail::default();
        tail.push(ToolOutput::new(OutputStream::Stderr, "\x1b[32mnoise\x1b[0m\n"), 2);
        for _ in 0..3 {
            tail.push(
                ToolOutput::new(OutputStream::Stdout, "界".repeat(MAX_LINE_BYTES / 3)),
                2,
            );
        }
        let lines = tail.render(PLAIN, None);
        assert_eq!(lines[0], "  │ noise");
        assert_eq!(lines[1], format!("  │ {}…", "界".repeat(MAX_LINE_BYTES / 3)));
        tail.push(ToolOutput::new(OutputStream::Stdout, "\rdone"), 2);
        assert_eq!(tail.render(PLAIN, None), ["  │ noise", "  │ done"]);
    }
}
