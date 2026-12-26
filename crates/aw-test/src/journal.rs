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

use serde::Deserialize;
use serde_json::value::RawValue;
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

    /// `begin` of a model call: send it whole.
    pub fn whole() -> Self {
        Self::Status(200, json!({"action": "whole"}).to_string())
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
    /// How many bytes the body has.
    pub length: usize,
    /// The whole conversation of a model call's `begin`, put together from
    /// what was sent before, with every stored tool result in place of the
    /// reference to it. Empty for any other request, and for one that leaves
    /// out what the service does not have.
    pub messages: Vec<Value>,
    /// The `system` and `tools` of a model call's `begin`, also where it has
    /// only their hashes. `null` where there are no `messages`.
    pub system: Value,
    /// See [`system`](Self::system).
    pub tools: Value,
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
    /// The conversations each model call that may run was asked with, by its
    /// key.
    asked: Mutex<HashMap<String, Vec<Value>>>,
    history: Mutex<Value>,
    /// What the model calls that may run or are replayed ask, and the history
    /// it gave.
    known: Mutex<Known>,
}

/// What the service has of the model calls it let through and of the history.
#[derive(Default)]
struct Known {
    /// Conversations and all their beginnings, by their chain.
    conversations: HashMap<String, Vec<Value>>,
    /// Each `system` and `tools`, by its hash.
    setups: HashMap<String, Value>,
}

/// What a model call asks.
#[derive(Clone, Default)]
struct Asked {
    /// The hashes of `system` and `tools`, with their values.
    setups: [(String, Value); 2],
    messages: Vec<Value>,
    /// The chains after the new messages, and how many messages each is of.
    chains: Vec<(String, usize)>,
}

/// A journal service on loopback. By itself it stores each output `end`
/// gives it, answers a `begin` it has an output for with that output, and
/// every other with `run`. The history is empty until
/// [`FakeJournal::set_history`]. A `begin` whose `input_sha256` is not the
/// hash of its `input` is refused with `400`. Whatever a test scripts, a model
/// call that leaves out what the service does not have is answered with
/// `whole`, one with the key of a result that is not stored with `409`, and
/// one with a wrong chain or hash with `400`. An `end` a test does not script is
/// refused with `409` when it names a conversation its model call was not
/// asked with, and with `400` when it names one for a tool call. A model call
/// can build on a history it was given, by the bytes of that answer.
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
            asked: Mutex::default(),
            history: Mutex::new(json!([])),
            known: Mutex::default(),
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
        self.service.output(key)
    }

    /// Forgets the conversations, system prompts and tools of the model calls
    /// so far, and that it gave a history, but no output.
    pub fn forget(&self) {
        *self.service.known.lock().unwrap() = Known::default();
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
        let asked = self.asked(&received.body, &bytes);
        let whole = asked.clone().unwrap_or_default();
        let [(_, system), (_, tools)] = whole.setups;
        let request = JournalRequest {
            function: match (received.method.as_str(), received.path.as_str()) {
                ("GET", "/v1/history") => "history".to_string(),
                (_, path) => path.trim_start_matches("/v1/calls/").to_string(),
            },
            system,
            tools,
            messages: whole.messages.iter().map(|message| self.told(message)).collect(),
            length: bytes.len(),
            authorization: received.header("authorization").map(str::to_string),
            body: received.body,
            at: Instant::now(),
        };
        self.requests.lock().unwrap().push(request.clone());
        let script = Arc::clone(&self.script.lock().unwrap());
        let mut answer = match (&asked, script(&request)) {
            (Err(answer), _) => answer.clone(),
            (_, Some(answer)) => answer,
            (_, None) => self.usual(&request, &bytes),
        };
        while let JournalAnswer::After(delay, then) = answer {
            thread::sleep(delay);
            answer = *then;
        }
        if let (JournalAnswer::Status(200, body), Ok(asked)) = (&answer, asked)
            && ["run", "replay"].contains(&action(body).as_str())
            && request.body["kind"] == "model"
        {
            if action(body) == "run" {
                let mut calls = self.asked.lock().unwrap();
                let messages = request.body["input"]["messages"]["sha256"].clone();
                calls.entry(request.key().to_string()).or_default().push(messages);
            }
            let mut known = self.known.lock().unwrap();
            for (chain, count) in asked.chains {
                known.conversations.insert(chain, asked.messages[..count].to_vec());
            }
            known.setups.extend(asked.setups);
        }
        if let JournalAnswer::Status(200, body) = &answer
            && request.function == "history"
        {
            self.note_history(body);
        }
        let mut stream = stream;
        // The hook may have stopped waiting: that is no failure here.
        let _ = match answer {
            JournalAnswer::Status(204, _) => stream.write_all(b"HTTP/1.1 204 Fake\r\nconnection: close\r\n\r\n"),
            JournalAnswer::Status(status, body) => respond(&mut stream, status, "application/json", &[], &body),
            JournalAnswer::After(..) | JournalAnswer::Hangup => Ok(()),
        };
    }

    /// Notes the messages of the history that the answer `body` gives. One
    /// that cannot be read is no base.
    fn note_history(&self, body: &str) {
        #[derive(Deserialize)]
        struct History {
            messages: Vec<Box<RawValue>>,
        }
        let Ok(History { messages: given }) = serde_json::from_str(body) else {
            return;
        };
        let mut known = self.known.lock().unwrap();
        let mut chain = vec![0; 32];
        let mut messages = Vec::new();
        for json in given {
            chain = then(&chain, &json);
            messages.push(serde_json::from_str(json.get()).unwrap());
            known.conversations.insert(hex(&chain), messages.clone());
        }
    }

    /// What a model call's `begin` asks, or the answer when that cannot be
    /// told.
    fn asked(&self, body: &Value, bytes: &[u8]) -> Result<Asked, JournalAnswer> {
        #[derive(Deserialize)]
        struct Begin {
            input: Input,
        }
        #[derive(Deserialize)]
        struct Input {
            system: Option<Box<RawValue>>,
            system_sha256: String,
            tools: Option<Box<RawValue>>,
            tools_sha256: String,
            messages: Messages,
        }
        #[derive(Deserialize)]
        struct Messages {
            base: Option<Base>,
            new: Vec<Box<RawValue>>,
            sha256: String,
        }
        #[derive(Deserialize)]
        struct Base {
            count: usize,
            sha256: String,
        }
        if body["kind"] != "model" || body["input"].is_null() {
            return Ok(Asked::default());
        }
        let wrong = |error: String| JournalAnswer::refused(400, &error);
        let parse = |json: &RawValue| serde_json::from_str(json.get()).map_err(|error| wrong(error.to_string()));
        let Begin { input } = serde_json::from_slice(bytes).map_err(|error| wrong(error.to_string()))?;
        let known = self.known.lock().unwrap();
        let setup = |value: Option<Box<RawValue>>, hash: String| {
            let value = match value {
                Some(value) if hex(&Sha256::digest(value.get())) != hash => {
                    return Err(wrong("the hash of `system` or `tools` is another one".to_string()));
                }
                Some(value) => parse(&value)?,
                None => known.setups.get(&hash).ok_or_else(JournalAnswer::whole)?.clone(),
            };
            Ok((hash, value))
        };
        let setups = [
            setup(input.system, input.system_sha256)?,
            setup(input.tools, input.tools_sha256)?,
        ];
        let mut chain = vec![0; 32];
        let mut messages = Vec::new();
        if let Some(Base { count, sha256 }) = input.messages.base {
            let had = known.conversations.get(&sha256).filter(|had| had.len() == count);
            messages = had.ok_or_else(JournalAnswer::whole)?.clone();
            chain = unhex(&sha256);
        }
        let mut chains = Vec::new();
        for json in input.messages.new {
            let message: Value = parse(&json)?;
            messages.push(message);
            chain = then(&chain, &json);
            chains.push((hex(&chain), messages.len()));
        }
        if hex(&chain) != input.messages.sha256 {
            return Err(wrong("the chain is another one".to_string()));
        }
        let new = messages.iter().skip(messages.len() - chains.len());
        for part in new.flat_map(|message| message["parts"].as_array()).flatten() {
            if let Some(key) = part["stored"].as_str()
                && self.output(key).is_none()
            {
                let error = format!("there is no result of call {key}");
                return Err(JournalAnswer::refused(409, &error));
            }
        }
        Ok(Asked {
            setups,
            messages,
            chains,
        })
    }

    fn output(&self, key: &str) -> Option<Value> {
        self.outputs.lock().unwrap().get(key).cloned()
    }

    /// `message` with the stored results its references name.
    fn told(&self, message: &Value) -> Value {
        let outputs = self.outputs.lock().unwrap();
        let mut message = message.clone();
        for part in message["parts"].as_array_mut().into_iter().flatten() {
            let stored = part["stored"].as_str().and_then(|key| outputs.get(key));
            if let Some(mut result) = stored.cloned() {
                result.as_object_mut().unwrap().remove("status");
                result["type"] = json!("tool-result");
                *part = result;
            }
        }
        message
    }

    /// Whether the model call that ends with `request` was asked with the
    /// conversation it names.
    fn was_asked(&self, request: &JournalRequest) -> bool {
        let calls = self.asked.lock().unwrap();
        let asked = calls.get(request.key());
        asked.is_some_and(|asked| asked.contains(&request.body["messages_sha256"]))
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
            "end" if request.body["kind"] == "tool" && request.body.get("messages_sha256").is_some() => {
                JournalAnswer::refused(400, "a tool call has no conversation")
            }
            "end" if request.body["kind"] == "model" && !self.was_asked(request) => {
                let error = format!("call {} was never asked with this conversation", request.key());
                JournalAnswer::refused(409, &error)
            }
            "end" => {
                outputs.insert(request.key().to_string(), request.body["output"].clone());
                JournalAnswer::stored()
            }
            "history" => JournalAnswer::history(self.history.lock().unwrap().clone()),
            _ => JournalAnswer::refused(404, "no such function"),
        }
    }
}

/// The `action` of the answer `body` to a `begin`.
fn action(body: &str) -> String {
    let answer: Value = serde_json::from_str(body).unwrap_or_default();
    answer["action"].as_str().unwrap_or_default().to_string()
}

/// Whether `input_sha256` is the hash of the bytes of `input` in the body.
fn hash_matches(body: &Value, bytes: &[u8]) -> bool {
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    let start = text.find(r#""input":"#).map(|at| at + r#""input":"#.len());
    let end = text.rfind(r#","input_sha256":"#);
    let (Some(start), Some(end)) = (start, end) else {
        return false;
    };
    body["input_sha256"] == hex(&Sha256::digest(&bytes[start..end]))
}

/// The chain after `chain` with the message `json`.
fn then(chain: &[u8], json: &RawValue) -> Vec<u8> {
    let message = Sha256::digest(json.get());
    Sha256::digest([chain, &message[..]].concat()).to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes().chunks(2);
    digits
        .map(|two| u8::from_str_radix(std::str::from_utf8(two).unwrap(), 16).unwrap())
        .collect()
}
