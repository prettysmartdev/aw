//! The history of edits made to a manifest through `aw:host/manifest`, and
//! the lock that keeps two writers of the file apart.
//!
//! Each applied batch saves the file as it was before in
//! `<state>/manifest-history/<digest of the manifest's path>/<n>.toml`,
//! numbered from 1, with `<n>.sha256` holding the digest of the text the
//! edit wrote, so an undo restores a backup only over the file that edit
//! left.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::digest::Digest;

/// The directory under the state directory that holds every manifest's
/// edit history.
pub const HISTORY_DIR: &str = "manifest-history";

/// The numbered backups of one manifest file's edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestHistory {
    dir: PathBuf,
}

/// One backup: the file before an edit, and what the edit wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// Its number, from 1.
    pub number: u64,
    /// The file's text before the edit.
    pub text: String,
    /// The digest of the text the edit wrote, when it was recorded.
    pub wrote: Option<Digest>,
}

impl ManifestHistory {
    /// The history of the manifest at `manifest`, an absolute path, kept
    /// under `state_dir`.
    pub fn new(state_dir: &Path, manifest: &Path) -> Self {
        let key = Digest::of(manifest.as_os_str().as_encoded_bytes());
        Self {
            dir: state_dir.join(HISTORY_DIR).join(key.to_string()),
        }
    }

    /// Where the backups are.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The numbers of the backups, lowest first.
    fn numbers(&self) -> io::Result<Vec<u64>> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut numbers: Vec<u64> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str()?.strip_suffix(".toml")?.parse().ok())
            .collect();
        numbers.sort_unstable();
        Ok(numbers)
    }

    /// Saves `before`, the file before an edit that wrote `after`, as the
    /// next backup, and returns its number.
    pub fn save(&self, before: &str, after: &str) -> io::Result<u64> {
        let number = self.numbers()?.last().map_or(1, |last| last + 1);
        crate::fs::write_atomic_private(&self.dir.join(format!("{number}.toml")), before.as_bytes())?;
        crate::fs::write_atomic_private(
            &self.dir.join(format!("{number}.sha256")),
            Digest::of(after.as_bytes()).to_string().as_bytes(),
        )?;
        Ok(number)
    }

    /// The latest backup, if any.
    pub fn last(&self) -> io::Result<Option<Backup>> {
        let Some(number) = self.numbers()?.last().copied() else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(self.dir.join(format!("{number}.toml")))?;
        let wrote = std::fs::read_to_string(self.dir.join(format!("{number}.sha256")))
            .ok()
            .and_then(|digest| digest.trim().parse().ok());
        Ok(Some(Backup { number, text, wrote }))
    }

    /// Removes every backup: those of an earlier file at the same path.
    pub fn clear(&self) -> io::Result<()> {
        match std::fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Removes backup `number`, once it was restored or its edit undone.
    pub fn remove(&self, number: u64) -> io::Result<()> {
        for extension in ["sha256", "toml"] {
            match std::fs::remove_file(self.dir.join(format!("{number}.{extension}"))) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }
}

/// An exclusive lock on a manifest file while aw edits it. Other aw
/// processes that edit the file through `aw:host/manifest` wait for none:
/// they find it held. Editors that do not lock are kept apart by the digest
/// check made under the lock.
#[derive(Debug)]
pub struct ManifestLock {
    _file: File,
}

impl ManifestLock {
    /// Locks `manifest`, without waiting; none when another process holds
    /// the lock.
    pub fn try_acquire(manifest: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new().read(true).open(manifest)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_are_numbered_and_record_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let history = ManifestHistory::new(dir.path(), Path::new("/p/aw.toml"));
        assert!(history.dir().starts_with(dir.path().join(HISTORY_DIR)));
        assert_eq!(history.last().unwrap(), None);
        assert_eq!(history.save("one", "two").unwrap(), 1);
        assert_eq!(history.save("two", "three").unwrap(), 2);
        let last = history.last().unwrap().unwrap();
        assert_eq!(last.number, 2);
        assert_eq!(last.text, "two");
        assert_eq!(last.wrote, Some(Digest::of(b"three")));
        history.remove(2).unwrap();
        assert_eq!(history.last().unwrap().unwrap().number, 1);
        let other = ManifestHistory::new(dir.path(), Path::new("/q/aw.toml"));
        assert_ne!(other.dir(), history.dir());
        other.clear().unwrap();
        history.clear().unwrap();
        assert_eq!(history.last().unwrap(), None);
        assert_eq!(history.save("one", "two").unwrap(), 1);
    }

    #[test]
    fn a_held_lock_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aw.toml");
        std::fs::write(&path, "").unwrap();
        let held = ManifestLock::try_acquire(&path).unwrap();
        assert!(held.is_some());
        assert!(ManifestLock::try_acquire(&path).unwrap().is_none());
        drop(held);
        assert!(ManifestLock::try_acquire(&path).unwrap().is_some());
    }
}
