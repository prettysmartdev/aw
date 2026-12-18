//! Servers from an Agent Plugin's `mcp.json` (Agent Plugins 1.0.0 §7.2 and
//! §9): `./` commands resolve against the plugin root, `${PLUGIN_ROOT}` and
//! `${PLUGIN_DATA}` expand once in `args`, `env` values and `cwd`, both are
//! set in the server's environment, and nothing a server names may leave
//! the plugin's directories.

use std::path::{Component, Path, PathBuf};

use aw::Secret;
use serde::Deserialize;

use crate::servers::{Http, Server, Stdio};

/// The plugin's directories, as aw gives them in the hook's `plugin`
/// config.
#[derive(Debug, Clone, PartialEq, Deserialize, aw::ConfigShape)]
#[serde(deny_unknown_fields)]
pub struct PluginDirs {
    /// The plugin root, read only.
    pub root: String,
    /// The plugin's own data directory, read-write.
    pub data: String,
}

const ROOT: &str = "${PLUGIN_ROOT}";
const DATA: &str = "${PLUGIN_DATA}";

impl PluginDirs {
    /// `server` as the plugin's `mcp.json` means it, or why it is invalid.
    pub fn prepare(&self, server: Server) -> Result<Server, String> {
        match server {
            Server::Stdio(stdio) => self.stdio(stdio).map(Server::Stdio),
            Server::Http(http) => check_url(&http).map(|()| Server::Http(http)),
        }
    }

    fn stdio(&self, stdio: Stdio) -> Result<Stdio, String> {
        for reserved in ["PLUGIN_ROOT", "PLUGIN_DATA"] {
            if stdio.env.contains_key(reserved) {
                return Err(format!("`env` sets {reserved}, which aw sets itself"));
            }
        }
        let command = match stdio.command.strip_prefix("./") {
            Some(relative) => self.inside(&self.root, &Path::new(&self.root).join(relative), "command")?,
            None if !stdio.command.is_empty() && !stdio.command.contains(['/', '\\']) => stdio.command.clone(),
            None => {
                return Err(format!(
                    "`command` `{}` must be a program name or a path in the plugin starting with `./`",
                    stdio.command
                ));
            }
        };
        let cwd = match stdio.cwd.as_deref() {
            None => self.root.clone(),
            Some(cwd) => {
                if let Some(relative) = cwd.strip_prefix("./") {
                    self.inside(&self.root, &Path::new(&self.root).join(relative), "cwd")?
                } else if is_rooted(cwd, ROOT) {
                    self.inside(&self.root, Path::new(&self.expand(cwd)), "cwd")?
                } else if is_rooted(cwd, DATA) {
                    self.inside(&self.data, Path::new(&self.expand(cwd)), "cwd")?
                } else {
                    return Err(format!(
                        "`cwd` `{cwd}` must start with `./`, `${{PLUGIN_ROOT}}` or `${{PLUGIN_DATA}}`"
                    ));
                }
            }
        };
        let mut env: std::collections::BTreeMap<String, Secret<String>> = stdio
            .env
            .iter()
            .map(|(name, value)| (name.clone(), Secret::new(self.expand(value.expose()))))
            .collect();
        env.insert("PLUGIN_ROOT".to_string(), Secret::new(self.root.clone()));
        env.insert("PLUGIN_DATA".to_string(), Secret::new(self.data.clone()));
        Ok(Stdio {
            command,
            args: stdio.args.iter().map(|arg| self.expand(arg)).collect(),
            env,
            cwd: Some(cwd),
        })
    }

    /// `text` with every `${PLUGIN_ROOT}` and `${PLUGIN_DATA}` replaced, in
    /// one pass: text a replacement brings is not scanned again.
    pub fn expand(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${PLUGIN_") {
            out.push_str(&rest[..start]);
            let tail = &rest[start..];
            if let Some(after) = tail.strip_prefix(ROOT) {
                out.push_str(&self.root);
                rest = after;
            } else if let Some(after) = tail.strip_prefix(DATA) {
                out.push_str(&self.data);
                rest = after;
            } else {
                out.push_str("${PLUGIN_");
                rest = &tail["${PLUGIN_".len()..];
            }
        }
        out.push_str(rest);
        out
    }

    /// `path`, with `.` and `..` worked out, if it stays inside `dir`.
    fn inside(&self, dir: &str, path: &Path, field: &str) -> Result<String, String> {
        let normal = normalize(path);
        if normal.starts_with(normalize(Path::new(dir))) {
            Ok(normal.to_string_lossy().into_owned())
        } else {
            Err(format!("`{field}` leaves the plugin's directory"))
        }
    }
}

/// Whether `text` is `placeholder` or starts with it and `/`.
fn is_rooted(text: &str, placeholder: &str) -> bool {
    text.strip_prefix(placeholder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `path` with `.` dropped and `..` taking off the part before it.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A remote server's URL must be HTTPS, or HTTP to `localhost` or a
/// loopback address, without user information or a fragment.
fn check_url(http: &Http) -> Result<(), String> {
    let url = &http.url;
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("`url` `{url}` is not an absolute URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || url.contains('#') {
        return Err(format!("`url` `{url}` may not hold user information or a fragment"));
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.rsplit_once(':').map_or(authority, |(host, _)| host),
    };
    // The host is parsed, never matched by prefix: `127.evil.example` is a
    // name anyone can register.
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    match scheme.to_ascii_lowercase().as_str() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err(format!("`url` `{url}` must use HTTPS off the loopback interface")),
        other => Err(format!("`url` scheme `{other}` must be `https`")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    fn dirs() -> PluginDirs {
        PluginDirs {
            root: "/p/devtools".to_string(),
            data: "/d/plugins/devtools".to_string(),
        }
    }

    fn stdio(entry: serde_json::Value) -> Result<Stdio, String> {
        match dirs().prepare(Server::parse(&entry)?)? {
            Server::Stdio(stdio) => Ok(stdio),
            Server::Http(_) => Err("not stdio".to_string()),
        }
    }

    #[test]
    fn commands_and_working_directories_resolve_in_the_plugin() {
        let server = stdio(json!({
            "type": "stdio", "command": "./bin/validator",
            "args": ["--data", "${PLUGIN_DATA}/validator", "$HOME", "${PLUGIN_ROOTX}"],
            "env": {"CONFIG": "${PLUGIN_ROOT}/config.json"},
        }))
        .unwrap();
        assert_eq!(server.command, "/p/devtools/bin/validator");
        assert_eq!(server.cwd.as_deref(), Some("/p/devtools"), "the root by default");
        assert_eq!(
            server.args,
            ["--data", "/d/plugins/devtools/validator", "$HOME", "${PLUGIN_ROOTX}"]
        );
        let env: BTreeMap<_, _> = server
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.expose().as_str()))
            .collect();
        assert_eq!(env["CONFIG"], "/p/devtools/config.json");
        assert_eq!(env["PLUGIN_ROOT"], "/p/devtools");
        assert_eq!(env["PLUGIN_DATA"], "/d/plugins/devtools");
        let bare = stdio(json!({"type": "stdio", "command": "npx", "cwd": "${PLUGIN_DATA}/db"})).unwrap();
        assert_eq!(bare.command, "npx", "never expanded");
        assert_eq!(bare.cwd.as_deref(), Some("/d/plugins/devtools/db"));
        assert_eq!(
            stdio(json!({"type": "stdio", "command": "x", "cwd": "./data"}))
                .unwrap()
                .cwd
                .as_deref(),
            Some("/p/devtools/data")
        );
    }

    #[test]
    fn expansion_is_one_pass() {
        let dirs = PluginDirs {
            root: "${PLUGIN_DATA}".to_string(),
            data: "/d".to_string(),
        };
        assert_eq!(dirs.expand("${PLUGIN_ROOT}/a ${PLUGIN_DATA}"), "${PLUGIN_DATA}/a /d");
    }

    #[test]
    fn servers_that_leave_the_plugin_or_set_its_variables_are_invalid() {
        for entry in [
            json!({"type": "stdio", "command": "./../bin/x"}),
            json!({"type": "stdio", "command": "../bin/x"}),
            json!({"type": "stdio", "command": "bin/x"}),
            json!({"type": "stdio", "command": "/usr/bin/x"}),
            json!({"type": "stdio", "command": "x", "cwd": "data"}),
            json!({"type": "stdio", "command": "x", "cwd": "${PLUGIN_ROOT}/../.."}),
            json!({"type": "stdio", "command": "x", "cwd": "${PLUGIN_DATA}/../other"}),
            json!({"type": "stdio", "command": "x", "cwd": "${PLUGIN_ROOT}x"}),
            json!({"type": "stdio", "command": "x", "env": {"PLUGIN_ROOT": "/"}}),
            json!({"type": "streamable-http", "url": "http://deploy.example.com/mcp"}),
            // A name that only looks like a loopback address is not one.
            json!({"type": "streamable-http", "url": "http://127.evil.example/mcp"}),
            json!({"type": "streamable-http", "url": "http://127.0.0.1.evil.example:8080/mcp"}),
            json!({"type": "streamable-http", "url": "http://localhost.evil.example/mcp"}),
            json!({"type": "streamable-http", "url": "http://127.1/mcp"}),
            json!({"type": "streamable-http", "url": "http://[::2]/mcp"}),
            json!({"type": "streamable-http", "url": "http://128.0.0.1/mcp"}),
            json!({"type": "streamable-http", "url": "https://user@deploy.example.com/mcp"}),
            json!({"type": "streamable-http", "url": "https://deploy.example.com/mcp#x"}),
            json!({"type": "streamable-http", "url": "ftp://deploy.example.com/mcp"}),
        ] {
            let server = Server::parse(&entry).unwrap();
            assert!(dirs().prepare(server).is_err(), "{entry}");
        }
        for url in [
            "https://deploy.example.com/mcp",
            "http://localhost:8080/mcp",
            "http://127.0.0.1/mcp",
            "http://127.255.0.9:8080/mcp",
            "http://LOCALHOST/mcp",
            "http://[::1]:9/mcp",
        ] {
            let server = Server::parse(&json!({"type": "streamable-http", "url": url})).unwrap();
            assert!(dirs().prepare(server).is_ok(), "{url}");
        }
    }
}
