//! A loopback HTTP server answering each request with the next scripted
//! [`Reply`]: what the fake model APIs share.

// The fakes fail the test that misuses them.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// What a fake answers one request with.
#[derive(Clone, Debug)]
pub enum Reply {
    /// `200` with this `text/event-stream` body.
    Stream(String),
    /// This status with this JSON body.
    Status(u16, String),
    /// `200` with the start of this stream, then nothing until the fake is
    /// dropped: a model that is still thinking.
    Stall(String),
    /// This reply, after waiting this long: a slow model.
    Delayed(Duration, Box<Reply>),
}

impl Reply {
    /// The stream in `crates/aw-test/fixtures/anthropic/<name>.sse`.
    pub fn fixture(name: &str) -> Self {
        Self::Stream(read_fixture("anthropic", name))
    }

    /// The stream in `crates/aw-test/fixtures/openai/<name>.sse`.
    pub fn openai_fixture(name: &str) -> Self {
        Self::Stream(read_fixture("openai", name))
    }

    /// The first `events` events of Anthropic fixture `name`, then a stall.
    pub fn stall_after(name: &str, events: usize) -> Self {
        let text = read_fixture("anthropic", name);
        let start: Vec<&str> = text.split("\n\n").take(events).collect();
        Self::Stall(format!("{}\n\n", start.join("\n\n")))
    }

    /// This reply, sent after `delay`.
    pub fn after(self, delay: Duration) -> Self {
        Self::Delayed(delay, Box::new(self))
    }

    /// An Anthropic stream calling `write_file` to write `content` to
    /// `path`, as the default tools hook takes it.
    pub fn write_file(path: &str, content: &str) -> Self {
        Self::tool_use("write_file", serde_json::json!({"path": path, "content": content}))
    }

    /// An Anthropic stream calling tool `name` with `input`.
    pub fn tool_use(name: &str, input: serde_json::Value) -> Self {
        Self::tool_uses([(name, input)])
    }

    /// An Anthropic stream calling each tool of `calls` with its input, in
    /// one message, with the ids `toolu_09`, `toolu_10`, …
    pub fn tool_uses<'a>(calls: impl IntoIterator<Item = (&'a str, serde_json::Value)>) -> Self {
        let event = |data: serde_json::Value| format!("event: {}\ndata: {data}\n\n", data["type"].as_str().unwrap());
        let mut events = vec![
            serde_json::json!({"type": "message_start", "message": {"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": [], "stop_reason": null, "usage": {"input_tokens": 120, "output_tokens": 1}}}),
        ];
        for (index, (name, input)) in calls.into_iter().enumerate() {
            let id = format!("toolu_{:02}", index + 9);
            events.extend([
                serde_json::json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
                serde_json::json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
                serde_json::json!({"type": "content_block_stop", "index": index}),
            ]);
        }
        events.extend([
            serde_json::json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 42}}),
            serde_json::json!({"type": "message_stop"}),
        ]);
        Self::Stream(events.into_iter().map(event).collect())
    }

    /// An API error, as Anthropic sends it.
    pub fn error(status: u16, kind: &str, message: &str) -> Self {
        Self::Status(
            status,
            serde_json::json!({"type": "error", "error": {"type": kind, "message": message}}).to_string(),
        )
    }

    /// An API error, as OpenAI sends it.
    pub fn openai_error(status: u16, code: &str, message: &str) -> Self {
        Self::Status(
            status,
            serde_json::json!({"error": {"message": message, "type": "invalid_request_error", "code": code}})
                .to_string(),
        )
    }
}

fn read_fixture(api: &str, name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(api)
        .join(format!("{name}.sse"));
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// One request a fake received.
#[derive(Clone, Debug)]
pub struct Request {
    /// The method, e.g. `POST`.
    pub method: String,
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
}

/// A loopback server answering each request with the next [`Reply`], and
/// with `exhausted` once they run out. Requests for the model list (a path
/// ending in `/models`) are answered apart, with the `models` reply, so a
/// hook that lists models takes no reply meant for a completion.
pub(crate) struct Loopback {
    address: String,
    requests: Arc<Mutex<Vec<Request>>>,
    models: Arc<Mutex<Reply>>,
    model_requests: Arc<Mutex<Vec<Request>>>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    /// Dropping it releases stalled replies.
    _release: Sender<()>,
}

impl Loopback {
    pub(crate) fn start(replies: impl IntoIterator<Item = Reply>, exhausted: Reply, models: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let models = Arc::new(Mutex::new(models));
        let model_requests = Arc::new(Mutex::new(Vec::new()));
        let (release, released) = mpsc::channel();
        let replies = Arc::new(Mutex::new(replies.into_iter().collect()));
        let server = Server {
            replies: Arc::clone(&replies),
            exhausted,
            requests: requests.clone(),
            models: models.clone(),
            model_requests: model_requests.clone(),
            released: Mutex::new(released),
        };
        serve(listener, move |stream| server.serve(stream));
        Self {
            address,
            requests,
            models,
            model_requests,
            replies,
            _release: release,
        }
    }

    pub(crate) fn set_models(&self, reply: Reply) {
        *self.models.lock().unwrap() = reply;
    }

    pub(crate) fn model_requests(&self) -> Vec<Request> {
        self.model_requests.lock().unwrap().clone()
    }

    pub(crate) fn push(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }

    pub(crate) fn address(&self) -> &str {
        &self.address
    }

    pub(crate) fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

/// Answers each connection to `listener` with `handle`, on its own thread.
pub(crate) fn serve(listener: TcpListener, handle: impl Fn(TcpStream) + Send + Sync + 'static) {
    thread::spawn(move || {
        let handle = Arc::new(handle);
        for stream in listener.incoming().flatten() {
            let handle = handle.clone();
            thread::spawn(move || handle(stream));
        }
    });
}

struct Server {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    exhausted: Reply,
    requests: Arc<Mutex<Vec<Request>>>,
    models: Arc<Mutex<Reply>>,
    model_requests: Arc<Mutex<Vec<Request>>>,
    released: Mutex<Receiver<()>>,
}

impl Server {
    fn serve(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let Some(request) = read_request(&mut reader) else {
            return;
        };
        let lists_models = request.path.split('?').next().unwrap_or_default().ends_with("/models");
        let reply = if lists_models {
            self.model_requests.lock().unwrap().push(request);
            self.models.lock().unwrap().clone()
        } else {
            self.requests.lock().unwrap().push(request);
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| self.exhausted.clone())
        };
        let mut stream = stream;
        let mut reply = reply;
        while let Reply::Delayed(delay, inner) = reply {
            thread::sleep(delay);
            reply = *inner;
        }
        let _ = match reply {
            Reply::Stream(body) => respond(&mut stream, 200, "text/event-stream", &[], &body),
            Reply::Status(status, body) => respond(&mut stream, status, "application/json", &[], &body),
            Reply::Stall(start) => {
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                let _ = stream.write_all(format!("{head}{start}").as_bytes());
                let _ = stream.flush();
                let _ = self.released.lock().unwrap().recv_timeout(Duration::from_secs(60));
                Ok(())
            }
            Reply::Delayed(..) => Ok(()),
        };
    }
}

/// Reads one request; `None` if the connection closed first.
pub(crate) fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    read_request_and_bytes(reader).map(|(request, _)| request)
}

/// Reads one request, and the bytes of its body as they came.
pub(crate) fn read_request_and_bytes(reader: &mut BufReader<TcpStream>) -> Option<(Request, Vec<u8>)> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace().map(str::to_string);
    let (method, path) = (words.next()?, words.next()?);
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
    let request = Request {
        method,
        path,
        headers,
        body: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    };
    Some((request, body))
}

/// Writes a whole response and closes the connection.
pub(crate) fn respond(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> std::io::Result<()> {
    let extra: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}
