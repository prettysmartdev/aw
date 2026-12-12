//! `aw test`: build a hook crate and run its test cases.

use std::path::{Path, PathBuf};
use std::time::Instant;

use aw_data::{AwHome, Manifest, ManifestLocator, ProcessEnv};
use aw_engine::harness::{CaseOptions, CaseOutcome, LiveModel, find_cases, run_case};
use serde::Deserialize;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind, count, seconds};
use crate::target::ManifestTarget;

/// `aw test`, ready to run.
#[derive(Debug)]
pub struct TestCommand {
    env: ProcessEnv,
    dir: PathBuf,
    record: Option<ManifestTarget>,
    cache_dir: PathBuf,
}

/// Builds a [`TestCommand`].
#[derive(Debug)]
pub struct TestCommandBuilder {
    env: ProcessEnv,
    dir: Option<PathBuf>,
    target: ManifestTarget,
    record: bool,
}

/// How the test cases went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestOutcome {
    /// The component built.
    pub component: PathBuf,
    /// Cases whose calls matched their golden files.
    pub passed: usize,
    /// Cases whose golden files (and transcripts) were written.
    pub recorded: usize,
}

impl TestCommand {
    /// Starts building `aw test` in `env`.
    pub fn builder(env: ProcessEnv) -> TestCommandBuilder {
        TestCommandBuilder {
            env,
            dir: None,
            target: ManifestTarget::default(),
            record: false,
        }
    }

    /// Builds the crate with cargo, runs every case in `tests/` and fails
    /// when any differs from its golden file.
    pub async fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<TestOutcome, AwError> {
        let component = self.build(frontend).await?;
        let cases = find_cases(&self.dir)?;
        let live = match &self.record {
            Some(target) => Some(self.live_model(target).await?),
            None => None,
        };
        let options = CaseOptions {
            cache_dir: Some(self.cache_dir.clone()),
            live_model: live.as_ref(),
            path: self.env.var(aw_data::vars::PATH).map(str::to_string),
        };
        let (mut passed, mut recorded, mut failed) = (0, 0, 0);
        for case in &cases {
            let name = case
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (kind, text) = match run_case(&component, case, &options).await? {
                CaseOutcome::Passed => {
                    passed += 1;
                    (StatusKind::Done, "passed".to_string())
                }
                CaseOutcome::Recorded => {
                    recorded += 1;
                    (StatusKind::Done, "recorded".to_string())
                }
                CaseOutcome::Failed { diff } => {
                    failed += 1;
                    frontend.print(&format!("--- {name}: - golden, + now\n{diff}"));
                    (StatusKind::Failed, "differs from its golden file".to_string())
                }
            };
            frontend.status(Status {
                kind,
                subject: Some(name),
                text,
                detail: None,
            });
        }
        if let Some(live) = live {
            live.stop().await;
        }
        if failed > 0 {
            return Err(AwError::TestsFailed {
                failed,
                total: cases.len(),
            });
        }
        let summary = match (passed, recorded) {
            (0, 0) => format!("no test cases in {}", display_path(&self.dir.join("tests"), &self.env)),
            (passed, 0) => format!("{} passed", count(passed, "case")),
            (0, recorded) => format!("{} recorded", count(recorded, "case")),
            (passed, recorded) => format!("{} passed, {recorded} recorded", count(passed, "case")),
        };
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: None,
            text: summary,
            detail: None,
        });
        Ok(TestOutcome {
            component,
            passed,
            recorded,
        })
    }

    /// Runs `cargo build --release --target wasm32-wasip3` in the crate and returns the component
    /// it built. Cargo's own output goes to stderr as it comes.
    async fn build(&self, frontend: &mut dyn Frontend) -> Result<PathBuf, AwError> {
        let started = Instant::now();
        let subject = self.dir.file_name().map_or_else(
            || display_path(&self.dir, &self.env),
            |name| name.to_string_lossy().into_owned(),
        );
        frontend.status(Status {
            kind: StatusKind::Working,
            subject: Some(subject.clone()),
            text: "building".into(),
            detail: None,
        });
        let output = tokio::process::Command::new("cargo")
            .args([
                "build",
                "--release",
                "--target",
                "wasm32-wasip3",
                "--message-format=json-render-diagnostics",
            ])
            .current_dir(&self.dir)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|source| AwError::Cargo { source })?;
        let built = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<Artifact>(line).ok())
            .filter(|artifact| {
                artifact.reason == "compiler-artifact" && artifact.target.kind.iter().any(|kind| kind == "cdylib")
            })
            .flat_map(|artifact| artifact.filenames)
            .find(|file| file.extension().is_some_and(|ext| ext == "wasm"));
        let component = match (output.status.success(), built) {
            (true, Some(component)) => component,
            _ => return Err(AwError::BuildFailed { path: self.dir.clone() }),
        };
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(subject),
            text: format!("built {}", display_path(&component, &self.env)),
            detail: Some(seconds(started.elapsed())),
        });
        Ok(component)
    }

    /// The model hooks of the manifest `target` selects, to record with.
    async fn live_model(&self, target: &ManifestTarget) -> Result<LiveModel, AwError> {
        let home = AwHome::resolve(&self.env)?;
        let located = ManifestLocator::new()
            .path(target.path.clone())
            .name(target.name.clone())
            .locate(&self.env, &home)?;
        let manifest = Manifest::load(&located.path)?;
        Ok(LiveModel::start(manifest, &self.env, &self.cache_dir).await?)
    }
}

/// A line of cargo's JSON output, as far as `aw test` reads it.
#[derive(Deserialize)]
struct Artifact {
    reason: String,
    #[serde(default)]
    target: ArtifactTarget,
    #[serde(default)]
    filenames: Vec<PathBuf>,
}

#[derive(Default, Deserialize)]
struct ArtifactTarget {
    #[serde(default)]
    kind: Vec<String>,
}

impl TestCommandBuilder {
    /// Tests the crate in `dir` instead of the current directory.
    pub fn dir(mut self, dir: Option<&str>) -> Self {
        self.dir = dir.map(|dir| self.env.absolute(dir));
        self
    }

    /// Takes `--record`'s manifest, and the cache directory, from `target`.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Records transcripts and golden files with the selected manifest's
    /// model hooks.
    pub fn record(mut self, record: bool) -> Self {
        self.record = record;
        self
    }

    /// Checks that the directory is a crate.
    pub fn build(self) -> Result<TestCommand, AwError> {
        let dir = self.dir.unwrap_or_else(|| self.env.cwd().to_path_buf());
        if !Path::new(&dir).join("Cargo.toml").is_file() {
            return Err(AwError::NotACrate { path: dir });
        }
        let cache_dir = crate::cache::target_paths(&self.env, &self.target)?
            .cache_dir()
            .to_path_buf();
        Ok(TestCommand {
            env: self.env,
            dir,
            record: self.record.then_some(self.target),
            cache_dir,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifacts_come_from_cargo_json() {
        let line =
            r#"{"reason":"compiler-artifact","target":{"kind":["cdylib"]},"filenames":["/t/release/no_rm.wasm"]}"#;
        let artifact: Artifact = serde_json::from_str(line).unwrap();
        assert_eq!(artifact.filenames, [PathBuf::from("/t/release/no_rm.wasm")]);
        let other: Artifact = serde_json::from_str(r#"{"reason":"build-finished","success":true}"#).unwrap();
        assert!(other.filenames.is_empty());
    }

    #[test]
    fn directories_without_a_manifest_are_not_crates() {
        let dir = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new(dir.path()).with_var("AW_HOME", dir.path().join("home").to_string_lossy());
        assert!(matches!(
            TestCommand::builder(env.clone()).build(),
            Err(AwError::NotACrate { .. })
        ));
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        assert!(TestCommand::builder(env).build().is_ok());
    }
}
