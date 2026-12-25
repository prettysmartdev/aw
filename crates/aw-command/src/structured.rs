//! The parts `--json` reports share: what a hook may do, field by field,
//! where a report's other fields hold it as text for people.

use aw_data::manifest::HttpGrant;
use aw_data::{ModelSetup, PermissionRequest, Preopen, ProcessEnv, ResolvedHook};
use serde::Serialize;

/// One thing a hook is granted or asks for. In JSON its `kind` is the name
/// the capability has in the manifest's `permissions`, except `add-dir` and
/// `scheme`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Permission {
    /// A directory.
    Fs {
        /// The host directory granted, as an absolute path; left out of a
        /// request, for which the user picks it.
        #[serde(skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// Where the hook sees it; none for a request that names no place.
        guest: Option<String>,
        /// `read-only` or `read-write`.
        mode: &'static str,
    },
    /// Every directory given with `--add-dir`.
    AddDir {
        /// `read-only` or `read-write`.
        mode: &'static str,
    },
    /// HTTP requests.
    Http {
        /// The host, or a pattern: `*.example.com` or `*`.
        host: String,
        /// The port; none for any.
        port: Option<u16>,
    },
    /// A URL scheme besides `https`.
    Scheme {
        /// The scheme.
        scheme: String,
    },
    /// An environment variable.
    Env {
        /// Its name.
        var: String,
    },
    /// A program the hook may start.
    Process {
        /// The program, as the manifest names it.
        program: String,
    },
    /// The conversation, beyond reading it.
    Conversation {
        /// `write`.
        access: &'static str,
    },
    /// Status lines.
    Status {
        /// The most it may show.
        lines: u8,
    },
    /// The user's terminal.
    Terminal,
    /// The running agent's manifest.
    Manifest,
    /// Suggesting the user's next message.
    Suggest,
    /// Stdin and stdout in stdio mode.
    Stdio,
}

impl Permission {
    /// A directory a hook is granted.
    pub(crate) fn granted(preopen: &Preopen) -> Self {
        Permission::Fs {
            host: Some(preopen.host.to_string_lossy().into_owned()),
            guest: Some(preopen.guest.clone()),
            mode: preopen.mode.as_text(),
        }
    }

    fn http(grant: &HttpGrant) -> Self {
        Permission::Http {
            host: grant.host.to_string(),
            port: grant.port,
        }
    }
}

impl From<&PermissionRequest> for Permission {
    fn from(request: &PermissionRequest) -> Self {
        match request {
            PermissionRequest::Http(grant) => Permission::http(grant),
            PermissionRequest::Scheme(scheme) => Permission::Scheme { scheme: scheme.clone() },
            PermissionRequest::Env(var) => Permission::Env { var: var.clone() },
            PermissionRequest::Fs { guest, mode } => Permission::Fs {
                host: None,
                guest: guest.clone(),
                mode: mode.as_text(),
            },
            PermissionRequest::Process(program) => Permission::Process {
                program: program.clone(),
            },
            PermissionRequest::ConversationWrite => Permission::Conversation { access: "write" },
            PermissionRequest::Status(lines) => Permission::Status { lines: *lines },
            PermissionRequest::Terminal => Permission::Terminal,
            PermissionRequest::Manifest => Permission::Manifest,
            PermissionRequest::Suggest => Permission::Suggest,
            PermissionRequest::Stdio => Permission::Stdio,
        }
    }
}

/// A setting of a hook and its value now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingValue {
    /// Its key in the hook's config.
    pub key: String,
    /// Its value, as config holds it; none when it is not set, or a secret.
    pub value: Option<String>,
    /// Whether it holds a secret, whose value is not shown.
    pub secret: bool,
    /// Where the value comes from: `default` or `manifest`; none when it is
    /// not set.
    pub source: Option<String>,
    /// The flag that sets it, without `--`.
    pub flag: Option<String>,
    /// The command that changes it while the session runs, without `/`.
    pub command: Option<String>,
}

/// A secret reference in a hook's config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretReference {
    /// The variable it reads.
    pub var: String,
    /// Where in the hook's config, such as `headers."api.github.com".Authorization`.
    pub path: String,
}

impl SecretReference {
    /// Each secret reference in `hook`'s config, in path order.
    pub(crate) fn all(hook: &ResolvedHook) -> Vec<Self> {
        hook.config
            .references()
            .map(|reference| SecretReference {
                var: reference.var.clone(),
                path: reference.path.to_string(),
            })
            .collect()
    }
}

/// Where an inspected component comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ComponentSource {
    /// A file.
    File {
        /// Its absolute path.
        path: String,
    },
    /// A registry.
    Registry {
        /// The source as it was written, such as `aw:tools-fs@0.2`.
        source: String,
    },
}

/// A setup preset of a model component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupPreset {
    /// Its name, unique in the component.
    pub id: String,
    /// What the user picks it by.
    pub label: String,
    /// What a hook set up from it is granted.
    pub permissions: Vec<Permission>,
    /// The variable the hook would read its key from, if it needs one.
    pub key_var: Option<String>,
}

impl SetupPreset {
    /// `preset`, with its endpoint where the variables in `env` put it.
    pub(crate) fn of(preset: &ModelSetup, env: &ProcessEnv) -> Self {
        SetupPreset {
            id: preset.id.clone(),
            label: preset.label.clone(),
            permissions: preset
                .grants(env)
                .unwrap_or_default()
                .iter()
                .map(Permission::from)
                .collect(),
            key_var: preset.key.as_ref().map(|key| key.env.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use aw_data::ComponentMetadata;
    use serde_json::json;

    use super::*;

    #[test]
    fn every_request_has_its_fields() {
        let metadata = ComponentMetadata::parse([
            &br#"{"permissions":{"http":["api.example.com:443","*.example.com:*"],"schemes":["http"],"env":["LANG"],"fs":[{"guest":"/work","mode":"rw"},{"mode":"ro"}],"process":["git"],"conversation":"write","status":2,"terminal":true,"manifest":true,"suggest":true,"stdio":true}}"#[..],
        ])
        .unwrap();
        let permissions: Vec<Permission> = metadata.permissions.iter().map(Permission::from).collect();
        assert_eq!(
            serde_json::to_value(permissions).unwrap(),
            json!([
                {"kind": "http", "host": "api.example.com", "port": 443},
                {"kind": "http", "host": "*.example.com", "port": null},
                {"kind": "scheme", "scheme": "http"},
                {"kind": "env", "var": "LANG"},
                {"kind": "fs", "guest": "/work", "mode": "read-write"},
                {"kind": "fs", "guest": null, "mode": "read-only"},
                {"kind": "process", "program": "git"},
                {"kind": "conversation", "access": "write"},
                {"kind": "status", "lines": 2},
                {"kind": "terminal"},
                {"kind": "manifest"},
                {"kind": "suggest"},
                {"kind": "stdio"},
            ])
        );
    }
}
