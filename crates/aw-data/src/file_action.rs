//! What aw was doing with a file when it failed.

use std::fmt;

/// What aw was doing with a file or directory that could not be used. Read
/// and write failures have their own error codes, so each error says which
/// it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    /// Reading it.
    Read,
    /// Writing it.
    Write,
    /// Creating it.
    Create,
    /// Removing it.
    Remove,
    /// Taking its lock.
    Lock,
    /// Recording that the user approved it.
    RecordApproval,
    /// Removing the record that the user approved it.
    RemoveApproval,
}

impl fmt::Display for FileAction {
    /// The verb between `could not` and the path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Create => "create",
            Self::Remove => "remove",
            Self::Lock => "lock",
            Self::RecordApproval => "record the approval of",
            Self::RemoveApproval => "remove the approval of",
        })
    }
}
