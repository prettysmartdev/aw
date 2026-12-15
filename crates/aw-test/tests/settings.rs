//! Settings and slash commands: `/model` and `/effort` of the default model
//! component, changed while the session runs; a third-party hook's setting
//! and commands, declared with nothing but `#[derive(aw::Settings)]` and
//! `#[aw::commands]`; and what is refused.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_engine::{CommandError, SessionEvent};
use aw_test::hooks::{Message, Outcome, Part, Request, Role};
use aw_test::{
    FakeAnthropic, Harness, Key, MANIFEST_HEADER, Reply, Run, Running, ScriptedTerminal, TestHome, component, fixture,
};

fn model_hook(fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "llm"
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

fn tone_hook() -> String {
    format!(
        "\n[[hook]]\nname = \"tone\"\nkind = \"context\"\npath = '{}'\n",
        fixture("settings").display()
    )
}

/// aw's default agent with the `tone` fixture and the Anthropic model.
fn agent(home: &TestHome, fake: &FakeAnthropic, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        "{}{}{}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        tone_hook(),
        model_hook(fake),
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

/// The system prompt lines of a recorded request.
fn system(fake: &FakeAnthropic, n: usize) -> String {
    let request = &fake.requests()[n];
    match &request.body["system"] {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

fn rejections(run: &Run) -> Vec<String> {
    run.events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Rejected(rejection) => Some(rejection.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn slash_model_and_effort_apply_from_the_next_turn_with_state_and_conversation_intact() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat([
        "hi",
        "/model claude-sonnet-5-5",
        "/effort high",
        "/tone pirate",
        "thanks",
    ]);
    let run = agent(&home, &fake, &terminal);
    run.outcome();
    assert_eq!(rejections(&run), Vec::<String>::new());

    let requests = fake.requests();
    assert_eq!(requests.len(), 2, "commands are not sent to the model");
    assert_eq!(requests[0].body["model"], "claude-opus-5-5");
    assert!(requests[0].body.get("output_config").is_none());
    assert_eq!(requests[1].body["model"], "claude-sonnet-5-5");
    assert_eq!(requests[1].body["output_config"]["effort"], "high");
    assert_eq!(
        requests[1].body["messages"].as_array().unwrap().len(),
        3,
        "the conversation carries over"
    );
    assert!(system(&fake, 0).contains("tone: plain"), "{}", system(&fake, 0));
    let second = system(&fake, 1);
    assert!(second.contains("tone: pirate"), "{second}");
    assert!(
        second.contains("turn: 2"),
        "the re-created hook keeps its state: {second}"
    );

    let screen = terminal.screen();
    assert!(
        screen.contains("llm.model is now claude-sonnet-5-5, from the next turn"),
        "{screen}"
    );
    assert!(
        screen.contains("llm.effort is now high, from the next turn"),
        "{screen}"
    );
}

#[test]
fn slash_model_without_a_value_picks_from_the_models_the_hook_lists() {
    let home = TestHome::new();
    let models = serde_json::json!({
        "data": [
            {"type": "model", "id": "claude-opus-5-5", "display_name": "Claude Opus 5.5"},
            {"type": "model", "id": "claude-sonnet-5-5", "display_name": "Claude Sonnet 5.5"},
        ],
        "has_more": false,
    });
    let fake = FakeAnthropic::start([Reply::fixture("hello")]).with_models(Reply::Status(200, models.to_string()));
    let terminal = ScriptedTerminal::chat(["/model", "hi"]).keys([Key::Down, Key::Enter]);
    let run = agent(&home, &fake, &terminal);
    run.outcome();
    assert_eq!(rejections(&run), Vec::<String>::new());
    let listed = fake.model_requests();
    assert!(listed[0].path.starts_with("/v1/models"), "{}", listed[0].path);
    assert_eq!(fake.requests()[0].body["model"], "claude-sonnet-5-5");
    let screen = terminal.screen();
    assert!(screen.contains("llm.model is now claude-sonnet-5-5"), "{screen}");
}

#[test]
fn a_command_can_submit_a_message_or_ask_a_question_first() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat(["/mood", "/dream electric sheep"]).keys([Key::Down, Key::Enter]);
    let run = agent(&home, &fake, &terminal);
    run.outcome();
    assert_eq!(rejections(&run), Vec::<String>::new());
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].body["messages"][0]["content"][0]["text"],
        "Dream about electric sheep."
    );
    let screen = terminal.screen();
    assert!(screen.contains("the mood is bold"), "{screen}");
}

#[test]
fn refused_commands_are_reported_and_change_nothing() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat([
        "/set llm.model {\"env\": \"HOME\"}",
        "/effort huge",
        "/set llm.nope 1",
        "/broken",
        "/nope",
        "hi",
    ]);
    let run = agent(&home, &fake, &terminal);
    run.outcome();
    assert_eq!(
        rejections(&run),
        [
            "setting `llm.model` takes a literal value, not a reference such as `{ env = \"NAME\" }`",
            "setting `llm.effort` cannot be `huge`: it takes one of low, medium, high, xhigh, max",
            "no setting is named `llm.nope`",
            "/broken of hook `tone` failed: it is broken",
        ]
        .map(str::to_string)
    );
    let screen = terminal.screen();
    assert!(
        screen.contains("unknown command /nope; /help lists the commands"),
        "{screen}"
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["model"], "claude-opus-5-5");
    assert!(requests[0].body.get("output_config").is_none());
}

/// Rule 21: a value typed in the chat is literal. One that reads like a
/// reference, a `format` table in TOML or JSON included, is refused, so no
/// one moves a secret into a hook; a structured setting's value is checked
/// against its config key at every depth, naming the nested path; and the
/// secret the hook was given never shows.
#[test]
fn chat_values_that_read_like_references_or_break_the_schema_are_refused() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat([
        r#"/set llm.model { env = "ANTHROPIC_API_KEY", format = "{}" }"#,
        r#"/set llm.model {"env": "ANTHROPIC_API_KEY", "format": "Bearer {}"}"#,
        r#"/set usage.fields ["tokens", {"env": "ANTHROPIC_API_KEY"}]"#,
        r#"/set usage.fields ["tokens", "bogus"]"#,
        r#"/set usage.fields {"tokens": true}"#,
        "hi",
    ]);
    let usage = format!(
        "\n[[hook]]\nname = \"usage\"\nkind = \"output\"\npath = '{}'\npermissions = {{ status = 1 }}\n",
        component("aw-status-usage").display()
    );
    let manifest = format!(
        "{}{}{usage}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        model_hook(&fake),
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test-7f3a9c");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    let run = home.run_on(&manifest, &env, &terminal);
    run.outcome();
    let literal =
        |key: &str| format!("setting `{key}` takes a literal value, not a reference such as `{{ env = \"NAME\" }}`");
    let rejected = rejections(&run);
    assert_eq!(rejected.len(), 5, "{rejected:#?}");
    assert_eq!(rejected[0], literal("llm.model"));
    assert_eq!(rejected[1], literal("llm.model"));
    assert_eq!(rejected[2], literal("usage.fields"));
    assert!(
        rejected[3].ends_with(r#": it takes `fields[1]` as one of "tokens", "cache", "cost", "context""#),
        "{rejected:#?}"
    );
    assert_eq!(
        rejected[4],
        r#"setting `usage.fields` cannot be `{"tokens": true}`: it takes a list, each item one of "tokens", "cache", "cost", "context""#
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["model"], "claude-opus-5-5", "nothing changed");
    let screen = terminal.screen();
    assert!(!screen.contains("sk-test-7f3a9c"), "{screen}");
    assert!(!format!("{:?}", run.events).contains("sk-test-7f3a9c"));
}

/// Runs `test` on a fresh tokio runtime.
fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

fn harness() -> Harness {
    Harness::load(fixture("settings"))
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

async fn system_of(hook: &mut Running) -> Vec<String> {
    hook.prepare(ask("hello")).await.unwrap().unwrap().system
}

#[test]
fn the_hook_declares_its_commands_and_settings() {
    block(async {
        let mut hook = start(harness()).await;
        let names: Vec<String> = hook
            .commands()
            .await
            .iter()
            .map(|command| format!("/{} ({})", command.name, command.source))
            .collect();
        assert_eq!(
            names,
            [
                "/broken (hook)",
                "/dream (hook)",
                "/hint (hook)",
                "/mood (hook)",
                "/reload (aw)",
                "/set (aw)",
                "/tone (hook)",
                "/whisper (hook)",
            ]
        );
        let settings = hook.settings();
        let tone = settings.named("hook.tone").unwrap();
        assert_eq!(tone.flag.as_deref(), Some("tone"));
        assert!(tone.runtime);
    });
}

#[test]
fn a_failed_re_creation_keeps_the_old_instance_and_its_settings() {
    block(async {
        let granted = tempfile::tempdir().unwrap();
        let permissions = format!(
            "fs = [{{ host = {}, guest = \"/data\", mode = \"ro\" }}]",
            toml::Value::from(granted.path().to_string_lossy().as_ref())
        );
        let mut hook = start(harness().with_permissions(permissions.parse().unwrap())).await;
        assert_eq!(system_of(&mut hook).await, ["tone: plain", "turn: 1"]);

        let outcome = hook.command("/tone pirate").await.unwrap();
        assert!(matches!(outcome, Some(Outcome::Done(_))), "{outcome:?}");
        assert_eq!(system_of(&mut hook).await, ["tone: pirate", "turn: 2"]);

        // The granted directory goes away, so no new instance can start.
        let path = granted.path().to_path_buf();
        drop(granted);
        assert!(!path.exists());
        hook.command("/tone plain").await.unwrap();
        let record = hook.record();
        assert!(
            record.contains("rejected: hook `hook` could not start with its new settings"),
            "{record}"
        );
        assert!(record.contains("so it keeps its old ones"), "{record}");
        assert_eq!(system_of(&mut hook).await, ["tone: pirate", "turn: 3"]);
    });
}

#[test]
fn the_registry_runs_commands_and_settings_and_reports_failures() {
    block(async {
        let mut hook = start(harness()).await;
        assert!(matches!(
            hook.command("/dream sheep").await.unwrap(),
            Some(Outcome::Submit(message)) if message.parts == [Part::Text("Dream about sheep.".to_string())]
        ));
        assert!(matches!(hook.command("/mood").await.unwrap(), Some(Outcome::Choose(_))));
        assert!(matches!(
            hook.command("/broken").await,
            Err(CommandError::Failed(message)) if message.contains("it is broken")
        ));
        assert!(matches!(
            hook.command("/nope").await,
            Err(CommandError::Unknown(name)) if name == "nope"
        ));
        assert!(matches!(hook.command("hello").await, Ok(None)));
        let error = hook.command("/set hook.tone {env = \"HOME\"}").await.unwrap_err();
        assert!(matches!(error, CommandError::Failed(_)), "{error:?}");
        assert!(hook.record().contains("takes a literal value"), "{}", hook.record());
    });
}

#[test]
fn a_bool_setting_command_without_a_value_toggles_it() {
    block(async {
        let mut hook = start(harness()).await;
        assert_eq!(system_of(&mut hook).await, ["tone: plain", "turn: 1"]);

        let outcome = hook.command("/whisper").await.unwrap();
        assert!(
            matches!(&outcome, Some(Outcome::Done(Some(text))) if text == "hook.whisper is now true, from the next turn"),
            "{outcome:?}"
        );
        assert_eq!(system_of(&mut hook).await, ["tone: plain", "whisper", "turn: 2"]);

        let outcome = hook.command("/whisper").await.unwrap();
        assert!(
            matches!(&outcome, Some(Outcome::Done(Some(text))) if text == "hook.whisper is now false, from the next turn"),
            "{outcome:?}"
        );
        assert_eq!(system_of(&mut hook).await, ["tone: plain", "turn: 3"]);

        // A value still sets it, and `/set` without one still asks.
        hook.command("/whisper true").await.unwrap();
        assert_eq!(system_of(&mut hook).await, ["tone: plain", "whisper", "turn: 4"]);
        assert!(matches!(
            hook.command("/set hook.whisper").await.unwrap(),
            Some(Outcome::Choose(_))
        ));
        // Other types without a value keep their picker.
        assert!(matches!(hook.command("/tone").await.unwrap(), Some(Outcome::Choose(_))));
        let error = hook.command("/whisper maybe").await.unwrap_err();
        assert!(matches!(error, CommandError::Failed(message) if message.contains("takes `true` or `false`")));
    });
}
