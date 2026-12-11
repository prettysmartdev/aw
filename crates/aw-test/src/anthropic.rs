//! A fake Anthropic Messages API on loopback, answering from SSE fixtures.

// The fake fails the test that misuses it.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// What the fake answers one request with.
#[derive(Clone, Debug)]
pub enum Reply {
    /// `200` with this `text/event-stream` body.
    Stream(String),
    /// This status with this JSON body.
    Status(u16, String),
    /// `200` with the start of this stream, then nothing until the fake is
    /// dropped: a model that is still thinking.
    Stall(String),
}

impl Reply {
    /// The stream in `crates/aw-test/fixtures/anthropic/<name>.sse`.
    pub fn fixture(name: &str) -> Self {
        Self::Stream(read_fixture(&format!("{name}.sse")))
    }

    /// The first `events` events of fixture `name`, then a stall.
    pub fn stall_after(name: &str, events: usize) -> Self {
        let text = read_fixture(&format!("{name}.sse"));
        let start: Vec<&str> = text.split("\n\n").take(events).collect();
        Self::Stall(format!("{}\n\n", start.join("\n\n")))
    }

    /// An API error, as Anthropic sends it.
    pub fn error(status: u16, kind: &str, message: &str) -> Self {
        Self::Status(
            status,
            serde_json::json!({"type": "error", "error": {"type": kind, "message": message}}).to_string(),
        )
    }
}

fn read_fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/anthropic")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// One request the fake received.
#[derive(Clone, Debug)]
pub struct Request {
    /// The request path, e.g. `/v1/messages`.
    pub path: String,
    /// The headers, names lowercased.
    pub headers: Vec<(String, String)>,
    /// The JSON body.
    pub body: serde_json::Value,
}

impl Request {
    /// The value of header `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The conversation as one line per content block, `role: kind text`,
    /// for snapshots.
    pub fn transcript(&self) -> String {
        let mut lines = Vec::new();
        for block in self.body["system"].as_array().into_iter().flatten() {
            lines.push(format!("system: {}", block["text"].as_str().unwrap_or_default()));
        }
        for message in self.body["messages"].as_array().into_iter().flatten() {
            let role = message["role"].as_str().unwrap_or_default();
            for block in message["content"].as_array().into_iter().flatten() {
                lines.push(format!("{role}: {}", describe(block)));
            }
        }
        lines.join("\n")
    }
}

fn describe(block: &serde_json::Value) -> String {
    match block["type"].as_str().unwrap_or_default() {
        "text" => format!("text {:?}", block["text"].as_str().unwrap_or_default()),
        "thinking" => format!("thinking {:?}", block["thinking"].as_str().unwrap_or_default()),
        "tool_use" => format!(
            "tool_use {} {}",
            block["name"].as_str().unwrap_or_default(),
            block["input"]
        ),
        "tool_result" => {
            let error = if block["is_error"].as_bool() == Some(true) {
                " error"
            } else {
                ""
            };
            let text = match &block["content"] {
                serde_json::Value::String(text) => text.clone(),
                parts => parts
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str())
                    .collect(),
            };
            format!("tool_result{error} {text:?}")
        }
        other => other.to_string(),
    }
}

/// A loopback server answering each request with the next [`Reply`]. Once
/// the replies run out it answers `500`.
pub struct FakeAnthropic {
    address: String,
    requests: Arc<Mutex<Vec<Request>>>,
    /// Dropping it releases stalled replies.
    _release: Sender<()>,
}

impl FakeAnthropic {
    /// Starts a fake answering with `replies`, in order.
    pub fn start(replies: impl IntoIterator<Item = Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (release, released) = mpsc::channel();
        let server = Server {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: requests.clone(),
            released: Mutex::new(released),
        };
        thread::spawn(move || {
            let server = Arc::new(server);
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                thread::spawn(move || server.serve(stream));
            }
        });
        Self {
            address,
            requests,
            _release: release,
        }
    }

    /// `127.0.0.1:<port>`, for the hook's `http` permission.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// `http://127.0.0.1:<port>`, for the hook's `base_url`.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// The requests received so far.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

struct Server {
    replies: Mutex<VecDeque<Reply>>,
    requests: Arc<Mutex<Vec<Request>>>,
    released: Mutex<Receiver<()>>,
}

impl Server {
    fn serve(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let Some(request) = read_request(&mut reader) else {
            return;
        };
        self.requests.lock().unwrap().push(request);
        let reply = self.replies.lock().unwrap().pop_front();
        let mut stream = stream;
        let reply = reply.unwrap_or_else(|| Reply::error(500, "api_error", "the fake has no more replies"));
        let _ = match reply {
            Reply::Stream(body) => respond(&mut stream, 200, "text/event-stream", &body),
            Reply::Status(status, body) => respond(&mut stream, status, "application/json", &body),
            Reply::Stall(start) => {
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                let _ = stream.write_all(format!("{head}{start}").as_bytes());
                let _ = stream.flush();
                let _ = self.released.lock().unwrap().recv_timeout(Duration::from_secs(60));
                Ok(())
            }
        };
    }
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line.split_whitespace().nth(1)?.to_string();
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        headers.push((name.trim().to_lowercase(), value.trim().to_string()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        path,
        headers,
        body: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    })
}

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}
