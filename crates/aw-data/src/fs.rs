//! Small filesystem helpers shared by the on-disk formats.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes `bytes` to `path` through a temporary file in the same directory,
/// so readers never see a partial file. Creates missing parent directories.
///
/// Concurrent writers of one path, threads of one process or other
/// processes sharing a cache, each write their own temporary file, so every
/// write succeeds and the last rename wins with a whole file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_through(path, bytes, false, None)
}

/// Which links to a regular file [`rewrite_atomic`] writes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Links {
    /// Those that lead to a file in the link's own directory, or below it.
    Within,
    /// All of them.
    Anywhere,
}

impl Links {
    /// Those followed for a manifest and its lock:
    /// [`Anywhere`](Self::Anywhere) for one the user chose,
    /// [`Within`](Self::Within) for one that needs approval
    /// ([`LocatedManifest::needs_approval`](crate::LocatedManifest)).
    pub fn of_manifest(needs_approval: bool) -> Self {
        match needs_approval {
            true => Links::Within,
            false => Links::Anywhere,
        }
    }
}

/// [`write_atomic`] for a file the user keeps, a manifest or its lock: what
/// it holds changes, not what it is. The file keeps its permissions. A link
/// to a regular file that `links` follows stays a link, and that file is
/// replaced. Any other link is replaced by the file, as
/// [`write_atomic`] does: a manifest can come with a project, and a link in
/// it must not make aw write a file somewhere else.
pub fn rewrite_atomic(path: &Path, bytes: &[u8], links: Links) -> io::Result<()> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return write_atomic(path, bytes);
    };
    if !metadata.is_file() {
        return write_atomic(path, bytes);
    }
    let keep = Some(metadata.permissions());
    let linked = std::fs::symlink_metadata(path).is_ok_and(|link| link.file_type().is_symlink());
    if !linked {
        return write_through(path, bytes, false, keep);
    }
    let target = path.canonicalize()?;
    let dir = path.parent().unwrap_or(Path::new(".")).canonicalize()?;
    if links == Links::Anywhere || target.starts_with(&dir) {
        write_through(&target, bytes, false, keep)
    } else {
        write_through(path, bytes, false, keep)
    }
}

/// Writes through a temporary file: with `private`, for the owner only, in
/// directories created so; with `keep`, with those permissions.
fn write_through(path: &Path, bytes: &[u8], private: bool, keep: Option<std::fs::Permissions>) -> io::Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    if private {
        create_owner_dir(dir)?;
    } else {
        std::fs::create_dir_all(dir)?;
    }
    let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("file");
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".{file_name}.{}.{write}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Nobody else opens the file before it has the permissions to keep.
    if private || keep.is_some() {
        owner_only(&mut options);
    }
    let written = options
        .open(&temp)
        .and_then(|mut file| {
            if let Some(permissions) = keep {
                file.set_permissions(permissions)?;
            }
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// Creates `dir` and its missing parents, each for its owner only (`0700`
/// on Unix). A directory that already exists keeps its mode: it may be one
/// the user shares on purpose, such as the folder a log file is put in.
pub fn create_owner_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// `options` set to create a file for its owner only (`0600` on Unix): what
/// aw keeps of a session (the conversation, hooks' state, logs) can hold
/// file contents and secrets.
pub fn owner_only(options: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// [`write_atomic`] for a file only its owner may read: missing parent
/// directories are created `0700` and the file `0600`.
pub fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_through(path, bytes, true, None)
}

/// Creates `dir` and its missing parents, and makes `dir` readable and
/// writable by its owner only (`0700` on Unix), even when it already existed.
///
/// Refuses a `dir` that is a symbolic link or belongs to another user: its
/// contents would not be the caller's alone, whatever mode it is given.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        builder.mode(0o700).create(dir)?;
        let metadata = std::fs::symlink_metadata(dir)?;
        if !metadata.is_dir() || metadata.uid() != rustix::process::geteuid().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "it is a symbolic link or belongs to another user, so it cannot be kept private",
            ));
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    builder.create(dir)
}

/// Whether `file` is a regular file (not a symbolic link) that only the
/// current user can have written: theirs, and writable by neither its group
/// nor others. Always true where the platform has no such owners.
pub fn is_private_file(file: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(file).is_ok_and(|metadata| {
            metadata.is_file() && metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o022 == 0
        })
    }
    #[cfg(not(unix))]
    {
        file.is_file()
    }
}

/// `path` with symbolic links resolved, as [`Path::canonicalize`] gives it,
/// when part of it does not exist yet: the deepest directory that exists is
/// resolved and the rest, which holds no link, is added as written.
pub(crate) fn resolve_missing(path: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        match existing.canonicalize() {
            Ok(resolved) => {
                return Ok(missing.iter().rev().fold(resolved, |path, part| path.join(part)));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A link to nowhere exists as a link: it is not missing.
                if existing.symlink_metadata().is_ok() {
                    return Err(error);
                }
                match (existing.file_name(), existing.parent()) {
                    (Some(name), Some(parent)) => {
                        missing.push(name);
                        existing = parent;
                    }
                    _ => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn private_writes_are_for_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state/session/hooks/key");
        write_atomic_private(&file, b"secret").unwrap();
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
        assert_eq!(mode(&dir.path().join("state")), 0o700);
        // A directory already there keeps its mode.
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_owner_dir(&shared).unwrap();
        assert_eq!(mode(&shared), 0o755);
        let log = shared.join("aw.log");
        owner_only(std::fs::OpenOptions::new().create(true).append(true))
            .open(&log)
            .unwrap();
        assert_eq!(mode(&log), 0o600);
    }

    #[test]
    fn writes_and_replaces_files_creating_parents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/file");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_rewritten_file_keeps_its_link_and_its_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("project/kept/aw.toml");
        write_atomic(&kept, b"one").unwrap();
        let link = dir.path().join("project/aw.toml");
        symlink("kept/aw.toml", &link).unwrap();
        for mode in [0o600, 0o640, 0o666] {
            std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(mode)).unwrap();
            rewrite_atomic(&link, format!("mode {mode:o}").as_bytes(), Links::Within).unwrap();
            assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("kept/aw.toml"));
            assert_eq!(std::fs::read(&kept).unwrap(), format!("mode {mode:o}").as_bytes());
            assert_eq!(kept.metadata().unwrap().permissions().mode() & 0o777, mode);
        }
        assert_eq!(std::fs::read_dir(link.parent().unwrap()).unwrap().count(), 2);
        assert_eq!(
            std::fs::read_dir(kept.parent().unwrap()).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_out_of_its_directory_is_written_through_only_when_followed_anywhere() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other/aw.toml");
        write_atomic(&other, b"other").unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::create_dir(dir.path().join("project")).unwrap();
        let link = dir.path().join("project/aw.toml");
        symlink("../other/aw.toml", &link).unwrap();
        rewrite_atomic(&link, b"anywhere", Links::Anywhere).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("../other/aw.toml"));
        assert_eq!(std::fs::read(&other).unwrap(), b"anywhere");
        assert_eq!(other.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        rewrite_atomic(&link, b"text", Links::Within).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"anywhere");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_file());
        assert_eq!(std::fs::read(&link).unwrap(), b"text");
        assert_eq!(link.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn rewriting_a_link_to_no_file_replaces_the_link() {
        for links in [Links::Within, Links::Anywhere] {
            let dir = tempfile::tempdir().unwrap();
            let link = dir.path().join("aw.lock");
            let nowhere = dir.path().join("elsewhere");
            std::os::unix::fs::symlink(&nowhere, &link).unwrap();
            rewrite_atomic(&link, b"text", links).unwrap();
            assert!(!nowhere.exists(), "nothing is created where the link pointed");
            assert!(std::fs::symlink_metadata(&link).unwrap().is_file());
            assert_eq!(std::fs::read(&link).unwrap(), b"text");
        }
    }

    #[test]
    fn concurrent_writers_of_one_path_all_succeed_and_leave_one_whole_file() {
        // Threads of one process (as aw's compile cache and parallel tests
        // have) and other processes may write the same cache file at once.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache/compiled/component");
        let contents: Vec<Vec<u8>> = (0..16u8).map(|n| vec![n; 256 * 1024]).collect();
        std::thread::scope(|scope| {
            for bytes in &contents {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..8 {
                        write_atomic(path, bytes).unwrap();
                    }
                });
            }
        });
        assert!(
            contents.contains(&std::fs::read(&path).unwrap()),
            "a whole write, not a mix"
        );
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no temporary files are left behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_dirs_are_owner_only_even_when_they_existed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache/compiled");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_directory_is_not_private() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("compiled");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = create_private_dir(&link).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_regular_and_not_writable_by_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.cwasm");
        std::fs::write(&file, b"x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(is_private_file(&file));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o664)).unwrap();
        assert!(!is_private_file(&file), "group-writable");
        let link = dir.path().join("b.cwasm");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(!is_private_file(&link), "a link");
        assert!(!is_private_file(&dir.path().join("missing")));
    }
}
