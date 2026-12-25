//! Golden transcripts of the default agent: aw's default hooks with the
//! Anthropic model and file tools, run in-process against a fake Anthropic
//! API on loopback and a scripted terminal. Then each default component
//! alone, in the hook harness: every call it makes to its neighbours and
//! what they answer.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, Instant};

use aw_data::session;
use aw_engine::{Activity, AskReason, DeniedCapability, SessionEvent};
use aw_test::hooks::{
    CheckRequest, HookError, Message, ModelEvent, Part, Request, ResultPart, Role, StopReason, ToolCall, ToolResult,
    ToolSpec,
};
use aw_test::{
    FakeAnthropic, Harness, Key, MANIFEST_HEADER, Reply, Run, Running, ScriptedTerminal, TestHome, Transcript,
    component, fixture, hook,
};

macro_rules! snapshot {
    ($name:expr, $text:expr) => {
        insta::with_settings!({
            filters => vec![
                (r"\d+m \d+s|\d+\.\ds", "[TIME]"),
                // A test's directory, at its host path.
                (r"(/[^\s\x22]*)?/\.tmp[A-Za-z0-9]+", "[TMP]"),
            ],
        }, {
            insta::assert_snapshot!($name, $text);
        });
    };
}

fn model_hook(fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address()
    )
}

fn retry_hook() -> String {
    format!(
        "\n[[hook]]\nname = \"retry\"\nkind = \"model\"\npath = '{}'\nconfig = {{ delay_ms = 1 }}\n",
        component("aw-model-retry").display()
    )
}

/// A gate that allows every call: the host gates the fixture driver's
/// scripted calls.
fn allow_gate() -> String {
    hook("gate", "gate", "gate", "config = { decision = \"allow\" }")
}

fn fs_hook() -> String {
    format!(
        "\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ fs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}] }}\n",
        component("aw-tools-fs").display()
    )
}

/// The agent of `examples/aw.toml`, with `extra` hooks above the model.
fn agent(home: &TestHome, fake: &FakeAnthropic, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        "{}{extra}{}{}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        model_hook(fake),
        fs_hook()
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

/// How many times the gate asked the user about a call on `screen`.
fn questions(screen: &str) -> usize {
    screen.matches("Allow ").count()
}

/// What the model was sent, request by request.
fn requests(fake: &FakeAnthropic) -> String {
    fake.requests()
        .iter()
        .enumerate()
        .map(|(n, request)| format!("--- request {}\n{}\n", n + 1, request.transcript()))
        .collect()
}

#[test]
fn a_chat_streams_markdown_and_sends_the_conversation() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["hi", "thanks"]);
    agent(&home, &fake, "", &terminal).outcome();
    snapshot!("chat_screen", terminal.screen());
    snapshot!("chat_requests", requests(&fake));

    let request = &fake.requests()[0];
    assert_eq!(request.path, "/v1/messages");
    assert_eq!(request.header("x-api-key"), Some("sk-test"));
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(request.body["model"], "claude-opus-5-5");
    assert_eq!(request.body["stream"], true);
    assert_eq!(request.body["max_tokens"], 64000);
    let tools: Vec<_> = request.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        ["read_file", "write_file", "list_dir", "edit_file", "delete_file"]
    );
}

#[test]
fn chat_output_without_colour_has_no_escapes() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat(["hi"]).color(false);
    agent(&home, &fake, "", &terminal).outcome();
    snapshot!("chat_screen_no_colour", terminal.screen());
}

#[test]
fn piped_output_gets_only_the_final_text() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("done"),
    ]);
    home.write("notes.txt", "buy milk\n");
    let terminal = ScriptedTerminal::chat(["what do my notes say?", "thanks"])
        .keys([Key::Char('y')])
        .piped_output();
    agent(&home, &fake, "", &terminal).outcome();
    assert_eq!(terminal.stdout(), "The notes say **buy milk**.\nDone.\n");
    snapshot!("piped_screen", terminal.screen());
}

#[test]
fn piped_output_without_colour() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat(["hi"]).piped_output().color(false);
    agent(&home, &fake, "", &terminal).outcome();
    snapshot!("piped_screen_no_colour", terminal.screen());
}

#[test]
fn an_approved_tool_call_runs_and_its_result_goes_back() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    home.write("notes.txt", "buy milk\n");
    let terminal = ScriptedTerminal::chat(["what do my notes say?"]).keys([Key::Char('y')]);
    agent(&home, &fake, "", &terminal).outcome();
    assert_eq!(questions(&terminal.screen()), 1, "the gate asks once per call");
    snapshot!("approved_screen", terminal.screen());
    snapshot!("approved_requests", requests(&fake));
}

#[test]
fn the_session_reports_turns_questions_and_failures_as_activity() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    home.write("notes.txt", "buy milk\n");
    let terminal = ScriptedTerminal::chat(["what do my notes say?"]).keys([Key::Char('y')]);
    let run = agent(&home, &fake, "", &terminal);
    run.outcome();
    use Activity::*;
    assert_eq!(
        run.activity,
        [
            Reading,
            TurnStarted,
            Asking(AskReason::Permission),
            Answered,
            TurnEnded,
            Reading
        ]
    );

    let fake = FakeAnthropic::start([Reply::error(401, "authentication_error", "invalid x-api-key")]);
    let terminal = ScriptedTerminal::chat(["hi"]);
    let run = agent(&home, &fake, "", &terminal);
    run.outcome();
    let seen = &run.activity;
    let failed = seen.iter().position(|a| *a == TurnFailed);
    assert!(
        failed.is_some_and(|failed| seen[..failed].contains(&TurnStarted)),
        "{seen:?}"
    );
}

/// How often `run` reported a failed turn.
fn failures(run: &Run) -> usize {
    run.activity.iter().filter(|a| **a == Activity::TurnFailed).count()
}

#[test]
fn an_answer_the_model_cuts_short_fails_its_turn_whichever_driver_runs() {
    let model = hook(
        "model",
        "model",
        "model",
        r#"config = { reply = "Partial", ends_early = "true" }"#,
    );
    let other_driver = hook("driver", "driver", "driver", "").replace("[[hook]]\n", "[[hook]]\nreplace = true\n");
    for driver in ["", &other_driver] {
        let home = TestHome::new();
        let manifest = format!("{}{driver}{model}", MANIFEST_HEADER.replace("defaults = false\n", ""));
        let terminal = ScriptedTerminal::chat(["hi"]);
        let env = home.env();
        let run = home.run_on(&home.resolve_with_builtin(&manifest, &env), &env, &terminal);
        run.outcome();
        assert_eq!(failures(&run), 1, "{:?}", run.activity);
    }
}

#[test]
fn ctrl_c_during_an_answer_does_not_fail_its_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::stall_after("summary", 3)]);
    let terminal = ScriptedTerminal::chat(["what do my notes say?"]).color(false);
    let pressed = {
        let terminal = terminal.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !terminal.screen().contains("The notes say") {
                assert!(Instant::now() < deadline, "the answer never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            terminal.interrupt();
        })
    };
    let run = agent(&home, &fake, "", &terminal);
    pressed.join().unwrap();
    run.outcome();
    assert!(terminal.screen().contains("interrupted"), "{}", terminal.screen());
    assert_eq!(failures(&run), 0, "{:?}", run.activity);
}

/// The questions `run` asked the user, by why they were asked.
fn asked(run: &Run) -> Vec<AskReason> {
    run.activity
        .iter()
        .filter_map(|activity| match activity {
            Activity::Asking(reason) => Some(*reason),
            _ => None,
        })
        .collect()
}

/// A tool, `probe`, that asks the user a question of its own.
fn asking_tool() -> String {
    hook(
        "probe",
        "tools",
        "tools",
        "config = { tool = \"probe\", result = \"done\", ask = \"true\" }",
    )
}

/// The gate asks for a permission and the tool it allows asks a question,
/// though both reach the user through the same prompt hooks, also when one
/// of those only passes the question on.
#[test]
fn a_gates_question_is_a_permission_and_a_tools_hooks_is_a_question() {
    let relay = hook("relay", "prompt", "output", "config = { pass = \"true\" }");
    for middleware in ["", &relay] {
        let home = TestHome::new();
        let fake = FakeAnthropic::start([Reply::tool_use("probe", serde_json::json!({})), Reply::fixture("done")]);
        let terminal = ScriptedTerminal::chat(["go"]).keys([Key::Char('y'), Key::Char('y')]);
        let run = agent(&home, &fake, &format!("{}{middleware}", asking_tool()), &terminal);
        run.outcome();
        assert_eq!(
            asked(&run),
            [AskReason::Permission, AskReason::Question],
            "{}",
            terminal.screen()
        );
        assert!(fake.requests()[1].transcript().contains("asked: y"));
    }
}

/// With a gate's question and a tools hook's open at once, one waiting for
/// the other in the prompt hook, each is reported for what it is.
#[test]
fn questions_open_at_once_keep_their_reasons() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_uses([
            ("probe", serde_json::json!({})),
            ("read_file", serde_json::json!({"path": "notes.txt"})),
        ]),
        Reply::fixture("done"),
    ]);
    home.write("notes.txt", "buy milk\n");
    let extra = format!(
        "{}{}\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\npath = '{}'\nconfig = {{ allow = [\"probe\"] }}\n",
        asking_tool(),
        hook(
            "driver",
            "driver",
            "driver",
            "replace = true\nconfig = { parallel = 'true' }"
        ),
        component("aw-gate-ask").display()
    );
    let terminal = ScriptedTerminal::chat(["go"]).keys([Key::Char('y'), Key::Char('y')]);
    let run = agent(&home, &fake, &extra, &terminal);
    run.outcome();
    let asked = asked(&run);
    assert_eq!(asked.len(), 2, "{asked:?}: {}", terminal.screen());
    assert!(asked.contains(&AskReason::Permission), "{asked:?}");
    assert!(asked.contains(&AskReason::Question), "{asked:?}");
}

/// `/model` with no value picks from a list: a question.
#[test]
fn a_picker_is_a_question() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    let terminal = ScriptedTerminal::chat(["/model"]).keys([Key::Enter]);
    let run = agent(&home, &fake, "", &terminal);
    run.outcome();
    assert_eq!(asked(&run), [AskReason::Question], "{}", terminal.screen());
}

#[test]
fn a_denied_tool_call_is_refused_and_the_model_is_told() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("write_answer"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["write the answer"]).keys([Key::Char('n')]);
    agent(&home, &fake, "", &terminal).outcome();
    assert!(!home.work_dir().join("answer.txt").exists());
    assert_eq!(questions(&terminal.screen()), 1, "the gate asks once per call");
    snapshot!("denied_screen", terminal.screen());
    snapshot!("denied_requests", requests(&fake));
}

#[test]
fn always_allows_a_tool_for_the_rest_of_the_session() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("write_answer"),
        Reply::fixture("done"),
        Reply::fixture("write_answer"),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["write the answer", "again"]).keys([Key::Char('a'), Key::Enter]);
    agent(&home, &fake, "", &terminal).outcome();
    assert_eq!(
        std::fs::read_to_string(home.work_dir().join("answer.txt")).unwrap(),
        "42\n"
    );
    // Asked about the first call only: "always" allows the second.
    assert_eq!(questions(&terminal.screen()), 1);
    snapshot!("always_screen", terminal.screen());
}

/// A refused call shows as refused when stdout is not a terminal, as with
/// `-p`, and the model is told.
#[test]
fn a_denied_tool_call_is_refused_when_output_is_piped() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("write_answer"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["write the answer"])
        .keys([Key::Char('n')])
        .piped_output()
        .color(false);
    agent(&home, &fake, "", &terminal).outcome();
    assert!(!home.work_dir().join("answer.txt").exists());
    assert_eq!(terminal.stdout(), "Done.\n");
    let screen = terminal.screen();
    assert_eq!(questions(&screen), 1, "{screen}");
    assert!(screen.contains("refused: the user said no"), "{screen}");
    let refused = fake.requests()[1].transcript();
    assert!(
        refused.contains(r#"tool_result error "the call was refused: the user said no""#),
        "{refused}"
    );
}

/// A context hook's tool call goes through the same gate, which asks the
/// user once and says which hook made the call; a refusal shows as refused
/// activity naming the hook, and no tool runs. A call to a tool no hook has
/// is refused by aw without asking.
#[test]
fn a_context_hooks_tool_call_is_gated_and_its_refusal_names_the_hook() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let ctx = hook(
        "ctx",
        "context",
        "context",
        r#"config = { tool_call = "write_file", tool_args = '{"path":"answer.txt","content":"x"}' }"#,
    );
    let terminal = ScriptedTerminal::chat(["hi"]).keys([Key::Char('n')]).color(false);
    agent(&home, &fake, &ctx, &terminal).outcome();
    assert!(!home.work_dir().join("answer.txt").exists(), "no tool ran");
    let screen = terminal.screen();
    assert_eq!(questions(&screen), 1, "{screen}");
    assert!(
        screen.contains("refused: hook `ctx` called `write_file`: the user said no"),
        "{screen}"
    );
    let request = fake.requests()[0].transcript();
    assert!(
        request.contains("tool write_file: denied: the user said no"),
        "{request}"
    );
    snapshot!("context_refused_screen", screen);

    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let ctx = hook("ctx", "context", "context", r#"config = { tool_call = "nope" }"#);
    let terminal = ScriptedTerminal::chat(["hi"]).color(false);
    agent(&home, &fake, &ctx, &terminal).outcome();
    let screen = terminal.screen();
    assert_eq!(
        questions(&screen),
        0,
        "aw refuses an unlisted tool without asking: {screen}"
    );
    assert!(
        screen.contains("refused: hook `ctx` called `nope`: there is no tool named `nope`"),
        "{screen}"
    );
}

#[test]
fn retry_recovers_from_an_overloaded_api() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::error(529, "overloaded_error", "Overloaded"),
        Reply::error(500, "api_error", "Internal server error"),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["hi"]);
    agent(&home, &fake, &retry_hook(), &terminal).outcome();
    assert_eq!(fake.requests().len(), 3);
    snapshot!("retry_screen", terminal.screen());
}

#[test]
fn a_failed_turn_is_shown_and_the_chat_goes_on() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::error(401, "authentication_error", "invalid x-api-key"),
        Reply::fixture("overloaded_midway"),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["hi", "again", "hello?"]);
    agent(&home, &fake, "", &terminal).outcome();
    snapshot!("failed_turn_screen", terminal.screen());
}

#[test]
fn a_failed_turn_ends_a_one_shot_run() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::error(404, "not_found_error", "model: claude-nope")]);
    let terminal = ScriptedTerminal::chat(["hi"]).one_shot().piped_output();
    let run = agent(&home, &fake, "", &terminal);
    let error = run.result.unwrap_err().to_string();
    assert!(error.contains("check the `model` config"), "{error}");
    assert_eq!(terminal.stdout(), "");
}

#[test]
fn a_question_without_a_terminal_ends_the_session() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    let terminal = ScriptedTerminal::chat(["read my notes"]).one_shot();
    let run = agent(&home, &fake, "", &terminal);
    match run.result {
        Err(aw_test::EngineError::NeedsTerminal { hook }) => assert_eq!(hook.name, "ui"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn file_tools_cannot_reach_outside_their_grant() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_outside"), Reply::fixture("done")]);
    std::fs::write(home.root().join("secret.txt"), "hunter2").unwrap();
    let terminal = ScriptedTerminal::chat(["read ../secret.txt"]).keys([Key::Char('y')]);
    agent(&home, &fake, "", &terminal).outcome();
    let result = fake.requests()[1].transcript();
    assert!(result.contains("user: tool_result error "), "{result}");
    assert!(!result.contains("hunter2"), "{result}");
    snapshot!("outside_grant_requests", requests(&fake));
}

/// Runs `test` on a fresh tokio runtime.
fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

/// The default component `name` in the harness, sharing compiled code
/// between tests.
fn harness(name: &str) -> Harness {
    Harness::load(component(name))
        .unwrap()
        .cache_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
}

async fn start(harness: Harness) -> Running {
    harness.start().await.unwrap_or_else(|error| panic!("{error}"))
}

fn ask(prompt: &str) -> Request {
    Request {
        system: vec![],
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text(prompt.to_string())],
        }],
        tools: vec![],
        params: vec![],
        meta: vec![],
    }
}

fn table(text: &str) -> toml::Table {
    text.parse().unwrap()
}

#[test]
fn retry_alone_tries_again_after_a_retryable_error() {
    block(async {
        let transcript = Transcript::from(vec![
            vec![ModelEvent::Error(HookError::Unavailable("overloaded".into()))],
            vec![
                ModelEvent::TextDelta("hi".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ],
        ]);
        let mut hook = start(
            harness("aw-model-retry")
                .with_config(table("delay_ms = 1"))
                .with_model(transcript),
        )
        .await;
        let events = hook.complete(ask("hello")).await.unwrap();
        assert_eq!(events.len(), 2);
        snapshot!("harness_retry", hook.record());
    });
}

#[test]
fn retry_passes_the_models_call_on() {
    block(async {
        let mut hook = start(harness("aw-model-retry")).await;
        // The scripted model hook below lists none.
        assert_eq!(hook.models().await.unwrap(), Err(HookError::Unsupported));
        assert!(hook.record().contains("  > model.models\n"), "{}", hook.record());
    });
}

#[test]
fn context_alone_adds_the_system_prompt() {
    block(async {
        let mut hook = start(harness("aw-context-basic")).await;
        let request = hook.prepare(ask("hello")).await.unwrap().unwrap();
        assert!(!request.system.is_empty());
        snapshot!("harness_context", hook.record());
    });
}

#[test]
fn gate_alone_allows_configured_tools_and_asks_about_the_rest() {
    block(async {
        let call = |name: &str| ToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: r#"{"path":"a.txt"}"#.into(),
        };
        let mut hook = start(harness("aw-gate-ask").with_config(table(r#"allow = ["read_file"]"#))).await;
        let check = |name: &str| CheckRequest {
            call: call(name),
            spec: None,
            origin: None,
            ext: vec![],
        };
        hook.check(check("read_file")).await.unwrap().unwrap();
        hook.check(check("write_file")).await.unwrap().unwrap();
        snapshot!("harness_gate", hook.record());
    });
}

#[test]
fn input_alone_reads_lines_from_the_terminal() {
    block(async {
        let terminal = ScriptedTerminal::chat(["hi"]);
        let mut hook = start(
            harness("aw-input-stdin")
                .with_permissions(table("terminal = true"))
                .with_terminal(terminal),
        )
        .await;
        assert!(hook.next().await.unwrap().unwrap().is_some());
        assert!(hook.next().await.unwrap().unwrap().is_none());
        snapshot!("harness_input", hook.record());
    });
}

#[test]
fn output_alone_renders_markdown() {
    block(async {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new()).color(false);
        let mut hook = start(
            harness("aw-output-cli")
                .kind(aw_data::HookKind::Output)
                .with_permissions(table("terminal = true"))
                .with_terminal(terminal),
        )
        .await;
        let events = vec![
            ModelEvent::TextDelta("# Notes\nBuy **milk**.".into()),
            ModelEvent::Stop(StopReason::EndTurn),
        ];
        hook.render(events).await.unwrap().unwrap();
        snapshot!(
            "harness_output",
            format!("{}--- screen\n{}", hook.record(), hook.screen().unwrap())
        );
    });
}

#[test]
fn output_alone_says_that_an_answer_ended_early_only_in_a_chat() {
    block(async {
        let chat = || ScriptedTerminal::chat(Vec::<String>::new()).color(false);
        for (terminal, shown) in [
            (chat(), "Half an\nerror: the model's answer ended early"),
            // The error that ends the run says it.
            (chat().one_shot(), "Half an"),
            (chat().one_shot().piped_output(), ""),
        ] {
            let mut hook = start(
                harness("aw-output-cli")
                    .kind(aw_data::HookKind::Output)
                    .with_permissions(table("terminal = true"))
                    .with_terminal(terminal),
            )
            .await;
            hook.render(vec![ModelEvent::TextDelta("Half an".into())])
                .await
                .unwrap()
                .unwrap();
            assert_eq!(hook.screen().unwrap().trim_end(), shown);
        }
    });
}

#[test]
fn output_without_the_terminal_grant_shows_nothing() {
    block(async {
        let terminal = ScriptedTerminal::chat(Vec::<String>::new()).color(false);
        let mut hook = start(
            harness("aw-output-cli")
                .kind(aw_data::HookKind::Output)
                .with_terminal(terminal),
        )
        .await;
        let events = vec![
            ModelEvent::TextDelta("Buy **milk**.".into()),
            ModelEvent::Stop(StopReason::EndTurn),
        ];
        let _ = hook.render(events).await.unwrap();
        let record = hook.record();
        assert_eq!(
            record.matches("denied: hook `hook` was denied the terminal").count(),
            1,
            "told once: {record}"
        );
        assert!(hook.screen().unwrap_or_default().trim().is_empty(), "{record}");
    });
}

#[test]
fn sdk_tools_go_on_top_of_the_tools_below() {
    block(async {
        let below = ToolSpec {
            name: "probe".into(),
            description: "Probes.".into(),
            input_schema: r#"{"type":"object"}"#.into(),
            ext: vec![],
        };
        let mut hook = start(
            Harness::load(fixture("step-driver"))
                .unwrap()
                .kind(aw_data::HookKind::Tools)
                .cache_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
                .with_config(table("steps = '[]'"))
                .with_tool(below.clone(), "probed"),
        )
        .await;
        let tools = hook.list().await.unwrap().unwrap();
        assert_eq!(tools[1..], [below]);
        assert_eq!(tools[0].name, "match");
        assert_eq!(tools[0].description, "Says it matched.\n\nTakes nothing.");
        let schema: serde_json::Value = serde_json::from_str(&tools[0].input_schema).unwrap();
        assert_eq!(schema["type"], "object");
        for (name, text) in [("match", "matched"), ("probe", "probed")] {
            let call = ToolCall {
                id: "call-1".into(),
                name: name.into(),
                arguments: "{}".into(),
            };
            let result = hook.call_tool(call).await.unwrap().unwrap();
            assert_eq!(result.content, [ResultPart::Text(text.into())]);
        }
    });
}

#[test]
fn file_tools_alone_list_and_read_in_their_grant() {
    block(async {
        let work = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("notes.txt"), "buy milk\n").unwrap();
        let grant = table(r#"fs = [{ host = "{cwd}", guest = "/work", mode = "ro" }]"#);
        let mut hook = start(harness("aw-tools-fs").with_permissions(grant).work_dir(work.path())).await;
        let tools = hook.list().await.unwrap().unwrap();
        assert!(tools.iter().any(|tool| tool.name == "read_file"));
        let read = ToolCall {
            id: "call-1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"notes.txt"}"#.into(),
        };
        hook.call_tool(read).await.unwrap().unwrap();
        snapshot!("harness_tools_fs", hook.record());
    });
}

#[cfg(unix)]
#[test]
fn file_tools_delete_links_and_leave_their_targets() {
    block(async {
        let work = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(work.path().join("drafts")).unwrap();
        std::fs::write(work.path().join("drafts/notes.txt"), "buy milk\n").unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret\n").unwrap();
        let links = [
            ("inside-file", std::path::PathBuf::from("drafts/notes.txt")),
            ("inside-dir", std::path::PathBuf::from("drafts")),
            ("outside-file", outside.path().join("secret.txt")),
            ("outside-dir", outside.path().to_path_buf()),
            ("dangling", std::path::PathBuf::from("missing")),
        ];
        for (link, target) in &links {
            std::os::unix::fs::symlink(target, work.path().join(link)).unwrap();
        }
        let grant = table(r#"fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }]"#);
        let mut hook = start(harness("aw-tools-fs").with_permissions(grant).work_dir(work.path())).await;
        for (link, _) in links {
            let result = hook.call_tool(delete_file(link)).await.unwrap().unwrap();
            assert!(!result.is_error, "{result:?}");
            assert_eq!(
                result.content,
                [ResultPart::Text(format!(
                    "deleted the symbolic link /work/{link}; what it pointed to is unchanged"
                ))]
            );
            assert_eq!(
                std::fs::symlink_metadata(work.path().join(link)).unwrap_err().kind(),
                std::io::ErrorKind::NotFound,
                "{link} remains",
            );
        }
        assert_eq!(
            std::fs::read_to_string(work.path().join("drafts/notes.txt")).unwrap(),
            "buy milk\n"
        );
        assert_eq!(
            std::fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
            "secret\n"
        );
    });
}

#[cfg(unix)]
#[test]
fn file_tools_refuse_delete_paths_that_leave_the_grant() {
    block(async {
        let temp = tempfile::tempdir().unwrap();
        let work = temp.path().join("work");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(work.join("drafts/nested")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(work.join("keep.txt"), "keep\n").unwrap();
        std::fs::write(work.join("delete.txt"), "delete\n").unwrap();
        std::fs::write(work.join("drafts/delete.txt"), "delete\n").unwrap();
        let secret = outside.join("secret.txt");
        std::fs::write(&secret, "secret\n").unwrap();
        std::os::unix::fs::symlink("../outside", work.join("out")).unwrap();
        std::os::unix::fs::symlink("drafts/nested", work.join("nested")).unwrap();
        let grant = table(r#"fs = [{ host = "{cwd}", mode = "rw" }]"#);
        let mut hook = start(harness("aw-tools-fs").with_permissions(grant).work_dir(&work)).await;

        for path in [
            secret.to_str().unwrap(),
            "../outside/secret.txt",
            "out/secret.txt",
            "out/../keep.txt",
            "../work/keep.txt",
        ] {
            let result = hook.call_tool(delete_file(path)).await.unwrap().unwrap();
            assert!(result.is_error, "{path}: {result:?}");
            assert!(
                matches!(&result.content[..], [ResultPart::Text(text)] if text.contains("outside the directories")),
                "{path}: {result:?}"
            );
        }
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "secret\n");
        assert_eq!(std::fs::read_to_string(work.join("keep.txt")).unwrap(), "keep\n");
        assert_eq!(
            std::fs::read_link(work.join("out")).unwrap(),
            std::path::Path::new("../outside")
        );

        let result = hook
            .call_tool(delete_file("nested/../delete.txt"))
            .await
            .unwrap()
            .unwrap();
        assert!(!result.is_error, "{result:?}");
        assert!(!work.join("drafts/delete.txt").exists());
        assert_eq!(std::fs::read_to_string(work.join("delete.txt")).unwrap(), "delete\n");

        let result = hook
            .call_tool(delete_file("drafts/../delete.txt"))
            .await
            .unwrap()
            .unwrap();
        assert!(!result.is_error, "{result:?}");
        assert!(!work.join("delete.txt").exists());
    });
}

#[cfg(unix)]
fn delete_file(path: &str) -> ToolCall {
    ToolCall {
        id: "call-1".into(),
        name: "delete_file".into(),
        arguments: serde_json::json!({ "path": path }).to_string(),
    }
}

#[test]
fn deleting_the_manifest_requires_gate_approval() {
    let calls = r#"[{"name":"delete_file","arguments":{"path":"aw.toml"}}]"#;
    let driver = hook(
        "driver",
        "driver",
        "driver",
        &format!("config = {{ tool_calls = '{calls}' }}"),
    );
    for decision in ["deny", "allow"] {
        let home = TestHome::new();
        let gate = hook(
            "gate",
            "gate",
            "gate",
            &format!("config = {{ decision = \"{decision}\" }}"),
        );
        let text = format!("{MANIFEST_HEADER}{gate}{driver}{}", fs_hook());
        let manifest = home.resolve(&text);
        let trace = home.run(&manifest).trace().join("\n");
        let path = home.work_dir().join("aw.toml");
        if decision == "deny" {
            assert!(
                trace.contains("call delete_file: hook-error: denied: the fixture gate denies every call"),
                "{trace}"
            );
            assert_eq!(std::fs::read_to_string(path).unwrap(), text);
        } else {
            assert!(trace.contains("call delete_file: ok: deleted "), "{trace}");
            assert_eq!(
                std::fs::symlink_metadata(path).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
    }
}

#[test]
fn driver_alone_runs_a_turn_through_its_neighbours() {
    block(async {
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "Reads a file".into(),
            input_schema: r#"{"type":"object"}"#.into(),
            ext: vec![],
        };
        let transcript = Transcript::from(vec![
            vec![
                ModelEvent::ToolCall(ToolCall {
                    id: "toolu_1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"path":"notes.txt"}"#.into(),
                }),
                ModelEvent::Stop(StopReason::ToolUse),
            ],
            vec![
                ModelEvent::TextDelta("Buy milk.".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ],
        ]);
        let mut hook = start(
            harness("aw-driver-default")
                .with_input(["what do my notes say?"])
                .with_model(transcript)
                .with_tool(tool, "buy milk"),
        )
        .await;
        hook.run().await.unwrap().unwrap();
        snapshot!("harness_driver", hook.record());
    });
}

#[test]
fn driver_alone_closes_unfinished_calls_before_it_waits_and_replays_nothing() {
    block(async {
        let call = |id: &str| {
            Part::ToolCall(ToolCall {
                id: id.into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            })
        };
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "Reads a file".into(),
            input_schema: r#"{"type":"object"}"#.into(),
            ext: vec![],
        };
        // As an aw killed while it ran the second call left it.
        let conversation = vec![
            Message {
                role: Role::User,
                parts: vec![Part::Text("read both".into())],
            },
            Message {
                role: Role::Assistant,
                parts: vec![call("toolu_1"), call("toolu_2")],
            },
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult(ToolResult {
                    call_id: "toolu_1".into(),
                    content: vec![ResultPart::Text("buy milk".into())],
                    is_error: false,
                    status: None,
                    ext: vec![],
                })],
            },
        ];
        let mut hook = start(
            harness("aw-driver-default")
                .with_conversation(conversation)
                .with_input([] as [&str; 0])
                .with_model(Transcript::from(Vec::<Vec<ModelEvent>>::new()))
                .with_tool(tool, "never"),
        )
        .await;
        hook.run().await.unwrap().unwrap();
        snapshot!("harness_driver_resumed", hook.record());
    });
}

#[test]
fn driver_alone_ends_a_one_shot_run_on_a_failed_turn_and_says_so() {
    block(async {
        let failed = vec![ModelEvent::Error(HookError::Unavailable("overloaded".into()))];
        let mut hook = start(
            harness("aw-driver-default")
                .with_input(["hi", "never read"])
                .with_model(Transcript::from(vec![failed]))
                .with_terminal(ScriptedTerminal::chat(Vec::<String>::new()).one_shot()),
        )
        .await;
        let error = hook.run().await.unwrap().unwrap_err();
        assert_eq!(error, HookError::Unavailable("overloaded".into()));
        let record = hook.record();
        let notified: Vec<_> = record
            .lines()
            .filter_map(|line| line.strip_prefix("  > output.notify "))
            .collect();
        // The output stack sees the failure in the completion's stream, so
        // the driver does not notify it again.
        assert!(
            record.contains(r#"  > output.render [{"Error":{"Unavailable":"overloaded"}}]"#),
            "{record}"
        );
        assert_eq!(
            notified,
            [r#""SessionStart""#, r#""TurnStart""#, r#""TurnEnd""#, r#""SessionEnd""#]
        );
    });
}

#[test]
fn driver_alone_fails_a_turn_whose_completion_ends_without_a_stop_and_runs_none_of_its_tools() {
    block(async {
        let cut_short = vec![
            ModelEvent::TextDelta("Let me look.".into()),
            ModelEvent::ToolCall(ToolCall {
                id: "toolu_1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }),
        ];
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "Reads a file".into(),
            input_schema: r#"{"type":"object"}"#.into(),
            ext: vec![],
        };
        let mut hook = start(
            harness("aw-driver-default")
                .with_input(["read it", "never read"])
                .with_model(Transcript::from(vec![cut_short]))
                .with_tool(tool, "never")
                .with_terminal(ScriptedTerminal::chat(Vec::<String>::new()).one_shot()),
        )
        .await;
        let error = hook.run().await.unwrap().unwrap_err();
        assert_eq!(error, HookError::Unavailable("the model's answer ended early".into()));
        let record = hook.record();
        assert!(!record.contains("tools.call"), "{record}");
        // The output stack saw the stream end, so it is not told again.
        assert!(!record.contains(r#"output.notify {"Error""#), "{record}");
        let conversation = hook.conversation();
        assert_eq!(conversation.len(), 2, "{conversation:?}");
        assert_eq!(conversation[1].role, Role::Assistant);
        assert_eq!(conversation[1].parts, [Part::Text("Let me look.".into())]);
    });
}

#[test]
fn driver_alone_goes_on_with_a_chat_after_a_completion_that_ends_without_a_stop() {
    block(async {
        let cut_short = vec![ModelEvent::TextDelta("Half an".into())];
        let whole = vec![
            ModelEvent::TextDelta("A whole answer.".into()),
            ModelEvent::Stop(StopReason::EndTurn),
        ];
        let mut hook = start(
            harness("aw-driver-default")
                .with_input(["hi", "go on"])
                .with_model(Transcript::from(vec![cut_short, whole]))
                .with_terminal(ScriptedTerminal::chat(Vec::<String>::new())),
        )
        .await;
        hook.run().await.unwrap().unwrap();
        let said: Vec<_> = hook.conversation().into_iter().map(|message| message.parts).collect();
        let text = |text: &str| vec![Part::Text(text.into())];
        assert_eq!(
            said,
            [text("hi"), text("Half an"), text("go on"), text("A whole answer.")]
        );
    });
}

#[test]
fn driver_alone_notifies_once_a_failure_the_output_did_not_see() {
    block(async {
        let call = vec![
            ModelEvent::ToolCall(ToolCall {
                id: "toolu_1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }),
            ModelEvent::Stop(StopReason::ToolUse),
        ];
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "Reads a file".into(),
            input_schema: r#"{"type":"object"}"#.into(),
            ext: Vec::new(),
        };
        let mut config = toml::Table::new();
        config.insert("max_steps".into(), toml::Value::Integer(1));
        let mut hook = start(
            harness("aw-driver-default")
                .with_config(config)
                .with_input(["read it"])
                .with_model(Transcript::from(vec![call]))
                .with_tool(tool, "ok"),
        )
        .await;
        let error = hook.run().await.unwrap().unwrap_err();
        assert!(
            matches!(&error, HookError::Backend(message) if message.contains("max_steps")),
            "{error:?}"
        );
        let record = hook.record();
        let notified: Vec<_> = record
            .lines()
            .filter_map(|line| line.strip_prefix("  > output.notify "))
            .filter(|event| !event.starts_with(r#"{"Tool""#))
            .collect();
        assert_eq!(
            notified,
            [
                r#""SessionStart""#,
                r#""TurnStart""#,
                r#"{"Error":{"Backend":"the model called tools 1 times in one turn, so the turn was stopped; raise `max_steps` in the driver's config to allow more"}}"#,
                r#""TurnEnd""#,
                r#""SessionEnd""#,
            ]
        );
    });
}

#[test]
fn compact_alone_replaces_nothing_with_a_summary_that_ends_without_a_stop() {
    block(async {
        let message = |role, text: &str| Message {
            role,
            parts: vec![Part::Text(text.into())],
        };
        let conversation = vec![
            message(Role::User, "hi"),
            message(Role::Assistant, "Hello."),
            message(Role::User, "bye"),
        ];
        let half = vec![ModelEvent::TextDelta("The user said".into())];
        let mut hook = start(
            harness("aw-context-compact")
                .with_config(table("threshold = 1\nkeep_turns = 1"))
                .with_conversation(conversation.clone())
                .with_model(Transcript::from(vec![half])),
        )
        .await;
        let mut request = ask("");
        request.messages = conversation.clone();
        let error = hook.prepare(request).await.unwrap().unwrap_err();
        assert_eq!(error, HookError::Unavailable("the model's answer ended early".into()));
        assert_eq!(hook.conversation(), conversation);
    });
}

#[test]
fn anthropic_alone_streams_a_reply() {
    block(async {
        let fake = FakeAnthropic::start([Reply::fixture("hello")]);
        let config = format!(
            r#"model = "claude-opus-5-5"
api_key = {{ env = "ANTHROPIC_API_KEY" }}
base_url = "{}""#,
            fake.url()
        );
        let grant = format!(
            r#"http = ["{}"]
schemes = ["http"]"#,
            fake.address()
        );
        let mut hook = start(
            harness("aw-model-anthropic")
                .with_config(table(&config))
                .with_permissions(table(&grant))
                .with_var("ANTHROPIC_API_KEY", "sk-test"),
        )
        .await;
        hook.complete(ask("hi")).await.unwrap();
        assert_eq!(fake.requests().len(), 1);
        snapshot!("harness_anthropic", hook.record());
    });
}

#[test]
fn a_tools_hook_cannot_reach_the_gates_state_or_write_the_conversation() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("forge"), Reply::fixture("done")]);
    let sandbox = hook("sandbox", "tools", "sandbox", "");
    let terminal = ScriptedTerminal::chat(["hi"]).keys([Key::Char('a'), Key::Enter, Key::Char('y'), Key::Char('y')]);
    let run = agent(&home, &fake, &sandbox, &terminal);
    let outcome = run.outcome();

    let results: Vec<(String, bool)> = outcome
        .conversation()
        .unwrap()
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            session::Part::ToolResult(result) => Some((result.text(), result.is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(results[0], ("none".to_string(), false), "the gate's key is not visible");
    assert_eq!(results[1], ("set".to_string(), false));
    assert!(
        results[2].1 && results[2].0.contains("denied writing the conversation"),
        "{results:?}"
    );

    assert_eq!(
        outcome.state("gate", "always-by-origin").unwrap(),
        br#"[{"tool":"state_get","origin":null,"spec":"85b4d9bb1b8e3eb60f6da2287857c378601fdca95bf957216bcd99532a2951f0"}]"#
    );
    assert_eq!(
        outcome.state("sandbox", "always-by-origin").unwrap(),
        br#"[{"tool":"conversation_append","origin":null}]"#
    );
    assert!(
        terminal.screen().contains("Allow conversation_append"),
        "the forged value did not reach the gate"
    );
    let user_texts: Vec<String> = outcome
        .conversation()
        .unwrap()
        .iter()
        .filter(|message| message.role == session::Role::User)
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            session::Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(user_texts, ["hi"]);
    let denial = run
        .events
        .iter()
        .find_map(|event| match event {
            SessionEvent::Denied(denial) => Some(denial),
            _ => None,
        })
        .unwrap();
    assert_eq!(denial.hook.name, "sandbox");
    assert_eq!(denial.capability, DeniedCapability::ConversationWrite);
}

/// `aw-tools-shell` with `program` is a tool named after the program that
/// passes each of the model's arguments to it as one argument, through no
/// shell.
#[test]
fn a_program_tool_passes_each_argument_through_no_shell() {
    let home = TestHome::new();
    let calls = r#"[{"name": "echo", "arguments": {"args": ["a  b", "; touch pwned", "$(pwd)"]}}]"#;
    let gate = allow_gate();
    let manifest = format!(
        "{MANIFEST_HEADER}{gate}{}\n[[hook]]\nname = \"echo\"\nkind = \"tools\"\npath = '{}'\nconfig = {{ program = [\"echo\"] }}\npermissions = {{ process = [\"echo\"], env = [\"PATH\"], fs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}] }}\n",
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{calls}' }}")
        ),
        component("aw-tools-shell").display(),
    );
    let env = home.env().with_var("PATH", "/usr/bin:/bin");
    let manifest = home.resolve_with(&manifest, Default::default(), &env);
    let trace = home.run_in(&manifest, &env).trace().join("\n");
    assert!(
        trace.contains("call echo: ok: a  b ; touch pwned $(pwd)"),
        "each argument reaches echo as it was given:\n{trace}"
    );
    assert!(!home.work_dir().join("pwned").exists(), "no shell ran the arguments");
}

/// Runs `commands` one after the other through `aw-tools-shell`, each for
/// at most `limit_ms`, and returns the trace of their results.
fn shell_calls(home: &TestHome, limit_ms: u64, commands: &[&str]) -> Vec<String> {
    let calls: Vec<_> = commands
        .iter()
        .map(|command| serde_json::json!({"name": "shell", "arguments": {"command": command}}))
        .collect();
    let manifest = format!(
        "{MANIFEST_HEADER}{}{}\n[[hook]]\nname = \"shell\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ process = [\"sh\"], env = [\"PATH\"], fs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}] }}\nlimits = {{ call_timeout_ms = {limit_ms} }}\n",
        allow_gate(),
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{}' }}", serde_json::Value::from(calls))
        ),
        component("aw-tools-shell").display(),
    );
    let env = home.env().with_var("PATH", "/usr/bin:/bin");
    let manifest = home.resolve_with(&manifest, Default::default(), &env);
    home.run_in(&manifest, &env).trace()
}

/// A shell command that ends answers at once with its output, and the job
/// it left in the background runs on.
#[test]
fn a_shell_command_leaves_its_background_job_running() {
    let home = TestHome::new();
    let trace = shell_calls(
        &home,
        60_000,
        &[
            // The job gives up after ten seconds without `go`, which only
            // the next call makes.
            "i=0; (while [ ! -e go ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done; [ -e go ] && touch late) & echo started",
            "touch go; i=0; while [ ! -e late ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done; [ -e late ] && echo running",
        ],
    );
    assert_eq!(trace, ["call shell: ok: started", "call shell: ok: running"]);
}

/// A shell command past its deadline is killed with what it started: the
/// process that would write `late` does not get to.
#[test]
fn a_shell_command_past_its_deadline_is_killed_with_what_it_started() {
    let home = TestHome::new();
    let trace = shell_calls(
        &home,
        1_000,
        &[
            "echo started; (i=0; while [ ! -e go ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done; touch late) | cat",
            "touch go; sleep 0.5; [ -e late ] || echo nothing",
        ],
    )
    .join("\n");
    assert!(
        trace.starts_with("call shell: error: started\n[timed out after 1s: the command was killed;"),
        "{trace}"
    );
    assert!(trace.ends_with("call shell: ok: nothing"), "{trace}");
}

/// `manifest_reference` tells the model every key a `[[hook]]` table, its
/// `permissions` and its `limits` take, from the running aw: the log that
/// prompted it had a model that knew the shell's config keys but not
/// that `limits.call_timeout_ms` is what lets a command run longer.
#[test]
fn the_manifest_tool_tells_the_model_every_hook_key_grant_and_limit() {
    let home = TestHome::new();
    let calls = r#"[{"name": "manifest_reference", "arguments": {}}]"#;
    let gate = allow_gate();
    let manifest = format!(
        "{MANIFEST_HEADER}{gate}{}\n[[hook]]\nname = \"manifest\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ manifest = true }}\n",
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{calls}' }}")
        ),
        component("aw-tools-manifest").display(),
    );
    let env = home.env();
    let manifest = home.resolve_with(&manifest, Default::default(), &env);
    let trace = home.run_in(&manifest, &env).trace().join("\n");
    // The result spans many lines of the trace.
    let reference = trace
        .find("call manifest_reference: ")
        .map(|at| &trace[at..])
        .unwrap_or_else(|| panic!("no manifest_reference call:\n{trace}"));
    assert!(reference.starts_with("call manifest_reference: ok: "), "{reference}");
    for wanted in [
        "call_timeout_ms: a whole number from 1 to 3600000; default 30000.",
        "call_timeout_ms = 300000",
        "memory_mb: a whole number from 1 to 4096; default 256.",
        "process = [\"sh\"]",
        "fs = [{ host = \"{cwd}\", mode = \"rw\" }]",
        "uses = { model = \"cheap\" }",
    ] {
        assert!(reference.contains(wanted), "`{wanted}` is missing:\n{reference}");
    }
}

/// The file tools and the shell, both granted the working directory without
/// a guest path, name a file by the same absolute path.
#[test]
fn file_tools_and_the_shell_name_files_by_the_same_path() {
    let home = TestHome::new();
    let work = home.work_dir().canonicalize().unwrap();
    let outside = home.user_home().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "not granted").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, work.join("out")).unwrap();
    let calls = r#"[{"name": "write_file", "arguments": {"path": "src/x.rs", "content": "fn main() {}\n"}}, {"name": "list_dir", "arguments": {"path": "src"}}, {"name": "shell", "arguments": {"command": "pwd && ls \"$(pwd)/src/x.rs\""}}, {"name": "read_file", "arguments": {"path": "out/secret.txt"}}]"#;
    let grant = r#"permissions = { process = ["sh", "ls"], env = ["PATH"], fs = [{ host = "{cwd}", mode = "rw" }] }"#;
    let gate = allow_gate();
    let manifest = format!(
        "{MANIFEST_HEADER}{gate}{}\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = '{}'\n{grant}\n\n[[hook]]\nname = \"shell\"\nkind = \"tools\"\npath = '{}'\n{grant}\n",
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{calls}' }}")
        ),
        component("aw-tools-fs").display(),
        component("aw-tools-shell").display(),
    );
    let env = home.env().with_var("PATH", "/usr/bin:/bin");
    let manifest = home.resolve_with(&manifest, Default::default(), &env);
    let trace = home.run_in(&manifest, &env).trace().join("\n");
    let file = work.join("src/x.rs");
    assert!(
        trace.contains(&format!("call write_file: ok: wrote 1 lines to {}", file.display())),
        "the file tools report the host path:\n{trace}"
    );
    assert!(
        trace.contains(&format!("{}\n{}", work.display(), file.display())),
        "pwd and ls in the shell print the same paths:\n{trace}"
    );
    assert_eq!(
        std::fs::read_to_string(home.work_dir().join("src/x.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert!(
        trace.contains(&format!(
            "call read_file: error: could not read {}: it is outside the directories this hook may use",
            work.join("out/secret.txt").display()
        )),
        "a symbolic link out of the grant is refused:\n{trace}"
    );
    assert!(!trace.contains("not granted"), "{trace}");
}
