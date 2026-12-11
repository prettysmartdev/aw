//! `aw add`: add a component to a manifest as a hook.

use std::path::{Path, PathBuf};

use aw_data::manifest::{NewHook, SourceRef, validate_name};
use aw_data::{
    AwHome, HookKind, Lockfile, Manifest, ManifestLocator, PathOverrides, PermissionRequest, ProcessEnv, RolePaths,
};
use aw_engine::ComponentInfo;

use crate::component::ComponentArg;
use crate::error::{AwError, display_path};
use crate::frontend::{Ask, Notice, Question, Status, StatusKind};
use crate::target::ManifestTarget;

/// `aw add`, ready to run.
#[derive(Debug)]
pub struct AddCommand {
    env: ProcessEnv,
    home: AwHome,
    source: ComponentArg,
    overrides: PathOverrides,
    manifest: PathBuf,
    kind: Option<HookKind>,
    name: Option<String>,
    grant_requested: bool,
}

/// Builds an [`AddCommand`].
#[derive(Debug)]
pub struct AddCommandBuilder {
    env: ProcessEnv,
    source: String,
    target: ManifestTarget,
    kind: Option<HookKind>,
    name: Option<String>,
    grant_requested: bool,
}

/// What `aw add` added.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    /// The new entry.
    pub hook: NewHook,
    /// The manifest it was added to.
    pub manifest: PathBuf,
}

impl AddCommand {
    /// Starts building `aw add <source>` in `env`, where `source` is a
    /// component file or a registry source such as `aw:tools-fs@0.1`.
    pub fn builder(env: ProcessEnv, source: &str) -> AddCommandBuilder {
        AddCommandBuilder {
            source: source.to_string(),
            env,
            target: ManifestTarget::default(),
            kind: None,
            name: None,
            grant_requested: false,
        }
    }

    /// Fetches a registry component, adds the hook, pins its component and
    /// grants the permissions it asks for that the user accepts.
    pub async fn run_with_frontend(self, frontend: &mut dyn Ask) -> Result<Added, AwError> {
        let manifest = Manifest::load(&self.manifest)?;
        let paths = || {
            Ok(RolePaths::resolve(
                &self.home,
                &self.overrides,
                &self.env,
                &manifest.paths,
                &manifest.log,
            ))
        };
        let info = self.source.load(&self.env, paths, frontend).await?.info;
        let kinds = joined_kinds(&info, self.kind)?;
        let name = match self.name {
            Some(name) => name,
            None => self.source.default_name(),
        };
        if validate_name(&name).is_err() {
            return Err(AwError::InvalidHookName { name });
        }
        let is_default = manifest.defaults
            && aw_data::Defaults::builtin(&self.env)
                .hooks()
                .iter()
                .any(|hook| hook.name == name);
        if is_default || manifest.hooks.iter().any(|hook| hook.name == name) {
            return Err(AwError::HookExists {
                name,
                manifest: self.manifest,
            });
        }
        let source = match &self.source {
            ComponentArg::File(path) => SourceRef::path(written_path(path, manifest.dir()), manifest.dir()),
            ComponentArg::Registry { written, reference } => SourceRef::Oci {
                written: written.clone(),
                reference: reference.clone(),
            },
        };
        let mut grants = Vec::new();
        for request in &info.metadata.permissions {
            if self.grant_requested || ask_grant(frontend, &name, request)? {
                grants.push(request.clone());
            } else {
                frontend.notice(Notice::Warning(format!(
                    "`{name}` asks for {request}, which was not granted; grant it with `aw add --yes` or in its permissions"
                )));
            }
        }
        let hook = NewHook {
            name,
            kind: self.kind,
            source,
            config: toml::Table::new(),
            grants,
        };
        let mut text = manifest.file().text().to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&hook.to_toml());
        Manifest::parse(aw_data::SourceFile::new(&self.manifest, text.clone()))?;
        aw_data::write_atomic(&self.manifest, text.as_bytes()).map_err(AwError::io("write", &self.manifest))?;
        let lock_path = self.manifest.with_extension("lock");
        let mut lock = Lockfile::load(&lock_path)?;
        lock.set(&hook.name, hook.source.written(), info.digest);
        lock.save(&lock_path)?;
        let granted = if hook.grants.is_empty() {
            "no permissions".to_string()
        } else {
            hook.grants
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(hook.name.clone()),
            text: format!(
                "added as {} hook to {}",
                kinds_phrase(&kinds),
                display_path(&self.manifest, &self.env)
            ),
            detail: Some(format!("sha256:{}, granted {granted}", info.digest.short())),
        });
        Ok(Added {
            hook,
            manifest: self.manifest,
        })
    }
}

/// Asks whether to grant `request`; without a person to ask, it is not
/// granted.
fn ask_grant(frontend: &mut dyn Ask, hook: &str, request: &PermissionRequest) -> Result<bool, AwError> {
    if !frontend.interactive() {
        return Ok(false);
    }
    let question = Question::yes_no(format!("Grant `{hook}` {request}"), false);
    Ok(frontend.ask(&question)? == 0)
}

/// The kinds the hook will join: the one `kind` narrows it to, else every
/// kind the component exports.
fn joined_kinds(info: &ComponentInfo, kind: Option<HookKind>) -> Result<Vec<HookKind>, AwError> {
    let exported: Vec<HookKind> = info.hooks.iter().map(|hook| hook.kind).collect();
    match kind {
        Some(kind) if exported.contains(&kind) => Ok(vec![kind]),
        Some(kind) => Err(AwError::KindNotExported {
            path: info.path.clone(),
            kind,
        }),
        None if exported.is_empty() => Err(AwError::NoHookExport {
            path: info.path.clone(),
        }),
        None => Ok(exported),
    }
}

/// `a gate`, `an output and prompt`, `a model, tools and gate`.
fn kinds_phrase(kinds: &[HookKind]) -> String {
    let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
    let listed = match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let article = if listed.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {listed}")
}

/// `source` as the manifest should name it: relative when it is under the
/// manifest's directory, else absolute.
fn written_path(source: &Path, manifest_dir: &Path) -> String {
    let source = std::fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let dir = std::fs::canonicalize(manifest_dir).unwrap_or_else(|_| manifest_dir.to_path_buf());
    match source.strip_prefix(&dir) {
        Ok(relative) => relative.to_string_lossy().into_owned(),
        Err(_) => source.to_string_lossy().into_owned(),
    }
}

impl AddCommandBuilder {
    /// Adds to the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Narrows the hook to `kind`; by default it joins every kind its
    /// component exports.
    pub fn kind(mut self, kind: Option<HookKind>) -> Self {
        self.kind = kind;
        self
    }

    /// Names the hook `name` instead of after the file.
    pub fn name(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }

    /// Grants everything the component asks for without asking.
    pub fn grant_requested(mut self, grant: bool) -> Self {
        self.grant_requested = grant;
        self
    }

    /// Finds the manifest to add to.
    pub fn build(self) -> Result<AddCommand, AwError> {
        let home = AwHome::resolve(&self.env)?;
        let located = ManifestLocator::new()
            .path(self.target.path.clone())
            .name(self.target.name.clone())
            .locate(&self.env, &home)?;
        let source = ComponentArg::parse(&self.source, &self.env)?;
        Ok(AddCommand {
            env: self.env,
            home,
            source,
            overrides: self.target.overrides,
            manifest: located.path,
            kind: self.kind,
            name: self.name,
            grant_requested: self.grant_requested,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_read_as_a_phrase() {
        assert_eq!(kinds_phrase(&[HookKind::Gate]), "a gate");
        assert_eq!(
            kinds_phrase(&[HookKind::Output, HookKind::Prompt]),
            "an output and prompt"
        );
        assert_eq!(
            kinds_phrase(&[HookKind::Model, HookKind::Tools, HookKind::Gate]),
            "a model, tools and gate"
        );
    }

    #[test]
    fn paths_under_the_manifest_stay_relative() {
        let dir = tempfile::tempdir().unwrap();
        let component = dir.path().join("hooks").join("a.wasm");
        std::fs::create_dir_all(component.parent().unwrap()).unwrap();
        std::fs::write(&component, b"").unwrap();
        assert_eq!(written_path(&component, dir.path()), "hooks/a.wasm");
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(written_path(&component, elsewhere.path()).ends_with("hooks/a.wasm"));
        assert!(Path::new(&written_path(&component, elsewhere.path())).is_absolute());
    }
}
