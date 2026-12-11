//! An MCP client session over stdio or streamable HTTP: JSON-RPC requests,
//! the initialize handshake, and the tools a server offers.

use std::time::Duration;

use aw::http;
use aw::process::{Child, Command, Pipe, Stdin};
use futures::FutureExt;
use futures::future::{Either, select};
use serde_json::{Value, json};

use crate::servers::{Http, Server, Stdio};

/// The protocol revision this client speaks.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// An initialised session with one server.
pub struct Client {
    transport: Transport,
    next_id: u64,
    timeout: Duration,
}

enum Transport {
    Stdio {
        // Kept so the server runs as long as the session.
        _child: Child,
        stdin: Stdin,
        stdout: Pipe,
    },
    Http {
        server: Http,
        session: Option<String>,
    },
}

/// A tool as the server describes it.
pub struct Tool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// What a tool call answered: its text, and whether it failed.
pub struct Answer {
    pub text: String,
    pub is_error: bool,
}

impl Client {
    /// Starts or connects to `server` and completes the handshake.
    pub async fn connect(server: &Server, timeout: Duration) -> Result<Self, String> {
        let transport = match server {
            Server::Stdio(stdio) => start(stdio)?,
            Server::Http(server) => Transport::Http {
                server: server.clone(),
                session: None,
            },
        };
        let mut client = Self {
            transport,
            next_id: 1,
            timeout,
        };
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "aw", "version": env!("CARGO_PKG_VERSION")},
        });
        client.request("initialize", params).await?;
        client.notify("notifications/initialized").await?;
        Ok(client)
    }

    /// Every tool the server offers, following pages.
    pub async fn tools(&mut self) -> Result<Vec<Tool>, String> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let page = self.request("tools/list", params).await?;
            for tool in page["tools"].as_array().into_iter().flatten() {
                let Some(name) = tool["name"].as_str() else {
                    continue;
                };
                tools.push(Tool {
                    name: name.to_string(),
                    description: tool["description"].as_str().unwrap_or_default().to_string(),
                    input_schema: tool
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                });
            }
            match page["nextCursor"].as_str() {
                Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
                _ => return Ok(tools),
            }
        }
    }

    /// Calls tool `name` with `arguments`.
    pub async fn call(&mut self, name: &str, arguments: Value) -> Result<Answer, String> {
        let result = self
            .request("tools/call", json!({"name": name, "arguments": arguments}))
            .await?;
        let text = result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| match item["type"].as_str() {
                Some("text") => item["text"].as_str().unwrap_or_default().to_string(),
                Some("resource") => item["resource"]["text"]
                    .as_str()
                    .map_or_else(|| "[resource]".to_string(), str::to_string),
                Some(kind) => format!("[{kind}]"),
                None => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = match (text.is_empty(), result.get("structuredContent")) {
            (true, Some(structured)) => structured.to_string(),
            _ => text,
        };
        Ok(Answer {
            text,
            is_error: result["isError"].as_bool().unwrap_or(false),
        })
    }

    /// Sends a request and waits for its result, at most the timeout.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let timeout = self.timeout;
        let exchange = self.exchange(message, id).boxed_local();
        let response = match select(exchange, aw::sleep(timeout).boxed_local()).await {
            Either::Left((response, _)) => response?,
            Either::Right(_) => return Err(format!("`{method}` got no answer in {}s", timeout.as_secs())),
        };
        if let Some(error) = response.get("error") {
            let message = error["message"].as_str().unwrap_or("unknown error");
            return Err(format!("`{method}` failed: {message}"));
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Sends a notification.
    async fn notify(&mut self, method: &str) -> Result<(), String> {
        let message = json!({"jsonrpc": "2.0", "method": method});
        match &mut self.transport {
            Transport::Stdio { stdin, .. } => write_line(stdin, &message).await,
            Transport::Http { server, session } => post(server, session, &message, None).await.map(drop),
        }
    }

    /// Sends `message` and returns the response with `id`.
    async fn exchange(&mut self, message: Value, id: u64) -> Result<Value, String> {
        match &mut self.transport {
            Transport::Stdio { stdin, stdout, .. } => {
                write_line(stdin, &message).await?;
                loop {
                    let line = stdout
                        .line()
                        .await
                        .ok_or_else(|| "the server closed its output".to_string())?;
                    let Ok(incoming) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if incoming.get("method").is_some() {
                        if let Some(reply) = reply_to(&incoming) {
                            write_line(stdin, &reply).await?;
                        }
                    } else if incoming["id"].as_u64() == Some(id) {
                        return Ok(incoming);
                    }
                }
            }
            Transport::Http { server, session } => post(server, session, &message, Some(id))
                .await?
                .ok_or_else(|| "the server sent no response".to_string()),
        }
    }
}

/// Starts a stdio server; its error output goes to the log.
fn start(stdio: &Stdio) -> Result<Transport, String> {
    let mut command = Command::new(&stdio.command).args(&stdio.args);
    for (name, value) in &stdio.env {
        command = command.env(name, value.expose());
    }
    if let Some(cwd) = &stdio.cwd {
        command = command.cwd(cwd);
    }
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("the server's input and output are not available".to_string());
    };
    if let Some(mut stderr) = child.stderr.take() {
        let command = stdio.command.clone();
        aw::spawn(async move {
            while let Some(line) = stderr.line().await {
                aw::log!(debug, "{command}: {line}");
            }
        });
    }
    Ok(Transport::Stdio {
        _child: child,
        stdin,
        stdout,
    })
}

/// The answer to a request from the server: `ping` is answered, anything
/// else is not supported. Notifications get none.
fn reply_to(request: &Value) -> Option<Value> {
    let id = request.get("id")?;
    Some(match request["method"].as_str() {
        Some("ping") => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        _ => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "aw does not support this request"}})
        }
    })
}

async fn write_line(stdin: &mut Stdin, message: &Value) -> Result<(), String> {
    let mut line = message.to_string();
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|_| "the server closed its input".to_string())
}

/// POSTs `message`, and returns the response with `id`, read from a JSON
/// body or an event stream.
async fn post(
    server: &Http,
    session: &mut Option<String>,
    message: &Value,
    id: Option<u64>,
) -> Result<Option<Value>, String> {
    let mut request = http::Request::post(&server.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL_VERSION);
    if let Some(session) = session.as_deref() {
        request = request.header("mcp-session-id", session);
    }
    for (name, value) in &server.headers {
        request = request.header(name, value.expose());
    }
    let response = request
        .body(message.to_string().into_bytes())
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if let Some(id) = response.header("mcp-session-id") {
        *session = Some(id.to_string());
    }
    let status = response.status();
    let streamed = response
        .header("content-type")
        .is_some_and(|kind| kind.starts_with("text/event-stream"));
    match status {
        200 => {}
        202 => return Ok(None),
        401 | 403 => {
            return Err(format!(
                "the server refused the request (HTTP {status}); check the entry's `headers`"
            ));
        }
        404 if session.is_some() => return Err("the server ended the session".to_string()),
        _ => return Err(format!("the server answered HTTP {status}")),
    }
    let Some(id) = id else {
        return Ok(None);
    };
    let body = response.into_body();
    if !streamed {
        let text = body.text().await.map_err(|error| error.to_string())?;
        return serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| format!("the server sent invalid JSON: {error}"));
    }
    let mut events = body.events();
    while let Some(event) = events.next().await.map_err(|error| error.to_string())? {
        if let Ok(incoming) = serde_json::from_str::<Value>(&event.data)
            && incoming.get("method").is_none()
            && incoming["id"].as_u64() == Some(id)
        {
            return Ok(Some(incoming));
        }
    }
    Err("the server's event stream ended without a response".to_string())
}
