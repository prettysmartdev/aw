//! [`AddedDirs`]: the directories the user gives a run with `--add-dir`.

use std::path::{Path, PathBuf};

use crate::env::ProcessEnv;
use crate::manifest::ManifestError;

/// The directories the user named on the command line for one run
/// (`--add-dir`), each absolute with its symbolic links resolved, each once,
/// in the order given.
///
/// They grant nothing by themselves: a hook gets them only through its own
/// `{add-dir}` entry ([`crate::manifest::ADD_DIR`]), with that entry's mode.
/// The list is made once, when the command line is read, so every manifest
/// resolved during the run gets the same one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddedDirs(Vec<PathBuf>);

impl AddedDirs {
    /// Resolves `dirs` against the working directory of `env`. Fails with
    /// [`ManifestError::AddedDirMissing`] for one that is not a directory,
    /// and with [`ManifestError::AddedDirPath`] for one no hook could see at
    /// its own path.
    pub fn resolve<P: AsRef<Path>>(dirs: impl IntoIterator<Item = P>, env: &ProcessEnv) -> Result<Self, ManifestError> {
        let mut resolved: Vec<PathBuf> = Vec::new();
        for dir in dirs {
            let written = dir.as_ref();
            // Joined to the working directory, an empty path would name it:
            // `--add-dir "$UNSET"` must not grant a directory nobody named.
            let dir = Some(written)
                .filter(|written| !written.as_os_str().is_empty())
                .and_then(|written| real_dir(&env.absolute(written)))
                .ok_or_else(|| missing(written))?;
            if guest_path(&dir).is_none() {
                return Err(ManifestError::AddedDirPath { path: dir });
            }
            if !resolved.contains(&dir) {
                resolved.push(dir);
            }
        }
        Ok(Self(resolved))
    }

    /// Whether none was given.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The directories, in the order given.
    pub fn iter(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(PathBuf::as_path)
    }

    /// Checks that each is still the directory it was when it was named:
    /// one that is gone, or whose path now leads through a link to another
    /// place, is [`ManifestError::AddedDirMissing`], never followed.
    pub(crate) fn check(&self) -> Result<(), ManifestError> {
        for dir in &self.0 {
            if real_dir(dir).as_ref() != Some(dir) {
                return Err(missing(dir));
            }
        }
        Ok(())
    }
}

/// `path` with its symbolic links resolved, when it is a directory.
fn real_dir(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok().filter(|real| real.is_dir())
}

fn missing(path: &Path) -> ManifestError {
    ManifestError::AddedDirMissing {
        path: path.to_path_buf(),
    }
}

/// The guest path of a directory granted without one: its host path, which
/// must be absolute in the `/` form WASI paths take, and UTF-8.
pub(crate) fn guest_path(host: &Path) -> Option<String> {
    host.to_str().filter(|text| text.starts_with('/')).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(env: &ProcessEnv, given: &[&str]) -> Result<Vec<PathBuf>, ManifestError> {
        AddedDirs::resolve(given, env).map(|dirs| dirs.iter().map(Path::to_path_buf).collect())
    }

    #[test]
    fn each_directory_is_absolute_and_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["work", "a", "b"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let env = ProcessEnv::new(root.join("work"));
        assert!(AddedDirs::resolve(Vec::<&str>::new(), &env).unwrap().is_empty());
        let b = root.join("b");
        assert_eq!(
            dirs(&env, &["../b", "../a", b.to_str().unwrap(), "../a/../b/."]).unwrap(),
            [b.clone(), root.join("a")],
            "in the order given"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&b, root.join("link")).unwrap();
            assert_eq!(dirs(&env, &["../link", "../b"]).unwrap(), [b], "links resolved");
        }
    }

    #[test]
    fn what_is_not_a_directory_is_refused_by_the_flags_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "").unwrap();
        let env = ProcessEnv::new(dir.path());
        for given in ["nope", "file", ""] {
            let error = dirs(&env, &[".", given]).unwrap_err();
            assert!(
                matches!(&error, ManifestError::AddedDirMissing { path } if path == Path::new(given)),
                "{given:?}: {error:?}"
            );
            assert!(error.to_string().contains("--add-dir"), "{error}");
            assert_eq!(error.location(), None, "no manifest line is at fault");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_path_no_hook_can_see_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let name = std::ffi::OsStr::from_bytes(b"d\xff");
        if std::fs::create_dir(dir.path().join(name)).is_err() {
            return; // A file system that refuses such names.
        }
        std::os::unix::fs::symlink(dir.path().join(name), dir.path().join("link")).unwrap();
        let error = dirs(&ProcessEnv::new(dir.path()), &["link"]).unwrap_err();
        assert!(matches!(error, ManifestError::AddedDirPath { .. }), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_replaced_by_a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("given")).unwrap();
        std::fs::create_dir(root.join("other")).unwrap();
        let given = AddedDirs::resolve(["given"], &ProcessEnv::new(&root)).unwrap();
        given.check().unwrap();
        std::fs::remove_dir(root.join("given")).unwrap();
        assert!(matches!(given.check(), Err(ManifestError::AddedDirMissing { .. })));
        std::os::unix::fs::symlink("other", root.join("given")).unwrap();
        assert!(matches!(given.check(), Err(ManifestError::AddedDirMissing { .. })));
    }
}
