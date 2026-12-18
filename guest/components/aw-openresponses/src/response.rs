//! aw's session as Open Responses events: one response per turn, its
//! items built from the completions' events and the tool activity.
//!
//! [`Responder`] holds no I/O: it turns what happened into the lines to
//! write, so the translation is tested on its own.

use std::collections::BTreeMap;

use aw::{Deadline, Error, ModelEvent, OutputStream, Question, StopReason, ToolActivity, ToolCall, ToolUpdate, Usage};
use serde_json::{Value, json};

use crate::request::Create;

/// The state of the session's responses.
#[derive(Debug, Default)]
pub(crate) struct Responder {
    /// Makes ids unique to the session.
    pub(crate) nonce: String,
    /// The next number for an id.
    pub(crate) counter: u64,
    /// The next `sequence_number`. It counts every event of the session.
    seq: u64,
    /// The last response that completed, for `previous_response_id`.
    pub(crate) latest: Option<String>,
    /// The model the last completion was served by.
    pub(crate) model: Option<String>,
    /// The response in flight.
    current: Option<Response>,
    /// The number of the next approval request.
    approvals: u64,
}

/// A response in flight.
#[derive(Debug)]
struct Response {
    id: String,
    created_at: u64,
    request: Create,
    /// Items in output-index order, including open tool calls.
    output: Vec<Value>,
    tools: BTreeMap<String, OpenTool>,
    usage: Option<Total>,
    text: Option<Open>,
    reasoning: Option<Open>,
    /// How the last completion stopped.
    stop: Option<StopReason>,
    /// Whether the last completion or the following tool run was interrupted.
    interrupted: bool,
    /// The failure that ended the turn.
    error: Option<Error>,
}

/// An item that is still streaming.
#[derive(Debug)]
struct Open {
    id: String,
    index: usize,
    text: String,
}

/// An open tool item and the last progress values sent for it.
#[derive(Debug)]
struct OpenTool {
    index: usize,
    status: Option<String>,
    done: Option<f64>,
    deadline: Option<Deadline>,
}

/// Usage over the turn's completions.
#[derive(Debug, Default, Clone, Copy)]
struct Total {
    input: u64,
    output: u64,
    cached: u64,
    reasoning: u64,
}

/// How a response ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Completed,
    Incomplete,
    Failed,
}

impl Responder {
    pub(crate) fn new(nonce: impl Into<String>) -> Self {
        Self {
            nonce: nonce.into(),
            ..Self::default()
        }
    }

    /// Whether a response is in flight.
    pub(crate) fn in_flight(&self) -> bool {
        self.current.is_some()
    }

    /// The instructions of the response in flight.
    pub(crate) fn instructions(&self) -> Option<&str> {
        self.current.as_ref()?.request.instructions.as_deref()
    }

    fn id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}_{}_{}", self.nonce, self.counter)
    }

    fn event(&mut self, kind: &str, mut fields: Value) -> Value {
        let seq = self.seq;
        self.seq += 1;
        if let Value::Object(map) = &mut fields {
            map.insert("type".into(), kind.into());
            map.insert("sequence_number".into(), seq.into());
        }
        // `type` first, as the spec's examples write it.
        let Value::Object(map) = fields else {
            return fields;
        };
        let mut ordered = serde_json::Map::new();
        for key in ["type", "sequence_number"] {
            if let Some(value) = map.get(key) {
                ordered.insert(key.into(), value.clone());
            }
        }
        for (key, value) in map {
            if key != "type" && key != "sequence_number" {
                ordered.insert(key, value);
            }
        }
        Value::Object(ordered)
    }

    /// Starts a response: `response.created` and `response.in_progress`.
    pub(crate) fn start(&mut self, request: Create, now: u64) -> Vec<Value> {
        let id = self.id("resp");
        self.current = Some(Response {
            id,
            created_at: now,
            request,
            output: Vec::new(),
            tools: BTreeMap::new(),
            usage: None,
            text: None,
            reasoning: None,
            stop: None,
            interrupted: false,
            error: None,
        });
        let created = self.resource("in_progress", None);
        let created = self.event("response.created", json!({ "response": created }));
        let progress = self.resource("in_progress", None);
        let progress = self.event("response.in_progress", json!({ "response": progress }));
        vec![created, progress]
    }

    /// A completion starts.
    pub(crate) fn completion(&mut self) {
        if let Some(response) = &mut self.current {
            response.stop = None;
            response.interrupted = false;
        }
    }

    /// One event of the completion.
    pub(crate) fn model_event(&mut self, event: ModelEvent) -> Vec<Value> {
        let Some(response) = &mut self.current else {
            return Vec::new();
        };
        match event {
            ModelEvent::TextDelta(delta) => {
                let mut lines = self.close_reasoning();
                lines.extend(self.open_text());
                let Some(open) = self.current.as_mut().and_then(|response| response.text.as_mut()) else {
                    return lines;
                };
                open.text.push_str(&delta);
                let (id, index) = (open.id.clone(), open.index);
                lines.push(self.event(
                    "response.output_text.delta",
                    json!({"item_id": id, "output_index": index, "content_index": 0, "delta": delta, "logprobs": []}),
                ));
                lines
            }
            ModelEvent::ThinkingDelta(delta) => {
                let mut lines = self.close_text();
                lines.extend(self.open_reasoning());
                let Some(open) = self.current.as_mut().and_then(|response| response.reasoning.as_mut()) else {
                    return lines;
                };
                open.text.push_str(&delta);
                let (id, index) = (open.id.clone(), open.index);
                lines.push(self.event(
                    "response.reasoning.delta",
                    json!({"item_id": id, "output_index": index, "content_index": 0, "delta": delta}),
                ));
                lines
            }
            ModelEvent::Usage(usage) => {
                add(response.usage.get_or_insert_default(), &usage);
                if let Some(model) = usage.model {
                    self.model = Some(model);
                }
                Vec::new()
            }
            ModelEvent::Stop(reason) => {
                response.stop = Some(reason);
                Vec::new()
            }
            ModelEvent::Error(error) => {
                response.error = Some(error);
                Vec::new()
            }
            // Tool calls show once they run, as `aw:tool_call` items.
            _ => Vec::new(),
        }
    }

    /// The completion's events ended: its items are done.
    pub(crate) fn completion_ended(&mut self) -> Vec<Value> {
        let mut lines = self.close_text();
        lines.extend(self.close_reasoning());
        if let Some(response) = &mut self.current
            && response.stop.is_none()
            && response.error.is_none()
        {
            response.interrupted = true;
        }
        lines
    }

    fn item_status(&self) -> &'static str {
        match &self.current {
            Some(response) if response.error.is_some() || response.stop.is_none() => "incomplete",
            _ => "completed",
        }
    }

    fn open_text(&mut self) -> Vec<Value> {
        if self.current.as_ref().is_none_or(|response| response.text.is_some()) {
            return Vec::new();
        }
        let id = self.id("msg");
        let Some(response) = &mut self.current else {
            return Vec::new();
        };
        let index = response.output.len() + usize::from(response.reasoning.is_some());
        response.text = Some(Open {
            id: id.clone(),
            index,
            text: String::new(),
        });
        let item = json!({"type": "message", "id": id, "status": "in_progress", "role": "assistant", "content": []});
        vec![
            self.event(
                "response.output_item.added",
                json!({"output_index": index, "item": item}),
            ),
            self.event(
                "response.content_part.added",
                json!({"item_id": id, "output_index": index, "content_index": 0, "part": output_text("")}),
            ),
        ]
    }

    fn close_text(&mut self) -> Vec<Value> {
        let status = self.item_status();
        let Some(open) = self.current.as_mut().and_then(|response| response.text.take()) else {
            return Vec::new();
        };
        let part = output_text(&open.text);
        let item = json!({"type": "message", "id": open.id, "status": status, "role": "assistant", "content": [part]});
        let lines = vec![
            self.event(
                "response.output_text.done",
                json!({"item_id": open.id, "output_index": open.index, "content_index": 0, "text": open.text, "logprobs": []}),
            ),
            self.event(
                "response.content_part.done",
                json!({"item_id": open.id, "output_index": open.index, "content_index": 0, "part": part}),
            ),
            self.event(
                "response.output_item.done",
                json!({"output_index": open.index, "item": item}),
            ),
        ];
        self.push(item);
        lines
    }

    fn open_reasoning(&mut self) -> Vec<Value> {
        if self
            .current
            .as_ref()
            .is_none_or(|response| response.reasoning.is_some())
        {
            return Vec::new();
        }
        let id = self.id("rs");
        let Some(response) = &mut self.current else {
            return Vec::new();
        };
        let index = response.output.len() + usize::from(response.text.is_some());
        response.reasoning = Some(Open {
            id: id.clone(),
            index,
            text: String::new(),
        });
        let item = json!({"type": "reasoning", "id": id, "summary": [], "content": []});
        vec![
            self.event("response.output_item.added", json!({"output_index": index, "item": item})),
            self.event(
                "response.content_part.added",
                json!({"item_id": id, "output_index": index, "content_index": 0, "part": {"type": "reasoning_text", "text": ""}}),
            ),
        ]
    }

    fn close_reasoning(&mut self) -> Vec<Value> {
        let Some(open) = self.current.as_mut().and_then(|response| response.reasoning.take()) else {
            return Vec::new();
        };
        let part = json!({"type": "reasoning_text", "text": open.text});
        let item = json!({"type": "reasoning", "id": open.id, "summary": [], "content": [part]});
        let lines = vec![
            self.event(
                "response.reasoning.done",
                json!({"item_id": open.id, "output_index": open.index, "content_index": 0, "text": open.text}),
            ),
            self.event(
                "response.content_part.done",
                json!({"item_id": open.id, "output_index": open.index, "content_index": 0, "part": part}),
            ),
            self.event(
                "response.output_item.done",
                json!({"output_index": open.index, "item": item}),
            ),
        ];
        self.push(item);
        lines
    }

    fn push(&mut self, item: Value) {
        if let Some(response) = &mut self.current {
            response.output.push(item);
        }
    }

    /// What happened to a tool call, including updates to its open item. A
    /// call refused before it started (the host reports `started` only once
    /// the gates allow a call) gets its `aw:tool_call` item first, so every
    /// result follows the call it answers.
    pub(crate) fn tool(&mut self, activity: ToolActivity) -> Vec<Value> {
        if self.current.is_none() {
            return Vec::new();
        }
        match activity {
            ToolActivity::Started(call) => self.open_tool(call).into_iter().collect(),
            ToolActivity::Progress(update) => self.tool_progress(update),
            ToolActivity::Finished(run) => {
                let interrupted = run.result.is_interrupted() || run.result.status.as_deref() == Some("interrupted");
                if interrupted && let Some(response) = &mut self.current {
                    response.interrupted = true;
                }
                let status = if interrupted { "incomplete" } else { "completed" };
                let mut lines: Vec<_> = self.close_tool(&run.call.id, status).into_iter().collect();
                let result = json!({
                    "type": "aw:tool_result",
                    "id": self.id("aw_tr"),
                    "status": "completed",
                    "call_id": run.call.id,
                    "output": run.result.text(),
                    "is_error": run.result.is_error,
                    "duration_ms": run.duration_ms,
                });
                lines.extend(self.tool_result(result));
                lines
            }
            ToolActivity::Refused(refusal) => {
                let mut lines = Vec::new();
                if !self
                    .current
                    .as_ref()
                    .is_some_and(|response| response.tools.contains_key(&refusal.call.id))
                {
                    lines.extend(self.open_tool(refusal.call.clone()));
                }
                lines.extend(self.close_tool(&refusal.call.id, "completed"));
                let result = json!({
                    "type": "aw:tool_result",
                    "id": self.id("aw_tr"),
                    "status": "refused",
                    "call_id": refusal.call.id,
                    "name": refusal.call.name,
                    "output": refusal.reason,
                    "is_error": true,
                });
                lines.extend(self.tool_result(result));
                lines
            }
            _ => Vec::new(),
        }
    }

    fn open_tool(&mut self, call: ToolCall) -> Option<Value> {
        if self.current.as_ref()?.tools.contains_key(&call.id) {
            return None;
        }
        let item = json!({
            "type": "aw:tool_call",
            "id": self.id("aw_tc"),
            "status": "in_progress",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments,
        });
        let response = self.current.as_mut()?;
        let index = response.output.len();
        response.tools.insert(
            call.id,
            OpenTool {
                index,
                status: None,
                done: None,
                deadline: None,
            },
        );
        response.output.push(item.clone());
        Some(self.event(
            "response.output_item.added",
            json!({"output_index": index, "item": item}),
        ))
    }

    fn tool_progress(&mut self, update: ToolUpdate) -> Vec<Value> {
        let call_id = update.call_id;
        let progress = update.progress;
        let Some(response) = &mut self.current else {
            return Vec::new();
        };
        let Some(tool) = response.tools.get_mut(&call_id) else {
            return Vec::new();
        };
        let index = tool.index;
        let Some(item_id) = response.output.get(index).and_then(|item| item.get("id")).cloned() else {
            return Vec::new();
        };
        let status = progress.status.or_else(|| tool.status.clone());
        let done = progress.done.filter(|done| done.is_finite()).or(tool.done);
        let deadline = progress.deadline.or(tool.deadline);
        let changed = status != tool.status || done != tool.done || deadline != tool.deadline;
        tool.status.clone_from(&status);
        tool.done = done;
        tool.deadline = deadline;

        let mut lines = Vec::new();
        for chunk in progress.output {
            let stream = match chunk.stream {
                OutputStream::Stdout => "stdout",
                OutputStream::Stderr => "stderr",
                _ => continue,
            };
            lines.push(self.event(
                "aw:tool_call.output.delta",
                json!({
                    "item_id": item_id, "output_index": index, "call_id": call_id,
                    "stream": stream, "delta": chunk.text,
                }),
            ));
        }
        if changed {
            lines.push(self.event(
                "aw:tool_call.progress",
                json!({
                    "item_id": item_id, "call_id": call_id, "status": status, "done": done,
                    "deadline_ms": deadline.map(|deadline| deadline.left_ms),
                }),
            ));
        }
        lines
    }

    fn close_tool(&mut self, call_id: &str, status: &str) -> Option<Value> {
        let response = self.current.as_mut()?;
        let index = response.tools.remove(call_id)?.index;
        let item = response.output.get_mut(index)?;
        item["status"] = status.into();
        let fields = json!({"output_index": index, "item": item});
        Some(self.event("response.output_item.done", fields))
    }

    fn tool_result(&mut self, item: Value) -> Vec<Value> {
        let Some(response) = &self.current else {
            return Vec::new();
        };
        let index = response.output.len();
        let lines = vec![
            self.event(
                "response.output_item.added",
                json!({"output_index": index, "item": item}),
            ),
            self.event(
                "response.output_item.done",
                json!({"output_index": index, "item": item}),
            ),
        ];
        self.push(item);
        lines
    }

    /// A failure that ends the turn.
    pub(crate) fn failed(&mut self, error: Error) {
        if let Some(response) = &mut self.current
            && response.error.is_none()
        {
            response.error = Some(error);
        }
    }

    /// Ends the response in flight: `response.completed`,
    /// `response.incomplete` or `response.failed`. A failed response is
    /// not one to continue from.
    pub(crate) fn finish(&mut self, now: u64) -> Vec<Value> {
        let mut lines = self.close_text();
        lines.extend(self.close_reasoning());
        let Some(response) = &self.current else {
            return lines;
        };
        let (ending, incomplete) = match (&response.error, response.interrupted, &response.stop) {
            (Some(_), _, _) => (Ending::Failed, None),
            (None, true, _) => (Ending::Incomplete, Some("interrupted")),
            (None, false, Some(StopReason::MaxTokens)) => (Ending::Incomplete, Some("max_output_tokens")),
            (None, false, _) => (Ending::Completed, None),
        };
        let id = response.id.clone();
        let (status, kind) = match ending {
            Ending::Completed => ("completed", "response.completed"),
            Ending::Incomplete => ("incomplete", "response.incomplete"),
            Ending::Failed => ("failed", "response.failed"),
        };
        let resource = self.resource(status, incomplete.map(|reason| (reason, now)));
        let mut resource = resource;
        if ending == Ending::Completed {
            resource["completed_at"] = now.into();
        }
        lines.push(self.event(kind, json!({ "response": resource })));
        self.latest = (ending != Ending::Failed).then_some(id);
        self.current = None;
        lines
    }

    /// The response in flight as a `ResponseResource`.
    fn resource(&self, status: &str, incomplete: Option<(&str, u64)>) -> Value {
        let Some(response) = &self.current else {
            return Value::Null;
        };
        let request = &response.request;
        let model = self
            .model
            .clone()
            .or_else(|| request.model.clone())
            .unwrap_or_else(|| "aw".to_string());
        let usage = response.usage.map(|total| {
            json!({
                "input_tokens": total.input,
                "output_tokens": total.output,
                "total_tokens": total.input + total.output,
                "input_tokens_details": {"cached_tokens": total.cached},
                "output_tokens_details": {"reasoning_tokens": total.reasoning},
            })
        });
        let error = match (status, &response.error) {
            ("failed", Some(error)) => json!({"code": code(error), "message": error.to_string()}),
            _ => Value::Null,
        };
        json!({
            "id": response.id,
            "object": "response",
            "created_at": response.created_at,
            "completed_at": null,
            "status": status,
            "incomplete_details": incomplete.map(|(reason, _)| json!({"reason": reason})),
            "model": model,
            "previous_response_id": request.previous_response_id,
            "instructions": request.instructions,
            "output": response.output,
            "error": error,
            "tools": [],
            "tool_choice": "auto",
            "truncation": "disabled",
            "parallel_tool_calls": true,
            "text": {"format": {"type": "text"}},
            "top_p": 1.0,
            "presence_penalty": 0.0,
            "frequency_penalty": 0.0,
            "top_logprobs": 0,
            "temperature": 1.0,
            "reasoning": null,
            "usage": usage,
            "max_output_tokens": null,
            "max_tool_calls": null,
            "store": request.store,
            "background": false,
            "service_tier": "default",
            "metadata": request.metadata,
            "safety_identifier": null,
            "prompt_cache_key": null,
        })
    }

    /// An `aw:approval_request` for `question`, with its id and any tool
    /// call the gate attached. `answer` is set when aw answered it without
    /// the client.
    pub(crate) fn approval(&mut self, question: &Question, answer: Option<&str>) -> (String, Value) {
        self.approvals += 1;
        let id = format!("appr_{}", self.approvals);
        let choices: Vec<Value> = question
            .choices
            .iter()
            .map(|choice| json!({"key": choice.key, "label": choice.label}))
            .collect();
        let mut fields = json!({
            "id": id,
            "response_id": self.current.as_ref().map(|response| response.id.clone()),
            "text": question.text,
            "choices": choices,
            "default": question.default_key,
            "source": question.source,
        });
        if let Some(call) = question.tool_call() {
            let arguments = match serde_json::from_str(&call.arguments) {
                Ok(object @ Value::Object(_)) => object,
                _ => Value::String(call.arguments),
            };
            fields["tool_call"] = json!({"id": call.id, "name": call.name, "arguments": arguments});
        }
        if let Some(answer) = answer {
            fields["auto_denied"] = true.into();
            fields["choice"] = answer.into();
        }
        let line = self.event("aw:approval_request", fields);
        (id, line)
    }
}

fn output_text(text: &str) -> Value {
    json!({"type": "output_text", "text": text, "annotations": [], "logprobs": []})
}

fn add(total: &mut Total, usage: &Usage) {
    total.input += usage.input_tokens + usage.cache_read_tokens.unwrap_or(0) + usage.cache_write_tokens.unwrap_or(0);
    total.output += usage.output_tokens;
    total.cached += usage.cache_read_tokens.unwrap_or(0);
    total.reasoning += usage.reasoning_tokens.unwrap_or(0);
}

/// The `error.code` of a failed response. A hook sees the kind of the
/// failure, not aw's own `AW` code, which the host's log carries.
pub(crate) fn code(error: &Error) -> &'static str {
    match error {
        Error::Unsupported => "unsupported",
        Error::InvalidInput(_) => "invalid_input",
        Error::Backend(_) => "server_error",
        Error::Denied(_) => "denied",
        Error::Failed(_) => "hook_failed",
        Error::Unavailable(_) => "unavailable",
        _ => "server_error",
    }
}

/// The key that refuses `question`: a choice keyed or labelled no or deny,
/// else none.
pub(crate) fn refusal(question: &Question) -> Option<String> {
    question
        .choices
        .iter()
        .find(|choice| {
            let key = choice.key.to_ascii_lowercase();
            let label = choice.label.to_ascii_lowercase();
            matches!(key.as_str(), "n" | "no" | "deny") || label.starts_with("no") || label.starts_with("deny")
        })
        .map(|choice| choice.key.clone())
}

#[cfg(test)]
mod tests {
    use aw::{ToolProgress, ToolRefusal, ToolResult, ToolRun};

    use super::*;
    use crate::request::{ClientLine, parse};

    fn request(line: &str) -> Create {
        match parse(line, true) {
            Ok(ClientLine::Create(create)) => create,
            other => panic!("{other:?}"),
        }
    }

    fn types(lines: &[Value]) -> Vec<&str> {
        lines.iter().map(|line| line["type"].as_str().unwrap_or("?")).collect()
    }

    #[test]
    fn a_turn_streams_a_message_and_completes_with_its_usage() {
        let mut responder = Responder::new("n");
        let mut lines = responder.start(
            request(r#"{"type":"response.create","input":"hi","metadata":{"k":"v"}}"#),
            100,
        );
        responder.completion();
        for event in [
            ModelEvent::ThinkingDelta("hm".into()),
            ModelEvent::TextDelta("Hel".into()),
            ModelEvent::TextDelta("lo".into()),
            ModelEvent::Usage(
                Usage::new(10, 5)
                    .with_cache(Some(4), None)
                    .with_reasoning_tokens(2)
                    .with_model("m1"),
            ),
            ModelEvent::Stop(StopReason::EndTurn),
        ] {
            lines.extend(responder.model_event(event));
        }
        lines.extend(responder.completion_ended());
        lines.extend(responder.finish(105));
        assert_eq!(
            types(&lines),
            [
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.content_part.added",
                "response.reasoning.delta",
                "response.reasoning.done",
                "response.content_part.done",
                "response.output_item.done",
                "response.output_item.added",
                "response.content_part.added",
                "response.output_text.delta",
                "response.output_text.delta",
                "response.output_text.done",
                "response.content_part.done",
                "response.output_item.done",
                "response.completed",
            ]
        );
        let sequence: Vec<u64> = lines
            .iter()
            .filter_map(|line| line["sequence_number"].as_u64())
            .collect();
        assert_eq!(sequence, (0..16).collect::<Vec<_>>());
        let done = &lines[15]["response"];
        assert_eq!(done["status"], "completed");
        assert_eq!(done["completed_at"], 105);
        assert_eq!(done["model"], "m1");
        assert_eq!(done["metadata"], json!({"k": "v"}));
        assert_eq!(done["output"][1]["content"][0]["text"], "Hello");
        assert_eq!(done["output"][1]["id"], lines[8]["item"]["id"]);
        assert_eq!(lines[10]["output_index"], 1);
        assert_eq!(
            done["usage"],
            json!({"input_tokens": 14, "output_tokens": 5, "total_tokens": 19,
                   "input_tokens_details": {"cached_tokens": 4},
                   "output_tokens_details": {"reasoning_tokens": 2}})
        );
        assert_eq!(responder.latest.as_deref(), done["id"].as_str());
        assert!(!responder.in_flight());
    }

    #[test]
    fn tool_activity_matches_the_open_responses_golden() {
        let mut responder = Responder::new("n");
        responder.start(request(r#"{"type":"response.create","input":"ls"}"#), 1);
        let call = ToolCall::new("c1", "list", "{}");
        let mut lines = responder.tool(ToolActivity::Started(call.clone()));
        let progress = ToolProgress::new()
            .with_status("reading")
            .with_done(0.25)
            .with_deadline(Deadline::new(750, 1000));
        lines.extend(
            responder.tool(ToolActivity::Progress(ToolUpdate::new(
                &call.id,
                progress
                    .clone()
                    .with_output(OutputStream::Stdout, "5%\r10%")
                    .with_output(OutputStream::Stderr, "warning\n"),
            ))),
        );
        assert!(
            responder
                .tool(ToolActivity::Progress(ToolUpdate::new(&call.id, progress)))
                .is_empty()
        );
        lines.extend(responder.tool(ToolActivity::Progress(ToolUpdate::new(
            &call.id,
            ToolProgress::new().with_done(0.5),
        ))));
        lines.extend(responder.tool(ToolActivity::Finished(ToolRun::new(
            call,
            ToolResult::ok("c1", "a\nb"),
            7,
        ))));
        assert!(
            responder
                .tool(ToolActivity::Progress(ToolUpdate::new(
                    "c1",
                    ToolProgress::new().with_status("late")
                )))
                .is_empty()
        );

        let refused = ToolCall::new("c2", "list", "{}");
        lines.extend(responder.tool(ToolActivity::Started(refused.clone())));
        lines.extend(responder.tool(ToolActivity::Refused(ToolRefusal::new(refused, "denied by the gate"))));

        let interrupted = ToolCall::new("c3", "list", "{}");
        lines.extend(responder.tool(ToolActivity::Started(interrupted.clone())));
        lines.extend(responder.tool(ToolActivity::Finished(ToolRun::new(
            interrupted,
            ToolResult::error("c3", "[interrupted by the user]").with_status("interrupted"),
            9,
        ))));
        let golden: Vec<Value> = include_str!("../tests/tool-progress.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines, golden);

        let end = responder.finish(2).remove(0);
        assert_eq!(end["type"], "response.incomplete");
        let output = end["response"]["output"].as_array().unwrap();
        let done_items: Vec<_> = lines
            .iter()
            .filter(|line| line["type"] == "response.output_item.done")
            .map(|line| line["item"].clone())
            .collect();
        assert_eq!(*output, done_items);
    }

    #[test]
    fn a_call_refused_before_it_started_still_gets_its_call_item() {
        let mut responder = Responder::new("n");
        responder.start(request(r#"{"type":"response.create","input":"ls"}"#), 1);
        let call = ToolCall::new("c1", "list", r#"{"dir":"."}"#);
        let lines = responder.tool(ToolActivity::Refused(ToolRefusal::new(call, "the user said no")));
        assert_eq!(
            types(&lines),
            [
                "response.output_item.added",
                "response.output_item.done",
                "response.output_item.added",
                "response.output_item.done"
            ]
        );
        assert_eq!(lines[0]["item"]["type"], "aw:tool_call");
        assert_eq!(lines[0]["item"]["call_id"], "c1");
        assert_eq!(lines[0]["item"]["arguments"], r#"{"dir":"."}"#);
        assert_eq!(lines[1]["item"]["status"], "completed");
        assert_eq!(lines[0]["output_index"], 0);
        assert_eq!(lines[2]["item"]["type"], "aw:tool_result");
        assert_eq!(lines[3]["item"]["status"], "refused");
        assert_eq!(lines[2]["output_index"], 1);
    }

    #[test]
    fn a_call_the_host_reports_interrupted_leaves_the_response_incomplete() {
        let mut responder = Responder::new("n");
        responder.start(request(r#"{"type":"response.create","input":"ls"}"#), 1);
        responder.model_event(ModelEvent::Stop(StopReason::ToolUse));
        responder.completion_ended();
        let call = ToolCall::new("c1", "list", "{}");
        responder.tool(ToolActivity::Started(call.clone()));
        responder.tool(ToolActivity::Finished(ToolRun::new(
            call,
            ToolResult::interrupted("c1"),
            350,
        )));
        let lines = responder.finish(2);
        assert_eq!(lines[0]["type"], "response.incomplete");
        assert_eq!(lines[0]["response"]["incomplete_details"]["reason"], "interrupted");
    }

    #[test]
    fn a_failed_turn_fails_the_response_and_is_not_continued_from() {
        let mut responder = Responder::new("n");
        responder.latest = Some("resp_old".into());
        responder.start(request(r#"{"type":"response.create","input":"x"}"#), 1);
        responder.completion();
        let mut lines = responder.model_event(ModelEvent::TextDelta("par".into()));
        lines.extend(responder.model_event(ModelEvent::Error(Error::Unavailable("overloaded".into()))));
        lines.extend(responder.completion_ended());
        lines.extend(responder.finish(2));
        let last = lines.last().cloned().unwrap_or_default();
        assert_eq!(last["type"], "response.failed");
        assert_eq!(last["response"]["error"]["code"], "unavailable");
        assert_eq!(last["response"]["output"][0]["status"], "incomplete");
        assert_eq!(responder.latest, None);
    }

    #[test]
    fn an_interrupted_or_truncated_turn_is_incomplete() {
        let mut responder = Responder::new("n");
        responder.start(request(r#"{"type":"response.create","input":"x"}"#), 1);
        responder.completion();
        responder.model_event(ModelEvent::TextDelta("a".into()));
        responder.completion_ended();
        let lines = responder.finish(2);
        let last = lines.last().cloned().unwrap_or_default();
        assert_eq!(last["type"], "response.incomplete");
        assert_eq!(last["response"]["incomplete_details"]["reason"], "interrupted");
        assert!(responder.latest.is_some());

        responder.start(request(r#"{"type":"response.create","input":"x"}"#), 3);
        responder.completion();
        responder.model_event(ModelEvent::Stop(StopReason::MaxTokens));
        responder.completion_ended();
        let lines = responder.finish(4);
        assert_eq!(
            lines[0]["response"]["incomplete_details"]["reason"],
            "max_output_tokens"
        );
    }

    #[test]
    fn approvals_are_numbered_and_refused_with_the_no_choice() {
        let question = Question::new("Run `rm`?")
            .choice("y", "Yes")
            .choice("n", "No")
            .default_choice("n");
        assert_eq!(refusal(&question).as_deref(), Some("n"));
        assert_eq!(refusal(&Question::new("?").choice("a", "Apple")), None);
        let mut responder = Responder::new("n");
        let (id, line) = responder.approval(&question, Some("n"));
        assert_eq!(id, "appr_1");
        assert_eq!(line["type"], "aw:approval_request");
        assert_eq!(line["auto_denied"], true);
        assert_eq!(line["choices"][1], json!({"key": "n", "label": "No"}));
        let (id, line) = responder.approval(&question, None);
        assert_eq!(id, "appr_2");
        assert_eq!(line.get("auto_denied"), None);
        assert_eq!(line.get("tool_call"), None);
    }

    #[test]
    fn approval_requests_include_the_full_tool_call() {
        let content = "full content\nwith \u{1b}[31m".repeat(300);
        let arguments = json!({"path": "notes.txt", "content": content});
        let call = ToolCall::new("c1", "write_file", arguments.to_string());
        let question = Question::new("Allow write_file?\n  content = \"…\" (6.7 KB, truncated)").with_tool_call(&call);
        let mut responder = Responder::new("n");
        for answer in [None, Some("n")] {
            let (_, line) = responder.approval(&question, answer);
            assert_eq!(line["text"], question.text);
            assert_eq!(
                line["tool_call"],
                json!({"id": "c1", "name": "write_file", "arguments": arguments})
            );
            assert!(!line.to_string().contains('\u{1b}'));
        }
    }

    #[test]
    fn approval_requests_keep_non_object_arguments_as_text() {
        let mut responder = Responder::new("n");
        for arguments in ["[1, 2]", "not JSON"] {
            let call = ToolCall::new("c1", "test", arguments);
            let question = Question::new("Allow test?").with_tool_call(&call);
            let (_, line) = responder.approval(&question, None);
            assert_eq!(line["tool_call"]["arguments"], arguments);
        }
    }
}
