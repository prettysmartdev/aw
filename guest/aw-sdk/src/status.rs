//! Status lines through `aw:host/status`: a few lines the host keeps on
//! screen, under the input while the user types and under the spinner
//! during a turn.
//!
//! A hook shows status lines only with a grant of the most lines it may
//! show, `permissions = { status = N }` in its manifest entry; ask for it
//! with `#[aw::hook(permissions(status = N))]`. Each hook has a slot of its
//! own, ordered as the hooks are in the manifest, and [`set`] replaces the
//! lines of the calling hook's slot. The host strips control characters,
//! cuts lines to the terminal's width, picks the actual colours and draws
//! nothing when there is no terminal, so a hook just says what to show.
//!
//! ```no_run
//! use aw::status::{self, Color, Line, Span};
//!
//! # fn demo() -> aw::Result<()> {
//! status::set(&[Line::new()
//!     .with(Span::new("fable-5-2").color(Color::Accent).bold())
//!     .with(Span::new(" · 41k in / 5.2k out · "))
//!     .with(Span::new("ctx 18%").color(Color::Muted))])?;
//! status::clear()?;
//! # Ok(())
//! # }
//! ```

use serde::{Deserialize, Serialize};

use crate::bindings::aw::host::status as host;

/// A colour from the user's palette. The host picks the actual style and
/// leaves colour out when the user turned it off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Color {
    /// The terminal's own colour.
    #[default]
    Default,
    /// Names and highlights.
    Accent,
    /// Something that went well.
    Success,
    /// Something to look at.
    Warning,
    /// Something that failed.
    Error,
    /// Secondary detail.
    Muted,
}

/// A run of text in one style.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Span {
    /// The text. Control characters are dropped by the host.
    pub text: String,
    /// Its colour.
    pub color: Color,
    /// Whether it is bold.
    pub bold: bool,
}

impl Span {
    /// `text` in the terminal's own colour.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// The span in `color`.
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// The span in bold.
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
}

/// One status line: its spans, left to right.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Line {
    /// The spans.
    pub spans: Vec<Span>,
}

impl Line {
    /// An empty line.
    pub fn new() -> Self {
        Self::default()
    }

    /// A line of plain `text`.
    pub fn text(text: impl Into<String>) -> Self {
        Self::new().with(Span::new(text))
    }

    /// The line with `span` added at its end.
    pub fn with(mut self, span: Span) -> Self {
        self.spans.push(span);
        self
    }
}

impl From<&str> for Line {
    fn from(text: &str) -> Self {
        Line::text(text)
    }
}

impl From<String> for Line {
    fn from(text: String) -> Self {
        Line::text(text)
    }
}

/// Why the host refused status lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum StatusError {
    /// The hook is not granted status lines, or not this many. Its lines
    /// stay as they were.
    Denied(String),
}

impl std::fmt::Display for StatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StatusError::Denied(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for StatusError {}

impl From<StatusError> for crate::Error {
    fn from(error: StatusError) -> Self {
        match error {
            StatusError::Denied(message) => crate::Error::Denied(message),
        }
    }
}

fn to_wit(line: &Line) -> Vec<host::Span> {
    line.spans
        .iter()
        .map(|span| host::Span {
            text: span.text.clone(),
            color: match span.color {
                Color::Default => host::Color::Default,
                Color::Accent => host::Color::Accent,
                Color::Success => host::Color::Success,
                Color::Warning => host::Color::Warning,
                Color::Error => host::Color::Error,
                Color::Muted => host::Color::Muted,
            },
            bold: span.bold,
        })
        .collect()
}

/// Replaces this hook's status lines with `lines`. More lines than the hook
/// is granted are refused, and the lines stay as they were.
pub fn set(lines: &[Line]) -> Result<(), StatusError> {
    let lines: Vec<Vec<host::Span>> = lines.iter().map(to_wit).collect();
    host::set(&lines).map_err(|error| match error {
        host::Error::Denied(message) => StatusError::Denied(message),
    })
}

/// Removes this hook's status lines.
pub fn clear() -> Result<(), StatusError> {
    set(&[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_built_from_spans() {
        let line = Line::new()
            .with(Span::new("model").color(Color::Accent).bold())
            .with(Span::new(" · ctx 18%"));
        assert_eq!(line.spans.len(), 2);
        assert_eq!(line.spans[0].color, Color::Accent);
        assert!(line.spans[0].bold);
        assert!(!line.spans[1].bold);
        assert_eq!(Line::from("plain"), Line::text("plain"));
        assert_eq!(to_wit(&line)[0].color, host::Color::Accent);
        assert_eq!(
            crate::Error::from(StatusError::Denied("no".into())),
            crate::Error::Denied("no".into())
        );
    }
}
