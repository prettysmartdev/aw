//! Which project manifests the user has approved.
//!
//! A manifest the user did not choose (the `aw.toml` of the directory aw
//! starts in, or a path from `$AW_MANIFEST`) can come from anywhere: a
//! cloned repository ships one like any other file. It decides which hooks
//! run and what they are granted, so aw runs it only after the user
//! approves it at the terminal, and asks again when it later changes in a
//! way that widens what the agent can do (`security.md` rule 26).
//!
//! What was approved is kept in the aw home, never next to the manifest,
//! keyed by the manifest's path with symbolic links resolved.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::home::AwHome;

/// A manifest as the user approved it, or as aw ran it since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approved {
    /// The manifest file's text.
    pub manifest: String,
    /// Its lock file's text; none when there was no lock file.
    pub lock: Option<String>,
    /// Each plugin it loads, by name, with the digest of its files.
    #[serde(default)]
    pub plugins: BTreeMap<String, String>,
    /// The kinds each hook joined when aw last loaded it; none until a
    /// load has bound them.
    #[serde(default)]
    pub kinds: Option<BTreeMap<String, Vec<String>>>,
}

impl Approved {
    /// Whether `other` is the same manifest, lock and plugins, whatever
    /// kinds are known.
    pub fn same_files(&self, other: &Approved) -> bool {
        self.manifest == other.manifest && self.lock == other.lock && self.plugins == other.plugins
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    path: PathBuf,
    #[serde(flatten)]
    approved: Approved,
}

/// The approvals kept in an aw home: `<state>/trust/<key>.json`.
#[derive(Debug, Clone)]
pub struct TrustStore {
    dir: PathBuf,
}

impl TrustStore {
    /// The store of `home`. It is in the home's own state directory,
    /// whatever a manifest's `[aw.paths]` says.
    pub fn new(home: &AwHome) -> Self {
        Self {
            dir: home.state_dir().join("trust"),
        }
    }

    /// What was approved for the manifest at `path`, if anything.
    pub fn approved(&self, path: &Path) -> Option<Approved> {
        let path = canonical(path);
        let text = std::fs::read_to_string(self.file(&path)).ok()?;
        let record: Record = serde_json::from_str(&text).ok()?;
        (record.path == path).then_some(record.approved)
    }

    /// Records `approved` for the manifest at `path`, in a directory only
    /// the user can read or write.
    pub fn approve(&self, path: &Path, approved: &Approved) -> io::Result<()> {
        let path = canonical(path);
        crate::fs::create_private_dir(&self.dir)?;
        let record = Record {
            path: path.clone(),
            approved: approved.clone(),
        };
        let text = serde_json::to_string_pretty(&record).map_err(io::Error::other)?;
        crate::fs::write_atomic_private(&self.file(&path), text.as_bytes())
    }

    fn file(&self, canonical: &Path) -> PathBuf {
        let key = Digest::of(canonical.to_string_lossy().as_bytes());
        self.dir.join(format!("{key}.json"))
    }
}

/// `path` with symbolic links resolved, so one manifest has one record
/// however it is reached; as given when it cannot be resolved.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::ProcessEnv;

    fn store(root: &Path) -> TrustStore {
        let env = ProcessEnv::new(root).with_var("AW_HOME", root.join("home").to_string_lossy());
        TrustStore::new(&AwHome::resolve(&env).unwrap())
    }

    fn approved(text: &str) -> Approved {
        Approved {
            manifest: text.to_string(),
            lock: None,
            plugins: BTreeMap::new(),
            kinds: None,
        }
    }

    #[test]
    fn nothing_is_approved_until_it_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("aw.toml");
        std::fs::write(&manifest, "x").unwrap();
        let store = store(dir.path());
        assert_eq!(store.approved(&manifest), None);
        store.approve(&manifest, &approved("x")).unwrap();
        assert_eq!(store.approved(&manifest), Some(approved("x")));
        // Another manifest, with the same text, has no record.
        let other = dir.path().join("other.toml");
        std::fs::write(&other, "x").unwrap();
        assert_eq!(store.approved(&other), None);
    }

    #[test]
    fn the_record_is_in_the_home_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("work/aw.toml");
        std::fs::create_dir(dir.path().join("work")).unwrap();
        std::fs::write(&manifest, "x").unwrap();
        store(dir.path()).approve(&manifest, &approved("x")).unwrap();
        let trust = dir.path().join("home/state/trust");
        assert_eq!(std::fs::read_dir(&trust).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(dir.path().join("work")).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&trust).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_manifest_shares_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("aw.toml");
        std::fs::write(&manifest, "x").unwrap();
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&manifest, &link).unwrap();
        let store = store(dir.path());
        store.approve(&link, &approved("x")).unwrap();
        assert_eq!(store.approved(&manifest), Some(approved("x")));
    }

    #[test]
    fn same_files_ignores_kinds() {
        let mut bound = approved("x");
        bound.kinds = Some(BTreeMap::from([("a".to_string(), vec!["tools".to_string()])]));
        assert!(bound.same_files(&approved("x")));
        assert!(!bound.same_files(&approved("y")));
    }
}
