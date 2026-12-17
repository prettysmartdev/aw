//! An MCP client session over stdio or streamable HTTP: JSON-RPC requests,
//! the initialize handshake, and the tools a server offers.

use std::collections::BTreeMap;
use std::time::Duration;

use aw::http;
use aw::process::{Child, Command, Pipe, Stdin};
use aw::{Blob, Progress, ResultPart};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::FutureExt;
use futures::future::{Either, select};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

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
    /// The server's hints about the tool, such as `readOnlyHint`.
    pub annotations: Option<Value>,
}

/// What a tool call answered: its content, and whether it failed.
pub struct Answer {
    pub content: Vec<ResultPart>,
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
        client.request("initialize", params, None).await?;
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
            let page = self.request("tools/list", params, None).await?;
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
                    annotations: tool.get("annotations").filter(|value| value.is_object()).cloned(),
                });
            }
            match page["nextCursor"].as_str() {
                Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
                _ => return Ok(tools),
            }
        }
    }

    /// Calls tool `name` with `arguments`.
    pub async fn call(&mut self, name: &str, arguments: Value, progress: Progress) -> Result<Answer, String> {
        let mut report = |update: ProgressReport| {
            if let Some(status) = update.status {
                progress.status(status);
            }
            if let Some(done) = update.done {
                progress.done(done);
            }
        };
        let result = self
            .request(
                "tools/call",
                json!({"name": name, "arguments": arguments}),
                Some(&mut report),
            )
            .await?;
        Ok(answer(&result))
    }

    /// Sends a request and waits for its result, at most the timeout.
    async fn request(
        &mut self,
        method: &str,
        params: Value,
        progress: Option<&mut dyn FnMut(ProgressReport)>,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or("the server session ran out of request ids")?;
        let message = request_message(id, method, params, progress.is_some());
        let timeout = self.timeout;
        let exchange = self.exchange(message, Exchange { id, progress }).boxed_local();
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
    async fn exchange(&mut self, message: Value, mut exchange: Exchange<'_>) -> Result<Value, String> {
        match &mut self.transport {
            Transport::Stdio { stdin, stdout, .. } => {
                write_line(stdin, &message).await?;
                loop {
                    let line = stdout
                        .line()
                        .await
                        .ok_or_else(|| "the server closed its output".to_string())?;
                    match exchange.read(&line) {
                        Some(Incoming::Response(message)) => return Ok(message),
                        Some(Incoming::Request(message)) => {
                            if let Some(reply) = reply_to(&message) {
                                write_line(stdin, &reply).await?;
                            }
                        }
                        None => {}
                    }
                }
            }
            Transport::Http { server, session } => post(server, session, &message, Some(exchange))
                .await?
                .ok_or_else(|| "the server sent no response".to_string()),
        }
    }
}

fn request_message(id: u64, method: &str, mut params: Value, wants_progress: bool) -> Value {
    if wants_progress && let Some(params) = params.as_object_mut() {
        params.insert("_meta".into(), json!({"progressToken": id}));
    }
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

struct Exchange<'a> {
    id: u64,
    progress: Option<&'a mut dyn FnMut(ProgressReport)>,
}

enum Incoming {
    Request(Value),
    Response(Value),
}

impl Exchange<'_> {
    /// Reads a stdio line or SSE message. Each transport stops reading this
    /// exchange at the first matching response.
    fn read(&mut self, text: &str) -> Option<Incoming> {
        // Keep the fields raw so an out-of-range number in a notification
        // cannot invalidate its other fields.
        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(text).ok()?;
        let id = fields.get("id");
        if let Some(method) = fields.get("method") {
            if id.is_some() {
                return serde_json::from_str(text).ok().map(Incoming::Request);
            }
            if let Some(sink) = &mut self.progress
                && serde_json::from_str::<String>(method.get()).ok().as_deref() == Some("notifications/progress")
                && let Some(params) = fields.get("params")
                && let Some(report) = progress_report(params, self.id)
            {
                sink(report);
            }
        } else if id.and_then(|id| serde_json::from_str::<u64>(id.get()).ok()) == Some(self.id) {
            return serde_json::from_str(text).ok().map(Incoming::Response);
        }
        None
    }
}

#[derive(Debug, PartialEq)]
struct ProgressReport {
    status: Option<String>,
    done: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProgressParams<'a> {
    progress_token: u64,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    progress: Option<&'a RawValue>,
    #[serde(borrow)]
    total: Option<&'a RawValue>,
}

fn progress_report(params: &RawValue, token: u64) -> Option<ProgressReport> {
    let params: ProgressParams<'_> = serde_json::from_str(params.get()).ok()?;
    if params.progress_token != token {
        return None;
    }
    let finite = |raw: Option<&RawValue>| {
        serde_json::from_str::<f64>(raw?.get())
            .ok()
            .filter(|number| number.is_finite())
    };
    let progress = finite(params.progress);
    let total = finite(params.total);
    let status = params
        .message
        .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        .map(|message| {
            message
                .chars()
                .take_while(|ch| !matches!(ch, '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}'))
                .filter(|ch| !ch.is_control())
                .take(200)
                .collect::<String>()
        })
        .filter(|message| !message.is_empty())
        .or_else(|| {
            progress.map(|progress| match total {
                Some(total) => format!("{progress}/{total}"),
                None => progress.to_string(),
            })
        });
    let done = total
        .filter(|total| *total > 0.0)
        .zip(progress)
        .map(|(total, progress)| progress / total)
        .filter(|done| done.is_finite());
    Some(ProgressReport { status, done }).filter(|report| report.status.is_some() || report.done.is_some())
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

/// The answer in a `tools/call` result: text, images and audio as parts,
/// and structured content as text when there is no other content.
fn answer(result: &Value) -> Answer {
    let mut content: Vec<ResultPart> = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(part)
        .collect();
    if content.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        content.push(ResultPart::Text(structured.to_string()));
    }
    Answer {
        content,
        is_error: result["isError"].as_bool().unwrap_or(false),
    }
}

/// One content item of a tool result.
fn part(item: &Value) -> Option<ResultPart> {
    let text = |value: &Value| value.as_str().map(str::to_string);
    match item["type"].as_str()? {
        "text" => text(&item["text"]).map(ResultPart::Text),
        "image" | "audio" => Some(blob(&item["mimeType"], &item["data"], item["type"].as_str()?)),
        "resource" => {
            let resource = &item["resource"];
            match (text(&resource["text"]), resource.get("blob")) {
                (Some(text), _) => Some(ResultPart::Text(text)),
                (None, Some(data)) => Some(blob(&resource["mimeType"], data, "resource")),
                (None, None) => Some(ResultPart::Text("[resource]".to_string())),
            }
        }
        kind => Some(ResultPart::Text(format!("[{kind}]"))),
    }
}

/// A base64 blob, or a placeholder naming `kind` when its data is not valid.
fn blob(mime: &Value, data: &Value, kind: &str) -> ResultPart {
    let decoded = data.as_str().and_then(|data| STANDARD.decode(data).ok());
    match (mime.as_str(), decoded) {
        (Some(mime), Some(data)) => ResultPart::Blob(Blob::new(mime, data)),
        _ => ResultPart::Text(format!("[{kind} with invalid data]")),
    }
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
    exchange: Option<Exchange<'_>>,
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
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/event-stream"));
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
    let Some(mut exchange) = exchange else {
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
        if let Some(Incoming::Response(message)) = exchange.read(&event.data) {
            return Ok(Some(message));
        }
    }
    Err("the server's event stream ended without a response".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_use_the_request_counter_as_a_progress_token() {
        let params = json!({"name": "echo", "arguments": {"_meta": {"progressToken": "tool argument"}}});
        for id in [3, 4] {
            let call = request_message(id, "tools/call", params.clone(), true);
            assert_eq!(call["params"]["_meta"]["progressToken"], id);
            assert_eq!(call["params"]["arguments"], params["arguments"]);
        }
        assert!(
            request_message(2, "tools/list", json!({}), false)["params"]
                .get("_meta")
                .is_none()
        );
    }

    #[test]
    fn scripted_stdio_and_sse_messages_report_only_the_active_calls_progress() {
        let response = r#"{"jsonrpc":"2.0","id":3,"result":{"content":[]}}"#;
        let late =
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":3,"message":"late"}}"#;
        let next_response = r#"{"jsonrpc":"2.0","id":4,"result":{"content":[]}}"#;
        let script = [
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":99,"progress":1}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"3","progress":1}}"#.into(),
            json!({"jsonrpc":"2.0","method":"notifications/progress","params":{
                "progressToken":3, "message":format!("{}\rhidden", "é".repeat(205)), "progress":1,"total":4
            }}).to_string(),
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":3,"message":{},"progress":2,"total":4}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":3,"message":"first\rsecond","progress":1e999,"total":4}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":3,"progress":1e308,"total":1e-308}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":3,"message":42,"progress":1e999}}"#.into(),
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":42}"#.into(),
            response.into(),
            late.into(),
            next_response.into(),
        ];
        let sse = script
            .iter()
            .map(|message| format!("event: message\ndata: {message}\n\n"))
            .collect::<String>();
        let events = aw::sse::Parser::default().feed(sse.as_bytes());
        for messages in [script.to_vec(), events.into_iter().map(|event| event.data).collect()] {
            let mut reports = Vec::new();
            let mut sink = |report| reports.push(report);
            let mut messages = messages.iter();
            for id in [3, 4] {
                let mut exchange = Exchange {
                    id,
                    progress: Some(&mut sink),
                };
                let reply = messages
                    .find_map(|message| match exchange.read(message) {
                        Some(Incoming::Response(response)) => Some(response),
                        _ => None,
                    })
                    .unwrap();
                assert_eq!(reply["id"], id);
            }
            assert_eq!(
                reports,
                [
                    ProgressReport {
                        status: Some("é".repeat(200)),
                        done: Some(0.25)
                    },
                    ProgressReport {
                        status: Some("2/4".into()),
                        done: Some(0.5)
                    },
                    ProgressReport {
                        status: Some("first".into()),
                        done: None
                    },
                    ProgressReport {
                        status: Some(format!("{}/{}", 1e308_f64, 1e-308_f64)),
                        done: None
                    },
                ]
            );
        }
    }

    #[test]
    fn images_become_blob_parts() {
        let result = json!({"content": [
            {"type": "text", "text": "a chart"},
            {"type": "image", "mimeType": "image/png", "data": "AQI="},
            {"type": "image", "mimeType": "image/png", "data": "not base64!"},
            {"type": "resource_link", "uri": "file:///a"},
        ]});
        let answer = answer(&result);
        assert_eq!(
            answer.content,
            vec![
                ResultPart::Text("a chart".into()),
                ResultPart::Blob(Blob::new("image/png", vec![1, 2])),
                ResultPart::Text("[image with invalid data]".into()),
                ResultPart::Text("[resource_link]".into()),
            ]
        );
        assert!(!answer.is_error);
    }

    #[test]
    fn structured_content_is_text_when_there_is_nothing_else() {
        let answer = answer(&json!({"structuredContent": {"n": 1}, "isError": true}));
        assert_eq!(answer.content, vec![ResultPart::Text(r#"{"n":1}"#.into())]);
        assert!(answer.is_error);
    }
}
