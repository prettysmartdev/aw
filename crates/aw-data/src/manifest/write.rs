//! Writing manifest entries, for `aw init` and `aw add`.

use crate::manifest::{ADD_DIR, ConversationAccess, FsMode, HookKind, SourceRef};
use crate::metadata::PermissionRequest;

/// The `[aw]` table at the top of the manifests aw creates.
pub const NEW_MANIFEST_HEADER: &str = "[aw]\nmanifest = 1\n";

/// The host directory aw grants for a requested `fs` permission: the
/// directory aw runs in. A request without a guest path is written without
/// one, so the hook sees the directory at its host path.
pub const REQUESTED_FS_HOST: &str = "{cwd}";

/// A `[[hook]]` entry aw writes into a manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct NewHook {
    /// The hook's name.
    pub name: String,
    /// The kind it is narrowed to; none for every kind its component
    /// exports.
    pub kind: Option<HookKind>,
    /// The component, written as `path` for a file and `source` for a
    /// registry reference.
    pub source: SourceRef,
    /// Its config; empty for none.
    pub config: toml::Table,
    /// What it is granted; `fs` grants use [`REQUESTED_FS_HOST`].
    pub grants: Vec<PermissionRequest>,
    /// Its access to the directories given with `--add-dir`, granted after
    /// its other `fs` grants; none leaves the opt-in out. No component can
    /// ask for it.
    pub add_dirs: Option<FsMode>,
}

impl NewHook {
    /// The entry as TOML, starting with a blank line so it can be appended
    /// to any manifest.
    pub fn to_toml(&self) -> String {
        let key = match self.source {
            SourceRef::Path { .. } => "path",
            SourceRef::Oci { .. } => "source",
        };
        let mut text = format!("\n[[hook]]\nname = {}\n", toml::Value::from(self.name.as_str()));
        if let Some(kind) = self.kind {
            text.push_str(&format!("kind = {}\n", toml::Value::from(kind.as_str())));
        }
        text.push_str(&format!("{key} = {}\n", toml::Value::from(self.source.written())));
        if !self.config.is_empty() {
            text.push_str(&format!("config = {}\n", toml::Value::Table(self.config.clone())));
        }
        let permissions = self.permissions();
        if !permissions.is_empty() {
            text.push_str(&format!("permissions = {}\n", toml::Value::Table(permissions)));
        }
        text
    }

    fn permissions(&self) -> toml::Table {
        let mut fs = Vec::new();
        let mut http = Vec::new();
        let mut schemes = Vec::new();
        let mut env = Vec::new();
        let mut process = Vec::new();
        let mut conversation = None;
        let mut status = None;
        let mut terminal = false;
        let mut manifest = false;
        let mut suggest = false;
        let mut stdio = false;
        for grant in &self.grants {
            match grant {
                PermissionRequest::Http(grant) => http.push(toml::Value::from(grant.to_string())),
                PermissionRequest::Scheme(scheme) => schemes.push(toml::Value::from(scheme.as_str())),
                PermissionRequest::Env(name) => env.push(toml::Value::from(name.as_str())),
                // Each grant maps `{cwd}`, so requests for the same guest
                // path, or for none, become one grant with the wider mode.
                PermissionRequest::Fs { guest, mode } => match fs.iter_mut().find(|(known, _)| *known == guest) {
                    Some((_, known)) if *mode == FsMode::ReadWrite => *known = FsMode::ReadWrite,
                    Some(_) => {}
                    None => fs.push((guest, *mode)),
                },
                PermissionRequest::Process(program) => process.push(toml::Value::from(program.as_str())),
                PermissionRequest::ConversationWrite => conversation = Some(ConversationAccess::Write),
                PermissionRequest::Status(lines) => status = status.max(Some(*lines)),
                PermissionRequest::Terminal => terminal = true,
                PermissionRequest::Manifest => manifest = true,
                PermissionRequest::Suggest => suggest = true,
                PermissionRequest::Stdio => stdio = true,
            }
        }
        let fs = fs
            .into_iter()
            .map(|(guest, mode)| (REQUESTED_FS_HOST, guest.as_ref(), mode))
            .chain(self.add_dirs.map(|mode| (ADD_DIR, None, mode)))
            .map(|(host, guest, mode)| {
                let mut table = toml::Table::new();
                table.insert("host".into(), host.into());
                if let Some(guest) = guest {
                    table.insert("guest".into(), guest.as_str().into());
                }
                table.insert("mode".into(), mode.to_string().into());
                toml::Value::Table(table)
            })
            .collect();
        let mut table: toml::Table = [
            ("fs", fs),
            ("http", http),
            ("schemes", schemes),
            ("env", env),
            ("process", process),
        ]
        .into_iter()
        .filter(|(_, values)| !values.is_empty())
        .map(|(key, values)| (key.to_string(), toml::Value::Array(values)))
        .collect();
        if let Some(access) = conversation {
            table.insert("conversation".into(), access.as_str().into());
        }
        if let Some(lines) = status {
            table.insert("status".into(), i64::from(lines).into());
        }
        if terminal {
            table.insert("terminal".into(), true.into());
        }
        if manifest {
            table.insert("manifest".into(), true.into());
        }
        if suggest {
            table.insert("suggest".into(), true.into());
        }
        if stdio {
            table.insert("stdio".into(), true.into());
        }
        table
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::manifest::Manifest;
    use crate::source::SourceFile;

    #[test]
    fn entries_parse_back_with_their_grants() {
        let mut config = toml::Table::new();
        config.insert("model".into(), "claude-opus-5-5".into());
        let hook = NewHook {
            name: "fs".into(),
            kind: Some(HookKind::Tools),
            source: SourceRef::path("C:\\components\\it's.wasm", Path::new("/")),
            config,
            grants: vec![
                PermissionRequest::Fs {
                    guest: None,
                    mode: FsMode::ReadWrite,
                },
                PermissionRequest::Fs {
                    guest: Some("/docs".into()),
                    mode: FsMode::ReadOnly,
                },
                PermissionRequest::Fs {
                    guest: None,
                    mode: FsMode::ReadOnly,
                },
                PermissionRequest::Http("api.example.com:443".parse().unwrap()),
                PermissionRequest::Env("LANG".into()),
                PermissionRequest::Process("git".into()),
                PermissionRequest::ConversationWrite,
                PermissionRequest::Status(2),
                PermissionRequest::Terminal,
            ],
            add_dirs: None,
        };
        let text = format!("{NEW_MANIFEST_HEADER}{}", hook.to_toml());
        assert!(text.contains("\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\n"), "{text}");
        assert!(
            text.contains(r#"permissions = { conversation = "write", env = ["LANG"], fs = [{ host = "{cwd}", mode = "rw" }, { guest = "/docs", host = "{cwd}", mode = "ro" }], http = ["api.example.com:443"], process = ["git"], status = 2, terminal = true }"#),
            "{text}"
        );
        let manifest = Manifest::parse(SourceFile::new("/m/aw.toml", text)).unwrap();
        let entry = &manifest.hooks[0];
        assert_eq!(entry.source.to_string(), "C:\\components\\it's.wasm");
        assert_eq!(
            entry.config.table.get("model").and_then(|v| v.as_str()),
            Some("claude-opus-5-5")
        );
        assert_eq!(entry.permissions.fs[0].host, "{cwd}");
        assert_eq!(entry.permissions.fs[0].mode, FsMode::ReadWrite);
        assert_eq!(entry.permissions.http[0].to_string(), "api.example.com:443");
        assert_eq!(entry.permissions.env, ["LANG"]);
        assert_eq!(entry.permissions.process, ["git"]);
        assert_eq!(entry.permissions.conversation, ConversationAccess::Write);
        assert_eq!(entry.permissions.status, 2);
        assert!(entry.permissions.terminal);
    }

    #[test]
    fn the_opt_in_to_added_directories_comes_after_the_other_fs_grants() {
        let hook = |grants: Vec<PermissionRequest>| NewHook {
            name: "fs".into(),
            kind: None,
            source: SourceRef::path("fs.wasm", Path::new("/")),
            config: toml::Table::new(),
            grants,
            add_dirs: Some(FsMode::ReadOnly),
        };
        let cwd = PermissionRequest::Fs {
            guest: None,
            mode: FsMode::ReadWrite,
        };
        let text = hook(vec![cwd]).to_toml();
        assert!(
            text.ends_with(
                "permissions = { fs = [{ host = \"{cwd}\", mode = \"rw\" }, { host = \"{add-dir}\", mode = \"ro\" }] }\n"
            ),
            "{text}"
        );
        let alone = format!("{NEW_MANIFEST_HEADER}{}", hook(Vec::new()).to_toml());
        let manifest = Manifest::parse(SourceFile::new("/m/aw.toml", alone)).unwrap();
        let [grant] = manifest.hooks[0].permissions.fs.as_slice() else {
            panic!("one grant")
        };
        assert_eq!((grant.host.as_str(), grant.mode), (ADD_DIR, FsMode::ReadOnly));
    }

    #[test]
    fn entries_without_config_or_grants_are_short() {
        let hook = NewHook {
            name: "gate".into(),
            kind: None,
            source: SourceRef::path("gate.wasm", Path::new("/")),
            config: toml::Table::new(),
            grants: Vec::new(),
            add_dirs: None,
        };
        assert_eq!(hook.to_toml(), "\n[[hook]]\nname = \"gate\"\npath = \"gate.wasm\"\n");
        let published = NewHook {
            source: SourceRef::oci("aw:gate-ask@0.2").unwrap(),
            ..hook
        };
        assert_eq!(
            published.to_toml(),
            "\n[[hook]]\nname = \"gate\"\nsource = \"aw:gate-ask@0.2\"\n"
        );
    }
}
