//! The session record, `session.json`: what a session ran, so it can be
//! resumed, and [`SessionStore`], which finds the sessions that have one.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::{CONVERSATION_FILE, LOCK_FILE};

/// The session's record in its directory.
pub const RECORD_FILE: &str = "session.json";

/// The version of the record this build writes and reads.
pub const RECORD_VERSION: u32 = 1;

/// The fewest characters of a session's id that name it: a UUIDv7 starts
/// with its time, so a shorter prefix says little.
pub const MIN_ID_PREFIX: usize = 8;

/// What a session runs and where it last ran: `session.json`, written when
/// the session is built and again when it is resumed.
///
/// Paths are text, as `docs/06-wit-interfaces.md` documents the file; one
/// that is not UTF-8 is written with replacement characters, and then no
/// longer names its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// The session's id, the name of its directory.
    pub id: String,
    /// When it was first started, as [`rfc3339_millis`](crate::rfc3339_millis)
    /// writes it.
    pub created: String,
    /// The directory aw was last started in to run it.
    pub cwd: PathBuf,
    /// The manifest it runs.
    pub manifest: RecordedManifest,
    /// The driver that last ran it.
    pub driver: RecordedDriver,
}

/// The manifest of a [`SessionRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedManifest {
    /// Its file, absolute.
    pub path: PathBuf,
    /// Its label: the name of a named manifest, else its file's stem.
    pub name: String,
    /// Whether the user chose it. False for one that needs approval
    /// (`security.md` rule 26). It repeats how the manifest was found and
    /// approves nothing.
    pub chosen: bool,
}

/// The driver of a [`SessionRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedDriver {
    /// The hook's name.
    pub hook: String,
    /// Its component's SHA-256, as 64 lowercase hex digits.
    pub digest: String,
}

/// The file: the record with its version first.
#[derive(Serialize)]
struct Versioned<'a> {
    version: u32,
    #[serde(flatten)]
    record: &'a SessionRecord,
}

/// A session's record could not be read.
#[derive(Debug, thiserror::Error)]
pub enum SessionRecordError {
    /// The file could not be read.
    #[error("could not read {}", path.display())]
    Io {
        /// The record.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// A later aw wrote it.
    #[error("the session record {} has format version {version}, which this aw does not read", path.display())]
    UnknownVersion {
        /// The record.
        path: PathBuf,
        /// The version it states.
        version: u64,
    },
    /// It is not a record aw wrote.
    #[error("the session record {} is not valid: {reason}", path.display())]
    Invalid {
        /// The record.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
}

impl SessionRecord {
    /// Reads the record of the session in `session_dir`; none when it has
    /// none, as a session from before aw wrote them.
    pub fn load(session_dir: &Path) -> Result<Option<Self>, SessionRecordError> {
        #[derive(Deserialize)]
        struct Version {
            version: u64,
        }
        let path = session_dir.join(RECORD_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(SessionRecordError::Io { path, source }),
        };
        let invalid = |error: serde_json::Error| SessionRecordError::Invalid {
            path: path.clone(),
            reason: error.to_string(),
        };
        // The version first, so a newer record is never half-read.
        let Version { version } = serde_json::from_slice(&bytes).map_err(invalid)?;
        if version != u64::from(RECORD_VERSION) {
            return Err(SessionRecordError::UnknownVersion { path, version });
        }
        serde_json::from_slice(&bytes).map(Some).map_err(invalid)
    }

    /// Writes the record to `session_dir`, for its owner only, through a
    /// temporary file and a rename.
    pub fn save(&self, session_dir: &Path) -> io::Result<()> {
        let mut text = serde_json::to_vec(&Versioned {
            version: RECORD_VERSION,
            record: self,
        })?;
        text.push(b'\n');
        crate::write_atomic_private(&session_dir.join(RECORD_FILE), &text)
    }
}

/// `path` as a record holds it: text, whatever its bytes.
pub fn recorded_path(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().into_owned())
}

/// Whether `a` and `b` are the same file or directory, links resolved.
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The sessions kept in one or more state directories.
#[derive(Debug, Clone, Default)]
pub struct SessionStore {
    state_dirs: Vec<PathBuf>,
}

/// A session that has a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSession {
    /// Its id.
    pub id: String,
    /// The state directory that holds it.
    pub state_dir: PathBuf,
    /// Its record.
    pub record: SessionRecord,
}

impl StoredSession {
    /// Its directory.
    pub fn dir(&self) -> PathBuf {
        sessions_dir(&self.state_dir).join(&self.id)
    }

    /// When it was last used: when its conversation was last written, or
    /// its record when nothing was said yet.
    pub fn last_used(&self) -> SystemTime {
        let modified = |file: &str| self.dir().join(file).metadata().and_then(|file| file.modified());
        modified(CONVERSATION_FILE)
            .or_else(|_| modified(RECORD_FILE))
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }

    /// Whether its conversation has a message, without reading all of it.
    pub fn has_messages(&self) -> bool {
        let Ok(file) = File::open(self.dir().join(CONVERSATION_FILE)) else {
            return false;
        };
        // The line after the header.
        let line = BufReader::new(file).split(b'\n').nth(1);
        line.and_then(Result::ok)
            .is_some_and(|line| serde_json::from_slice::<serde_json::Value>(&line).is_ok())
    }

    /// Whether an aw is using it now. It never waits and creates nothing.
    pub fn in_use(&self) -> bool {
        File::open(self.dir().join(LOCK_FILE))
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)))
    }
}

/// No one session answers to an id.
#[derive(Debug, thiserror::Error)]
pub enum SessionLookupError {
    /// The prefix is shorter than [`MIN_ID_PREFIX`].
    #[error("`{prefix}` is shorter than {MIN_ID_PREFIX} characters")]
    TooShort {
        /// The prefix.
        prefix: String,
    },
    /// No session's id starts with the prefix.
    #[error("no session matches `{prefix}`")]
    NotFound {
        /// The prefix.
        prefix: String,
    },
    /// The one session that matches has no record: an aw from before
    /// records made it.
    #[error("session {id} has no {RECORD_FILE}")]
    Unrecorded {
        /// The session.
        id: String,
    },
    /// Several sessions' ids start with the prefix.
    #[error("`{prefix}` matches {} sessions", ids.len())]
    Several {
        /// The prefix.
        prefix: String,
        /// Their ids, oldest first.
        ids: Vec<String>,
    },
    /// The session's record cannot be read.
    #[error(transparent)]
    Record(#[from] SessionRecordError),
}

fn sessions_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("sessions")
}

impl SessionStore {
    /// The sessions in `state_dirs`; a directory named twice counts once.
    pub fn new(state_dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for dir in state_dirs {
            if !dirs.iter().any(|known| same_path(known, &dir)) {
                dirs.push(dir);
            }
        }
        Self { state_dirs: dirs }
    }

    /// Every session directory: its state directory and id.
    fn ids(&self) -> impl Iterator<Item = (&PathBuf, String)> {
        self.state_dirs.iter().flat_map(|state| {
            std::fs::read_dir(sessions_dir(state))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .filter_map(move |entry| Some((state, entry.file_name().into_string().ok()?)))
        })
    }

    /// The session whose id is `prefix` or, when only one does, starts with
    /// it. A session without a record is passed over while another matches.
    pub fn find(&self, prefix: &str) -> Result<StoredSession, SessionLookupError> {
        let wanted = prefix.to_ascii_lowercase();
        if wanted.chars().count() < MIN_ID_PREFIX {
            return Err(SessionLookupError::TooShort {
                prefix: prefix.to_string(),
            });
        }
        let (recorded, unrecorded): (Vec<_>, Vec<_>) = self
            .ids()
            .filter(|(_, id)| id.starts_with(&wanted))
            .partition(|(state, id)| sessions_dir(state).join(id).join(RECORD_FILE).exists());
        let ids: BTreeSet<String> = recorded.iter().map(|(_, id)| id.clone()).collect();
        match (recorded.first(), ids.len()) {
            (Some((state, id)), 1) => {
                let missing = || SessionLookupError::Unrecorded { id: id.clone() };
                let record = SessionRecord::load(&sessions_dir(state).join(id))?.ok_or_else(missing)?;
                Ok(StoredSession {
                    id: id.clone(),
                    state_dir: (*state).clone(),
                    record,
                })
            }
            (Some(_), _) => Err(SessionLookupError::Several {
                prefix: prefix.to_string(),
                ids: ids.into_iter().collect(),
            }),
            (None, _) => Err(match unrecorded.as_slice() {
                [(_, id)] => SessionLookupError::Unrecorded { id: id.clone() },
                _ => SessionLookupError::NotFound {
                    prefix: prefix.to_string(),
                },
            }),
        }
    }

    /// Every session that can be resumed, the most recently used first:
    /// those with a record this aw reads.
    pub fn list(&self) -> Vec<StoredSession> {
        let mut sessions: Vec<(SystemTime, StoredSession)> = self
            .ids()
            .filter_map(|(state, id)| {
                let record = SessionRecord::load(&sessions_dir(state).join(&id)).ok()??;
                let session = StoredSession {
                    id,
                    state_dir: state.clone(),
                    record,
                };
                Some((session.last_used(), session))
            })
            .collect();
        sessions.sort_by(|(a_time, a), (b_time, b)| (b_time, &b.id).cmp(&(a_time, &a.id)));
        sessions.into_iter().map(|(_, session)| session).collect()
    }

    /// The most recently used session of the manifest at `manifest` that
    /// was started in `cwd` and has at least one message.
    pub fn last(&self, manifest: &Path, cwd: &Path) -> Option<StoredSession> {
        self.list().into_iter().find(|session| {
            same_path(&session.record.manifest.path, manifest)
                && same_path(&session.record.cwd, cwd)
                && session.has_messages()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{ConversationLog, Message, Part, Role, SessionLock};
    use super::*;

    const A: &str = "0193f3c2-0000-7000-8000-00000000000a";
    const B: &str = "0193f3c2-0000-7000-8000-00000000000b";
    const C: &str = "0193f3c3-0000-7000-8000-00000000000c";

    fn record(id: &str, manifest: &Path, cwd: &Path) -> SessionRecord {
        SessionRecord {
            id: id.into(),
            created: "2026-12-24T10:00:00.000Z".into(),
            cwd: cwd.to_path_buf(),
            manifest: RecordedManifest {
                path: manifest.to_path_buf(),
                name: "aw".into(),
                chosen: false,
            },
            driver: RecordedDriver {
                hook: "driver".into(),
                digest: "ab".repeat(32),
            },
        }
    }

    /// Adds a session last used `age` seconds before a fixed time, with a
    /// message when `said`.
    fn add(state: &Path, record: &SessionRecord, age: u64, said: bool) {
        let dir = sessions_dir(state).join(&record.id);
        record.save(&dir).unwrap();
        let (mut log, _) = ConversationLog::open(&dir).unwrap();
        log.replace(&[]).unwrap();
        if said {
            log.append(&[Message {
                role: Role::User,
                parts: vec![Part::Text { text: "hi".into() }],
            }])
            .unwrap();
        }
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 - age);
        let file = File::options().write(true).open(dir.join(CONVERSATION_FILE)).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn a_record_round_trips_as_documented_for_its_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let written = record(A, Path::new("/p/aw.toml"), Path::new("/p"));
        assert_eq!(SessionRecord::load(dir.path()).unwrap(), None);
        written.save(dir.path()).unwrap();
        assert_eq!(SessionRecord::load(dir.path()).unwrap(), Some(written.clone()));
        let path = dir.path().join(RECORD_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(r#"{"version":1,"id":"0193f3c2-"#), "{text}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            serde_json::json!({
                "version": 1,
                "id": A,
                "created": "2026-12-24T10:00:00.000Z",
                "cwd": "/p",
                "manifest": {"path": "/p/aw.toml", "name": "aw", "chosen": false},
                "driver": {"hook": "driver", "digest": "ab".repeat(32)},
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn an_unknown_version_and_a_broken_record_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RECORD_FILE);
        // A newer record is refused for its version, whatever else changed.
        std::fs::write(&path, r#"{"version":2,"id":7}"#).unwrap();
        let error = SessionRecord::load(dir.path()).unwrap_err();
        assert!(matches!(error, SessionRecordError::UnknownVersion { version: 2, .. }));
        assert_eq!(
            error.to_string(),
            format!(
                "the session record {} has format version 2, which this aw does not read",
                path.display()
            )
        );
        for text in ["", "{}", r#"{"version":1,"id":"x"}"#] {
            std::fs::write(&path, text).unwrap();
            assert!(
                matches!(SessionRecord::load(dir.path()), Err(SessionRecordError::Invalid { .. })),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_session_is_found_by_a_prefix_only_it_has() {
        let state = tempfile::tempdir().unwrap();
        let (manifest, cwd) = (Path::new("/p/aw.toml"), Path::new("/p"));
        for id in [A, B, C] {
            add(state.path(), &record(id, manifest, cwd), 0, true);
        }
        let store = SessionStore::new([state.path().to_path_buf(), state.path().to_path_buf()]);
        assert_eq!(store.find(A).unwrap().id, A);
        assert_eq!(store.find("0193F3C3").unwrap().id, C, "one match, in any case");
        assert_eq!(store.find(C).unwrap().dir(), state.path().join("sessions").join(C));
        assert!(matches!(store.find("0193f3c2"), Err(SessionLookupError::Several { ids, .. }) if ids == [A, B]));
        assert!(matches!(
            store.find("0193f3c4"),
            Err(SessionLookupError::NotFound { .. })
        ));
        assert!(matches!(
            store.find("0193f3c"),
            Err(SessionLookupError::TooShort { .. })
        ));
        assert!(matches!(store.find(""), Err(SessionLookupError::TooShort { .. })));
        assert!(matches!(
            store.find("../../../etc"),
            Err(SessionLookupError::NotFound { .. })
        ));
    }

    #[test]
    fn a_session_without_a_record_cannot_be_found_or_listed() {
        let state = tempfile::tempdir().unwrap();
        let old = sessions_dir(state.path()).join(B);
        std::fs::create_dir_all(&old).unwrap();
        let store = SessionStore::new([state.path().to_path_buf()]);
        assert!(matches!(store.find("0193f3c2"), Err(SessionLookupError::Unrecorded { id }) if id == B));
        assert!(store.list().is_empty());
        add(
            state.path(),
            &record(A, Path::new("/p/aw.toml"), Path::new("/p")),
            0,
            true,
        );
        assert_eq!(store.find("0193f3c2").unwrap().id, A);
        std::fs::write(old.join(RECORD_FILE), r#"{"version":9}"#).unwrap();
        assert!(matches!(
            store.find(B),
            Err(SessionLookupError::Record(SessionRecordError::UnknownVersion { .. }))
        ));
        assert_eq!(store.list().len(), 1);
    }

    #[test]
    fn last_is_the_newest_of_the_manifest_and_directory_with_a_message() {
        let state = tempfile::tempdir().unwrap();
        let place = tempfile::tempdir().unwrap();
        let (here, there) = (place.path().join("here"), place.path().join("there"));
        for dir in [&here, &there] {
            std::fs::create_dir(dir).unwrap();
        }
        let (manifest, other) = (here.join("aw.toml"), here.join("other.toml"));
        std::fs::write(&manifest, "").unwrap();
        std::fs::write(&other, "").unwrap();
        let id = |n: u32| format!("0193f3c2-0000-7000-8000-{n:012}");
        let store = SessionStore::new([state.path().to_path_buf()]);
        assert_eq!(store.last(&manifest, &here), None);
        add(state.path(), &record(&id(1), &manifest, &here), 50, true);
        // Made earlier, used later.
        add(state.path(), &record(&id(0), &manifest, &here), 40, true);
        add(state.path(), &record(&id(2), &other, &here), 30, true);
        add(state.path(), &record(&id(3), &manifest, &there), 20, true);
        add(state.path(), &record(&id(4), &manifest, &here), 10, false);
        assert_eq!(store.last(&manifest, &here).unwrap().id, id(0));
        assert_eq!(store.last(&manifest, &there).unwrap().id, id(3));
        #[cfg(unix)]
        {
            let link = place.path().join("link");
            std::os::unix::fs::symlink(&here, &link).unwrap();
            assert_eq!(store.last(&link.join("aw.toml"), &link).unwrap().id, id(0));
        }
        let listed: Vec<String> = store.list().into_iter().map(|session| session.id).collect();
        assert_eq!(listed, [id(4), id(3), id(2), id(0), id(1)]);
    }

    #[test]
    fn a_session_is_in_use_while_its_lock_is_held() {
        let state = tempfile::tempdir().unwrap();
        let store = SessionStore::new([state.path().to_path_buf()]);
        add(
            state.path(),
            &record(A, Path::new("/p/aw.toml"), Path::new("/p")),
            0,
            true,
        );
        let session = store.find(A).unwrap();
        assert!(!session.in_use());
        assert!(!session.dir().join(LOCK_FILE).exists(), "looking creates nothing");
        let lock = SessionLock::acquire(&session.dir()).unwrap();
        assert!(session.in_use());
        drop(lock);
        assert!(!session.in_use());
    }
}
