//! A loopback journal service, for `aw-journal`: it keeps what it is given
//! and replays it, unless a test scripts another answer.

// The fake fails the test that misuses it.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::loopback::{read_request_and_bytes, respond, serve};

/// What a [`FakeJournal`] answers one request with.
#[derive(Clone, Debug)]
pub enum JournalAnswer {
    /// This status with this body.
    Status(u16, String),
    /// This answer, after waiting this long.
    After(Duration, Box<JournalAnswer>),
    /// Closes the connection without an answer.
    Hangup,
}

impl JournalAnswer {
    /// `begin`: the call may run.
    pub fn run() -> Self {
        Self::Status(200, json!({"action": "run"}).to_string())
    }

    /// `begin`: the call has this output.
    pub fn replay(output: Value) -> Self {
        Self::Status(200, json!({"action": "replay", "output": output}).to_string())
    }

    /// `begin`: nobody knows how the call ended.
    pub fn unknown() -> Self {
        Self::Status(200, json!({"action": "unknown"}).to_string())
    }

    /// `end`: the output is stored.
    pub fn stored() -> Self {
        Self::Status(204, String::new())
    }

    /// `history`: these messages.
    pub fn history(messages: Value) -> Self {
        Self::Status(200, json!({ "messages": messages }).to_string())
    }

    /// This status, with `error` as the reason.
    pub fn refused(status: u16, error: &str) -> Self {
        Self::Status(status, json!({"error": error}).to_string())
    }

    /// This answer, after `delay`.
    pub fn after(self, delay: Duration) -> Self {
        Self::After(delay, Box::new(self))
    }
}

/// One request a [`FakeJournal`] received.
#[derive(Clone, Debug)]
pub struct JournalRequest {
    /// `begin`, `end` or `history`.
    pub function: String,
    /// The `authorization` header.
    pub authorization: Option<String>,
    /// The body, null for `history`.
    pub body: Value,
    /// When it came.
    pub at: Instant,
}

impl JournalRequest {
    /// `begin model/1`: the function and the key, or `history`.
    pub fn line(&self) -> String {
        format!("{} {}", self.function, self.key()).trim_end().to_string()
    }

    /// The key of the call.
    pub fn key(&self) -> &str {
        self.body["key"].as_str().unwrap_or_default()
    }
}

type Script = dyn Fn(&JournalRequest) -> Option<JournalAnswer> + Send + Sync;

struct Service {
    script: Mutex<Arc<Script>>,
    requests: Mutex<Vec<JournalRequest>>,
    outputs: Mutex<HashMap<String, Value>>,
    history: Mutex<Value>,
}

/// A journal service on loopback. By itself it stores each output `end`
/// gives it, answers a `begin` it has an output for with that output, and
/// every other with `run`. The history is empty until
/// [`FakeJournal::set_history`]. A `begin` whose `input_sha256` is not the hash of
/// its `input` is refused with `400`.
///
/// ```no_run
/// use aw_test::{FakeJournal, JournalAnswer};
///
/// let journal = FakeJournal::start();
/// journal.script(|request| (request.key() == "model/2").then(|| JournalAnswer::refused(409, "not the same run")));
/// // … run a session whose hook has `url = journal.url()` …
/// assert_eq!(journal.lines(), ["begin model/1", "end model/1", "begin model/2"]);
/// ```
pub struct FakeJournal {
    address: String,
    service: Arc<Service>,
}

impl FakeJournal {
    /// Starts a service with nothing stored.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let service = Arc::new(Service {
            script: Mutex::new(Arc::new(|_: &JournalRequest| None)),
            requests: Mutex::default(),
            outputs: Mutex::default(),
            history: Mutex::new(json!([])),
        });
        let shared = Arc::clone(&service);
        serve(listener, move |stream| shared.serve(stream));
        Self { address, service }
    }

    /// Answers with what `script` returns, and as usual where it returns
    /// nothing. It runs before the answer is sent, so it can also look at
    /// what had happened by then.
    pub fn script(&self, script: impl Fn(&JournalRequest) -> Option<JournalAnswer> + Send + Sync + 'static) {
        *self.service.script.lock().unwrap() = Arc::new(script);
    }

    /// Stores `output` for the call `key`, as an earlier run would have.
    pub fn store(&self, key: &str, output: Value) {
        self.service.outputs.lock().unwrap().insert(key.to_string(), output);
    }

    /// The output stored for the call `key`.
    pub fn output(&self, key: &str) -> Option<Value> {
        self.service.outputs.lock().unwrap().get(key).cloned()
    }

    /// Has the service give `messages` as the history.
    pub fn set_history(&self, messages: Value) {
        *self.service.history.lock().unwrap() = messages;
    }

    /// `127.0.0.1:<port>`.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Every request so far.
    pub fn requests(&self) -> Vec<JournalRequest> {
        self.service.requests.lock().unwrap().clone()
    }

    /// Every request so far, as [`JournalRequest::line`] says it.
    pub fn lines(&self) -> Vec<String> {
        self.requests().iter().map(JournalRequest::line).collect()
    }
}

impl Service {
    fn serve(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let Some((received, bytes)) = read_request_and_bytes(&mut reader) else {
            return;
        };
        let request = JournalRequest {
            function: match (received.method.as_str(), received.path.as_str()) {
                ("GET", "/v1/history") => "history".to_string(),
                (_, path) => path.trim_start_matches("/v1/calls/").to_string(),
            },
            authorization: received.header("authorization").map(str::to_string),
            body: received.body,
            at: Instant::now(),
        };
        self.requests.lock().unwrap().push(request.clone());
        let script = Arc::clone(&self.script.lock().unwrap());
        let mut answer = match script(&request) {
            Some(answer) => answer,
            None => self.usual(&request, &bytes),
        };
        while let JournalAnswer::After(delay, then) = answer {
            thread::sleep(delay);
            answer = *then;
        }
        let mut stream = stream;
        // The hook may have stopped waiting: that is no failure here.
        let _ = match answer {
            JournalAnswer::Status(204, _) => stream.write_all(b"HTTP/1.1 204 Fake\r\nconnection: close\r\n\r\n"),
            JournalAnswer::Status(status, body) => respond(&mut stream, status, "application/json", &[], &body),
            JournalAnswer::After(..) | JournalAnswer::Hangup => Ok(()),
        };
    }

    fn usual(&self, request: &JournalRequest, bytes: &[u8]) -> JournalAnswer {
        let mut outputs = self.outputs.lock().unwrap();
        match request.function.as_str() {
            "begin" if !hash_matches(&request.body, bytes) => {
                JournalAnswer::refused(400, "input_sha256 is not the hash of input")
            }
            "begin" => match outputs.get(request.key()) {
                Some(output) => JournalAnswer::replay(output.clone()),
                None => JournalAnswer::run(),
            },
            "end" => {
                outputs.insert(request.key().to_string(), request.body["output"].clone());
                JournalAnswer::stored()
            }
            "history" => JournalAnswer::history(self.history.lock().unwrap().clone()),
            _ => JournalAnswer::refused(404, "no such function"),
        }
    }
}

/// Whether `input_sha256` is the hash of the bytes of `input` in the body.
fn hash_matches(body: &Value, bytes: &[u8]) -> bool {
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    let start = text.find(r#""input":"#).map(|at| at + r#""input":"#.len());
    let end = text.rfind(r#","input_sha256":"#);
    let (Some(start), Some(end)) = (start, end) else {
        return false;
    };
    let hash: String = Sha256::digest(&bytes[start..end])
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    body["input_sha256"] == hash.as_str()
}
