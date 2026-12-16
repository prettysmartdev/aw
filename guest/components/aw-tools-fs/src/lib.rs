//! Tools that read, write, list, edit and delete files in the directories
//! the hook is granted. Relative paths are in the first granted directory, and
//! results name files by absolute path. A directory granted without a
//! `guest` path is seen at its host path, so those are the paths the shell
//! and the user see too.
//!
//! ```toml
//! [[hook]]
//! name = "fs"
//! kind = "tools"
//! path = "components/aw_tools_fs.wasm"
//! permissions = { fs = [{ host = "{cwd}", mode = "rw" }] }
//! ```

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

/// The most characters `read_file` returns, so one file cannot fill the
/// model's context.
const MAX_READ: usize = 100_000;

/// The hook's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Files {
    /// The directory relative paths are in, as the hook sees it; by default
    /// the first granted directory.
    root: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct ReadFile {
    /// The file: an absolute path, as the shell names it, or one relative
    /// to the working directory.
    path: String,
    /// The first line to read, counting from 1.
    offset: Option<usize>,
    /// How many lines to read.
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct WriteFile {
    /// The file: an absolute path, as the shell names it, or one relative
    /// to the working directory.
    path: String,
    /// The whole new content of the file.
    content: String,
}

#[derive(Deserialize, JsonSchema)]
struct ListDir {
    /// The directory: an absolute path, as the shell names it, or one
    /// relative to the working directory; the working directory itself when
    /// left out.
    path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct EditFile {
    /// The file: an absolute path, as the shell names it, or one relative
    /// to the working directory.
    path: String,
    /// The exact text to replace. It must occur exactly once in the file.
    old_text: String,
    /// The text to put in its place.
    new_text: String,
}

#[derive(Deserialize, JsonSchema)]
struct DeleteFile {
    /// The file: an absolute path, as the shell names it, or one relative
    /// to the working directory.
    path: String,
}

#[aw::tools(permissions(fs = [{ mode = "rw" }]))]
impl Files {
    /// Reads a text file. Long files can be read in parts with `offset` and
    /// `limit`, in lines.
    fn read_file(&self, args: ReadFile) -> Result<String, String> {
        let path = self.resolve(&args.path)?;
        let text = fs::read_to_string(&path).map_err(|error| failed("read", &path, &error))?;
        let text = match (args.offset, args.limit) {
            (None, None) => text,
            (offset, limit) => {
                let skip = offset.unwrap_or(1).saturating_sub(1);
                let lines = text.lines().skip(skip);
                match limit {
                    Some(limit) => lines.take(limit).collect::<Vec<_>>().join("\n"),
                    None => lines.collect::<Vec<_>>().join("\n"),
                }
            }
        };
        Ok(truncate(text))
    }

    /// Creates or replaces a file with the given content, creating its
    /// directory if needed.
    fn write_file(&self, args: WriteFile) -> Result<String, String> {
        let path = self.resolve(&args.path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| failed("create the directory of", &path, &error))?;
        }
        fs::write(&path, &args.content).map_err(|error| failed("write", &path, &error))?;
        Ok(format!(
            "wrote {} lines to {}",
            args.content.lines().count(),
            path.display()
        ))
    }

    /// Lists a directory: one entry per line, directories ending in `/`.
    fn list_dir(&self, args: ListDir) -> Result<String, String> {
        let path = self.resolve(args.path.as_deref().unwrap_or("."))?;
        let mut entries = fs::read_dir(&path)
            .map_err(|error| failed("list", &path, &error))?
            .map(|entry| {
                let entry = entry.map_err(|error| failed("list", &path, &error))?;
                let mut name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    name.push('/');
                }
                Ok(name)
            })
            .collect::<Result<Vec<_>, String>>()?;
        entries.sort();
        if entries.is_empty() {
            return Ok(format!("{} is empty", path.display()));
        }
        Ok(entries.join("\n"))
    }

    /// Replaces one exact piece of text in a file.
    fn edit_file(&self, args: EditFile) -> Result<String, String> {
        if args.old_text.is_empty() {
            return Err("`old_text` is empty; give the exact text to replace".to_string());
        }
        let path = self.resolve(&args.path)?;
        let text = fs::read_to_string(&path).map_err(|error| failed("read", &path, &error))?;
        match text.matches(&args.old_text).count() {
            0 => Err(format!(
                "`old_text` does not occur in {}; read the file and copy the text exactly",
                path.display()
            )),
            1 => {
                fs::write(&path, text.replacen(&args.old_text, &args.new_text, 1))
                    .map_err(|error| failed("write", &path, &error))?;
                Ok(format!("edited {}", path.display()))
            }
            count => Err(format!(
                "`old_text` occurs {count} times in {}; include more of the text around it so it occurs once",
                path.display()
            )),
        }
    }

    /// Deletes one file. A symbolic link is removed itself; what it points
    /// to is left alone. Directories are not deleted, and a file that does
    /// not exist is an error.
    fn delete_file(&self, args: DeleteFile) -> Result<String, String> {
        // Preserve `..` so the sandbox checks every step before we unlink anything.
        let path = self.absolute_path(&args.path)?;
        let meta = fs::symlink_metadata(&path).map_err(|error| failed_at("delete", &path, &error))?;
        if meta.is_dir() {
            return Err(format!(
                "could not delete {}: it is a directory; `delete_file` deletes only files",
                path.display()
            ));
        }
        fs::remove_file(&path).map_err(|error| failed_at("delete", &path, &error))?;
        if meta.is_symlink() {
            Ok(format!(
                "deleted the symbolic link {}; what it pointed to is unchanged",
                path.display()
            ))
        } else {
            Ok(format!("deleted {}", path.display()))
        }
    }
}

impl Files {
    /// The absolute path `path` names: as it is, or in the root.
    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        Ok(normalize(&self.absolute_path(path)?))
    }

    fn absolute_path(&self, path: &str) -> Result<PathBuf, String> {
        let root = self
            .root
            .clone()
            .or_else(|| aw::fs::granted_dirs().into_iter().next())
            .ok_or_else(|| "this hook was granted no directory; grant one with `permissions.fs`".to_string())?;
        Ok(Path::new(&root).join(path))
    }
}

/// `path` without `.` and with `..` applied, so error messages and the
/// sandbox see the same path.
fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// [`failed`], except that a path outside every granted directory says so
/// rather than that it does not exist. The sandbox refuses such a path
/// either way; this only names the reason.
fn failed_at(action: &str, path: &Path, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound && !inside(path, &aw::fs::granted_dirs()) {
        return format!(
            "could not {action} {}: it is outside the directories this hook may use",
            path.display()
        );
    }
    failed(action, path, error)
}

/// Whether `path` is in one of the directories `granted`.
fn inside(path: &Path, granted: &[String]) -> bool {
    granted.iter().any(|dir| path.starts_with(normalize(Path::new(dir))))
}

/// What went wrong, in words the model can act on.
fn failed(action: &str, path: &Path, error: &io::Error) -> String {
    let reason = match error.kind() {
        io::ErrorKind::NotFound => "it does not exist".to_string(),
        io::ErrorKind::PermissionDenied => {
            "it is outside the directories this hook may use, or read-only; symbolic links do not lead out of them"
                .to_string()
        }
        io::ErrorKind::IsADirectory => "it is a directory".to_string(),
        io::ErrorKind::NotADirectory => "it is not a directory".to_string(),
        io::ErrorKind::InvalidData => "it is not UTF-8 text".to_string(),
        _ => error.to_string(),
    };
    format!("could not {action} {}: {reason}", path.display())
}

fn truncate(mut text: String) -> String {
    if let Some((cut, _)) = text.char_indices().nth(MAX_READ) {
        text.truncate(cut);
        text.push_str("\n[truncated: read the rest with `offset` and `limit`]");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalize() {
        assert_eq!(
            normalize(Path::new("/work/./src/../a.txt")),
            PathBuf::from("/work/a.txt")
        );
        assert_eq!(normalize(Path::new("/work/../../etc")), PathBuf::from("/etc"));
    }

    #[test]
    fn paths_are_inside_a_grant_only_below_it() {
        let granted = ["/work".to_string(), "/data/".to_string()];
        assert!(inside(Path::new("/work/a.txt"), &granted));
        assert!(inside(Path::new("/work"), &granted));
        assert!(inside(Path::new("/data/x/y"), &granted));
        assert!(!inside(Path::new("/workshop/a.txt"), &granted));
        assert!(!inside(Path::new("/etc/passwd"), &granted));
        assert!(!inside(Path::new("/"), &granted));
    }

    #[test]
    fn long_reads_are_truncated() {
        let text = truncate("x".repeat(MAX_READ + 5));
        assert!(text.ends_with("`limit`]"));
        assert_eq!(truncate("short".into()), "short");
    }
}
