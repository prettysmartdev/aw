//! Server entries in the Agent Plugins `mcp.json` format.
//!
//! Each entry is a closed variant: `stdio` (`command`, `args`, `env`, `cwd`)
//! or `streamable-http` (`url`, `headers`). An entry without `type` is
//! `stdio` when it has a `command` and `streamable-http` when it has a
//! `url`. An entry that does not fit is invalid and skipped.

use std::collections::BTreeMap;

use aw::Secret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// How to reach one server.
#[derive(Debug, Clone, PartialEq)]
pub enum Server {
    /// A program aw starts, speaking newline-delimited JSON-RPC on its
    /// standard input and output.
    Stdio(Stdio),
    /// A server at a URL, speaking MCP's streamable HTTP transport.
    Http(Http),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stdio {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, Secret<String>>,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Http {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, Secret<String>>,
}

impl Server {
    /// The server an `mcp.json` entry describes, or why it is invalid.
    pub fn parse(entry: &Value) -> Result<Self, String> {
        let Value::Object(fields) = entry else {
            return Err("an entry must be a table".to_string());
        };
        let mut fields = fields.clone();
        let kind = match fields.remove("type") {
            Some(Value::String(kind)) => kind,
            Some(_) => return Err("`type` must be a string".to_string()),
            None if fields.contains_key("command") => "stdio".to_string(),
            None if fields.contains_key("url") => "streamable-http".to_string(),
            None => return Err("an entry needs a `command` or a `url`".to_string()),
        };
        let fields = Value::Object(fields);
        match kind.as_str() {
            "stdio" => Ok(Server::Stdio(decode(fields)?)),
            "streamable-http" | "http" => Ok(Server::Http(decode(fields)?)),
            "sse" => Err("the legacy `sse` transport is not supported; use `streamable-http`".to_string()),
            other => Err(format!("unknown type `{other}`; use `stdio` or `streamable-http`")),
        }
    }
}

fn decode<T: DeserializeOwned>(fields: Value) -> Result<T, String> {
    serde_json::from_value(fields).map_err(|error| error.to_string())
}

/// The `mcpServers` of an `mcp.json` file's text.
pub fn from_file(text: &str) -> Result<BTreeMap<String, Value>, String> {
    #[derive(Deserialize)]
    struct File {
        #[serde(rename = "mcpServers", default)]
        servers: BTreeMap<String, Value>,
    }
    serde_json::from_str::<File>(text)
        .map(|file| file.servers)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn entries_are_closed_variants() {
        let stdio = Server::parse(&json!({"type": "stdio", "command": "npx", "args": ["-y", "server"]})).unwrap();
        assert!(matches!(stdio, Server::Stdio(Stdio { ref command, .. }) if command == "npx"));
        let inferred = Server::parse(&json!({"url": "https://mcp.example.com/mcp"})).unwrap();
        assert!(matches!(inferred, Server::Http(_)));
        let errors = [
            json!({"type": "stdio", "command": "x", "shell": true}),
            json!({"type": "sse", "url": "https://x"}),
            json!({"type": "websocket", "url": "wss://x"}),
            json!({"args": []}),
            json!("npx server"),
        ]
        .map(|entry| Server::parse(&entry).unwrap_err());
        assert!(errors[0].contains("unknown field `shell`"), "{}", errors[0]);
        assert!(errors[1].contains("streamable-http"), "{}", errors[1]);
        assert!(errors[2].contains("unknown type `websocket`"), "{}", errors[2]);
    }

    #[test]
    fn files_hold_mcp_servers() {
        let servers = from_file(r#"{"$schema": "x", "mcpServers": {"a": {"command": "a"}}}"#).unwrap();
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["a"]);
        assert!(from_file("{").is_err());
    }
}
