//! Temporary aw homes, fixture components and sessions run in-process, for
//! aw's own tests.

// Test helpers fail the test that misuses them.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aw_data::{AwHome, Defaults, Lockfile, Manifest, ProcessEnv, ResolvedManifest};
use aw_engine::{
    Activity, ComponentStore, EngineError, LockPolicy, Prepared, Runtime, Session, SessionEvent, SessionFrontend,
    SessionOutcome,
};
use tempfile::TempDir;

use aw_engine::harness::ScriptedTerminal;

/// Where `make guest` builds components and fixtures.
pub fn components_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip3/release")
}

/// An owner-only aw cache shared by every test that runs the `aw` binary,
/// so each component is compiled once per build rather than once per test.
///
/// Compiled components are keyed by digest and engine and written
/// atomically, so concurrent tests and stale entries are safe. A test that
/// asserts what is fetched or compiled uses its own home's cache instead.
pub fn shared_cache_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/aw-test-cache");
    aw_data::create_private_dir(&dir).unwrap_or_else(|error| panic!("creating {}: {error}", dir.display()));
    dir
}

/// The fixture component `name`, e.g. `driver` for `guest/fixtures/fixture-driver`.
///
/// Panics with instructions when the fixtures have not been built.
pub fn fixture(name: &str) -> PathBuf {
    let path = components_dir().join(format!("fixture_{}.wasm", name.replace('-', "_")));
    assert!(
        path.is_file(),
        "fixture `{name}` is not built: run `make guest` first ({} is missing)",
        path.display()
    );
    path
}

/// The default component `name`, e.g. `aw-tools-fs`, as `make guest` builds it.
///
/// Panics with instructions when the components have not been built.
pub fn component(name: &str) -> PathBuf {
    let path = components_dir().join(format!("{}.wasm", name.replace('-', "_")));
    assert!(
        path.is_file(),
        "component `{name}` is not built: run `make guest` first ({} is missing)",
        path.display()
    );
    path
}

/// The `[aw]` table every test manifest starts with: no default hooks, so a
/// test runs exactly the fixtures it names.
pub const MANIFEST_HEADER: &str = "[aw]\nmanifest = 1\ndefaults = false\n";

/// A `[[hook]]` entry running fixture `fixture`, with `extra` TOML lines
/// appended inside the entry.
pub fn hook(name: &str, kind: &str, fixture_name: &str, extra: &str) -> String {
    let path = fixture(fixture_name);
    format!(
        "\n[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = '{}'\n{extra}\n",
        path.display()
    )
}

/// A temporary aw home, working directory and user home.
pub struct TestHome {
    root: TempDir,
}

impl Default for TestHome {
    fn default() -> Self {
        Self::new()
    }
}

impl TestHome {
    /// Creates `home/`, `work/` and `user/` in a new temporary directory.
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for dir in ["home", "work", "user"] {
            std::fs::create_dir(root.path().join(dir)).unwrap();
        }
        Self { root }
    }

    /// The temporary directory holding everything.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// The aw home, `$AW_HOME`.
    pub fn aw_home(&self) -> PathBuf {
        self.root().join("home")
    }

    /// The working directory aw runs in.
    pub fn work_dir(&self) -> PathBuf {
        self.root().join("work")
    }

    /// The user's home directory.
    pub fn user_home(&self) -> PathBuf {
        self.root().join("user")
    }

    /// The environment aw sees: `AW_HOME` set, the user home and working
    /// directory inside the temporary directory, nothing else.
    pub fn env(&self) -> ProcessEnv {
        ProcessEnv::new(self.work_dir())
            .with_var("AW_HOME", self.aw_home().to_string_lossy())
            .with_home_dir(self.user_home())
    }

    /// Writes `text` to `relative` under the working directory.
    pub fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.work_dir().join(relative);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Every file under the temporary directory, relative to it, sorted.
    pub fn files(&self) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, files: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, files);
                } else {
                    files.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut files = Vec::new();
        walk(self.root(), self.root(), &mut files);
        files.sort();
        files
    }

    /// Writes `text` as `aw.toml` in the working directory and resolves it
    /// with `defaults` in `env`.
    pub fn resolve_with(&self, text: &str, defaults: Defaults, env: &ProcessEnv) -> ResolvedManifest {
        let path = self.write("aw.toml", text);
        let home = AwHome::resolve(env).unwrap();
        let manifest = Manifest::load(&path).unwrap_or_else(|error| panic!("{error}"));
        ResolvedManifest::builder(manifest, env, &home)
            .defaults(defaults)
            .build()
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// Writes `text` as `aw.toml` and resolves it with aw's default hooks, as
    /// `make guest` builds them, in `env`.
    pub fn resolve_with_builtin(&self, text: &str, env: &ProcessEnv) -> ResolvedManifest {
        self.resolve_with(text, Defaults::local(&components_dir()), env)
    }

    /// Writes `text` as `aw.toml` and resolves it without defaults.
    pub fn resolve(&self, text: &str) -> ResolvedManifest {
        self.resolve_with(text, Defaults::default(), &self.env())
    }

    /// Prepares the components of `manifest` against its lock, saving the
    /// lock when it changes, and binds its kinds, as `aw run` does.
    pub async fn prepare(&self, runtime: &Runtime, manifest: &mut ResolvedManifest) -> Result<Prepared, EngineError> {
        let mut lock = Lockfile::load(&manifest.lock_path()).unwrap();
        let store = ComponentStore::new(runtime, manifest.paths());
        let prepared = store.prepare(manifest, &mut lock, LockPolicy::Verify, &mut ()).await?;
        if prepared.lock_changed() {
            lock.save(&manifest.lock_path()).unwrap();
        }
        Ok(prepared)
    }

    /// Prepares and runs a session of `manifest` in `env`.
    pub fn run_in(&self, manifest: &ResolvedManifest, env: &ProcessEnv) -> Run {
        self.run_session(manifest, env, None)
    }

    /// Prepares and runs a session of `manifest` in `env` on `terminal`.
    pub fn run_on(&self, manifest: &ResolvedManifest, env: &ProcessEnv, terminal: &ScriptedTerminal) -> Run {
        self.run_session(manifest, env, Some(Arc::new(terminal.clone())))
    }

    fn run_session(
        &self,
        manifest: &ResolvedManifest,
        env: &ProcessEnv,
        terminal: Option<Arc<ScriptedTerminal>>,
    ) -> Run {
        let runtime = Runtime::new().unwrap();
        let mut recorder = Recorder::default();
        let result = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut manifest = manifest.clone();
                let prepared = self.prepare(&runtime, &mut manifest).await?;
                let mut builder = Session::builder(&runtime, &manifest, &prepared, env);
                if let Some(terminal) = terminal {
                    builder = builder.terminal(terminal);
                }
                builder.build()?.run_with_frontend(&mut recorder).await
            });
        Run {
            result,
            events: recorder.events,
            activity: recorder.activity,
        }
    }

    /// Prepares and runs a session of `manifest`.
    pub fn run(&self, manifest: &ResolvedManifest) -> Run {
        self.run_in(manifest, &self.env())
    }
}

/// The result of a session run in-process.
#[derive(Debug)]
pub struct Run {
    /// How the session ended.
    pub result: Result<SessionOutcome, EngineError>,
    /// What the frontend was shown, in order, but the session's activity.
    pub events: Vec<SessionEvent>,
    /// The session's activity, in order: what the terminal's state is made
    /// of.
    pub activity: Vec<Activity>,
}

impl Run {
    /// The session's outcome; panics if it failed.
    pub fn outcome(&self) -> &SessionOutcome {
        match &self.result {
            Ok(outcome) => outcome,
            Err(error) => panic!("the session failed: {error} ({error:?})"),
        }
    }

    /// The lines the fixture driver, named `driver`, wrote to its `trace`
    /// state key.
    pub fn trace(&self) -> Vec<String> {
        let trace = self.outcome().state("driver", "trace").unwrap_or_default();
        String::from_utf8(trace).unwrap().lines().map(str::to_string).collect()
    }
}

#[derive(Default)]
struct Recorder {
    events: Vec<SessionEvent>,
    activity: Vec<Activity>,
}

impl SessionFrontend for Recorder {
    fn event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::Activity(activity) => self.activity.push(activity),
            event => self.events.push(event),
        }
    }
}
