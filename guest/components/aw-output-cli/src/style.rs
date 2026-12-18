//! Colour and symbols, following what the terminal supports.

use aw::terminal::{self, Sgr};

pub use aw::terminal::CLEAR_LINE;

/// How to decorate text for one stream: colour through the SDK's
/// [`terminal::Style`], and symbols in Unicode or their ASCII fallbacks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub color: bool,
    pub unicode: bool,
}

impl Style {
    pub fn status(info: &terminal::Info) -> Self {
        Self {
            color: info.status.terminal && info.status.color,
            unicode: info.unicode,
        }
    }

    fn sgr(self) -> terminal::Style {
        terminal::Style::new(self.color)
    }

    pub fn bold(self, text: &str) -> String {
        self.sgr().bold(text)
    }

    pub fn dim(self, text: &str) -> String {
        self.sgr().dim(text)
    }

    pub fn red(self, text: &str) -> String {
        self.sgr().red(text)
    }

    pub fn green(self, text: &str) -> String {
        self.sgr().green(text)
    }

    pub fn cyan(self, text: &str) -> String {
        self.sgr().cyan(text)
    }

    pub fn warning(self, text: &str) -> String {
        self.sgr().yellow(text)
    }

    /// The escape that starts `sgr`, or nothing without colour.
    pub fn start(self, sgr: Sgr) -> &'static str {
        self.sgr().start(sgr)
    }

    /// The escape that ends every style, or nothing without colour.
    pub fn reset(self) -> &'static str {
        self.sgr().reset()
    }

    fn symbol(self, unicode: &'static str, ascii: &'static str) -> &'static str {
        if self.unicode { unicode } else { ascii }
    }

    /// Between the result status and the elapsed time.
    pub fn separator(self) -> &'static str {
        self.symbol(" · ", " - ")
    }

    pub fn tick(self) -> &'static str {
        self.symbol("✓", "+")
    }

    pub fn cross(self) -> &'static str {
        self.symbol("✗", "x")
    }

    /// The horizontal line of rules.
    pub fn rule(self) -> &'static str {
        self.symbol("─", "-")
    }

    pub fn gutter(self) -> &'static str {
        self.symbol("  │ ", "  | ")
    }

    pub fn ellipsis(self) -> &'static str {
        self.symbol("…", "~")
    }

    /// The spinner frame for `tick`, counting from 0.
    pub fn spinner(self, tick: usize) -> &'static str {
        const UNICODE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const ASCII: [&str; 4] = ["|", "/", "-", "\\"];
        if self.unicode {
            UNICODE[tick % UNICODE.len()]
        } else {
            ASCII[tick % ASCII.len()]
        }
    }
}

/// An error line in the standard shape: `error:` then the message.
pub fn error_line(style: Style, message: &str) -> String {
    format!("{} {message}\n", style.red(&style.bold("error:")))
}

/// A duration in seconds with one decimal.
pub fn seconds(millis: u64) -> String {
    format!("{}.{}s", millis / 1000, millis % 1000 / 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_styles_are_plain() {
        let plain = Style {
            color: false,
            unicode: false,
        };
        assert_eq!(plain.bold("x"), "x");
        assert_eq!(plain.tick(), "+");
        assert_eq!(error_line(plain, "boom"), "error: boom\n");
        let rich = Style {
            color: true,
            unicode: true,
        };
        assert_eq!(rich.green("ok"), "\x1b[32mok\x1b[0m");
        assert_eq!(rich.spinner(11), "⠙");
    }

    #[test]
    fn durations_have_one_decimal() {
        assert_eq!(seconds(120), "0.1s");
        assert_eq!(seconds(4250), "4.2s");
    }
}
