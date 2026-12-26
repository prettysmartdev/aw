//! `aw-journal` against a loopback service: what it asks and stores, what
//! it replays, what it refuses, and that nothing acts on a result the
//! service does not have. The first half runs the hook alone, the second
//! whole sessions.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use aw_test::hooks::{
    Blob, HookError, Message, ModelEvent, Part, Request, ResultPart, Role, StopReason, ToolCall, ToolResult, ToolSpec,
    Usage,
};
use aw_test::{
    FakeAnthropic, FakeJournal, Harness, JournalAnswer, JournalRequest, MANIFEST_HEADER, Reply, Run, Running,
    ScriptedTerminal, TestHome, Transcript, component, hook,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TOKEN: &str = "t0k3n-of-this-run";
const UNKNOWN: &str =
    "This call was cut off before its result was stored. It may have taken effect. Check before you try it again.";

// ---- the hook alone

fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

/// The journal hook, not started, granted `address`, with `config` (TOML)
/// besides its `url` and a token, over a model answering `completions` and
/// the tools `read` (pure) and `write` (nothing declared).
fn harness(address: &str, config: &str, completions: Vec<Vec<ModelEvent>>) -> Harness {
    let config = format!("url = \"http://{address}\"\ntoken = {{ env = \"JOURNAL_TOKEN\" }}\n{config}");
    Harness::load(component("aw-journal"))
        .unwrap()
        .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(config.parse().unwrap())
        .with_permissions(
            format!("http = [\"{address}\"]\nschemes = [\"http\"]\nenv = []")
                .parse()
                .unwrap(),
        )
        .with_var("JOURNAL_TOKEN", TOKEN)
        .with_model(Transcript::from(completions))
        .with_tool(tool("read", Some("\"pure\"")), "buy milk")
        .with_tool(tool("write", None), "written")
}

async fn start(journal: &FakeJournal, config: &str, completions: Vec<Vec<ModelEvent>>) -> Running {
    harness(journal.address(), config, completions)
        .start()
        .await
        .unwrap_or_else(|error| panic!("{error}"))
}

fn tool(name: &str, effect: Option<&str>) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: "A tool.".into(),
        input_schema: r#"{"type":"object"}"#.into(),
        ext: effect
            .map(|effect| ("aw.effect".to_string(), effect.to_string()))
            .into_iter()
            .collect(),
    }
}

fn asked(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: r#"{"path": "notes.txt"}"#.into(),
    }
}

async fn call(hook: &mut Running, id: &str, name: &str) -> Result<ToolResult, HookError> {
    hook.call_tool(asked(id, name)).await.unwrap()
}

/// The message of the error a tool call fails with, which is `backend`.
async fn call_error(hook: &mut Running, id: &str) -> String {
    match call(hook, id, "read").await.unwrap_err() {
        HookError::Backend(message) => message,
        other => panic!("{other:?}"),
    }
}

async fn complete(hook: &mut Running) -> Vec<ModelEvent> {
    ask(hook, &[]).await
}

/// A completion of the conversation `messages`.
async fn ask(hook: &mut Running, messages: &[Message]) -> Vec<ModelEvent> {
    ask_as(hook, "Be brief.", &[], messages).await
}

/// The same, with this system prompt and these tools.
async fn ask_as(hook: &mut Running, system: &str, tools: &[ToolSpec], messages: &[Message]) -> Vec<ModelEvent> {
    let mut request = request(messages.to_vec());
    request.system = vec![system.into()];
    request.tools = tools.to_vec();
    hook.complete(request).await.unwrap()
}

fn request(messages: Vec<Message>) -> Request {
    Request {
        system: vec!["Be brief.".into()],
        messages,
        tools: Vec::new(),
        params: Vec::new(),
        meta: Vec::new(),
    }
}

/// The message of the `backend` error a completion consists of.
async fn completion_error(hook: &mut Running) -> String {
    match complete(hook).await.as_slice() {
        [ModelEvent::Error(HookError::Backend(message))] => message.clone(),
        other => panic!("{other:?}"),
    }
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text.into())],
    }
}

/// The message that tells the model `result`.
fn told(result: &ToolResult) -> Message {
    Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult(result.clone())],
    }
}

/// Every `begin` of a model call so far.
fn asked_for(journal: &FakeJournal) -> Vec<JournalRequest> {
    let mut requests = journal.requests();
    requests.retain(|request| request.function == "begin" && request.body["kind"] == "model");
    requests
}

/// How many messages a model call builds on and what is new in it, in short:
/// `2+: user, tool` for two messages after the first two.
fn delta(request: &JournalRequest) -> String {
    let messages = &request.body["input"]["messages"];
    let count = messages["base"]["count"].as_u64().unwrap_or_default();
    assert_eq!(count == 0, messages["base"].is_null(), "{messages}");
    let new = messages["new"].as_array().unwrap();
    let roles: Vec<&str> = new.iter().map(|message| message["role"].as_str().unwrap()).collect();
    format!("{count}+: {}", roles.join(", "))
}

/// Whether a model call has the content of `system` and of `tools`.
fn setup(request: &JournalRequest) -> (bool, bool) {
    let input = &request.body["input"];
    assert!(input["system_sha256"].is_string() && input["tools_sha256"].is_string());
    (!input["system"].is_null(), !input["tools"].is_null())
}

fn deltas(journal: &FakeJournal) -> Vec<String> {
    asked_for(journal).iter().map(delta).collect()
}

/// The texts of the user messages the service has for `request`.
fn texts(request: &JournalRequest) -> Vec<&str> {
    let messages = request.messages.iter();
    messages
        .map(|message| message["parts"][0]["text"].as_str().unwrap())
        .collect()
}

/// The first part of the last message of `request`, as it was sent.
fn last_part(request: &JournalRequest) -> Value {
    request.body["input"]["messages"]["new"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["parts"][0]
        .clone()
}

fn reference(id: &str, key: &str) -> Value {
    json!({"type": "tool-result", "call-id": id, "stored": key})
}

fn sha256(text: &str) -> String {
    let hash = Sha256::digest(text);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn say(text: &str) -> ModelEvent {
    ModelEvent::TextDelta(text.into())
}

fn stop() -> ModelEvent {
    ModelEvent::Stop(StopReason::EndTurn)
}

fn text(result: &ToolResult) -> &str {
    match result.content.as_slice() {
        [ResultPart::Text(text)] => text,
        other => panic!("{other:?}"),
    }
}

fn lost(journal: &FakeJournal) -> String {
    format!(
        "the journal at {} was lost during an earlier tool call, so this run cannot go on; start it again",
        journal.url()
    )
}

fn stored_result(text: &str, status: Value) -> Value {
    json!({"call-id": "c1", "content": [{"type": "text", "text": text}], "is-error": false, "status": status})
}

#[test]
fn a_tool_call_runs_and_its_result_is_stored_before_it_is_returned() {
    let journal = FakeJournal::start();
    journal.script(|request| {
        (request.function == "end").then(|| JournalAnswer::stored().after(Duration::from_millis(400)))
    });
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        let result = call(&mut hook, "c1", "read").await.unwrap();
        let returned = Instant::now();
        assert_eq!((text(&result), result.status.as_deref()), ("buy milk", None));
        assert_eq!(journal.lines(), ["begin c1", "end c1"]);
        let end = journal.requests()[1].at;
        assert!(
            returned - end >= Duration::from_millis(400),
            "returned before the end was acknowledged"
        );
    });
    let mut begin = journal.requests()[0].body.clone();
    let hash = begin.as_object_mut().unwrap().remove("input_sha256").unwrap();
    assert_eq!(hash.as_str().unwrap().len(), 64);
    assert_eq!(
        begin,
        json!({
            "kind": "tool", "key": "c1", "name": "read", "effect": "pure",
            "input": {"id": "c1", "name": "read", "arguments": {"path": "notes.txt"}},
        })
    );
    assert_eq!(
        journal.requests()[1].body,
        json!({"kind": "tool", "key": "c1", "output": stored_result("buy milk", Value::Null)})
    );
    for request in journal.requests() {
        assert_eq!(request.authorization, Some(format!("Bearer {TOKEN}")));
    }
}

#[test]
fn a_tool_that_declares_no_effect_or_is_not_listed_may_run_once() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        call(&mut hook, "c1", "write").await.unwrap();
        let error = call(&mut hook, "c2", "gone").await.unwrap_err();
        let effects: Vec<_> = journal
            .requests()
            .iter()
            .filter(|request| request.function == "begin")
            .map(|request| request.body["effect"].clone())
            .collect();
        assert_eq!(effects, ["once", "once"]);

        // The failure of the tools below is stored as the model is told of
        // it, and passed on as it is.
        let stored = journal.output("c2").unwrap();
        assert_eq!(stored["is-error"], true);
        let told = stored["content"][0]["text"].as_str().unwrap().to_string();
        assert!(format!("{error:?}").contains("gone"), "{error:?}");
        assert!(told.contains("gone"), "{told}");
    });
}

#[test]
fn a_completion_is_stored_with_its_stop_and_the_next_has_the_next_key() {
    let journal = FakeJournal::start();
    let usage = Usage {
        input_tokens: 12,
        output_tokens: 3,
        cache_read_tokens: None,
        cache_write_tokens: None,
        model: Some("m-1".into()),
        cost_usd: None,
        reasoning_tokens: None,
        ext: Vec::new(),
    };
    let first = vec![say("Hel"), say("lo."), ModelEvent::Usage(usage), stop()];
    // What follows the stop is held back with it, and kept.
    let second = vec![say("Bye."), stop(), say("!")];
    block(async {
        let mut hook = start(&journal, "", vec![first.clone(), second.clone()]).await;
        assert_eq!(complete(&mut hook).await, first);
        assert_eq!(complete(&mut hook).await, second);
    });
    assert_eq!(
        journal.lines(),
        ["begin model/1", "end model/1", "begin model/2", "end model/2"]
    );
    let begin = &journal.requests()[0].body;
    assert_eq!((&begin["kind"], &begin["name"]), (&json!("model"), &Value::Null));
    assert_eq!(begin["effect"], Value::Null);
    assert_eq!(
        begin["input"],
        json!({"system": ["Be brief."], "system_sha256": sha256(r#"["Be brief."]"#),
               "messages": {"base": null, "new": [], "sha256": "0".repeat(64)},
               "tools": [], "tools_sha256": sha256("[]"), "params": [], "meta": []})
    );
    assert_eq!(
        journal.output("model/1").unwrap(),
        json!([
            {"type": "text-delta", "text": "Hel"},
            {"type": "text-delta", "text": "lo."},
            {"type": "usage", "input-tokens": 12, "output-tokens": 3, "cache-read-tokens": null,
             "cache-write-tokens": null, "model": "m-1", "cost-usd": null, "reasoning-tokens": null},
            {"type": "stop", "reason": "end-turn"},
        ])
    );
}

#[test]
fn stored_calls_are_replayed_without_running() {
    let journal = FakeJournal::start();
    journal.store("c1", stored_result("old", json!("exit 0")));
    journal.store("c2", stored_result("older", Value::Null));
    journal.store(
        "model/1",
        json!([{"type": "text-delta", "text": "As before."}, {"type": "stop", "reason": "end-turn"}]),
    );
    block(async {
        let mut hook = start(&journal, "", vec![vec![say("New."), stop()]]).await;
        let result = call(&mut hook, "c1", "read").await.unwrap();
        assert_eq!(
            (text(&result), result.status.as_deref()),
            ("old", Some("exit 0, replayed"))
        );
        let result = call(&mut hook, "c2", "read").await.unwrap();
        assert_eq!((text(&result), result.status.as_deref()), ("older", Some("replayed")));
        assert_eq!(complete(&mut hook).await, [say("As before."), stop()]);
        assert_eq!(complete(&mut hook).await, [say("New."), stop()]);

        let record = hook.record();
        assert!(!record.contains("> tools.call"), "{record}");
        assert_eq!(record.matches("> model.complete").count(), 1, "{record}");
    });
    assert_eq!(
        journal.lines(),
        ["begin c1", "begin c2", "begin model/1", "begin model/2", "end model/2"]
    );
}

#[test]
fn a_large_blob_is_replayed_and_a_large_result_stored() {
    let journal = FakeJournal::start();
    // Three megabytes of zeros, in base64.
    let zeros = "AAAA".repeat(1024 * 1024);
    journal.store(
        "c1",
        json!({"call-id": "c1", "content": [{"type": "blob", "mime": "image/png", "data": zeros}],
               "is-error": false, "status": null}),
    );
    let long = "é".repeat(2 * 1024 * 1024);
    block(async {
        let mut hook = harness(journal.address(), "", Vec::new())
            .with_tool(tool("long", None), long.clone())
            .start()
            .await
            .unwrap();
        let result = call(&mut hook, "c1", "read").await.unwrap();
        let [ResultPart::Blob(blob)] = result.content.as_slice() else {
            panic!("not one blob");
        };
        assert_eq!(blob.mime, "image/png");
        assert!(blob.data.len() == 3 * 1024 * 1024 && blob.data.iter().all(|byte| *byte == 0));

        assert!(text(&call(&mut hook, "c2", "long").await.unwrap()) == long);
        assert!(journal.output("c2").unwrap()["content"][0]["text"] == long.as_str());
    });
}

#[test]
fn an_unknown_tool_call_is_a_failed_result_and_the_run_goes_on() {
    let journal = FakeJournal::start();
    journal.script(|request| (request.key() == "c1").then(JournalAnswer::unknown));
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        let result = call(&mut hook, "c1", "read").await.unwrap();
        assert_eq!((text(&result), result.is_error), (UNKNOWN, true));
        assert_eq!((result.call_id.as_str(), result.status.as_deref()), ("c1", None));
        assert_eq!(text(&call(&mut hook, "c2", "read").await.unwrap()), "buy milk");
    });
    assert_eq!(journal.lines(), ["begin c1", "begin c2", "end c2"]);
}

/// Answers to `begin` that let nothing run, and what the user reads after
/// "the call did not run, because the journal at … did not accept it: ".
fn refusals() -> Vec<(JournalAnswer, &'static str)> {
    let answer = |body: &str| JournalAnswer::Status(200, body.to_string());
    vec![
        (
            JournalAnswer::refused(401, "no run has this token"),
            "it answered HTTP 401: no run has this token",
        ),
        (
            JournalAnswer::refused(409, "the prompt is not the one this run started with"),
            "it answered HTTP 409: the prompt is not the one this run started with",
        ),
        (
            JournalAnswer::Status(500, "<html>oops</html>".into()),
            "it answered HTTP 500",
        ),
        (
            JournalAnswer::run().after(Duration::from_secs(5)),
            "it did not answer within 1500 ms",
        ),
        (
            answer("ok"),
            "its answer cannot be read: expected value at line 1 column 1",
        ),
        (
            answer(r#"{"action":"skip"}"#),
            "it answered with the action `skip`, which this aw does not know",
        ),
        (
            answer(r#"{"action":"replay"}"#),
            "it answered `replay` without an `output`",
        ),
        (
            JournalAnswer::refused(403, &format!("{TOKEN} has expired")),
            "it answered HTTP 403: <redacted> has expired",
        ),
        (
            answer(&json!({"action": TOKEN}).to_string()),
            "it answered with the action `<redacted>`, which this aw does not know",
        ),
        (
            answer(&json!({"action": ["run"], "output": null}).to_string()),
            "its answer cannot be read: invalid type: sequence, expected a string at line 1 column 10",
        ),
    ]
}

#[test]
fn a_tool_call_the_journal_does_not_accept_does_not_run_and_ends_the_run() {
    for (answer, reason) in refusals() {
        let journal = FakeJournal::start();
        journal.script(move |_| Some(answer.clone()));
        block(async {
            let mut hook = start(&journal, "timeout_ms = 1500", vec![vec![stop()]]).await;
            assert_eq!(
                call_error(&mut hook, "c1").await,
                format!(
                    "the call did not run, because the journal at {} did not accept it: {reason}",
                    journal.url()
                )
            );
            // Every later call is refused without asking.
            assert_eq!(call_error(&mut hook, "c2").await, lost(&journal));
            assert_eq!(completion_error(&mut hook).await, lost(&journal));
            assert_eq!(journal.lines(), ["begin c1"]);
            let record = hook.record();
            assert!(!record.contains("> tools.call"), "{record}");
            assert!(!record.contains("> model.complete"), "{record}");
            assert!(!record.contains(TOKEN), "{record}");
        });
    }
}

#[test]
fn a_tool_call_has_nothing_to_send_whole() {
    let journal = FakeJournal::start();
    journal.script(|_| Some(JournalAnswer::whole()));
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        assert_eq!(
            call_error(&mut hook, "c1").await,
            format!(
                "the call did not run, because the journal at {} did not accept it: \
                 it answered with the action `whole`, which this aw does not know",
                journal.url()
            )
        );
        assert_eq!(call_error(&mut hook, "c2").await, lost(&journal));
        assert!(!hook.record().contains("> tools.call"));
    });
    assert_eq!(journal.lines(), ["begin c1"]);
}

#[test]
fn a_completion_the_journal_does_not_accept_fails_alone() {
    let unknown = (
        JournalAnswer::unknown(),
        "it answered `unknown`, which is an answer for tool calls only",
    );
    for (answer, reason) in refusals().into_iter().chain([unknown]) {
        let journal = FakeJournal::start();
        journal.script(move |_| Some(answer.clone()));
        block(async {
            let mut hook = start(&journal, "timeout_ms = 1500", vec![vec![stop()]]).await;
            assert_eq!(
                completion_error(&mut hook).await,
                format!(
                    "the call did not run, because the journal at {} did not accept it: {reason}",
                    journal.url()
                )
            );
            let record = hook.record();
            assert!(!record.contains("> model.complete"), "{record}");
            assert!(!record.contains(TOKEN), "{record}");
            // The next attempt has the same key.
            journal.script(|_| None);
            assert_eq!(complete(&mut hook).await, [stop()]);
        });
        assert_eq!(journal.lines(), ["begin model/1", "begin model/1", "end model/1"]);
    }
}

#[test]
fn a_service_that_is_not_there_or_not_granted_is_said() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    block(async {
        let mut hook = harness(&address, "", Vec::new()).start().await.unwrap();
        assert_eq!(
            completion_error(&mut hook).await,
            format!(
                "the call did not run, because the journal at http://{address} did not accept it: \
                 could not connect: the connection was refused"
            )
        );
        let mut hook = harness(&address, "", Vec::new())
            .with_permissions(toml::Table::new())
            .start()
            .await
            .unwrap();
        assert_eq!(
            completion_error(&mut hook).await,
            format!(
                "the call did not run, because the journal at http://{address} did not accept it: \
                 network access to {address} was not granted"
            )
        );
    });
}

#[test]
fn a_stored_output_this_aw_does_not_know_is_refused_whole() {
    let journal = FakeJournal::start();
    journal.store(
        "model/1",
        json!([{"type": "text-delta", "text": "x"}, {"type": "video-delta"}, {"type": "stop", "reason": "end-turn"}]),
    );
    journal.store(
        "c1",
        json!({"call-id": "c1", "content": [{"type": "text", "text": "x"}, {"type": "video"}],
               "is-error": false, "status": null}),
    );
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        let error = completion_error(&mut hook).await;
        let start = |key: &str| {
            format!(
                "the call did not run, because the output the journal at {} has for {key} cannot be read by this aw: ",
                journal.url()
            )
        };
        assert!(
            error.starts_with(&format!("{}unknown variant `video-delta`", start("model/1"))),
            "{error}"
        );
        let error = call_error(&mut hook, "c1").await;
        assert!(
            error.starts_with(&format!("{}unknown variant `video`", start("c1"))),
            "{error}"
        );
        assert_eq!(call_error(&mut hook, "c2").await, lost(&journal));
    });
}

#[test]
fn a_stored_output_that_repeats_the_token_does_not_show_it() {
    let journal = FakeJournal::start();
    journal.store("model/1", json!([{"type": TOKEN}]));
    journal.store("c1", json!({"call-id": "c1", "content": [{"type": TOKEN}]}));
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        for error in [completion_error(&mut hook).await, call_error(&mut hook, "c1").await] {
            assert!(error.contains("unknown variant `<redacted>`"), "{error}");
        }
        assert!(!hook.record().contains(TOKEN));
    });
}

#[test]
fn an_end_is_sent_again_until_it_is_stored() {
    let journal = FakeJournal::start();
    let tries = std::sync::atomic::AtomicUsize::new(0);
    journal.script(move |request| {
        let ends = (request.function == "end").then(|| tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst))?;
        match ends {
            0 => Some(JournalAnswer::Hangup),
            1 => Some(JournalAnswer::refused(503, "busy")),
            _ => None,
        }
    });
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        assert_eq!(text(&call(&mut hook, "c1", "read").await.unwrap()), "buy milk");
        assert_eq!(hook.record().matches("> tools.call").count(), 1);
    });
    assert_eq!(journal.lines(), ["begin c1", "end c1", "end c1", "end c1"]);
    let requests = journal.requests();
    assert!(requests[1].body == requests[2].body && requests[2].body == requests[3].body);
}

#[test]
fn an_end_that_hangs_is_sent_again_within_the_timeout() {
    let journal = FakeJournal::start();
    let first = std::sync::atomic::AtomicBool::new(true);
    journal.script(move |request| {
        let hangs = request.function == "end" && first.swap(false, std::sync::atomic::Ordering::SeqCst);
        hangs.then(|| JournalAnswer::stored().after(Duration::from_secs(20)))
    });
    block(async {
        let mut hook = start(&journal, "timeout_ms = 6000", Vec::new()).await;
        assert_eq!(text(&call(&mut hook, "c1", "read").await.unwrap()), "buy milk");
    });
    assert_eq!(journal.lines(), ["begin c1", "end c1", "end c1"]);
    let requests = journal.requests();
    let waited = requests[2].at - requests[1].at;
    assert!(
        waited >= Duration::from_millis(1900) && waited < Duration::from_secs(6),
        "a try has a third of the timeout: {waited:?}"
    );
}

/// The service stored the answer, but the hook never heard of it: the next
/// completion must not ask for something else under the same key.
#[test]
fn a_completion_after_a_lost_acknowledgement_has_the_next_key() {
    let journal = FakeJournal::start();
    journal.script(|request| match request.line().as_str() {
        "end model/1" => Some(JournalAnswer::Hangup),
        _ => None,
    });
    let slow = JournalAnswer::stored().after(Duration::from_secs(20));
    block(async {
        let completion = vec![say("Hello."), stop()];
        let mut hook = start(&journal, "timeout_ms = 1500", vec![completion.clone(); 3]).await;
        assert!(matches!(
            complete(&mut hook).await.as_slice(),
            [_, ModelEvent::Error(_)]
        ));
        // The same when the reader goes while an `end` is under way.
        journal.script(move |request| (request.line() == "end model/2").then(|| slow.clone()));
        let read = tokio::time::timeout(Duration::from_secs(60), async {
            tokio::select! {
                read = complete(&mut hook) => panic!("{read:?}"),
                () = async {
                    while !journal.lines().contains(&"end model/2".to_string()) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                } => {}
            }
        });
        read.await.unwrap();
        assert_eq!(complete(&mut hook).await, completion);
    });
    let lines = journal.lines();
    assert_eq!(lines[lines.len() - 2..], ["begin model/3", "end model/3"]);
}

/// The hook runs out of memory over a result, after the tool ran. The next
/// call meets a new instance, which knows that a call is missing.
#[test]
fn a_hook_that_fails_during_a_tool_call_ends_the_run() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = harness(journal.address(), "", vec![vec![stop()]])
            .with_limits("memory_mb = 16".parse().unwrap())
            .with_tool(tool("long", None), "x".repeat(6 * 1024 * 1024))
            .start()
            .await
            .unwrap();
        assert_eq!(text(&call(&mut hook, "c1", "read").await.unwrap()), "buy milk");
        let failure = hook.call_tool(asked("c2", "long")).await.unwrap_err().to_string();
        assert!(failure.contains("memory limit of 16 MiB"), "{failure}");
        assert_eq!(call_error(&mut hook, "c3").await, lost(&journal));
        assert_eq!(completion_error(&mut hook).await, lost(&journal));
        let record = hook.record();
        assert_eq!(record.matches("> tools.call").count(), 2, "{record}");
        assert!(!record.contains("> model.complete"), "{record}");
    });
    assert_eq!(journal.lines(), ["begin c1", "end c1", "begin c2"]);
}

/// The same over a stored result, before the call was noted as replayed: a
/// new instance that asked again could take an old result for a new one.
#[test]
fn a_hook_that_fails_over_a_stored_result_ends_the_run() {
    let journal = FakeJournal::start();
    journal.store("c1", stored_result(&"x".repeat(12 * 1024 * 1024), Value::Null));
    block(async {
        let mut hook = harness(journal.address(), "", vec![vec![stop()]])
            .with_limits("memory_mb = 16".parse().unwrap())
            .start()
            .await
            .unwrap();
        let failure = hook.call_tool(asked("c1", "read")).await.unwrap_err().to_string();
        assert!(failure.contains("memory limit of 16 MiB"), "{failure}");
        assert_eq!(call_error(&mut hook, "c1").await, lost(&journal));
        assert_eq!(completion_error(&mut hook).await, lost(&journal));
        assert!(!hook.record().contains("> tools.call"));
    });
    assert_eq!(journal.lines(), ["begin c1"]);
}

#[test]
fn a_result_that_cannot_be_stored_is_not_passed_on() {
    let slow = JournalAnswer::stored().after(Duration::from_secs(5));
    for (answer, reason, again) in [
        (
            JournalAnswer::refused(500, "disk full"),
            "it answered HTTP 500: disk full",
            true,
        ),
        // The replacement of this run stored another output, or was told that
        // nobody knows how the call ended. Asking again would change nothing.
        (
            JournalAnswer::refused(409, "the call has another output"),
            "it answered HTTP 409: the call has another output",
            false,
        ),
        // Nor would it when the token is not accepted any more.
        (
            JournalAnswer::refused(401, "another attempt has taken over"),
            "it answered HTTP 401: another attempt has taken over",
            false,
        ),
        (slow, "it did not answer within 1500 ms", true),
    ] {
        let journal = FakeJournal::start();
        journal.script(move |request| (request.function == "end").then(|| answer.clone()));
        block(async {
            let completion = vec![say("Hello."), stop()];
            let mut hook = start(&journal, "timeout_ms = 1500", vec![completion.clone(), completion]).await;
            // A completion ends with an error in place of its stop. It is
            // not a reason to refuse what follows, which has the next key:
            // the service may have stored the output all the same.
            for _ in 0..2 {
                let failed = HookError::Backend(format!(
                    "the model answered, but its answer could not be stored in the journal at {}, so the run cannot act on it: {reason}",
                    journal.url()
                ));
                assert_eq!(complete(&mut hook).await, [say("Hello."), ModelEvent::Error(failed)]);
            }
            let keys: BTreeSet<_> = journal.lines().into_iter().collect();
            let expected = ["begin model/1", "end model/1", "begin model/2", "end model/2"];
            assert_eq!(keys, expected.map(str::to_string).into());

            let started = Instant::now();
            assert_eq!(
                call_error(&mut hook, "c1").await,
                format!(
                    "the tool ran, but its result could not be stored in the journal at {}, so it is not passed on: {reason}",
                    journal.url()
                )
            );
            assert_eq!(started.elapsed() >= Duration::from_millis(1500), again, "{reason}");
            assert_eq!(call_error(&mut hook, "c2").await, lost(&journal));
            assert_eq!(completion_error(&mut hook).await, lost(&journal));
        });
        let ends = journal.lines().iter().filter(|line| line.starts_with("end ")).count();
        assert_eq!(ends > 3, again, "{reason}: {ends} tries for 3 calls");
    }
}

#[test]
fn a_completion_that_failed_or_was_cut_short_is_passed_on_without_its_tool_calls_and_not_stored() {
    let journal = FakeJournal::start();
    let overloaded = ModelEvent::Error(HookError::Unavailable("overloaded".into()));
    let used = ModelEvent::ToolCall(asked("c1", "read"));
    let hello = || say("Hello.");
    // What the model says, and what comes through: nothing from the first
    // tool call or the stop on, for a driver may act on it at once.
    let all = [
        (vec![hello(), overloaded.clone()], vec![hello(), overloaded.clone()]),
        (
            vec![hello(), stop(), overloaded.clone()],
            vec![hello(), overloaded.clone()],
        ),
        (
            vec![hello(), used.clone(), say("ing"), overloaded.clone()],
            vec![hello(), overloaded.clone()],
        ),
        (vec![used.clone(), overloaded.clone()], vec![overloaded]),
        (vec![hello()], vec![hello()]),
        (vec![hello(), used, say("ing")], vec![hello()]),
        (vec![hello(), stop()], vec![hello(), stop()]),
    ];
    block(async {
        let said = all.iter().map(|(said, _)| said.clone()).collect();
        let mut hook = start(&journal, "", said).await;
        for (said, expected) in &all {
            assert_eq!(complete(&mut hook).await, *expected, "{said:?}");
        }
    });
    let mut lines = vec!["begin model/1"; all.len()];
    lines.push("end model/1");
    assert_eq!(journal.lines(), lines);
}

#[test]
fn a_completion_nobody_reads_any_more_is_dropped() {
    let journal = FakeJournal::start();
    let first = std::sync::atomic::AtomicBool::new(true);
    journal.script(move |_| {
        let first = first.swap(false, std::sync::atomic::Ordering::SeqCst);
        first.then(|| JournalAnswer::run().after(Duration::from_secs(2)))
    });
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]]).await;
        // The reader goes while the service thinks.
        let read = tokio::time::timeout(Duration::from_secs(1), complete(&mut hook)).await;
        assert!(read.is_err());
        tokio::time::sleep(Duration::from_secs(2)).await;
        let record = hook.record();
        assert!(!record.contains("> model.complete"), "{record}");
        assert_eq!(complete(&mut hook).await, [stop()]);
    });
    assert_eq!(journal.lines(), ["begin model/1", "begin model/1", "end model/1"]);
}

#[test]
fn a_repeated_id_has_a_key_of_its_own() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        for id in ["call_0", "call_1", "call_0", "call_0"] {
            call(&mut hook, id, "read").await.unwrap();
        }
    });
    let begun: Vec<_> = journal
        .requests()
        .iter()
        .filter(|request| request.function == "begin")
        .map(|request| {
            // The input keeps the id the model gave.
            let id = request.body["input"]["id"].as_str().unwrap();
            (request.key().to_string(), id.to_string())
        })
        .collect();
    let expected = [
        ("call_0", "call_0"),
        ("call_1", "call_1"),
        ("call_0#2", "call_0"),
        ("call_0#3", "call_0"),
    ];
    assert_eq!(begun, expected.map(|(key, id)| (key.to_string(), id.to_string())));
}

#[test]
fn only_the_kinds_in_record_are_recorded() {
    for (record, lines) in [
        ("model", ["begin model/1", "end model/1"]),
        ("tools", ["begin c1", "end c1"]),
    ] {
        let journal = FakeJournal::start();
        block(async {
            let config = format!("record = [\"{record}\"]");
            let mut hook = start(&journal, &config, vec![vec![say("Hello."), stop()]]).await;
            assert_eq!(complete(&mut hook).await, [say("Hello."), stop()]);
            assert_eq!(text(&call(&mut hook, "c1", "read").await.unwrap()), "buy milk");
        });
        assert_eq!(journal.lines(), lines, "{record}");
    }
}

// ---- what a model call sends

#[test]
fn a_model_call_sends_only_what_is_new() {
    let journal = FakeJournal::start();
    let long = "é".repeat(200_000);
    let image = vec![7; 300_000];
    block(async {
        let mut hook = harness(journal.address(), "", vec![vec![stop()]; 4])
            .with_tool(tool("long", None), long.clone())
            .start()
            .await
            .unwrap();
        let mut messages = vec![user("look at this"), user("")];
        messages[1].parts = vec![Part::Blob(Blob {
            mime: "image/png".into(),
            data: image,
        })];
        ask(&mut hook, &messages).await;
        let mut result = call(&mut hook, "c1", "long").await.unwrap();
        messages.push(told(&result));
        ask(&mut hook, &messages).await;
        // A status alone does not make it another message.
        result.status = Some("ok, replayed".into());
        messages[2] = told(&result);
        messages.push(user("go on"));
        ask(&mut hook, &messages).await;
        ask(&mut hook, &messages).await;
    });
    assert_eq!(deltas(&journal), ["0+: user, user", "2+: tool", "3+: user", "4+: "]);
    let calls = asked_for(&journal);
    assert_eq!(last_part(&calls[1]), reference("c1", "c1"));
    // The service has all of it all the same.
    let last = &calls[3].messages;
    assert_eq!(last.len(), 4);
    assert_eq!(
        last[2]["parts"][0],
        json!({"type": "tool-result", "call-id": "c1", "content": [{"type": "text", "text": long}], "is-error": false})
    );
    for (what, text) in [("result", long.as_str()), ("image", &"BwcH".repeat(1000))] {
        let requests = journal.requests();
        let with = requests
            .iter()
            .filter(|request| request.body.to_string().contains(text));
        assert_eq!(with.count(), 1, "the {what} crossed once");
    }
    assert!(calls[1..].iter().all(|call| call.length < 1000));
}

#[test]
fn a_conversation_that_was_changed_is_sent_from_the_change_on() {
    let journal = FakeJournal::start();
    let conversations = [
        &["a", "b", "c"][..],
        &["a", "b", "x", "d"],
        &["a", "b"],
        &["short", "d"],
        &["short", "d", "e"],
    ];
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; 5]).await;
        for texts in conversations {
            ask(&mut hook, &texts.iter().copied().map(user).collect::<Vec<_>>()).await;
        }
    });
    assert_eq!(
        deltas(&journal),
        [
            "0+: user, user, user",
            "2+: user, user",
            "2+: ",
            "0+: user, user",
            "2+: user",
        ]
    );
    let calls = asked_for(&journal);
    assert_eq!(calls.iter().map(texts).collect::<Vec<_>>(), conversations);
}

/// A main loop and a side call that take turns, such as one that writes a
/// summary: each builds on its own last call.
#[test]
fn conversations_that_take_turns_each_send_only_what_is_new() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; 8]).await;
        let (mut main, mut side) = (Vec::new(), Vec::new());
        for turn in 0..4 {
            main.push(user(&format!("main {turn}")));
            side.push(user(&format!("side {turn}")));
            ask_as(&mut hook, "Work.", &[tool("read", None)], &main).await;
            ask_as(&mut hook, "Sum up.", &[], &side).await;
        }
    });
    assert_eq!(
        deltas(&journal),
        [
            "0+: user", "0+: user", "1+: user", "1+: user", "2+: user", "2+: user", "3+: user", "3+: user",
        ]
    );
    let calls = asked_for(&journal);
    let first = |at: usize| (at < 2, at < 2);
    for (at, call) in calls.iter().enumerate() {
        assert_eq!(setup(call), first(at), "{}", call.key());
    }
    assert_eq!(texts(&calls[6]), ["main 0", "main 1", "main 2", "main 3"]);
    assert_eq!(texts(&calls[7]), ["side 0", "side 1", "side 2", "side 3"]);
    assert_eq!(
        (&calls[6].system, &calls[7].system),
        (&json!(["Work."]), &json!(["Sum up."]))
    );
}

#[test]
fn the_system_prompt_and_the_tools_are_sent_when_they_change() {
    let journal = FakeJournal::start();
    let (read, both) = (vec![tool("read", None)], vec![tool("read", None), tool("write", None)]);
    let asks = [
        ("Be brief.", &read, true, true),
        ("Be brief.", &read, false, false),
        ("Be kind.", &read, true, false),
        ("Be kind.", &read, false, false),
        ("Be kind.", &both, false, true),
        ("Be kind.", &both, false, false),
        // It had both, though not together.
        ("Be brief.", &both, false, false),
    ];
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; asks.len()]).await;
        let mut messages = Vec::new();
        for (system, tools, ..) in asks {
            messages.push(user("go on"));
            ask_as(&mut hook, system, tools, &messages).await;
        }
    });
    for (call, (system, tools, new_system, new_tools)) in asked_for(&journal).iter().zip(asks) {
        let input = call.body["input"].as_object().unwrap();
        assert_eq!(setup(call), (new_system, new_tools), "{}", call.key());
        assert_eq!(call.system, json!([system]));
        assert_eq!(call.tools.as_array().unwrap().len(), tools.len());
        // These are always there.
        assert!(input.contains_key("params") && input.contains_key("meta"));
    }
}

/// What a call can build on is a call the service let through, whatever came
/// of it.
#[test]
fn a_call_asked_again_builds_on_its_own_last_attempt() {
    let journal = FakeJournal::start();
    let overloaded = ModelEvent::Error(HookError::Unavailable("overloaded".into()));
    block(async {
        let said = vec![vec![overloaded], vec![say("cut")], vec![stop()], vec![stop()]];
        let mut hook = start(&journal, "", said).await;
        ask(&mut hook, &[user("a")]).await;
        ask(&mut hook, &[user("a")]).await;
        ask(&mut hook, &[user("a"), user("b")]).await;
        // One the service refuses is not in it.
        journal.script(|_| Some(JournalAnswer::refused(409, "no")));
        let refused = ask_as(&mut hook, "Be kind.", &[], &[user("a"), user("b"), user("c")]).await;
        assert!(matches!(refused.as_slice(), [ModelEvent::Error(_)]), "{refused:?}");
        journal.script(|_| None);
        ask_as(&mut hook, "Be kind.", &[], &[user("a"), user("b"), user("c")]).await;
    });
    let calls: Vec<String> = asked_for(&journal)
        .iter()
        .map(|call| format!("{} {} {:?}", call.key(), delta(call), setup(call)))
        .collect();
    assert_eq!(
        calls,
        [
            "model/1 0+: user (true, true)",
            "model/1 1+:  (false, false)",
            "model/1 1+: user (false, false)",
            "model/2 2+: user (true, false)",
            "model/2 2+: user (true, false)",
        ]
    );
}

/// A key is given out again when its answer broke off, also to another
/// conversation. What it had asked before is still there to build on.
#[test]
fn a_conversation_goes_on_after_another_one_took_its_key() {
    let journal = FakeJournal::start();
    block(async {
        let cut = vec![say("cut")];
        let mut hook = start(&journal, "", vec![cut.clone(), cut, vec![stop()], vec![stop()]]).await;
        ask_as(&mut hook, "Work.", &[], &[user("a"), user("b")]).await;
        ask_as(&mut hook, "Sum up.", &[], &[user("x")]).await;
        ask_as(&mut hook, "Work.", &[], &[user("a"), user("b"), user("c")]).await;
        // On the beginning of a kept call.
        ask_as(&mut hook, "Work.", &[], &[user("a"), user("d")]).await;
    });
    let calls = asked_for(&journal);
    let keys: Vec<&str> = calls.iter().map(JournalRequest::key).collect();
    assert_eq!(keys, ["model/1", "model/1", "model/1", "model/2"]);
    assert_eq!(deltas(&journal), ["0+: user, user", "0+: user", "2+: user", "1+: user"]);
    assert_eq!(texts(&calls[2]), ["a", "b", "c"]);
    assert_eq!(texts(&calls[3]), ["a", "d"]);
    assert_eq!(
        (&calls[2].system, setup(&calls[2])),
        (&json!(["Work."]), (false, false))
    );
}

/// A `begin` nobody waits for any more can reach the service after the one
/// that has its key now.
#[test]
fn a_begin_that_is_overtaken_builds_on_the_same_messages() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", vec![vec![say("cut")]; 4]).await;
        ask(&mut hook, &[user("a")]).await;
        // It is given up while the service thinks, and its key taken over.
        journal.script(|request| {
            let first = request.messages.len() == 2;
            first.then(|| JournalAnswer::run().after(Duration::from_secs(1)))
        });
        let slow = [user("a"), user("b")];
        let read = tokio::time::timeout(Duration::from_millis(500), ask(&mut hook, &slow)).await;
        assert!(read.is_err());
        ask(&mut hook, &[user("a"), user("x"), user("y")]).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        ask(&mut hook, &[user("a"), user("x"), user("y"), user("z")]).await;
    });
    assert_eq!(deltas(&journal), ["0+: user", "1+: user", "1+: user, user", "3+: user"]);
}

/// The service stores an answer with the question it names, since the last
/// `begin` to reach it need not be the one that went on.
#[test]
fn the_end_of_a_model_call_names_the_conversation_it_answers() {
    let journal = FakeJournal::start();
    // The first one is given up after the timeout, before the service has it.
    journal.script(|request| {
        let given_up = request.messages.len() == 1;
        given_up.then(|| JournalAnswer::run().after(Duration::from_millis(2500)))
    });
    let (given_up, went_on) = ([user("a")], [user("a"), user("b")]);
    block(async {
        let mut hook = start(&journal, "timeout_ms = 1500", vec![vec![say("To b."), stop()]; 2]).await;
        let failed = ask(&mut hook, &given_up).await;
        assert!(matches!(failed.as_slice(), [ModelEvent::Error(_)]), "{failed:?}");
        ask(&mut hook, &went_on).await;
        call(&mut hook, "c1", "read").await.unwrap();
        ask(&mut hook, &[user("a"), user("b"), user("c")]).await;
    });
    let requests = journal.requests();
    assert_eq!(
        journal.lines(),
        [
            "begin model/1",
            "begin model/1",
            "end model/1",
            "begin c1",
            "end c1",
            "begin model/2",
            "end model/2"
        ]
    );
    let asked = |at: usize| &requests[at].body["input"]["messages"]["sha256"];
    assert_ne!(asked(0), asked(1));
    assert_eq!(&requests[2].body["messages_sha256"], asked(1));
    assert_eq!(&requests[6].body["messages_sha256"], asked(5));
    assert_eq!(requests[4].body.get("messages_sha256"), None, "of a tool call");
}

/// A service may forget what it had. It is sent the call whole, once, with
/// the results it has still named, and what follows builds on that.
#[test]
fn a_call_the_service_cannot_put_together_is_sent_whole() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; 4]).await;
        let result = call(&mut hook, "c1", "read").await.unwrap();
        let mut messages = vec![user("a"), told(&result)];
        ask(&mut hook, &messages).await;
        ask(&mut hook, &[user("side")]).await;
        journal.forget();
        for text in ["b", "c"] {
            messages.push(user(text));
            assert_eq!(ask(&mut hook, &messages).await, [stop()]);
        }
        assert_eq!(hook.record().matches("> model.complete").count(), 4);
    });
    let calls = asked_for(&journal);
    let all: Vec<String> = calls[2..]
        .iter()
        .map(|call| format!("{} {} {:?}", call.key(), delta(call), setup(call)))
        .collect();
    assert_eq!(
        all,
        [
            "model/3 2+: user (false, false)",
            "model/3 0+: user, tool, user (true, true)",
            "model/4 3+: user (false, false)",
        ]
    );
    let sent = |at: usize| &calls[at].body["input"];
    assert_eq!(sent(2)["messages"]["sha256"], sent(3)["messages"]["sha256"]);
    assert_eq!(sent(2)["system_sha256"], sent(3)["system_sha256"]);
    assert_eq!(sent(3)["messages"]["new"][1]["parts"][0], reference("c1", "c1"));
}

#[test]
fn a_system_prompt_the_service_does_not_have_is_sent_with_the_whole_call() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; 2]).await;
        ask(&mut hook, &[user("a")]).await;
        journal.forget();
        // Nothing in common, so nothing but the two hashes is missing.
        ask(&mut hook, &[user("b")]).await;
    });
    let calls = asked_for(&journal);
    assert_eq!(deltas(&journal), ["0+: user", "0+: user", "0+: user"]);
    assert_eq!([setup(&calls[1]), setup(&calls[2])], [(false, false), (true, true)]);
}

#[test]
fn a_service_that_never_has_enough_fails_the_call() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; 2]).await;
        let failed = |journal: &FakeJournal| {
            let error = format!(
                "the call did not run, because the journal at {} did not accept it: \
                 it asked for the whole of a call that it was sent whole",
                journal.url()
            );
            [ModelEvent::Error(HookError::Backend(error))]
        };
        // The first call of an instance is whole already.
        journal.script(|_| Some(JournalAnswer::whole()));
        assert_eq!(ask(&mut hook, &[user("a")]).await, failed(&journal));
        assert_eq!(journal.lines(), ["begin model/1"]);
        journal.script(|_| None);
        assert_eq!(ask(&mut hook, &[user("a")]).await, [stop()]);
        journal.script(|_| Some(JournalAnswer::whole()));
        assert_eq!(ask(&mut hook, &[user("a"), user("b")]).await, failed(&journal));
        assert_eq!(hook.record().matches("> model.complete").count(), 1);
        // It fails alone, and the next attempt has the same key.
        journal.script(|_| None);
        assert_eq!(ask(&mut hook, &[user("a"), user("b")]).await, [stop()]);
    });
    assert_eq!(
        journal.lines()[1..],
        [
            "begin model/1",
            "end model/1",
            "begin model/2",
            "begin model/2",
            "begin model/2",
            "end model/2"
        ]
    );
}

#[test]
fn a_replayed_call_can_be_a_base_and_a_replayed_result_is_named() {
    let journal = FakeJournal::start();
    journal.store("model/1", json!([{"type": "stop", "reason": "tool-use"}]));
    journal.store("c1", stored_result("old", json!("exit 0")));
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]]).await;
        ask(&mut hook, &[user("a")]).await;
        let result = call(&mut hook, "c1", "read").await.unwrap();
        assert_eq!(result.status.as_deref(), Some("exit 0, replayed"));
        ask(&mut hook, &[user("a"), told(&result)]).await;
    });
    assert_eq!(deltas(&journal), ["0+: user", "1+: tool"]);
    assert_eq!(last_part(&asked_for(&journal)[1]), reference("c1", "c1"));
}

/// Results with one id are told apart by what they say, and of equal ones the
/// first is named, whichever it was; one that a hook
/// changed after the journal had it is sent as it is, like one the journal
/// never had.
#[test]
fn only_a_result_the_service_has_is_named() {
    let journal = FakeJournal::start();
    journal.store(
        "c",
        json!({"call-id": "c", "content": [{"type": "text", "text": "first"}], "is-error": false, "status": null}),
    );
    journal.script(|request| (request.key() == "gone").then(JournalAnswer::unknown));
    block(async {
        let mut hook = start(&journal, "", vec![vec![stop()]; 4]).await;
        let first = call(&mut hook, "c", "read").await.unwrap();
        let second = call(&mut hook, "c", "read").await.unwrap();
        let unknown = call(&mut hook, "gone", "read").await.unwrap();
        let mut changed = second.clone();
        changed.content = vec![ResultPart::Text("[cut]".into())];
        let third = call(&mut hook, "c", "read").await.unwrap();
        assert_eq!(third, second);
        for result in [&first, &third, &unknown, &changed] {
            ask(&mut hook, &[told(result)]).await;
        }
    });
    let parts: Vec<Value> = asked_for(&journal).iter().map(last_part).collect();
    assert_eq!(parts[..2], [reference("c", "c"), reference("c", "c#2")]);
    assert_eq!(parts[2]["content"][0]["text"], UNKNOWN);
    assert_eq!(
        parts[3],
        json!({"type": "tool-result", "call-id": "c", "content": [{"type": "text", "text": "[cut]"}], "is-error": false})
    );
}

#[test]
fn without_recorded_tools_a_result_is_sent_with_its_content() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "record = [\"model\"]", vec![vec![stop()]]).await;
        let result = call(&mut hook, "c1", "read").await.unwrap();
        ask(&mut hook, &[user("a"), told(&result)]).await;
    });
    assert_eq!(journal.lines(), ["begin model/1", "end model/1"]);
    assert_eq!(last_part(&asked_for(&journal)[0])["content"][0]["text"], "buy milk");
}

/// The hook runs out of memory over a stored result, and a new instance
/// takes its place, as after a reload: it sends the conversation once more,
/// but not the results, and then only what is new.
#[test]
fn a_new_instance_sends_the_conversation_once() {
    let journal = FakeJournal::start();
    // The hook fails over a stored answer, once.
    let large = json!([{"type": "text-delta", "text": "x".repeat(12 * 1024 * 1024)}]);
    let first = std::sync::atomic::AtomicBool::new(true);
    journal.script(move |request| {
        let fails = request.line() == "begin model/3" && first.swap(false, std::sync::atomic::Ordering::SeqCst);
        fails.then(|| JournalAnswer::replay(large.clone()))
    });
    block(async {
        let mut hook = harness(journal.address(), "", vec![vec![stop()]; 4])
            .with_limits("memory_mb = 16".parse().unwrap())
            .start()
            .await
            .unwrap();
        let result = call(&mut hook, "c1", "read").await.unwrap();
        let mut messages = vec![user("a"), told(&result)];
        ask(&mut hook, &messages).await;
        messages.push(user("b"));
        ask(&mut hook, &messages).await;
        assert_eq!(ask(&mut hook, &messages).await, [], "{}", hook.record());
        for text in ["c", "d"] {
            messages.push(user(text));
            ask(&mut hook, &messages).await;
        }
    });
    assert_eq!(
        deltas(&journal),
        [
            "0+: user, tool",
            "2+: user",
            "3+: ",
            "0+: user, tool, user, user",
            "4+: user"
        ]
    );
    let again = &asked_for(&journal)[3];
    assert_eq!(
        again.body["input"]["messages"]["new"][1]["parts"][0],
        reference("c1", "c1")
    );
}

#[test]
fn lists_pass_through_unchanged() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "", Vec::new()).await;
        let tools = hook.list().await.unwrap().unwrap();
        assert_eq!(tools, [tool("read", Some("\"pure\"")), tool("write", None)]);
        let _ = hook.models().await.unwrap();
        assert!(hook.record().contains("> model.models"), "{}", hook.record());
    });
    assert_eq!(journal.lines(), Vec::<String>::new());
}

#[test]
fn a_config_that_cannot_work_is_refused() {
    for (config, reason) in [
        (
            "url = \"http://10.0.0.5:7071\"\ntoken = \"x\"",
            "`token` is not sent over plain `http` to another machine: use an `https` URL instead of `http://10.0.0.5:7071`",
        ),
        (
            "url = \"127.0.0.1:7071\"",
            "`url` must start with `https://` or `http://`",
        ),
        (
            "url = \"http://10.0.0.5:7071\"\ntoken = \"x\"\nplain_http_host = \"journal.internal:7071\"",
            "`token` is not sent over plain `http` to another machine than `plain_http_host`, which is `journal.internal:7071`: use an `https` URL instead of `http://10.0.0.5:7071`, or name its host and port there",
        ),
        (
            "url = \"http://127.0.0.1:7071\"\nplain_http_host = \"*:7071\"",
            "`plain_http_host` must be exactly one host and port, such as `journal.internal:7071`: no scheme, path, user information, pattern or list",
        ),
        (
            "url = \"http://127.0.0.1:7071\"\nrecord = []",
            "`record` names nothing to record: use \"model\", \"tools\" or both",
        ),
    ] {
        block(async {
            let mut hook = Harness::load(component("aw-journal"))
                .unwrap()
                .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
                .with_config(config.parse().unwrap())
                .start()
                .await
                .unwrap();
            let error = format!("{:?}", complete(&mut hook).await).replace("\\\"", "\"");
            assert!(error.contains(reason), "{error}");
        });
    }
}

/// The journal at `127.1`, which resolves to this machine but which the hook
/// takes for another: it is no address it can parse, so it is a name like any
/// other. The config has `plain_http_host` when `named`.
fn elsewhere(journal: &FakeJournal, named: bool, permissions: &str) -> (String, Harness) {
    let port = journal.address().rsplit_once(':').unwrap().1;
    let address = format!("127.1:{port}");
    let key = if named {
        format!("plain_http_host = \"{address}\"")
    } else {
        String::new()
    };
    let permissions = permissions.replace("{address}", &address);
    let harness = harness(&address, &key, vec![vec![stop()]]).with_permissions(permissions.parse().unwrap());
    (address, harness)
}

const GRANTED: &str = "http = [\"{address}\"]\nschemes = [\"http\"]";

#[test]
fn the_token_goes_over_plain_http_to_the_host_that_is_named() {
    let journal = FakeJournal::start();
    block(async {
        let (_, harness) = elsewhere(&journal, true, GRANTED);
        let mut hook = harness.start().await.unwrap();
        assert_eq!(complete(&mut hook).await, [stop()]);
        assert_eq!(text(&call(&mut hook, "c1", "read").await.unwrap()), "buy milk");
        let record = hook.record();
        assert!(!record.contains(TOKEN), "{record}");
    });
    assert_eq!(journal.lines(), ["begin model/1", "end model/1", "begin c1", "end c1"]);
    let bearer = format!("Bearer {TOKEN}");
    for request in journal.requests() {
        assert_eq!(request.authorization.as_ref(), Some(&bearer));
    }
}

#[test]
fn without_the_name_nothing_is_sent_there() {
    let journal = FakeJournal::start();
    block(async {
        let (address, harness) = elsewhere(&journal, false, GRANTED);
        let mut hook = harness.start().await.unwrap();
        let error = format!("{:?}", complete(&mut hook).await);
        let reason = format!(
            "`token` is not sent over plain `http` to another machine: use an `https` URL instead of `http://{address}`"
        );
        assert!(error.contains(&reason), "{error}");
        assert!(!error.contains(TOKEN) && !hook.record().contains(TOKEN), "{error}");
    });
    assert_eq!(journal.lines(), Vec::<String>::new());
}

/// Naming a host in the config grants nothing: the request still needs both
/// permissions, which the host checks.
#[test]
fn a_named_host_still_needs_the_grants() {
    let journal = FakeJournal::start();
    for (permissions, denied) in [
        ("", "was denied http: requests to {address}"),
        ("http = [\"{address}\"]", "was denied http: requests to {address}"),
        ("schemes = [\"http\"]", "was denied network access to {address}"),
        (
            "http = [\"127.0.0.1:7071\"]\nschemes = [\"http\"]",
            "was denied network access to {address}",
        ),
    ] {
        block(async {
            let (address, harness) = elsewhere(&journal, true, permissions);
            let mut hook = harness.start().await.unwrap();
            let error = completion_error(&mut hook).await;
            let denied = denied.replace("{address}", &address);
            let record = hook.record();
            assert!(record.contains(&denied), "{permissions}: {record}");
            assert!(!error.contains(TOKEN) && !record.contains(TOKEN), "{error} {record}");
        });
    }
    assert_eq!(journal.lines(), Vec::<String>::new());
}

// ---- the history, the hook alone

fn said(role: Role, text: &str) -> Message {
    Message {
        role,
        parts: vec![Part::Text(text.into())],
    }
}

/// What the hook makes of a request with the message `now`.
async fn prepare(hook: &mut Running) -> Result<Request, HookError> {
    hook.prepare(request(vec![said(Role::User, "now")])).await.unwrap()
}

/// The message of the `backend` error a request fails with.
async fn prepare_error(hook: &mut Running) -> String {
    match prepare(hook).await.unwrap_err() {
        HookError::Backend(message) => message,
        other => panic!("{other:?}"),
    }
}

/// The history most tests use: a question and its answer.
fn earlier() -> Value {
    json!([
        {"role": "user", "parts": [{"type": "text", "text": "before"}]},
        {"role": "assistant", "parts": [{"type": "text", "text": "Yes."}]},
    ])
}

#[test]
fn without_history_a_request_passes_as_it_is() {
    let journal = FakeJournal::start();
    journal.set_history(earlier());
    block(async {
        for config in ["", "history = false"] {
            let mut hook = start(&journal, config, Vec::new()).await;
            let prepared = prepare(&mut hook).await.unwrap();
            assert_eq!(prepared, request(vec![said(Role::User, "now")]));
        }
    });
    assert_eq!(journal.lines(), Vec::<String>::new());
}

#[test]
fn the_history_comes_first_and_is_asked_for_once() {
    let journal = FakeJournal::start();
    journal.set_history(earlier());
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]]).await;
        let expected = request(vec![
            said(Role::User, "before"),
            said(Role::Assistant, "Yes."),
            said(Role::User, "now"),
        ]);
        for _ in 0..2 {
            assert_eq!(prepare(&mut hook).await.unwrap(), expected);
            // What the service would say by now does not matter.
            journal.set_history(json!([]));
        }
        assert_eq!(hook.conversation(), [], "the conversation is left alone");
        let record = hook.record();
        assert!(!record.contains(TOKEN), "{record}");
    });
    assert_eq!(journal.lines(), ["history"]);
    let asked = &journal.requests()[0];
    assert_eq!(asked.authorization, Some(format!("Bearer {TOKEN}")));
    assert_eq!(asked.body, Value::Null);
}

#[test]
fn the_history_of_the_protocol_page_is_read() {
    let page = include_str!("../../../docs/10-journal-protocol.md");
    let at = page.find("```json\n{\"messages\"").unwrap() + "```json\n".len();
    let answer = page[at..].split("```").next().unwrap().to_string();
    let count = serde_json::from_str::<Value>(&answer).unwrap()["messages"]
        .as_array()
        .unwrap()
        .len();
    let journal = FakeJournal::start();
    journal.script(move |_| Some(JournalAnswer::Status(200, answer.clone())));
    block(async {
        let mut hook = start(&journal, "history = true", Vec::new()).await;
        assert_eq!(prepare(&mut hook).await.unwrap().messages.len(), count + 1);
    });
}

#[test]
fn an_empty_history_adds_nothing() {
    let journal = FakeJournal::start();
    block(async {
        let mut hook = start(&journal, "history = true", Vec::new()).await;
        let prepared = prepare(&mut hook).await.unwrap();
        assert_eq!(prepared, request(vec![said(Role::User, "now")]));
    });
    assert_eq!(journal.lines(), ["history"]);
}

#[test]
fn tool_calls_the_service_left_unfinished_are_closed() {
    let journal = FakeJournal::start();
    let call = |id: &str| json!({"type": "tool-call", "id": id, "name": "read", "arguments": "{}"});
    journal.set_history(json!([
        {"role": "user", "parts": [{"type": "text", "text": "before"}]},
        {"role": "assistant", "parts": [call("a"), call("b")]},
        {"role": "tool", "parts": [{"type": "tool-result", "call-id": "a", "content": [], "is-error": false}]},
    ]));
    block(async {
        let mut hook = start(&journal, "history = true", Vec::new()).await;
        let messages = prepare(&mut hook).await.unwrap().messages;
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[3].role, Role::Tool);
        let [Part::ToolResult(result)] = messages[3].parts.as_slice() else {
            panic!("{messages:?}");
        };
        assert_eq!((result.call_id.as_str(), result.is_error), ("b", true));
        assert_eq!(text(result), UNKNOWN);
        assert_eq!(messages[4], said(Role::User, "now"));
    });
}

#[test]
fn a_history_that_is_not_given_fails_the_request() {
    let refusals = [
        (
            JournalAnswer::refused(401, "no run has this token"),
            "it answered HTTP 401: no run has this token",
        ),
        (
            JournalAnswer::Status(500, "<html>oops</html>".into()),
            "it answered HTTP 500",
        ),
        (
            JournalAnswer::history(json!([])).after(Duration::from_secs(5)),
            "it did not answer within 1500 ms",
        ),
        (
            JournalAnswer::refused(403, &format!("{TOKEN} has expired")),
            "it answered HTTP 403: <redacted> has expired",
        ),
    ];
    for (answer, reason) in refusals {
        let journal = FakeJournal::start();
        journal.script(move |_| Some(answer.clone()));
        block(async {
            let mut hook = start(&journal, "history = true\ntimeout_ms = 1500", Vec::new()).await;
            assert_eq!(
                prepare_error(&mut hook).await,
                format!("the journal at {} did not give the history: {reason}", journal.url())
            );
            let record = hook.record();
            assert!(!record.contains("> context.prepare"), "{record}");
            assert!(!record.contains(TOKEN), "{record}");
            // The next request asks again.
            journal.script(|_| None);
            assert!(prepare(&mut hook).await.is_ok());
        });
        assert_eq!(journal.lines(), ["history", "history"]);
    }
}

#[test]
fn a_history_that_cannot_be_read_is_refused_whole() {
    let message = |part: Value| json!([earlier()[0], {"role": "user", "parts": [part]}]);
    for (answer, reason) in [
        (
            JournalAnswer::Status(200, "ok".into()),
            "expected value at line 1 column 1",
        ),
        (
            JournalAnswer::Status(200, "{}".into()),
            "missing field `messages` at line 1 column 2",
        ),
        (
            JournalAnswer::history(message(json!({"type": "video", "data": ""}))),
            "unknown variant `video`, expected one of `text`, `tool-call`, `tool-result`, `blob`, `thinking`, `redacted-thinking`, `custom` at line 1 column 106",
        ),
        (
            JournalAnswer::history(message(json!({"type": "blob", "mime": "image/png", "sha256": "00"}))),
            "unknown field `sha256`, expected `mime` or `data` at line 1 column 130",
        ),
        (
            JournalAnswer::history(json!([{"role": TOKEN, "parts": []}])),
            "unknown variant `<redacted>`, expected one of `user`, `assistant`, `tool` at line 1 column 51",
        ),
    ] {
        let journal = FakeJournal::start();
        journal.script(move |_| Some(answer.clone()));
        block(async {
            let mut hook = start(&journal, "history = true", Vec::new()).await;
            assert_eq!(
                prepare_error(&mut hook).await,
                format!(
                    "the history the journal at {} gave cannot be read by this aw: {reason}",
                    journal.url()
                )
            );
        });
    }
}

#[test]
fn a_service_that_is_not_there_gives_no_history() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    block(async {
        let mut hook = harness(&address, "history = true", Vec::new()).start().await.unwrap();
        assert_eq!(
            prepare_error(&mut hook).await,
            format!(
                "the journal at http://{address} did not give the history: \
                 could not connect: the connection was refused"
            )
        );
    });
}

#[test]
fn a_lost_journal_is_not_asked_for_the_history() {
    let journal = FakeJournal::start();
    journal.script(|request| (request.key() == "c1").then(|| JournalAnswer::refused(409, "another call")));
    block(async {
        let mut hook = start(&journal, "history = true", Vec::new()).await;
        call_error(&mut hook, "c1").await;
        assert_eq!(prepare_error(&mut hook).await, lost(&journal));
    });
    assert_eq!(journal.lines(), ["begin c1"]);
}

/// The new instance has no history yet, but knows that a call is missing,
/// whether it ran or was replayed.
#[test]
fn a_hook_that_failed_during_a_tool_call_does_not_ask_for_the_history() {
    let ran = FakeJournal::start();
    let replayed = FakeJournal::start();
    replayed.store("c1", stored_result(&"x".repeat(12 * 1024 * 1024), Value::Null));
    for journal in [ran, replayed] {
        block(async {
            let mut hook = harness(journal.address(), "history = true", Vec::new())
                .with_limits("memory_mb = 16".parse().unwrap())
                .with_tool(tool("long", None), "x".repeat(6 * 1024 * 1024))
                .start()
                .await
                .unwrap();
            prepare(&mut hook).await.unwrap();
            let failure = hook.call_tool(asked("c1", "long")).await.unwrap_err().to_string();
            assert!(failure.contains("memory limit of 16 MiB"), "{failure}");
            assert_eq!(prepare_error(&mut hook).await, lost(&journal));
        });
        assert_eq!(journal.lines(), ["history", "begin c1"]);
    }
}

/// Prepares a request with the messages `now` and asks the model with it, as
/// a driver does. Returns the messages it asked with.
async fn turn(hook: &mut Running, now: &[Message]) -> Vec<Message> {
    let request = hook.prepare(request(now.to_vec())).await.unwrap().unwrap();
    let messages = request.messages.clone();
    assert_eq!(hook.complete(request).await.unwrap(), [stop()]);
    messages
}

/// Has `journal` give `messages` as the history, written with white space and
/// an order of fields that this hook would not write.
fn give_in_other_bytes(journal: &FakeJournal, messages: &Value) {
    let given = in_other_bytes(messages);
    journal.script(move |request| (request.function == "history").then(|| given.clone()));
}

fn in_other_bytes(messages: &Value) -> JournalAnswer {
    let written = format!("{{\"messages\": {messages:#}}}");
    assert!(written.contains("\n    \"parts\": ["), "{written}");
    JournalAnswer::Status(200, written)
}

#[test]
fn the_history_is_named_and_not_sent_back() {
    let journal = FakeJournal::start();
    give_in_other_bytes(&journal, &earlier());
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]; 2]).await;
        turn(&mut hook, &[user("one")]).await;
        turn(&mut hook, &[user("one"), said(Role::Assistant, "Done."), user("two")]).await;
    });
    assert_eq!(deltas(&journal), ["2+: user", "3+: assistant, user"]);
    let calls = asked_for(&journal);
    assert_eq!([setup(&calls[0]), setup(&calls[1])], [(true, true), (false, false)]);
    for (call, count) in calls.iter().zip([3, 5]) {
        assert!(!call.body.to_string().contains("before"), "{}", call.body);
        assert_eq!(call.messages.len(), count);
        assert_eq!(call.messages[..2], *earlier().as_array().unwrap());
    }
}

/// A hook above the journal's place in the context stack changed the
/// conversation: what is left of the history at its start is still named.
#[test]
fn a_history_that_was_changed_is_sent_from_the_change_on() {
    let journal = FakeJournal::start();
    give_in_other_bytes(&journal, &earlier());
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]; 9]).await;
        let whole = prepare(&mut hook).await.unwrap().messages;
        ask(&mut hook, &[whole[0].clone(), user("summary"), user("now")]).await;
        ask(&mut hook, &[user("summary"), user("now")]).await;
        // It stays a base, however many calls came since.
        for text in ["a", "b", "c", "d"] {
            ask(&mut hook, &[user(text)]).await;
        }
        ask(&mut hook, &whole).await;
        // Nothing of it leads this one.
        ask(&mut hook, &[&[user("e")], &whole[..]].concat()).await;
    });
    assert_eq!(
        deltas(&journal),
        [
            "1+: user, user",
            "0+: user, user",
            "0+: user",
            "0+: user",
            "0+: user",
            "0+: user",
            "2+: user",
            "0+: user, user, assistant, user",
        ]
    );
    let calls = asked_for(&journal);
    assert_eq!(texts(&calls[0]), ["before", "summary", "now"]);
    assert_eq!(texts(&calls[7]), ["e", "before", "Yes.", "now"]);
}

/// Sent after all, the history has the bytes the service gave: the fake
/// checks the chain over what it receives, and that is the same as before.
#[test]
fn a_history_the_service_has_forgotten_is_sent_in_its_own_bytes() {
    let journal = FakeJournal::start();
    give_in_other_bytes(&journal, &earlier());
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]; 2]).await;
        let prepared = hook.prepare(request(vec![user("one")])).await.unwrap().unwrap();
        journal.forget();
        assert_eq!(hook.complete(prepared).await.unwrap(), [stop()]);
        turn(&mut hook, &[user("one"), user("two")]).await;
    });
    assert_eq!(
        journal.lines(),
        [
            "history",
            "begin model/1",
            "begin model/1",
            "end model/1",
            "begin model/2",
            "end model/2"
        ]
    );
    assert_eq!(deltas(&journal), ["2+: user", "0+: user, assistant, user", "3+: user"]);
    let calls = asked_for(&journal);
    let sha256 = |at: usize| &calls[at].body["input"]["messages"]["sha256"];
    assert_eq!(sha256(0), sha256(1));
    assert_eq!(setup(&calls[1]), (true, true));
    assert_eq!(calls[1].messages[..2], *earlier().as_array().unwrap());
}

/// The results in a history are those of an earlier run. A call of this run
/// may have the same id and the same result, and does not change how they are
/// written.
#[test]
fn a_result_in_the_history_is_never_named() {
    let journal = FakeJournal::start();
    let result = json!({"type": "tool-result", "call-id": "c1",
                        "content": [{"type": "text", "text": "buy milk"}], "is-error": false});
    journal.set_history(json!([{"role": "tool", "parts": [result]}]));
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]; 3]).await;
        let history = turn(&mut hook, &[user("now")]).await[0].clone();
        ask(&mut hook, &[user("a"), history.clone()]).await;
        let own = call(&mut hook, "c1", "read").await.unwrap();
        assert_eq!(told(&own), history, "the same id and the same result");
        let other = call(&mut hook, "c2", "read").await.unwrap();
        ask(&mut hook, &[user("b"), history, told(&other)]).await;
    });
    let calls = asked_for(&journal);
    assert_eq!(delta(&calls[0]), "1+: user");
    assert_eq!(last_part(&calls[1]), result);
    let new = &calls[2].body["input"]["messages"]["new"];
    assert_eq!(new[1]["parts"][0], result);
    assert_eq!(new[2]["parts"][0], reference("c2", "c2"));
}

/// A hook changed one result in a message of the history, so the message is
/// this component's to write. The other result in it is equal to one this run
/// has as well, which a new instance knows and the first did not.
#[test]
fn a_new_instance_writes_a_changed_history_as_the_first_did() {
    let journal = FakeJournal::start();
    let result = |id: &str, text: &str| json!({"type": "tool-result", "call-id": id, "content": [{"type": "text", "text": text}], "is-error": false});
    journal.set_history(json!([{"role": "tool", "parts": [result("c1", "buy milk"), result("old", "long")]}]));
    // The hook fails over a stored answer, once.
    let large = json!([{"type": "text-delta", "text": "x".repeat(12 * 1024 * 1024)}]);
    let first = std::sync::atomic::AtomicBool::new(true);
    journal.script(move |request| {
        let fails = request.line() == "begin model/3" && first.swap(false, std::sync::atomic::Ordering::SeqCst);
        fails.then(|| JournalAnswer::replay(large.clone()))
    });
    let changed = |mut messages: Vec<Message>| {
        let [_, Part::ToolResult(old)] = messages[0].parts.as_mut_slice() else {
            panic!("{messages:?}");
        };
        old.content = vec![ResultPart::Text("short".into())];
        messages
    };
    block(async {
        for fails in [true, false] {
            let mut hook = harness(journal.address(), "history = true", vec![vec![stop()]; 3])
                .with_limits("memory_mb = 16".parse().unwrap())
                .start()
                .await
                .unwrap();
            let mut messages = changed(prepare(&mut hook).await.unwrap().messages);
            ask(&mut hook, &messages).await;
            messages.push(told(&call(&mut hook, "c1", "read").await.unwrap()));
            messages.push(told(&call(&mut hook, "c2", "read").await.unwrap()));
            ask(&mut hook, &messages).await;
            messages.push(user("a"));
            if fails {
                assert_eq!(ask(&mut hook, &messages).await, [], "{}", hook.record());
            }
            assert_eq!(ask(&mut hook, &messages).await, [stop()]);
        }
    });
    let calls = asked_for(&journal);
    let keys: Vec<&str> = calls.iter().map(JournalRequest::key).collect();
    let [one, two, three] = ["model/1", "model/2", "model/3"];
    assert_eq!(keys, [one, two, three, three, one, two, three]);
    // The new instance sent the message again.
    assert_eq!(delta(&calls[3]), "0+: tool, user, tool, tool, user");
    let new = &calls[3].body["input"]["messages"]["new"];
    assert_eq!(
        new[0]["parts"],
        json!([result("c1", "buy milk"), result("old", "short")])
    );
    assert_eq!(
        new[2]["parts"][0],
        result("c1", "buy milk"),
        "equal to that in the history"
    );
    assert_eq!(new[3]["parts"][0], reference("c2", "c2"));
    let sha256 = |at: usize| &calls[at].body["input"]["messages"]["sha256"];
    assert_eq!([sha256(0), sha256(1), sha256(3)], [sha256(4), sha256(5), sha256(6)]);
}

#[test]
fn the_results_this_hook_adds_to_a_history_are_new() {
    let journal = FakeJournal::start();
    let call = json!({"type": "tool-call", "id": "a", "name": "read", "arguments": "{}"});
    journal.set_history(json!([{"role": "assistant", "parts": [call]}]));
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]]).await;
        turn(&mut hook, &[user("now")]).await;
    });
    assert_eq!(deltas(&journal), ["1+: tool, user"]);
    let new = &asked_for(&journal)[0].messages[1];
    assert_eq!(new["parts"][0]["content"][0]["text"], UNKNOWN);
}

/// The hook runs out of memory over a stored answer. The new instance asks
/// for the history again, also when the request it gets was prepared by the
/// one before: written in this hook's own bytes, the conversation would have
/// another chain than in a rerun.
#[test]
fn a_new_instance_builds_on_the_history_it_is_given_again() {
    for prepared_before in [false, true] {
        let journal = FakeJournal::start();
        let given = in_other_bytes(&earlier());
        let large = json!([{"type": "text-delta", "text": "x".repeat(12 * 1024 * 1024)}]);
        let first = std::sync::atomic::AtomicBool::new(true);
        journal.script(move |request| match request.line().as_str() {
            "begin model/2" if first.swap(false, std::sync::atomic::Ordering::SeqCst) => {
                Some(JournalAnswer::replay(large.clone()))
            }
            _ => (request.function == "history").then(|| given.clone()),
        });
        let now = [user("one"), user("two")];
        block(async {
            let mut hook = harness(journal.address(), "history = true", vec![vec![stop()]; 3])
                .with_limits("memory_mb = 16".parse().unwrap())
                .start()
                .await
                .unwrap();
            turn(&mut hook, &now[..1]).await;
            let prepared = hook.prepare(request(now.to_vec())).await.unwrap().unwrap();
            assert_eq!(hook.complete(prepared.clone()).await.unwrap(), []);
            if prepared_before {
                assert_eq!(hook.complete(prepared).await.unwrap(), [stop()]);
            } else {
                turn(&mut hook, &now).await;
            }
        });
        let asked = ["history", "begin model/2", "end model/2"];
        assert_eq!(journal.lines()[4..], asked, "{prepared_before}");
        assert_eq!(deltas(&journal), ["2+: user", "3+: user", "2+: user, user"]);

        // A rerun, whose instance did not fail.
        block(async {
            let mut hook = start(&journal, "history = true", Vec::new()).await;
            turn(&mut hook, &now[..1]).await;
            turn(&mut hook, &now).await;
        });
        let calls = asked_for(&journal);
        let sha256 = |at: usize| &calls[at].body["input"]["messages"]["sha256"];
        assert_eq!([sha256(0), sha256(2)], [sha256(3), sha256(4)]);
    }
}

#[test]
fn a_model_call_without_the_history_it_needs_fails() {
    let journal = FakeJournal::start();
    journal.script(|request| (request.function == "history").then(|| JournalAnswer::refused(500, "the disk is full")));
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]]).await;
        assert_eq!(
            completion_error(&mut hook).await,
            format!(
                "the journal at {} did not give the history: it answered HTTP 500: the disk is full",
                journal.url()
            )
        );
        journal.script(|_| None);
        assert_eq!(complete(&mut hook).await, [stop()]);
    });
    assert_eq!(journal.lines(), ["history", "history", "begin model/1", "end model/1"]);
}

/// The page's example of a call that builds on its example of a history is
/// what the hook sends.
#[test]
fn the_call_after_the_history_of_the_protocol_page_is_as_it_says() {
    let page = include_str!("../../../docs/10-journal-protocol.md");
    let examples = page.split("```json\n").skip(1);
    let examples: Vec<&str> = examples.map(|rest| rest.split("```").next().unwrap()).collect();
    let find = |what: &str| *examples.iter().find(|example| example.contains(what)).unwrap();
    let history = find("{\"messages\": [").to_string();
    let call: Value = serde_json::from_str(find("\"count\":4")).unwrap();

    let journal = FakeJournal::start();
    journal.script(move |request| (request.function == "history").then(|| JournalAnswer::Status(200, history.clone())));
    block(async {
        let mut hook = start(&journal, "history = true", vec![vec![stop()]]).await;
        let mut request = request(vec![user("Is the shop still open?")]);
        request.system = vec!["You are a helpful assistant.".into()];
        request.tools = vec![tool("read_file", Some("\"pure\""))];
        request.tools[0].description = "Reads a file.".into();
        request.params = vec![("max-tokens".into(), "1024".into())];
        let prepared = hook.prepare(request).await.unwrap().unwrap();
        assert_eq!(hook.complete(prepared).await.unwrap(), [stop()]);
    });
    // The hash of the input says that it is the same to the byte.
    assert_eq!(asked_for(&journal)[0].body, call);
}

// ---- in sessions

/// The fixture hooks around the entry `journal`, with `driver` and `input` as
/// their config, `model` as the model's entries, one tool, `greet`, and a
/// gate that allows every call.
fn fixtures(journal: &str, driver: &str, input: &str, model: &str) -> String {
    let one = |kind: &str, config: &str| hook(kind, kind, kind, config);
    [
        MANIFEST_HEADER.to_string(),
        one("driver", driver),
        one("input", input),
        journal.to_string(),
        model.to_string(),
        one("tools", "config = { tool = \"greet\", result = \"new\" }"),
        one("gate", "config = { decision = \"allow\" }"),
        one("output", ""),
    ]
    .concat()
}

/// The journal in both stacks, listed first.
fn journal_hook(journal: &FakeJournal, config: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"journal\"\npath = '{}'\nconfig = {{ url = \"{}\", token = {{ env = \"JOURNAL_TOKEN\" }}{config} }}\npermissions = {{ http = [\"{}\"], schemes = [\"http\"] }}\n",
        component("aw-journal").display(),
        journal.url(),
        journal.address()
    )
}

/// The entries of the Anthropic model, which is `fake`, and a shell.
fn model_and_shell(fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}

[[hook]]
name = "shell"
kind = "tools"
path = '{}'
permissions = {{ process = ["sh"], fs = [{{ host = "{{cwd}}", mode = "rw" }}] }}
"#,
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address(),
        component("aw-tools-shell").display(),
    )
}

/// The environment of `home` with what the hooks of [`agent`] need.
fn agent_env(home: &TestHome) -> aw_data::ProcessEnv {
    let env = home
        .env()
        .with_var("ANTHROPIC_API_KEY", "sk-test")
        .with_var("JOURNAL_TOKEN", TOKEN);
    match std::env::var_os("PATH") {
        Some(path) => env.with_var("PATH", path.to_string_lossy()),
        None => env,
    }
}

/// aw's default hooks with the journal, the Anthropic model, a shell and a
/// gate that allows every call.
fn agent(home: &TestHome, journal: &FakeJournal, fake: &FakeAnthropic, terminal: &ScriptedTerminal) -> Run {
    agent_with(home, journal, fake, terminal, "", "")
}

/// [`agent`] with `config` added to the journal's, and the entries `extra`
/// at the end of the manifest.
fn agent_with(
    home: &TestHome,
    journal: &FakeJournal,
    fake: &FakeAnthropic,
    terminal: &ScriptedTerminal,
    config: &str,
    extra: &str,
) -> Run {
    let gate = hook("allow", "gate", "gate", "config = { decision = \"allow\" }");
    let manifest = format!(
        "[aw]\nmanifest = 1\nremove = [\"gate\"]\n{}{}{gate}{extra}",
        journal_hook(journal, config),
        model_and_shell(fake)
    );
    let env = agent_env(home);
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

fn shell(command: &str) -> Reply {
    Reply::tool_use("shell", json!({ "command": command }))
}

/// Waits for `ready`, for at most a minute.
fn wait_until(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_second_run_goes_through_the_first_without_the_model_or_the_tools() {
    let journal = FakeJournal::start();
    let one_shot = || ScriptedTerminal::chat(["go"]).one_shot().piped_output();
    let (first, second) = (TestHome::new(), TestHome::new());

    let fake = FakeAnthropic::start([shell("echo ran >> ran.txt"), Reply::fixture("done")]);
    let terminal = one_shot();
    agent(&first, &journal, &fake, &terminal).outcome();
    assert!(first.work_dir().join("ran.txt").is_file());
    let said = terminal.stdout();
    assert!(!said.is_empty());
    let begun = journal.lines();
    assert_eq!(
        begun,
        [
            "begin model/1",
            "end model/1",
            "begin toolu_09",
            "end toolu_09",
            "begin model/2",
            "end model/2"
        ]
    );

    let fake = FakeAnthropic::start([]);
    let terminal = one_shot();
    agent(&second, &journal, &fake, &terminal).outcome();
    assert_eq!(terminal.stdout(), said);
    assert!(fake.requests().is_empty());
    assert!(!second.work_dir().join("ran.txt").exists());
    assert_eq!(
        journal.lines()[begun.len()..],
        ["begin model/1", "begin toolu_09", "begin model/2"]
    );
}

/// The conversation a fake model was asked with, without the system prompt.
fn conversation(request: &aw_test::Request) -> Vec<String> {
    let transcript = request.transcript();
    let lines = transcript
        .lines()
        .skip_while(|line| !line.starts_with("user: ") && !line.starts_with("assistant: "));
    lines.map(str::to_string).collect()
}

/// aw's default context hook stands above the journal here, as it does in
/// every manifest that keeps it.
#[test]
fn every_request_of_a_session_starts_with_the_history() {
    let journal = FakeJournal::start();
    journal.set_history(earlier());
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["one", "two"]).color(false);
    agent_with(&home, &journal, &fake, &terminal, ", history = true", "").outcome();

    let requests = fake.requests();
    let before = [
        "user: text \"before\"",
        "assistant: text \"Yes.\"",
        "user: text \"one\"",
    ];
    assert_eq!(conversation(&requests[0]), before);
    let after = ["assistant: text \"Done.\"", "user: text \"two\""];
    assert_eq!(conversation(&requests[1]), [&before[..], &after[..]].concat());

    // The model calls are numbered from 1, and have the history in them.
    assert_eq!(
        journal.lines(),
        [
            "history",
            "begin model/1",
            "end model/1",
            "begin model/2",
            "end model/2"
        ]
    );
    let messages = &journal.requests()[1].messages;
    let mut expected = earlier();
    let now = json!({"role": "user", "parts": [{"type": "text", "text": "one"}]});
    expected.as_array_mut().unwrap().push(now);
    assert_eq!(Value::Array(messages.clone()), expected);
}

#[test]
fn a_session_without_its_history_ends_before_the_model_is_asked() {
    let journal = FakeJournal::start();
    journal.script(|_| Some(JournalAnswer::refused(500, "the disk is full")));
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    let terminal = ScriptedTerminal::chat(["go"]).one_shot();
    let run = agent_with(&home, &journal, &fake, &terminal, ", history = true", "");
    let error = run.result.unwrap_err().to_string();
    let expected = format!(
        "the journal at {} did not give the history: it answered HTTP 500: the disk is full",
        journal.url()
    );
    assert!(error.contains(&expected), "{error}");
    assert!(fake.requests().is_empty());
    assert_eq!(journal.lines(), ["history"]);
}

/// Compaction replaces the messages of its session, so the history has to
/// be put in after it.
#[test]
fn a_compacted_session_keeps_its_history() {
    let journal = FakeJournal::start();
    journal.set_history(earlier());
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("done"),
        // The summary of the first turn.
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let compact = format!(
        "\n[[hook]]\nname = \"compact\"\nkind = \"context\"\npath = '{}'\nconfig = {{ threshold = 1, keep_turns = 1 }}\npermissions = {{ conversation = \"write\" }}\n",
        component("aw-context-compact").display()
    );
    let terminal = ScriptedTerminal::chat(["one", "two"]).color(false);
    agent_with(&home, &journal, &fake, &terminal, ", history = true", &compact).outcome();
    let requests = fake.requests();
    assert_eq!(requests.len(), 3);
    assert!(!requests[1].transcript().contains("before"), "summarised");
    let last = conversation(&requests[2]);
    assert_eq!(last[..2], ["user: text \"before\"", "assistant: text \"Yes.\""]);
    assert!(last[2].contains("Summary of the earlier conversation"), "{last:?}");
    assert_eq!(last[3..], ["user: text \"two\""]);
}

#[test]
fn the_stop_waits_for_the_store_while_the_text_streams() {
    let journal = FakeJournal::start();
    let fake = FakeAnthropic::start([
        Reply::Stream(
            // A completion with text and a tool call.
            match (Reply::fixture("hello"), shell("true")) {
                (Reply::Stream(text), Reply::Stream(tool)) => {
                    let text = text.split("event: message_delta").next().unwrap().to_string();
                    let tool = tool.split_once("event: content_block_start").unwrap().1;
                    text + "event: content_block_start" + &tool.replace("\"index\":0", "\"index\":2")
                }
                other => panic!("{other:?}"),
            },
        ),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go"]).color(false);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    {
        let (seen, terminal) = (seen.clone(), terminal.clone());
        journal.script(move |request| {
            if request.line() == "end model/1" {
                wait_until("the text never showed", || terminal.screen().contains("Hello"));
                std::thread::sleep(Duration::from_millis(300));
                *seen.lock().unwrap() = Some(Instant::now());
            }
            None
        });
    }
    let home = TestHome::new();
    agent(&home, &journal, &fake, &terminal).outcome();
    let stored = seen.lock().unwrap().unwrap();
    let requests = journal.requests();
    let tool = requests
        .iter()
        .find(|request| request.line() == "begin toolu_09")
        .unwrap();
    assert!(
        tool.at >= stored,
        "the tool call began before the completion was stored"
    );
}

#[test]
fn a_run_whose_journal_is_lost_ends() {
    let journal = FakeJournal::start();
    journal.script(|request| (request.key() == "toolu_09").then(|| JournalAnswer::refused(409, "another command")));
    let home = TestHome::new();
    let fake = FakeAnthropic::start([shell("touch ran.txt"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["go"]).one_shot();
    let run = agent(&home, &journal, &fake, &terminal);
    let events = format!("{:?}{}", run.events, terminal.screen());
    let error = run.result.unwrap_err().to_string();
    assert!(error.contains(&lost(&journal)), "{error}");
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(journal.lines(), ["begin model/1", "end model/1", "begin toolu_09"]);
    assert!(!home.work_dir().join("ran.txt").exists());
    assert!(!error.contains(TOKEN) && !events.contains(TOKEN), "{error}\n{events}");
}

/// What the journal hook of the one session in `home` has noted of its tool
/// calls: whether one is in flight, and for each of those with `toolu_09`
/// whether the service has its result.
fn noted(home: &Path) -> (bool, Vec<bool>) {
    let sessions = std::fs::read_dir(home.join("state/sessions")).unwrap();
    let dirs: Vec<_> = sessions.map(|session| session.unwrap().path()).collect();
    let [session] = dirs.as_slice() else { panic!("{dirs:?}") };
    let dir = aw_data::session::hook_state_dir(session, "journal");
    let read = |key: &str| std::fs::read(aw_data::session::state_file(&dir, key)).ok();
    // The first byte of the SHA-256 of the id.
    let ids = read(&format!("tool-ids.{}", &sha256("toolu_09")[..2]));
    let ids: Value = ids.map(|ids| serde_json::from_slice(&ids).unwrap()).unwrap_or_default();
    let calls = ids["ids"]["toolu_09"].as_array().cloned().unwrap_or_default();
    (
        read("lost").is_some(),
        calls.iter().map(|digest| !digest.is_null()).collect(),
    )
}

/// So aw can be killed at any time: a session that is carried on finds that
/// a call was in flight, or the call with its number used.
#[test]
fn a_tool_call_is_noted_before_the_service_hears_of_it() {
    let journal = FakeJournal::start();
    let result = json!({"call-id": "toolu_09", "content": [], "is-error": false, "status": null});
    journal.store("toolu_09#2", result);
    let home = TestHome::new();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let (seen, home) = (seen.clone(), home.aw_home());
        journal.script(move |request| {
            seen.lock().unwrap().push((request.line(), noted(&home)));
            (request.line() == "begin toolu_09#3").then(JournalAnswer::unknown)
        });
    }
    // The scripted model gives every call the id `toolu_09`.
    let fake = FakeAnthropic::start([shell("true"), shell("true"), shell("true"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["go"]).one_shot();
    let run = agent(&home, &journal, &fake, &terminal);
    run.outcome();
    let seen = seen.lock().unwrap();
    let seen: Vec<_> = seen
        .iter()
        .map(|(line, (in_flight, stored))| (line.as_str(), *in_flight, stored.as_slice()))
        .collect();
    assert_eq!(
        seen,
        [
            ("begin model/1", false, &[][..]),
            ("end model/1", false, &[]),
            ("begin toolu_09", true, &[false]),
            ("end toolu_09", true, &[false]),
            ("begin model/2", false, &[true]),
            ("end model/2", false, &[true]),
            ("begin toolu_09#2", true, &[true, false]),
            ("begin model/3", false, &[true, true]),
            ("end model/3", false, &[true, true]),
            ("begin toolu_09#3", true, &[true, true, false]),
            ("begin model/4", false, &[true, true, false]),
            ("end model/4", false, &[true, true, false]),
        ]
    );
}

/// The chat goes on, and the next call with the same id has another key: the
/// service may have noted the first.
#[test]
fn a_tool_call_interrupted_while_the_service_is_asked_is_over() {
    let journal = FakeJournal::start();
    journal.script(|request| {
        (request.line() == "begin toolu_09").then(|| JournalAnswer::run().after(Duration::from_secs(3)))
    });
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        shell("touch first.txt"),
        shell("touch second.txt"),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go", "go on"]).color(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            wait_until("the service was never asked", || {
                journal.lines().contains(&"begin toolu_09".to_string())
            });
            terminal.interrupt();
        });
        agent(&home, &journal, &fake, &terminal).outcome();
    });
    let lines = journal.lines();
    assert_eq!(
        lines[2..],
        [
            "begin toolu_09",
            "begin model/2",
            "end model/2",
            "begin toolu_09#2",
            "end toolu_09#2",
            "begin model/3",
            "end model/3"
        ]
    );
    assert_eq!(noted(&home.aw_home()), (false, vec![false, true]));
    assert!(!home.work_dir().join("first.txt").exists());
    assert!(home.work_dir().join("second.txt").exists());
}

#[test]
fn an_interrupted_tool_call_is_cancelled_and_sends_no_end() {
    let journal = FakeJournal::start();
    let home = TestHome::new();
    let fake = FakeAnthropic::start([shell("touch began; sleep 2; touch ended")]);
    let terminal = ScriptedTerminal::chat(["go"]).color(false);
    let began = home.work_dir().join("began");
    let pressed = {
        let terminal = terminal.clone();
        std::thread::spawn(move || {
            wait_until("the command never started", || began.exists());
            terminal.interrupt();
        })
    };
    let run = agent(&home, &journal, &fake, &terminal);
    pressed.join().unwrap();
    // The call is over, so the session can be carried on, and a later call
    // with this id has another key.
    run.outcome();
    assert_eq!(noted(&home.aw_home()), (false, vec![false]));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!home.work_dir().join("ended").exists(), "the command went on");
    assert_eq!(journal.lines(), ["begin model/1", "end model/1", "begin toolu_09"]);
}

#[test]
fn an_interrupted_completion_sends_no_end() {
    let journal = FakeJournal::start();
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::stall_after("hello", 9)]);
    let terminal = ScriptedTerminal::chat(["go"]).color(false);
    let pressed = {
        let terminal = terminal.clone();
        std::thread::spawn(move || {
            wait_until("the text never showed", || terminal.screen().contains("Hello"));
            terminal.interrupt();
        })
    };
    agent(&home, &journal, &fake, &terminal).outcome();
    pressed.join().unwrap();
    assert_eq!(journal.lines(), ["begin model/1"]);
}

#[test]
fn a_denying_gate_still_denies_a_call_with_a_stored_result() {
    let journal = FakeJournal::start();
    journal.store("scripted-0", stored_result("old", Value::Null));
    let home = TestHome::new();
    let manifest = |decision: &str| {
        format!(
            "{MANIFEST_HEADER}{}{}{}{}{}{}{}",
            hook(
                "driver",
                "driver",
                "driver",
                r#"config = { tool_calls = '[{"name": "greet", "arguments": "{}"}]' }"#,
            ),
            hook("input", "input", "input", "config = { messages = '[]' }"),
            journal_hook(&journal, ""),
            hook("model", "model", "model", ""),
            hook(
                "tools",
                "tools",
                "tools",
                "config = { tool = \"greet\", result = \"new\" }"
            ),
            hook(
                "gate",
                "gate",
                "gate",
                &format!("config = {{ decision = \"{decision}\" }}")
            ),
            hook("output", "output", "output", ""),
        )
    };
    let env = home.env().with_var("JOURNAL_TOKEN", TOKEN);
    let trace = |decision: &str| {
        let resolved = home.resolve_with(&manifest(decision), aw_data::Defaults::default(), &env);
        home.run_in(&resolved, &env).trace().join("\n")
    };
    let denied = trace("deny");
    assert!(denied.contains("greet") && !denied.contains("old"), "{denied}");
    assert_eq!(journal.lines(), Vec::<String>::new());
    let allowed = trace("allow");
    assert!(allowed.contains("old") && !allowed.contains("new"), "{allowed}");
}

/// A driver may make a tool call as soon as it reads it, before the answer
/// has ended.
#[test]
fn a_tool_call_is_passed_on_only_once_its_answer_is_stored() {
    let journal = FakeJournal::start();
    let stored = std::sync::Arc::new(std::sync::Mutex::new(None));
    {
        let stored = stored.clone();
        journal.script(move |request| {
            if request.line() == "end model/1" {
                std::thread::sleep(Duration::from_millis(500));
                *stored.lock().unwrap() = Some(Instant::now());
            }
            None
        });
    }
    let home = TestHome::new();
    let manifest = fixtures(
        &journal_hook(&journal, ""),
        "config = { eager = \"true\" }",
        "config = { messages = '[\"hi\"]' }",
        &hook(
            "model",
            "model",
            "model",
            "config = { tool_call = \"greet\", reply = \"hello\" }",
        ),
    );
    let env = home.env().with_var("JOURNAL_TOKEN", TOKEN);
    let resolved = home.resolve_with(&manifest, aw_data::Defaults::default(), &env);
    let trace = home.run_in(&resolved, &env).trace().join("\n");
    assert!(trace.contains("call greet: ok: new"), "{trace}");
    let stored = stored.lock().unwrap().unwrap();
    let requests = journal.requests();
    let tool = requests
        .iter()
        .find(|request| request.line() == "begin call-1")
        .unwrap();
    assert!(
        tool.at >= stored,
        "the tool call began before the completion was stored"
    );
}

/// Three calls at once: one is stored, one still runs, and the hook fails
/// over the stored result of the third. That a call is over does not hide
/// that another is not, from the next instance or a resumed session.
#[test]
fn a_hook_that_fails_with_several_tool_calls_in_flight_ends_the_run() {
    let journal = FakeJournal::start();
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_uses(
            ["sleep 60", "echo quick", "echo replayed"].map(|command| ("shell", json!({"command": command}))),
        ),
        Reply::fixture("done"),
    ]);
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    journal.script(move |request| {
        match request.line().as_str() {
            "end toolu_10" => ended.store(true, std::sync::atomic::Ordering::SeqCst),
            "begin toolu_11" => {
                wait_until("the second call never ended", || {
                    ended.load(std::sync::atomic::Ordering::SeqCst)
                });
                let large = stored_result(&"x".repeat(12 * 1024 * 1024), Value::Null);
                return Some(JournalAnswer::replay(large).after(Duration::from_millis(500)));
            }
            _ => {}
        }
        None
    });
    let manifest = fixtures(
        &format!("{}limits = {{ memory_mb = 16 }}\n", journal_hook(&journal, "")),
        "config = { parallel = \"true\" }",
        "config = { messages = '[\"hi\"]' }",
        &model_and_shell(&fake),
    );
    let env = agent_env(&home);
    let resolved = home.resolve_with(&manifest, aw_data::Defaults::default(), &env);
    let run = home.run_in(&resolved, &env);
    let trace = run.trace().join("\n");
    assert!(trace.contains("exceeded its memory limit of 16 MiB"), "{trace}");
    let mut lines = journal.lines();
    lines.sort();
    let expected = [
        "begin model/1",
        "begin toolu_09",
        "begin toolu_10",
        "begin toolu_11",
        "end model/1",
        "end toolu_10",
    ];
    assert_eq!(lines, expected, "{trace}");

    home.resume(&resolved, &env, &run.outcome().id).outcome();
    assert_eq!(journal.lines().len(), expected.len(), "nothing was asked again");
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn keys_go_on_in_a_new_instance_of_the_hook() {
    let journal = FakeJournal::start();
    let home = TestHome::new();
    let manifest = format!(
        "{MANIFEST_HEADER}{}{}{}{}{}{}{}",
        hook(
            "driver",
            "driver",
            "driver",
            r#"config = { tool_calls = '[{"name": "greet", "arguments": "{}"}]' }"#,
        ),
        hook("input", "input", "input", "config = { messages = '[\"hi\"]' }"),
        journal_hook(&journal, ""),
        hook("model", "model", "model", "config = { reply = \"hello\" }"),
        hook(
            "tools",
            "tools",
            "tools",
            "config = { tool = \"greet\", result = \"new\" }"
        ),
        hook("gate", "gate", "gate", "config = { decision = \"allow\" }"),
        hook("output", "output", "output", ""),
    );
    let env = home.env().with_var("JOURNAL_TOKEN", TOKEN);
    let resolved = home.resolve_with(&manifest, aw_data::Defaults::default(), &env);
    let first = home.run_in(&resolved, &env);
    let id = first.outcome().id.clone();
    home.resume(&resolved, &env, &id).outcome();
    assert_eq!(
        journal.lines(),
        [
            "begin model/1",
            "end model/1",
            "begin scripted-0",
            "end scripted-0",
            "begin model/2",
            "end model/2",
            "begin scripted-0#2",
            "end scripted-0#2"
        ]
    );
}
