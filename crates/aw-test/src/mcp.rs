//! Fake MCP servers: one on loopback speaking streamable HTTP, and the
//! `fake-mcp-stdio` program speaking stdio. Both offer the tools `echo`
//! (answers its `text`, and hints that it only reads) and `fail` (answers an
//! error, and hints that it is idempotent), one per page.

// The fake fails the test that misuses it.
#![allow(clippy::unwrap_used)]

use std::io::BufReader;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::loopback::{Request, read_request, respond, serve};

/// The session id the HTTP fake hands out.
pub const SESSION: &str = "fake-session";

/// The fake's answer to a JSON-RPC message; `None` for a notification.
pub fn answer(message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake", "version": "1.0.0"},
        }),
        "tools/list" if message["params"]["cursor"].is_null() => json!({
            "tools": [{"name": "echo", "description": "Echoes text.", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}, "annotations": {"readOnlyHint": true}}],
            "nextCursor": "2",
        }),
        "tools/list" => json!({
            "tools": [{"name": "fail", "description": "Always fails.", "inputSchema": {"type": "object"}, "annotations": {"idempotentHint": true}}],
        }),
        "tools/call" => match message["params"]["name"].as_str() {
            Some("echo") => json!({"content": [{"type": "text", "text": message["params"]["arguments"]["text"]}]}),
            _ => {
                json!({"content": [{"type": "text", "text": "it failed"}, {"type": "image", "mimeType": "image/png", "data": "AQI="}], "isError": true})
            }
        },
        method => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("no method {method}")}}),
            );
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// A fake MCP server on loopback, speaking streamable HTTP at `/mcp`:
/// JSON answers, except tool calls, which come as an event stream.
pub struct FakeMcp {
    address: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeMcp {
    /// Starts the server.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        serve(listener, move |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let Some(request) = read_request(&mut reader) else {
                return;
            };
            recorded.lock().unwrap().push(request.clone());
            let mut stream = stream;
            let session = [("mcp-session-id", SESSION)];
            let _ = match answer(&request.body) {
                None => respond(&mut stream, 202, "text/plain", &[], ""),
                Some(reply) if request.body["method"] == "tools/call" => {
                    let body = format!("event: message\ndata: {reply}\n\n");
                    respond(&mut stream, 200, "text/event-stream", &session, &body)
                }
                Some(reply) => respond(&mut stream, 200, "application/json", &session, &reply.to_string()),
            };
        });
        Self { address, requests }
    }

    /// `127.0.0.1:<port>`, for the hook's `http` permission.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// `http://127.0.0.1:<port>/mcp`, for the server's `url`.
    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.address)
    }

    /// The requests received so far.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}
