//! Tools from MCP servers. Servers are given in the Agent Plugins `mcp.json`
//! format, inline as `mcpServers` or in a `file` in a granted directory;
//! their tools are offered as `<server>__<tool>`. A relative `file` is a
//! path in the hook's first granted directory; one starting with `/` is a
//! path as the hook sees it. Neither may have a `..` part. aw makes the file
//! part of what you approve when you trust the manifest.
//!
//! ```toml
//! [[hook]]
//! name = "mcp"
//! kind = "tools"
//! path = "components/aw_mcp.wasm"
//! config.mcpServers.github = { type = "streamable-http", url = "https://api.githubcopilot.com/mcp/", headers = { Authorization = { env = "GITHUB_MCP_AUTH" } } }
//! config.mcpServers.memory = { type = "stdio", command = "npx", args = ["-y", "@modelcontextprotocol/server-memory"] }
//! permissions = { http = ["api.githubcopilot.com:443"], process = ["npx"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}" }] }
//! ```
//!
//! For an Agent Plugin, aw sets `plugin = { root, data }`: `./` commands
//! and `cwd` resolve in the plugin, `${PLUGIN_ROOT}` and `${PLUGIN_DATA}`
//! expand in `args`, `env` and `cwd`, both are set for each stdio server,
//! and a remote server must use HTTPS off the loopback interface.
//!
//! A stdio server's `command` must be granted in `permissions.process`, and
//! a URL's host in `permissions.http`. A stdio server runs in its `cwd`,
//! which must be in a granted directory, or else in the hook's first
//! granted directory; without an `fs` grant it does not start. A server that is invalid or does not
//! start is skipped with a warning; the others still work. A stdio server
//! runs natively with your rights for as long as the hook.
//!
//! Every tool's effect (`aw.effect`) is `once`, whatever its server says of
//! it in `readOnlyHint` and `idempotentHint`: MCP calls those hints
//! untrusted. `trust_hints` names the servers whose hints count. It is read
//! only from the hook's own config, never from an `mcp.json`, so a server
//! cannot vouch for itself.

mod client;
mod plugin;
mod servers;

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::rc::Rc;
use std::time::Duration;

use aw::Effect;
use aw::prelude::*;
use futures::lock::Mutex;
use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::servers::Server;

/// The longest tool name model APIs accept.
const MAX_NAME: usize = 64;

/// The hook's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Mcp {
    /// Servers by name, as in `mcp.json`; a value may be a secret such as `{ env = "MCP_TOKEN" }`.
    #[serde(rename = "mcpServers", default)]
    #[config(secrets)]
    servers: BTreeMap<String, Value>,
    /// An `mcp.json` file in a granted directory, whose servers are added.
    file: Option<String>,
    /// The Agent Plugin the servers come from, which aw sets for a
    /// plugin's MCP hook: its root and data directories.
    #[config(hidden)]
    plugin: Option<plugin::PluginDirs>,
    /// How long one request to a server may take, in milliseconds.
    #[serde(default = "default_timeout_ms")]
    #[config(default = 60000)]
    timeout_ms: u64,
    /// Names of the servers whose `readOnlyHint` and `idempotentHint` are believed, so that their tools count as `pure` or `idempotent`; the tools of every other server count as `once`.
    #[serde(default)]
    trust_hints: Vec<String>,
    /// The connected servers and their tools, once listed.
    #[serde(skip)]
    connected: Mutex<Option<Connected>>,
}

#[test]
fn config_declaration_matches_contract() {
    assert_eq!(
        aw::__private::config_json::<Mcp>(),
        include_str!("config.expected.json").trim_end()
    );
}

fn default_timeout_ms() -> u64 {
    60_000
}

#[derive(Default)]
struct Connected {
    clients: Vec<Rc<Mutex<Client>>>,
    /// The tools offered, by the name the model sees: which client, and the
    /// name the server knows.
    tools: BTreeMap<String, (usize, String)>,
    specs: Vec<ToolSpec>,
}

#[aw::hook(permissions(env = ["PATH", "HOME"], fs = [{ mode = "ro" }]))]
impl Tools for Mcp {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let mut specs = self.connected().await.specs.clone();
        specs.extend(next.list().await?);
        Ok(specs)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        let found = {
            let connected = self.connected().await;
            connected
                .tools
                .get(&call.name)
                .map(|(index, name)| (Rc::clone(&connected.clients[*index]), name.clone()))
        };
        let Some((client, name)) = found else {
            return next.call(call).await;
        };
        let arguments = match call.args::<Value>() {
            Ok(arguments) => arguments,
            Err(error) => return Ok(ToolResult::error(&call.id, error.to_string())),
        };
        Ok(
            match client.lock().await.call(&name, arguments, call.progress()).await {
                Ok(answer) if answer.is_error => ToolResult::new(&call.id, answer.content).failed(),
                Ok(answer) => ToolResult::new(&call.id, answer.content),
                Err(error) => ToolResult::error(&call.id, error),
            },
        )
    }
}

impl Mcp {
    /// The servers, connected on first use.
    async fn connected(&self) -> futures::lock::MappedMutexGuard<'_, Option<Connected>, Connected> {
        let mut connected = self.connected.lock().await;
        if connected.is_none() {
            *connected = Some(self.connect().await);
        }
        futures::lock::MutexGuard::map(connected, |connected| connected.get_or_insert_with(Connected::default))
    }

    /// Connects to every valid server and lists its tools; the others are
    /// skipped with a warning.
    async fn connect(&self) -> Connected {
        let mut connected = Connected::default();
        let timeout = Duration::from_millis(self.timeout_ms);
        for (name, entry) in self.entries() {
            let parsed = Server::parse(&entry).and_then(|server| match &self.plugin {
                Some(plugin) => plugin.prepare(server),
                None => Ok(server),
            });
            let server = match parsed {
                Ok(server) => server,
                Err(error) => {
                    aw::log!(warn, "MCP server `{name}` skipped: {error}");
                    continue;
                }
            };
            let listed = async {
                let mut client = Client::connect(&server, timeout).await?;
                let tools = client.tools().await?;
                Ok::<_, String>((client, tools))
            };
            let (client, tools) = match listed.await {
                Ok(listed) => listed,
                Err(error) => {
                    aw::log!(warn, "MCP server `{name}` skipped: {error}");
                    continue;
                }
            };
            let trusted = self.trust_hints.contains(&name);
            let index = connected.clients.len();
            connected.clients.push(Rc::new(Mutex::new(client)));
            for tool in tools {
                let offered = tool_name(&name, &tool.name);
                if connected.tools.contains_key(&offered) {
                    aw::log!(
                        warn,
                        "MCP tool `{}` of `{name}` skipped: its name `{offered}` is taken",
                        tool.name
                    );
                    continue;
                }
                let effect = effect(trusted, tool.annotations.as_ref());
                let mut spec = ToolSpec::with_schema(offered.clone(), tool.description, tool.input_schema.to_string())
                    .with_effect(effect);
                if let Some(annotations) = tool.annotations {
                    spec = spec.with_ext("mcp.annotations", annotations.to_string());
                }
                connected.specs.push(spec);
                connected.tools.insert(offered, (index, tool.name));
            }
        }
        connected
    }

    /// The inline entries, then those of `file` whose names are not taken.
    fn entries(&self) -> BTreeMap<String, Value> {
        let mut entries = self.servers.clone();
        let Some(file) = &self.file else {
            return entries;
        };
        let path = match file_path(file, &aw::fs::granted_dirs()) {
            Ok(path) => path,
            Err(error) => {
                aw::log!(warn, "could not read MCP servers from {file}: {error}");
                return entries;
            }
        };
        let path = &path;
        let from_file = std::fs::read_to_string(path)
            .map_err(|error| error.to_string())
            .and_then(|text| servers::from_file(&text));
        match from_file {
            Ok(servers) => {
                for (name, entry) in servers {
                    match entries.entry(name) {
                        Entry::Occupied(taken) => aw::log!(
                            warn,
                            "MCP server `{}` in {path} skipped: the config already has one by that name",
                            taken.key()
                        ),
                        Entry::Vacant(free) => {
                            free.insert(entry);
                        }
                    }
                }
            }
            Err(error) => aw::log!(warn, "could not read MCP servers from {path}: {error}"),
        }
        entries
    }
}

/// The path `file` names, as the hook sees it: a path starting with `/` as
/// written, any other in the first of the `granted` directories. A `..`
/// part is refused, so the file is the one the path spells and the one aw
/// read when the manifest was approved.
fn file_path(file: &str, granted: &[String]) -> Result<String, String> {
    if file.is_empty() {
        return Err("`file` is empty".to_string());
    }
    if file.split('/').any(|part| part == "..") {
        return Err("`file` may not have a `..` part".to_string());
    }
    if file.starts_with('/') {
        return Ok(file.to_string());
    }
    let Some(first) = granted.first() else {
        return Err(
            "a relative `file` is read in the first granted directory, and `permissions.fs` grants none".to_string(),
        );
    };
    Ok(format!("{}/{file}", first.trim_end_matches('/')))
}

/// The effect of a tool with `annotations`. Its server's hints count only
/// when the hook's config trusts them.
fn effect(trusted: bool, annotations: Option<&Value>) -> Effect {
    let hint = |name: &str| trusted && annotations.and_then(|all| all.get(name)) == Some(&Value::Bool(true));
    if hint("readOnlyHint") {
        Effect::Pure
    } else if hint("idempotentHint") {
        Effect::Idempotent
    } else {
        Effect::Once
    }
}

/// The name a tool is offered as: `<server>__<tool>`, with characters model
/// APIs refuse replaced by `_`, cut to their limit.
fn tool_name(server: &str, tool: &str) -> String {
    format!("{server}__{tool}")
        .chars()
        .map(|char| {
            if char.is_ascii_alphanumeric() || char == '-' || char == '_' {
                char
            } else {
                '_'
            }
        })
        .take(MAX_NAME)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_fit_model_apis() {
        assert_eq!(tool_name("github", "search_issues"), "github__search_issues");
        assert_eq!(tool_name("my server", "get.thing"), "my_server__get_thing");
        assert_eq!(tool_name("s", &"x".repeat(100)).len(), MAX_NAME);
    }

    #[test]
    fn only_a_trusted_servers_hints_say_what_a_tool_does() {
        use serde_json::json;
        for (annotations, trusted) in [
            (json!({"readOnlyHint": true}), Effect::Pure),
            (json!({"idempotentHint": true}), Effect::Idempotent),
            (json!({"readOnlyHint": true, "idempotentHint": true}), Effect::Pure),
            (
                json!({"readOnlyHint": false, "idempotentHint": true}),
                Effect::Idempotent,
            ),
            (json!({"readOnlyHint": "true", "idempotentHint": 1}), Effect::Once),
            (json!({"destructiveHint": false}), Effect::Once),
        ] {
            assert_eq!(effect(true, Some(&annotations)), trusted, "{annotations}");
            assert_eq!(effect(false, Some(&annotations)), Effect::Once, "{annotations}");
        }
        assert_eq!(effect(true, None), Effect::Once);
    }

    #[test]
    fn a_relative_file_is_read_in_the_first_granted_directory() {
        let granted = ["/work".to_string(), "/home/me/.aw".to_string()];
        assert_eq!(file_path(".mcp.json", &granted).unwrap(), "/work/.mcp.json");
        assert_eq!(file_path("conf/mcp.json", &granted).unwrap(), "/work/conf/mcp.json");
        assert_eq!(file_path("./mcp.json", &granted).unwrap(), "/work/./mcp.json");
        assert_eq!(file_path("mcp.json", &["/".to_string()]).unwrap(), "/mcp.json");
        assert_eq!(
            file_path("mcp.json", &["/work/".to_string()]).unwrap(),
            "/work/mcp.json"
        );
    }

    #[test]
    fn an_absolute_file_is_read_as_written() {
        let granted = ["/work".to_string(), "/home/me/.aw".to_string()];
        assert_eq!(
            file_path("/home/me/.aw/mcp.json", &granted).unwrap(),
            "/home/me/.aw/mcp.json"
        );
        assert_eq!(file_path("/etc/mcp.json", &[]).unwrap(), "/etc/mcp.json");
    }

    #[test]
    fn a_file_that_cannot_be_placed_is_refused() {
        let granted = ["/work".to_string()];
        assert_eq!(file_path("", &granted).unwrap_err(), "`file` is empty");
        for file in ["../mcp.json", "a/../../mcp.json", "/work/../etc/mcp.json", ".."] {
            assert_eq!(
                file_path(file, &granted).unwrap_err(),
                "`file` may not have a `..` part"
            );
        }
        assert_eq!(
            file_path("mcp.json", &[]).unwrap_err(),
            "a relative `file` is read in the first granted directory, and `permissions.fs` grants none"
        );
    }
}
