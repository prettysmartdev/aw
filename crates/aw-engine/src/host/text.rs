//! What text from a hook may reach the user's terminal.
//!
//! Hooks write styled text through `aw:host/terminal` and log messages the
//! frontend shows. Control characters and escape sequences in either could
//! move the cursor, clear the screen, rewrite earlier lines, set the
//! window title, make links or talk to the terminal itself, so the host
//! keeps only what styles text in place.

/// What a piece of text may keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// Text written with `aw:host/terminal`: newlines, tabs, Select Graphic
    /// Rendition sequences (`ESC [ … m`: colour, bold, dim, reset) and the
    /// one way to redraw the cursor's own line, a carriage return and
    /// `ESC [ 2K`, which spinners use.
    Styled,
    /// Text the frontend styles itself, such as a log message: newlines and
    /// tabs only.
    Plain,
}

const ESC: char = '\u{1b}';

/// Cuts `text` to at most `max` bytes, at a character boundary, and marks
/// the cut with `…`; text that fits is left as it is.
pub(crate) fn cut(text: &mut String, max: usize) {
    const MARK: &str = "…";
    if text.len() <= max {
        return;
    }
    let mut end = max.saturating_sub(MARK.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    if max >= MARK.len() {
        text.push_str(MARK);
    }
    text.shrink_to_fit();
}

/// `text` without the control characters and escape sequences `keep` does
/// not allow. A sequence that is not allowed is removed whole, so none of
/// its bytes reach the terminal as text either.
pub(crate) fn sanitize(text: &str, keep: Keep) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\r' if keep == Keep::Styled => out.push(c),
            ESC => match chars.peek() {
                Some('[') => {
                    chars.next();
                    let mut body = String::new();
                    let mut end = None;
                    for c in chars.by_ref() {
                        // A CSI sequence ends with a byte from `@` to `~`;
                        // parameters and intermediates come before it.
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            end = Some(c);
                            break;
                        }
                        if !('\u{20}'..='\u{3f}').contains(&c) {
                            break;
                        }
                        body.push(c);
                    }
                    let allowed = match end {
                        Some('m') => {
                            body.chars().all(|c| c.is_ascii_digit() || c == ';' || c == ':') && !conceals(&body)
                        }
                        Some('K') => body == "2",
                        _ => false,
                    };
                    if keep == Keep::Styled && allowed {
                        out.push(ESC);
                        out.push('[');
                        out.push_str(&body);
                        out.extend(end);
                    }
                }
                // OSC, DCS, SOS, PM and APC strings run to a string
                // terminator (`ESC \`) or, for OSC, a bell.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == ESC && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // Any other escape is two characters, such as `ESC 7`
                // (save the cursor) or `ESC c` (reset the terminal).
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            // Other controls, and the format characters that reorder or
            // hide the text around them (bidirectional, zero-width). The
            // two joiners stay: emoji sequences and some scripts need them.
            c if aw_data::is_hidden(c) && !matches!(c, '\u{200c}' | '\u{200d}') => {}
            c => out.push(c),
        }
    }
    out
}

/// Whether the SGR parameters `body` hide text (`8`, conceal). An `8` that
/// is a colour's argument (`38;5;8`, `48;2;8;8;8`) is not one.
fn conceals(body: &str) -> bool {
    let mut params = body.split(';');
    while let Some(param) = params.next() {
        match param {
            "8" => return true,
            "38" | "48" | "58" => match params.next() {
                Some("5") => {
                    params.next();
                }
                Some("2") => {
                    params.nth(2);
                }
                Some("8") => return true,
                _ => {}
            },
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_keeps_whole_characters_within_the_bound_and_is_marked() {
        let mut short = "fits".to_string();
        cut(&mut short, 4);
        assert_eq!(short, "fits");
        for max in 3..20 {
            let mut text = "é".repeat(40);
            cut(&mut text, max);
            assert!(text.len() <= max, "{max}: {}", text.len());
            assert!(text.len() + 2 > max, "{max}: only a partial character is lost");
            assert!(text.ends_with('…') && text.trim_end_matches('…').chars().all(|c| c == 'é'));
        }
        let mut tiny = "abcdef".to_string();
        cut(&mut tiny, 2);
        assert_eq!(tiny, "", "no room for the mark");
    }

    #[test]
    fn styling_and_line_redraws_stay() {
        for kept in [
            "plain text\n\ttabbed",
            "\u{1b}[1m›\u{1b}[0m ",
            "\u{1b}[36m/help\u{1b}[0m  lists commands\n",
            "\u{1b}[38;5;208morange\u{1b}[38:2::1:2:3mtrue\u{1b}[m",
            "\r\u{1b}[2K● read_file  ⠙",
            "café ✓ 中文",
        ] {
            assert_eq!(sanitize(kept, Keep::Styled), kept);
        }
    }

    #[test]
    fn text_cannot_be_hidden_or_reordered() {
        let cases = [
            ("a\u{1b}[8mhidden\u{1b}[0m", "ahidden\u{1b}[0m"),
            ("a\u{1b}[1;8mhidden", "ahidden"),
            ("a\u{1b}[38;8mhidden", "ahidden"),
            ("\u{1b}[38;5;8mgrey", "\u{1b}[38;5;8mgrey"),
            ("\u{1b}[48;2;8;8;8mdark", "\u{1b}[48;2;8;8;8mdark"),
            ("abc\u{202e}cba\u{202c}", "abccba"),
            ("a\u{2066}b\u{2069}\u{200b}\u{200f}c", "abc"),
            ("👩\u{200d}💻", "👩\u{200d}💻"),
        ];
        for (text, kept) in cases {
            assert_eq!(sanitize(text, Keep::Styled), kept, "{text:?}");
        }
    }

    #[test]
    fn every_other_control_is_removed() {
        let cases = [
            ("\u{1b}[2Jcleared", "cleared"),
            ("\u{1b}[1Aup\u{1b}[10;3Hmoved", "upmoved"),
            ("\u{1b}[Kerase\u{1b}[1K", "erase"),
            ("\u{1b}]0;owned title\u{7}text", "text"),
            ("\u{1b}]8;;https://evil.example\u{1b}\\link\u{1b}]8;;\u{1b}\\", "link"),
            ("\u{1b}Pq#0;2;0;0;0\u{1b}\\after", "after"),
            ("\u{1b}7saved\u{1b}8\u{1b}c", "saved"),
            ("bell\u{7} back\u{8}space\u{7f}", "bell backspace"),
            ("\u{9b}31mC1 CSI\u{85}", "31mC1 CSI"),
            ("\u{1b}[?1049h\u{1b}[?25l", ""),
            ("\u{1b}[31\u{7}m", "m"),
            ("trailing\u{1b}", "trailing"),
            ("\u{1b}[", ""),
        ];
        for (text, expected) in cases {
            assert_eq!(sanitize(text, Keep::Styled), expected, "{text:?}");
        }
    }

    #[test]
    fn plain_text_keeps_no_escapes_at_all() {
        assert_eq!(
            sanitize("\u{1b}[31mred\u{1b}[0m\r\u{1b}[2Kover\nnext\tcol", Keep::Plain),
            "redover\nnext\tcol"
        );
    }
}
