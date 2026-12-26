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
//! A model call sends only what is new. The run keeps every message, system
//! prompt and list of tools under its hash, and a call names what it builds
//! on; one that names what the run does not have is asked for again, whole.
//! From that, `GET /requests/<key>`, with the run's token, answers with the
//! whole request of the call `<key>`, which is not part of the protocol.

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
use serde_json::value::{RawValue, to_raw_value};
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
    /// The conversation a model call answers: `messages.sha256` of its
    /// `begin`. A tool call has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    messages_sha256: Option<String>,
    output: Box<RawValue>,
}

/// The `input` of a model call, but for what is sent whole each time.
#[derive(Deserialize)]
struct ModelInput {
    /// Missing, like `tools`, when an earlier call had it.
    system: Option<Box<RawValue>>,
    system_sha256: String,
    tools: Option<Box<RawValue>>,
    tools_sha256: String,
    messages: Messages,
}

/// The conversation of a model call: messages an earlier call or the history
/// had, and new ones.
#[derive(Deserialize)]
struct Messages {
    base: Option<Base>,
    new: Vec<Box<RawValue>>,
    sha256: String,
}

/// The `count` messages that `sha256` names.
#[derive(Deserialize)]
struct Base {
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
    /// The conversation before this run, as it was first given. Model calls
    /// name these messages by their bytes, so the bytes are kept.
    History(Vec<Box<RawValue>>),
    /// The tool call with this key was answered `unknown`.
    Unknown(String),
    /// A `system` or `tools` that came with a model call which was replayed.
    Setup(Box<RawValue>),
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

/// A message of a model call or of the history.
struct Message {
    /// As it was sent, so a tool result the run has is a reference to it, or
    /// as it was given.
    json: Box<RawValue>,
    /// Names the messages before it.
    before: Hash,
    /// How many messages there are up to this one.
    count: usize,
}

/// The chain after a message names all messages up to it: 32 zero bytes for
/// none.
type Hash = [u8; 32];

/// The message `json`, which follows the `count` messages that `before`
/// names, and its own name.
fn after(before: Hash, count: usize, json: Box<RawValue>) -> (Hash, Message) {
    let name = digest(&[before, digest(json.get().as_bytes())].concat());
    let count = count + 1;
    (name, Message { json, before, count })
}

/// What a model call asks, by name: the run keeps each message, `system` and
/// `tools` once, however many calls have it. A tool call has none.
#[derive(Default)]
struct Asked {
    messages: Hash,
    system: Hash,
    tools: Hash,
}

/// What came with a model call and the run may not have yet, by name.
#[derive(Default)]
struct New {
    messages: Vec<(Hash, Message)>,
    setups: Vec<(Hash, Box<RawValue>)>,
}

struct Call {
    /// The attempt that the output answers. Without an output, the last to
    /// arrive of those that were let through to run.
    begin: Begin,
    asked: Asked,
    /// The other attempts of a model call, the last with each conversation:
    /// its output may be the answer to any of them, since a `begin` can
    /// arrive after the one that took its place.
    others: Vec<(Begin, Asked)>,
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
    /// The last message of the conversation before it, once that was given.
    history: Option<Hash>,
    /// Every message of the history and the model calls, by the chain after it. Each names
    /// the one before it, so conversations share what they have in common,
    /// and none is ever replaced.
    messages: HashMap<Hash, Message>,
    /// Every `system` and `tools`, by its hash.
    setups: HashMap<Hash, Box<RawValue>>,
    /// How many records it has.
    records: usize,
}

impl Call {
    /// Notes another attempt, which asks `asked`.
    fn ask(&mut self, begin: Begin, asked: Asked) {
        let before = (
            std::mem::replace(&mut self.begin, begin),
            std::mem::replace(&mut self.asked, asked),
        );
        self.others.push(before);
        let messages = self.asked.messages;
        self.others.retain(|(_, other)| other.messages != messages);
    }

    /// Notes the output, which answers the conversation `messages`.
    fn answer(&mut self, messages: Option<Hash>, output: Box<RawValue>) {
        let named = |(_, other): &(Begin, Asked)| Some(other.messages) == messages;
        if let Some(at) = self.others.iter().position(named) {
            let (begin, asked) = self.others.remove(at);
            self.ask(begin, asked);
        }
        self.output = Some(output);
    }

    /// The conversation of each attempt. Without an output, in the order they
    /// arrived.
    fn conversations(&self) -> impl DoubleEndedIterator<Item = Hash> {
        let others = self.others.iter().map(|(_, other)| other);
        others.chain([&self.asked]).map(|asked| asked.messages)
    }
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
            // attempt may ask something else.
            (Kind::Model, None) => Ok(Answer::Run),
            (Kind::Model, Some(output)) => {
                // However each was split, an equal chain is an equal
                // conversation.
                if call.asked.messages != asked.messages {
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

    /// What the call `begin` asks, and what is new in it. Nothing when it
    /// leaves out what this run does not have.
    fn asked(&self, begin: &Begin) -> Result<Option<(Asked, New)>, Refusal> {
        if begin.kind == Kind::Tool {
            return Ok(Some(Default::default()));
        }
        let key = &begin.key;
        let input: ModelInput = serde_json::from_str(begin.input.get()).map_err(unreadable)?;
        let mut new = New::default();
        let mut setup = |part: &str, value: Option<Box<RawValue>>, name: &str| match value {
            Some(value) => {
                let hash = digest(value.get().as_bytes());
                if hex(&hash) != name {
                    let error = format!("`{part}_sha256` is not the SHA-256 of `{part}`");
                    return Err(Refusal(400, error));
                }
                new.setups.push((hash, value));
                Ok(Some(hash))
            }
            None => Ok(unhex(name).filter(|hash| self.setups.contains_key(hash))),
        };
        let system = setup("system", input.system, &input.system_sha256)?;
        let tools = setup("tools", input.tools, &input.tools_sha256)?;
        let (mut messages, mut count) = (Hash::default(), 0);
        if let Some(base) = input.messages.base {
            let known = unhex(&base.sha256).filter(|hash| {
                let last = self.messages.get(hash);
                last.is_some_and(|last| last.count == base.count)
            });
            let Some(known) = known else {
                return Ok(None);
            };
            (messages, count) = (known, base.count);
        }
        let (Some(system), Some(tools)) = (system, tools) else {
            return Ok(None);
        };
        for json in input.messages.new {
            let (name, message) = after(messages, count, json);
            (messages, count) = (name, message.count);
            new.messages.push((name, message));
        }
        if hex(&messages) != input.messages.sha256 {
            let error = format!("the conversation of call {key} is not the one its `sha256` names");
            return Err(Refusal(400, error));
        }
        for (_, message) in &new.messages {
            for stored in references(&mut value(&message.json)?) {
                let stored = stored["stored"].as_str().unwrap_or_default();
                if self.output(stored).is_none() {
                    let error = format!(
                        "the conversation of call {key} has the result of call {stored}, which is not stored in this run"
                    );
                    return Err(Refusal(409, error));
                }
            }
        }
        let asked = Asked {
            messages,
            system,
            tools,
        };
        Ok(Some((asked, new)))
    }

    /// The whole request of the model call `key`, with its conversation and
    /// every tool result in it.
    fn request(&self, key: &str) -> Result<Value, Refusal> {
        let Some(at) = self.position(Kind::Model, key) else {
            return Err(Refusal(404, format!("call {key} never began in this run")));
        };
        let Call { begin, asked, .. } = &self.calls[at];
        let setup = |name| self.setups.get(name).map(|json| value(json)).transpose();
        let input = value(&begin.input)?;
        Ok(serde_json::json!({
            "system": setup(&asked.system)?,
            "messages": self.messages(asked.messages).map_err(unreadable)?,
            "tools": setup(&asked.tools)?,
            "params": input["params"],
            "meta": input["meta"],
        }))
    }

    /// The conversation that ends with the message `last`, as it was sent or
    /// given.
    fn written(&self, mut last: Hash) -> Vec<&RawValue> {
        let mut messages = Vec::new();
        // From the last one back to the first.
        while let Some(message) = self.messages.get(&last) {
            last = message.before;
            messages.push(&*message.json);
        }
        messages.reverse();
        messages
    }

    /// The same, with every tool result in it.
    fn messages(&self, last: Hash) -> serde_json::Result<Vec<Value>> {
        let mut messages = Vec::new();
        for json in self.written(last) {
            let mut message = serde_json::from_str(json.get())?;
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
    ///
    /// A last model call without an answer is what the run was about to ask,
    /// but for the attempts that are left over. The history would end too
    /// early with one of those.
    fn conversation(&self) -> serde_json::Result<Option<Vec<Value>>> {
        let read = |raw: &RawValue| serde_json::from_str::<Value>(raw.get());
        let mut last = self.model_calls().rev();
        let Some((call, asked)) = last.find_map(|call| Some((call, self.went_on(call)?))) else {
            return Ok(None);
        };
        let mut messages = self.messages(asked)?;
        let Some(output) = &call.output else {
            return Ok(Some(messages));
        };
        let parts = answer_parts(&read(output)?);
        // An id can come again, so only the calls that began after the answer
        // was stored can be those it asked for.
        let answered = call.ended;
        let mut began = Vec::new();
        for call in &self.calls {
            if call.begin.kind != Kind::Tool || Some(call.began) < answered {
                continue;
            }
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

    fn model_calls(&self) -> impl DoubleEndedIterator<Item = &Call> {
        self.calls.iter().filter(|call| call.begin.kind == Kind::Model)
    }

    /// The conversation the run went on with in the model call `call`: the
    /// one its output answers, or else that of the last attempt to arrive
    /// that is not left over. None when all of them are.
    fn went_on(&self, call: &Call) -> Option<Hash> {
        if call.output.is_some() {
            return Some(call.asked.messages);
        }
        call.conversations().rev().find(|asked| !self.is_left_over(*asked))
    }

    /// Whether an attempt without an output that asked with the conversation
    /// `asked` is a leftover, such as a `begin` that arrived late: the run
    /// has an answer to the same conversation, or asked another, under any
    /// key, that only goes on from it.
    fn is_left_over(&self, asked: Hash) -> bool {
        self.model_calls().any(|call| {
            let answered = call.output.is_some() && call.asked.messages == asked;
            answered
                || call
                    .conversations()
                    .any(|other| other != asked && self.begins(asked, other))
        })
    }

    /// Whether the conversation `whole` begins with all of `beginning`.
    fn begins(&self, beginning: Hash, whole: Hash) -> bool {
        let mut last = whole;
        while last != beginning {
            let Some(message) = self.messages.get(&last) else {
                return false;
            };
            last = message.before;
        }
        true
    }

    /// Notes what `record` says, in memory.
    fn note(&mut self, record: Record) -> Result<(), Refusal> {
        let number = self.records;
        self.records += 1;
        match record {
            Record::Begin(begin) => {
                let Some((asked, new)) = self.asked(&begin)? else {
                    let error = format!("call {} builds on what the file does not have", begin.key);
                    return Err(Refusal(500, error));
                };
                self.messages.extend(new.messages);
                self.setups.extend(new.setups);
                match self.position(begin.kind, &begin.key) {
                    Some(at) => self.calls[at].ask(begin, asked),
                    None => self.calls.push(Call {
                        begin,
                        asked,
                        others: Vec::new(),
                        began: number,
                        output: None,
                        ended: None,
                        unknown: false,
                    }),
                }
            }
            Record::End(end) => {
                if let Some(at) = self.position(end.kind, &end.key) {
                    let messages = end.messages_sha256.as_deref().and_then(unhex);
                    self.calls[at].answer(messages, end.output);
                    self.calls[at].ended = Some(number);
                }
            }
            Record::Unknown(key) => {
                if let Some(at) = self.position(Kind::Tool, &key) {
                    self.calls[at].unknown = true;
                }
            }
            Record::History(given) => {
                let (mut last, mut count) = (Hash::default(), 0);
                for json in given {
                    let (name, message) = after(last, count, json);
                    (last, count) = (name, message.count);
                    self.messages.insert(name, message);
                }
                self.history = Some(last);
            }
            Record::Setup(json) => {
                self.setups.insert(digest(json.get().as_bytes()), json);
            }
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
            messages: HashMap::new(),
            setups: HashMap::new(),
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
    hex(&digest(bytes))
}

fn digest(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The hash that `text` is in lowercase hex.
fn unhex(text: &str) -> Option<Hash> {
    let mut hash = Hash::default();
    for (at, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * at..2 * at + 2)?, 16).ok()?;
    }
    (hex(&hash) == text).then_some(hash)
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
    /// the run the first time, so it stays the same to the byte when the run
    /// or this service is started again, whatever the run before it does.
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
            let written = conversation.iter().map(to_raw_value).collect::<Result<_, _>>();
            run.save(Record::History(written.map_err(io::Error::from)?))?;
        }
        let messages = run.written(run.history.unwrap_or_default());
        let messages: Vec<&str> = messages.into_iter().map(RawValue::get).collect();
        Ok(format!(r#"{{"messages":[{}]}}"#, messages.join(",")))
    }
}

fn begin(run: &mut Run, body: &[u8]) -> Result<String, Refusal> {
    let begun: Begin = read(body)?;
    if sha256(begun.input.get().as_bytes()) != begun.input_sha256 {
        return Err(Refusal(400, "`input_sha256` is not the SHA-256 of `input`".to_string()));
    }
    // Now, also for a call that is new: a rerun has to be compared with it.
    value(&begun.input)?;
    let Some((asked, new)) = run.asked(&begun)? else {
        // It sends the call again with all of it.
        return Ok(r#"{"action":"whole"}"#.to_string());
    };
    Ok(match run.decide(&begun, &asked)? {
        Answer::Run => {
            run.save(Record::Begin(begun))?;
            r#"{"action":"run"}"#.to_string()
        }
        Answer::Replay(output) => {
            // The calls after this one leave out the `system` and `tools`
            // that came with it. Its messages are those of the recorded call.
            for (hash, setup) in new.setups {
                if !run.setups.contains_key(&hash) {
                    run.save(Record::Setup(setup))?;
                }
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
    let mut same = true;
    if ended.kind == Kind::Model {
        let Some(messages) = &ended.messages_sha256 else {
            let error = "the `end` of a model call has no `messages_sha256`";
            return Err(Refusal(400, error.to_string()));
        };
        // Not whether it is the last one asked: a `begin` that aw gave up on
        // can arrive after the one that went on.
        let messages = unhex(messages);
        if !messages.is_some_and(|messages| call.conversations().any(|asked| asked == messages)) {
            let error = format!("call {} was never asked with this conversation in this run", ended.key);
            return Err(Refusal(409, error));
        }
        // The same bytes for another conversation are another output.
        same = messages == Some(call.asked.messages);
    }
    match &call.output {
        None => run.save(Record::End(ended))?,
        // `end` is sent again when its answer was lost.
        Some(output) if same && output.get() == ended.output.get() => {}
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
    const WHOLE: &str = r#"{"action":"whole"}"#;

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
            let input = input(request, 0, true);
            self.begin_as("t", "model", key, &Value::Null, &input.to_string())
        }

        /// The same without its first `count` messages, and without `system`
        /// and `tools`.
        fn model_after(&self, key: &str, request: &Value, count: usize) -> Result<String, Refusal> {
            let input = input(request, count, false);
            self.begin_as("t", "model", key, &Value::Null, &input.to_string())
        }

        /// Begins the model call `key` of the run `token` with `messages`,
        /// sent whole.
        fn model_as(&self, token: &str, key: &str, messages: &[Value]) -> Result<String, Refusal> {
            self.model_on(token, key, messages, 0)
        }

        /// The same without its first `count` messages, which are named.
        fn model_on(&self, token: &str, key: &str, messages: &[Value], count: usize) -> Result<String, Refusal> {
            let mut request = says(&[]);
            request["messages"] = json!(messages);
            let input = input(&request, count, true);
            self.begin_as(token, "model", key, &Value::Null, &input.to_string())
        }

        /// The request of the model call `key`, put together again.
        fn request(&self, key: &str) -> Value {
            self.request_as("t", key)
        }

        fn request_as(&self, token: &str, key: &str) -> Value {
            let request = self.answer(&format!("GET /requests/{key}"), Some(token), b"").unwrap();
            serde_json::from_str(&request).unwrap()
        }

        fn messages(&self, key: &str) -> Value {
            self.request(key)["messages"].take()
        }

        fn end(&self, kind: &str, key: &str, output: &str) -> Result<String, Refusal> {
            let body = format!(r#"{{"kind":"{kind}","key":"{key}","output":{output}}}"#);
            self.answer("POST /v1/calls/end", Some("t"), body.as_bytes())
        }

        /// Ends the model call `key`, which was asked with `request`.
        fn answered(&self, key: &str, request: &Value, output: &str) -> Result<String, Refusal> {
            self.answered_as("t", key, request["messages"].as_array().unwrap(), output)
        }

        /// The same for the call `key` of the run `token`, which was asked
        /// with `messages`.
        fn answered_as(&self, token: &str, key: &str, messages: &[Value], output: &str) -> Result<String, Refusal> {
            let messages = chain_of(messages);
            let body = format!(r#"{{"kind":"model","key":"{key}","messages_sha256":"{messages}","output":{output}}}"#);
            self.answer("POST /v1/calls/end", Some(token), body.as_bytes())
        }
    }

    /// The `input` that asks for `request`, without its first `count`
    /// messages.
    fn input(request: &Value, count: usize, setup: bool) -> Value {
        let all = request["messages"].as_array().unwrap();
        let mut input = request.clone();
        let base = json!({"count": count, "sha256": chain_of(&all[..count])});
        let base = if count > 0 { base } else { Value::Null };
        input["messages"] = json!({"base": base, "new": all[count..], "sha256": chain_of(all)});
        for part in ["system", "tools"] {
            input[format!("{part}_sha256")] = sha256(input[part].to_string().as_bytes()).into();
            if !setup {
                input.as_object_mut().unwrap().remove(part);
            }
        }
        input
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

    fn whole() -> Result<String, Refusal> {
        Ok(WHOLE.to_string())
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
        service.answered("model/1", &recorded, "[]").unwrap();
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
        service.answered("model/1", &second, "[]").unwrap();
        assert_eq!(service.model("model/1", &second), replay("[]"));
        assert_eq!(
            service.model("model/1", &first),
            refused("conversation of call model/1")
        );
    }

    /// A `begin` that aw gave up on can arrive after that of the call that
    /// took its key.
    #[test]
    fn an_output_is_stored_with_the_conversation_it_answers() {
        let given_up = asks("Work.", "read", &["a", "b"]);
        let went_on = asks("Rest.", "none", &["a", "b", "c"]);
        for restarted in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let mut service = service(&directory);
            let restart = || Service {
                directory: directory.path().to_path_buf(),
                runs: Mutex::default(),
            };
            assert_eq!(service.model("model/1", &went_on), run());
            assert_eq!(service.model("model/1", &given_up), run());
            assert_eq!(service.request("model/1"), given_up, "the last to arrive");
            if restarted {
                service = restart();
            }
            assert_eq!(service.answered("model/1", &went_on, "[1]"), Ok(String::new()));
            if restarted {
                service = restart();
            }
            assert_eq!(service.request("model/1"), went_on);
            assert_eq!(service.model("model/1", &went_on), replay("[1]"));
            let differs = refused("conversation of call model/1");
            assert_eq!(service.model("model/1", &given_up), differs);
            // The answer to the other one is another output.
            let another = Err(Refusal(
                409,
                "call model/1 already has another output in this run".to_string(),
            ));
            assert_eq!(service.answered("model/1", &given_up, "[2]"), another);
            assert_eq!(service.answered("model/1", &went_on, "[1]"), Ok(String::new()));
            assert_eq!(service.request("model/1"), went_on);
        }
    }

    /// Two runs that share a token by mistake may get the same answer.
    #[test]
    fn the_same_bytes_for_another_conversation_are_another_output() {
        let (one, two) = (says(&["one"]), says(&["two"]));
        for (first, second) in [(&one, &two), (&two, &one)] {
            let directory = tempfile::tempdir().unwrap();
            let before = service(&directory);
            assert_eq!(before.model("model/1", &one), run());
            assert_eq!(before.model("model/1", &two), run());
            assert_eq!(before.answered("model/1", first, "[]"), Ok(String::new()));
            let another = Err(Refusal(
                409,
                "call model/1 already has another output in this run".to_string(),
            ));
            for service in [&before, &service(&directory)] {
                assert_eq!(service.answered("model/1", second, "[]"), another);
                assert_eq!(
                    service.answered("model/1", first, "[]"),
                    Ok(String::new()),
                    "sent again"
                );
                assert_eq!(service.model("model/1", first), replay("[]"));
            }
        }
    }

    #[test]
    fn an_output_for_a_conversation_never_asked_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let (asked, other) = (says(&["a"]), says(&["b"]));
        service.model("model/1", &asked).unwrap();
        service.model("model/2", &other).unwrap();
        let never = Err(Refusal(
            409,
            "call model/1 was never asked with this conversation in this run".to_string(),
        ));
        assert_eq!(service.answered("model/1", &other, "[]"), never);
        assert_eq!(service.model("model/1", &asked), run(), "nothing was stored");
        service.answered("model/1", &asked, "[]").unwrap();
        assert_eq!(service.answered("model/1", &other, "[]"), never);
        let unnamed = "the `end` of a model call has no `messages_sha256`";
        assert_eq!(
            service.end("model", "model/2", "[]"),
            Err(Refusal(400, unnamed.to_string()))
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
            ("model/2", says(&[&long, "b", "c", "d"]), Some(2)),
            ("model/3", says(&["short", "d"]), Some(0)),
            ("model/4", says(&[&long, "b", "x", "d"]), Some(2)),
            ("model/5", says(&[&long, "b", "x", "d"]), Some(4)),
            ("model/6", says(&[]), Some(0)),
        ];
        for (key, request, after) in &calls {
            let begun = match after {
                Some(count) => first.model_after(key, request, *count),
                None => first.model(key, request),
            };
            assert_eq!(begun, run(), "{key}");
            first.answered(key, request, "[]").unwrap();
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

    fn asks(system: &str, tool: &str, texts: &[&str]) -> Value {
        let mut request = says(texts);
        request["system"] = json!([system]);
        request["tools"] = json!([{"name": tool}]);
        request
    }

    /// A key is given out again when its answer was cut off, also for another
    /// conversation. What it had asked stays, for those that build on it.
    #[test]
    fn a_call_builds_on_any_conversation_the_run_has() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        let (main, side) = (asks("Work.", "read", &["a", "b"]), asks("Sum up.", "none", &["x"]));
        assert_eq!(first.model("model/1", &main), run());
        assert_eq!(first.model("model/1", &side), run());
        let more = asks("Work.", "read", &["a", "b", "c"]);
        assert_eq!(first.model_after("model/1", &more, 2), run());
        // On the first message alone, and with a prompt from elsewhere.
        let other = asks("Sum up.", "read", &["a", "z"]);
        for service in [&first, &service(&directory)] {
            assert_eq!(service.model_after("model/2", &other, 1), run());
            assert_eq!(service.request("model/1"), more);
            assert_eq!(service.request("model/2"), other);
        }
    }

    #[test]
    fn what_the_run_does_not_have_is_asked_for() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let known = asks("Work.", "read", &["a", "b"]);
        let next = asks("Work.", "read", &["a", "b", "c"]);
        assert_eq!(service.model_after("model/1", &next, 2), whole());
        assert_eq!(service.model("model/1", &known), run());
        for (request, count) in [
            (asks("Work.", "read", &["a", "c", "d"]), 2),
            (asks("Work.", "read", &["b"]), 1),
            (asks("Rest.", "read", &["a", "b"]), 2),
            (asks("Work.", "write", &["a", "b"]), 2),
            (asks("Rest.", "read", &[]), 0),
        ] {
            assert_eq!(service.model_after("model/2", &request, count), whole(), "{request}");
        }
        // A count that is not that of the messages named.
        let mut miscounted = input(&next, 2, false);
        miscounted["messages"]["base"]["count"] = json!(1);
        let begin = |input: &Value| service.begin_as("t", "model", "model/2", &Value::Null, &input.to_string());
        assert_eq!(begin(&miscounted), whole());
        // Nothing of that was noted.
        assert_eq!(service.model_after("model/2", &next, 2), run());
        assert_eq!(service.request("model/2"), next);
    }

    #[test]
    fn what_a_replayed_call_was_asked_with_is_kept_and_its_record_stays() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        let recorded = asks("It is Monday.", "read", &["a"]);
        first.model("model/1", &recorded).unwrap();
        first.answered("model/1", &recorded, "[]").unwrap();
        let path = directory.path().join(format!("{}.jsonl", sha256(b"t")));
        let mut kept = Vec::new();
        for _ in 0..2 {
            let rerun = asks("It is Friday.", "read", &["a"]);
            assert_eq!(first.model("model/1", &rerun), replay("[]"));
            assert_eq!(first.request("model/1"), recorded);
            kept.push(std::fs::read_to_string(&path).unwrap());
        }
        assert_eq!(kept[0].matches("Friday").count(), 1);
        assert_eq!(kept[0], kept[1]);
        let second = service(&directory);
        let next = asks("It is Friday.", "read", &["a", "b"]);
        assert_eq!(second.model_after("model/2", &next, 1), run());
        assert_eq!(second.request("model/2"), next);
        assert_eq!(second.request("model/1"), recorded);
    }

    #[test]
    fn a_request_that_is_wrong_in_itself_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let refused = |part: &str, hash: String, error: &str| {
            let mut input = input(&says(&["a"]), 0, true);
            *input.pointer_mut(part).unwrap() = hash.into();
            assert_eq!(
                service.begin_as("t", "model", "model/1", &Value::Null, &input.to_string()),
                Err(Refusal(400, error.to_string()))
            );
        };
        refused(
            "/messages/sha256",
            chain_of(&[user("b")]),
            "the conversation of call model/1 is not the one its `sha256` names",
        );
        for part in ["system", "tools"] {
            let error = format!("`{part}_sha256` is not the SHA-256 of `{part}`");
            refused(&format!("/{part}_sha256"), sha256(b"[1]"), &error);
        }
    }

    #[test]
    fn a_name_is_lowercase_hex() {
        let hash = digest(b"a");
        assert_eq!(unhex(&hex(&hash)), Some(hash));
        for text in [
            "",
            "ab",
            &hex(&hash).to_uppercase(),
            &format!("{}é", &hex(&hash)[2..]),
            &format!("{}0", hex(&hash)),
        ] {
            assert_eq!(unhex(text), None, "{text}");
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
        let missing = Err(Refusal(
            409,
            "the conversation of call model/1 has the result of call c#2, which is not stored in this run".to_string(),
        ));
        assert_eq!(first.model("model/1", &named), missing);
        first.tool("c#2", "once").unwrap();
        assert_eq!(first.model("model/1", &named), missing, "it has not ended");
        // One that does not come to its own hash is that first of all.
        let mut wrong = input(&named, 0, true);
        wrong["messages"]["sha256"] = chain_of(&[]).into();
        let refusal = first.begin_as("t", "model", "model/1", &Value::Null, &wrong.to_string());
        assert_eq!(refusal.unwrap_err().0, 400);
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
            let asked = request("", "a.txt");
            first.model("model/2", &asked).unwrap();
            first.answered("model/2", &asked, "[]").unwrap();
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
        for key in ["model/1", "read"] {
            let end = |output| match key {
                "read" => service.end("tool", key, output),
                _ => service.answered(key, &asked, output),
            };
            assert_eq!(end(r#"["new"]"#), Ok(String::new()));
            assert_eq!(end(r#"["old"]"#), other(key));
            assert_eq!(end(r#"["new"]"#), Ok(String::new()), "sent again");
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
        let refusal = |messages: &str, setup: &str| {
            let input = format!(r#"{{"messages":{messages}{setup}}}"#);
            service.begin_as("t", "model", "m", &Value::Null, &input).unwrap_err()
        };
        let empty = sha256(b"[]");
        let setup = format!(r#","system":[],"tools":[],"system_sha256":"{empty}","tools_sha256":"{empty}""#);
        for messages in ["[]", r#"{"base":null,"new":[1e999],"sha256":""}"#] {
            let refusal = refusal(messages, &setup);
            assert_eq!(refusal.0, 400, "{refusal:?}");
            assert!(refusal.1.starts_with("the `input` cannot be read: "), "{refusal:?}");
        }
        let odd = r#"{"base":null,"new":["x",{"parts":1}],"sha256":""}"#;
        let error = "the conversation of call m is not the one its `sha256` names";
        assert_eq!(refusal(odd, &setup), Refusal(400, error.to_string()));
        assert_eq!(refusal(odd, "").0, 400, "without the hashes");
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
    fn talks(service: &Service, token: &str, messages: &[Value], ids: &[&str]) {
        service.model_as(token, "model/1", messages).unwrap();
        let mut events = vec![json!({"type": "text-delta", "text": "Let me "})];
        events.push(json!({"type": "text-delta", "text": "look."}));
        for id in ids {
            events.push(json!({"type": "tool-call", "id": id, "name": "t", "arguments": "{}"}));
        }
        events.push(json!({"type": "stop", "reason": "end-turn"}));
        service
            .answered_as(token, "model/1", messages, &json!(events).to_string())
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
        talks(&service, "trip.1", &[user("one")], &[]);
        let first = [user("one"), answer.clone()];
        assert_eq!(history(&service, "trip.2").unwrap(), first);
        // The run's requests have its history in them, so the next one gets
        // the conversation from the beginning.
        talks(&service, "trip.2", &[&first[..], &[user("two")]].concat(), &[]);
        let second = [&first[..], &[user("two"), answer]].concat();
        assert_eq!(history(&service, "trip.3").unwrap(), second);
    }

    #[test]
    fn a_history_has_a_result_for_each_call() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        talks(&service, "trip.1", &[user("one")], &["never", "a", "b", "b"]);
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

    /// An id that comes again is taken for the last answer only when its call
    /// began after that was stored.
    #[test]
    fn a_history_has_the_results_of_the_last_answer() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let tool = |key: &str| {
            let input = r#"{"id":"a","name":"t","arguments":{}}"#;
            service.begin_as("trip.1", "tool", key, &json!("once"), input).unwrap();
            let output = json!({"call-id": "a", "content": [{"type": "text", "text": key}], "is-error": false});
            let end = json!({"kind": "tool", "key": key, "output": output}).to_string();
            service
                .answer("POST /v1/calls/end", Some("trip.1"), end.as_bytes())
                .unwrap();
        };
        service.model_as("trip.1", "model/1", &[user("one")]).unwrap();
        // It began while the model still thought, so another answer asked.
        tool("a");
        talks(&service, "trip.1", &[user("one")], &["a"]);
        tool("a#2");
        let messages = history(&service, "trip.2").unwrap();
        assert_eq!(messages[2]["parts"][0]["content"][0]["text"], "a#2");
    }

    #[test]
    fn a_leftover_begin_does_not_cut_a_history_short() {
        let answer = json!({"role": "assistant", "parts": [{"type": "text", "text": "Let me look."}]});
        let (one, two) = (user("one"), user("two"));
        let whole = [one.clone(), two.clone(), answer.clone()];
        let ends_with = |asked: &[&Value], expected: &[Value]| {
            let directory = tempfile::tempdir().unwrap();
            let service = service(&directory);
            talks(&service, "trip.1", &[one.clone(), two.clone()], &[]);
            for (at, texts) in asked.iter().enumerate() {
                let key = format!("model/{}", at + 2);
                service.model_as("trip.1", &key, texts.as_array().unwrap()).unwrap();
            }
            assert_eq!(history(&service, "trip.2").unwrap(), expected);
        };
        // The beginning of the answered one, the same, and both.
        ends_with(&[&json!([one])], &whole);
        ends_with(&[&json!([one, two])], &whole);
        ends_with(&[&json!([one, two]), &json!([one])], &whole);
        // What the run was about to ask stays, behind a leftover too.
        let next = json!([one, two, answer, user("three")]);
        ends_with(&[&next], next.as_array().unwrap());
        ends_with(&[&next, &json!([one])], next.as_array().unwrap());
        // Another conversation, such as a compacted one, is not a beginning.
        let other = json!([user("summary")]);
        ends_with(&[&other], other.as_array().unwrap());
    }

    /// The `begin` of a question the user took back arrives after that of the
    /// next one, which is answered.
    #[test]
    fn a_late_begin_does_not_change_the_history() {
        let directory = tempfile::tempdir().unwrap();
        let service = service(&directory);
        let went_on = [user("one"), user("two")];
        service.model_as("trip.1", "model/1", &went_on).unwrap();
        service.model_as("trip.1", "model/1", &went_on[..1]).unwrap();
        let events = r#"[{"type":"text-delta","text":"Yes."},{"type":"stop","reason":"end-turn"}]"#;
        service.answered_as("trip.1", "model/1", &went_on, events).unwrap();
        let answer = json!({"role": "assistant", "parts": [{"type": "text", "text": "Yes."}]});
        assert_eq!(history(&service, "trip.2").unwrap(), [&went_on[..], &[answer]].concat());
    }

    /// The run was cut off before the call that went on had an answer, and
    /// the `begin` it gave up on arrives after that call's.
    #[test]
    fn a_late_begin_does_not_cut_the_history_of_a_cut_off_run_short() {
        let answer = json!({"role": "assistant", "parts": [{"type": "text", "text": "Yes."}]});
        let went_on = [user("one"), answer, user("two"), user("three")];
        let ends_with = |begins: &[(&str, &[Value])], expected: &[Value]| {
            let directory = tempfile::tempdir().unwrap();
            let first = service(&directory);
            for (key, messages) in begins {
                assert_eq!(first.model_as("trip.1", key, messages), run(), "{key}");
            }
            let second = service(&directory);
            assert_eq!(history(&second, "trip.2").unwrap(), expected, "{begins:?}");
        };
        let asked = ("model/1", &went_on[..1]);
        let whole = ("model/2", &went_on[..]);
        for late in ["model/1", "model/2"] {
            ends_with(&[asked, whole, (late, &went_on[..3])], &went_on);
            // It may be the first to arrive under its key, or one of several.
            ends_with(&[whole, (late, &went_on[..3])], &went_on);
            ends_with(&[whole, (late, &went_on[..3]), (late, &went_on[..1])], &went_on);
        }
        // Of two that go on in another way, the last to arrive counts.
        let other = [user("one"), user("four")];
        ends_with(&[whole, ("model/2", &other), ("model/2", &went_on[..1])], &other);
    }

    #[test]
    fn a_history_stays_as_it_was_first_given() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        first.model_as("trip.1", "model/1", &[user("one")]).unwrap();
        // The run before was cut off before it had an answer.
        assert_eq!(history(&first, "trip.2").unwrap(), [user("one")]);
        talks(&first, "trip.1", &[user("one")], &[]);
        assert_eq!(history(&first, "trip.2").unwrap(), [user("one")]);
        let second = service(&directory);
        assert_eq!(history(&second, "trip.2").unwrap(), [user("one")], "after a restart");
    }

    #[test]
    fn a_history_is_given_in_the_same_bytes_after_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        talks(&first, "trip.1", &[user("\u{e9} \"one\"\n")], &["a"]);
        let input = r#"{"id":"a","name":"t","arguments":{}}"#;
        first.begin_as("trip.1", "tool", "a", &json!("once"), input).unwrap();
        let output = r#"{"call-id": "a", "content":[],"is-error":false,"more":0.10000000000000003}"#;
        let end = format!(r#"{{"kind":"tool","key":"a","output":{output}}}"#);
        first
            .answer("POST /v1/calls/end", Some("trip.1"), end.as_bytes())
            .unwrap();
        let ask = |service: &Service| service.answer("GET /v1/history", Some("trip.2"), b"").unwrap();
        let given = ask(&first);
        assert_eq!(given.matches("role").count(), 3, "{given}");
        assert_eq!(ask(&first), given);
        assert_eq!(ask(&service(&directory)), given);
        // What is kept is what was given, whatever would be written now.
        let path = directory.path().join(format!("{}.jsonl", sha256(b"trip.2")));
        let kept = std::fs::read_to_string(&path).unwrap();
        let odd = kept.replacen(r#""parts":["#, r#""parts" : [ "#, 1);
        assert_ne!(odd, kept);
        std::fs::write(&path, odd).unwrap();
        let odd = given.replacen(r#""parts":["#, r#""parts" : [ "#, 1);
        assert_eq!(ask(&service(&directory)), odd);
    }

    #[test]
    fn a_model_call_can_build_on_the_history() {
        let directory = tempfile::tempdir().unwrap();
        let first = service(&directory);
        let long = "x".repeat(10_000);
        talks(&first, "trip.1", &[user(&long)], &[]);
        let before = first.request_as("trip.1", "model/1")["messages"][0].clone();
        assert_eq!(
            first.model_on("trip.2", "model/1", &[before, user("two")], 1),
            whole(),
            "it was never given"
        );
        let mut all = history(&first, "trip.2").unwrap();
        all.push(user("two"));
        // One that was shortened after its first message.
        let shorter = [all[0].clone(), user("three")];
        for (key, messages, count) in [("model/1", &all[..], 2), ("model/2", &shorter, 1)] {
            assert_eq!(first.model_on("trip.2", key, messages, count), run());
            first.answered_as("trip.2", key, messages, "[]").unwrap();
        }
        for service in [&first, &service(&directory)] {
            for (key, messages) in [("model/1", &all[..]), ("model/2", &shorter)] {
                assert_eq!(service.request_as("trip.2", key)["messages"], json!(messages), "{key}");
                // However a rerun splits the conversation.
                assert_eq!(service.model_on("trip.2", key, messages, 1), replay("[]"), "{key}");
                assert_eq!(service.model_as("trip.2", key, messages), replay("[]"), "{key}");
            }
            let other = refused("conversation of call model/1");
            assert_eq!(service.model_on("trip.2", "model/1", &shorter, 1), other);
        }
        let path = directory.path().join(format!("{}.jsonl", sha256(b"trip.2")));
        let kept = std::fs::read_to_string(path).unwrap();
        assert_eq!(kept.matches(&long).count(), 1, "in the history only");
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
