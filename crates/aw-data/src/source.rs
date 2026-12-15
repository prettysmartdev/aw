//! Source files and locations inside them, for errors that point at a line.

use std::ops::Range;
use std::path::{Path, PathBuf};

/// The text of a file aw read, kept so errors can quote it.
#[derive(Clone, PartialEq, Eq)]
pub struct SourceFile {
    path: PathBuf,
    text: String,
    omit_excerpts: bool,
}

impl std::fmt::Debug for SourceFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceFile")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl SourceFile {
    /// Wraps the text read from `path`.
    pub fn new(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            text: text.into(),
            omit_excerpts: false,
        }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file's text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Keep locations, but do not quote a file that holds secret templates.
    pub(crate) fn without_excerpts(mut self) -> Self {
        self.omit_excerpts = true;
        self
    }

    /// The location of a byte span, quoting the lines it covers (at most three).
    pub fn location(&self, span: Range<usize>) -> Location {
        let (line, column) = self.line_and_column(span.start);
        let (end_line, _) = self.line_and_column(span.end.saturating_sub(1).max(span.start));
        let last = end_line.min(line + 2);
        let excerpt = self
            .text
            .lines()
            .enumerate()
            .skip(line - 1)
            .take(if self.omit_excerpts { 0 } else { last + 1 - line })
            .map(|(index, text)| (index + 1, text.to_string()))
            .collect();
        Location {
            path: self.path.clone(),
            line,
            column,
            excerpt,
        }
    }

    /// The location from the start of `first` to the end of `last`.
    pub fn location_between(&self, first: Range<usize>, last: Range<usize>) -> Location {
        self.location(first.start..last.end.max(first.end))
    }

    /// One-based line and column of a byte offset. An offset inside a
    /// multi-byte character counts as that character's start.
    fn line_and_column(&self, offset: usize) -> (usize, usize) {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        let before = &self.text[..offset];
        let line = before.matches('\n').count() + 1;
        let line_start = before.rfind('\n').map_or(0, |index| index + 1);
        let column = before[line_start..].chars().count() + 1;
        (line, column)
    }
}

/// A place in a file: its path, the one-based line and column, and the lines
/// to quote when showing it.
#[derive(Clone, PartialEq, Eq)]
pub struct Location {
    /// The file.
    pub path: PathBuf,
    /// One-based line number.
    pub line: usize,
    /// One-based column, in characters.
    pub column: usize,
    /// The quoted lines, each with its one-based line number.
    pub excerpt: Vec<(usize, String)>,
}

impl std::fmt::Debug for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Location")
            .field("path", &self.path)
            .field("line", &self.line)
            .field("column", &self.column)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "[aw]\nmanifest = 1\n\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\n";

    #[test]
    fn offsets_inside_a_character_count_as_its_start() {
        let text = "[[hook]]\nname = \"café\"\n";
        let file = SourceFile::new("aw.toml", text);
        let e = text.find('é').unwrap();
        for offset in [e, e + 1] {
            let location = file.location(offset..offset + 1);
            assert_eq!((location.line, location.column), (2, 12), "offset {offset}");
        }
        let location = file.location(e + 1..text.len() + 5);
        assert_eq!(location.excerpt, vec![(2, "name = \"café\"".to_string())]);
    }

    #[test]
    fn location_points_at_line_and_column() {
        let file = SourceFile::new("aw.toml", TEXT);
        let offset = TEXT.find("\"fs\"").unwrap();
        let location = file.location(offset..offset + 4);
        assert_eq!((location.line, location.column), (5, 8));
        assert_eq!(location.excerpt, vec![(5, "name = \"fs\"".to_string())]);
    }

    #[test]
    fn location_between_quotes_every_line_up_to_three() {
        let file = SourceFile::new("aw.toml", TEXT);
        let header = TEXT.find("[[hook]]").unwrap();
        let name = TEXT.find("\"fs\"").unwrap();
        let location = file.location_between(header..header + 8, name..name + 4);
        assert_eq!(location.line, 4);
        assert_eq!(
            location.excerpt,
            vec![(4, "[[hook]]".to_string()), (5, "name = \"fs\"".to_string())]
        );
        let all = file.location(0..TEXT.len());
        assert_eq!(all.excerpt.len(), 3);
    }
}
