//! `[aw.terminal]`: how aw reports its state to the terminal it runs in,
//! with OSC progress and window-title sequences.

use std::fmt;
use std::str::FromStr;

/// When aw reports its state to the terminal (`[aw.terminal] osc`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OscMode {
    /// Only in a chat, on a terminal aw recognises from its environment.
    #[default]
    Auto,
    /// In every chat whose stderr is a terminal.
    On,
    /// Never.
    Off,
}

impl FromStr for OscMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(Self::Auto),
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(format!("`osc` is \"auto\", \"on\" or \"off\", not \"{other}\"")),
        }
    }
}

impl fmt::Display for OscMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        })
    }
}

/// The placeholders a title may hold.
pub const TITLE_PLACEHOLDERS: [&str; 2] = ["state", "manifest"];

/// The longest title aw sets, in characters.
pub const MAX_TITLE: usize = 80;

/// The window title aw sets, with `{state}` and `{manifest}` placeholders
/// (`[aw.terminal] title`). An empty template sets no title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleTemplate(String);

impl Default for TitleTemplate {
    fn default() -> Self {
        Self("aw · {state}".to_string())
    }
}

impl FromStr for TitleTemplate {
    type Err = String;

    /// Checks that every `{…}` is a known placeholder.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else {
                return Err(format!("`title` has a `{{` with no `}}`: \"{s}\""));
            };
            let name = &after[..close];
            if !TITLE_PLACEHOLDERS.contains(&name) {
                return Err(format!(
                    "`title` has an unknown placeholder `{{{name}}}`; use {}",
                    TITLE_PLACEHOLDERS.map(|p| format!("`{{{p}}}`")).join(" or ")
                ));
            }
            rest = &after[close + 1..];
        }
        Ok(Self(s.to_string()))
    }
}

impl TitleTemplate {
    /// Whether the template sets no title.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The template as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The title for `state` (empty when idle) in manifest `manifest`:
    /// placeholders expanded, a separator next to an empty state dropped,
    /// control characters removed and the result cut to [`MAX_TITLE`]
    /// characters, so nothing a manifest names can write a sequence.
    pub fn render(&self, state: &str, manifest: &str) -> String {
        let mut text = self.0.clone();
        if state.is_empty() {
            for separator in [" · ", " - ", " | ", ": "] {
                text = text
                    .replace(&format!("{separator}{{state}}"), "")
                    .replace(&format!("{{state}}{separator}"), "");
            }
        }
        let text = text.replace("{state}", state).replace("{manifest}", manifest);
        text.chars()
            .filter(|c| !c.is_control())
            .take(MAX_TITLE)
            .collect::<String>()
            .trim()
            .to_string()
    }
}

/// `[aw.terminal]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSettings {
    /// When aw reports its state.
    pub osc: OscMode,
    /// The window title's template.
    pub title: TitleTemplate,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse() {
        assert_eq!("auto".parse(), Ok(OscMode::Auto));
        assert_eq!("on".parse(), Ok(OscMode::On));
        assert_eq!("off".parse(), Ok(OscMode::Off));
        assert!("yes".parse::<OscMode>().unwrap_err().contains("\"yes\""));
    }

    #[test]
    fn templates_name_only_known_placeholders() {
        assert!("aw · {state} · {manifest}".parse::<TitleTemplate>().is_ok());
        assert!("".parse::<TitleTemplate>().is_ok());
        let error = "aw {cwd}".parse::<TitleTemplate>().unwrap_err();
        assert!(error.contains("`{cwd}`"), "{error}");
        assert!("aw {state".parse::<TitleTemplate>().is_err());
    }

    #[test]
    fn titles_render_states_and_drop_the_separator_when_idle() {
        let template = TitleTemplate::default();
        assert_eq!(template.render("working", "default"), "aw · working");
        assert_eq!(template.render("", "default"), "aw");
        let template: TitleTemplate = "{manifest} - {state}".parse().unwrap();
        assert_eq!(template.render("", "proj"), "proj");
        assert_eq!(template.render("error", "proj"), "proj - error");
    }

    #[test]
    fn titles_carry_no_control_characters_and_are_cut() {
        let template: TitleTemplate = "{manifest}".parse().unwrap();
        assert_eq!(template.render("", "a\x1b]0;x\x07b"), "a]0;xb");
        let long = "x".repeat(200);
        assert_eq!(template.render("", &long).chars().count(), MAX_TITLE);
    }
}
