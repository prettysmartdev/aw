//! Component tests: real fixture components linked into sessions.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use aw_data::manifest::SourceRef;
use aw_data::session::{ConversationLog, Message, Part, Role, SessionLock, SessionRecord};
use aw_data::{DefaultHook, Defaults, ProcessEnv};
use aw_engine::{DeniedCapability, EngineError, SessionEvent};
use aw_test::{MANIFEST_HEADER, ScriptedTerminal, TestHome, fixture, hook};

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
            "call lookup: error: denied: there is no tool named `lookup`",
            "system: ",
            "assistant: ok",
            "call anything: hook-error: denied: there is no tool named `anything`",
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
    let default = |name: &str| DefaultHook {
        name: name.to_string(),
        source: SourceRef::path(fixture(name).display().to_string(), Path::new("/")),
        sha256: None,
        terminal: name == "output",
    };
    Defaults::new(vec![default("driver"), default("model"), default("output")])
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
            hook(
                "model",
                "model",
                "model",
                "replace = true\nconfig = { reply = 'replaced' }",
            ),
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
                || *file == &format!("home/state/sessions/{id}/session.json")
                || *file == &format!("home/state/logs/aw/{id}.jsonl")
                || *file == "work/aw.toml"
                || *file == "work/aw.lock")
        })
        .collect();
    assert!(unexpected.is_empty(), "unexpected files: {unexpected:?}");
    assert!(files.contains(&"work/aw.lock".to_string()));
}

/// A session whose context hook shows `status` as `lines` status lines,
/// with `grant` as its permissions.
fn status_session(home: &TestHome, lines: usize, grant: &str) -> (aw_test::Run, ScriptedTerminal) {
    let manifest = home.resolve(&manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook(
            "context",
            "context",
            "context",
            &format!("config = {{ status = 'ctx 12%', status_lines = '{lines}' }}\n{grant}"),
        ),
        hook("model", "model", "model", ""),
        hook("output", "output", "output", ""),
    ]));
    let terminal = ScriptedTerminal::chat(Vec::<String>::new());
    let run = home.run_on(&manifest, &home.env(), &terminal);
    (run, terminal)
}

#[test]
fn a_granted_hook_shows_status_lines_until_the_session_ends() {
    let home = TestHome::new();
    let (run, terminal) = status_session(&home, 1, "permissions = { status = 1 }");
    assert_eq!(run.trace(), ["input: hi", "system: ", "assistant: hi"]);
    assert!(run.events.is_empty(), "{:?}", run.events);
    assert_eq!(terminal.status(), [vec!["ctx 12%".to_string()], vec![]]);
}

#[test]
fn status_lines_without_a_grant_are_denied() {
    let home = TestHome::new();
    let (run, terminal) = status_session(&home, 1, "");
    match &run.events[..] {
        [SessionEvent::Denied(denial)] => {
            assert_eq!(denial.hook.name, "context");
            assert_eq!(denial.capability, DeniedCapability::Status { lines: 1, granted: 0 });
            assert_eq!(denial.to_string(), "hook `context` was denied showing status lines");
        }
        other => panic!("unexpected {other:?}"),
    }
    match &run.result {
        Err(EngineError::DriverFailed { message, .. }) => {
            assert_eq!(message, "hook `context` was denied showing status lines");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(terminal.status().is_empty());
}

#[test]
fn more_status_lines_than_granted_are_refused_whole() {
    let home = TestHome::new();
    let (run, terminal) = status_session(&home, 2, "permissions = { status = 1 }");
    match &run.events[..] {
        [SessionEvent::Denied(denial)] => {
            assert_eq!(denial.capability, DeniedCapability::Status { lines: 2, granted: 1 });
            assert_eq!(
                denial.to_string(),
                "hook `context` was denied showing 2 status lines; it is granted 1"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(terminal.status().is_empty(), "no line of the call is shown");
}

/// A chat session whose model asks for one tool call before it answers, so
/// the driver takes waiting messages once, between the two steps. `inputs`
/// are the input stack's entries; `queued` is what the user sent during the
/// turn, queued before the session starts.
fn queue_session(home: &TestHome, inputs: &[String], queued: &[&str]) -> (aw_test::Run, ScriptedTerminal) {
    let mut hooks = vec![driver("")];
    hooks.extend(inputs.iter().cloned());
    hooks.extend([
        hook(
            "model",
            "model",
            "model",
            "config = { tool_call = 'lookup', reply = 'done' }",
        ),
        hook("output", "output", "output", ""),
        hook("gate", "gate", "gate", "config = { decision = 'allow' }"),
        hook("tools", "tools", "tools", "config = { tool = 'lookup', result = '42' }"),
    ]);
    let manifest = home.resolve(&manifest(&hooks));
    let terminal = ScriptedTerminal::chat(Vec::<String>::new());
    terminal.queue(queued.iter().copied());
    let run = home.run_on(&manifest, &home.env(), &terminal);
    (run, terminal)
}

/// An input hook named `name` yielding `hi`, answering `take-waiting` as its
/// `queue` config says, with `extra` TOML lines.
fn queueing_input(name: &str, queue: &str, extra: &str) -> String {
    hook(
        name,
        "input",
        "input",
        &format!("config = {{ messages = '[\"hi\"]', queue = '{queue}' }}\n{extra}"),
    )
}

/// The trace of a turn in which the driver took `waiting` between steps.
/// The fixture model asks for the tool whenever a user message comes last,
/// so a turn that took messages makes one more call.
fn trace_with_waiting(waiting: &[&str]) -> Vec<String> {
    let step = ["system: ", "assistant: ", "call lookup: ok: 42"];
    let mut trace = vec!["input: hi"];
    trace.extend(step);
    if !waiting.is_empty() {
        trace.extend(waiting);
        trace.extend(step);
    }
    trace.extend(["system: ", "assistant: done"]);
    trace.into_iter().map(str::to_string).collect()
}

#[test]
fn a_granted_input_hook_takes_queued_lines_up_to_a_slash_command() {
    let home = TestHome::new();
    let input = queueing_input("input", "terminal", "permissions = { terminal = true }");
    let (run, terminal) = queue_session(&home, &[input], &["also b", "and c", "/model x", "after"]);
    assert_eq!(run.trace(), trace_with_waiting(&["waiting: also b", "waiting: and c"]));
    assert!(run.events.is_empty(), "{:?}", run.events);
    assert_eq!(terminal.taken(), ["also b", "and c"]);
    // Not a turn boundary: the slash command, and what follows it, wait for
    // `read-line` at the boundary.
    assert_eq!(terminal.still_queued(), ["/model x", "after"]);
}

#[test]
fn queued_lines_without_the_terminal_grant_are_refused() {
    let home = TestHome::new();
    let input = queueing_input("input", "terminal", "");
    let (run, terminal) = queue_session(&home, &[input], &["also b"]);
    assert_eq!(run.trace(), trace_with_waiting(&[]));
    match &run.events[..] {
        [SessionEvent::Denied(denial)] => {
            assert_eq!(denial.hook.name, "input");
            assert_eq!(denial.capability, DeniedCapability::Terminal);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert!(terminal.taken().is_empty());
    assert_eq!(terminal.still_queued(), ["also b"]);
}

#[test]
fn input_middleware_passes_take_waiting_on() {
    let home = TestHome::new();
    let outer = queueing_input("outer", "next", "");
    let inner = queueing_input("inner", "terminal", "permissions = { terminal = true }");
    let (run, terminal) = queue_session(&home, &[outer, inner], &["also b"]);
    assert_eq!(run.trace(), trace_with_waiting(&["waiting: also b"]));
    assert!(run.events.is_empty(), "{:?}", run.events);
    assert_eq!(terminal.taken(), ["also b"]);
}

#[test]
fn the_end_of_the_input_stack_has_nothing_waiting() {
    let home = TestHome::new();
    let input = queueing_input("input", "next", "permissions = { terminal = true }");
    let (run, terminal) = queue_session(&home, &[input], &["also b"]);
    assert_eq!(run.trace(), trace_with_waiting(&[]));
    assert!(run.events.is_empty(), "{:?}", run.events);
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(terminal.still_queued(), ["also b"]);
}

#[test]
fn an_input_hook_built_against_0_1_0_loads_and_has_nothing_waiting() {
    let home = TestHome::new();
    let input = hook(
        "input",
        "input",
        "input-v0-1",
        "config = { messages = '[\"hi\"]' }\npermissions = { terminal = true }",
    );
    let (run, terminal) = queue_session(&home, &[input], &["also b"]);
    assert_eq!(run.trace(), trace_with_waiting(&[]));
    assert!(run.events.is_empty(), "{:?}", run.events);
    assert!(run.result.is_ok(), "{:?}", run.result);
    // The line waits for the next turn, one turn per queued message.
    assert_eq!(terminal.still_queued(), ["also b"]);
}

/// Runs `test` on a fresh tokio runtime.
fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

/// The input fixture `fixture` with `config`, granted the terminal, on
/// `terminal`, started in the hook harness.
async fn harnessed_input(fixture_name: &str, config: &str, terminal: &ScriptedTerminal) -> aw_test::Running {
    aw_test::Harness::load(fixture(fixture_name))
        .unwrap()
        .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(toml::from_str(config).unwrap())
        .with_permissions(toml::from_str("terminal = true").unwrap())
        .with_terminal(terminal.clone())
        .start()
        .await
        .unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn a_model_event_too_large_to_cross_between_hooks_ends_the_stream_with_an_error() {
    use aw_engine::hooks::{HookError, ModelEvent, Request};
    block(async {
        let complete = async |reply: String| {
            let mut config = toml::Table::new();
            config.insert("reply".to_string(), reply.into());
            let mut hook = aw_test::Harness::load(fixture("model"))
                .unwrap()
                .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
                .with_config(config)
                .start()
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            let request = Request {
                system: vec![],
                messages: vec![],
                tools: vec![],
                params: vec![],
                meta: vec![],
            };
            let events = hook.complete(request).await.unwrap();
            hook.stop().await;
            events
        };
        // A whole reply in one event, as a model hook that does not stream
        // sends it, crosses.
        let events = complete("x".repeat(1 << 20)).await;
        assert!(
            matches!(&events[..], [ModelEvent::TextDelta(text), _, ModelEvent::Stop(_)] if text.len() == 1 << 20),
            "{} events",
            events.len()
        );
        // One over the bound does not: the reader is told, and gets
        // nothing after it.
        let events = complete("x".repeat(5 << 20)).await;
        assert_eq!(
            events,
            [ModelEvent::Error(HookError::Failed(
                "hook `hook` sent a model event larger than 4 MiB, the most one event carries between hooks"
                    .to_string()
            ))]
        );
    });
}

/// How long a call that should not complete is given.
const NOT_YET: std::time::Duration = std::time::Duration::from_millis(300);

#[test]
fn waiting_completes_when_a_line_is_queued() {
    block(async {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new());
        let mut hook = harnessed_input("input", "queue = 'terminal'", &terminal).await;
        assert!(tokio::time::timeout(NOT_YET, hook.waiting()).await.is_err());
        terminal.queue(["also b"]);
        let waited = tokio::time::timeout(std::time::Duration::from_secs(10), hook.waiting()).await;
        assert!(matches!(waited, Ok(Ok(Ok(())))), "{waited:?}");
        let taken = hook.take_waiting().await.unwrap().unwrap();
        assert_eq!(taken.len(), 1);
        assert!(terminal.still_queued().is_empty());
        hook.stop().await;
    });
}

#[test]
fn waiting_never_completes_for_a_hook_that_doesnt_queue() {
    block(async {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new());
        terminal.queue(["queued"]);
        // A hook that doesn't queue never completes `waiting`.
        let mut hook = harnessed_input("input", "messages = '[\"hi\"]'", &terminal).await;
        let waited = tokio::time::timeout(NOT_YET, hook.waiting()).await;
        assert!(waited.is_err(), "{waited:?}");
        assert_eq!(hook.take_waiting().await.unwrap().unwrap(), []);
        // `next` ends the turn, which waits for no call in flight.
        let next = tokio::time::timeout(std::time::Duration::from_secs(10), hook.next()).await;
        assert!(matches!(next, Ok(Ok(Ok(Some(_))))), "{next:?}");
        hook.stop().await;
    });
}

#[test]
fn the_host_answers_take_waiting_for_a_0_1_0_input_hook() {
    block(async {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new());
        terminal.queue(["queued"]);
        let mut hook = harnessed_input("input-v0-1", "messages = '[\"hi\"]'", &terminal).await;
        assert_eq!(hook.take_waiting().await.unwrap().unwrap(), []);
        assert!(tokio::time::timeout(NOT_YET, hook.waiting()).await.is_err());
        assert_eq!(terminal.still_queued(), ["queued"]);
        hook.stop().await;
    });
}

#[test]
fn an_sdk_input_hook_with_nothing_queued_waits_without_trapping() {
    block(async {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new());
        let mut hook = aw_test::Harness::load(aw_test::component("aw-openresponses"))
            .unwrap()
            .kind(aw_data::HookKind::Input)
            .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
            .with_terminal(terminal.clone())
            .start()
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let waited = tokio::time::timeout(NOT_YET, hook.waiting()).await;
        assert!(waited.is_err(), "{waited:?}");
        assert_eq!(hook.take_waiting().await.unwrap().unwrap(), []);
        hook.stop().await;
    });
}

#[test]
fn a_resumed_session_keeps_its_conversation_and_says_what_changed() {
    let home = TestHome::new();
    let text = manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook("model", "model", "model", "config = { reply = 'hello' }"),
        hook("output", "output", "output", ""),
    ]);
    let resolved = home.resolve(&text);
    let first = home.run(&resolved);
    let id = first.outcome().id.clone();
    assert_eq!(first.resumed, None);
    let dir = resolved.paths().session_dir(&id);
    let record = SessionRecord::load(&dir).unwrap().unwrap();
    assert_eq!(record.id, id);
    assert_eq!(record.cwd, home.env().cwd());
    assert_eq!(record.manifest.path, resolved.manifest_path());
    assert_eq!(record.driver.hook, "driver");
    let bytes = std::fs::read(dir.join("session.json")).unwrap();
    // The fixture driver keeps no conversation.
    let said = |role, text: &str| Message {
        role,
        parts: vec![Part::Text { text: text.into() }],
    };
    let before = [said(Role::User, "hi"), said(Role::Assistant, "hello")];
    ConversationLog::open(&dir).unwrap().0.append(&before).unwrap();

    let again = home.resume(&resolved, &home.env(), &id);
    assert_eq!(again.outcome().id, id);
    let resumed = again.resumed.unwrap();
    assert_eq!(resumed.messages, before.len());
    assert_eq!((resumed.driver_changed, resumed.moved_from), (false, None));
    let (_, after) = ConversationLog::open(&dir).unwrap();
    assert_eq!(after, before);
    assert_eq!(
        std::fs::read(dir.join("session.json")).unwrap(),
        bytes,
        "nothing changed"
    );

    // Another build of the driver, in another directory: said, and recorded.
    let rebuilt = home.work_dir().join("driver.wasm");
    let mut wasm = std::fs::read(fixture("driver")).unwrap();
    wasm.extend_from_slice(b"\x00\x05\x04test");
    std::fs::write(&rebuilt, wasm).unwrap();
    let resolved =
        home.resolve(&text.replace(&fixture("driver").display().to_string(), &rebuilt.display().to_string()));
    let there = home.root().join("there");
    std::fs::create_dir(&there).unwrap();
    let env = ProcessEnv::new(&there).with_var("AW_HOME", home.aw_home().to_string_lossy());
    std::fs::remove_file(resolved.lock_path()).unwrap();
    let resumed = home.resume(&resolved, &env, &id).resumed.unwrap();
    assert!(resumed.driver_changed);
    assert_eq!(resumed.moved_from.as_deref(), Some(home.env().cwd()));
    let moved = SessionRecord::load(&dir).unwrap().unwrap();
    assert_ne!(moved.driver.digest, record.driver.digest);
    assert_eq!((moved.created, moved.cwd), (record.created, there));
}

#[test]
fn a_session_that_is_missing_or_in_use_is_not_resumed_and_nothing_is_written() {
    let home = TestHome::new();
    let resolved = home.resolve(&manifest(&[
        driver(""),
        input(r#"["hi"]"#),
        hook("model", "model", "model", ""),
        hook("output", "output", "output", ""),
    ]));
    let missing = home.resume(&resolved, &home.env(), "0193f3c2");
    assert!(matches!(missing.result, Err(EngineError::NoSession { .. })));
    assert!(!resolved.paths().session_dir("0193f3c2").exists());

    let id = home.run(&resolved).outcome().id.clone();
    let dir = resolved.paths().session_dir(&id);
    let files = || {
        let mut files = home.files();
        files.sort();
        files
    };
    let before = files();
    let record = std::fs::read(dir.join("session.json")).unwrap();
    let lock = SessionLock::acquire(&dir).unwrap();
    let held = home.resume(&resolved, &home.env(), &id);
    assert!(matches!(held.result, Err(EngineError::SessionInUse { .. })));
    assert_eq!(files(), before);
    assert_eq!(std::fs::read(dir.join("session.json")).unwrap(), record);
    drop(lock);
}
