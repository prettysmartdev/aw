//! Colour and symbols, following what the terminal supports.

/// How to decorate text for one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub color: bool,
    pub unicode: bool,
}

const RESET: &str = "\x1b[0m";

impl Style {
    fn paint(self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}{RESET}")
        } else {
            text.to_string()
        }
    }

    pub fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn red(self, text: &str) -> String {
        self.paint("31", text)
    }

    pub fn green(self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn cyan(self, text: &str) -> String {
        self.paint("36", text)
    }

    /// The escape that starts `code`, or nothing without colour.
    pub fn start(self, code: &str) -> String {
        if self.color {
            format!("\x1b[{code}m")
        } else {
            String::new()
        }
    }

    /// The escape that ends every style, or nothing without colour.
    pub fn reset(self) -> &'static str {
        if self.color { RESET } else { "" }
    }

    fn symbol(self, unicode: &'static str, ascii: &'static str) -> &'static str {
        if self.unicode { unicode } else { ascii }
    }

    /// Marks a tool call.
    pub fn bullet(self) -> &'static str {
        self.symbol("●", "*")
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

/// Moves to the start of the line and clears it.
pub const CLEAR_LINE: &str = "\r\x1b[2K";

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
