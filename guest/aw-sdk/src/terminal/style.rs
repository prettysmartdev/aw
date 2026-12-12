//! Styling for text written to the terminal.
//!
//! The host keeps only SGR styling (`ESC [ … m`), carriage returns and
//! erase-line (`ESC [ 2K`) in what a hook writes, and removes every other
//! escape sequence. [`Style`] writes nothing else, so what it styles is
//! shown as styled.

/// One SGR rendition: an attribute or a foreground colour. Give a `match`
/// on it a `_` arm: later versions add renditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Sgr {
    Bold,
    Dim,
    Italic,
    Underline,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
}

impl Sgr {
    /// The escape sequence that starts the rendition.
    fn escape(self) -> &'static str {
        match self {
            Sgr::Bold => "\x1b[1m",
            Sgr::Dim => "\x1b[2m",
            Sgr::Italic => "\x1b[3m",
            Sgr::Underline => "\x1b[4m",
            Sgr::Red => "\x1b[31m",
            Sgr::Green => "\x1b[32m",
            Sgr::Yellow => "\x1b[33m",
            Sgr::Blue => "\x1b[34m",
            Sgr::Magenta => "\x1b[35m",
            Sgr::Cyan => "\x1b[36m",
        }
    }
}

/// The sequence that ends every rendition.
const RESET: &str = "\x1b[0m";

/// Moves the cursor to the start of its line and erases the line: the one
/// redraw the host keeps, for spinners and lines that update in place.
pub const CLEAR_LINE: &str = "\r\x1b[2K";

/// How to style text for one stream: with SGR escapes when the stream shows
/// colour, as plain text otherwise.
///
/// ```
/// use aw::terminal::{Sgr, Style};
///
/// let rich = Style::new(true);
/// assert_eq!(rich.bold("hi"), "\x1b[1mhi\x1b[0m");
/// assert_eq!(rich.paint(Sgr::Yellow, "careful"), "\x1b[33mcareful\x1b[0m");
/// assert_eq!(Style::new(false).bold("hi"), "hi");
/// ```
///
/// Pick it from what the stream supports, `Style::from(aw::terminal::info().output)`
/// for [`write`](super::write) and `.status` for [`write_status`](super::write_status).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    color: bool,
}

impl Style {
    /// A style that colours text when `color` is true. `Style::default()`
    /// styles nothing.
    pub const fn new(color: bool) -> Self {
        Self { color }
    }

    /// Whether this style colours text.
    pub const fn color(self) -> bool {
        self.color
    }

    /// `text` in `sgr`, followed by a reset; `text` unchanged without colour
    /// or when it is empty.
    pub fn paint(self, sgr: Sgr, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("{}{text}{RESET}", sgr.escape())
        } else {
            text.to_string()
        }
    }

    /// The escape that starts `sgr`, for text styled across several writes;
    /// empty without colour. End it with [`Style::reset`].
    pub fn start(self, sgr: Sgr) -> &'static str {
        if self.color { sgr.escape() } else { "" }
    }

    /// The escape that ends every rendition; empty without colour.
    pub fn reset(self) -> &'static str {
        if self.color { RESET } else { "" }
    }

    /// `text` in bold.
    pub fn bold(self, text: &str) -> String {
        self.paint(Sgr::Bold, text)
    }

    /// `text` dimmed, for secondary detail.
    pub fn dim(self, text: &str) -> String {
        self.paint(Sgr::Dim, text)
    }

    /// `text` in red, for errors and denials.
    pub fn red(self, text: &str) -> String {
        self.paint(Sgr::Red, text)
    }

    /// `text` in green, for success.
    pub fn green(self, text: &str) -> String {
        self.paint(Sgr::Green, text)
    }

    /// `text` in yellow, for warnings.
    pub fn yellow(self, text: &str) -> String {
        self.paint(Sgr::Yellow, text)
    }

    /// `text` in cyan, for names.
    pub fn cyan(self, text: &str) -> String {
        self.paint(Sgr::Cyan, text)
    }
}

impl From<super::StreamInfo> for Style {
    fn from(stream: super::StreamInfo) -> Self {
        Self::new(stream.color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the host keeps of terminal text: SGR, `\r` and erase-line.
    fn kept_by_the_host(text: &str) -> bool {
        let mut rest = text;
        while let Some(start) = rest.find('\x1b') {
            let after = &rest[start + 1..];
            let Some(body) = after.strip_prefix('[') else {
                return false;
            };
            let Some(end) = body.find(|c: char| !(c.is_ascii_digit() || c == ';')) else {
                return false;
            };
            match &body[end..end + 1] {
                "m" => {}
                "K" if &body[..end] == "2" => {}
                _ => return false,
            }
            rest = &body[end + 1..];
        }
        true
    }

    const EVERY: [Sgr; 10] = [
        Sgr::Bold,
        Sgr::Dim,
        Sgr::Italic,
        Sgr::Underline,
        Sgr::Red,
        Sgr::Green,
        Sgr::Yellow,
        Sgr::Blue,
        Sgr::Magenta,
        Sgr::Cyan,
    ];

    #[test]
    fn only_what_the_host_keeps_is_written() {
        let rich = Style::new(true);
        for sgr in EVERY {
            let text = rich.paint(sgr, "x");
            assert!(kept_by_the_host(&text), "{text:?}");
            assert!(kept_by_the_host(rich.start(sgr)));
        }
        assert!(kept_by_the_host(rich.reset()));
        assert!(kept_by_the_host(CLEAR_LINE));
        assert!(!kept_by_the_host("\x1b[2J"));
    }

    #[test]
    fn plain_styles_write_no_escapes() {
        let plain = Style::default();
        for sgr in EVERY {
            assert_eq!(plain.paint(sgr, "x"), "x");
            assert_eq!(plain.start(sgr), "");
        }
        assert_eq!(plain.reset(), "");
        assert_eq!(Style::new(true).cyan(""), "");
        assert_eq!(Style::new(true).green("ok"), "\x1b[32mok\x1b[0m");
    }
}
