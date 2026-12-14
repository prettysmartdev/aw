//! Serves the agent over stdin and stdout with Open Responses, in stdio
//! mode (`aw -s`).
//!
//! Each stdin line is a client event of the Open Responses WebSocket
//! transport, `response.create`; each stdout line is a streaming event or
//! an `error` envelope. One response runs at a time, one per turn. aw's own
//! tools show as `aw:tool_call` and `aw:tool_result` items, and questions
//! as `aw:approval_request` events.
//!
//! The component exports the input, context, output and prompt kinds, so
//! one manifest entry serves them as one instance, which shares the
//! response in flight between them.

mod request;
mod response;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::BuildHasher;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aw::prelude::*;
use aw::stdio::{self, StdioError};
use aw::{Conversation, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::request::{ClientLine, Create, Refusal};
use crate::response::Responder;

/// Who answers the questions of gates and other hooks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Approvals {
    /// aw answers no, and tells the client.
    #[default]
    Deny,
    /// The client answers with `aw:approval_response`.
    Client,
}

/// The hooks' config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct OpenResponses {
    /// Who answers questions.
    #[serde(default)]
    #[config(
        one_of = ["deny", "client"],
        default = "deny",
        doc = "Who answers gate questions: `deny` (aw answers no and tells the client) or `client` (the client answers with `aw:approval_response`)."
    )]
    approvals: Approvals,
    /// The session's responses; loaded from state at first use.
    #[serde(skip)]
    responder: RefCell<Option<Responder>>,
    /// Lines that came while a question waited, to run after it.
    #[serde(skip)]
    queued: RefCell<VecDeque<String>>,
}

/// What a resumed session needs to go on with the same ids.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    nonce: String,
    counter: u64,
    latest: Option<String>,
    model: Option<String>,
}

const SAVED: State<Saved> = State::new("responses");

#[aw::hook(permissions(stdio, conversation = "write"))]
impl Input for OpenResponses {
    // One response is in flight at a time. Later response.create lines
    // belong to later turns, including those queued during an approval.
    async fn take_waiting(&self) -> aw::Result<Vec<Message>> {
        Ok(Vec::new())
    }

    async fn waiting(&self) -> aw::Result<()> {
        std::future::pending().await
    }

    async fn next(&self) -> aw::Result<Option<Message>> {
        loop {
            let Some(line) = self.line().await? else {
                // A response the last turn left open ends with the input.
                let lines = self.with(|responder| {
                    if responder.in_flight() {
                        responder.finish(now())
                    } else {
                        Vec::new()
                    }
                });
                write(lines).await?;
                self.save();
                return Ok(None);
            };
            let first = Conversation::length() == 0;
            let create = match request::parse(&line, first) {
                Ok(ClientLine::Create(create)) => create,
                Ok(ClientLine::Approval { id, .. }) => {
                    let refusal = Refusal::invalid(format!("no approval `{id}` is pending"), Some("id"));
                    write_one(refusal.envelope()).await?;
                    continue;
                }
                Err(refusal) => {
                    write_one(refusal.envelope()).await?;
                    continue;
                }
            };
            if let Some(refusal) = self.with(|responder| check(responder, &create)) {
                write_one(refusal.envelope()).await?;
                continue;
            }
            if !create.history.is_empty()
                && let Err(error) = Conversation::replace(&create.history)
            {
                let refusal = Refusal::invalid(
                    format!(
                        "earlier input items seed the conversation, which needs `conversation = \"write\"` in the hook's permissions: {error}"
                    ),
                    Some("input"),
                );
                write_one(refusal.envelope()).await?;
                continue;
            }
            let message = create.message.clone();
            let lines = self.with(|responder| responder.start(create, now()));
            write(lines).await?;
            return Ok(Some(message));
        }
    }
}

#[aw::hook]
impl Context for OpenResponses {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        // The turn's instructions, for this turn only.
        if let Some(instructions) = self.with(|responder| responder.instructions().map(str::to_string)) {
            req.system.push(instructions);
        }
        Ok(req)
    }
}

#[aw::hook]
impl Output for OpenResponses {
    async fn render(&self, mut events: Events) -> aw::Result<()> {
        self.with(Responder::completion);
        while let Some(event) = events.next().await {
            let lines = self.with(|responder| responder.model_event(event));
            write(lines).await?;
        }
        write(self.with(Responder::completion_ended)).await
    }

    async fn notify(&self, event: Event) -> aw::Result<()> {
        match event {
            Event::Tool(activity) => write(self.with(|responder| responder.tool(activity))).await,
            Event::Error(error) => {
                self.with(|responder| responder.failed(error));
                Ok(())
            }
            Event::TurnEnd | Event::SessionEnd => {
                let lines = self.with(|responder| {
                    if responder.in_flight() {
                        responder.finish(now())
                    } else {
                        Vec::new()
                    }
                });
                write(lines).await?;
                self.save();
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[aw::hook]
impl Prompt for OpenResponses {
    async fn ask(&self, question: Question) -> aw::Result<String> {
        match self.approvals {
            Approvals::Deny => {
                let answer = response::refusal(&question);
                let (_, line) = self.with(|responder| responder.approval(&question, answer.as_deref()));
                write_one(line).await?;
                answer.ok_or_else(|| {
                    aw::Error::Denied(
                        "no choice declines this question, and `approvals = \"deny\"` answers only by declining"
                            .to_string(),
                    )
                })
            }
            Approvals::Client => self.ask_client(&question).await,
        }
    }
}

impl OpenResponses {
    /// Runs `change` on the session's responses, loading them first.
    fn with<R>(&self, change: impl FnOnce(&mut Responder) -> R) -> R {
        let mut responder = self.responder.borrow_mut();
        let responder = responder.get_or_insert_with(|| {
            // Without saved state, a new session; a store that fails only
            // loses the ids of a resumed session.
            let saved = SAVED.get().ok().flatten().unwrap_or_default();
            let mut responder = Responder::new(if saved.nonce.is_empty() { nonce() } else { saved.nonce });
            responder.counter = saved.counter;
            responder.latest = saved.latest;
            responder.model = saved.model;
            responder
        });
        change(responder)
    }

    /// Keeps what a resumed session needs.
    fn save(&self) {
        let saved = self.with(|responder| Saved {
            nonce: responder.nonce.clone(),
            counter: responder.counter,
            latest: responder.latest.clone(),
            model: responder.model.clone(),
        });
        // A store that fails only loses continuity across a resume.
        let _ = SAVED.set(&saved);
    }

    /// The next line to run: one queued while a question waited, else the
    /// next from stdin. A line too long or not UTF-8 is answered with an
    /// envelope and skipped.
    async fn line(&self) -> aw::Result<Option<String>> {
        if let Some(line) = self.queued.borrow_mut().pop_front() {
            return Ok(Some(line));
        }
        read().await
    }

    /// Asks the client, and waits for its answer. Other lines meanwhile
    /// are queued.
    async fn ask_client(&self, question: &Question) -> aw::Result<String> {
        let (id, line) = self.with(|responder| responder.approval(question, None));
        write_one(line).await?;
        loop {
            let Some(line) = read().await? else {
                return Err(aw::Error::Unavailable(
                    "stdin closed before the client answered the question".to_string(),
                ));
            };
            match request::parse(&line, false) {
                Ok(ClientLine::Approval { id: answered, choice }) if answered == id => {
                    if question.choices.iter().any(|known| known.key == choice) {
                        return Ok(choice);
                    }
                    let keys: Vec<&str> = question.choices.iter().map(|known| known.key.as_str()).collect();
                    let refusal = Refusal::invalid(
                        format!("`{choice}` is not a choice of `{id}`: use one of {}", keys.join(", ")),
                        Some("choice"),
                    );
                    write_one(refusal.envelope()).await?;
                }
                Ok(ClientLine::Approval { id: other, .. }) => {
                    let refusal = Refusal::invalid(format!("no approval `{other}` is pending; `{id}` is"), Some("id"));
                    write_one(refusal.envelope()).await?;
                }
                _ => self.queued.borrow_mut().push_back(line),
            }
        }
    }
}

/// Whether `create` can continue the session.
fn check(responder: &Responder, create: &Create) -> Option<Refusal> {
    if let Some(previous) = &create.previous_response_id
        && responder.latest.as_ref() != Some(previous)
    {
        return Some(Refusal {
            status: 404,
            code: "previous_response_not_found",
            message: format!(
                "`{previous}` is not the last completed response of this session; continue from {}",
                responder.latest.as_deref().map_or_else(
                    || "none: omit `previous_response_id`".to_string(),
                    |id| format!("`{id}`")
                )
            ),
            param: Some("previous_response_id".to_string()),
        });
    }
    if let (Some(asked), Some(served)) = (&create.model, &responder.model)
        && asked != served
    {
        return Some(Refusal::invalid(
            format!("this session runs `{served}`; the model is set in the manifest, not by the client"),
            Some("model"),
        ));
    }
    None
}

/// Reads stdin until a usable line or its end.
async fn read() -> aw::Result<Option<String>> {
    loop {
        match stdio::read_line().await {
            Ok(line) => return Ok(line),
            Err(StdioError::Closed) => return Ok(None),
            Err(StdioError::Invalid(message)) => {
                write_one(Refusal::invalid(message, None).envelope()).await?;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

async fn write(lines: Vec<Value>) -> aw::Result<()> {
    for line in lines {
        write_one(line).await?;
    }
    Ok(())
}

async fn write_one(line: Value) -> aw::Result<()> {
    Ok(stdio::write_line(&line.to_string()).await?)
}

/// Seconds since the epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

/// A random part for the session's ids.
fn nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let random = std::hash::RandomState::new().hash_one(nanos);
    format!("{:012x}", random & 0xffff_ffff_ffff)
}
