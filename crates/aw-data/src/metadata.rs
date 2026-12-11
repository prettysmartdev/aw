//! `ComponentMetadata`: what a component says about itself in its
//! `aw:metadata` custom sections.

use std::fmt;

use serde::Deserialize;

use crate::manifest::{ConversationAccess, FsMode, HttpGrant};
use crate::resolve::Grants;

/// The custom section components carry their metadata in.
pub const METADATA_SECTION: &str = "aw:metadata";

/// A component's metadata, merged from all of its `aw:metadata` sections.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComponentMetadata {
    /// The permissions the component asks for, without duplicates. A request
    /// grants nothing; only the manifest does.
    pub permissions: Vec<PermissionRequest>,
}

/// One capability a component asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionRequest {
    /// HTTP requests to a `host:port`.
    Http(HttpGrant),
    /// An environment variable.
    Env(String),
    /// A directory at a guest path; the user picks the host directory.
    Fs {
        /// The absolute path the component expects.
        guest: String,
        /// The access it needs.
        mode: FsMode,
    },
    /// A program it starts through `aw:host/process`.
    Process(String),
    /// Writing the conversation through `aw:host/conversation`.
    ConversationWrite,
}

/// An `aw:metadata` section is not the JSON aw expects.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("its `aw:metadata` section is invalid: {0}")]
pub struct MetadataError(String);

#[derive(Deserialize)]
struct RawMetadata {
    #[serde(default)]
    permissions: RawPermissions,
}

#[derive(Default, Deserialize)]
struct RawPermissions {
    #[serde(default)]
    http: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    fs: Vec<RawFs>,
    #[serde(default)]
    process: Vec<String>,
    #[serde(default)]
    conversation: Option<String>,
}

#[derive(Deserialize)]
struct RawFs {
    guest: String,
    #[serde(default)]
    mode: Option<String>,
}

impl ComponentMetadata {
    /// Parses and merges the contents of every `aw:metadata` section. Each
    /// holds one or more JSON objects; keys aw does not know are ignored.
    pub fn parse<'a>(sections: impl IntoIterator<Item = &'a [u8]>) -> Result<Self, MetadataError> {
        let mut metadata = Self::default();
        for section in sections {
            for raw in serde_json::Deserializer::from_slice(section).into_iter::<RawMetadata>() {
                let raw = raw.map_err(|error| MetadataError(error.to_string()))?;
                metadata.merge(raw.permissions)?;
            }
        }
        Ok(metadata)
    }

    fn merge(&mut self, raw: RawPermissions) -> Result<(), MetadataError> {
        let http = raw
            .http
            .iter()
            .map(|grant| grant.parse().map(PermissionRequest::Http).map_err(MetadataError));
        let env = raw.env.into_iter().map(|name| Ok(PermissionRequest::Env(name)));
        let fs = raw.fs.into_iter().map(|fs| {
            if !fs.guest.starts_with('/') {
                return Err(MetadataError(format!("fs path `{}` is not absolute", fs.guest)));
            }
            let mode = match fs.mode.as_deref() {
                None | Some("ro") => FsMode::ReadOnly,
                Some("rw") => FsMode::ReadWrite,
                Some(other) => return Err(MetadataError(format!("unknown fs mode `{other}`"))),
            };
            Ok(PermissionRequest::Fs { guest: fs.guest, mode })
        });
        let process = raw.process.into_iter().map(|program| {
            crate::manifest::validate_program(&program)
                .map(|()| PermissionRequest::Process(program))
                .map_err(MetadataError)
        });
        let conversation = match raw.conversation.as_deref() {
            None | Some("read") => None,
            Some("write") => Some(Ok(PermissionRequest::ConversationWrite)),
            Some(other) => Some(Err(MetadataError(format!("unknown conversation access `{other}`")))),
        };
        for request in http.chain(env).chain(fs).chain(process).chain(conversation) {
            let request = request?;
            if !self.permissions.contains(&request) {
                self.permissions.push(request);
            }
        }
        Ok(())
    }
}

impl PermissionRequest {
    /// Whether `grants` give a hook what this asks for. A read-write grant
    /// covers a read-only request.
    pub fn is_granted(&self, grants: &Grants) -> bool {
        match self {
            PermissionRequest::Http(http) => grants.http.contains(http),
            PermissionRequest::Env(name) => grants.env.contains(name),
            PermissionRequest::Fs { guest, mode } => grants.fs.iter().any(|preopen| {
                preopen.guest == *guest && (preopen.mode == FsMode::ReadWrite || *mode == FsMode::ReadOnly)
            }),
            PermissionRequest::Process(program) => grants.process.contains(program),
            PermissionRequest::ConversationWrite => grants.conversation == ConversationAccess::Write,
        }
    }
}

impl fmt::Display for PermissionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PermissionRequest::Http(http) => write!(f, "http {http}"),
            PermissionRequest::Env(name) => write!(f, "env {name}"),
            PermissionRequest::Fs { guest, mode } => {
                let mode = match mode {
                    FsMode::ReadOnly => "read-only",
                    FsMode::ReadWrite => "read-write",
                };
                write!(f, "fs {guest} ({mode})")
            }
            PermissionRequest::Process(program) => write!(f, "process {program}"),
            PermissionRequest::ConversationWrite => f.write_str("conversation write"),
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
        let second = br#"{"permissions":{"http":["api.example.com:443"]}}{"permissions":{"fs":[{"guest":"/work","mode":"rw"}],"process":["git"],"conversation":"write"},"settings":{}}"#;
        let metadata = ComponentMetadata::parse([&first[..], &second[..]]).unwrap();
        assert_eq!(
            metadata.permissions,
            [
                http("api.example.com:443"),
                PermissionRequest::Env("LANG".into()),
                PermissionRequest::Fs {
                    guest: "/work".into(),
                    mode: FsMode::ReadWrite
                },
                PermissionRequest::Process("git".into()),
                PermissionRequest::ConversationWrite,
            ]
        );
        let shown: Vec<String> = metadata.permissions.iter().map(ToString::to_string).collect();
        assert_eq!(
            shown,
            [
                "http api.example.com:443",
                "env LANG",
                "fs /work (read-write)",
                "process git",
                "conversation write"
            ]
        );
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
        assert_eq!(ComponentMetadata::parse([]), Ok(ComponentMetadata::default()));
    }

    #[test]
    fn read_write_grants_cover_read_only_requests() {
        let grants = Grants {
            fs: vec![Preopen {
                host: "/home/me".into(),
                guest: "/work".into(),
                mode: FsMode::ReadOnly,
            }],
            http: vec!["api.example.com:443".parse().unwrap()],
            env: vec![],
            process: vec!["git".into()],
            conversation: ConversationAccess::Read,
        };
        let fs = |mode| PermissionRequest::Fs {
            guest: "/work".into(),
            mode,
        };
        assert!(fs(FsMode::ReadOnly).is_granted(&grants));
        assert!(!fs(FsMode::ReadWrite).is_granted(&grants));
        assert!(http("api.example.com:443").is_granted(&grants));
        assert!(!PermissionRequest::Env("HOME".into()).is_granted(&grants));
        assert!(PermissionRequest::Process("git".into()).is_granted(&grants));
        assert!(!PermissionRequest::Process("/usr/bin/git".into()).is_granted(&grants));
        assert!(!PermissionRequest::ConversationWrite.is_granted(&grants));
        let writer = Grants {
            conversation: ConversationAccess::Write,
            ..grants
        };
        assert!(PermissionRequest::ConversationWrite.is_granted(&writer));
    }
}
