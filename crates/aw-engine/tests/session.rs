//! Component tests: real fixture components linked into sessions.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use aw_data::manifest::SourceRef;
use aw_data::{DefaultHook, Defaults, HookKind};
use aw_engine::{EngineError, SessionEvent};
use aw_test::{MANIFEST_HEADER, TestHome, fixture, hook};

fn manifest(hooks: &[String]) -> String {
    format!("{MANIFEST_HEADER}{}", hooks.concat())
}

/// A manifest that takes the defaults it is resolved with.
fn with_defaults(hooks: &[String]) -> String {
    manifest(hooks).replace("defaults = false\n", "")
}

fn driver(extra: &str) -> String {
    hook("driver", "driver", "driver", extra)
}

fn input(messages: &str) -> String {
    hook(
        "input",
        "input",
        "input",
        &format!("config = {{ messages = '{messages}' }}"),
    )
}

#[test]
fn a_turn_runs_through_every_kind_of_hook() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[
        driver(""),
        input(r#"["what is six times seven?"]"#),
        hook("context", "context", "context", "config = { tag = 'be brief' }"),
        hook(
            "model",
            "model",
            "model",
            "config = { tool_call = 'lookup', reply = 'it is 42' }",
        ),
        hook("output", "output", "output", ""),
        hook("gate", "gate", "gate", "config = { decision = 'allow' }"),
        hook("tools", "tools", "tools", "config = { tool = 'lookup', result = '42' }"),
    ]));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "input: what is six times seven?",
            "system: be brief",
            "assistant: ",
            "call lookup: ok: 42",
            "system: be brief",
            "assistant: it is 42",
        ]
    );
    assert!(run.events.is_empty(), "{:?}", run.events);
}

#[test]
fn a_two_entry_middleware_stack_runs_outermost_first() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook("outer", "context", "context", "config = { tag = 'outer' }"),
        hook("inner", "context", "context", "config = { tag = 'inner' }"),
        hook("prefix", "model", "model", "config = { prefix = '[mw] ' }"),
        hook("model", "model", "model", "config = { reply = 'hello' }"),
        hook("output", "output", "output", ""),
    ]));
    assert_eq!(
        home.run(&manifest).trace(),
        ["input: hi", "system: outer | inner", "assistant: [mw] hello"]
    );
}

#[test]
fn terminal_defaults_answer_for_missing_hooks() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[
        driver(r#"config = { tool_calls = '[{"name": "anything"}]' }"#),
        input(r#"["hi"]"#),
        hook(
            "model",
            "model",
            "model",
            "config = { tool_call = 'lookup', reply = 'ok' }",
        ),
        hook("output", "output", "output", ""),
    ]));
    assert_eq!(
        home.run(&manifest).trace(),
        [
            "input: hi",
            "system: ",
            "assistant: ",
            "call lookup: error: denied: no gate allowed the call",
            "system: ",
            "assistant: ok",
            "call anything: hook-error: invalid-input: no tools hook has a tool named `anything`",
        ]
    );
}

#[test]
fn a_gate_that_denies_stops_the_call() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook(
            "model",
            "model",
            "model",
            "config = { tool_call = 'lookup', reply = 'ok' }",
        ),
        hook("output", "output", "output", ""),
        hook("strict", "gate", "gate", "config = { decision = 'deny' }"),
        hook("lenient", "gate", "gate", "config = { decision = 'allow' }"),
        hook("tools", "tools", "tools", "config = { tool = 'lookup', result = '42' }"),
    ]));
    let trace = home.run(&manifest).trace();
    assert_eq!(
        trace[3],
        "call lookup: error: denied: the fixture gate denies every call"
    );
}

#[test]
fn uses_binds_an_import_to_a_named_stack() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook(
            "context",
            "context",
            "context",
            "config = { summarize = 'true' }\nuses = { model = 'cheap' }",
        ),
        hook("main", "model", "model", "config = { reply = 'from main' }"),
        hook(
            "cheap",
            "model",
            "model",
            "config = { reply = 'from cheap' }\nstack = 'cheap'",
        ),
        hook("output", "output", "output", ""),
    ]));
    assert_eq!(
        home.run(&manifest).trace(),
        ["input: hi", "system: summary: from cheap", "assistant: from main"]
    );
}

fn defaults() -> Defaults {
    let default = |name: &str, kind: HookKind| DefaultHook {
        name: name.to_string(),
        kind,
        source: SourceRef::path(fixture(name).display().to_string(), Path::new("/")),
        sha256: None,
    };
    Defaults::new(vec![
        default("driver", HookKind::Driver),
        default("model", HookKind::Model),
        default("output", HookKind::Output),
    ])
}

#[test]
fn defaults_sit_at_the_bottom_of_their_stacks() {
    let home = TestHome::new();
    let manifest = home.resolve_with(
        &with_defaults(&[
            input(r#"["hi"]"#),
            hook("prefix", "model", "model", "config = { prefix = '[mw] ' }"),
        ]),
        defaults(),
        &home.env(),
    );
    assert_eq!(
        home.run(&manifest).trace(),
        ["input: hi", "system: ", "assistant: [mw] hi"]
    );
}

#[test]
fn a_manifest_entry_replaces_the_default_of_the_same_name_in_place() {
    let home = TestHome::new();
    let manifest = home.resolve_with(
        &with_defaults(&[
            hook("model", "model", "model", "config = { reply = 'replaced' }"),
            input(r#"["hi"]"#),
            hook("prefix", "model", "model", "config = { prefix = '[mw] ' }"),
        ]),
        defaults(),
        &home.env(),
    );
    assert_eq!(
        home.run(&manifest).trace(),
        ["input: hi", "system: ", "assistant: [mw] replaced"]
    );
}

#[test]
fn a_driver_error_ends_the_session() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[driver(""), input("not json")]));
    match home.run(&manifest).result {
        Err(EngineError::DriverFailed { hook, message }) => {
            assert_eq!(hook.name, "driver");
            assert!(message.starts_with("invalid input: "), "{message}");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn hook_logs_go_to_the_session_log_and_warnings_to_the_frontend() {
    let home = TestHome::new();
    let manifest = home.resolve(&format!(
        "{MANIFEST_HEADER}log = {{ level = 'debug', stderr = 'info' }}\n{}",
        [
            driver(""),
            input(r#"["hi"]"#),
            hook("context", "context", "context", ""),
            hook("model", "model", "model", ""),
            hook("output", "output", "output", ""),
        ]
        .concat()
    ));
    let run = home.run(&manifest);
    let outcome = run.outcome();
    let log = std::fs::read_to_string(&outcome.log_file).unwrap();
    let record: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(record["hook"], "context");
    assert_eq!(record["level"], "info");
    assert_eq!(record["message"], "prepared request");
    assert_eq!(record["session"], outcome.id.as_str());
    assert_eq!(record["fields"]["fixture"], "context");
    assert!(
        matches!(&run.events[..], [SessionEvent::Log(record)] if record.message == "prepared request"),
        "{:?}",
        run.events
    );
}

#[test]
fn a_session_writes_only_inside_the_aw_home_and_the_lock() {
    let home = TestHome::new();
    let manifest = home.resolve(&manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook("context", "context", "context", ""),
        hook("model", "model", "model", ""),
        hook("output", "output", "output", ""),
    ]));
    let id = home.run(&manifest).outcome().id.clone();
    let files = home.files();
    let unexpected: Vec<_> = files
        .iter()
        .filter(|file| {
            !(file.starts_with("home/cache/compiled/") && file.ends_with(".cwasm")
                || *file == &format!("home/state/sessions/{id}/hooks/driver/trace")
                || *file == &format!("home/state/sessions/{id}/lock")
                || *file == &format!("home/state/logs/aw/{id}.jsonl")
                || *file == "work/aw.toml"
                || *file == "work/aw.lock")
        })
        .collect();
    assert!(unexpected.is_empty(), "unexpected files: {unexpected:?}");
    assert!(files.contains(&"work/aw.lock".to_string()));
}
