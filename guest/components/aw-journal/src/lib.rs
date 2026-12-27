//! Records every model and tool call with a service you run, and replays the
//! calls the service already has a result for: middleware of the `model` and
//! `tools` stacks that asks the service before each call and gives it the
//! result after. A run that was killed can start again with the same prompt:
//! it goes through the finished part without repeating it, and carries on at
//! the first call that was not stored. With `history` it is also middleware
//! of the `context` stack, which starts each request with an earlier
//! conversation the service has.
//!
//! ```toml
//! [[hook]]
//! name = "journal"
//! source = "aw:journal@0.2"
//! config = { url = "http://127.0.0.1:7071", token = { env = "JOURNAL_TOKEN" } }
//! permissions = { http = ["127.0.0.1:7071"], schemes = ["http"] }
//! ```
//!
//! It records the calls that reach it, so it asks to stand first in the
//! `model` and `tools` stacks. The service sees everything the model sees.
//!
//! # The protocol, version 1
//!
//! `docs/10-journal-protocol.md` explains it to people who write a service,
//! and `examples/journal-service.rs` is one.
//!
//! JSON over HTTP. Every request has, when `token` is set, the header
//! `Authorization: Bearer <token>`, which also tells the service which run
//! this is. The token goes over `https`, over plain `http` to this machine,
//! or over plain `http` to the one host and port `plain_http_host` names,
//! where anyone on the way can read it. A redirect is not followed. The
//! requests about calls are a
//! `POST` with `content-type: application/json`; in their bodies, `kind` is
//! `"model"` or `"tool"` and `key` names the call, and the two together
//! identify it in its run.
//!
//! ## `POST {url}/v1/calls/begin`: may this call run?
//!
//! ```json
//! {"kind": "tool", "key": "toolu_01", "name": "read_file", "effect": "pure",
//!  "input": {"id": "toolu_01", "name": "read_file", "arguments": {"path": "notes.txt"}},
//!  "input_sha256": "…"}
//! ```
//!
//! ```json
//! {"kind": "model", "key": "model/2", "name": null, "effect": null,
//!  "input": {"system_sha256": "…",
//!            "messages": {"base": {"count": 1, "sha256": "…"},
//!                         "new": [{"role": "assistant", "parts": [{"type": "tool-call", "id": "toolu_01", …}]},
//!                                 {"role": "tool", "parts": [{"type": "tool-result", "call-id": "toolu_01",
//!                                                             "stored": "toolu_01"}]}],
//!                         "sha256": "…"},
//!            "tools_sha256": "…",
//!            "params": [["max-tokens", "1024"]],
//!            "meta": []},
//!  "input_sha256": "…"}
//! ```
//!
//! Every field is always there, but for `system` and `tools` in the `input`
//! of a model call.
//!
//! - `name` is the tool's name. For a model call it is the request's
//!   parameter `model`, or `null` without one, as with aw's own hooks: there
//!   the model is a setting of the model hook below, and the stored `usage`
//!   event names it.
//! - `effect` is `"pure"`, `"idempotent"` or `"once"`: what the tool's spec
//!   declares, and `"once"` for a tool that declares nothing or is not
//!   listed. `null` for a model call.
//! - `input` of a tool call has the call's `id`, `name` and `arguments`: the
//!   JSON the model wrote, or a string with its text when that is not valid
//!   JSON.
//! - `input` of a model call is the `request` of `aw:hooks/types` with its
//!   WIT names, but only what is new: `messages` has the messages the service
//!   does not have (below), and `system` and `tools` are left out when they
//!   are those of an earlier call. Whole they are `"system": ["You are …"]`,
//!   before its hash, and `"tools": [{"name": "read_file", "description":
//!   "…", "input-schema": "{\"type\":\"object\"}", "ext": [["aw.effect",
//!   "\"pure\""]]}]`, before theirs. `system_sha256` and `tools_sha256` are
//!   always there: the SHA-256, in lowercase hex, of the bytes of the two as
//!   they stand in a body that has them. `params` and `meta` are always
//!   whole. `input-schema` and the values of `params`, `meta` and `ext` are
//!   strings, as in WIT, also where they hold JSON.
//! - `input_sha256` is the SHA-256, in lowercase hex, of the bytes of the
//!   value of `input` exactly as they stand in this body. The same input
//!   always gives the same bytes: no white space outside strings (but for
//!   what the model wrote inside `arguments` and the service in the history),
//!   and fields in the order shown here. A service that parses the body and writes `input` again may get
//!   other bytes: it hashes the bytes it received. The hash of a model call
//!   depends on what was left out, and on the system prompt, so a service
//!   compares `messages.sha256` instead.
//!
//! `messages` of a model call:
//!
//! - `base` is the beginning of the conversation that the service has: the
//!   `count` messages whose chain is `sha256`. They are the first messages of
//!   a model call this instance of the component had accepted, with `run` or
//!   `replay`, whichever call that was: all of them or fewer. Or they are the
//!   first messages of the [history](#history) the service gave. `null` when
//!   the service has none of the messages.
//! - `new` has the messages after those. A message is written as in
//!   `conversation.jsonl`, blobs aside (below), and without the `status` of
//!   a `tool-result`: that is text for the user, which the model never sees,
//!   and that of a replayed result says `replayed`, so a rerun would never
//!   have the conversation of the first run. A `tool-result` the service has
//!   is `{"type": "tool-result", "call-id": "…", "stored": "<key>"}`: the
//!   `output` of that tool call, without its `status`. Of several calls with
//!   that id and an equal result it is the first. One the service does not
//!   have, as a hook changed it, tool calls are not recorded or the session
//!   had another `url` or `token` then, has its content. So does one in a
//!   message of the history, which is not of this run, whatever results this
//!   run has: such a message is written in the bytes the service gave it in.
//!   And so does any result equal to one in the history under the same id,
//!   since a hook may have changed the message around it.
//! - `sha256` names the whole conversation, and that in `base` the first
//!   `count` messages. It is a chain: 32 zero bytes over no messages, and
//!   with each message the SHA-256 of the chain before it and of the SHA-256
//!   of the message's bytes as they stand in `new`, all raw bytes, written
//!   in lowercase hex. The bytes of a message of the history are those that
//!   stood in the service's answer, wherever the message is, so the service
//!   hashes them exactly as it sent them. The chain is the same however the
//!   conversation is split, so it is what a service compares a rerun by.
//!
//! What was accepted is kept in memory: the conversations of the last four
//! calls, where a call takes the place of one it continues, so of a
//! conversation that grows only the last call counts, and the last four
//! values of `system` and of `tools`. So conversations that take turns each
//! send only what is new. The history is kept beside them for as long as the
//! instance lives. A new instance has none of it: it asks for the history
//! again before its first model call and sends everything after that once. A
//! service that no longer has something answers `whole`, so it may
//! forget at any time.
//!
//! The answer is any `2xx` status with one of these; other fields are
//! ignored:
//!
//! - `{"action": "run"}`: the call runs, and `end` follows if it finishes.
//! - `{"action": "replay", "output": …}`: the call does not run. `output` is
//!   what `end` was given for this `kind` and `key`.
//! - `{"action": "unknown"}`, for tool calls only: the call began earlier and
//!   nobody knows how it ended. It does not run, and the model is told so.
//!   No `end` follows, so the service gives the same answer each time.
//! - `{"action": "whole"}`, for model calls only: the service does not have
//!   the `base`, or a `system` or `tools` that was left out. The component
//!   sends the `begin` once more, with the same key and conversation, the
//!   `base` `null`, and `system` and `tools`; stored results are still named.
//!   To a `begin` that had all of that already, `whole` is a refusal.
//!
//! Any other status refuses the call, such as `409` for a rerun that asks
//! for something else under this key. The body may say why, as `{"error":
//! "…"}`; the user, and for a tool call the model, sees that text. `begin`
//! is never sent again after a failure. The service decides: this component
//! never compares inputs with those of an earlier run or judges effects. A
//! model call that began and has no output changed nothing, so the service
//! answers `run`, also when its input differs from the first time: a later
//! attempt in the same run has the same key, and may have another prompt
//! after an interrupted one.
//!
//! ## `POST {url}/v1/calls/end`: this call finished
//!
//! ```json
//! {"kind": "tool", "key": "toolu_01",
//!  "output": {"call-id": "toolu_01", "content": [{"type": "text", "text": "buy milk"}],
//!             "is-error": false, "status": null}}
//! ```
//!
//! ```json
//! {"kind": "model", "key": "model/1", "messages_sha256": "…",
//!  "output": [{"type": "text-delta", "text": "Hello."},
//!             {"type": "usage", "input-tokens": 12, "output-tokens": 3, "cache-read-tokens": null,
//!              "cache-write-tokens": null, "model": "m-1", "cost-usd": null, "reasoning-tokens": null},
//!             {"type": "stop", "reason": "end-turn"}]}
//! ```
//!
//! The answer is `204`, or any `2xx`, once the output is stored; its body is
//! not read. `409` refuses the output for good, and `401` the token, so the
//! component stops at once. Any other answer, or none, is retried with the
//! same body, after 50 ms, then twice as long each time up to a second,
//! while `timeout_ms` lasts in all. One try waits for a third of
//! `timeout_ms` at most, and is then given up and followed by the next in
//! the same way, so a try that hangs does not use up the time of the others.
//! So the service may see the same `end` twice, and accepts it. It keeps the
//! first output it stored: an `end` with another one, or for a call it
//! answered `unknown`, is refused with `409`, and the run that sent it
//! stops, since another attempt has taken its place.
//!
//! `messages_sha256`, for a model call only, names the conversation it
//! answers: the `messages.sha256` of its `begin`. A key can be asked with
//! more than one, and a `begin` this component gave up on can reach the
//! service after the one that took its place, so the service stores the
//! output with the conversation named here, not with the last to arrive. It
//! refuses with `409` one the call was never asked with.
//!
//! The output of a tool call is its `tool-result`, with `ext` when it is not
//! empty. A call that failed without a result is stored as the failed result
//! aw's driver tells the model. The output of a model call is every
//! `model-event`, in order:
//!
//! | `type` | Fields |
//! |---|---|
//! | `text-delta`, `thinking-delta` | `text` |
//! | `tool-call` | `id`, `name`, `arguments` (JSON text) |
//! | `usage` | `input-tokens`, `output-tokens`, `cache-read-tokens`, `cache-write-tokens`, `model`, `cost-usd`, `reasoning-tokens`, and `ext` when not empty |
//! | `stop` | `reason`: `"end-turn"`, `"tool-use"`, `"max-tokens"`, `"refusal"` or `{"other": "…"}` |
//! | `thinking-signature` | `signature` |
//! | `redacted-thinking` | `data` |
//! | `custom` | `custom-type`, `data` (JSON text) |
//!
//! A blob, in an input or an output, is `{"type": "blob", "mime":
//! "image/png", "data": "<base64>"}`: `conversation.jsonl` has a `sha256`
//! there, which names a file the service does not have. The whole body is
//! held in this component's memory, several times over while it is built, and
//! so are the conversations of the last four accepted model calls, where a
//! message that several have is held once. The history is held twice, as its
//! messages and as its text. So results of tens of megabytes need a higher
//! `limits.memory_mb`.
//!
//! The service gives `output` back as it got it. It is read strictly: an
//! output with an event, part or field this version does not know, or
//! a model output without a `stop`, is refused, never read in part.
//!
//! ## `GET {url}/v1/history`: what was said before this run?
//!
//! Sent only with `history = true`, without a body. The answer is any `2xx`
//! status with the messages, oldest first:
//!
//! ```json
//! {"messages": [{"role": "user", "parts": [{"type": "text", "text": "what do my notes say?"}]},
//!               {"role": "assistant", "parts": [{"type": "text", "text": "Buy milk."}]}]}
//! ```
//!
//! A message is written as in the `input` of a model call, but a
//! `tool-result` always has its content, and may have its `status`. The order
//! of the fields and the white space are up to the service. The list may be
//! empty. Other fields
//! beside `messages` are ignored, but the messages are read strictly: a
//! role, part or field in them that this version does not know refuses the
//! whole history. A refusal may say why, as for `begin`. The
//! request is sent once and never retried; when it fails, so does the turn,
//! before the model is asked.
//!
//! # History
//!
//! Each request to the model starts with the messages the service gave,
//! before this session's own. They are part of the request only: the
//! session's conversation is not changed, and needs no grant.
//!
//! - They are put in after the context hooks below have prepared the
//!   request, so the first message of the session follows the last of the
//!   history wherever this hook stands. Only a hook that replaces the
//!   messages has to stand below, as `aw-context-compact`, which puts in
//!   those of this session: from above, it would replace the history as
//!   well. The component does not ask to stand first in this stack, since
//!   aw's default context hook, which only adds to the system prompt,
//!   always stands above the manifest's hooks.
//! - They are asked for before the first request and kept by this instance
//!   of the hook. A new instance, as after a reload, and a run that is
//!   started again ask anew, the first also when the request it gets was
//!   prepared by the instance before it. So the service gives the same
//!   history, byte for byte, as long as the run lasts: the conversation
//!   before the run, without the calls of the run itself.
//! - They are not sent back: the first model call names them as its `base`,
//!   by the chain over their bytes. A history that changed therefore makes a
//!   rerun differ, also when only its bytes did. A service that cannot find
//!   that base answers `whole`, and gets the messages in the same bytes.
//! - A message is one of the history as long as it is equal to one of them,
//!   its `status` aside. One that a hook above changed is written by this
//!   component like any other.
//! - A tool call at the end of the history without a result gets a failed
//!   one, which says what the model is told after an `unknown`: the call may
//!   have taken effect. The service does not have that message, so it is sent
//!   as a new one. The service knows better which calls began, so it should
//!   close them itself.
//!
//! # Keys
//!
//! They are the same each time the same run is started.
//!
//! - A model call is `model/<n>`, its position in the session, from 1. A
//!   position is used up once its completion is replayed or its first `end`
//!   is sent: from then on the service may have it, also when no answer
//!   said so. One that failed or was cut short is given out again, so the
//!   next attempt has the same key. Calls in flight at once get the lowest positions that are
//!   free, in the order they arrive: a run that makes model calls at once
//!   has the same keys only if they arrive in the same order.
//! - A tool call is its `id`, which a replayed completion repeats. The n-th
//!   call with one id in a session is `<id>#<n>`, from `n` = 2. A call has
//!   its number for good before its `begin` is sent, so no two calls of a
//!   session have one key, however the first ended.
//!
//! # Order
//!
//! - Nothing acts on a result that is not stored. A tool's result is
//!   returned only after `end` was acknowledged, and so are the `stop` of a
//!   completion and its events from the first `tool-call` on: a driver may
//!   make a call as soon as it reads it. The events before those, such as
//!   text and thinking, pass as they arrive.
//! - `end` is sent for a model call only when its stream ended with a
//!   `stop`. One that failed or was cut short is passed on without the
//!   events that were held back, so nobody makes a tool call of an answer
//!   the service does not have.
//! - A call the caller drops, as on Ctrl-C, is dropped here and below, and
//!   no `end` is sent.
//! - When `begin` or `end` of a tool call fails, every later call is
//!   refused, model and tool, without asking the service: the driver shows
//!   the model a failed tool call and goes on, and a run without its journal
//!   must stop. The same holds when this component itself fails, say over
//!   its memory limit, or aw is killed, during a tool call, from before its
//!   `begin` until its result is stored or its replayed result is noted: the
//!   next instance, also that of a resumed session, finds a note of it. The
//!   history is not asked for any more either. A failure around a model call
//!   ends that completion with an error, which ends the turn.
//!
//! So the state of the hook is written four times for a tool call that runs
//! or is replayed: that a call is in flight, its number, the digest of its
//! result, and that it is over. One answered `unknown`, or that the caller
//! drops, has no digest. Of calls in flight at once, only the first writes
//! that one is, and only the last that they are over.

mod history;
mod kept;
mod keys;
mod sent;
mod service;
mod wire;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::pin::pin;
use std::rc::Rc;

use aw::prelude::*;
use aw::{Effect, Error, Secret};
use serde::{Deserialize, Serialize};

use history::Earlier;
use kept::Kept;
use keys::{Ids, Position, Positions};
use sent::{Accepted, Chain};
use service::{Begun, Service};
use wire::Asking;

/// What the model is told of a call that began in an earlier run, or may
/// have, and whose outcome nobody knows.
const UNKNOWN: &str =
    "This call was cut off before its result was stored. It may have taken effect. Check before you try it again.";

/// The hook's config, as the manifest gives it.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Config {
    /// Where the service listens, such as `http://127.0.0.1:7071`. Its host
    /// and port must be granted in `permissions.http`.
    url: String,
    /// A secret sent as `Authorization: Bearer` with every request, which
    /// also tells the service which run this is. It needs an `https` URL, one
    /// on this machine, or the one `plain_http_host` names.
    token: Option<Secret<String>>,
    /// The one host and port, such as `journal.internal:7071`, to which the
    /// token may be sent over plain `http`, unencrypted: anyone on the
    /// network path can read it, and with it the run's journal. For a private
    /// network only; prefer an `https` URL. It grants nothing.
    plain_http_host: Option<String>,
    /// Which calls are recorded and replayed; the others pass through.
    #[serde(default = "both")]
    #[config(default = ["model", "tools"])]
    record: BTreeSet<Record>,
    /// Whether each request to the model starts with the messages the
    /// service has from before this run, ahead of this session's own.
    #[serde(default)]
    #[config(default = false)]
    history: bool,
    /// How long the service has to answer a request, in milliseconds,
    /// retries included.
    #[serde(default = "default_timeout_ms")]
    #[config(default = 30000)]
    timeout_ms: u64,
}

/// A kind of call to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, aw::ConfigShape)]
#[serde(rename_all = "lowercase")]
enum Record {
    Model,
    Tools,
}

fn both() -> BTreeSet<Record> {
    BTreeSet::from([Record::Model, Record::Tools])
}

fn default_timeout_ms() -> u64 {
    30_000
}

/// The hook. Clones share everything, so a completion outlives the call
/// that started it.
#[derive(Clone, Deserialize)]
#[serde(try_from = "Config")]
struct Journal {
    service: Rc<Service>,
    record: BTreeSet<Record>,
    history: bool,
    /// The conversation before this run, once the service gave it.
    earlier: Rc<RefCell<Option<Earlier>>>,
    positions: Positions,
    ids: Ids,
    /// What the service has of the model calls it accepted, which the next
    /// one leaves out. A new instance has none.
    accepted: Rc<Accepted>,
    /// The effect of each tool the hooks below listed last.
    effects: Rc<RefCell<BTreeMap<String, Effect>>>,
    kept: Kept,
}

impl TryFrom<Config> for Journal {
    type Error = String;

    fn try_from(config: Config) -> Result<Self, String> {
        if config.record.is_empty() {
            return Err("`record` names nothing to record: use \"model\", \"tools\" or both".to_string());
        }
        let service = Service::new(
            &config.url,
            config.token,
            config.plain_http_host.as_deref(),
            config.timeout_ms,
        )?;
        Ok(Self {
            ids: Ids::new(&service.tag()),
            service: Rc::new(service),
            record: config.record,
            history: config.history,
            earlier: Rc::default(),
            positions: Positions::default(),
            accepted: Rc::default(),
            effects: Rc::default(),
            kept: Kept::default(),
        })
    }
}

// Not `outermost`: aw's default context hook stands above, and may.
#[aw::hook]
impl Context for Journal {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        if !self.history {
            return next.prepare(req).await;
        }
        self.check_kept()?;
        // Asked for first, so that without it the hooks below do nothing.
        let earlier = self.earlier().await?;
        let mut req = next.prepare(req).await?;
        req.messages.splice(0..0, earlier.messages().cloned());
        Ok(req)
    }
}

#[aw::hook(outermost)]
impl Model for Journal {
    async fn complete(&self, req: Request, next: &Next<Self>) -> aw::Result<Events> {
        self.check_kept()?;
        if !self.record.contains(&Record::Model) {
            return Ok(next.complete(req).await);
        }
        // On demand, so that nothing runs, and nothing is sent, for a caller
        // that stopped reading.
        let completion = Completing {
            journal: self.clone(),
            step: Step::Begin(req),
        };
        Ok(Events::on_demand(futures::stream::unfold(completion, Completing::next)))
    }

    async fn models(&self, next: &Next<Self>) -> aw::Result<Vec<ModelInfo>> {
        next.models().await
    }
}

#[aw::hook(outermost)]
impl Tools for Journal {
    async fn list(&self, next: &Next<Self>) -> aw::Result<Vec<ToolSpec>> {
        let tools = next.list().await?;
        self.note_effects(&tools);
        Ok(tools)
    }

    async fn call(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<ToolResult> {
        self.check_kept()?;
        if !self.record.contains(&Record::Tools) {
            return next.call(call).await;
        }
        let mut work = pin!(self.tool(call, next));
        // From here on this instance failing loses the journal: the service
        // may know of a call the session does not have. It stands after the
        // work, so when the caller drops the call, that it is over is noted
        // first: a session that ends with it leaves little time.
        let in_flight = self.kept.run();
        let done = match &in_flight {
            Ok(_) => work.as_mut().await,
            Err(error) => Err(format!("the call did not run: {error}")),
        };
        // While it is still in flight, so that nothing clears the note.
        done.unwrap_or_else(|failure| {
            // The driver shows the model this error and goes on, so the
            // calls after it are what stops the run.
            self.kept.lose();
            Err(Error::Backend(failure))
        })
    }
}

impl Journal {
    /// Fails once the journal was lost around a tool call.
    fn check_kept(&self) -> aw::Result<()> {
        if self.kept.is_lost()? {
            return Err(Error::Backend(format!(
                "the journal at {} was lost during an earlier tool call, so this run cannot go on; start it again",
                self.service.url()
            )));
        }
        Ok(())
    }

    /// The conversation before this run. It is asked for once.
    async fn earlier(&self) -> aw::Result<Earlier> {
        if let Some(earlier) = &*self.earlier.borrow() {
            return Ok(earlier.clone());
        }
        let answer = self.service.history().await.map_err(Error::Backend)?;
        let given =
            wire::read_history(&answer).map_err(|reason| Error::Backend(self.service.unreadable_history(&reason)))?;
        let earlier = Earlier::new(given);
        *self.earlier.borrow_mut() = Some(earlier.clone());
        Ok(earlier)
    }

    fn note_effects(&self, tools: &[ToolSpec]) {
        *self.effects.borrow_mut() = tools.iter().map(|tool| (tool.name.clone(), tool.effect())).collect();
    }

    /// The effect of tool `name`, from the last list that passed through or
    /// a new one; `once`, the safe answer, for a tool nobody lists.
    async fn effect(&self, name: &str, next: &Next<Self>) -> Effect {
        let known = |journal: &Self| journal.effects.borrow().get(name).copied();
        if let Some(effect) = known(self) {
            return effect;
        }
        if let Ok(tools) = next.list().await {
            self.note_effects(&tools);
        }
        known(self).unwrap_or_default()
    }

    /// Runs or replays `call`. The outer error is the journal's own, the
    /// inner one that of the hooks below.
    async fn tool(&self, call: ToolCall, next: &Next<Self>) -> Result<aw::Result<ToolResult>, String> {
        let not_run = |error| format!("the call did not run: {error}");
        let numbered = self.ids.next(&call.id).map_err(not_run)?;
        let key = numbered.key();
        let effect = self.effect(&call.name, next).await;
        let begin = wire::begin_tool(&key, &call, effect).map_err(|reason| self.service.not_begun(&reason))?;
        // Before the service hears of the key, and not when the call is over:
        // a session that ends with a call it cuts off may leave no time for
        // two writes, and has to find the call over and its key used.
        numbered.take().map_err(not_run)?;
        match self.service.begin(begin).await? {
            Begun::Run => {}
            Begun::Whole => return Err(self.service.not_begun(&service::not_known("whole"))),
            Begun::Unknown => return Ok(Ok(ToolResult::error(&call.id, UNKNOWN))),
            Begun::Replay(output) => {
                let (mut result, digest) =
                    wire::read_result(output.get()).map_err(|reason| self.service.unreadable(&key, &reason))?;
                numbered.stored(digest).map_err(not_run)?;
                result.status = Some(replayed(result.status));
                return Ok(Ok(result));
            }
        }
        let id = call.id.clone();
        let outcome = next.call(call).await;
        let end = match &outcome {
            Ok(result) => wire::end_tool(&key, result),
            Err(error) => wire::end_tool(&key, &as_told(&id, error)),
        };
        let stored = match end {
            Ok((end, digest)) => self.service.end(end).await.map(|()| digest),
            Err(reason) => Err(reason),
        };
        let digest = stored.map_err(|reason| {
            format!(
                "the tool ran, but its result could not be stored in the journal at {}, so it is not passed on: {reason}",
                self.service.url()
            )
        })?;
        numbered.stored(digest).map_err(|error| {
            format!(
                "the tool ran and the journal at {} has its result, but the call could not be noted in the session, so the result is not passed on: {error}",
                self.service.url()
            )
        })?;
        Ok(outcome)
    }

    /// Asks the service about the completion of `req`.
    async fn begin(&self, req: &Request) -> aw::Result<Asked> {
        let position = self.positions.take()?;
        let key = position.key();
        let not_begun = |reason: &str| Error::Backend(self.service.not_begun(reason));
        // A new instance may get a request that one before it prepared, with
        // the history in it. It has to know the bytes the service gave that
        // in, or the conversation would have another name than in a rerun.
        let earlier = if self.history {
            Some(self.earlier().await?)
        } else {
            None
        };
        let Asking { body, whole, call } = self.model_begin(&key, req, earlier.as_ref())?;
        let mut begun = self.service.begin(body).await.map_err(Error::Backend)?;
        if matches!(begun, Begun::Whole) && !whole {
            let body = wire::begin_whole(&key, req, &call).map_err(|reason| not_begun(&reason))?;
            begun = self.service.begin(body).await.map_err(Error::Backend)?;
        }
        match begun {
            Begun::Run => {
                let asked = call.messages.chain();
                self.accepted.add(call);
                Ok(Asked::Run(position, asked))
            }
            Begun::Whole => Err(not_begun("it asked for the whole of a call that it was sent whole")),
            Begun::Unknown => Err(not_begun(
                "it answered `unknown`, which is an answer for tool calls only",
            )),
            Begun::Replay(output) => {
                self.accepted.add(call);
                let events = wire::read_events(output.get())
                    .map_err(|reason| Error::Backend(self.service.unreadable(&key, &reason)))?;
                position.used()?;
                Ok(Asked::Replay(events))
            }
        }
    }

    /// What asks about the completion of `req`.
    fn model_begin(&self, key: &str, req: &Request, earlier: Option<&Earlier>) -> aw::Result<Asking> {
        let history = earlier.map(|earlier| &*earlier.given);
        let mut results = self.ids.results();
        let mut unread = Ok(());
        let begin = wire::begin_model(key, req, &self.accepted, history, |id, digest| {
            results.key(id, digest).unwrap_or_else(|error| {
                unread = Err(error);
                None
            })
        });
        unread?;
        begin.map_err(|reason| Error::Backend(self.service.not_begun(&reason)))
    }

    /// Stores a completion of the conversation `asked` names that ended with
    /// a `stop`.
    async fn end(&self, position: Position, asked: Chain, events: &[ModelEvent]) -> aw::Result<()> {
        let unstored = |reason| {
            Error::Backend(format!(
                "the model answered, but its answer could not be stored in the journal at {}, so the run cannot act on it: {reason}",
                self.service.url()
            ))
        };
        let end = wire::end_model(&position.key(), asked, events).map_err(unstored)?;
        // Before it is sent: the service may store it and the answer be lost.
        position.used()?;
        self.service.end(end).await.map_err(unstored)
    }
}

/// The service's answer for a model call that may go on.
enum Asked {
    /// With the chain over its messages.
    Run(Position, Chain),
    Replay(Vec<ModelEvent>),
}

/// One completion on its way through the journal, as the stream of its
/// events. Dropping it drops the completion below and any request to the
/// service.
struct Completing {
    journal: Journal,
    step: Step,
}

enum Step {
    /// Nothing happened yet.
    Begin(Request),
    /// The model answers.
    Run {
        events: Events,
        position: Position,
        /// Names the conversation it answers.
        asked: Chain,
        /// Every event so far.
        seen: Vec<ModelEvent>,
        /// How many of `seen` were passed on: all before the first
        /// `tool-call`, or the `stop` without one.
        passed: usize,
    },
    /// Only these are left.
    Finish(VecDeque<ModelEvent>),
}

impl Completing {
    async fn next(mut self) -> Option<(ModelEvent, Self)> {
        loop {
            self.step = match self.step {
                Step::Begin(req) => match self.journal.begin(&req).await {
                    Ok(Asked::Run(position, asked)) => Step::Run {
                        events: aw::model::complete(req).await,
                        position,
                        asked,
                        seen: Vec::new(),
                        passed: 0,
                    },
                    Ok(Asked::Replay(events)) => Step::Finish(events.into()),
                    Err(error) => Step::Finish(VecDeque::from([ModelEvent::Error(error)])),
                },
                Step::Run {
                    mut events,
                    position,
                    asked,
                    mut seen,
                    mut passed,
                } => match events.next().await {
                    // It failed: nothing is stored, and what was held back
                    // is dropped, so that nothing acts on it.
                    Some(error @ ModelEvent::Error(_)) => Step::Finish(VecDeque::from([error])),
                    Some(event) => {
                        let hold =
                            passed < seen.len() || matches!(event, ModelEvent::ToolCall(_) | ModelEvent::Stop(_));
                        seen.push(event.clone());
                        if !hold {
                            passed += 1;
                        }
                        self.step = Step::Run {
                            events,
                            position,
                            asked,
                            seen,
                            passed,
                        };
                        if hold {
                            continue;
                        }
                        return Some((event, self));
                    }
                    // Cut short: the same.
                    None if !seen.iter().any(|event| matches!(event, ModelEvent::Stop(_))) => return None,
                    None => match self.journal.end(position, asked, &seen).await {
                        Ok(()) => Step::Finish(seen.drain(passed..).collect()),
                        Err(error) => Step::Finish(VecDeque::from([ModelEvent::Error(error)])),
                    },
                },
                Step::Finish(mut events) => {
                    let event = events.pop_front()?;
                    self.step = Step::Finish(events);
                    return Some((event, self));
                }
            };
        }
    }
}

/// The status of a replayed result, after the one it had.
fn replayed(status: Option<String>) -> String {
    match status {
        Some(status) if !status.is_empty() => format!("{status}, replayed"),
        _ => "replayed".to_string(),
    }
}

/// The result the default driver tells the model for a call that failed with
/// `error`: what is stored for it, so a replay tells the model the same.
fn as_told(id: &str, error: &Error) -> ToolResult {
    match error {
        Error::Denied(reason) => ToolResult::error(id, format!("the call was refused: {reason}")),
        error => ToolResult::error(id, error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_declaration_matches_contract() {
        assert_eq!(
            aw::__private::config_json::<Config>(),
            include_str!("config.expected.json").trim_end()
        );
    }

    #[test]
    fn a_replayed_status_follows_the_stored_one() {
        assert_eq!(replayed(Some("exit 0".into())), "exit 0, replayed");
        assert_eq!(replayed(Some(String::new())), "replayed");
        assert_eq!(replayed(None), "replayed");
    }

    #[test]
    fn a_failed_call_is_stored_as_the_model_is_told_of_it() {
        let text = |error| as_told("c", &error).text();
        assert!(as_told("c", &Error::Unsupported).is_error);
        assert_eq!(text(Error::Denied("not now".into())), "the call was refused: not now");
        assert_eq!(text(Error::InvalidInput("no `x`".into())), "invalid input: no `x`");
        assert_eq!(text(Error::Backend("it broke".into())), "it broke");
    }

    fn config(record: BTreeSet<Record>) -> Config {
        Config {
            url: "http://127.0.0.1:1".into(),
            token: None,
            plain_http_host: None,
            record,
            history: false,
            timeout_ms: 1,
        }
    }

    #[test]
    fn an_empty_record_is_refused() {
        assert_eq!(
            Journal::try_from(config(BTreeSet::new())).err().unwrap(),
            "`record` names nothing to record: use \"model\", \"tools\" or both"
        );
    }
}
