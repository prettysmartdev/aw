//! The directories the manifest granted this hook, and the paths in them.

use std::path::{Component, Path, PathBuf};

/// The guest paths of the directories granted to this hook with
/// `permissions.fs`, in manifest order. A grant without `guest` is seen at
/// its host path, symbolic links resolved, so its guest path is also the
/// path programs the hook starts see. Empty when the hook has no file
/// access.
pub fn granted_dirs() -> Vec<String> {
    crate::bindings::wasi::filesystem::preopens::get_directories()
        .into_iter()
        .map(|(_, path)| path)
        .collect()
}

/// `path` with `.` dropped and each `..` taking off the part before it. A
/// `..` with nothing left to take off is dropped, so an absolute path stays
/// absolute and a relative path loses its leading `..`.
///
/// It works on the path's text alone: it reads no file and follows no
/// symbolic link, so the result can name another file than `path` does. It
/// says nothing about what the hook may reach; aw enforces the hook's `fs`
/// grants on every file it opens.
///
/// ```
/// use std::path::Path;
///
/// assert_eq!(aw::fs::normalize("/work/./src/../a.txt"), Path::new("/work/a.txt"));
/// assert_eq!(aw::fs::normalize("/work/../../etc"), Path::new("/etc"));
/// assert_eq!(aw::fs::normalize("../a.txt"), Path::new("a.txt"));
/// ```
pub fn normalize(path: impl AsRef<Path>) -> PathBuf {
    let mut normal = PathBuf::new();
    for part in path.as_ref().components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalize() {
        for (path, normal) in [
            ("/work/a.txt", "/work/a.txt"),
            ("/work/./src/../a.txt", "/work/a.txt"),
            ("./a/./b/", "a/b"),
            // Nothing is above the root.
            ("/work/../../etc", "/etc"),
            ("/..", "/"),
            // A relative path has nothing to take off either.
            ("../a.txt", "a.txt"),
            ("a/../../b", "b"),
            ("..", ""),
            ("", ""),
        ] {
            assert_eq!(normalize(path), PathBuf::from(normal), "{path}");
        }
    }
}
