//! `--resume`: finding the session to carry on and the manifest it runs,
//! and what aw says when it does.
//!
//! The checks come in this order: the session's record, the manifest
//! selection, whether the manifest is trusted ([`crate::trust`], exactly as
//! for a new session) and the session's lock, which the engine takes.

use std::path::{Path, PathBuf};

use aw_data::session::{SessionLookupError, SessionStore, StoredSession, hook_state_dir, same_path};
use aw_data::{
    AwHome, Defaults, HookKind, LocateError, Manifest, ManifestLocator, ProcessEnv, ResolvedManifest, RolePaths,
};
use aw_engine::{EngineError, Resumed};

use crate::error::AwError;
use crate::frontend::{Frontend, Notice, Status, StatusKind, count};
use crate::target::ManifestTarget;
use crate::usage::UsageError;

/// The word that names the most recently used session.
pub(crate) const LAST: &str = "last";

/// The session `wanted` (an id, a prefix of one, or `last`) names and the
/// manifest to run it with, given the manifest `target` selects.
pub(crate) fn find(
    wanted: &str,
    target: &ManifestTarget,
    env: &ProcessEnv,
    defaults: &Defaults,
) -> Result<(StoredSession, ManifestTarget), AwError> {
    if wanted == LAST {
        return last(target, env, defaults);
    }
    let home = AwHome::resolve(env)?;
    let own = state_dirs(target, env, &home);
    let store = SessionStore::new(own.iter().map(|dir| dir.path.clone()));
    let session = store.find(wanted).map_err(|error| match error {
        SessionLookupError::TooShort { prefix } => UsageError::SessionIdTooShort { given: prefix }.into(),
        SessionLookupError::NotFound { prefix } => EngineError::NoSession { id: prefix }.into(),
        SessionLookupError::Unrecorded { id } => AwError::UnrecordedSession { id },
        SessionLookupError::Several { prefix, ids } => AwError::AmbiguousSession { prefix, ids },
        SessionLookupError::Record(error) => EngineError::from(error).into(),
    })?;
    let recorded = &session.record.manifest;
    if target.path.is_some() || target.name.is_some() {
        // Named now, it is the user's choice now; it must be the session's.
        let named = ManifestLocator::new()
            .path(target.path.clone())
            .name(target.name.clone())
            .locate(env, &home)?;
        if !same_path(&named.path, &recorded.path) {
            return Err(AwError::SessionManifest {
                id: session.id,
                named: named.path,
                recorded: recorded.path.clone(),
            });
        }
        return Ok((session, target.clone()));
    }
    // Found as it was: by its name in the aw home, else by its path.
    let name = same_path(&home.manifest_path(&recorded.name), &recorded.path).then(|| recorded.name.clone());
    // `chosen` counts only from a state directory the user chose: one that
    // an unapproved manifest picked could hold any record.
    let trusted = own
        .iter()
        .any(|dir| dir.trusted && same_path(&dir.path, &session.state_dir));
    let target = ManifestTarget {
        path: name.is_none().then(|| recorded.path.clone()),
        name,
        needs_approval: !(recorded.chosen && trusted),
        directory: None,
        overrides: target.overrides.clone(),
        // Given now, or not at all: the record keeps none.
        add_dirs: target.add_dirs.clone(),
    };
    Ok((session, target))
}

/// The most recently used session of the manifest `target` selects that was
/// started in this directory and has a message.
fn last(
    target: &ManifestTarget,
    env: &ProcessEnv,
    defaults: &Defaults,
) -> Result<(StoredSession, ManifestTarget), AwError> {
    let manifest = match target.resolve_with(env, defaults.clone()) {
        Ok(manifest) => manifest,
        // Without a manifest there is no session either; first-run setup
        // would start a new one.
        Err(AwError::Locate(LocateError::NoManifest { .. })) => return Err(AwError::NoLastSession { manifest: None }),
        Err(error) => return Err(error),
    };
    SessionStore::new([manifest.paths().state_dir().to_path_buf()])
        .last(manifest.manifest_path(), env.cwd())
        .map(|session| (session, target.clone()))
        .ok_or_else(|| AwError::NoLastSession {
            manifest: Some(manifest.manifest_path().to_path_buf()),
        })
}

/// A state directory to look for sessions in.
struct StateDir {
    path: PathBuf,
    /// Whether the user chose it: with a flag, a variable, the aw home, or
    /// a manifest that is their own choice.
    trusted: bool,
}

/// Where sessions may be: the state directory of the flags, the environment
/// and the aw home, and the one the manifest `target` selects moves it to.
/// A manifest that cannot be found or read moves nothing; when the command
/// needs it, it fails then.
fn state_dirs(target: &ManifestTarget, env: &ProcessEnv, home: &AwHome) -> Vec<StateDir> {
    let resolve = |manifest: Option<&Manifest>| {
        let (paths, log) = manifest
            .map(|manifest| (manifest.paths.clone(), manifest.log.clone()))
            .unwrap_or_default();
        RolePaths::resolve(home, &target.overrides, env, &paths, &log)
            .state_dir()
            .to_path_buf()
    };
    let mut dirs = vec![StateDir {
        path: resolve(None),
        trusted: true,
    }];
    let located = ManifestLocator::new()
        .path(target.path.clone())
        .name(target.name.clone())
        .locate(env, home);
    if let Ok(located) = located
        && let Ok(manifest) = Manifest::load(&located.path)
    {
        let path = resolve(Some(&manifest));
        if !same_path(&path, &dirs[0].path) {
            dirs.push(StateDir {
                path,
                trusted: !located.needs_approval,
            });
        }
    }
    dirs
}

/// The sessions `aw ls --sessions` lists: those of the state directories
/// `target` and `env` give.
pub(crate) fn sessions(target: &ManifestTarget, env: &ProcessEnv) -> Result<Vec<StoredSession>, AwError> {
    let home = AwHome::resolve(env)?;
    Ok(SessionStore::new(state_dirs(target, env, &home).into_iter().map(|dir| dir.path)).list())
}

/// Says that session `id` of `manifest` was resumed and what its user should
/// know: that it has saved "always" approvals, and what changed
/// since it last ran.
pub(crate) fn announce(
    id: &str,
    resumed: &Resumed,
    manifest: &ResolvedManifest,
    env: &ProcessEnv,
    frontend: &mut dyn Frontend,
) {
    let info = |text: String| Status {
        kind: StatusKind::Info,
        subject: None,
        text,
        detail: None,
    };
    frontend.status(info(format!(
        "resumed session {id}, {}",
        count(resumed.messages, "message")
    )));
    let gates = remembering_gates(manifest, &manifest.paths().session_dir(id));
    if !gates.is_empty() {
        frontend.notice(Notice::Warning(format!(
            "this session has saved \"always\" approvals ({}); a new session starts without them",
            gates.join(", ")
        )));
    }
    if resumed.driver_changed {
        frontend.status(info("the driver changed since this session last ran".to_string()));
    }
    if let Some(from) = &resumed.moved_from {
        frontend.status(info(format!(
            "this session last ran in {} and now runs in {}",
            display_dir(from, env),
            display_dir(env.cwd(), env)
        )));
    }
}

/// The hooks that join only `gate` and have stored state: what a gate
/// remembers is answers.
fn remembering_gates(manifest: &ResolvedManifest, session_dir: &Path) -> Vec<String> {
    manifest
        .hooks()
        .iter()
        .filter(|hook| hook.kinds == [HookKind::Gate])
        .filter(|hook| {
            std::fs::read_dir(hook_state_dir(session_dir, &hook.name)).is_ok_and(|mut files| files.next().is_some())
        })
        .map(|hook| hook.name.clone())
        .collect()
}

/// A directory as the user knows it wherever aw was started: `~/…` under
/// the home directory, else absolute.
pub(crate) fn display_dir(dir: &Path, env: &ProcessEnv) -> String {
    match env.home_dir().and_then(|home| dir.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use aw_data::session::{ConversationLog, Message, Part, RecordedDriver, RecordedManifest, Role, SessionRecord};

    use super::*;
    use crate::run::RunCommand;

    const A: &str = "0193f3c2-0000-7000-8000-00000000000a";
    const B: &str = "0193f3c2-0000-7000-8000-00000000000b";

    const MANIFEST: &str = concat!(
        "[aw]\nmanifest = 1\ndefaults = false\n",
        "[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"x.wasm\"\n",
    );

    /// A directory with `aw.toml` and `other.toml`, and an aw home with a
    /// manifest named `work`.
    struct Place {
        _dir: tempfile::TempDir,
        root: PathBuf,
        env: ProcessEnv,
    }

    impl Place {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            for (file, text) in [
                ("here/aw.toml", MANIFEST),
                ("here/other.toml", MANIFEST),
                ("home/manifests/work.toml", MANIFEST),
                ("there/.keep", ""),
            ] {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            let env = Self::env_in(&root, "here");
            Self { _dir: dir, root, env }
        }

        fn env_in(root: &Path, cwd: &str) -> ProcessEnv {
            ProcessEnv::new(root.join(cwd))
                .with_var("AW_HOME", root.join("home").to_string_lossy())
                .with_home_dir(root)
        }

        fn state(&self) -> PathBuf {
            self.root.join("home/state")
        }

        /// Adds a session of `manifest`, run in `here`, with one message.
        fn session(&self, state: &Path, id: &str, manifest: &str, chosen: bool) {
            let dir = state.join("sessions").join(id);
            let path = self.root.join(manifest);
            let record = SessionRecord {
                id: id.into(),
                created: "2026-12-24T10:00:00.000Z".into(),
                cwd: self.root.join("here"),
                manifest: RecordedManifest {
                    name: path.file_stem().unwrap().to_string_lossy().into_owned(),
                    path,
                    chosen,
                },
                driver: RecordedDriver {
                    hook: "driver".into(),
                    digest: "0".repeat(64),
                },
            };
            record.save(&dir).unwrap();
            let (mut log, _) = ConversationLog::open(&dir).unwrap();
            log.append(&[Message {
                role: Role::User,
                parts: vec![Part::Text { text: "hi".into() }],
            }])
            .unwrap();
        }

        fn find(&self, wanted: &str, target: &ManifestTarget) -> Result<(StoredSession, ManifestTarget), AwError> {
            find(wanted, target, &self.env, &Defaults::new(Vec::new()))
        }

        fn code(&self, wanted: &str, target: &ManifestTarget) -> (&'static str, String) {
            let error = self.find(wanted, target).unwrap_err();
            (error.code(), error.to_string())
        }
    }

    fn at(path: impl Into<PathBuf>) -> ManifestTarget {
        ManifestTarget {
            path: Some(path.into()),
            ..ManifestTarget::default()
        }
    }

    fn named(name: &str) -> ManifestTarget {
        ManifestTarget {
            name: Some(name.into()),
            ..ManifestTarget::default()
        }
    }

    #[test]
    fn an_id_brings_its_manifest_and_whether_it_needs_approval() {
        let place = Place::new();
        place.session(&place.state(), A, "here/other.toml", false);
        let (session, target) = place.find("0193f3c2", &ManifestTarget::default()).unwrap();
        assert_eq!(session.id, A);
        assert_eq!(target.path, Some(place.root.join("here/other.toml")));
        assert!(target.needs_approval);
        let resolved = target.resolve_with(&place.env, Defaults::new(Vec::new())).unwrap();
        assert!(resolved.needs_approval(), "approved as when aw found it");

        place.session(&place.state(), A, "home/manifests/work.toml", true);
        let (_, target) = place.find(A, &ManifestTarget::default()).unwrap();
        assert_eq!((target.path, target.name.as_deref()), (None, Some("work")));
        assert!(!target.needs_approval);
    }

    #[test]
    fn naming_another_manifest_is_refused_and_the_same_one_is_not() {
        let place = Place::new();
        place.session(&place.state(), A, "here/aw.toml", false);
        let (code, message) = place.code(A, &at("other.toml"));
        assert_eq!(code, "AW0509");
        assert!(
            message.contains("aw.toml, not ") && message.contains("other.toml"),
            "{message}"
        );
        assert_eq!(place.code(A, &named("work")).0, "AW0509");
        let (_, target) = place.find(A, &at("aw.toml")).unwrap();
        assert!(!target.needs_approval, "named now, so chosen now");
    }

    #[test]
    fn an_id_that_names_no_one_session_is_refused() {
        let place = Place::new();
        let bare = ManifestTarget::default();
        let (code, message) = place.code("0193f3c2", &bare);
        assert_eq!((code, message.as_str()), ("AW0409", "no session matches 0193f3c2"));
        assert_eq!(place.code("0193f3c", &bare).0, "AW0500");
        assert_eq!(place.code("lsat", &bare).0, "AW0500");
        std::fs::create_dir_all(place.state().join("sessions").join(B)).unwrap();
        let (code, message) = place.code(B, &bare);
        assert_eq!(code, "AW0409");
        assert!(message.contains("no record"), "{message}");

        place.session(&place.state(), A, "here/aw.toml", false);
        place.session(&place.state(), B, "here/aw.toml", false);
        let (code, message) = place.code("0193f3c2", &bare);
        assert_eq!(code, "AW0508");
        assert!(message.contains(A) && message.contains(B), "{message}");

        let record = place.state().join("sessions").join(A).join("session.json");
        std::fs::write(record, r#"{"version":2}"#).unwrap();
        assert_eq!(place.code(A, &bare).0, "AW0155");
    }

    #[test]
    fn last_is_of_the_selected_manifest_and_this_directory() {
        let mut place = Place::new();
        let bare = ManifestTarget::default();
        place.session(&place.state(), A, "here/other.toml", true);
        let (code, message) = place.code(LAST, &bare);
        assert_eq!(code, "AW0409");
        assert!(message.contains("no session to resume here"), "{message}");
        assert_eq!(place.find(LAST, &at("other.toml")).unwrap().0.id, A);
        place.session(&place.state(), B, "here/aw.toml", false);
        assert_eq!(place.find(LAST, &bare).unwrap().0.id, B);

        // Elsewhere the id works and `last` does not.
        place.env = Place::env_in(&place.root, "there");
        assert_eq!(place.code(LAST, &at(place.root.join("here/aw.toml"))).0, "AW0409");
        assert_eq!(place.code(LAST, &bare).0, "AW0409", "no manifest: no first-run setup");
        assert_eq!(place.find(B, &bare).unwrap().0.id, B);
    }

    #[test]
    fn a_state_directory_an_unapproved_manifest_moves_is_searched_but_not_believed() {
        let place = Place::new();
        let moved = place.root.join("moved");
        std::fs::write(
            place.root.join("here/aw.toml"),
            format!("{MANIFEST}[aw.paths]\nstate = '{}'\n", moved.display()),
        )
        .unwrap();
        place.session(&moved, A, "here/other.toml", true);
        let (session, target) = place.find(A, &ManifestTarget::default()).unwrap();
        assert_eq!(session.state_dir, moved);
        assert!(target.needs_approval, "the record's word is not enough");

        // The session runs from where it is, though its manifest keeps its
        // own sessions elsewhere.
        let command = RunCommand::builder(place.env.clone())
            .defaults(Defaults::new(Vec::new()))
            .resume(Some(A.into()))
            .build()
            .unwrap();
        assert_eq!(command.manifest().paths().state_dir(), moved);
    }

    #[test]
    fn a_resumed_session_has_only_the_directories_given_now() {
        let place = Place::new();
        let opted = format!("{MANIFEST}permissions.fs = [{{ host = \"{{add-dir}}\", mode = \"rw\" }}]\n");
        std::fs::write(place.root.join("here/aw.toml"), opted).unwrap();
        place.session(&place.state(), A, "here/aw.toml", false);
        let given = ManifestTarget {
            add_dirs: aw_data::AddedDirs::resolve(["../there"], &place.env).unwrap(),
            ..ManifestTarget::default()
        };
        for wanted in [A, LAST] {
            let hosts = |target: &ManifestTarget| -> Vec<PathBuf> {
                let command = RunCommand::builder(place.env.clone())
                    .defaults(Defaults::new(Vec::new()))
                    .target(target.clone())
                    .resume(Some(wanted.into()))
                    .build()
                    .unwrap();
                let grants = &command.manifest().hooks()[0].grants;
                grants.fs.iter().map(|preopen| preopen.host.clone()).collect()
            };
            assert_eq!(hosts(&given), [place.root.join("there")], "{wanted}");
            assert!(hosts(&ManifestTarget::default()).is_empty(), "{wanted}");
        }
    }

    #[test]
    fn directories_are_shown_as_known_from_anywhere() {
        let env = ProcessEnv::new("/u/me/src").with_home_dir("/u/me");
        assert_eq!(display_dir(Path::new("/u/me/src"), &env), "~/src");
        assert_eq!(display_dir(Path::new("/u/me"), &env), "~");
        assert_eq!(display_dir(Path::new("/srv"), &env), "/srv");
    }
}
