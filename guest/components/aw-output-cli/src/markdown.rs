//! Light Markdown for text that arrives in pieces: headings and `**bold**`
//! emphasised, `inline code` highlighted, fenced code blocks set off with a
//! rule and their language. Text wraps at word boundaries.
//!
//! Nothing already written is ever redrawn, so a line's kind is decided from
//! its first few characters and inline styles from the characters as they
//! come. Without colour the text is written as it arrived, only wrapped.

use std::mem;

use aw::terminal::Sgr;

use crate::style::Style;

/// The width of the rules around code blocks, at most.
const RULE_WIDTH: usize = 40;

/// Turns streamed Markdown into terminal text.
pub struct Markdown {
    style: Style,
    width: Option<usize>,
    out: String,
    col: usize,
    word: String,
    word_width: usize,
    line: Line,
    in_fence: bool,
    heading: bool,
    bold: bool,
    code: bool,
    star: bool,
}

/// Where the renderer is in the current line.
enum Line {
    /// At its start, holding characters until the line's kind is known.
    Start(String),
    /// In ordinary text.
    Body,
    /// In a line of a code block.
    Code,
    /// In the opening fence of a code block, collecting the language.
    FenceOpen(String),
    /// In the closing fence of a code block.
    FenceClose,
}

impl Markdown {
    /// A renderer wrapping at `width` columns, if any.
    pub fn new(style: Style, width: Option<usize>) -> Self {
        Self {
            style,
            width: width.filter(|width| *width > 0),
            out: String::new(),
            col: 0,
            word: String::new(),
            word_width: 0,
            line: Line::Start(String::new()),
            in_fence: false,
            heading: false,
            bold: false,
            code: false,
            star: false,
        }
    }

    /// Takes `delta` and returns the text that can be written now.
    pub fn push(&mut self, delta: &str) -> String {
        for c in delta.chars() {
            self.char(c);
        }
        mem::take(&mut self.out)
    }

    /// Returns the rest, ending the last line.
    pub fn finish(&mut self) -> String {
        if !matches!(&self.line, Line::Start(held) if held.is_empty()) {
            self.char('\n');
        }
        mem::take(&mut self.out)
    }

    fn char(&mut self, c: char) {
        if c == '\n' {
            return self.newline();
        }
        match &mut self.line {
            Line::Start(held) => {
                held.push(c);
                let held = held.clone();
                self.classify(&held);
            }
            Line::Body => self.inline(c),
            Line::Code => self.visible(c),
            Line::FenceOpen(language) => language.push(c),
            Line::FenceClose => {}
        }
    }

    /// Decides what the line starting with `held` is, once it can.
    fn classify(&mut self, held: &str) {
        if !self.style.color {
            return self.replay(Line::Body, held);
        }
        let fence = "```";
        if fence.starts_with(held) && held != fence {
            return;
        }
        if held == fence {
            self.line = if self.in_fence {
                Line::FenceClose
            } else {
                Line::FenceOpen(String::new())
            };
            return;
        }
        if self.in_fence {
            return self.replay(Line::Code, held);
        }
        let hashes = held.chars().take_while(|c| *c == '#').count();
        if hashes == held.len() && hashes <= 6 {
            return;
        }
        if hashes > 0 && hashes <= 6 && held[hashes..].starts_with(' ') {
            self.heading = true;
            self.word.push_str(self.style.start(Sgr::Bold));
            self.line = Line::Body;
            return;
        }
        self.replay(Line::Body, held);
    }

    /// Enters `line` and feeds it the characters held so far.
    fn replay(&mut self, line: Line, held: &str) {
        self.line = line;
        for c in held.chars() {
            self.char(c);
        }
    }

    fn inline(&mut self, c: char) {
        if !self.style.color {
            return self.text(c);
        }
        if self.code {
            if c == '`' {
                self.code = false;
                self.restyle();
            } else {
                self.text(c);
            }
            return;
        }
        if mem::take(&mut self.star) {
            if c == '*' {
                self.bold = !self.bold;
                return self.restyle();
            }
            self.text('*');
        }
        match c {
            '*' => self.star = true,
            '`' => {
                self.code = true;
                self.restyle();
            }
            _ => self.text(c),
        }
    }

    /// Writes the escapes for the styles now in force.
    fn restyle(&mut self) {
        let mut escapes = self.style.reset().to_string();
        if self.bold || self.heading {
            escapes.push_str(self.style.start(Sgr::Bold));
        }
        if self.code {
            escapes.push_str(self.style.start(Sgr::Cyan));
        }
        self.word.push_str(&escapes);
    }

    /// A character of ordinary text, wrapped at word boundaries.
    fn text(&mut self, c: char) {
        if c == ' ' || c == '\t' {
            self.flush_word();
            self.visible(c);
        } else {
            self.word.push(c);
            self.word_width += 1;
        }
    }

    fn flush_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        if let Some(width) = self.width
            && self.col > 0
            && self.col + self.word_width > width
        {
            self.out.push('\n');
            self.col = 0;
        }
        self.out.push_str(&mem::take(&mut self.word));
        self.col += mem::take(&mut self.word_width);
    }

    fn visible(&mut self, c: char) {
        self.out.push(c);
        self.col += 1;
    }

    fn newline(&mut self) {
        match mem::replace(&mut self.line, Line::Start(String::new())) {
            Line::Start(held) => {
                self.replay(if self.in_fence { Line::Code } else { Line::Body }, &held);
                self.line = Line::Start(String::new());
                return self.newline_body();
            }
            Line::Body => return self.newline_body(),
            Line::Code => {}
            Line::FenceOpen(language) => {
                self.in_fence = true;
                let label = language.trim();
                let lead = if label.is_empty() {
                    self.style.rule().repeat(2)
                } else {
                    format!("{} {label} ", self.style.rule().repeat(2))
                };
                self.rule(&lead);
            }
            Line::FenceClose => {
                self.in_fence = false;
                self.rule("");
            }
        }
        self.out.push('\n');
        self.col = 0;
    }

    fn newline_body(&mut self) {
        if mem::take(&mut self.star) {
            self.text('*');
        }
        let styled = self.bold || self.code || self.heading;
        self.flush_word();
        if styled {
            self.out.push_str(self.style.reset());
        }
        self.bold = false;
        self.code = false;
        self.heading = false;
        self.out.push('\n');
        self.col = 0;
    }

    /// A dim rule starting with `lead`.
    fn rule(&mut self, lead: &str) {
        let width = self.width.unwrap_or(RULE_WIDTH).min(RULE_WIDTH);
        let fill = width.saturating_sub(lead.chars().count());
        let rule = format!("{lead}{}", self.style.rule().repeat(fill));
        self.out.push_str(&self.style.dim(&rule));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLOR: Style = Style {
        color: true,
        unicode: true,
    };
    const PLAIN: Style = Style {
        color: false,
        unicode: false,
    };

    /// Renders `text` fed in pieces of `size` characters.
    fn render(style: Style, width: Option<usize>, text: &str, size: usize) -> String {
        let mut markdown = Markdown::new(style, width);
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        for piece in chars.chunks(size) {
            out.push_str(&markdown.push(&piece.iter().collect::<String>()));
        }
        out + &markdown.finish()
    }

    fn every_chunking(style: Style, width: Option<usize>, text: &str) -> String {
        let whole = render(style, width, text, usize::MAX);
        for size in 1..8 {
            assert_eq!(render(style, width, text, size), whole, "pieces of {size}");
        }
        whole
    }

    #[test]
    fn plain_text_passes_through() {
        let text = "# Title\nSome **bold** and `code`.\n```rust\nfn main() {}\n```\n";
        assert_eq!(every_chunking(PLAIN, None, text), text);
    }

    #[test]
    fn inline_styles() {
        assert_eq!(
            every_chunking(COLOR, None, "a **b** `c` d*e"),
            "a \x1b[0m\x1b[1mb\x1b[0m \x1b[0m\x1b[36mc\x1b[0m d*e\n"
        );
    }

    #[test]
    fn headings_are_bold_without_their_marks() {
        assert_eq!(
            every_chunking(COLOR, None, "## Plan\nnext"),
            "\x1b[1mPlan\x1b[0m\nnext\n"
        );
        assert_eq!(every_chunking(COLOR, None, "#hashtag"), "#hashtag\n");
    }

    #[test]
    fn code_blocks_get_rules() {
        let out = every_chunking(COLOR, Some(12), "```rust\nlet x = **y**;\n```\ndone");
        assert_eq!(
            out,
            "\x1b[2m── rust ────\x1b[0m\nlet x = **y**;\n\x1b[2m────────────\x1b[0m\ndone\n"
        );
    }

    #[test]
    fn text_wraps_at_words() {
        assert_eq!(
            every_chunking(PLAIN, Some(10), "one two three four"),
            "one two \nthree four\n"
        );
    }

    #[test]
    fn styles_end_with_the_line() {
        assert_eq!(
            every_chunking(COLOR, None, "**open\nnext"),
            "\x1b[0m\x1b[1mopen\x1b[0m\nnext\n"
        );
    }
}
