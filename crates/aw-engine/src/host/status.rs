//! `aw:host/status`: status lines, one slot per granted hook, which the
//! frontend draws under the input and under the spinner.
//!
//! The engine decides what is shown: who may show lines, how many, in which
//! order, and that no control character reaches the terminal. The frontend
//! only draws the lines it is given, cut to its width.

use std::sync::{Mutex, MutexGuard};

use aw_data::ResolvedManifest;

use crate::bindings::status::{self, Color as WitColor, Error, Span as WitSpan};
use crate::error::{Denial, DeniedCapability};
use crate::sandbox::HookCtx;
use crate::session::SessionEvent;

/// A colour from the user's palette; the frontend picks the style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusColor {
    /// The terminal's own colour.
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

/// A run of text in one style, with no control characters.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StatusSpan {
    /// The text.
    pub text: String,
    /// Its colour.
    pub color: StatusColor,
    /// Whether it is bold.
    pub bold: bool,
}

/// One status line: its spans, left to right.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct StatusLine {
    /// The spans.
    pub spans: Vec<StatusSpan>,
}

impl StatusLine {
    /// The line's text without styles.
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }
}

/// The status lines of a session: a slot for each hook granted `status`,
/// in manifest order.
pub(crate) struct StatusBoard {
    slots: Mutex<Vec<Slot>>,
}

struct Slot {
    hook: String,
    lines: Vec<StatusLine>,
}

impl StatusBoard {
    /// A slot for every hook of `manifest` granted status lines.
    pub(crate) fn new(manifest: &ResolvedManifest) -> Self {
        let slots = manifest
            .hooks()
            .iter()
            .filter(|hook| hook.grants.status > 0)
            .map(|hook| Slot {
                hook: hook.name.clone(),
                lines: Vec::new(),
            })
            .collect();
        Self {
            slots: Mutex::new(slots),
        }
    }

    /// The slots of `manifest`'s hooks, after a reload: hooks still granted
    /// status lines keep theirs, in the new manifest's order; the others'
    /// lines go.
    pub(crate) fn reconfigure(&self, manifest: &ResolvedManifest) {
        let mut slots = self.lock();
        let old = std::mem::take(&mut *slots);
        *slots = manifest
            .hooks()
            .iter()
            .filter(|hook| hook.grants.status > 0)
            .map(|hook| Slot {
                hook: hook.name.clone(),
                lines: old
                    .iter()
                    .find(|slot| slot.hook == hook.name)
                    .map(|slot| {
                        let mut lines = slot.lines.clone();
                        lines.truncate(usize::from(hook.grants.status));
                        lines
                    })
                    .unwrap_or_default(),
            })
            .collect();
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Slot>> {
        self.slots.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Replaces `hook`'s lines and returns every line of the board, or none
    /// when nothing changed.
    fn set(&self, hook: &str, lines: Vec<StatusLine>) -> Option<Vec<StatusLine>> {
        let mut slots = self.lock();
        let slot = slots.iter_mut().find(|slot| slot.hook == hook)?;
        if slot.lines == lines {
            return None;
        }
        slot.lines = lines;
        Some(slots.iter().flat_map(|slot| slot.lines.iter().cloned()).collect())
    }

    /// Every line, in slot order.
    pub(crate) fn lines(&self) -> Vec<StatusLine> {
        self.lock().iter().flat_map(|slot| slot.lines.iter().cloned()).collect()
    }

    /// The lines of `hook`'s slot.
    pub(crate) fn lines_of(&self, hook: &str) -> Vec<StatusLine> {
        self.lock()
            .iter()
            .find(|slot| slot.hook == hook)
            .map(|slot| slot.lines.clone())
            .unwrap_or_default()
    }
}

/// `text` with every control character left out, tabs as spaces.
fn printable(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

fn color(color: WitColor) -> StatusColor {
    match color {
        WitColor::Default => StatusColor::Default,
        WitColor::Accent => StatusColor::Accent,
        WitColor::Success => StatusColor::Success,
        WitColor::Warning => StatusColor::Warning,
        WitColor::Error => StatusColor::Error,
        WitColor::Muted => StatusColor::Muted,
    }
}

/// The lines a hook sent, without control characters or empty spans.
fn sanitize(lines: Vec<Vec<WitSpan>>) -> Vec<StatusLine> {
    lines
        .into_iter()
        .map(|spans| StatusLine {
            spans: spans
                .into_iter()
                .map(|span| StatusSpan {
                    text: printable(&span.text),
                    color: color(span.color),
                    bold: span.bold,
                })
                .filter(|span| !span.text.is_empty())
                .collect(),
        })
        .collect()
}

impl status::Host for HookCtx {
    fn set(&mut self, lines: Vec<Vec<WitSpan>>) -> Result<(), Error> {
        let granted = self.status_lines;
        if granted == 0 || lines.len() > usize::from(granted) {
            let denial = Denial {
                hook: self.hook.clone(),
                capability: DeniedCapability::Status {
                    lines: lines.len(),
                    granted,
                },
            };
            let message = denial.to_string();
            let _ = self.services.events.send(SessionEvent::Denied(denial));
            return Err(Error::Denied(message));
        }
        if let Some(board) = self.services.status.set(&self.hook.name, sanitize(lines)) {
            self.services.terminal.status(board);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str) -> WitSpan {
        WitSpan {
            text: text.into(),
            color: WitColor::Accent,
            bold: true,
        }
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        let lines = sanitize(vec![
            vec![span("41k\x1b[2J in\n"), span("\x07"), span("\tcache")],
            vec![],
        ]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text(), "41k[2J in cache");
        assert_eq!(lines[0].spans.len(), 2, "an empty span is dropped");
        assert_eq!(lines[0].spans[0].color, StatusColor::Accent);
        assert!(lines[0].spans[0].bold);
        assert_eq!(lines[1], StatusLine::default());
    }

    #[test]
    fn slots_keep_manifest_order_and_report_changes() {
        let board = StatusBoard {
            slots: Mutex::new(
                ["usage", "threads"]
                    .map(|hook| Slot {
                        hook: hook.into(),
                        lines: Vec::new(),
                    })
                    .into(),
            ),
        };
        let line = |text: &str| sanitize(vec![vec![span(text)]]);
        assert_eq!(board.set("threads", line("2 running")).unwrap().len(), 1);
        let all = board.set("usage", line("41k in")).unwrap();
        assert_eq!(
            all.iter().map(StatusLine::text).collect::<Vec<_>>(),
            ["41k in", "2 running"]
        );
        assert_eq!(board.set("usage", line("41k in")), None, "nothing changed");
        assert_eq!(board.set("other", line("x")), None, "no slot");
        assert_eq!(board.set("usage", Vec::new()).unwrap().len(), 1);
        assert_eq!(board.lines_of("threads")[0].text(), "2 running");
        assert_eq!(board.lines().len(), 1);
    }
}
