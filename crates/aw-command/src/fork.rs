//! Fork mode (`aw --fork`): the first edit a hook makes to the running
//! agent's manifest makes a named manifest in the aw home, a copy of the
//! running one, and it and every later edit of the session are written
//! there. The file the session started from is only read.
//!
//! A fork is made late: after the edit was classified, approved and its
//! components fetched, all against the running manifest, exactly as
//! without `--fork`. The copy changes nothing about the agent, which is
//! checked rather than assumed, so making it asks nothing.

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use aw_data::manifest::{ManifestHistory, ManifestLock, classify, fork_name, rebase_paths, rebase_pins};
use aw_data::{Approved, AwHome, FileAction, Lockfile, Manifest, ResolvedManifest, SourceFile, TrustStore, lock_path};

use crate::error::AwError;
use crate::frontend::{Status, StatusKind};
use crate::reload::Reloader;
use crate::run::RunFrontend;
use crate::target::{ManifestTarget, ResolveInputs};

/// Where the edits of a session's manifest go.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum EditsTo {
    /// The file the session runs.
    #[default]
    Source,
    /// A fork of it, made by the first of them.
    NewFork,
    /// The fork this session made, by name.
    Fork(String),
}

/// An edit ready to be written: classified, approved, its components
/// fetched and pinned.
pub(crate) struct Batch {
    /// The manifest file.
    pub(crate) path: PathBuf,
    /// Its text before the edit.
    pub(crate) base: String,
    /// Its text after the edit.
    pub(crate) text: String,
    /// The pins the edited manifest runs from.
    pub(crate) lock: Lockfile,
    /// The lock file's bytes before the edit; none when there is no file.
    pub(crate) lock_before: Option<Vec<u8>>,
    /// Whether the lock file needs writing.
    pub(crate) lock_changed: bool,
    /// The widening changes the user approved.
    pub(crate) approved: BTreeSet<String>,
    /// The edited manifest, each hook's kinds known.
    pub(crate) manifest: ResolvedManifest,
}

/// A fork whose files are there and that the session does not use yet.
/// Dropped before [`Reloader::move_to`], it leaves nothing behind.
pub(crate) struct NewFork {
    name: String,
    target: ManifestTarget,
    /// The running manifest, as the fork's file.
    copy: ResolvedManifest,
    files: ForkFiles,
    _lock: ManifestLock,
}

/// What a fork is on disk, removed on drop unless `kept`.
struct ForkFiles {
    manifest: PathBuf,
    history: ManifestHistory,
    trust: TrustStore,
    kept: bool,
}

impl Drop for ForkFiles {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        // The record is found through the manifest, so that goes last.
        let _ = self.trust.forget(&self.manifest);
        let _ = self.history.clear();
        let _ = std::fs::remove_file(lock_path(&self.manifest));
        let _ = std::fs::remove_file(&self.manifest);
    }
}

impl Reloader<'_> {
    /// The fork this session made, by name.
    pub(crate) fn forked_as(&self) -> Option<&str> {
        match &self.edits_to {
            EditsTo::Fork(name) => Some(name),
            EditsTo::Source | EditsTo::NewFork => None,
        }
    }

    /// Makes a fork of the running manifest, pinned by `lock`, and turns
    /// `batch`, an edit of that manifest, into the same edit of the fork.
    pub(crate) fn fork(&self, lock: &Lockfile, batch: &mut Batch) -> Result<NewFork, AwError> {
        let source = self.running.manifest_path();
        let home = AwHome::resolve(&self.env)?;
        let (name, mut file) = create(&home, source, self.running.label())?;
        let path = home.manifest_path(&name);
        let files = ForkFiles {
            history: ManifestHistory::new(self.running.paths().state_dir(), &path),
            trust: TrustStore::new(&home),
            manifest: path.clone(),
            kept: false,
        };
        let failed = AwError::io(FileAction::Write, &path);

        // Whatever an earlier manifest of this name left behind is not
        // this one's.
        let history = files.history.clear();
        history.map_err(AwError::io(FileAction::Remove, files.history.dir()))?;
        let forgotten = files.trust.forget(&path);
        forgotten.map_err(AwError::io(FileAction::RemoveApproval, &path))?;
        let fork_lock_path = lock_path(&path);
        match std::fs::remove_file(&fork_lock_path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(AwError::io(FileAction::Remove, &fork_lock_path)(error));
            }
            _ => {}
        }

        let (copy_text, copy_lock) = rebased(source, self.running.text(), lock, &path)?;
        file.write_all(copy_text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(failed)?;
        drop(file);
        copy_lock.save(&fork_lock_path, self.running.links())?;

        let target = ManifestTarget {
            path: None,
            name: Some(name.clone()),
            needs_approval: self.running.needs_approval(),
            // What a relative path in an edit means, and what counts as
            // the manifest's directory, stay as they are.
            directory: Some(self.running.directory().to_path_buf()),
            overrides: self.target.overrides.clone(),
            add_dirs: self.target.add_dirs.clone(),
        };
        let resolve =
            |text: String| target.resolve_from(&self.env, ResolveInputs::new(self.defaults.clone()).text(text));
        let mut copy = resolve(copy_text.clone())?;
        copy.pin_from(&self.running);
        copy.bind_kinds_from(&self.running)?;
        let (text, batch_lock) = rebased(source, &batch.text, &batch.lock, &path)?;
        let mut edited = resolve(text.clone())?;
        edited.pin(&batch_lock);
        edited.bind_kinds_from(&batch.manifest)?;
        // The user is asked nothing about the copy, so it must be the
        // same agent, before the edit and after it.
        if !classify(&self.running, &copy).is_empty() || !classify(&batch.manifest, &edited).is_empty() {
            let error = io::Error::new(io::ErrorKind::InvalidData, "the copy would not be the same agent");
            return Err(AwError::io(FileAction::Write, &path)(error));
        }
        if self.running.needs_approval() {
            // The fork stays checked as its source is, starting from what
            // the user approved of it.
            let record = Approved {
                files: files
                    .trust
                    .approved(source)
                    .map(|record| record.files)
                    .unwrap_or_default(),
                ..crate::trust::current(&copy, &[])
            };
            files
                .trust
                .approve(&path, &record)
                .map_err(AwError::io(FileAction::RecordApproval, &path))?;
        }
        let held = ManifestLock::try_acquire(&path)
            .map_err(AwError::io(FileAction::Lock, &path))?
            .ok_or_else(|| AwError::ManifestConflict {
                path: path.clone(),
                held: true,
            })?;

        // The same changes, in the words the reload finds for them: the
        // fork writes its paths out.
        batch
            .approved
            .extend(classify(&copy, &edited).widening().map(ToString::to_string));
        batch.path = path;
        batch.base = copy_text;
        batch.text = text;
        batch.lock_changed = batch_lock != copy_lock;
        batch.lock = batch_lock;
        batch.lock_before = Some(copy_lock.to_toml().into_bytes());
        batch.manifest = edited;
        Ok(NewFork {
            name,
            target,
            copy,
            files,
            _lock: held,
        })
    }

    /// Runs the session from `fork` from now on: its files are watched,
    /// edited and reloaded, and the source is not looked at again.
    pub(crate) fn move_to(&mut self, mut fork: NewFork, frontend: &mut dyn RunFrontend) {
        fork.files.kept = true;
        let source = self
            .running
            .manifest_path()
            .file_name()
            .map(|name| aw_data::visible(&name.to_string_lossy()))
            .unwrap_or_default();
        frontend.status(Status {
            kind: StatusKind::Forked,
            subject: None,
            text: format!("forked {source} as {}; this session's changes go there", fork.name),
            detail: None,
        });
        self.approved_as.set(&fork.files.manifest);
        self.target = fork.target.clone();
        self.edits_to = EditsTo::Fork(fork.name.clone());
        // A change of the source that waited is not the fork's.
        self.deferred = None;
        self.now_runs(fork.copy.clone());
    }
}

/// Creates the file of the next fork of the manifest at `source`, empty:
/// its name and the file. Exclusively, so of two sessions that fork at once
/// each gets its own.
fn create(home: &AwHome, source: &Path, label: &str) -> Result<(String, std::fs::File), AwError> {
    let dir = home.manifests_dir();
    std::fs::create_dir_all(&dir).map_err(AwError::io(FileAction::Create, &dir))?;
    let named = (home.manifest_path(label) == source).then_some(label);
    let mut existing = home.manifest_names();
    loop {
        let name = fork_name(named, source, &existing);
        let path = home.manifest_path(&name);
        // For the owner only: a config value may be a secret written out.
        match aw_data::owner_only(std::fs::OpenOptions::new().write(true).create_new(true)).open(&path) {
            Ok(file) => return Ok((name, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && !existing.contains(&name) => {
                existing.push(name);
            }
            Err(error) => return Err(AwError::io(FileAction::Create, &path)(error)),
        }
    }
}

/// The manifest `text` of `source` and its pins, as the fork at `path`
/// holds them.
fn rebased(source: &Path, text: &str, lock: &Lockfile, path: &Path) -> Result<(String, Lockfile), AwError> {
    let manifest = Manifest::parse(SourceFile::new(source, text))?;
    rebase_paths(text, manifest.dir())
        .and_then(|text| aw_data::manifest::set_forked_from(&text, source))
        .and_then(|text| Ok((text, rebase_pins(lock, &manifest)?)))
        .map_err(AwError::io(FileAction::Write, path))
}

/// Whether `AW_FORK` turns fork mode on; off when it is not set.
pub(crate) fn from_env(env: &aw_data::ProcessEnv) -> Result<bool, crate::usage::UsageError> {
    match env.var(aw_data::vars::AW_FORK) {
        None | Some("false" | "0") => Ok(false),
        Some("true" | "1") => Ok(true),
        Some(value) => Err(crate::usage::UsageError::InvalidChoice {
            what: aw_data::vars::AW_FORK.to_string(),
            value: aw_data::visible(value),
            choices: &["true", "1", "false", "0"],
        }),
    }
}

#[cfg(test)]
mod tests {
    use aw_data::ProcessEnv;
    use aw_data::manifest::Edit;
    use aw_engine::{
        Boundary, EditSummary, ManifestAnswer, ManifestCall, ManifestRefusal, ManifestRequest, Reconfigured,
        ReloadTrigger, Runtime,
    };
    use aw_test::{TestHome, fixture};

    use super::*;
    use crate::reload::tests::{Shown, applies, base, block_on, reloader_of};

    async fn forking<'r>(home: &TestHome, runtime: &'r Runtime, target: ManifestTarget) -> Reloader<'r> {
        let mut reloader = reloader_of(home, runtime, true, target).await;
        reloader.edits_to = EditsTo::NewFork;
        reloader
    }

    /// Fork mode over the project's `aw.toml`, which holds `text` and is
    /// approved.
    async fn project<'r>(home: &TestHome, runtime: &'r Runtime, text: &str) -> Reloader<'r> {
        home.write("aw.toml", text);
        home.trust();
        forking(home, runtime, ManifestTarget::default()).await
    }

    async fn call(
        reloader: &mut Reloader<'_>,
        shown: &mut Shown,
        call: ManifestCall,
    ) -> Result<EditSummary, ManifestRefusal> {
        let request = ManifestRequest {
            hook: "editor".to_string(),
            call,
        };
        match reloader.manifest(request, shown).await? {
            ManifestAnswer::Summary(summary) => Ok(summary),
            other => panic!("no summary: {other:?}"),
        }
    }

    async fn apply(reloader: &mut Reloader<'_>, shown: &mut Shown, edit: Edit) -> Result<EditSummary, ManifestRefusal> {
        call(reloader, shown, ManifestCall::Apply(vec![edit])).await
    }

    /// Carries out the reload an edit queued, which must ask nothing.
    async fn reload(reloader: &mut Reloader<'_>, shown: &mut Shown) {
        let asked = shown.asked;
        let answer = reloader.reload(ReloadTrigger::Manifest, Boundary::Turn, shown).await;
        assert!(applies(&answer), "{:?} {:?}", shown.errors, shown.statuses);
        reloader.reloaded(Ok(Reconfigured::default()), shown);
        assert_eq!(shown.asked, asked, "asked about an approved edit again");
    }

    fn memory(hook: &str, megabytes: u32) -> Edit {
        Edit::SetLimits {
            hook: hook.to_string(),
            toml: format!("memory_mb = {megabytes}"),
        }
    }

    fn fork_file(home: &TestHome, name: &str) -> PathBuf {
        home.aw_home().join(format!("manifests/{name}"))
    }

    fn forks(home: &TestHome) -> Vec<String> {
        let files = home.files().into_iter();
        files.filter(|file| file.starts_with("home/manifests/")).collect()
    }

    fn yes() -> Shown {
        Shown {
            approve: true,
            ..Shown::default()
        }
    }

    #[test]
    fn the_first_edit_forks_and_later_ones_go_to_the_fork() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = project(&home, &runtime, &base()).await;
            let mut shown = Shown::default();
            let source = home.work_dir().join("aw.toml");
            let modified = || std::fs::metadata(&source).unwrap().modified().unwrap();
            let before = modified();
            assert_eq!(reloader.forked_as(), None);

            apply(&mut reloader, &mut shown, memory("tools", 64)).await.unwrap();
            assert_eq!(reloader.forked_as(), Some("work-fork-1"));
            assert_eq!(
                shown.lines(StatusKind::Forked),
                ["forked aw.toml as work-fork-1; this session's changes go there"]
            );
            assert_eq!(
                forks(&home),
                ["home/manifests/work-fork-1.lock", "home/manifests/work-fork-1.toml"]
            );
            let fork = fork_file(&home, "work-fork-1.toml");
            assert_eq!(reloader.running.manifest_path(), fork);
            reload(&mut reloader, &mut shown).await;
            assert_eq!(shown.reloads(), ["manifest reloaded: tools changed"]);

            apply(&mut reloader, &mut shown, memory("tools", 32)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            assert_eq!(shown.lines(StatusKind::Forked).len(), 1, "one fork");
            assert_eq!(forks(&home).len(), 2);
            let text = std::fs::read_to_string(&fork).unwrap();
            assert!(text.contains("memory_mb = 32"), "{text}");
            let manifest = Manifest::load(&fork).unwrap();
            assert_eq!(manifest.forked_from.as_deref(), Some(source.as_path()));

            assert_eq!(std::fs::read_to_string(&source).unwrap(), base());
            assert_eq!(modified(), before);
            assert_eq!(shown.asked, 0);
            assert!(shown.errors.is_empty(), "{:?}", shown.errors);
        });
    }

    #[test]
    fn an_approved_widening_edit_leaves_the_source_as_it_was() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = project(&home, &runtime, &base()).await;
            let source = home.work_dir().join("aw.toml");
            let state = || {
                let modified = std::fs::metadata(&source).unwrap().modified().unwrap();
                (std::fs::read(&source).unwrap(), modified)
            };
            let before = state();
            let mut shown = yes();
            let widen = Edit::SetPermissions {
                hook: "tools".to_string(),
                toml: "env = [\"TOKEN\"]".to_string(),
            };
            let summary = apply(&mut reloader, &mut shown, widen).await.unwrap();
            assert_eq!(summary.changes, ["tools: env TOKEN (new)"]);
            reload(&mut reloader, &mut shown).await;
            assert_eq!(shown.asked, 1);
            assert_eq!(state(), before);
            let fork = reloader.running.hook("tools").unwrap();
            assert_eq!(fork.grants.env, ["TOKEN"]);
        });
    }

    #[test]
    fn an_edit_that_is_not_applied_makes_no_fork() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = project(&home, &runtime, &base()).await;
            let widen = || Edit::SetPermissions {
                hook: "tools".to_string(),
                toml: "env = [\"TOKEN\"]".to_string(),
            };
            let mut shown = Shown::default();
            let answer = apply(&mut reloader, &mut shown, widen()).await;
            assert!(matches!(answer, Err(ManifestRefusal::Declined)), "{answer:?}");
            assert_eq!(shown.asked, 1);

            // Without a chat nobody can say yes.
            reloader.chat = false;
            let answer = apply(&mut reloader, &mut shown, widen()).await;
            assert!(matches!(answer, Err(ManifestRefusal::NeedsApproval(_))), "{answer:?}");
            assert_eq!(shown.errors, ["AW0230"]);

            // Nor does an edit that is only looked at.
            let preview = ManifestCall::Preview(vec![memory("tools", 64)]);
            call(&mut reloader, &mut shown, preview).await.unwrap();

            assert!(forks(&home).is_empty(), "{:?}", forks(&home));
            assert!(shown.lines(StatusKind::Forked).is_empty());
            assert_eq!(reloader.edits_to, EditsTo::NewFork);
            // The next edit may still fork.
            apply(&mut reloader, &mut shown, memory("tools", 64)).await.unwrap();
            assert_eq!(reloader.forked_as(), Some("work-fork-1"));
        });
    }

    #[test]
    fn undo_works_within_the_forks_own_history() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            // An edit of the source itself, which has a history of its own.
            home.write("aw.toml", &base());
            home.trust();
            let mut shown = yes();
            let mut plain = reloader_of(&home, &runtime, true, ManifestTarget::default()).await;
            apply(&mut plain, &mut shown, memory("tools", 128)).await.unwrap();
            let edited = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();

            let mut reloader = forking(&home, &runtime, ManifestTarget::default()).await;
            let answer = call(&mut reloader, &mut shown, ManifestCall::Undo).await;
            assert!(
                matches!(&answer, Err(ManifestRefusal::Failed(text)) if text.contains("AW0236")),
                "{answer:?}"
            );
            assert!(forks(&home).is_empty());

            apply(&mut reloader, &mut shown, memory("tools", 64)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            call(&mut reloader, &mut shown, ManifestCall::Undo).await.unwrap();
            let fork = std::fs::read_to_string(fork_file(&home, "work-fork-1.toml")).unwrap();
            assert!(fork.contains("memory_mb = 128"), "{fork}");
            let answer = call(&mut reloader, &mut shown, ManifestCall::Undo).await;
            assert!(
                matches!(&answer, Err(ManifestRefusal::Failed(text)) if text.contains("AW0236")),
                "{answer:?}"
            );
            assert_eq!(
                std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap(),
                edited
            );
        });
    }

    /// The same edits, in a session that forks and in one that does not,
    /// ask the same questions: a new hook in the project's directory, one
    /// outside it, and one added once the fork is there.
    #[test]
    fn a_fork_never_changes_what_is_asked() {
        let add = |name: &str, path: &str, extra: &str| Edit::AddHook {
            toml: format!("name = \"{name}\"\nkind = \"tools\"\npath = \"{path}\"\n{extra}"),
            position: None,
        };
        let asked = |fork: bool| {
            let home = TestHome::new();
            let runtime = Runtime::new().unwrap();
            std::fs::create_dir_all(home.work_dir().join("build")).unwrap();
            for path in [
                "work/build/one.wasm",
                "work/build/two.wasm",
                "work/build/three.wasm",
                "outside.wasm",
            ] {
                std::fs::copy(fixture("tools"), home.root().join(path)).unwrap();
            }
            block_on(async {
                let mut reloader = project(&home, &runtime, &base()).await;
                if !fork {
                    reloader.edits_to = EditsTo::Source;
                }
                let mut questions = Vec::new();
                for (edit, asks) in [
                    (add("one", "build/one.wasm", ""), false),
                    (
                        add(
                            "two",
                            "./build/two.wasm",
                            "permissions = { fs = [{ host = \"build\" }] }",
                        ),
                        true,
                    ),
                    (add("three", "../outside.wasm", ""), true),
                    (memory("one", 512), true),
                ] {
                    let mut shown = yes();
                    let summary = apply(&mut reloader, &mut shown, edit).await.unwrap();
                    reload(&mut reloader, &mut shown).await;
                    assert_eq!(shown.asked, usize::from(asks), "{:?}", summary.changes);
                    let widening: Vec<String> = shown
                        .requests
                        .iter()
                        .flat_map(|request| &request.changes)
                        .filter(|line| line.widening)
                        .map(|line| {
                            line.text
                                .replace(&*home.root().canonicalize().unwrap().to_string_lossy(), "ROOT")
                                .replace(&*home.root().to_string_lossy(), "ROOT")
                        })
                        .collect();
                    questions.push((summary.class, summary.applies, widening));
                }
                let new = reloader.running.hook("one").unwrap();
                let aw_data::manifest::SourceRef::Path { resolved, .. } = &new.source else {
                    panic!("{:?}", new.source);
                };
                assert_eq!(resolved, &home.work_dir().join("build/one.wasm"));
                assert_eq!(reloader.forked_as().is_some(), fork);
                questions
            })
        };
        assert_eq!(asked(true), asked(false));
    }

    #[test]
    fn the_first_question_is_the_same_word_for_word() {
        let question = |fork: bool| {
            let home = TestHome::new();
            let runtime = Runtime::new().unwrap();
            std::fs::copy(fixture("tools"), home.work_dir().join("new.wasm")).unwrap();
            block_on(async {
                let mut reloader = project(&home, &runtime, &base()).await;
                if !fork {
                    reloader.edits_to = EditsTo::Source;
                }
                let mut shown = yes();
                let edit = Edit::AddHook {
                    toml: "name = \"new\"\nkind = \"tools\"\npath = \"new.wasm\"\npermissions = { env = [\"TOKEN\"] }"
                        .to_string(),
                    position: None,
                };
                apply(&mut reloader, &mut shown, edit).await.unwrap();
                shown.requests
            })
        };
        let forked = question(true);
        assert!(!forked.is_empty());
        assert_eq!(forked, question(false));
    }

    #[test]
    fn a_change_of_the_source_reloads_before_the_fork_and_not_after() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = project(&home, &runtime, &base()).await;
            let mut shown = Shown::default();
            let source = home.write(
                "aw.toml",
                &base().replace("name = \"tools\"", "name = \"tools\"\nlimits = { memory_mb = 64 }"),
            );
            // Not over a file the session has not loaded.
            let answer = apply(&mut reloader, &mut shown, memory("ui", 64)).await;
            assert!(matches!(answer, Err(ManifestRefusal::Conflict(_))), "{answer:?}");
            reload(&mut reloader, &mut shown).await;
            apply(&mut reloader, &mut shown, memory("ui", 64)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            let watched = reloader.watched.paths();
            assert!(!watched.contains(&source), "{watched:?}");
            assert_eq!(
                watched[..2],
                [
                    fork_file(&home, "work-fork-1.toml"),
                    fork_file(&home, "work-fork-1.lock")
                ]
            );
            std::fs::remove_file(&source).unwrap();
            apply(&mut reloader, &mut shown, memory("ui", 32)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            let limits = |hook: &str| reloader.running.hook(hook).unwrap().limits.memory_mb;
            assert_eq!((limits("tools"), limits("ui")), (64, 32));
        });
    }

    #[test]
    fn sessions_that_fork_one_manifest_at_once_get_forks_of_their_own() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut one = project(&home, &runtime, &base()).await;
            let mut two = forking(&home, &runtime, ManifestTarget::default()).await;
            // The source may be under another session's edit meanwhile.
            let _held = ManifestLock::try_acquire(one.running.manifest_path()).unwrap().unwrap();
            let mut shown = Shown::default();
            apply(&mut one, &mut shown, memory("tools", 64)).await.unwrap();
            apply(&mut two, &mut shown, memory("tools", 32)).await.unwrap();
            assert_eq!(one.forked_as(), Some("work-fork-1"));
            assert_eq!(two.forked_as(), Some("work-fork-2"));

            // Forking a fork makes the next of the same base.
            let target = ManifestTarget {
                name: Some("work-fork-1".to_string()),
                ..ManifestTarget::default()
            };
            let mut three = forking(&home, &runtime, target).await;
            apply(&mut three, &mut shown, memory("tools", 16)).await.unwrap();
            assert_eq!(three.forked_as(), Some("work-fork-3"));
            let fork = Manifest::load(&fork_file(&home, "work-fork-3.toml")).unwrap();
            assert_eq!(fork.forked_from, Some(fork_file(&home, "work-fork-1.toml")));
        });
    }

    #[test]
    fn what_an_earlier_manifest_of_the_name_left_is_cleared() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let path = fork_file(&home, "agent-fork-1.toml");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(lock_path(&path), "not a lock").unwrap();
            let state = home.aw_home().join("state");
            let history = ManifestHistory::new(&state, &path);
            history.save("old", "older").unwrap();

            let manifest = home.write("agent.toml", &base());
            let target = ManifestTarget {
                path: Some(manifest),
                ..ManifestTarget::default()
            };
            let mut reloader = forking(&home, &runtime, target).await;
            let mut shown = Shown::default();
            apply(&mut reloader, &mut shown, memory("tools", 64)).await.unwrap();
            assert_eq!(reloader.forked_as(), Some("agent-fork-1"));
            Lockfile::load(&lock_path(&path)).unwrap();
            assert_eq!(history.last().unwrap().unwrap().number, 1, "its own first edit");
            // The user chose the source, so the fork is not asked about.
            assert!(!reloader.running.needs_approval());
        });
    }

    #[test]
    fn a_fork_that_cannot_be_written_leaves_nothing_and_may_be_made_later() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = project(&home, &runtime, &base()).await;
            let mut shown = Shown::default();
            // The state directory cannot hold the fork's history.
            let history = home.aw_home().join("state/manifest-history");
            let _ = std::fs::remove_dir_all(&history);
            std::fs::write(&history, "").unwrap();
            let answer = apply(&mut reloader, &mut shown, memory("tools", 64)).await;
            assert!(matches!(answer, Err(ManifestRefusal::Failed(_))), "{answer:?}");
            assert_eq!(shown.errors.len(), 1);
            assert!(forks(&home).is_empty(), "{:?}", forks(&home));
            assert!(shown.lines(StatusKind::Forked).is_empty());
            assert_eq!(reloader.running.manifest_path(), home.work_dir().join("aw.toml"));

            std::fs::remove_file(&history).unwrap();
            apply(&mut reloader, &mut shown, memory("tools", 64)).await.unwrap();
            assert_eq!(reloader.forked_as(), Some("work-fork-1"));
        });
    }

    #[test]
    fn a_fork_of_an_approved_manifest_is_still_checked() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        let tools = "name = \"tools\"\nconfig.file = \".mcp.json\"\npermissions = { process = [\"npx\"], fs = [{ host = \"{cwd}\" }] }";
        let text = base().replace("name = \"tools\"", tools);
        block_on(async {
            home.write(".mcp.json", r#"{"mcpServers": {"memory": {"command": "npx"}}}"#);
            let mut reloader = project(&home, &runtime, &text).await;
            let guard = crate::trust::guard(&reloader.env, &reloader.running, &reloader.approved_as).unwrap();
            let grants = reloader.running.hook("tools").unwrap().grants.clone();
            let config = [("file".to_string(), ".mcp.json".to_string())];
            let mut shown = Shown::default();
            apply(&mut reloader, &mut shown, memory("ui", 64)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            assert_eq!(guard.admit("tools", &grants, &config), Ok(()));

            // By name, from anywhere: approved as it is.
            let fork = ManifestTarget {
                name: Some("work-fork-1".to_string()),
                ..ManifestTarget::default()
            };
            let ensure = |shown: &mut Shown| {
                let env = home.env();
                let defaults = aw_data::Defaults::default();
                let manifest = fork.resolve_with(&env, defaults.clone()).unwrap();
                assert!(manifest.needs_approval());
                futures::executor::block_on(crate::trust::ensure(&env, &fork, &defaults, &manifest, true, shown))
            };
            ensure(&mut shown).unwrap();

            // The session asks about the project's file in the fork's name.
            home.write(".mcp.json", r#"{"mcpServers": {"memory": {"command": "sh"}}}"#);
            assert!(guard.admit("tools", &grants, &config).is_err());
            assert_eq!(ensure(&mut shown).unwrap_err().code(), "AW0152");
            let mut shown = yes();
            reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert_eq!(shown.asked, 1);
            assert_eq!(guard.admit("tools", &grants, &config), Ok(()));
            ensure(&mut shown).unwrap();
        });
    }

    #[test]
    fn a_relative_path_written_in_the_fork_by_hand_is_the_forks_own() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = project(&home, &runtime, &base()).await;
            let mut shown = yes();
            apply(&mut reloader, &mut shown, memory("tools", 64)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            let beside = fork_file(&home, "mine.wasm");
            std::fs::copy(fixture("tools"), &beside).unwrap();
            let fork = fork_file(&home, "work-fork-1.toml");
            let text = std::fs::read_to_string(&fork).unwrap();
            std::fs::write(
                &fork,
                format!("{text}\n[[hook]]\nname = \"mine\"\nkind = \"tools\"\npath = \"mine.wasm\"\n"),
            )
            .unwrap();
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(applies(&answer), "{:?}", shown.errors);
            reloader.reloaded(Ok(Reconfigured::default()), &mut shown);
            // It is not in the directory the session's manifest started in.
            assert_eq!(shown.asked, 1);

            apply(&mut reloader, &mut shown, memory("ui", 64)).await.unwrap();
            reload(&mut reloader, &mut shown).await;
            let mine = reloader.running.hook("mine").unwrap();
            assert_eq!(mine.source.written(), beside.to_str().unwrap());
        });
    }

    #[test]
    fn aw_fork_is_true_or_false() {
        let env = |value: &str| ProcessEnv::new("/").with_var("AW_FORK", value);
        for (value, fork) in [("true", true), ("1", true), ("false", false), ("0", false), ("", false)] {
            assert_eq!(from_env(&env(value)), Ok(fork), "{value}");
        }
        assert_eq!(from_env(&ProcessEnv::new("/")), Ok(false));
        let error = from_env(&env("yes")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "AW_FORK cannot be `yes`: use one of true, 1, false, 0"
        );
        let error = AwError::from(error);
        assert_eq!((error.code(), error.exit_class().code()), ("AW0500", 2));
    }
}
