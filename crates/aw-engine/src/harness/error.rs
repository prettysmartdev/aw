//! Why a hook could not be tested.

use std::io;
use std::path::PathBuf;

use crate::{EngineError, InspectError};
use aw_data::{FileAction, HomeError, HookKind, Location, ManifestError};

/// A hook could not be set up or a test case could not be run. A case
/// whose calls differ from its golden file is not an error but a
/// [`CaseOutcome::Failed`](crate::CaseOutcome::Failed).
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// The component could not be read.
    #[error(transparent)]
    Inspect(#[from] InspectError),
    /// The component exports no hook interface.
    #[error("{} exports no hook interface", path.display())]
    NoHook {
        /// The component.
        path: PathBuf,
    },
    /// The component exports several kinds and the test did not pick one.
    #[error("{} exports several hook kinds: {}", path.display(), kinds.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    SeveralKinds {
        /// The component.
        path: PathBuf,
        /// The kinds it exports.
        kinds: Vec<HookKind>,
    },
    /// The test picked a kind the component does not export.
    #[error("{} does not export the {kind} interface", path.display())]
    KindNotExported {
        /// The component.
        path: PathBuf,
        /// The kind.
        kind: HookKind,
    },
    /// The manifest to record with has no model hook in its main stack.
    #[error("{} has no model hook to record with", path.display())]
    NoModel {
        /// The manifest.
        path: PathBuf,
    },
    /// The hook's manifest entry, built from the test, is invalid.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// The temporary aw home could not be used.
    #[error(transparent)]
    Home(#[from] HomeError),
    /// Loading or running the hook failed.
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// A test case file is invalid.
    #[error("{message}")]
    InvalidCase {
        /// What is wrong.
        message: String,
        /// Where.
        location: Location,
    },
    /// A file could not be read or written.
    #[error("could not {action} {}", path.display())]
    Io {
        /// What aw was doing: reading, writing or creating.
        action: FileAction,
        /// The file or directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
}

impl HarnessError {
    pub(crate) fn io(action: FileAction, path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        move |source| HarnessError::Io { action, path, source }
    }
}
