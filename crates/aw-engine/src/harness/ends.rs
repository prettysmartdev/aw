//! The neighbours of a hook under test: scripted answers for every call it
//! makes into another stack, each one recorded.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::hooks::{
    CheckRequest, Decision, HookError, LifecycleEvent, Message, ModelEvent, Part, Question, Rendered, Request,
    ResultPart, Role, ToolActivity, ToolCall, ToolResult, ToolSpec,
};
use crate::{LiveHook, StackEnds};
use futures::future::BoxFuture;
use serde::Serialize;

use super::transcript::Transcript;

/// A tool the scripted tools stack offers, and what calling it returns.
#[derive(Debug, Clone)]
pub(crate) struct ScriptedTool {
    pub(crate) spec: ToolSpec,
    pub(crate) result: String,
}

/// Where the scripted model's answers come from.
pub(crate) enum ModelSource {
    /// The completions of a transcript, in order.
    Transcript(VecDeque<Vec<ModelEvent>>),
    /// A live model stack, whose answers are recorded into a transcript.
    Live(LiveHook),
}

/// Everything the neighbours script and everything they saw.
pub(crate) struct Script {
    pub(crate) input: VecDeque<String>,
    pub(crate) model: ModelSource,
    pub(crate) tools: Vec<ScriptedTool>,
}

/// The scripted neighbours of one hook.
pub(crate) struct Neighbours {
    script: Mutex<Script>,
    record: Arc<Record>,
    recorded: Mutex<Transcript>,
}

/// The record of a hook's calls and its neighbours', one line each.
#[derive(Default)]
pub(crate) struct Record {
    lines: Mutex<Vec<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `value` as one line of JSON.
pub(crate) fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|error| format!("<{error}>"))
}

impl Record {
    pub(crate) fn push(&self, line: String) {
        lock(&self.lines).push(line);
    }

    pub(crate) fn text(&self) -> String {
        lock(&self.lines).iter().map(|line| format!("{line}\n")).collect()
    }

    /// Records a neighbour's call and its answer.
    fn neighbour<T: Serialize>(&self, call: &str, params: Option<String>, answer: &Result<T, HookError>) {
        let params = params.map(|params| format!(" {params}")).unwrap_or_default();
        self.push(format!("  > {call}{params}"));
        self.push(format!("  < {}", json(answer)));
    }
}

impl Neighbours {
    pub(crate) fn new(script: Script, record: Arc<Record>) -> Self {
        Self {
            script: Mutex::new(script),
            record,
            recorded: Mutex::new(Transcript::default()),
        }
    }

    /// The completions a live model gave.
    pub(crate) fn recorded(&self) -> Transcript {
        lock(&self.recorded).clone()
    }

    /// The model's answer to the next completion.
    async fn completion(&self, request: Request) -> Vec<ModelEvent> {
        let live = match &mut lock(&self.script).model {
            ModelSource::Transcript(completions) => {
                return completions.pop_front().unwrap_or_else(|| {
                    vec![ModelEvent::Error(HookError::Unavailable(
                        "the transcript has no more completions".to_string(),
                    ))]
                });
            }
            ModelSource::Live(hook) => hook.clone(),
        };
        let events = live
            .complete(request)
            .await
            .unwrap_or_else(|failure| vec![ModelEvent::Error(HookError::Failed(failure.to_string()))]);
        lock(&self.recorded).completions.push(events.clone());
        events
    }
}

impl StackEnds for Neighbours {
    fn next(self: Arc<Self>) -> BoxFuture<'static, Result<Option<Message>, HookError>> {
        Box::pin(async move {
            let line = lock(&self.script).input.pop_front();
            let answer = Ok(line.map(|line| Message {
                role: Role::User,
                parts: vec![Part::Text(line)],
            }));
            self.record.neighbour("input.next", None, &answer);
            answer
        })
    }

    fn prepare(self: Arc<Self>, request: Request) -> BoxFuture<'static, Result<Request, HookError>> {
        Box::pin(async move {
            self.record.push(format!("  > context.prepare {}", json(&request)));
            self.record.push("  < unchanged".to_string());
            Ok(request)
        })
    }

    fn complete(self: Arc<Self>, request: Request) -> BoxFuture<'static, Vec<ModelEvent>> {
        Box::pin(async move {
            let params = json(&request);
            let events = self.completion(request).await;
            self.record.push(format!("  > model.complete {params}"));
            self.record.push(format!("  < {}", json(&events)));
            events
        })
    }

    fn list(self: Arc<Self>) -> BoxFuture<'static, Result<Vec<ToolSpec>, HookError>> {
        Box::pin(async move {
            let tools: Vec<ToolSpec> = lock(&self.script).tools.iter().map(|tool| tool.spec.clone()).collect();
            let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
            self.record.push("  > tools.list".to_string());
            self.record.push(format!("  < {}", json(&names)));
            Ok(tools)
        })
    }

    fn call(self: Arc<Self>, call: ToolCall) -> BoxFuture<'static, Result<ToolResult, HookError>> {
        Box::pin(async move {
            let result = lock(&self.script)
                .tools
                .iter()
                .find(|tool| tool.spec.name == call.name)
                .map(|tool| tool.result.clone());
            let answer = match result {
                Some(content) => Ok(ToolResult {
                    call_id: call.id.clone(),
                    content: vec![ResultPart::Text(content)],
                    is_error: false,
                    status: None,
                    ext: Vec::new(),
                }),
                None => Err(crate::ends::unknown_tool(&call)),
            };
            self.record.neighbour("tools.call", Some(json(&call)), &answer);
            answer
        })
    }

    fn check(self: Arc<Self>, request: CheckRequest) -> BoxFuture<'static, Result<Decision, HookError>> {
        Box::pin(async move {
            let params = json(&request);
            let answer = Ok(Decision::Allow(request.call));
            self.record.neighbour("gate.check", Some(params), &answer);
            answer
        })
    }

    fn ask(self: Arc<Self>, question: Question) -> BoxFuture<'static, Result<String, HookError>> {
        Box::pin(async move {
            let answer = question
                .default_key
                .clone()
                .or_else(|| question.choices.first().map(|choice| choice.key.clone()))
                .ok_or(HookError::Unsupported);
            self.record.neighbour("prompt.ask", Some(json(&question)), &answer);
            answer
        })
    }

    fn render(self: Arc<Self>, events: Vec<ModelEvent>) -> BoxFuture<'static, Result<Rendered, HookError>> {
        Box::pin(async move {
            let params = json(&events);
            // Like every output hook, a completion that failed fails the
            // message with its error.
            let failed = events.iter().find_map(|event| match event {
                ModelEvent::Error(error) => Some(error.clone()),
                _ => None,
            });
            let answer = match failed {
                Some(error) => Err(error),
                None => Ok(rendered(events)),
            };
            self.record.neighbour("output.render", Some(params), &answer);
            answer
        })
    }

    fn show_tool(self: Arc<Self>, activity: ToolActivity) -> BoxFuture<'static, Result<(), HookError>> {
        Box::pin(async move {
            self.record
                .neighbour("output.show-tool", Some(json(&steady(activity))), &Ok(()));
            Ok(())
        })
    }

    fn notify(self: Arc<Self>, event: LifecycleEvent) -> BoxFuture<'static, Result<(), HookError>> {
        Box::pin(async move {
            self.record.neighbour("lifecycle.notify", Some(json(&event)), &Ok(()));
            Ok(())
        })
    }
}

/// `activity` without its duration, which differs from run to run.
pub(crate) fn steady(activity: ToolActivity) -> ToolActivity {
    match activity {
        ToolActivity::Finished(mut run) => {
            run.duration_ms = 0;
            ToolActivity::Finished(run)
        }
        other => other,
    }
}

/// The assistant message a stream of events makes, as an output hook
/// renders it.
fn rendered(events: Vec<ModelEvent>) -> Rendered {
    let mut text = String::new();
    let mut calls = Vec::new();
    for event in events {
        match event {
            ModelEvent::TextDelta(delta) => text.push_str(&delta),
            ModelEvent::ToolCall(call) => calls.push(call),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    parts.extend(calls.iter().cloned().map(Part::ToolCall));
    Rendered {
        message: Message {
            role: Role::Assistant,
            parts,
        },
        calls,
    }
}
