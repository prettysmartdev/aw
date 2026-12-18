//! Showing text from a file or a component without letting it act on the
//! terminal.

/// Whether `c` can change how a terminal shows the text around it: a
/// control character (escape sequences start with one), a bidirectional or
/// zero-width format character, a line or paragraph separator, or a tag
/// character. A tab is not: it only moves to the next column.
pub fn is_hidden(c: char) -> bool {
    (c.is_control() && c != '\t')
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

/// Whether `text` holds a character [`is_hidden`] names.
pub fn has_hidden(text: &str) -> bool {
    text.chars().any(is_hidden)
}

/// One line of `text` with every character [`is_hidden`] names written as
/// its escape (`\u{1b}`), so that what a user is asked to approve is what
/// is there: no sequence moves the cursor, recolours, reorders or hides it.
/// Line breaks are escaped too; split the text first to keep them.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden(c) {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// [`visible`] for text of several lines: each line is escaped and the
/// line feeds between them are kept.
pub fn visible_lines(text: &str) -> String {
    text.split('\n').map(visible).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_unchanged() {
        for text in ["", "fs /home/me/src (read-write)", "tab\there", "naïve ▲ 日本"] {
            assert_eq!(visible(text), text);
            assert!(!has_hidden(text));
        }
    }

    #[test]
    fn controls_and_format_characters_are_written_out() {
        let cases = [
            ("a\u{1b}[2Jb", "a\\u{1b}[2Jb"),
            ("a\u{9b}31mb", "a\\u{9b}31mb"),
            ("a\rb", "a\\u{d}b"),
            ("a\nb", "a\\u{a}b"),
            ("a\u{202e}b", "a\\u{202e}b"),
            ("a\u{2066}b\u{2069}", "a\\u{2066}b\\u{2069}"),
            ("a\u{200b}b", "a\\u{200b}b"),
            ("a\u{2028}b", "a\\u{2028}b"),
            ("a\u{7}b", "a\\u{7}b"),
            ("a\u{e0041}b", "a\\u{e0041}b"),
        ];
        for (text, expected) in cases {
            assert_eq!(visible(text), expected);
            assert!(has_hidden(text));
        }
    }

    #[test]
    fn lines_keep_their_breaks() {
        assert_eq!(visible_lines("+a\u{1b}[1A\n-b\r\n"), "+a\\u{1b}[1A\n-b\\u{d}\n");
    }
}
