//! TOML to [`Manifest`]: serde does the shape, this module the meaning.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml::Spanned;

use super::{
    ADD_DIR, Alias, AliasTarget, ConversationAccess, Exposure, FsGrant, FsMode, HookConfig, HookEntry, HookKind,
    LimitOverrides, LogSettings, MAX_STATUS_LINES, Manifest, ManifestError, ManifestPaths, NAMESPACE_SEPARATOR,
    Permissions, PluginEntry, PluginHookGrants, PluginSource, Removal, SettingOverride, SourceRef, StackName,
    TerminalSettings, validate_env_name, validate_name, validate_namespaced_name, validate_program, validate_scheme,
};
use crate::config::ConfigLocations;
use crate::oci::InvalidReference;
use crate::settings::{validate_command_name, validate_flag_name};
use crate::source::SourceFile;
use crate::version::{RequiresError, check_requires};

/// The manifest format version this aw reads.
const FORMAT_VERSION: i64 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    aw: RawAw,
    #[serde(default)]
    hook: Vec<Spanned<RawHook>>,
    #[serde(default)]
    plugin: Vec<Spanned<RawPlugin>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPlugin {
    path: Option<Spanned<String>>,
    name: Option<Spanned<String>>,
    permissions: Option<RawPermissions>,
    #[serde(default)]
    hooks: BTreeMap<String, Spanned<RawPluginHook>>,
    skills: Option<bool>,
    mcp: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPluginHook {
    permissions: Option<RawPermissions>,
    config: Option<Spanned<toml::Table>>,
}

/// The fields that say which aw and which format a manifest is for, read
/// before anything else so that a newer manifest gets a clear message rather
/// than an unknown-field error.
#[derive(Deserialize)]
struct RawVersions {
    aw: Option<RawAwVersions>,
}

#[derive(Deserialize)]
struct RawAwVersions {
    requires: Option<Spanned<toml::Value>>,
    manifest: Option<Spanned<toml::Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAw {
    #[allow(dead_code, reason = "checked before the shape, by `RawVersions`; required here")]
    manifest: Spanned<i64>,
    #[allow(dead_code, reason = "checked before the shape, by `RawVersions`")]
    requires: Option<String>,
    forked_from: Option<Spanned<String>>,
    defaults: Option<bool>,
    #[serde(default)]
    remove: Vec<Spanned<String>>,
    log: Option<RawLog>,
    paths: Option<RawPaths>,
    terminal: Option<RawTerminal>,
    #[serde(default)]
    aliases: BTreeMap<String, Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLog {
    level: Option<Spanned<String>>,
    stderr: Option<Spanned<String>>,
    file: Option<Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTerminal {
    osc: Option<Spanned<String>>,
    title: Option<Spanned<String>>,
    program_status: Option<Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPaths {
    state: Option<Spanned<String>>,
    data: Option<Spanned<String>>,
    cache: Option<Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHook {
    name: Spanned<String>,
    replace: Option<bool>,
    kind: Option<Spanned<RawKinds>>,
    path: Option<Spanned<String>>,
    source: Option<Spanned<String>>,
    sha256: Option<Spanned<String>>,
    stack: Option<Spanned<String>>,
    uses: Option<Spanned<BTreeMap<String, String>>>,
    config: Option<Spanned<toml::Table>>,
    permissions: Option<RawPermissions>,
    limits: Option<RawLimits>,
    #[serde(default)]
    settings: BTreeMap<String, Spanned<RawSettingOverride>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettingOverride {
    flag: Option<RawExposure>,
    runtime: Option<bool>,
    command: Option<RawExposure>,
}

/// `flag = false`, `flag = true` or `flag = "name"`.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawExposure {
    On(bool),
    Name(String),
}

/// `kind = "output"` or `kind = ["output", "prompt"]`.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawKinds {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPermissions {
    #[serde(default)]
    fs: Vec<Spanned<RawFsGrant>>,
    #[serde(default)]
    http: Vec<Spanned<String>>,
    #[serde(default)]
    schemes: Vec<Spanned<String>>,
    #[serde(default)]
    env: Vec<Spanned<String>>,
    #[serde(default)]
    process: Vec<Spanned<String>>,
    conversation: Option<Spanned<String>>,
    status: Option<Spanned<i64>>,
    #[serde(default)]
    terminal: bool,
    #[serde(default)]
    manifest: bool,
    #[serde(default)]
    suggest: bool,
    #[serde(default)]
    stdio: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFsGrant {
    host: String,
    guest: Option<String>,
    mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    memory_mb: Option<Spanned<i64>>,
    call_timeout_ms: Option<Spanned<i64>>,
}

/// The largest memory cap a hook may ask for, in MiB.
pub(super) const MAX_MEMORY_MB: i64 = 4096;
/// The longest per-call deadline a hook may ask for, in milliseconds.
pub(super) const MAX_CALL_TIMEOUT_MS: i64 = 3_600_000;

pub(super) fn parse(file: SourceFile) -> Result<Manifest, ManifestError> {
    // Parse once as plain TOML so syntax errors are told apart from shape errors.
    let table = toml::from_str::<toml::Table>(file.text()).map_err(|error| {
        // Invalid TOML cannot be inspected reliably for secret templates.
        let message = error.message().to_string();
        let location = file.clone().without_excerpts().location(error.span().unwrap_or(0..0));
        ManifestError::Syntax { message, location }
    })?;
    // Templates can contain sensitive literal text. Keep the exact location,
    // but never echo them through an error's source excerpt, even when the
    // error concerns a neighbouring value on the same line.
    fn holds_format(value: &toml::Value) -> bool {
        match value {
            toml::Value::Table(table) => {
                (table.contains_key("format") && table.keys().any(|key| key.eq_ignore_ascii_case("env")))
                    || table.values().any(holds_format)
            }
            toml::Value::Array(items) => items.iter().any(holds_format),
            _ => false,
        }
    }
    let file = if table.values().any(holds_format) {
        file.without_excerpts()
    } else {
        file
    };
    let located = |error: toml::de::Error| (error.message().to_string(), file.location(error.span().unwrap_or(0..0)));
    let requires = check_versions(&file)?;
    let raw: RawManifest = toml::from_str(file.text()).map_err(|error| {
        let (message, location) = located(error);
        ManifestError::Invalid { message, location }
    })?;
    let doc = toml_edit::Document::parse(file.text()).ok();
    let parser = Parser {
        file: &file,
        doc: doc.as_ref(),
    };
    let forked_from = raw.aw.forked_from.map(|path| parser.forked_from(path)).transpose()?;
    let log = parser.log(raw.aw.log)?;
    let paths = raw
        .aw
        .paths
        .map(|paths| parser.paths(paths))
        .transpose()?
        .unwrap_or_default();
    let terminal = parser.terminal(raw.aw.terminal)?;
    let remove = raw
        .aw
        .remove
        .into_iter()
        .map(|name| parser.removal(name))
        .collect::<Result<_, _>>()?;
    let aliases = raw
        .aw
        .aliases
        .into_iter()
        .map(|(name, target)| parser.alias(name, target))
        .collect::<Result<_, _>>()?;
    let mut names = BTreeSet::new();
    let mut hooks = Vec::with_capacity(raw.hook.len());
    for (index, raw_hook) in raw.hook.into_iter().enumerate() {
        let hook = parser.hook(index, raw_hook)?;
        if !names.insert(hook.name.clone()) {
            return Err(ManifestError::DuplicateName {
                name: hook.name,
                location: hook.location,
            });
        }
        hooks.push(hook);
    }
    let plugins = raw
        .plugin
        .into_iter()
        .enumerate()
        .map(|(index, raw_plugin)| parser.plugin(index, raw_plugin))
        .collect::<Result<_, _>>()?;
    Ok(Manifest {
        plugins,
        forked_from,
        defaults: raw.aw.defaults.unwrap_or(true),
        requires,
        remove,
        log,
        paths,
        terminal,
        hooks,
        aliases,
        file,
    })
}

/// Checks `[aw] requires` against this aw, then `[aw] manifest` against
/// the format this aw reads, before the rest of the manifest is read.
/// Returns `requires`.
fn check_versions(file: &SourceFile) -> Result<Option<String>, ManifestError> {
    let invalid = |message: String, span: Range<usize>| ManifestError::Invalid {
        message,
        location: file.location(span),
    };
    // A manifest this fails on fails the full parse below with a better message.
    let Ok(RawVersions { aw: Some(aw) }) = toml::from_str::<RawVersions>(file.text()) else {
        return Ok(None);
    };
    let requires = match aw.requires {
        None => None,
        Some(value) => {
            let span = value.span();
            let toml::Value::String(requires) = value.into_inner() else {
                return Err(invalid(
                    "`requires` must be a version requirement such as \">=0.2\"".to_string(),
                    span,
                ));
            };
            match check_requires(&requires) {
                Ok(()) => Some(requires),
                Err(error @ RequiresError::Invalid { .. }) => return Err(invalid(error.to_string(), span)),
                Err(RequiresError::Unmet { requires }) => {
                    return Err(ManifestError::NeedsNewerAw {
                        requires,
                        location: file.location(span),
                    });
                }
            }
        }
    };
    if let Some(version) = aw.manifest
        && let toml::Value::Integer(found) = version.get_ref()
        && *found != FORMAT_VERSION
    {
        return Err(ManifestError::UnsupportedVersion {
            found: *found,
            location: file.location(version.span()),
        });
    }
    Ok(requires)
}

/// One step to an item of the `toml_edit` document.
enum Step<'a> {
    Key(&'a str),
    Index(usize),
}

struct Parser<'a> {
    file: &'a SourceFile,
    /// The same text with spans kept, for where nested config values are.
    doc: Option<&'a toml_edit::Document<&'a str>>,
}

impl Parser<'_> {
    /// Where each nested key and value of the `config` item at `steps` is
    /// written.
    fn config_locations(&self, steps: &[Step<'_>]) -> ConfigLocations {
        let mut item = self.doc.map(toml_edit::Document::as_item);
        for step in steps {
            item = item.and_then(|item| match step {
                Step::Key(key) => item.get(*key),
                Step::Index(index) => item.get(*index),
            });
        }
        item.map(|item| ConfigLocations::index(self.file, item))
            .unwrap_or_default()
    }

    fn dir(&self) -> &Path {
        self.file.path().parent().unwrap_or(Path::new("."))
    }

    fn invalid(&self, message: String, span: Range<usize>) -> ManifestError {
        ManifestError::Invalid {
            message,
            location: self.file.location(span),
        }
    }

    /// Refuses a path that holds a control or other hidden character: a
    /// path is shown in errors, `aw check` and the approval prompts, where
    /// an escape sequence could redraw what the user is asked.
    fn plain_path(&self, field: &str, path: &str, span: Range<usize>) -> Result<(), ManifestError> {
        if crate::text::has_hidden(path) {
            return Err(self.invalid(
                format!(
                    "{field} `{}` holds a control or invisible character, which a path here may not",
                    crate::text::visible(path)
                ),
                span,
            ));
        }
        Ok(())
    }

    fn forked_from(&self, path: Spanned<String>) -> Result<PathBuf, ManifestError> {
        self.plain_path("forked_from", path.get_ref(), path.span())?;
        let span = path.span();
        let path = PathBuf::from(path.into_inner());
        if !path.is_absolute() {
            return Err(self.invalid(
                "`forked_from` must be the absolute path of the manifest this one was forked from".to_string(),
                span,
            ));
        }
        Ok(path)
    }

    fn log(&self, raw: Option<RawLog>) -> Result<LogSettings, ManifestError> {
        let mut log = LogSettings::default();
        let Some(raw) = raw else { return Ok(log) };
        if let Some(level) = raw.level {
            log.level = level.get_ref().parse().map_err(|e| self.invalid(e, level.span()))?;
        }
        if let Some(stderr) = raw.stderr {
            log.stderr = stderr.get_ref().parse().map_err(|e| self.invalid(e, stderr.span()))?;
        }
        if let Some(file) = raw.file {
            self.plain_path("log file", file.get_ref(), file.span())?;
            log.file = Some(self.dir().join(file.into_inner()));
        }
        Ok(log)
    }

    fn terminal(&self, raw: Option<RawTerminal>) -> Result<TerminalSettings, ManifestError> {
        let mut terminal = TerminalSettings::default();
        let Some(raw) = raw else { return Ok(terminal) };
        let invalid = |message: String, span: Range<usize>| ManifestError::InvalidTerminal {
            message,
            location: self.file.location(span),
        };
        if let Some(osc) = raw.osc {
            terminal.osc = osc.get_ref().parse().map_err(|e| invalid(e, osc.span()))?;
        }
        if let Some(title) = raw.title {
            terminal.title = title.get_ref().parse().map_err(|e| invalid(e, title.span()))?;
        }
        if let Some(status) = raw.program_status {
            terminal.program_status = status.get_ref().parse().map_err(|e| invalid(e, status.span()))?;
        }
        Ok(terminal)
    }

    fn paths(&self, raw: RawPaths) -> Result<ManifestPaths, ManifestError> {
        // aw runs the compiled code in its cache natively, outside the
        // sandbox. A manifest can come from anywhere (a cloned repository),
        // so it never chooses where that code is read from.
        if let Some(cache) = raw.cache {
            return Err(self.invalid(
                "a manifest cannot move the cache, because aw runs the compiled code in it natively; \
                 use `--cache-dir` or `AW_CACHE_DIR`"
                    .to_string(),
                cache.span(),
            ));
        }
        let resolve = |path: Option<Spanned<String>>| {
            path.map(|path| {
                self.plain_path("path", path.get_ref(), path.span())?;
                Ok(self.dir().join(path.into_inner()))
            })
            .transpose()
        };
        Ok(ManifestPaths {
            state: resolve(raw.state)?,
            data: resolve(raw.data)?,
        })
    }

    fn hook(&self, index: usize, raw: Spanned<RawHook>) -> Result<HookEntry, ManifestError> {
        let header = raw.span();
        let raw = raw.into_inner();
        let location = self.file.location_between(header, raw.name.span());
        let name = raw.name.get_ref().clone();
        let replace = raw.replace.unwrap_or(false);
        self.hook_name(&raw.name, replace)?;
        let kinds = raw
            .kind
            .map(|kinds| self.kinds(&kinds))
            .transpose()?
            .unwrap_or_default();
        let source = match (raw.path, raw.source) {
            (Some(path), None) => {
                self.plain_path("path", path.get_ref(), path.span())?;
                SourceRef::path(path.into_inner(), self.dir())
            }
            (None, Some(source)) => {
                SourceRef::oci(source.get_ref().as_str()).map_err(|InvalidReference(message)| {
                    ManifestError::InvalidSource {
                        hook: name.clone(),
                        message,
                        location: self.file.location(source.span()),
                    }
                })?
            }
            (Some(_), Some(source)) => {
                return Err(self.invalid(
                    format!("hook `{name}` sets both `path` and `source`; keep one"),
                    source.span(),
                ));
            }
            (None, None) => return Err(ManifestError::MissingSource { hook: name, location }),
        };
        let sha256 = raw
            .sha256
            .map(|sha| {
                sha.get_ref().parse().map_err(|_| ManifestError::InvalidDigest {
                    hook: name.clone(),
                    location: self.file.location(sha.span()),
                })
            })
            .transpose()?;
        let (stack, stack_location) = match raw.stack {
            Some(stack) if kinds.contains(&HookKind::Driver) => {
                return Err(ManifestError::DriverStack {
                    hook: name,
                    location: self.file.location(stack.span()),
                });
            }
            Some(stack) => (self.stack_name(&stack)?, Some(self.file.location(stack.span()))),
            None => (StackName::main(), None),
        };
        let (uses, uses_location) = match raw.uses {
            Some(uses) => (self.uses(&name, &uses)?, Some(self.file.location(uses.span()))),
            None => (BTreeMap::new(), None),
        };
        let config = match raw.config {
            Some(config) => HookConfig {
                location: self.file.location(config.span()),
                table: config.into_inner(),
                locations: self.config_locations(&[Step::Key("hook"), Step::Index(index), Step::Key("config")]),
            },
            None => HookConfig {
                table: toml::Table::new(),
                location: location.clone(),
                locations: ConfigLocations::default(),
            },
        };
        let permissions = raw
            .permissions
            .map(|permissions| self.permissions(&name, permissions))
            .transpose()?
            .unwrap_or_default();
        let limits = raw
            .limits
            .map(|limits| self.limits(&name, limits))
            .transpose()?
            .unwrap_or_default();
        let settings = raw
            .settings
            .into_iter()
            .map(|(key, change)| self.setting_override(key, change))
            .collect::<Result<_, _>>()?;
        Ok(HookEntry {
            name,
            replace,
            kinds,
            source,
            sha256,
            stack,
            stack_location,
            uses,
            uses_location,
            config,
            permissions,
            limits,
            settings,
            location,
        })
    }

    /// One `[[plugin]]` entry.
    fn plugin(&self, index: usize, raw: Spanned<RawPlugin>) -> Result<PluginEntry, ManifestError> {
        let header = raw.span();
        let raw = raw.into_inner();
        let location = self.file.location(header.start..header.start + "[[plugin]]".len());
        let source = match (raw.path, raw.name) {
            (Some(path), None) => {
                self.plain_path("path", path.get_ref(), path.span())?;
                PluginSource::Path {
                    resolved: self.dir().join(path.get_ref()),
                    written: path.into_inner(),
                }
            }
            (None, Some(name)) => {
                if !crate::plugin::valid_plugin_name(name.get_ref()) {
                    return Err(ManifestError::InvalidName {
                        name: name.get_ref().clone(),
                        location: self.file.location(name.span()),
                    });
                }
                PluginSource::Named(name.into_inner())
            }
            _ => return Err(ManifestError::PluginSource { location }),
        };
        let label = source.written();
        let permissions = match raw.permissions {
            None => Permissions::default(),
            Some(mut permissions) => {
                let only = |set: bool, field: &str| {
                    if set {
                        Err(ManifestError::InvalidGrant {
                            hook: label.clone(),
                            message: format!(
                                "a plugin's `permissions` grant its MCP servers only `http`, `schemes`, `env` and `process`; `{field}` is for a hook, under `hooks.<name>.permissions`"
                            ),
                            location: location.clone(),
                        })
                    } else {
                        Ok(())
                    }
                };
                only(!permissions.fs.is_empty(), "fs")?;
                only(permissions.conversation.is_some(), "conversation")?;
                only(permissions.status.is_some(), "status")?;
                only(permissions.terminal, "terminal")?;
                only(permissions.manifest, "manifest")?;
                only(permissions.suggest, "suggest")?;
                only(permissions.stdio, "stdio")?;
                // `./bin/x` names a program in the plugin; resolving it
                // needs the plugin, so it is checked when the plugin is read.
                let process = std::mem::take(&mut permissions.process)
                    .into_iter()
                    .map(|program| {
                        if program.get_ref().starts_with("./") {
                            return Ok(program.into_inner());
                        }
                        validate_program(program.get_ref())
                            .map(|()| program.get_ref().clone())
                            .map_err(|message| ManifestError::InvalidGrant {
                                hook: label.clone(),
                                message,
                                location: self.file.location(program.span()),
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let mut parsed = self.permissions(&label, permissions)?;
                parsed.process = process;
                parsed
            }
        };
        let hooks = raw
            .hooks
            .into_iter()
            .map(|(name, hook)| {
                let span = hook.span();
                let hook = hook.into_inner();
                if validate_name(&name).is_err() {
                    return Err(ManifestError::InvalidName {
                        name,
                        location: self.file.location(span),
                    });
                }
                let permissions = hook
                    .permissions
                    .map(|permissions| self.permissions(&name, permissions))
                    .transpose()?
                    .unwrap_or_default();
                let config = hook.config.map(|config| HookConfig {
                    location: self.file.location(config.span()),
                    table: config.into_inner(),
                    locations: self.config_locations(&[
                        Step::Key("plugin"),
                        Step::Index(index),
                        Step::Key("hooks"),
                        Step::Key(&name),
                        Step::Key("config"),
                    ]),
                });
                Ok((
                    name,
                    PluginHookGrants {
                        permissions,
                        config,
                        location: self.file.location(span),
                    },
                ))
            })
            .collect::<Result<_, _>>()?;
        Ok(PluginEntry {
            source,
            permissions,
            hooks,
            skills: raw.skills.unwrap_or(true),
            mcp: raw.mcp.unwrap_or(true),
            location,
        })
    }

    /// One `settings.<key>` entry of a hook.
    fn setting_override(
        &self,
        key: String,
        raw: Spanned<RawSettingOverride>,
    ) -> Result<(String, SettingOverride), ManifestError> {
        let span = raw.span();
        let raw = raw.into_inner();
        if validate_name(&key).is_err() {
            return Err(self.invalid(format!("`{key}` is not a setting key"), span));
        }
        let exposure = |raw: Option<RawExposure>, check: fn(&str) -> Result<(), String>| match raw {
            None => Ok(None),
            Some(RawExposure::On(false)) => Ok(Some(Exposure::Hidden)),
            Some(RawExposure::On(true)) => Ok(Some(Exposure::Shown)),
            Some(RawExposure::Name(name)) => check(&name)
                .map(|()| Some(Exposure::Named(name)))
                .map_err(|message| self.invalid(message, span.clone())),
        };
        let flag = exposure(raw.flag, validate_flag_name)?;
        let command = exposure(raw.command, validate_command_name)?;
        Ok((
            key,
            SettingOverride {
                flag,
                runtime: raw.runtime,
                command,
                location: self.file.location(span),
            },
        ))
    }

    /// One `[aw.aliases]` entry: `name = "hook.key"` for a setting, or
    /// `name = "hook:command"` for a hook's command.
    fn alias(&self, name: String, target: Spanned<String>) -> Result<Alias, ManifestError> {
        let span = target.span();
        let location = self.file.location(span.clone());
        let written = target.into_inner();
        let invalid = |reason: String| ManifestError::InvalidAlias {
            name: name.clone(),
            reason,
            location: location.clone(),
        };
        if validate_flag_name(&name).is_err() && validate_command_name(&name).is_err() {
            return Err(invalid(
                "its name must be a flag or command name: lowercase letters, digits and `-`, starting with a letter"
                    .to_string(),
            ));
        }
        let hook_name = |hook: &str| validate_name(hook).is_ok() || validate_namespaced_name(hook).is_ok();
        let target = if let Some((hook, key)) = written.rsplit_once('.')
            && hook_name(hook)
            && validate_name(key).is_ok()
        {
            AliasTarget::Setting {
                hook: hook.to_string(),
                key: key.to_string(),
            }
        } else if let Some((hook, command)) = written.rsplit_once(NAMESPACE_SEPARATOR)
            && hook_name(hook)
            && validate_command_name(command).is_ok()
        {
            AliasTarget::Command {
                hook: hook.to_string(),
                command: command.to_string(),
            }
        } else {
            return Err(invalid(format!(
                "`{written}` must name a setting as `hook.key` or a command as `hook:command`"
            )));
        };
        Ok(Alias { name, target, location })
    }

    /// Checks a hook's name. `:` is reserved for hooks from plugins,
    /// `<plugin>:<hook>`, which an entry may name only to replace one.
    fn hook_name(&self, raw: &Spanned<String>, replace: bool) -> Result<(), ManifestError> {
        let name = raw.get_ref();
        let location = || self.file.location(raw.span());
        if !name.contains(NAMESPACE_SEPARATOR) {
            return validate_name(name).map_err(|_| ManifestError::InvalidName {
                name: name.clone(),
                location: location(),
            });
        }
        match (validate_namespaced_name(name), replace) {
            (Ok(()), true) => Ok(()),
            (Ok(()), false) => Err(ManifestError::ReservedName {
                name: name.clone(),
                location: location(),
            }),
            (Err(_), _) => Err(ManifestError::InvalidName {
                name: name.clone(),
                location: location(),
            }),
        }
    }

    /// A name in `[aw] remove`: a hook's name, plain or namespaced.
    fn removal(&self, raw: Spanned<String>) -> Result<Removal, ManifestError> {
        let location = self.file.location(raw.span());
        let name = raw.into_inner();
        if validate_name(&name).is_err() && validate_namespaced_name(&name).is_err() {
            return Err(ManifestError::InvalidName { name, location });
        }
        Ok(Removal { name, location })
    }

    /// The kinds `kind` narrows a hook to, in kind order.
    fn kinds(&self, raw: &Spanned<RawKinds>) -> Result<Vec<HookKind>, ManifestError> {
        let written = match raw.get_ref() {
            RawKinds::One(kind) => std::slice::from_ref(kind),
            RawKinds::Many(kinds) => kinds.as_slice(),
        };
        let unknown = |kind: &str| ManifestError::UnknownKind {
            kind: kind.to_string(),
            location: self.file.location(raw.span()),
        };
        if written.is_empty() {
            return Err(self.invalid(
                "`kind` is empty: name the kinds to narrow the hook to, or leave `kind` out to use every kind its component exports".to_string(),
                raw.span(),
            ));
        }
        let mut kinds = written
            .iter()
            .map(|kind| kind.parse().map_err(|_| unknown(kind)))
            .collect::<Result<Vec<HookKind>, _>>()?;
        kinds.sort();
        kinds.dedup();
        Ok(kinds)
    }

    fn stack_name(&self, raw: &Spanned<String>) -> Result<StackName, ManifestError> {
        raw.get_ref().parse().map_err(|_| ManifestError::InvalidName {
            name: raw.get_ref().clone(),
            location: self.file.location(raw.span()),
        })
    }

    fn uses(
        &self,
        hook: &str,
        raw: &Spanned<BTreeMap<String, String>>,
    ) -> Result<BTreeMap<HookKind, StackName>, ManifestError> {
        let location = || self.file.location(raw.span());
        raw.get_ref()
            .iter()
            .map(|(kind, stack)| {
                let kind: HookKind = kind.parse().map_err(|_| ManifestError::UnknownKind {
                    kind: kind.clone(),
                    location: location(),
                })?;
                if kind == HookKind::Driver {
                    return Err(ManifestError::DriverStack {
                        hook: hook.to_string(),
                        location: location(),
                    });
                }
                let stack = stack.parse().map_err(|_| ManifestError::InvalidName {
                    name: stack.clone(),
                    location: location(),
                })?;
                Ok((kind, stack))
            })
            .collect()
    }

    fn permissions(&self, hook: &str, raw: RawPermissions) -> Result<Permissions, ManifestError> {
        let invalid = |message: String, span: Range<usize>| ManifestError::InvalidGrant {
            hook: hook.to_string(),
            message,
            location: self.file.location(span),
        };
        let mut adds_dirs = false;
        let fs = raw
            .fs
            .into_iter()
            .map(|grant| {
                let span = grant.span();
                let grant = grant.into_inner();
                let mode = match grant.mode.as_deref() {
                    None | Some("ro") => FsMode::ReadOnly,
                    Some("rw") => FsMode::ReadWrite,
                    Some(other) => {
                        return Err(invalid(format!("fs mode `{other}` must be `ro` or `rw`"), span));
                    }
                };
                if let Some(guest) = grant.guest.as_deref().filter(|guest| !guest.starts_with('/')) {
                    return Err(invalid(
                        format!("fs guest path `{guest}` must be absolute, as in `/work`, or left out"),
                        span,
                    ));
                }
                if grant.host.is_empty() {
                    return Err(invalid("fs host path is empty".to_string(), span));
                }
                for path in [Some(grant.host.as_str()), grant.guest.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    if crate::text::has_hidden(path) {
                        return Err(invalid(
                            format!(
                                "fs path `{}` holds a control or invisible character, which a path here may not",
                                crate::text::visible(path)
                            ),
                            span,
                        ));
                    }
                }
                if let Some(placeholder) = unknown_placeholder(&grant.host) {
                    return Err(ManifestError::UnknownPlaceholder {
                        hook: hook.to_string(),
                        placeholder,
                        location: self.file.location(span),
                    });
                }
                if grant.host.contains(ADD_DIR) {
                    // It can stand for several directories, or none, so
                    // nothing may be made of its path.
                    if grant.host != ADD_DIR {
                        return Err(invalid(
                            format!(
                                "`{ADD_DIR}` must be the whole `host` of an fs grant, not a part of `{}`",
                                grant.host
                            ),
                            span,
                        ));
                    }
                    if grant.guest.is_some() {
                        return Err(invalid(
                            format!(
                                "the fs grant of `{ADD_DIR}` takes no `guest`: it can stand for several directories, each seen at its own path"
                            ),
                            span,
                        ));
                    }
                    if std::mem::replace(&mut adds_dirs, true) {
                        return Err(invalid(
                            format!("fs grants `{ADD_DIR}` twice: keep the one with the mode the hook should have"),
                            span,
                        ));
                    }
                }
                Ok(FsGrant {
                    host: grant.host,
                    guest: grant.guest,
                    mode,
                    location: self.file.location(span),
                })
            })
            .collect::<Result<_, _>>()?;
        let http = raw
            .http
            .into_iter()
            .map(|grant| {
                grant.get_ref().parse().map_err(|message: String| {
                    if grant.get_ref().contains('*') {
                        ManifestError::InvalidHttpPattern {
                            hook: hook.into(),
                            grant: grant.get_ref().as_str().into(),
                            reason: message.into(),
                            location: self.file.location(grant.span()),
                        }
                    } else {
                        invalid(message, grant.span())
                    }
                })
            })
            .collect::<Result<_, _>>()?;
        let mut schemes: Vec<String> = Vec::new();
        for scheme in raw.schemes {
            if validate_scheme(scheme.get_ref()).is_err() {
                return Err(ManifestError::InvalidScheme {
                    hook: hook.to_string(),
                    scheme: scheme.get_ref().clone(),
                    location: self.file.location(scheme.span()),
                });
            }
            if !schemes.contains(scheme.get_ref()) {
                schemes.push(scheme.into_inner());
            }
        }
        let env = raw
            .env
            .into_iter()
            .map(|var| {
                let name = var.get_ref();
                validate_env_name(name)
                    .map(|()| name.clone())
                    .map_err(|message| invalid(message, var.span()))
            })
            .collect::<Result<_, _>>()?;
        let process = raw
            .process
            .into_iter()
            .map(|program| {
                validate_program(program.get_ref())
                    .map(|()| program.get_ref().clone())
                    .map_err(|message| invalid(message, program.span()))
            })
            .collect::<Result<_, _>>()?;
        let conversation = match raw.conversation {
            None => ConversationAccess::Read,
            Some(access) => match access.get_ref().as_str() {
                "read" => ConversationAccess::Read,
                "write" => ConversationAccess::Write,
                other => {
                    return Err(invalid(
                        format!("conversation `{other}` must be `read` or `write`"),
                        access.span(),
                    ));
                }
            },
        };
        let status = match raw.status {
            None => 0,
            Some(lines) => match u8::try_from(*lines.get_ref()) {
                Ok(count @ 1..=MAX_STATUS_LINES) => count,
                _ => {
                    return Err(invalid(
                        format!(
                            "status `{}` must be the most status lines the hook may show, 1 to {MAX_STATUS_LINES}",
                            lines.get_ref()
                        ),
                        lines.span(),
                    ));
                }
            },
        };
        Ok(Permissions {
            fs,
            http,
            schemes,
            env,
            process,
            conversation,
            status,
            terminal: raw.terminal,
            manifest: raw.manifest,
            suggest: raw.suggest,
            stdio: raw.stdio,
        })
    }

    fn limits(&self, hook: &str, raw: RawLimits) -> Result<LimitOverrides, ManifestError> {
        let check = |value: Spanned<i64>, max: i64, unit: &str| {
            let number = *value.get_ref();
            if (1..=max).contains(&number) {
                Ok(number)
            } else {
                Err(ManifestError::InvalidLimit {
                    hook: hook.to_string(),
                    message: format!("{number} is out of range; use 1 to {max} {unit}"),
                    location: self.file.location(value.span()),
                })
            }
        };
        Ok(LimitOverrides {
            memory_mb: raw
                .memory_mb
                .map(|value| check(value, MAX_MEMORY_MB, "MiB"))
                .transpose()?
                .and_then(|mb| u32::try_from(mb).ok()),
            call_timeout_ms: raw
                .call_timeout_ms
                .map(|value| check(value, MAX_CALL_TIMEOUT_MS, "ms"))
                .transpose()?
                .and_then(|ms| u64::try_from(ms).ok()),
        })
    }
}

/// The first `{…}` in an fs grant's host path that is not a placeholder aw
/// knows (`{cwd}`, `{home}`, `{add-dir}`), with its braces.
fn unknown_placeholder(host: &str) -> Option<String> {
    let mut rest = host;
    while let Some(start) = rest.find('{') {
        let after = &rest[start..];
        let end = after.find('}').map_or(after.len(), |end| end + 1);
        let placeholder = &after[..end];
        if !crate::manifest::PLACEHOLDERS.contains(&placeholder) {
            return Some(placeholder.to_string());
        }
        rest = &after[end..];
    }
    None
}

#[cfg(test)]
mod tests {

    #[test]
    fn grants_name_only_known_placeholders() {
        assert_eq!(unknown_placeholder("{cwd}/docs"), None);
        assert_eq!(unknown_placeholder("{home}/.agents/skills"), None);
        assert_eq!(unknown_placeholder("plain/{cwd}"), None);
        assert_eq!(unknown_placeholder("{add-dir}"), None);
        assert_eq!(unknown_placeholder("{add_dir}").as_deref(), Some("{add_dir}"));
        assert_eq!(unknown_placeholder("{config}/skills").as_deref(), Some("{config}"));
        assert_eq!(unknown_placeholder("{cwd}/{nope").as_deref(), Some("{nope"));
    }
    use std::path::PathBuf;

    use super::*;
    use crate::manifest::HttpGrant;

    fn parse_text(text: &str) -> Result<Manifest, ManifestError> {
        Manifest::parse(SourceFile::new("/project/aw.toml", text))
    }

    const FULL: &str = r#"
[aw]
manifest = 1
defaults = false
log = { level = "debug", stderr = "error", file = "logs/aw.jsonl" }

[aw.paths]
state = "./.aw/state"

[[hook]]
name = "local"
kind = "model"
path = "hooks/model.wasm"
sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
stack = "cheap"
config = { reply = "hi", api_key = { env = "KEY" } }
permissions = { http = ["LocalHost:11434"], env = ["LANG"], process = ["git", "/usr/bin/env"] }
limits = { memory_mb = 64, call_timeout_ms = 500 }

[[hook]]
name = "compact"
kind = "context"
path = "/abs/compact.wasm"
uses = { model = "cheap" }
permissions.fs = [{ host = "{cwd}", mode = "rw" }, { host = "docs", guest = "/docs" }]
permissions.conversation = "write"
permissions.status = 2
permissions.terminal = true
"#;

    #[test]
    fn parses_every_field() {
        let manifest = parse_text(FULL).unwrap();
        assert!(!manifest.defaults);
        assert_eq!(manifest.log.level, crate::LogLevel::Debug);
        assert_eq!(manifest.log.stderr, crate::LogLevel::Error);
        assert_eq!(manifest.log.file, Some(PathBuf::from("/project/logs/aw.jsonl")));
        assert_eq!(manifest.paths.state, Some(PathBuf::from("/project/./.aw/state")));

        let local = &manifest.hooks[0];
        assert_eq!(local.name, "local");
        assert_eq!(local.kinds, [HookKind::Model]);
        assert_eq!(local.source, SourceRef::path("hooks/model.wasm", Path::new("/project")));
        assert!(local.sha256.is_some());
        assert_eq!(local.stack.as_str(), "cheap");
        assert_eq!(local.config.table["reply"].as_str(), Some("hi"));
        assert_eq!(local.permissions.http, vec![HttpGrant::exact("localhost", 11434)]);
        assert_eq!(local.permissions.env, vec!["LANG".to_string()]);
        assert_eq!(local.permissions.process, ["git", "/usr/bin/env"]);
        assert_eq!(local.permissions.conversation, ConversationAccess::Read);
        assert_eq!(local.limits.memory_mb, Some(64));
        assert_eq!(local.limits.call_timeout_ms, Some(500));
        assert_eq!(local.location.line, 10);
        assert_eq!(local.location.excerpt[1].1, "name = \"local\"");

        let compact = &manifest.hooks[1];
        assert_eq!(compact.stack, StackName::main());
        assert_eq!(compact.uses[&HookKind::Model].as_str(), "cheap");
        assert_eq!(compact.permissions.fs[0].host, "{cwd}");
        assert_eq!(compact.permissions.fs[0].guest, None, "the guest path is optional");
        assert_eq!(compact.permissions.fs[0].mode, FsMode::ReadWrite);
        assert_eq!(compact.permissions.fs[1].guest.as_deref(), Some("/docs"));
        assert_eq!(compact.permissions.fs[1].mode, FsMode::ReadOnly);
        assert_eq!(compact.permissions.conversation, ConversationAccess::Write);
        assert_eq!(compact.permissions.status, 2);
        assert_eq!(local.permissions.status, 0);
        assert!(compact.permissions.terminal);
        assert!(!local.permissions.terminal);
        assert!(!local.replace);
    }

    #[test]
    fn minimal_manifest_uses_defaults() {
        let manifest = parse_text("[aw]\nmanifest = 1\n").unwrap();
        assert!(manifest.defaults);
        assert!(manifest.hooks.is_empty());
        assert_eq!(manifest.log, LogSettings::default());
    }

    fn error_line(text: &str) -> (ManifestError, usize) {
        let error = parse_text(text).unwrap_err();
        let line = error.location().map_or(0, |location| location.line);
        (error, line)
    }

    #[test]
    fn syntax_errors_point_at_the_line() {
        let (error, line) = error_line("[aw]\nmanifest = 1\n[[hook]\n");
        assert!(matches!(error, ManifestError::Syntax { .. }), "{error:?}");
        assert_eq!(line, 3);
    }

    #[test]
    fn unknown_fields_are_rejected_with_their_line() {
        let (error, line) =
            error_line("[aw]\nmanifest = 1\n[[hook]]\nname = \"a\"\nkind = \"model\"\npath = \"a.wasm\"\nbogus = 1\n");
        assert!(matches!(error, ManifestError::Invalid { .. }), "{error:?}");
        assert!(error.to_string().contains("unknown field `bogus`"));
        assert_eq!(line, 7);
    }

    #[test]
    fn missing_aw_table_is_invalid() {
        let (error, _) = error_line("[[hook]]\nname = \"a\"\n");
        assert!(matches!(error, ManifestError::Invalid { .. }), "{error:?}");
    }

    #[test]
    fn unsupported_version() {
        let (error, line) = error_line("[aw]\nmanifest = 2\n");
        assert!(matches!(error, ManifestError::UnsupportedVersion { found: 2, .. }));
        assert_eq!(line, 2);
    }

    fn hook(fields: &str) -> ManifestError {
        parse_text(&format!("[aw]\nmanifest = 1\n[[hook]]\nname = \"h\"\n{fields}\n")).unwrap_err()
    }

    fn hook_ok(fields: &str) -> HookEntry {
        let mut manifest = parse_text(&format!("[aw]\nmanifest = 1\n[[hook]]\nname = \"h\"\n{fields}\n")).unwrap();
        manifest.hooks.remove(0)
    }

    #[test]
    fn kind_is_optional_and_may_list_several() {
        let entry = |kind: &str| {
            parse_text(&format!(
                "[aw]\nmanifest = 1\n[[hook]]\nname = \"ui\"\n{kind}path = \"ui.wasm\"\n"
            ))
            .map(|manifest| manifest.hooks[0].kinds.clone())
        };
        assert_eq!(entry("").unwrap(), []);
        assert_eq!(entry("kind = \"output\"\n").unwrap(), [HookKind::Output]);
        assert_eq!(
            entry("kind = [\"prompt\", \"output\", \"prompt\"]\n").unwrap(),
            [HookKind::Prompt, HookKind::Output]
        );
        assert!(matches!(
            entry("kind = [\"output\", \"lifecycle\"]\n"),
            Err(ManifestError::UnknownKind { kind, .. }) if kind == "lifecycle"
        ));
        assert!(matches!(
            entry("kind = []\n"),
            Err(ManifestError::Invalid { message, .. }) if message.starts_with("`kind` is empty")
        ));
    }

    #[test]
    fn registry_sources_parse() {
        let manifest =
            parse_text("[aw]\nmanifest = 1\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\nsource = \"aw:tools-fs@0.2\"\n")
                .unwrap();
        let SourceRef::Oci { written, reference } = &manifest.hooks[0].source else {
            panic!("{:?}", manifest.hooks[0].source);
        };
        assert_eq!(written, "aw:tools-fs@0.2");
        assert_eq!(reference.to_string(), "ghcr.io/prettysmartdev/aw-tools-fs:0.2");
    }

    #[test]
    fn hook_field_errors() {
        assert!(matches!(
            hook("kind = \"modle\"\npath = \"a.wasm\""),
            ManifestError::UnknownKind { .. }
        ));
        assert!(matches!(hook("kind = \"model\""), ManifestError::MissingSource { .. }));
        assert!(matches!(
            hook("kind = \"model\"\nsource = \"aw:model-anthropic\""),
            ManifestError::InvalidSource { .. }
        ));
        assert!(matches!(
            hook("kind = \"model\"\npath = \"a\"\nsource = \"oci://x\""),
            ManifestError::Invalid { .. }
        ));
        assert!(matches!(
            hook("kind = \"model\"\npath = \"a\"\nsha256 = \"abc\""),
            ManifestError::InvalidDigest { .. }
        ));
        assert!(matches!(
            hook("kind = \"model\"\npath = \"a\"\nstack = \"Bad Name\""),
            ManifestError::InvalidName { .. }
        ));
        assert!(matches!(
            hook("kind = \"driver\"\npath = \"a\"\nstack = \"x\""),
            ManifestError::DriverStack { .. }
        ));
        assert!(matches!(
            hook("kind = \"context\"\npath = \"a\"\nuses = { driver = \"x\" }"),
            ManifestError::DriverStack { .. }
        ));
        assert!(matches!(
            hook("kind = \"context\"\npath = \"a\"\nuses = { modle = \"x\" }"),
            ManifestError::UnknownKind { .. }
        ));
    }

    #[test]
    fn grant_errors() {
        for grant in [
            "permissions = { http = [\"example.com\"] }",
            "permissions = { http = [\"example.com:https\"] }",
            "permissions = { http = [\"exa mple.com:443\"] }",
            "permissions = { env = [\"1BAD\"] }",
            "permissions.fs = [{ host = \".\", guest = \"work\" }]",
            "permissions.fs = [{ host = \".\", guest = \"/work\", mode = \"rwx\" }]",
            "permissions.fs = [{ host = \"\", guest = \"/work\" }]",
            "permissions.fs = [{ host = \"\" }]",
            "permissions.fs = [{ host = \"{add-dir}/src\", mode = \"rw\" }]",
            "permissions.fs = [{ host = \"/srv/{add-dir}\" }]",
            "permissions.fs = [{ host = \"./{add-dir}\" }]",
            "permissions.fs = [{ host = \"{add-dir}{add-dir}\" }]",
            "permissions.fs = [{ host = \"{add-dir}\", guest = \"/more\" }]",
            "permissions.fs = [{ host = \"{add-dir}\" }, { host = \"{add-dir}\", mode = \"rw\" }]",
            "permissions = { process = [\"\"] }",
            "permissions = { process = [\"./bin/server\"] }",
            "permissions = { process = [\"/usr/../bin/sh\"] }",
            "permissions = { process = [\"sh -c\"] }",
            "permissions = { conversation = \"all\" }",
            "permissions = { status = 0 }",
            "permissions = { status = 9 }",
            "permissions = { status = -1 }",
        ] {
            let error = hook(&format!("kind = \"tools\"\npath = \"a\"\n{grant}"));
            assert!(
                matches!(error, ManifestError::InvalidGrant { .. }),
                "{grant}: {error:?}"
            );
        }
    }

    #[test]
    fn http_patterns_and_schemes() {
        let manifest = hook_ok(
            "kind = \"tools\"\npath = \"a\"\npermissions = { http = [\"*.github.com:443\", \"*:443\"], schemes = [\"http\", \"http\"] }",
        );
        assert_eq!(
            manifest
                .permissions
                .http
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["*.github.com:443", "*:443"]
        );
        assert_eq!(manifest.permissions.schemes, ["http"]);
        for pattern in ["*:*", "ex*.com:443", "*.*.com:443"] {
            let error = hook(&format!(
                "kind = \"tools\"\npath = \"a\"\npermissions = {{ http = [\"{pattern}\"] }}"
            ));
            assert!(
                matches!(&error, ManifestError::InvalidHttpPattern { grant, .. } if &**grant == pattern),
                "{pattern}: {error:?}"
            );
        }
    }

    #[test]
    fn http_is_the_only_scheme_a_hook_is_granted() {
        for scheme in ["file", "data", "ftp", "https", "HTTP", "http:"] {
            let (error, line) = error_line(&format!(
                "[aw]\nmanifest = 1\n[[hook]]\nname = \"h\"\nkind = \"tools\"\npath = \"a\"\npermissions = {{ schemes = [\"http\", \"{scheme}\"] }}\n"
            ));
            assert!(
                matches!(&error, ManifestError::InvalidScheme { hook, scheme: found, .. } if hook == "h" && found == scheme),
                "{scheme}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "`h` is granted the scheme `{scheme}`: the only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant"
                )
            );
            assert_eq!(line, 7, "{scheme}");
        }
    }

    #[test]
    fn http_is_the_only_scheme_a_plugin_is_granted() {
        for (permissions, plugin) in [
            (
                "[[plugin]]\npath = \"plugins/p\"\npermissions = { schemes = [\"file\"] }",
                "plugins/p",
            ),
            (
                "[[plugin]]\nname = \"devtools\"\npermissions = { schemes = [\"file\"] }",
                "name:devtools",
            ),
            (
                "[[plugin]]\nname = \"devtools\"\nhooks.lint.permissions = { schemes = [\"file\"] }",
                "lint",
            ),
        ] {
            let error = parse_text(&format!("[aw]\nmanifest = 1\n{permissions}\n")).unwrap_err();
            assert!(
                matches!(&error, ManifestError::InvalidScheme { scheme, .. } if scheme == "file"),
                "{permissions}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "`{plugin}` is granted the scheme `file`: the only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant"
                )
            );
        }
        let allowed = parse_text(
            "[aw]\nmanifest = 1\n[[plugin]]\npath = \"plugins/p\"\npermissions = { http = [\"localhost:8080\"], schemes = [\"http\"] }\n",
        );
        assert!(allowed.is_ok(), "{allowed:?}");
    }

    #[test]
    fn limit_errors() {
        for limit in ["memory_mb = 0", "memory_mb = 5000", "call_timeout_ms = -1"] {
            let error = hook(&format!("kind = \"tools\"\npath = \"a\"\nlimits = {{ {limit} }}"));
            assert!(
                matches!(error, ManifestError::InvalidLimit { .. }),
                "{limit}: {error:?}"
            );
        }
    }

    #[test]
    fn log_level_errors() {
        let (error, line) = error_line("[aw]\nmanifest = 1\nlog = { level = \"loud\" }\n");
        assert!(matches!(error, ManifestError::Invalid { .. }));
        assert_eq!(line, 3);
    }

    #[test]
    fn terminal_settings() {
        let manifest = parse_text("[aw]\nmanifest = 1\n").unwrap();
        assert_eq!(manifest.terminal, TerminalSettings::default());
        let manifest =
            parse_text("[aw]\nmanifest = 1\n[aw.terminal]\nosc = \"off\"\ntitle = \"{manifest} · {state}\"\n").unwrap();
        assert_eq!(manifest.terminal.osc, crate::manifest::OscMode::Off);
        assert_eq!(manifest.terminal.title.render("working", "p"), "p · working");

        let (error, line) = error_line("[aw]\nmanifest = 1\n[aw.terminal]\nosc = \"always\"\n");
        assert!(matches!(error, ManifestError::InvalidTerminal { .. }), "{error:?}");
        assert_eq!(line, 4);
        let (error, line) = error_line("[aw]\nmanifest = 1\n[aw.terminal]\nosc = \"on\"\ntitle = \"{cwd}\"\n");
        assert!(error.to_string().contains("`{cwd}`"), "{error}");
        assert_eq!(line, 5);
        let manifest = parse_text("[aw]\nmanifest = 1\n[aw.terminal]\nprogram_status = \"off\"\n").unwrap();
        assert_eq!(
            manifest.terminal.program_status,
            crate::manifest::ProgramStatusMode::Off
        );
        let (error, line) = error_line("[aw]\nmanifest = 1\n[aw.terminal]\nprogram_status = \"auto\"\n");
        assert!(matches!(error, ManifestError::InvalidTerminal { .. }), "{error:?}");
        assert!(error.to_string().contains("`program_status`"), "{error}");
        assert_eq!(line, 4);
        let (error, _) = error_line("[aw]\nmanifest = 1\n[aw.terminal]\nbell = true\n");
        assert!(matches!(error, ManifestError::Invalid { .. }), "{error:?}");
    }

    #[test]
    fn duplicate_names_are_rejected() {
        let error = parse_text(
            "[aw]\nmanifest = 1\n[[hook]]\nname = \"a\"\nkind = \"model\"\npath = \"a\"\n[[hook]]\nname = \"a\"\nkind = \"tools\"\npath = \"b\"\n",
        )
        .unwrap_err();
        assert!(matches!(error, ManifestError::DuplicateName { .. }));
        assert_eq!(error.location().unwrap().line, 7);
    }

    #[test]
    fn requires_is_checked_before_the_rest() {
        let manifest = parse_text("[aw]\nmanifest = 1\nrequires = \">=0.1\"\n").unwrap();
        assert_eq!(manifest.requires.as_deref(), Some(">=0.1"));

        let (error, line) = error_line("[aw]\nmanifest = 1\nrequires = \">=99\"\nfuture = true\n[[hook]]\nshiny = 1\n");
        assert!(
            matches!(&error, ManifestError::NeedsNewerAw { requires, .. } if requires == ">=99"),
            "{error:?}"
        );
        assert!(
            error
                .to_string()
                .starts_with("the manifest needs aw >=99, and this is aw ")
        );
        assert_eq!(line, 3);

        let (error, line) = error_line("[aw]\nmanifest = 1\nrequires = \"soon\"\n");
        assert!(matches!(error, ManifestError::Invalid { .. }), "{error:?}");
        assert!(error.to_string().contains("is not a version requirement"));
        assert_eq!(line, 3);
        let (error, _) = error_line("[aw]\nmanifest = 1\nrequires = 2\n");
        assert!(matches!(error, ManifestError::Invalid { .. }), "{error:?}");
    }

    #[test]
    fn the_format_version_is_checked_before_unknown_fields() {
        let (error, line) = error_line("[aw]\nmanifest = 2\nfuture = true\n");
        assert!(
            matches!(error, ManifestError::UnsupportedVersion { found: 2, .. }),
            "{error:?}"
        );
        assert_eq!(line, 2);
    }

    #[test]
    fn plugin_permissions_grant_only_what_mcp_servers_use() {
        for grant in [
            "fs = [{ host = \"docs\", mode = \"ro\" }]",
            "status = 1",
            "terminal = true",
            "manifest = true",
            "suggest = true",
            "stdio = true",
        ] {
            let field = grant.split(' ').next().unwrap_or_default();
            let parsed = parse_text(&format!(
                "[aw]\nmanifest = 1\n[[plugin]]\npath = \"plugins/p\"\npermissions = {{ {grant} }}\n"
            ));
            assert!(
                matches!(&parsed, Err(ManifestError::InvalidGrant { message, .. }) if message.contains(&format!("`{field}` is for a hook"))),
                "{grant}: {parsed:?}"
            );
        }
        let allowed = parse_text(
            "[aw]\nmanifest = 1\n[[plugin]]\npath = \"plugins/p\"\npermissions = { http = [\"api.example.com:443\"], env = [\"LANG\"] }\n",
        );
        assert!(allowed.is_ok(), "{allowed:?}");
    }

    #[test]
    fn colons_are_reserved_for_plugin_hooks() {
        let entry = |fields: &str| parse_text(&format!("[aw]\nmanifest = 1\n[[hook]]\n{fields}path = \"a.wasm\"\n"));
        assert!(matches!(
            entry("name = \"devtools:lint\"\n"),
            Err(ManifestError::ReservedName { name, .. }) if name == "devtools:lint"
        ));
        let replacing = entry("name = \"devtools:lint\"\nreplace = true\n").unwrap();
        assert_eq!(replacing.hooks[0].name, "devtools:lint");
        assert!(replacing.hooks[0].replace);
        for name in ["devtools:", ":lint", "a:b:c", "Dev:lint"] {
            assert!(
                matches!(
                    entry(&format!("name = \"{name}\"\nreplace = true\n")),
                    Err(ManifestError::InvalidName { .. })
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn remove_names_hooks() {
        let manifest = parse_text("[aw]\nmanifest = 1\nremove = [\"gate\", \"devtools:lint\"]\n").unwrap();
        let names: Vec<_> = manifest.remove.iter().map(|removal| removal.name.as_str()).collect();
        assert_eq!(names, ["gate", "devtools:lint"]);
        assert_eq!(manifest.remove[0].location.line, 3);
        let (error, _) = error_line("[aw]\nmanifest = 1\nremove = [\"Bad Name\"]\n");
        assert!(matches!(error, ManifestError::InvalidName { .. }), "{error:?}");
    }

    #[test]
    fn a_manifest_cannot_move_the_cache() {
        let error = parse_text("[aw]\nmanifest = 1\n[aw.paths]\ncache = \".aw/cache\"\n").unwrap_err();
        let ManifestError::Invalid { message, .. } = error else {
            panic!("{error:?}");
        };
        assert!(message.contains("--cache-dir"), "{message}");
        assert!(message.contains("AW_CACHE_DIR"), "{message}");
    }

    #[test]
    fn paths_with_control_or_invisible_characters_are_rejected() {
        let hook = |field: &str| format!("[aw]\nmanifest = 1\n[[hook]]\nname = \"x\"\nkind = \"tools\"\n{field}\n");
        let cases = [
            hook("path = \"a\\u001b[2J.wasm\""),
            hook("path = \"a\\u202e.wasm\""),
            hook("path = \"a.wasm\"\npermissions = { fs = [{ host = \"d\\u001b[1A\" }] }"),
            hook("path = \"a.wasm\"\npermissions = { fs = [{ host = \"d\", guest = \"/w\\rk\" }] }"),
            "[aw]\nmanifest = 1\n[aw.paths]\nstate = \"s\\u0007\"\n".to_string(),
            "[aw]\nmanifest = 1\nlog = { file = \"l\\u001b]0;t\\u0007\" }\n".to_string(),
            "[aw]\nmanifest = 1\n[[plugin]]\npath = \"p\\u001b[2K\"\n".to_string(),
        ];
        for text in cases {
            let error = parse_text(&text).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("control or invisible character"), "{text}: {message}");
            assert!(!crate::text::has_hidden(&message), "{text}: the message echoes it raw");
        }
    }

    #[test]
    fn invalid_hook_names_are_rejected() {
        let error = parse_text("[aw]\nmanifest = 1\n[[hook]]\nname = \"My Hook\"\nkind = \"model\"\npath = \"a\"\n")
            .unwrap_err();
        assert!(matches!(error, ManifestError::InvalidName { .. }));
    }

    /// The fields serde reads for `T`, as its derive names them.
    fn fields<'de, T: Deserialize<'de>>() -> Vec<&'static str> {
        use serde::de::{self, Visitor};

        #[derive(Debug)]
        struct Fields(Vec<&'static str>);
        impl std::fmt::Display for Fields {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{:?}", self.0)
            }
        }
        impl std::error::Error for Fields {}
        impl de::Error for Fields {
            fn custom<M: std::fmt::Display>(_: M) -> Self {
                Fields(Vec::new())
            }
        }
        struct Capture;
        impl<'de> de::Deserializer<'de> for Capture {
            type Error = Fields;
            fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Fields> {
                Err(Fields(Vec::new()))
            }
            fn deserialize_struct<V: Visitor<'de>>(
                self,
                _: &'static str,
                fields: &'static [&'static str],
                _: V,
            ) -> Result<V::Value, Fields> {
                Err(Fields(fields.to_vec()))
            }
            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
                unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
            }
        }
        match T::deserialize(Capture) {
            Err(Fields(fields)) => fields,
            Ok(_) => Vec::new(),
        }
    }

    fn keys(keys: &[crate::manifest::ManifestKey]) -> Vec<&'static str> {
        keys.iter().map(|key| key.key).collect()
    }

    #[test]
    fn forked_from_is_an_absolute_path_in_plain_text() {
        let parse = |line: &str| parse_text(&format!("[aw]\nmanifest = 1\n{line}\n"));
        assert_eq!(parse("").unwrap().forked_from, None);
        assert_eq!(
            parse("forked_from = '/src/proj/aw.toml'").unwrap().forked_from,
            Some(PathBuf::from("/src/proj/aw.toml"))
        );
        let relative = parse("forked_from = 'aw.toml'").unwrap_err();
        assert!(relative.to_string().contains("absolute path"), "{relative}");
        let hidden = parse(r#"forked_from = "/src/\u001b[2Jaw.toml""#).unwrap_err();
        assert!(
            hidden.to_string().contains("control or invisible character"),
            "{hidden}"
        );
    }

    #[test]
    fn the_reference_names_every_field_the_parser_reads() {
        let reference = crate::manifest::reference();
        let sorted = |mut names: Vec<&'static str>| {
            names.sort_unstable();
            names
        };
        assert_eq!(sorted(keys(&reference.hook)), sorted(fields::<RawHook>()));
        assert_eq!(sorted(keys(&reference.permissions)), sorted(fields::<RawPermissions>()));
        for key in keys(&reference.aw) {
            assert!(fields::<RawAw>().contains(&key), "{key}");
        }
        assert_eq!(sorted(keys(&reference.limits)), sorted(fields::<RawLimits>()));
        assert!(
            fields::<RawLimits>().contains(&"call_timeout_ms"),
            "the fields are read"
        );
    }

    #[test]
    fn every_example_in_the_reference_parses() {
        let reference = crate::manifest::reference();
        let parses = |table: &str| {
            let text = format!("[aw]\nmanifest = 1\n[[hook]]\nname = \"x\"\n{table}\n");
            parse_text(&text)
                .map(drop)
                .map_err(|error| format!("{table}: {error:?}"))
        };
        for key in &reference.aw {
            parse_text(&format!("[aw]\nmanifest = 1\n{}\n", key.example)).unwrap();
        }
        for key in &reference.hook {
            let example = match key.key {
                "name" => continue,
                "path" | "source" => key.example.to_string(),
                _ => format!("path = \"x.wasm\"\n{}", key.example),
            };
            parses(&example).unwrap();
        }
        for key in &reference.permissions {
            parses(&format!("path = \"x.wasm\"\n[hook.permissions]\n{}", key.example)).unwrap();
        }
        for key in &reference.limits {
            parses(&format!("path = \"x.wasm\"\n[hook.limits]\n{}", key.example)).unwrap();
        }
        let name = reference.hook.iter().find(|key| key.key == "name").unwrap();
        parse_text(&format!(
            "[aw]\nmanifest = 1\n[[hook]]\n{}\npath = \"x.wasm\"\n",
            name.example
        ))
        .unwrap();
    }
    /// Every raw manifest struct is closed (`deny_unknown_fields`), and every
    /// free-form map in one is on this list, with who validates its keys
    /// and values. A new struct or map fails here until it is closed or
    /// listed. `security.md` rule 5: free-form only on purpose.
    #[test]
    fn raw_manifest_structs_are_closed_by_default() {
        // Read before the shape, so a newer manifest gets a clear message
        // rather than an unknown-field error; `RawAw` reads the same table
        // closed.
        const OPEN_STRUCTS: &[&str] = &["RawVersions", "RawAwVersions"];
        const FREE_FORM: &[(&str, &str)] = &[
            // Keys are the hooks the plugin ships (AW0172), values closed.
            ("RawPlugin", "hooks: BTreeMap<String, Spanned<RawPluginHook>>"),
            // Checked against the component's declared config schema
            // (`check_config`), references ban included (AW0322).
            ("RawPluginHook", "config: Option<Spanned<toml::Table>>"),
            ("RawHook", "config: Option<Spanned<toml::Table>>"),
            // Validated as a version requirement and a format version.
            ("RawAwVersions", "requires: Option<Spanned<toml::Value>>"),
            ("RawAwVersions", "manifest: Option<Spanned<toml::Value>>"),
            // Free-form alias names; each value is validated (AW0135).
            ("RawAw", "aliases: BTreeMap<String, Spanned<String>>"),
            // Keys must be hook kinds, values stack names (`Parser::uses`).
            ("RawHook", "uses: Option<Spanned<BTreeMap<String, String>>>"),
            // Keys must be settings the component declares (AW0133).
            ("RawHook", "settings: BTreeMap<String, Spanned<RawSettingOverride>>"),
        ];
        let source = include_str!("parse.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or_default();
        let lines: Vec<&str> = code.lines().collect();
        let mut structs = 0;
        let mut listed = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let Some(name) = line
                .strip_prefix("struct ")
                .and_then(|rest| rest.split([' ', '{']).next())
            else {
                continue;
            };
            let attributes: Vec<&str> = lines[..index]
                .iter()
                .rev()
                .take_while(|line| line.starts_with("#[") || line.starts_with("///"))
                .copied()
                .collect();
            if !attributes.iter().any(|line| line.contains("Deserialize")) {
                continue;
            }
            structs += 1;
            let closed = attributes.iter().any(|line| line.contains("deny_unknown_fields"));
            assert!(
                closed || OPEN_STRUCTS.contains(&name),
                "`{name}` is not `#[serde(deny_unknown_fields)]`"
            );
            for field in lines[index + 1..].iter().take_while(|line| !line.starts_with('}')) {
                let field = field.trim().trim_end_matches(',');
                let free_form = ["BTreeMap<", "HashMap<", "toml::Table", "toml::Value"]
                    .iter()
                    .any(|map| field.contains(map));
                if free_form {
                    assert!(
                        FREE_FORM.contains(&(name, field)),
                        "`{name}.{field}` is a free-form map that is not on the allowlist"
                    );
                    listed.push((name, field));
                }
            }
        }
        assert!(structs >= 14, "found only {structs} raw structs: the scan is broken");
        for entry in FREE_FORM {
            assert!(
                listed.contains(entry),
                "{entry:?} is listed but no longer in the raw structs"
            );
        }
    }
}
