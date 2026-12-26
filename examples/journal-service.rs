//! An example service for `aw-journal`: it keeps every model and tool call of
//! a run in a file, and decides which calls of a restarted run are replayed,
//! run again or refused. The protocol is in `docs/10-journal-protocol.md`.
//!
//! ```sh
//! cargo run -p aw-test --bin journal-service -- <directory> [address]
//! ```
//!
//! The address is `127.0.0.1:7071` unless you name one; port 0 takes a free
//! port. The one line on stdout says where it listens. To make it your own,
//! copy this file into a crate with the dependencies `serde` (feature
//! `derive`), `serde_json` (feature `raw_value`) and `sha2`.
//!
//! The bearer token names the run, and any token starts one: before other
//! people can reach it, a service has to know which tokens it gave out.
//!
//! A token that ends in a number above 1, such as `<name>.2`, names a run
//! that carries on the conversation of the one before it, `<name>.1`.
//!
//! What a model call was asked is put together again from what was sent:
//! `GET /requests/<key>`, with the run's token, answers with the whole
//! request of the call `<key>`. That is not part of the protocol.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

/// What the history says of a tool call that began and has no output: what
/// aw tells the model of a call answered `unknown`.
const CUT_OFF: &str =
    "This call was cut off before its result was stored. It may have taken effect. Check before you try it again.";

/// What the history says of a tool call that never began. That holds only
/// for a run whose hook records tool calls, as it does by default.
const NOT_RUN: &str = "not run: the session ended before this call finished";

/// The body of `begin`. Fields it does not name are ignored: a later aw may
/// send more. A `RawValue` keeps the bytes as they came.
#[derive(Serialize, Deserialize)]
struct Begin {
    kind: Kind,
    key: String,
    name: Option<String>,
    effect: Option<String>,
    input: Box<RawValue>,
    input_sha256: String,
}

/// The body of `end`.
#[derive(Serialize, Deserialize)]
struct End {
    kind: Kind,
    key: String,
    output: Box<RawValue>,
}

/// The `input` of a model call, but for what is sent whole each time.
#[derive(Deserialize)]
struct ModelInput {
    /// Missing, like `tools`, when it is that of the base.
    system: Option<Value>,
    tools: Option<Value>,
    messages: Messages,
}

/// The conversation of a model call: the first messages of an earlier call,
/// and new ones.
#[derive(Deserialize)]
struct Messages {
    base: Option<Base>,
    new: Vec<Box<RawValue>>,
    sha256: String,
}

/// The first `count` messages of the model call `key`.
#[derive(Deserialize)]
struct Base {
    key: String,
    count: usize,
    sha256: String,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Model,
    Tool,
}

/// One entry of a run's file.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Record {
    Begin(Begin),
    End(End),
    /// The conversation before this run, as it was first given.
    History(Vec<Value>),
    /// The tool call with this key was answered `unknown`.
    Unknown(String),
}

/// What `begin` is answered with.
#[derive(Debug, PartialEq)]
enum Answer {
    Run,
    Replay(String),
    Unknown,
}

/// A status other than success, and why.
#[derive(Debug, PartialEq)]
struct Refusal(u16, String);

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        Refusal(500, format!("the journal could not be read or written: {error}"))
    }
}

/// A message of a model call.
struct Message {
    /// As it was sent, so a tool result the run has is a reference to it.
    json: Box<RawValue>,
    /// The chain after this message: it names all messages up to here.
    chain: Hash,
}

type Hash = [u8; 32];

/// What a model call asks, put together from what was sent. Calls share what
/// they have in common, so each part is held once. A tool call has none.
#[derive(Default)]
struct Asked {
    system: Arc<Value>,
    tools: Arc<Value>,
    messages: Vec<Arc<Message>>,
}

impl Asked {
    /// Whether `other` has the same `system` and `tools`.
    fn same_setup(&self, other: &Asked) -> bool {
        self.system == other.system && self.tools == other.tools
    }
}

struct Call {
    /// The latest attempt, also one that was answered with the output.
    begin: Begin,
    asked: Asked,
    /// Which record of the run its first attempt was.
    began: usize,
    output: Option<Box<RawValue>>,
    /// Which record of the run the output was.
    ended: Option<usize>,
    /// Whether it was answered `unknown`, which stays the answer.
    unknown: bool,
}

/// The calls of one run, in the order they first began.
struct Run {
    path: PathBuf,
    calls: Vec<Call>,
    history: Option<Vec<Value>>,
    /// How many records it has.
    records: usize,
}

impl Run {
    /// Decides whether the call `begin`, which asks `asked`, may run.
    fn decide(&self, begin: &Begin, asked: &Asked) -> Result<Answer, Refusal> {
        let Some(at) = self.position(begin.kind, &begin.key) else {
            return Ok(Answer::Run);
        };
        let call = &self.calls[at];
        match (begin.kind, &call.output) {
            // A model call without an output changed nothing. Its next
            // attempt may ask something else, and replaces it.
            (Kind::Model, None) => Ok(Answer::Run),
            (Kind::Model, Some(output)) => {
                // However each was split, an equal chain is an equal
                // conversation.
                if chain(&call.asked.messages) != chain(&asked.messages) {
                    return Err(differs(begin, "conversation"));
                }
                let (stored, new) = (value(&call.begin.input)?, value(&begin.input)?);
                // The system prompt may hold a date, or a file the run
                // itself has changed since: the stored answer still stands.
                for (part, same) in [
                    ("system", call.asked.system == asked.system),
                    ("tools", call.asked.tools == asked.tools),
                    ("params", stored["params"] == new["params"]),
                    ("meta", stored["meta"] == new["meta"]),
                ] {
                    if !same {
                        eprintln!("{}: `{part}` differs from the recorded call; replaying it", begin.key);
                    }
                }
                Ok(Answer::Replay(output.get().to_string()))
            }
            (Kind::Tool, output) => {
                let (stored, new) = (value(&call.begin.input)?, value(&begin.input)?);
                if stored["name"] != new["name"] || stored["arguments"] != new["arguments"] {
                    return Err(differs(begin, "tool or its arguments"));
                }
                if let Some(output) = output {
                    return Ok(Answer::Replay(output.get().to_string()));
                }
                // It was cut off, and may have taken effect. What counts is
                // the effect the tool had declared then.
                Ok(match call.begin.effect.as_deref() {
                    Some("pure") => Answer::Run,
                    // Writing a file again would undo an edit made after it,
                    // so no other tool call may have ended since.
                    Some("idempotent") if !self.a_tool_ended_after(call.began) => Answer::Run,
                    _ => Answer::Unknown,
                })
            }
        }
    }

    /// What the call `begin` asks, put together from the call it builds on
    /// and what is new.
    fn asked(&self, begin: &Begin) -> Result<Asked, Refusal> {
        if begin.kind == Kind::Tool {
            return Ok(Asked::default());
        }
        let key = &begin.key;
        let refused = |error: String| Refusal(409, format!("the conversation of call {key} {error}"));
        let input = serde_json::from_str(begin.input.get()).map_err(unreadable)?;
        let ModelInput {
            system,
            tools,
            messages: sent,
        } = input;
        let mut asked = Asked::default();
        if let Some(Base { key, count, sha256 }) = sent.base {
            let Some(at) = self.position(Kind::Model, &key) else {
                return Err(refused(format!("builds on call {key}, which never began in this run")));
            };
            let base = &self.calls[at].asked;
            asked.system = Arc::clone(&base.system);
            asked.tools = Arc::clone(&base.tools);
            match base.messages.get(..count) {
                Some(shared) if hex(&chain(shared)) == sha256 => asked.messages.extend_from_slice(shared),
                _ => {
                    let error = format!("builds on {count} messages that call {key} does not start with");
                    return Err(refused(error));
                }
            }
        } else if system.is_none() || tools.is_none() {
            let error = "the `input` cannot be read: without a `base` it must have `system` and `tools`";
            return Err(Refusal(400, error.to_string()));
        }
        if let Some(system) = system {
            asked.system = Arc::new(system);
        }
        if let Some(tools) = tools {
            asked.tools = Arc::new(tools);
        }
        for json in sent.new {
            for stored in references(&mut value(&json)?) {
                let stored = stored["stored"].as_str().unwrap_or_default();
                if self.output(stored).is_none() {
                    let error = format!("has the result of call {stored}, which is not stored in this run");
                    return Err(refused(error));
                }
            }
            let mut hash = Sha256::new();
            hash.update(chain(&asked.messages));
            hash.update(Sha256::digest(json.get().as_bytes()));
            let chain = hash.finalize().into();
            asked.messages.push(Arc::new(Message { json, chain }));
        }
        if hex(&chain(&asked.messages)) != sent.sha256 {
            return Err(refused("is not the one its `sha256` names".to_string()));
        }
        Ok(asked)
    }

    /// The whole request of the model call `key`, with its conversation and
    /// every tool result in it.
    fn request(&self, key: &str) -> Result<Value, Refusal> {
        let Some(at) = self.position(Kind::Model, key) else {
            return Err(Refusal(404, format!("call {key} never began in this run")));
        };
        let call = &self.calls[at];
        let messages = self.messages(&call.asked).map_err(unreadable)?;
        let mut request = value(&call.begin.input)?;
        if let Some(request) = request.as_object_mut() {
            request.insert("messages".to_string(), messages.into());
            request.insert("system".to_string(), (*call.asked.system).clone());
            request.insert("tools".to_string(), (*call.asked.tools).clone());
        }
        Ok(request)
    }

    /// The conversation of `asked`, with every tool result in it.
    fn messages(&self, asked: &Asked) -> serde_json::Result<Vec<Value>> {
        let mut messages = Vec::new();
        for message in &asked.messages {
            let mut message = serde_json::from_str(message.json.get())?;
            for part in references(&mut message) {
                let output = part["stored"].as_str().and_then(|stored| self.output(stored));
                let mut result: Value = output
                    .map(|output| serde_json::from_str(output.get()))
                    .transpose()?
                    .unwrap_or_default();
                if let Some(result) = result.as_object_mut() {
                    // It was for the user: the model never sees it.
                    result.remove("status");
                    result.insert("type".to_string(), part["type"].take());
                }
                *part = result;
            }
            messages.push(message);
        }
        Ok(messages)
    }

    /// The output stored for the tool call `key`.
    fn output(&self, key: &str) -> Option<&RawValue> {
        let call = &self.calls[self.position(Kind::Tool, key)?];
        call.output.as_deref()
    }

    /// Whether a tool call had its output stored after the record `began`.
    fn a_tool_ended_after(&self, began: usize) -> bool {
        let mut tools = self.calls.iter().filter(|call| call.begin.kind == Kind::Tool);
        tools.any(|call| call.ended.is_some_and(|ended| ended > began))
    }

    fn position(&self, kind: Kind, key: &str) -> Option<usize> {
        let same = |call: &Call| call.begin.kind == kind && call.begin.key == key;
        self.calls.iter().position(same)
    }

    /// The conversation so far, with the history it started from: what the
    /// last model call was asked, its answer, and a result for each tool
    /// call of that answer. One that has none stored gets a failed result:
    /// only this service knows whether the call began.
    fn conversation(&self) -> serde_json::Result<Option<Vec<Value>>> {
        let read = |raw: &RawValue| serde_json::from_str::<Value>(raw.get());
        let Some(at) = self.calls.iter().rposition(|call| call.begin.kind == Kind::Model) else {
            return Ok(None);
        };
        let mut messages = self.messages(&self.calls[at].asked)?;
        let Some(output) = &self.calls[at].output else {
            return Ok(Some(messages));
        };
        let parts = answer_parts(&read(output)?);
        let mut began = Vec::new();
        for call in self.calls[at + 1..].iter().filter(|call| call.begin.kind == Kind::Tool) {
            began.push((read(&call.begin.input)?["id"].take(), call.output.as_ref()));
        }
        let mut results = Vec::new();
        for asked in parts.iter().filter(|part| part["type"] == "tool-call") {
            let id = &asked["id"];
            // Taken out, since an answer may use an id twice.
            let call = began
                .iter()
                .position(|(began, _)| began == id)
                .map(|at| began.remove(at));
            let mut result = match call {
                Some((_, Some(output))) => read(output)?,
                Some((_, None)) => failed(id, CUT_OFF),
                None => failed(id, NOT_RUN),
            };
            result["type"] = "tool-result".into();
            results.push(result);
        }
        for (role, parts) in [("assistant", parts), ("tool", results)] {
            if !parts.is_empty() {
                messages.push(serde_json::json!({"role": role, "parts": parts}));
            }
        }
        Ok(Some(messages))
    }

    /// Notes what `record` says, in memory.
    fn note(&mut self, record: Record) -> Result<(), Refusal> {
        let number = self.records;
        self.records += 1;
        match record {
            Record::Begin(begin) => {
                // Before it replaces an earlier attempt, on which it may
                // build itself.
                let asked = self.asked(&begin)?;
                match self.position(begin.kind, &begin.key) {
                    Some(at) => {
                        self.calls[at].begin = begin;
                        self.calls[at].asked = asked;
                    }
                    None => self.calls.push(Call {
                        begin,
                        asked,
                        began: number,
                        output: None,
                        ended: None,
                        unknown: false,
                    }),
                }
            }
            Record::End(end) => {
                if let Some(at) = self.position(end.kind, &end.key) {
                    self.calls[at].output = Some(end.output);
                    self.calls[at].ended = Some(number);
                }
            }
            Record::Unknown(key) => {
                if let Some(at) = self.position(Kind::Tool, &key) {
                    self.calls[at].unknown = true;
                }
            }
            Record::History(messages) => self.history = Some(messages),
        }
        Ok(())
    }

    /// Appends `record` to the file and waits until it is on disk.
    fn save(&mut self, record: Record) -> Result<(), Refusal> {
        let mut line = serde_json::to_vec(&record).map_err(io::Error::from)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        file.write_all(&line)?;
        file.sync_all()?;
        self.note(record)
    }

    /// Reads the run at `path`, which has no file before its first record. A
    /// record cut off when the service was killed was never acknowledged, so
    /// it is dropped.
    fn open(path: PathBuf) -> io::Result<Self> {
        let bytes = match std::fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            read => read?,
        };
        let mut run = Run {
            path,
            calls: Vec::new(),
            history: None,
            records: 0,
        };
        let mut records = serde_json::Deserializer::from_slice(&bytes).into_iter();
        let mut whole = 0;
        while let Some(record) = records.next() {
            match record {
                Ok(record) => run.note(record).map_err(|Refusal(_, error)| io::Error::other(error))?,
                Err(error) if error.is_eof() => {
                    let file = OpenOptions::new().write(true).open(&run.path)?;
                    file.set_len(whole as u64)?;
                    break;
                }
                Err(error) => return Err(error.into()),
            }
            whole = records.byte_offset();
        }
        Ok(run)
    }
}

/// The value of an `input` or a part of one. JSON can be well formed and
/// still hold what has no value here, such as the number `1e999`.
fn value(raw: &RawValue) -> Result<Value, Refusal> {
    serde_json::from_str(raw.get()).map_err(unreadable)
}

fn unreadable(error: serde_json::Error) -> Refusal {
    Refusal(400, format!("the `input` cannot be read: {error}"))
}

/// The chain over `messages`, which names them: 32 zero bytes over none.
fn chain(messages: &[Arc<Message>]) -> Hash {
    messages.last().map(|message| message.chain).unwrap_or_default()
}

/// The parts of `message` that stand for a stored tool result.
fn references(message: &mut Value) -> impl Iterator<Item = &mut Value> {
    let parts = message.get_mut("parts").and_then(Value::as_array_mut);
    let parts = parts.into_iter().flatten();
    parts.filter(|part| part["type"] == "tool-result" && part["stored"].is_string())
}

/// The output of a failed tool call, `id`, that says `text`.
fn failed(id: &Value, text: &str) -> Value {
    serde_json::json!({"call-id": id, "content": [{"type": "text", "text": text}], "is-error": true})
}

/// The parts of the assistant message a model call's `events` make: the
/// pieces of a text or a thought in a row are one part, and a tool call,
/// redacted thinking and custom data are parts as they are.
fn answer_parts(events: &Value) -> Vec<Value> {
    let mut parts: Vec<Value> = Vec::new();
    for event in events.as_array().into_iter().flatten() {
        let (kind, new) = match event["type"].as_str().unwrap_or_default() {
            "text-delta" => ("text", serde_json::json!({"type": "text", "text": ""})),
            "thinking-delta" | "thinking-signature" => (
                "thinking",
                serde_json::json!({"type": "thinking", "text": "", "signature": null}),
            ),
            "tool-call" | "redacted-thinking" | "custom" => {
                parts.push(event.clone());
                continue;
            }
            // `usage` and `stop` are not part of the message.
            _ => continue,
        };
        // A thought ends with its signature.
        let goes_on = |last: &Value| last["type"] == kind && last["signature"].is_null();
        if !parts.last().is_some_and(goes_on) {
            parts.push(new);
        }
        let Some(part) = parts.last_mut() else { continue };
        if let Value::String(signature) = &event["signature"] {
            part["signature"] = signature.as_str().into();
        }
        if let (Value::String(text), Value::String(more)) = (&mut part["text"], &event["text"]) {
            text.push_str(more);
        }
    }
    // Model providers refuse an empty text.
    parts.retain(|part| part["type"] != "text" || part["text"] != "");
    parts
}

/// The token of the run that the run named by `token` carries on:
/// `<name>.1` for `<name>.2`, and none for `<name>.1` or a token without a
/// number.
fn carries_on(token: &str) -> Option<String> {
    let (name, number) = token.rsplit_once('.')?;
    let number: u64 = number.parse().ok().filter(|number| *number > 1)?;
    Some(format!("{name}.{}", number - 1))
}

fn differs(asked: &Begin, what: &str) -> Refusal {
    let tool = asked.name.as_deref().filter(|_| asked.kind == Kind::Tool);
    let tool = tool.map(|name| format!(" ({name})")).unwrap_or_default();
    let key = &asked.key;
    Refusal(
        409,
        format!("this run asks for something else than the recorded one: the {what} of call {key}{tool} differs"),
    )
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Service {
    directory: PathBuf,
    /// The runs asked for since the service started, by the name of their
    /// file.
    runs: Mutex<HashMap<String, Run>>,
}

impl Service {
    /// Answers one request with the body of a success, which is empty for
    /// `204`.
    fn answer(&self, function: &str, token: Option<&str>, body: &[u8]) -> Result<String, Refusal> {
        let token = token.ok_or_else(|| Refusal(401, "a bearer token must name the run".to_string()))?;
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        let (name, mut run) = self.take(&mut runs, token)?;
        let answer = match function {
            "POST /v1/calls/begin" => begin(&mut run, body),
            "POST /v1/calls/end" => end(&mut run, body),
            "GET /v1/history" => self.history(&mut runs, &mut run, token),
            _ => match function.strip_prefix("GET /requests/") {
                Some(key) => run.request(key).map(|request| request.to_string()),
                None => Err(Refusal(404, format!("there is no `{function}` here"))),
            },
        };
        // After a failed write the file is read again, which drops a record
        // written in part.
        if !matches!(answer, Err(Refusal(500, _))) {
            runs.insert(name, run);
        }
        answer
    }

    /// The run that `token` names, out of `runs` or from its file, and the
    /// name to put it back under.
    fn take(&self, runs: &mut HashMap<String, Run>, token: &str) -> io::Result<(String, Run)> {
        // The hash is a safe file name, and keeps the token off the disk.
        let name = sha256(token.as_bytes());
        let run = match runs.remove(&name) {
            Some(run) => run,
            None => Run::open(self.directory.join(format!("{name}.jsonl")))?,
        };
        Ok((name, run))
    }

    /// The conversation before `run`, which `token` names. It is kept with
    /// the run the first time, so it stays the same when the run is started
    /// again, whatever the run before it does.
    fn history(&self, runs: &mut HashMap<String, Run>, run: &mut Run, token: &str) -> Result<String, Refusal> {
        if let (None, Some(before)) = (&run.history, carries_on(token)) {
            let (name, before) = self.take(runs, &before)?;
            let conversation = before.conversation();
            runs.insert(name, before);
            let conversation = conversation.map_err(|error| {
                Refusal(
                    409,
                    format!("the conversation of the run before this one cannot be read: {error}"),
                )
            })?;
            let Some(conversation) = conversation else {
                let missing = "the run before this one has no model call, so there is no conversation to carry on";
                return Err(Refusal(409, missing.to_string()));
            };
            run.save(Record::History(conversation))?;
        }
        let messages = run.history.as_deref().unwrap_or_default();
        Ok(serde_json::json!({ "messages": messages }).to_string())
    }
}

fn begin(run: &mut Run, body: &[u8]) -> Result<String, Refusal> {
    let begun: Begin = read(body)?;
    if sha256(begun.input.get().as_bytes()) != begun.input_sha256 {
        return Err(Refusal(400, "`input_sha256` is not the SHA-256 of `input`".to_string()));
    }
    // Now, also for a call that is new: a rerun has to be compared with it.
    value(&begun.input)?;
    let asked = run.asked(&begun)?;
    Ok(match run.decide(&begun, &asked)? {
        Answer::Run => {
            run.save(Record::Begin(begun))?;
            r#"{"action":"run"}"#.to_string()
        }
        Answer::Replay(output) => {
            // The calls after this one leave out the `system` and `tools` it
            // was asked with now, not those it was asked with first.
            if run
                .position(begun.kind, &begun.key)
                .is_some_and(|at| !run.calls[at].asked.same_setup(&asked))
            {
                run.save(Record::Begin(begun))?;
            }
            format!(r#"{{"action":"replay","output":{output}}}"#)
        }
        Answer::Unknown => {
            // An `end` that comes after this answer is refused, also when
            // the service was started again in between.
            if run
                .position(begun.kind, &begun.key)
                .is_some_and(|at| !run.calls[at].unknown)
            {
                run.save(Record::Unknown(begun.key))?;
            }
            r#"{"action":"unknown"}"#.to_string()
        }
    })
}

fn end(run: &mut Run, body: &[u8]) -> Result<String, Refusal> {
    let ended: End = read(body)?;
    let Some(at) = run.position(ended.kind, &ended.key) else {
        return Err(Refusal(409, format!("call {} never began in this run", ended.key)));
    };
    let call = &run.calls[at];
    // Another attempt of this run may have acted on what is stored, or on
    // `unknown`, so neither changes any more.
    if call.unknown {
        let error = format!("call {} was already given up as `unknown` in this run", ended.key);
        return Err(Refusal(409, error));
    }
    match &call.output {
        None => run.save(Record::End(ended))?,
        // `end` is sent again when its answer was lost.
        Some(output) if output.get() == ended.output.get() => {}
        Some(_) => {
            let error = format!("call {} already has another output in this run", ended.key);
            return Err(Refusal(409, error));
        }
    }
    Ok(String::new())
}

fn read<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|error| Refusal(400, format!("the body cannot be read: {error}")))
}

/// Reads one HTTP request, answers it and closes the connection.
fn serve(service: &Service, mut stream: TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.by_ref().take(8192).read_line(&mut line)?;
    let function = line.split(' ').take(2).collect::<Vec<_>>().join(" ");
    let (mut token, mut length) = (None, 0);
    loop {
        line.clear();
        reader.by_ref().take(8192).read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "authorization" => token = value.trim().strip_prefix("Bearer ").map(str::to_string),
            "content-length" => length = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = Vec::new();
    reader.take(length).read_to_end(&mut body)?;
    let (status, answer) = match service.answer(&function, token.as_deref(), &body) {
        Ok(answer) if answer.is_empty() => return stream.write_all(b"HTTP/1.1 204 -\r\nconnection: close\r\n\r\n"),
        Ok(answer) => (200, answer),
        Err(Refusal(status, error)) => (status, serde_json::json!({ "error": error }).to_string()),
    };
    write!(
        stream,
        "HTTP/1.1 {status} -\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    )
}

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(directory) = args.next() else {
        return Err(io::Error::other("usage: journal-service <directory> [address]"));
    };
    let address = args.next().unwrap_or_else(|| "127.0.0.1:7071".to_string());
    std::fs::create_dir_all(&directory)?;
    let service = Arc::new(Service {
        directory: PathBuf::from(directory),
        runs: Mutex::default(),
    });
    let listener = TcpListener::bind(address)?;
    println!("listening on http://{}", listener.local_addr()?);
    for stream in listener.incoming().flatten() {
        let service = Arc::clone(&service);
        std::thread::spawn(move || {
            if let Err(error) = serve(&service, stream) {
                eprintln!("a request failed: {error}");
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;

    const RUN: &str = r#"{"action":"run"}"#;
    const UNKNOWN: &str = r#"{"action":"unknown"}"#;

    fn service(directory: &tempfile::TempDir) -> Service {
        Service {
            directory: directory.path().to_path_buf(),
            runs: Mutex::default(),
        }
    }

    impl Service {
        fn begin_as(&self, token: &str, kind: &str, key: &str, effect: &Value, input: &str) -> Result<String, Refusal> {
            let parsed: Value = serde_json::from_str(input).unwrap_or_default();
            let name = &parsed["name"];
            let hash = sha256(input.as_bytes());
            let body = format!(
                r#"{{"kind":"{kind}","key":"{key}","name":{name},"effect":{effect},"input":{input},"input_sha256":"{hash}"}}"#
            );
            self.answer("POST /v1/calls/begin", Some(token), body.as_bytes())
        }

        /// Begins the call `key` of a tool with `effect`, which it is named
        /// after.
        fn tool(&self, key: &str, effect: &str) -> Result<String, Refusal> {
            let input = json!({"id": key, "name": effect, "arguments": {"n": 1}}).to_string();
            self.begin_as("t", "tool", key, &json!(effect), &input)
        }

        /// Begins the model call `key` with `request`, sent whole.
        fn model(&self, key: &str, request: &Value) -> Result<String, Refusal> {
            self.model_after(key, request, Value::Null, 0)
        }

        /// The same, built on the first `count` messages of the call `base`.
        /// What `request` has as `null` is left out.
        fn model_on(&self, key: &str, request: &Value, base: &str, count: usize) -> Result<String, Refusal> {
            let shared = &request["messages"].as_array().unwrap()[..count];
            let base = json!({"key": base, "count": count, "sha256": chain_of(shared)});
            self.model_after(key, request, base, count)
        }

        fn model_after(&self, key: &str, request: &Value, base: Value, count: usize) -> Result<String, Refusal> {
            let all = request["messages"].as_array().unwrap();
            let mut input = request.clone();
            input["messages"] = json!({"base": base, "new": all[count..], "sha256": chain_of(all)});
            input.as_object_mut().unwrap().retain(|_, part| !part.is_null());
            self.begin_as("t", "model", key, &Value::Null, &input.to_string())
        }

        /// Begins the model call `key` of the run `token` with `messages`,
        /// sent whole.
        fn model_as(&self, token: &str, key: &str, messages: &[Value]) -> Result<String, Refusal> {
            let mut input = says(&[]);
            input["messages"] = json!({"base": null, "new": messages, "sha256": chain_of(messages)});
            self.begin_as(token, "model", key, &Value::Null, &input.to_string())
        }

        /// The request of the model call `key`, put together again.
        fn request(&self, key: &str) -> Value {
            let request = self.answer(&format!("GET /requests/{key}"), Some("t"), b"").unwrap();
            serde_json::from_str(&request).unwrap()
        }

        fn messages(&self, key: &str) -> Value {
            self.request(key)["messages"].take()
        }

        fn end(&self, kind: &str, key: &str, output: &str) -> Result<String, Refusal> {
            let body = format!(r#"{{"kind":"{kind}","key":"{key}","output":{output}}}"#);
            self.answer("POST /v1/calls/end", Some("t"), body.as_bytes())
        }
    }

    /// The chain over `messages`, as the protocol page describes it.
    fn chain_of(messages: &[Value]) -> String {
        let mut chain = vec![0; 32];
        for message in messages {
            chain.extend_from_slice(&Sha256::digest(message.to_string()));
            chain = Sha256::digest(&chain).to_vec();
        }
        hex(&chain)
    }

    fn user(text: &str) -> Value {
        json!({"role": "user", "parts": [{"type": "text", "text": text}]})
    }

    /// A request with these user messages.
    fn says(texts: &[&str]) -> Value {
        let messages: Vec<Value> = texts.iter().copied().map(user).collect();
        json!({"system": [], "messages": messages, "tools": [], "params": [], "meta": []})
    }

    /// The refusal of a conversation that cannot be put together.
    fn broken(what: &str) -> Result<String, Refusal> {
        Err(Refusal(409, format!("the conversation of call {what}")))
    }

    fn replay(output: &str) -> Result<String, Refusal> {
        Ok(format!(r#"{{"action":"replay","output":{output}}}"#))
    }

    fn run() -> Result<String, Refusal> {
        Ok(RUN.to_string())
    }

    fn unknown() -> Result<String, Refusal> {
        Ok(UNKNOWN.to_string())
    }

    fn refused(what: &str) -> Result<String, Refusal> {
        Err(Refusal(
            409,
            format!("this run asks for something else than the recorded one: the {what} differs"),
        ))
    }

    /// A request whose conversation has a tool call and its result.
    fn request(system: &str, path: &str) -> Value {
        json!({"system": [system], "messages": [
            {"role": "user", "parts": [{"type": "text", "text": "go"}]},
            {"role": "assistant", "parts": [{"type": "tool-call", "id": "c", "name": "read", "arguments": path}]},
            {"role": "tool", "parts": [
                {"type": "tool-result", "call-id": "c", "content": [], "is-error": false}
            ]},
        ], "tools": [], "params": [], "meta": []})
    }

    #[test]
    fn an_output_is_given_back_byte_for_byte() {
        let directory = tempfile::tempdir().unwrap();
        let output = "{\"b\": 1.10,\n \"a\": 123456789012345678901234567890}";
        let first = service(&directory);
        assert_eq!(first.tool("c", "once"), run());
        assert_eq!(first.end("tool", "c", output), Ok(String::new()));
        assert_eq!(first.tool("c", "once"), replay(output));
        assert_eq!(service(&directory).tool("c", "once"), replay(output), "after a restart");
    }

    #[test]
    fn a_tool_call_that_differs_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let begin = |key: &str, input: &str| service.begin_as("t", "tool", key, &json!("pure"), input);
        for (key, ended) in [("done", true), ("cut-off", false)] {
            assert_eq!(begin(key, r#"{"name":"add","arguments":{"a":1,"b":2}}"#), run());
            if ended {
                service.end("tool", key, "3").unwrap();
            }
            let same = begin(key, r#"{"name":"add","arguments":{"b":2, "a":1}}"#);
            assert_eq!(same, if ended { replay("3") } else { run() });
            for (name, input) in [
                ("add", r#"{"name":"add","arguments":{"a":1,"b":3}}"#),
                ("sub", r#"{"name":"sub","arguments":{"a":1,"b":2}}"#),
            ] {
                let expected = refused(&format!("tool or its arguments of call {key} ({name})"));
                assert_eq!(begin(key, input), expected);
            }
        }
    }

    #[test]
    fn a_model_call_is_compared_by_its_conversation() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let recorded = request("Be brief.", "a.txt");
        assert_eq!(service.model("model/1", &recorded), run());
        service.end("model", "model/1", "[]").unwrap();
        for same in [recorded, request("Be kind.", "a.txt")] {
            assert_eq!(service.model("model/1", &same), replay("[]"));
        }
        let differs = refused("conversation of call model/1");
        assert_eq!(service.model("model/1", &request("Be brief.", "b.txt")), differs);
        let mut shorter = request("Be brief.", "a.txt");
        shorter["messages"].as_array_mut().unwrap().pop();
        assert_eq!(service.model("model/1", &shorter), differs);
    }

    #[test]
    fn a_model_call_that_was_cut_off_runs_again_with_any_input() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let (first, second) = (request("", "a.txt"), request("", "b.txt"));
        assert_eq!(service.model("model/1", &first), run());
        assert_eq!(service.model("model/1", &second), run());
        service.end("model", "model/1", "[]").unwrap();
        assert_eq!(service.model("model/1", &second), replay("[]"));
        assert_eq!(
            service.model("model/1", &first),
            refused("conversation of call model/1")
        );
    }

    #[test]
    fn a_conversation_is_put_together_from_what_is_new() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        let long = "x".repeat(10_000);
        let calls = [
            ("model/1", says(&[&long, "b"]), None),
            // Appended to, then compacted, then edited in the middle.
            ("model/2", says(&[&long, "b", "c", "d"]), Some(("model/1", 2))),
            ("model/3", says(&["short", "d"]), None),
            ("model/4", says(&[&long, "b", "x", "d"]), Some(("model/2", 2))),
            ("model/5", says(&[&long, "b", "x", "d"]), Some(("model/4", 4))),
        ];
        for (key, request, base) in &calls {
            let begun = match base {
                Some((base, count)) => first.model_on(key, request, base, *count),
                None => first.model(key, request),
            };
            assert_eq!(begun, run(), "{key}");
            first.end("model", key, "[]").unwrap();
        }
        for service in [&first, &service(&directory)] {
            for (key, request, _) in &calls {
                assert_eq!(service.messages(key), request["messages"], "{key}");
                // A rerun may split a conversation in another way.
                assert_eq!(service.model(key, request), replay("[]"), "{key}");
            }
        }
        let path = directory.path().join(format!("{}.jsonl", sha256(b"t")));
        let kept = std::fs::read_to_string(path).unwrap();
        assert_eq!(kept.matches(&long).count(), 1);
    }

    #[test]
    fn what_a_call_leaves_out_is_that_of_its_base() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        let asks = |system: Value, tools: Value, texts: &[&str]| {
            let mut request = says(texts);
            request["system"] = system;
            request["tools"] = tools;
            request
        };
        let (kind, brief, none) = (json!(["Be kind."]), json!(["Be brief."]), Value::Null);
        let tools = json!([{"name": "read"}]);
        first
            .model("model/1", &asks(brief.clone(), tools.clone(), &["a"]))
            .unwrap();
        // Left out twice, then changed by the next attempt of the same call,
        // which another one had built on.
        for (key, system, texts, base, count) in [
            ("model/2", &none, &["a", "b"][..], "model/1", 1),
            ("model/3", &none, &["a", "b", "c"], "model/2", 2),
            ("model/2", &kind, &["a", "d"], "model/2", 1),
            ("model/2", &none, &["a", "d", "e"], "model/2", 2),
            ("model/4", &none, &["z"], "model/2", 0),
        ] {
            let request = asks(system.clone(), none.clone(), texts);
            assert_eq!(first.model_on(key, &request, base, count), run(), "{key}");
        }
        for service in [&first, &service(&directory)] {
            for (key, system, texts) in [
                ("model/1", &brief, &["a"][..]),
                ("model/2", &kind, &["a", "d", "e"]),
                ("model/3", &brief, &["a", "b", "c"]),
                ("model/4", &kind, &["z"]),
            ] {
                assert_eq!(
                    service.request(key),
                    asks(system.clone(), tools.clone(), texts),
                    "{key}"
                );
            }
        }
        // A rerun with another prompt: what follows a replayed call builds on
        // the prompt it was asked with this time.
        first.end("model", "model/1", "[]").unwrap();
        let rerun = asks(kind.clone(), tools.clone(), &["a"]);
        for _ in 0..2 {
            assert_eq!(first.model("model/1", &rerun), replay("[]"));
        }
        let second = service(&directory);
        let next = asks(none.clone(), none.clone(), &["a", "b"]);
        assert_eq!(second.model_on("model/2", &next, "model/1", 1), run());
        assert_eq!(second.request("model/2")["system"], kind);
        let whole = asks(brief.clone(), tools.clone(), &["a"]);
        for part in ["system", "tools"] {
            let mut request = whole.clone();
            request[part] = Value::Null;
            let error = "the `input` cannot be read: without a `base` it must have `system` and `tools`";
            assert_eq!(first.model("model/5", &request), Err(Refusal(400, error.to_string())));
        }
    }

    #[test]
    fn a_base_or_a_chain_that_does_not_match_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        assert_eq!(service.model("model/1", &says(&["a", "b"])), run());
        service.end("model", "model/1", "[]").unwrap();
        service.tool("c", "once").unwrap();
        for ended in [false, true] {
            if ended {
                assert_eq!(service.model("model/2", &says(&["a"])), run());
                service.end("model", "model/2", "[]").unwrap();
            }
            for base in ["model/7", "c"] {
                let never = broken(&format!("model/2 builds on call {base}, which never began in this run"));
                assert_eq!(service.model_on("model/2", &says(&["a"]), base, 1), never);
            }
            for (texts, count) in [(&["a", "c"][..], 2), (&["a", "b", "c"], 3)] {
                let other = broken(&format!(
                    "model/2 builds on {count} messages that call model/1 does not start with"
                ));
                assert_eq!(service.model_on("model/2", &says(texts), "model/1", count), other);
            }
            let mut input = says(&[]);
            input["messages"] = json!({"base": null, "new": [user("a")], "sha256": chain_of(&[user("b")])});
            assert_eq!(
                service.begin_as("t", "model", "model/2", &Value::Null, &input.to_string()),
                broken("model/2 is not the one its `sha256` names")
            );
        }
    }

    /// The base of the next attempt is what the service has for its own key.
    #[test]
    fn a_call_that_was_cut_off_can_be_the_base_of_its_next_attempt() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        assert_eq!(first.model("model/1", &says(&["a", "b"])), run());
        // Begun at the same time, on the first attempt of the other.
        assert_eq!(first.model_on("model/2", &says(&["a", "b", "z"]), "model/1", 2), run());
        assert_eq!(first.model_on("model/1", &says(&["a", "c"]), "model/1", 1), run());
        assert_eq!(first.model_on("model/1", &says(&["a", "c", "d"]), "model/1", 2), run());
        first.end("model", "model/1", "[]").unwrap();
        for service in [&first, &service(&directory)] {
            assert_eq!(service.messages("model/1"), says(&["a", "c", "d"])["messages"]);
            assert_eq!(service.messages("model/2"), says(&["a", "b", "z"])["messages"]);
            assert_eq!(service.model("model/1", &says(&["a", "c", "d"])), replay("[]"));
        }
    }

    #[test]
    fn a_reference_stands_for_the_stored_result() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        let asked = |parts: Value| {
            let mut request = says(&["a"]);
            let messages = request["messages"].as_array_mut().unwrap();
            messages.push(json!({"role": "tool", "parts": parts}));
            request
        };
        let named = asked(json!([{"type": "tool-result", "call-id": "c", "stored": "c#2"}]));
        let missing = broken("model/1 has the result of call c#2, which is not stored in this run");
        assert_eq!(first.model("model/1", &named), missing);
        first.tool("c#2", "once").unwrap();
        assert_eq!(first.model("model/1", &named), missing, "it has not ended");
        let output = r#"{"call-id":"c","content":[{"type":"text","text":"ok"}],"is-error":false,"status":"exit 0","ext":[["k","1"]]}"#;
        first.end("tool", "c#2", output).unwrap();
        assert_eq!(first.model("model/1", &named), run());
        let told = json!([{
            "type": "tool-result", "call-id": "c", "content": [{"type": "text", "text": "ok"}],
            "is-error": false, "ext": [["k", "1"]],
        }]);
        for service in [&first, &service(&directory)] {
            assert_eq!(service.messages("model/1"), asked(told.clone())["messages"]);
        }
        assert_eq!(
            first.answer("GET /requests/model/9", Some("t"), b""),
            Err(Refusal(404, "call model/9 never began in this run".to_string()))
        );
    }

    #[test]
    fn a_tool_call_that_was_cut_off_goes_by_its_effect() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        for (effect, again) in [
            ("pure", run()),
            ("idempotent", run()),
            ("once", unknown()),
            ("new", unknown()),
        ] {
            assert_eq!(service.tool(effect, effect), run());
            assert_eq!(service.tool(effect, effect), again, "{effect}");
            assert_eq!(service.tool(effect, effect), again, "{effect}, once more");
        }
    }

    #[test]
    fn an_idempotent_call_runs_again_only_while_no_later_one_is_stored() {
        // Whether the other call began before or after it does not matter.
        for other_first in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let first = service(&directory);
            first.tool("before", "once").unwrap();
            first.end("tool", "before", "1").unwrap();
            let mut calls = [("write", "idempotent"), ("edit", "once")];
            if other_first {
                calls.reverse();
            }
            for (key, effect) in [calls[0], calls[1], ("read", "pure")] {
                assert_eq!(first.tool(key, effect), run());
            }
            // A model call changes nothing.
            first.model("model/2", &request("", "a.txt")).unwrap();
            first.end("model", "model/2", "[]").unwrap();
            assert_eq!(first.tool("write", "idempotent"), run());
            first.end("tool", "edit", "1").unwrap();
            let second = service(&directory);
            assert_eq!(second.tool("write", "idempotent"), unknown(), "after a restart");
            assert_eq!(
                first.tool("write", "idempotent"),
                unknown(),
                "it began when it first did"
            );
            assert_eq!(first.tool("read", "pure"), run());
        }
    }

    #[test]
    fn an_end_after_unknown_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        assert_eq!(first.tool("c", "once"), run());
        assert_eq!(first.tool("c", "once"), unknown());
        let late = Err(Refusal(
            409,
            "call c was already given up as `unknown` in this run".to_string(),
        ));
        assert_eq!(first.end("tool", "c", "1"), late);
        let second = service(&directory);
        assert_eq!(second.end("tool", "c", "1"), late, "after a restart");
        assert_eq!(second.tool("c", "once"), unknown());
    }

    /// Two attempts of one run, both alive, in turns.
    #[test]
    fn of_two_attempts_the_first_output_wins() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let asked = request("", "a.txt");
        let other = |key: &str| {
            Err(Refusal(
                409,
                format!("call {key} already has another output in this run"),
            ))
        };
        for _ in 0..2 {
            assert_eq!(service.model("model/1", &asked), run());
            assert_eq!(service.tool("read", "pure"), run());
        }
        for (kind, key) in [("model", "model/1"), ("tool", "read")] {
            assert_eq!(service.end(kind, key, r#"["new"]"#), Ok(String::new()));
            assert_eq!(service.end(kind, key, r#"["old"]"#), other(key));
            assert_eq!(service.end(kind, key, r#"["new"]"#), Ok(String::new()), "sent again");
        }
        assert_eq!(service.model("model/1", &asked), replay(r#"["new"]"#));
        assert_eq!(service.tool("read", "pure"), replay(r#"["new"]"#));
    }

    #[test]
    fn an_input_without_a_value_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        for number in ["1e999", "2e999"] {
            let input = format!(r#"{{"name":"add","arguments":{{"a":{number}}}}}"#);
            let refusal = service.begin_as("t", "tool", "c", &json!("pure"), &input).unwrap_err();
            assert_eq!(refusal.0, 400, "{refusal:?}");
            assert!(refusal.1.starts_with("the `input` cannot be read: "), "{refusal:?}");
        }
        for messages in [
            "[]",
            r#"{"base":null,"new":["#,
            r#"{"base":null,"new":[1e999],"sha256":""}"#,
        ] {
            let input = format!(r#"{{"system":[],"tools":[],"messages":{messages}}}"#);
            let refusal = service.begin_as("t", "model", "m", &Value::Null, &input).unwrap_err();
            assert_eq!(refusal.0, 400, "{refusal:?}");
        }
        let odd = r#"{"system":[],"tools":[],"messages":{"base":null,"new":["x",{"parts":1}],"sha256":""}}"#;
        let refusal = service.begin_as("t", "model", "m", &Value::Null, odd);
        assert_eq!(refusal, broken("m is not the one its `sha256` names"));
    }

    #[test]
    fn fields_it_does_not_know_are_ignored() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let send = |function: &str, body: String| {
            service.answer(&format!("POST /v1/calls/{function}"), Some("t"), body.as_bytes())
        };
        let input = r#"{"name":"t","arguments":{},"new":1}"#;
        let hash = sha256(input.as_bytes());
        let begin = format!(
            r#"{{"kind":"tool","key":"c","name":"t","effect":"once","input":{input},"input_sha256":"{hash}","new":1}}"#
        );
        assert_eq!(send("begin", begin.clone()), run());
        let end = r#"{"kind":"tool","key":"c","output":1,"new":1}"#;
        assert_eq!(send("end", end.to_string()), Ok(String::new()));
        assert_eq!(send("begin", begin), replay("1"));
    }

    #[test]
    fn an_end_may_come_twice_but_not_without_a_begin() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let never = Err(Refusal(409, "call c never began in this run".to_string()));
        assert_eq!(service.end("tool", "c", "1"), never);
        service.tool("c", "once").unwrap();
        assert_eq!(service.end("model", "c", "1"), never, "a key belongs to its kind");
        for _ in 0..2 {
            assert_eq!(service.end("tool", "c", "1"), Ok(String::new()));
        }
        assert_eq!(service.tool("c", "once"), replay("1"));
    }

    #[test]
    fn a_token_names_a_run_and_stays_off_the_disk() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let begin = |token| service.begin_as(token, "tool", "c", &json!("once"), r#"{"name":"t","arguments":{}}"#);
        assert_eq!(begin("s3cret"), run());
        assert_eq!(begin("other"), run());
        assert_eq!(begin("s3cret"), unknown());
        for entry in std::fs::read_dir(directory.path()).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "only its owner may read it");
            assert!(!path.to_string_lossy().contains("s3cret") && !text.contains("s3cret"));
        }
        let refusal = service.answer("POST /v1/calls/begin", None, b"{}").unwrap_err();
        assert_eq!(refusal.0, 401);
    }

    #[test]
    fn a_request_it_cannot_take_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let status = |function: &str, body: &str| service.answer(function, Some("t"), body.as_bytes()).unwrap_err().0;
        assert_eq!(status("GET /v1/calls/begin", ""), 404);
        assert_eq!(status("POST /v1/calls/begin", "{"), 400);
        let forged = r#"{"kind":"tool","key":"c","name":"t","effect":"pure","input":{},"input_sha256":"00"}"#;
        assert_eq!(status("POST /v1/calls/begin", forged), 400);
    }

    /// Records a run named `token` that asks the model with `messages` and
    /// gets an answer that calls the tools `ids`.
    fn asks(service: &Service, token: &str, messages: &[Value], ids: &[&str]) {
        service.model_as(token, "model/1", messages).unwrap();
        let mut events = vec![json!({"type": "text-delta", "text": "Let me "})];
        events.push(json!({"type": "text-delta", "text": "look."}));
        for id in ids {
            events.push(json!({"type": "tool-call", "id": id, "name": "t", "arguments": "{}"}));
        }
        events.push(json!({"type": "stop", "reason": "end-turn"}));
        let body = json!({"kind": "model", "key": "model/1", "output": events}).to_string();
        service
            .answer("POST /v1/calls/end", Some(token), body.as_bytes())
            .unwrap();
    }

    fn history(service: &Service, token: &str) -> Result<Vec<Value>, Refusal> {
        let answer = service.answer("GET /v1/history", Some(token), b"")?;
        let mut answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer.as_object().unwrap().len(), 1);
        Ok(answer["messages"].as_array_mut().unwrap().split_off(0))
    }

    #[test]
    fn a_numbered_token_names_the_run_before_it() {
        for (token, before) in [
            ("trip.2", Some("trip.1")),
            ("a.b.10", Some("a.b.9")),
            ("trip.1", None),
            ("trip.0", None),
            ("trip.two", None),
            ("trip", None),
            ("7", None),
        ] {
            assert_eq!(carries_on(token).as_deref(), before, "{token}");
        }
    }

    #[test]
    fn the_first_run_of_a_conversation_has_no_history() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        assert_eq!(history(&service, "trip.1"), Ok(vec![]));
        assert_eq!(history(&service, "t"), Ok(vec![]));
        assert_eq!(
            history(&service, "trip.2"),
            Err(Refusal(
                409,
                "the run before this one has no model call, so there is no conversation to carry on".to_string()
            ))
        );
        let files = std::fs::read_dir(directory.path()).unwrap().count();
        assert_eq!(files, 0, "asking starts no run");
    }

    #[test]
    fn a_run_carries_on_the_whole_conversation_before_it() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let answer = json!({"role": "assistant", "parts": [{"type": "text", "text": "Let me look."}]});
        asks(&service, "trip.1", &[user("one")], &[]);
        let first = [user("one"), answer.clone()];
        assert_eq!(history(&service, "trip.2").unwrap(), first);
        // The run's requests have its history in them, so the next one gets
        // the conversation from the beginning.
        asks(&service, "trip.2", &[&first[..], &[user("two")]].concat(), &[]);
        let second = [&first[..], &[user("two"), answer]].concat();
        assert_eq!(history(&service, "trip.3").unwrap(), second);
    }

    #[test]
    fn a_history_has_a_result_for_each_call() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        asks(&service, "trip.1", &[user("one")], &["never", "a", "b", "b"]);
        let result = json!({"call-id": "b", "content": [], "is-error": false, "status": null});
        for (key, id) in [("b#2", "b"), ("a", "a"), ("b#3", "b"), ("x", "x")] {
            let input = json!({"id": id, "name": "t", "arguments": {}}).to_string();
            service.begin_as("trip.1", "tool", key, &json!("once"), &input).unwrap();
            if key != "a" && key != "b#3" {
                let end = json!({"kind": "tool", "key": key, "output": result}).to_string();
                service
                    .answer("POST /v1/calls/end", Some("trip.1"), end.as_bytes())
                    .unwrap();
            }
        }
        let messages = history(&service, "trip.2").unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["parts"].as_array().unwrap().len(), 5);
        let failed = |id: &str, text: &str| {
            let content = json!([{"type": "text", "text": text}]);
            json!({"type": "tool-result", "call-id": id, "content": content, "is-error": true})
        };
        // In the order of the calls, and none of `x`, which the answer did
        // not ask for.
        assert_eq!(
            messages[2],
            json!({"role": "tool", "parts": [
                failed("never", NOT_RUN),
                failed("a", CUT_OFF),
                {"type": "tool-result", "call-id": "b", "content": [], "is-error": false, "status": null},
                failed("b", CUT_OFF),
            ]})
        );
    }

    #[test]
    fn a_history_stays_as_it_was_first_given() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        first.model_as("trip.1", "model/1", &[user("one")]).unwrap();
        // The run before was cut off before it had an answer.
        assert_eq!(history(&first, "trip.2").unwrap(), [user("one")]);
        asks(&first, "trip.1", &[user("one")], &[]);
        assert_eq!(history(&first, "trip.2").unwrap(), [user("one")]);
        let second = service(&directory);
        assert_eq!(history(&second, "trip.2").unwrap(), [user("one")], "after a restart");
    }

    #[test]
    fn an_answer_is_put_together_from_its_events() {
        let call = json!({"type": "tool-call", "id": "c", "name": "t", "arguments": "{}"});
        let redacted = json!({"type": "redacted-thinking", "data": "enc"});
        let thought = |text: &str| json!({"type": "thinking-delta", "text": text});
        let said = |text: &str| json!({"type": "text-delta", "text": text});
        let events = json!([
            thought("h"),
            thought("m"),
            {"type": "thinking-signature", "signature": "s1"},
            thought("so"),
            redacted,
            said(""),
            said("Let me "),
            {"type": "usage", "input-tokens": 1, "output-tokens": 2},
            said("look."),
            call,
            said("Then."),
            {"type": "stop", "reason": "tool-use"},
        ]);
        assert_eq!(
            Value::Array(answer_parts(&events)),
            json!([
                {"type": "thinking", "text": "hm", "signature": "s1"},
                {"type": "thinking", "text": "so", "signature": null},
                redacted,
                {"type": "text", "text": "Let me look."},
                call,
                {"type": "text", "text": "Then."},
            ])
        );
    }

    #[test]
    fn a_record_cut_off_by_a_kill_is_dropped() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        first.tool("a", "once").unwrap();
        first.end("tool", "a", "1").unwrap();
        let path = directory.path().join(format!("{}.jsonl", sha256(b"t")));
        let whole = std::fs::read(&path).unwrap();
        let mut torn = whole.clone();
        torn.extend_from_slice(&whole[..40]);
        std::fs::write(&path, torn).unwrap();

        let second = service(&directory);
        assert_eq!(second.tool("a", "once"), replay("1"));
        assert_eq!(second.tool("b", "once"), run());
        let third = service(&directory);
        assert_eq!(third.tool("a", "once"), replay("1"));
        assert_eq!(third.tool("b", "once"), unknown());
    }
}
