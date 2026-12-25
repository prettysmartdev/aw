//! A system prompt from the config or from a file: middleware that puts its
//! text in front of the system prompts the context hooks below it add. The
//! file is read for each request, so an edit applies from the next one.
//!
//! ```toml
//! [[hook]]
//! name = "project"
//! source = "aw:context-system@0.2"
//! config = { file = "AGENTS.md", required = false }
//! permissions = { fs = [{ host = "{cwd}", mode = "ro" }] }
//! ```

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use aw::prelude::*;
use serde::Deserialize;

/// The largest file used, in bytes. A larger one is refused whole, never
/// cut.
const MAX_FILE: usize = 64 * 1024;

/// The last warning logged. It is kept in the hook's state, so an instance
/// that replaces this one does not repeat it.
const WARNED: aw::State<String> = aw::State::new("warned");

/// The hook's config, as the manifest gives it.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The prompt, as written. Set `text` or `file`, not both.
    text: Option<String>,
    /// A UTF-8 file of at most 64 KiB to read the prompt from, for each
    /// request: an absolute path, or one relative to the hook's first
    /// granted directory. Its directory must be granted in
    /// `permissions.fs`.
    file: Option<String>,
    /// Whether a `file` that is missing or cannot be used fails the
    /// request. With `false`, a missing file adds nothing, and one that
    /// cannot be used adds nothing and is logged once as a warning.
    #[serde(default = "default_required")]
    #[config(default = true)]
    required: bool,
}

fn default_required() -> bool {
    true
}

/// The hook: where its prompt comes from.
#[derive(Debug, Deserialize)]
#[serde(try_from = "Config")]
enum System {
    /// The prompt itself.
    Text(String),
    /// The file that holds it.
    File { file: String, required: bool },
}

impl TryFrom<Config> for System {
    type Error = String;

    fn try_from(config: Config) -> Result<Self, String> {
        match (config.text, config.file) {
            (Some(_), Some(_)) => {
                Err("set `text` or `file`, not both: add another hook of this component for another prompt".to_string())
            }
            (None, None) => {
                Err("set `text` to the prompt, or `file` to a file to read it from, such as \"AGENTS.md\"".to_string())
            }
            (Some(text), None) => Ok(System::Text(text)),
            (None, Some(file)) => Ok(System::File {
                file,
                required: config.required,
            }),
        }
    }
}

#[aw::hook(permissions(fs = [{ mode = "ro" }]))]
impl Context for System {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        match self.prompt(&aw::fs::granted_dirs()).map_err(aw::Error::Backend)? {
            Prompt::Add(text) => req.system.insert(0, text),
            Prompt::Nothing => {}
            Prompt::Warn(warning) => warn_once(&warning),
        }
        Ok(req)
    }
}

/// What the hook does for one request.
#[derive(Debug, Clone, PartialEq)]
enum Prompt {
    /// Adds this text.
    Add(String),
    /// Adds nothing, and says nothing.
    Nothing,
    /// Adds nothing, and logs this warning unless it was logged already.
    Warn(String),
}

/// Why a file gave no text.
enum Unread {
    Missing,
    Unusable(String),
}

impl System {
    /// The prompt for a request, or why the request fails. `granted` holds
    /// the hook's granted directories, as it sees them.
    fn prompt(&self, granted: &[String]) -> Result<Prompt, String> {
        let (file, required) = match self {
            System::Text(text) => return Ok(added(text.clone())),
            System::File { file, required } => (file, *required),
        };
        let path = locate(file, granted);
        let (missing, reason) = match read(&path, granted) {
            Ok(text) => return Ok(added(text)),
            Err(Unread::Missing) => (true, "it does not exist".to_string()),
            Err(Unread::Unusable(reason)) => (false, reason),
        };
        let problem = format!("could not read the prompt file {}: {reason}", path.display());
        match (required, missing) {
            (true, _) => Err(problem),
            (false, true) => Ok(Prompt::Nothing),
            (false, false) => Ok(Prompt::Warn(format!("{problem}; requests go without it"))),
        }
    }
}

/// `text` as it is, or nothing when it is only white space.
fn added(text: String) -> Prompt {
    if text.trim().is_empty() {
        Prompt::Nothing
    } else {
        Prompt::Add(text)
    }
}

/// Where `file` is: an absolute path as written, any other in the first
/// `granted` directory, with `.` and `..` applied, so the sandbox and the
/// messages see the same path. Without a granted directory a relative path
/// stays relative.
fn locate(file: &str, granted: &[String]) -> PathBuf {
    let path = match granted.first() {
        Some(first) => Path::new(first).join(file),
        None => PathBuf::from(file),
    };
    normalize(&path)
}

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

/// The text of the file at `path`.
fn read(path: &Path, granted: &[String]) -> Result<String, Unread> {
    let bytes = read_bytes(path).map_err(|error| unread(path, &error, granted))?;
    if bytes.len() > MAX_FILE {
        return Err(Unread::Unusable("it is larger than 64 KiB".to_string()));
    }
    String::from_utf8(bytes).map_err(|_| Unread::Unusable("it is not UTF-8 text".to_string()))
}

/// The file's bytes: at most one more than [`MAX_FILE`], which is enough to
/// tell that it is too large.
fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    if file.metadata()?.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Why the file system refused `path`. The sandbox answers for a path
/// outside every granted directory as for one that does not exist; this
/// only tells the two apart, so the user learns which grant is missing.
fn unread(path: &Path, error: &io::Error, granted: &[String]) -> Unread {
    let refused = matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied);
    if refused && !inside(path, granted) {
        return Unread::Unusable(outside(path, granted));
    }
    Unread::Unusable(match error.kind() {
        io::ErrorKind::NotFound => return Unread::Missing,
        io::ErrorKind::PermissionDenied => {
            "reading it is not permitted; a symbolic link that leads out of the granted directory is not followed"
                .to_string()
        }
        io::ErrorKind::IsADirectory => "it is a directory".to_string(),
        _ => error.to_string(),
    })
}

/// Whether `path` is in one of the directories `granted`.
fn inside(path: &Path, granted: &[String]) -> bool {
    granted.iter().any(|dir| path.starts_with(normalize(Path::new(dir))))
}

/// That no granted directory holds `path`, and the grant that would.
fn outside(path: &Path, granted: &[String]) -> String {
    let (why, host) = if path.is_absolute() {
        let why = if granted.is_empty() {
            "the hook is granted no directory".to_string()
        } else {
            format!(
                "it is outside the directories the hook is granted ({})",
                granted.join(", ")
            )
        };
        (why, path.parent().unwrap_or(path).to_string_lossy())
    } else {
        let why = "a relative `file` is read in the hook's first granted directory, and it is granted none";
        (why.to_string(), "{cwd}".into())
    };
    format!("{why}; add `{{ host = {host:?}, mode = \"ro\" }}` to its `permissions.fs`")
}

/// Logs `warning`, unless it is the last one this hook logged in the
/// session: the file is read again for every request.
fn warn_once(warning: &str) {
    // A state that cannot be read or written costs a repeated warning, not
    // the request.
    if WARNED.get().ok().flatten().as_deref() == Some(warning) {
        return;
    }
    aw::log!(warn, "{warning}");
    let _ = WARNED.set(&warning.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configure(config: &str) -> Result<System, String> {
        serde_json::from_str(config).map_err(|error| error.to_string())
    }

    /// An empty directory for one test, as the only granted one.
    fn granted(test: &str) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!("aw-context-system-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        vec![dir.to_string_lossy().into_owned()]
    }

    /// What a hook reading `AGENTS.md` does, with `required` on and off.
    fn both(granted: &[String]) -> (Result<Prompt, String>, Result<Prompt, String>) {
        let hook = |required| System::File {
            file: "AGENTS.md".to_string(),
            required,
        };
        (hook(true).prompt(granted), hook(false).prompt(granted))
    }

    /// Checks that an unusable `AGENTS.md` fails a required hook with
    /// `reason`, and warns with it otherwise.
    fn assert_unusable(granted: &[String], reason: &str) {
        let problem = format!("could not read the prompt file {}/AGENTS.md: {reason}", granted[0]);
        let (required, optional) = both(granted);
        assert_eq!(required, Err(problem.clone()));
        assert_eq!(optional, Ok(Prompt::Warn(format!("{problem}; requests go without it"))));
    }

    #[test]
    fn exactly_one_of_text_and_file_is_set() {
        assert!(matches!(configure(r#"{"text": "Be brief."}"#), Ok(System::Text(text)) if text == "Be brief."));
        assert!(matches!(
            configure(r#"{"file": "AGENTS.md"}"#),
            Ok(System::File { file, required: true }) if file == "AGENTS.md"
        ));
        assert!(matches!(
            configure(r#"{"file": "AGENTS.md", "required": false}"#),
            Ok(System::File { required: false, .. })
        ));
        assert_eq!(
            configure(r#"{"text": "Be brief.", "file": "AGENTS.md"}"#).unwrap_err(),
            "set `text` or `file`, not both: add another hook of this component for another prompt"
        );
        assert_eq!(
            configure(r#"{"required": false}"#).unwrap_err(),
            "set `text` to the prompt, or `file` to a file to read it from, such as \"AGENTS.md\""
        );
    }

    #[test]
    fn text_is_added_as_written_unless_it_is_blank() {
        let add = |text: &str| System::Text(text.to_string()).prompt(&[]).unwrap();
        assert_eq!(add(" {cwd} \n"), Prompt::Add(" {cwd} \n".to_string()));
        assert_eq!(add(""), Prompt::Nothing);
        assert_eq!(add(" \n\t"), Prompt::Nothing);
    }

    #[test]
    fn a_file_is_added_as_it_is_and_read_each_time() {
        let granted = granted("read");
        let path = Path::new(&granted[0]).join("AGENTS.md");
        for text in ["# Rules\n\nUse tabs.\n", "Use spaces.\n"] {
            std::fs::write(&path, text).unwrap();
            let add = Ok(Prompt::Add(text.to_string()));
            assert_eq!(both(&granted), (add.clone(), add));
        }
        std::fs::write(&path, " \n").unwrap();
        assert_eq!(both(&granted), (Ok(Prompt::Nothing), Ok(Prompt::Nothing)));
    }

    #[test]
    fn a_missing_file_fails_or_adds_nothing_silently() {
        let granted = granted("missing");
        let (required, optional) = both(&granted);
        assert_eq!(
            required,
            Err(format!(
                "could not read the prompt file {}/AGENTS.md: it does not exist",
                granted[0]
            ))
        );
        assert_eq!(optional, Ok(Prompt::Nothing));
    }

    #[test]
    fn a_file_over_64_kib_is_refused_whole() {
        let granted = granted("size");
        let path = Path::new(&granted[0]).join("AGENTS.md");
        let largest = "a".repeat(MAX_FILE);
        std::fs::write(&path, &largest).unwrap();
        assert_eq!(both(&granted).0, Ok(Prompt::Add(largest.clone())));
        std::fs::write(&path, largest + "a").unwrap();
        assert_unusable(&granted, "it is larger than 64 KiB");
    }

    #[test]
    fn a_file_that_is_not_text_is_unusable() {
        let granted = granted("text");
        let path = Path::new(&granted[0]).join("AGENTS.md");
        std::fs::write(&path, b"caf\xe9").unwrap();
        assert_unusable(&granted, "it is not UTF-8 text");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_unusable(&granted, "it is a directory");
    }

    #[test]
    fn a_file_that_may_not_be_read_is_unusable() {
        let granted = ["/work".to_string()];
        let refused = |path: &str| match unread(Path::new(path), &io::ErrorKind::PermissionDenied.into(), &granted) {
            Unread::Unusable(reason) => reason,
            Unread::Missing => "missing".to_string(),
        };
        assert_eq!(
            refused("/work/AGENTS.md"),
            "reading it is not permitted; a symbolic link that leads out of the granted directory is not followed"
        );
        assert!(refused("/etc/AGENTS.md").starts_with("it is outside"));
    }

    #[test]
    fn a_path_outside_the_grants_names_the_grant() {
        let prompt = |file: &str, required, granted: &[&str]| {
            let granted: Vec<String> = granted.iter().map(|dir| dir.to_string()).collect();
            System::File {
                file: file.to_string(),
                required,
            }
            .prompt(&granted)
        };
        let outside = "could not read the prompt file /nowhere/prompts/team.md: it is outside the directories the \
                       hook is granted (/nowhere/work); add `{ host = \"/nowhere/prompts\", mode = \"ro\" }` to its \
                       `permissions.fs`";
        for file in ["/nowhere/prompts/team.md", "../prompts/team.md"] {
            assert_eq!(prompt(file, true, &["/nowhere/work"]).unwrap_err(), outside);
        }
        // Whether it exists cannot be told, so it is not silent.
        assert_eq!(
            prompt("/nowhere/prompts/team.md", false, &["/nowhere/work"]),
            Ok(Prompt::Warn(format!("{outside}; requests go without it")))
        );
        assert_eq!(
            prompt("/nowhere/team.md", true, &[]).unwrap_err(),
            "could not read the prompt file /nowhere/team.md: the hook is granted no directory; add `{ host = \
             \"/nowhere\", mode = \"ro\" }` to its `permissions.fs`"
        );
        assert_eq!(
            prompt("no-such-dir/team.md", true, &[]).unwrap_err(),
            "could not read the prompt file no-such-dir/team.md: a relative `file` is read in the hook's first \
             granted directory, and it is granted none; add `{ host = \"{cwd}\", mode = \"ro\" }` to its \
             `permissions.fs`"
        );
    }

    #[test]
    fn a_relative_file_is_in_the_first_granted_directory() {
        let granted = ["/work".to_string(), "/home/me".to_string()];
        assert_eq!(locate("AGENTS.md", &granted), Path::new("/work/AGENTS.md"));
        assert_eq!(locate("./docs/../AGENTS.md", &granted), Path::new("/work/AGENTS.md"));
        assert_eq!(locate("/home/me/team.md", &granted), Path::new("/home/me/team.md"));
    }
}
