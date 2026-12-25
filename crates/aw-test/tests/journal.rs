//! `aw-journal` against a loopback service: what it asks and stores, what
//! it replays, what it refuses, and that nothing acts on a result the
//! service does not have. The first half runs the hook alone, the second
//! whole sessions.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use aw_test::hooks::{
    HookError, Message, ModelEvent, Part, Request, ResultPart, Role, StopReason, ToolCall, ToolResult, ToolSpec, Usage,
};
use aw_test::{
    FakeAnthropic, FakeJournal, Harness, JournalAnswer, MANIFEST_HEADER, Reply, Run, Running, ScriptedTerminal,
    TestHome, Transcript, component, hook,
};
use serde_json::{Value, json};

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

fn request(messages: Vec<Message>) -> Request {
    Request {
        system: vec!["Be brief.".into()],
        messages,
        tools: Vec::new(),
        params: Vec::new(),
        meta: Vec::new(),
    }
}

async fn complete(hook: &mut Running) -> Vec<ModelEvent> {
    hook.complete(request(Vec::new())).await.unwrap()
}

/// The message of the `backend` error a completion consists of.
async fn completion_error(hook: &mut Running) -> String {
    match complete(hook).await.as_slice() {
        [ModelEvent::Error(HookError::Backend(message))] => message.clone(),
        other => panic!("{other:?}"),
    }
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
        json!({"system": ["Be brief."], "messages": [], "tools": [], "params": [], "meta": []})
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
fn a_result_that_cannot_be_stored_is_not_passed_on() {
    let slow = JournalAnswer::stored().after(Duration::from_secs(5));
    for (answer, reason) in [
        (
            JournalAnswer::refused(500, "disk full"),
            "it answered HTTP 500: disk full",
        ),
        (slow, "it did not answer within 1500 ms"),
    ] {
        let journal = FakeJournal::start();
        journal.script(move |request| (request.function == "end").then(|| answer.clone()));
        block(async {
            let completion = vec![say("Hello."), stop()];
            let mut hook = start(&journal, "timeout_ms = 1500", vec![completion.clone(), completion]).await;
            // A completion ends with an error in place of its stop. It is
            // not a reason to refuse what follows, and has the key again.
            for _ in 0..2 {
                let failed = HookError::Backend(format!(
                    "the model answered, but its answer could not be stored in the journal at {}, so the run cannot act on it: {reason}",
                    journal.url()
                ));
                assert_eq!(complete(&mut hook).await, [say("Hello."), ModelEvent::Error(failed)]);
            }
            let keys: BTreeSet<_> = journal.lines().into_iter().collect();
            assert_eq!(keys, BTreeSet::from(["begin model/1".into(), "end model/1".into()]));

            let started = Instant::now();
            assert_eq!(
                call_error(&mut hook, "c1").await,
                format!(
                    "the tool ran, but its result could not be stored in the journal at {}, so it is not passed on: {reason}",
                    journal.url()
                )
            );
            assert!(started.elapsed() >= Duration::from_millis(1500));
            assert_eq!(call_error(&mut hook, "c2").await, lost(&journal));
            assert_eq!(completion_error(&mut hook).await, lost(&journal));
        });
    }
}

#[test]
fn a_completion_that_failed_or_was_cut_short_is_passed_on_and_not_stored() {
    let journal = FakeJournal::start();
    let overloaded = ModelEvent::Error(HookError::Unavailable("overloaded".into()));
    let failed = vec![say("Hel"), overloaded.clone()];
    let failed_late = vec![say("Hello."), stop(), overloaded];
    let cut = vec![say("Hel")];
    let whole = vec![say("Hello."), stop()];
    let all = [failed, failed_late, cut, whole];
    block(async {
        let mut hook = start(&journal, "", all.to_vec()).await;
        for expected in all {
            assert_eq!(complete(&mut hook).await, expected);
        }
    });
    assert_eq!(
        journal.lines(),
        [
            "begin model/1",
            "begin model/1",
            "begin model/1",
            "begin model/1",
            "end model/1"
        ]
    );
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
fn unfinished_tool_calls_at_the_end_of_the_history_are_closed() {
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
        assert_eq!(text(result), "not run: the session ended before this call finished");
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

// ---- in sessions

/// The journal in both stacks, listed first.
fn journal_hook(journal: &FakeJournal, config: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"journal\"\npath = '{}'\nconfig = {{ url = \"{}\", token = {{ env = \"JOURNAL_TOKEN\" }}{config} }}\npermissions = {{ http = [\"{}\"], schemes = [\"http\"] }}\n",
        component("aw-journal").display(),
        journal.url(),
        journal.address()
    )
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
    let model = format!(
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
    );
    let gate = hook("allow", "gate", "gate", "config = { decision = \"allow\" }");
    let manifest = format!(
        "[aw]\nmanifest = 1\nremove = [\"gate\"]\n{}{model}{gate}{extra}",
        journal_hook(journal, config)
    );
    let mut env = home
        .env()
        .with_var("ANTHROPIC_API_KEY", "sk-test")
        .with_var("JOURNAL_TOKEN", TOKEN);
    if let Some(path) = std::env::var_os("PATH") {
        env = env.with_var("PATH", path.to_string_lossy());
    }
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
    let messages = journal.requests()[1].body["input"]["messages"].clone();
    let mut expected = earlier();
    let now = json!({"role": "user", "parts": [{"type": "text", "text": "one"}]});
    expected.as_array_mut().unwrap().push(now);
    assert_eq!(messages, expected);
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
    agent(&home, &journal, &fake, &terminal).outcome();
    pressed.join().unwrap();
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
