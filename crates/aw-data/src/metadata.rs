//! `ComponentMetadata`: what a component says about itself in its
//! `aw:metadata` custom sections.

use std::fmt;

use serde::Deserialize;

use crate::config_keys::{ConfigKeyDecl, parse_config};
use crate::manifest::{ConversationAccess, FsMode, HookKind, HttpGrant, MAX_STATUS_LINES};
use crate::resolve::Grants;
use crate::settings::{SettingDecl, parse_settings};
use crate::setup::{CommandDecl, ModelSetup, RawCommand, RawSetup};
use crate::version::{RequiresError, check_requires};

/// The custom section components carry their metadata in.
pub const METADATA_SECTION: &str = "aw:metadata";

/// The newest format version of `aw:metadata` this aw reads: the `"aw"`
/// key. A section without the key is version 1. Version 2 adds nested config
/// types (`list`, `map`, `table`, `any`, `secret`); this aw reads the whole
/// grammar in versions 1 and 2, and an older aw refuses version 2.
pub const METADATA_VERSION: u64 = 2;

/// A component's metadata, merged from all of its `aw:metadata` sections.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComponentMetadata {
    /// The aw versions the component needs (`"requires"`), every one
    /// already checked against this aw.
    pub requires: Vec<String>,
    /// The permissions the component asks for, without duplicates. A request
    /// grants nothing; only the manifest does.
    pub permissions: Vec<PermissionRequest>,
    /// How `aw init` and `aw add` set up a model hook of this component, one
    /// preset per provider, each id once.
    pub setup: Vec<ModelSetup>,
    /// The slash commands an input hook of this component dispatches, each
    /// name once.
    pub commands: Vec<CommandDecl>,
    /// The settings the component declares: config keys that flags and
    /// run-time commands may change, each key once.
    pub settings: Vec<SettingDecl>,
    /// The config keys the component reads, each once; none when it does
    /// not declare them, and then its config is not checked.
    pub config: Option<Vec<ConfigKeyDecl>>,
    /// The kinds in whose stacks the component asks to stand above every
    /// other hook, in kind order, each once. A hint `aw check` warns about
    /// when a manifest does not follow it: it grants, moves and refuses
    /// nothing.
    pub outermost: Vec<HookKind>,
}

/// One capability a component asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionRequest {
    /// HTTP requests to a `host:port`, or a pattern of them.
    Http(HttpGrant),
    /// A URL scheme besides `https`: only `http`.
    Scheme(String),
    /// An environment variable.
    Env(String),
    /// A directory; the user picks the host directory.
    Fs {
        /// The absolute path the component expects to see it at; none when
        /// it uses whatever directory it is granted, at its host path.
        guest: Option<String>,
        /// The access it needs.
        mode: FsMode,
    },
    /// A program it starts through `aw:host/process`.
    Process(String),
    /// Writing the conversation through `aw:host/conversation`.
    ConversationWrite,
    /// Up to this many status lines through `aw:host/status`.
    Status(u8),
    /// Reading from and writing to the user's terminal through
    /// `aw:host/terminal`.
    Terminal,
    /// Reading and editing the running agent's manifest through
    /// `aw:host/manifest`.
    Manifest,
    /// `aw:host/terminal.suggest`: suggesting the user's next message.
    Suggest,
    /// `aw:host/stdio`: stdin and stdout as lines in stdio mode.
    Stdio,
}

/// An `aw:metadata` section is not one this aw can use.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MetadataError {
    /// The section is not the JSON aw expects.
    #[error("its `aw:metadata` section is invalid: {0}")]
    Invalid(String),
    /// The section is in a format version this aw does not know.
    #[error("its `aw:metadata` section is format version {found}, and this aw reads versions 1 and 2")]
    Version {
        /// The `"aw"` value found.
        found: u64,
    },
    /// The component needs aw versions this aw is not.
    #[error("{0}")]
    Requires(RequiresError),
    /// A model setup preset is invalid.
    #[error("its `aw:metadata` setup preset `{preset}` is invalid: {reason}")]
    InvalidSetup {
        /// The preset's id, as written.
        preset: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A declared setting is invalid.
    #[error("its `aw:metadata` setting `{key}` is invalid: {reason}")]
    InvalidSetting {
        /// The setting's key, as written.
        key: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A declared config key is invalid.
    #[error("its `aw:metadata` config key `{key}` is invalid: {reason}")]
    InvalidConfigKey {
        /// The key, as written.
        key: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A declared slash command is invalid.
    #[error("its `aw:metadata` command `{name}` is invalid: {reason}")]
    InvalidCommand {
        /// The command's name, as written.
        name: String,
        /// What is wrong with it.
        reason: String,
    },
}

impl MetadataError {
    /// Whether the component needs a newer aw, rather than being broken.
    pub fn needs_newer_aw(&self) -> bool {
        matches!(
            self,
            MetadataError::Version { .. } | MetadataError::Requires(RequiresError::Unmet { .. })
        )
    }
}

#[derive(Deserialize)]
struct RawVersion {
    #[serde(default)]
    aw: Option<u64>,
}

#[derive(Deserialize)]
struct RawRequirements {
    #[serde(default)]
    requires: Option<RawRequires>,
}

#[derive(Deserialize)]
struct RawMetadata {
    #[serde(default)]
    permissions: RawPermissions,
    #[serde(default)]
    setup: Vec<serde_json::Value>,
    #[serde(default)]
    commands: Vec<serde_json::Value>,
    #[serde(default)]
    settings: Vec<serde_json::Value>,
    #[serde(default)]
    config: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    outermost: Vec<String>,
}

/// `"requires": [">=0.2"]`, as `docs/06-wit-interfaces.md` defines it, or one requirement as a
/// string.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawRequires {
    One(String),
    Many(Vec<String>),
}

impl RawRequires {
    fn into_vec(self) -> Vec<String> {
        match self {
            RawRequires::One(requires) => vec![requires],
            RawRequires::Many(requires) => requires,
        }
    }
}

#[derive(Default, Deserialize)]
struct RawPermissions {
    #[serde(default)]
    http: Vec<String>,
    #[serde(default)]
    schemes: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    fs: Vec<RawFs>,
    #[serde(default)]
    process: Vec<String>,
    #[serde(default)]
    conversation: Option<String>,
    #[serde(default)]
    status: Option<u64>,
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
struct RawFs {
    #[serde(default)]
    guest: Option<String>,
    #[serde(default)]
    mode: Option<String>,
}

impl ComponentMetadata {
    /// Parses and merges the contents of every `aw:metadata` section. Each
    /// holds one or more JSON objects. An object in a format version this
    /// aw does not know, or that `requires` a newer aw, is refused; other
    /// keys aw does not know are ignored.
    pub fn parse<'a>(sections: impl IntoIterator<Item = &'a [u8]>) -> Result<Self, MetadataError> {
        let mut metadata = Self::default();
        for section in sections {
            let mut values = serde_json::Deserializer::from_slice(section).into_iter::<serde::de::IgnoredAny>();
            let mut start = 0;
            while let Some(value) = values.next() {
                value.map_err(|error| MetadataError::Invalid(error.to_string()))?;
                let end = values.byte_offset();
                let bytes = &section[start..end];
                start = end;
                // Check the envelope before decoding any version-specific
                // fields: a newer format may change their JSON shapes. Parse
                // the original bytes so duplicate fields are still rejected.
                let version: RawVersion =
                    serde_json::from_slice(bytes).map_err(|error| MetadataError::Invalid(error.to_string()))?;
                if let Some(found) = version.aw
                    && !(1..=METADATA_VERSION).contains(&found)
                {
                    return Err(MetadataError::Version { found });
                }
                let requirements: RawRequirements =
                    serde_json::from_slice(bytes).map_err(|error| MetadataError::Invalid(error.to_string()))?;
                for requires in requirements.requires.map(RawRequires::into_vec).unwrap_or_default() {
                    check_requires(&requires).map_err(MetadataError::Requires)?;
                    if !metadata.requires.contains(&requires) {
                        metadata.requires.push(requires);
                    }
                }
                let raw: RawMetadata =
                    serde_json::from_slice(bytes).map_err(|error| MetadataError::Invalid(error.to_string()))?;
                metadata.merge(raw.permissions)?;
                for setup in raw.setup {
                    let setup = setup_preset(setup)?;
                    if metadata.setup.iter().any(|known| known.id == setup.id) {
                        return Err(MetadataError::InvalidSetup {
                            reason: "it is declared twice".to_string(),
                            preset: setup.id,
                        });
                    }
                    metadata.setup.push(setup);
                }
                for command in raw.commands {
                    let command = command_decl(command)?;
                    if metadata.commands.iter().any(|known| known.name == command.name) {
                        return Err(MetadataError::InvalidCommand {
                            reason: "it is declared twice".to_string(),
                            name: command.name,
                        });
                    }
                    metadata.commands.push(command);
                }
                parse_settings(raw.settings, &mut metadata.settings)?;
                if let Some(config) = raw.config {
                    parse_config(config, metadata.config.get_or_insert_with(Vec::new))?;
                }
                for kind in raw.outermost {
                    let kind = kind.parse().map_err(|_| {
                        MetadataError::Invalid(format!(
                            "`outermost` names `{}`, which is not a hook kind",
                            crate::visible(&kind)
                        ))
                    })?;
                    if !metadata.outermost.contains(&kind) {
                        metadata.outermost.push(kind);
                    }
                }
            }
        }
        crate::settings::check_against_config(&metadata)?;
        // The linker decides the order of the sections.
        metadata.outermost.sort();
        Ok(metadata)
    }

    /// Parses a list of setup presets as the `setup` key holds them, such as
    /// the copy the published-components table keeps of a default model
    /// component's.
    pub fn parse_setup(json: &str) -> Result<Vec<ModelSetup>, MetadataError> {
        let values: Vec<serde_json::Value> =
            serde_json::from_str(json).map_err(|error| MetadataError::Invalid(error.to_string()))?;
        let mut presets: Vec<ModelSetup> = Vec::new();
        for value in values {
            let setup = setup_preset(value)?;
            if presets.iter().any(|known| known.id == setup.id) {
                return Err(MetadataError::InvalidSetup {
                    reason: "it is declared twice".to_string(),
                    preset: setup.id,
                });
            }
            presets.push(setup);
        }
        Ok(presets)
    }

    fn merge(&mut self, raw: RawPermissions) -> Result<(), MetadataError> {
        let http = raw.http.iter().map(|grant| {
            grant
                .parse()
                .map(PermissionRequest::Http)
                .map_err(MetadataError::Invalid)
        });
        // `https` and `data:` need no grant, so asking for them asks for
        // nothing; any other scheme but `http` cannot be granted.
        let schemes = raw
            .schemes
            .into_iter()
            .filter(|scheme| !matches!(scheme.as_str(), "https" | "data"))
            .map(|scheme| {
                crate::manifest::validate_scheme(&scheme)
                    .map(|()| PermissionRequest::Scheme(scheme))
                    .map_err(MetadataError::Invalid)
            });
        let env = raw.env.into_iter().map(|name| {
            crate::manifest::validate_env_name(&name)
                .map(|()| PermissionRequest::Env(name))
                .map_err(MetadataError::Invalid)
        });
        let fs = raw.fs.into_iter().map(|fs| {
            if let Some(guest) = fs.guest.as_deref().filter(|guest| !guest.starts_with('/')) {
                return Err(MetadataError::Invalid(format!(
                    "fs path `{}` is not absolute",
                    crate::visible(guest)
                )));
            }
            if let Some(guest) = fs.guest.as_deref().filter(|guest| crate::has_hidden(guest)) {
                return Err(MetadataError::Invalid(format!(
                    "fs path `{}` holds a control or invisible character",
                    crate::visible(guest)
                )));
            }
            let mode = match fs.mode.as_deref() {
                None | Some("ro") => FsMode::ReadOnly,
                Some("rw") => FsMode::ReadWrite,
                Some(other) => return Err(MetadataError::Invalid(format!("unknown fs mode `{other}`"))),
            };
            Ok(PermissionRequest::Fs { guest: fs.guest, mode })
        });
        let process = raw.process.into_iter().map(|program| {
            crate::manifest::validate_program(&program)
                .map(|()| PermissionRequest::Process(program))
                .map_err(MetadataError::Invalid)
        });
        let conversation = match raw.conversation.as_deref() {
            None | Some("read") => None,
            Some("write") => Some(Ok(PermissionRequest::ConversationWrite)),
            Some(other) => Some(Err(MetadataError::Invalid(format!(
                "unknown conversation access `{other}`"
            )))),
        };
        let status = raw.status.map(|lines| match u8::try_from(lines) {
            Ok(count @ 1..=MAX_STATUS_LINES) => Ok(PermissionRequest::Status(count)),
            _ => Err(MetadataError::Invalid(format!(
                "status `{lines}` is not 1 to {MAX_STATUS_LINES} lines"
            ))),
        });
        let terminal = raw.terminal.then_some(Ok(PermissionRequest::Terminal));
        let manifest = raw.manifest.then_some(Ok(PermissionRequest::Manifest));
        let suggest = raw.suggest.then_some(Ok(PermissionRequest::Suggest));
        let stdio = raw.stdio.then_some(Ok(PermissionRequest::Stdio));
        for request in http
            .chain(schemes)
            .chain(env)
            .chain(fs)
            .chain(process)
            .chain(conversation)
            .chain(status)
            .chain(terminal)
            .chain(manifest)
            .chain(suggest)
            .chain(stdio)
        {
            let request = request?;
            if !self.permissions.contains(&request) {
                self.permissions.push(request);
            }
        }
        Ok(())
    }
}

/// One preset of `setup`, checked. A preset that is not even an object
/// with an `id` is named by its position's text.
fn setup_preset(value: serde_json::Value) -> Result<ModelSetup, MetadataError> {
    let preset = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("?")
        .to_string();
    let raw: RawSetup = serde_json::from_value(value).map_err(|error| MetadataError::InvalidSetup {
        preset,
        reason: error.to_string(),
    })?;
    raw.validate()
}

/// One command of `commands`, checked.
fn command_decl(value: serde_json::Value) -> Result<CommandDecl, MetadataError> {
    let name = value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("?")
        .to_string();
    let raw: RawCommand = serde_json::from_value(value).map_err(|error| MetadataError::InvalidCommand {
        name,
        reason: error.to_string(),
    })?;
    raw.validate()
}

impl PermissionRequest {
    /// Whether `grants` give a hook what this asks for. A read-write grant
    /// covers a read-only request.
    pub fn is_granted(&self, grants: &Grants) -> bool {
        match self {
            PermissionRequest::Http(http) => {
                grants.http.contains(http)
                    || matches!(&http.host, crate::manifest::HttpHost::Name(host)
                        if http.port.is_some_and(|port| grants.http.iter().any(|grant| grant.allows(host, port))))
            }
            PermissionRequest::Scheme(scheme) => scheme == "https" || grants.schemes.contains(scheme),
            PermissionRequest::Env(name) => grants.env.contains(name),
            PermissionRequest::Fs { guest, mode } => grants.fs.iter().any(|preopen| {
                guest.as_ref().is_none_or(|guest| preopen.guest == *guest)
                    && (preopen.mode == FsMode::ReadWrite || *mode == FsMode::ReadOnly)
            }),
            PermissionRequest::Process(program) => grants.process.contains(program),
            PermissionRequest::ConversationWrite => grants.conversation == ConversationAccess::Write,
            PermissionRequest::Status(lines) => grants.status >= *lines,
            PermissionRequest::Terminal => grants.terminal,
            PermissionRequest::Manifest => grants.manifest,
            PermissionRequest::Suggest => grants.suggest,
            PermissionRequest::Stdio => grants.stdio,
        }
    }
}

impl fmt::Display for PermissionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PermissionRequest::Http(http) if http.is_pattern() => write!(f, "http {http} (pattern)"),
            PermissionRequest::Http(http) => write!(f, "http {http}"),
            PermissionRequest::Scheme(scheme) => write!(f, "scheme {scheme}"),
            PermissionRequest::Env(name) => write!(f, "env {name}"),
            PermissionRequest::Fs { guest, mode } => {
                let mode = match mode {
                    FsMode::ReadOnly => "read-only",
                    FsMode::ReadWrite => "read-write",
                };
                match guest {
                    Some(guest) => write!(f, "fs {guest} ({mode})"),
                    None => write!(f, "fs a directory ({mode})"),
                }
            }
            PermissionRequest::Process(program) => write!(f, "process {program}"),
            PermissionRequest::ConversationWrite => f.write_str("conversation write"),
            PermissionRequest::Status(1) => f.write_str("status 1 line"),
            PermissionRequest::Status(lines) => write!(f, "status {lines} lines"),
            PermissionRequest::Terminal => f.write_str("terminal"),
            PermissionRequest::Manifest => f.write_str("manifest"),
            PermissionRequest::Suggest => f.write_str("suggest"),
            PermissionRequest::Stdio => f.write_str("stdio"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::Preopen;

    fn http(text: &str) -> PermissionRequest {
        PermissionRequest::Http(text.parse().unwrap())
    }

    #[test]
    fn sections_merge_without_duplicates() {
        let first = br#"{"permissions":{"http":["API.example.com:443"],"env":["LANG"],"fs":[]}}"#;
        let second = br#"{"aw":1,"permissions":{"http":["api.example.com:443"]}}{"permissions":{"fs":[{"guest":"/work","mode":"rw"},{"mode":"rw"}],"process":["git"],"conversation":"write","status":2,"terminal":true},"settings":[]}"#;
        let metadata = ComponentMetadata::parse([&first[..], &second[..]]).unwrap();
        assert_eq!(
            metadata.permissions,
            [
                http("api.example.com:443"),
                PermissionRequest::Env("LANG".into()),
                PermissionRequest::Fs {
                    guest: Some("/work".into()),
                    mode: FsMode::ReadWrite
                },
                PermissionRequest::Fs {
                    guest: None,
                    mode: FsMode::ReadWrite
                },
                PermissionRequest::Process("git".into()),
                PermissionRequest::ConversationWrite,
                PermissionRequest::Status(2),
                PermissionRequest::Terminal,
            ]
        );
        let shown: Vec<String> = metadata.permissions.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            [
                "http api.example.com:443",
                "env LANG",
                "fs /work (read-write)",
                "fs a directory (read-write)",
                "process git",
                "conversation write",
                "status 2 lines",
                "terminal"
            ]
        );
    }

    #[test]
    fn outermost_kinds_merge_in_kind_order_without_duplicates() {
        let sections = [
            br#"{"aw":1,"outermost":["tools"]}{"aw":1,"outermost":["model","tools"]}"#.as_slice(),
            br#"{"permissions":{"env":["LANG"]}}{"outermost":["model"]}"#.as_slice(),
        ];
        let metadata = ComponentMetadata::parse(sections).unwrap();
        assert_eq!(metadata.outermost, [HookKind::Model, HookKind::Tools]);
        assert_eq!(
            metadata.permissions,
            [PermissionRequest::Env("LANG".into())],
            "it asks for no permission"
        );
        let without = ComponentMetadata::parse([br#"{"aw":1}"#.as_slice()]).unwrap();
        assert!(without.outermost.is_empty());
    }

    #[test]
    fn invalid_sections_say_why() {
        let error = |text: &str| ComponentMetadata::parse([text.as_bytes()]).unwrap_err().to_string();
        assert!(error("{").contains("aw:metadata"));
        assert!(error(r#"{"permissions":{"http":["example.com"]}}"#).contains("needs a port"));
        assert!(error(r#"{"permissions":{"fs":[{"guest":"work"}]}}"#).contains("not absolute"));
        assert!(error(r#"{"permissions":{"fs":[{"guest":"/w","mode":"x"}]}}"#).contains("unknown fs mode"));
        assert!(error(r#"{"permissions":{"process":["sh -c"]}}"#).contains("program name"));
        assert!(error(r#"{"permissions":{"conversation":"own"}}"#).contains("conversation access"));
        assert!(error(r#"{"permissions":{"status":0}}"#).contains("1 to 8"));
        assert!(error(r#"{"permissions":{"status":9}}"#).contains("1 to 8"));
        assert!(
            error(r#"{"permissions":{"env":["NOT A NAME"]}}"#).contains("not an environment variable name"),
            "named like the manifest's env grants"
        );
        assert_eq!(
            error(r#"{"outermost":["model","modle"]}"#),
            "its `aw:metadata` section is invalid: `outermost` names `modle`, which is not a hook kind"
        );
        assert!(error(r#"{"outermost":["commands"]}"#).contains("`commands`, which is not a hook kind"));
        assert!(error(r#"{"outermost":"model"}"#).contains("expected a sequence"));
        assert_eq!(ComponentMetadata::parse([]), Ok(ComponentMetadata::default()));
    }

    #[test]
    fn http_is_the_only_scheme_a_component_asks_for() {
        let parse = |text: &str| ComponentMetadata::parse([text.as_bytes()]);
        let asked = parse(r#"{"permissions":{"schemes":["http","https","data"]}}"#).unwrap();
        assert_eq!(asked.permissions, [PermissionRequest::Scheme("http".into())]);
        for scheme in ["file", "ftp"] {
            assert_eq!(
                parse(&format!(r#"{{"permissions":{{"schemes":["{scheme}"]}}}}"#))
                    .unwrap_err()
                    .to_string(),
                MetadataError::Invalid(format!(
                    "`{scheme}` is not a scheme to grant: the only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant"
                ))
                .to_string()
            );
        }
    }

    #[test]
    fn read_write_grants_cover_read_only_requests() {
        let grants = Grants {
            fs: vec![Preopen {
                host: "/home/me".into(),
                guest: "/work".into(),
                mode: FsMode::ReadOnly,
                added: false,
            }],
            add_dirs: None,
            http: vec!["api.example.com:443".parse().unwrap()],
            schemes: vec![],
            env: vec![],
            process: vec!["git".into()],
            conversation: ConversationAccess::Read,
            status: 1,
            terminal: false,
            manifest: false,
            suggest: true,
            stdio: false,
        };
        let fs = |mode| PermissionRequest::Fs {
            guest: Some("/work".into()),
            mode,
        };
        assert!(fs(FsMode::ReadOnly).is_granted(&grants));
        assert!(!fs(FsMode::ReadWrite).is_granted(&grants));
        let any = |mode| PermissionRequest::Fs { guest: None, mode };
        assert!(
            any(FsMode::ReadOnly).is_granted(&grants),
            "any granted directory will do"
        );
        assert!(!any(FsMode::ReadWrite).is_granted(&grants));
        let elsewhere = PermissionRequest::Fs {
            guest: Some("/docs".into()),
            mode: FsMode::ReadOnly,
        };
        assert!(!elsewhere.is_granted(&grants));
        assert!(http("api.example.com:443").is_granted(&grants));
        assert!(!PermissionRequest::Env("HOME".into()).is_granted(&grants));
        assert!(PermissionRequest::Process("git".into()).is_granted(&grants));
        assert!(!PermissionRequest::Process("/usr/bin/git".into()).is_granted(&grants));
        assert!(!PermissionRequest::ConversationWrite.is_granted(&grants));
        assert!(!PermissionRequest::Manifest.is_granted(&grants));
        assert!(PermissionRequest::Suggest.is_granted(&grants));
        assert!(!PermissionRequest::Stdio.is_granted(&grants));
        assert!(PermissionRequest::Stdio.is_granted(&Grants {
            stdio: true,
            ..grants.clone()
        }));
        let writer = Grants {
            conversation: ConversationAccess::Write,
            ..grants
        };
        assert!(PermissionRequest::ConversationWrite.is_granted(&writer));
        assert!(PermissionRequest::Status(1).is_granted(&writer));
        assert!(!PermissionRequest::Status(2).is_granted(&writer));
        assert!(!PermissionRequest::Terminal.is_granted(&writer));
        let terminal = Grants {
            terminal: true,
            ..writer
        };
        assert!(PermissionRequest::Terminal.is_granted(&terminal));
    }

    #[test]
    fn versions_and_requirements_are_checked() {
        let parse = |text: &str| ComponentMetadata::parse([text.as_bytes()]);
        assert_eq!(parse(r#"{"aw":1,"requires":">=0.1"}"#).unwrap().requires, [">=0.1"]);
        assert!(
            parse(r#"{"aw":2,"config":[]}"#).is_ok(),
            "version 2 adds nested config types"
        );
        let newer = parse(r#"{"aw":3,"permissions":{"http":["x"]}}"#).unwrap_err();
        assert_eq!(newer, MetadataError::Version { found: 3 });
        assert!(newer.needs_newer_aw());
        assert_eq!(
            newer.to_string(),
            "its `aw:metadata` section is format version 3, and this aw reads versions 1 and 2"
        );
        assert_eq!(parse(r#"{"aw":0}"#).unwrap_err(), MetadataError::Version { found: 0 });
        for text in [r#"{"aw":3,"aw":2}"#, r#"{"aw":2,"config":[],"config":[]}"#] {
            assert!(matches!(parse(text), Err(MetadataError::Invalid(_))));
        }
        assert_eq!(
            parse(r#"{"aw":3,"requires":{},"permissions":"new shape","config":{}}"#).unwrap_err(),
            MetadataError::Version { found: 3 }
        );
        assert!(
            parse(r#"{"requires":">=999.0.0","permissions":"new shape"}"#)
                .unwrap_err()
                .needs_newer_aw()
        );
        let requires = parse(r#"{"aw":1,"requires":">=99"}"#).unwrap_err();
        assert!(requires.needs_newer_aw());
        assert!(requires.to_string().contains("needs aw >=99"), "{requires}");
        let list = parse(r#"{"aw":1,"requires":[">=0.1", "<99"]}{"requires":[">=0.1"]}"#).unwrap();
        assert_eq!(
            list.requires,
            [">=0.1", "<99"],
            "a list, as docs/06-wit-interfaces.md defines it"
        );
        let unmet = parse(r#"{"requires":[">=0.1", ">=99"]}"#).unwrap_err();
        assert!(unmet.to_string().contains("needs aw >=99"), "{unmet}");
        assert!(parse(r#"{"requires":[1]}"#).is_err());
        assert!(
            !parse(r#"{"permissions":{"terminal":false}}"#)
                .unwrap()
                .permissions
                .contains(&PermissionRequest::Terminal)
        );
        let invalid = parse(r#"{"requires":"soon"}"#).unwrap_err();
        assert!(!invalid.needs_newer_aw());
        assert!(!MetadataError::Invalid("x".into()).needs_newer_aw());
    }
}
