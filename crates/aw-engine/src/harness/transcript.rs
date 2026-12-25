//! Model transcripts: the events of each completion, in order.

use std::path::Path;

use crate::hooks::{ModelEvent, StopReason};
use serde::{Deserialize, Serialize};

use aw_data::FileAction;

use super::error::HarnessError;

/// What a scripted model answers: one list of events per completion, in
/// the order the hook asks. Saved as JSON next to a test case, as
/// `tests/<case>.transcript.json`.
///
/// ```
/// use aw_engine::harness::Transcript;
/// use aw_engine::hooks::{ModelEvent, StopReason};
///
/// let transcript = Transcript::from_replies(["Hello!", "Bye."]);
/// assert_eq!(
///     transcript.completions[0],
///     [ModelEvent::TextDelta("Hello!".into()), ModelEvent::Stop(StopReason::EndTurn)]
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    /// The events of each completion.
    pub completions: Vec<Vec<ModelEvent>>,
}

impl Transcript {
    /// A model that answers each completion with one text reply.
    pub fn from_replies<S: Into<String>>(replies: impl IntoIterator<Item = S>) -> Self {
        Self {
            completions: replies
                .into_iter()
                .map(|reply| {
                    vec![
                        ModelEvent::TextDelta(reply.into()),
                        ModelEvent::Stop(StopReason::EndTurn),
                    ]
                })
                .collect(),
        }
    }

    /// Reads a transcript file.
    pub fn load(path: &Path) -> Result<Self, HarnessError> {
        let text = std::fs::read_to_string(path).map_err(HarnessError::io(FileAction::Read, path))?;
        serde_json::from_str(&text).map_err(|error| HarnessError::InvalidCase {
            message: format!("the transcript is not valid: {error}"),
            location: aw_data::SourceFile::new(path, text.clone()).location(0..0),
        })
    }

    /// Writes the transcript as pretty JSON.
    pub fn save(&self, path: &Path) -> Result<(), HarnessError> {
        let text = serde_json::to_string_pretty(self).map_err(|error| HarnessError::Io {
            action: FileAction::Write,
            path: path.to_path_buf(),
            source: std::io::Error::other(error),
        })?;
        aw_data::write_atomic(path, format!("{text}\n").as_bytes()).map_err(HarnessError::io(FileAction::Write, path))
    }
}

impl From<Vec<Vec<ModelEvent>>> for Transcript {
    fn from(completions: Vec<Vec<ModelEvent>>) -> Self {
        Self { completions }
    }
}
