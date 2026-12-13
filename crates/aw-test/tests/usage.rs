//! Golden transcripts of `aw-status-usage`, the usage status line: whole
//! agent sessions against fake Anthropic and OpenAI APIs replaying recorded
//! streams, with cache and reasoning tokens, then the hook alone in the
//! harness, where no model hook answers `models()`.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_engine::{DeniedCapability, SessionEvent};
use aw_test::hooks::{Event, ModelEvent, Outcome, StopReason, Usage};
use aw_test::{
    FakeAnthropic, FakeOpenAi, Harness, MANIFEST_HEADER, Reply, Run, Running, ScriptedTerminal, TestHome, component,
};

macro_rules! snapshot {
    ($name:expr, $text:expr) => {
        insta::with_settings!({
            filters => vec![(r"\d+m \d+s|\d+\.\ds", "[TIME]"), (r"127\.0\.0\.1:\d+", "[ADDRESS]")],
        }, {
            insta::assert_snapshot!($name, $text);
        });
    };
}

/// The Anthropic models list, with the context window of each model.
const ANTHROPIC_MODELS: &str = r#"{"data":[
    {"type":"model","id":"claude-fable-5-2","display_name":"Claude Fable 5.2","max_input_tokens":200000},
    {"type":"model","id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5","max_input_tokens":100000}
],"has_more":false}"#;

/// A `usage` hook with `show_usage = true`, `config` and `permissions`.
fn usage_hook(config: &str, permissions: &str) -> String {
    let config = if config.is_empty() {
        "show_usage = true".to_string()
    } else {
        format!("show_usage = true, {config}")
    };
    format!(
        "\n[[hook]]\nname = \"usage\"\nkind = \"output\"\npath = '{}'\nconfig = {{ {config} }}\npermissions = {{ {permissions} }}\n",
        component("aw-status-usage").display()
    )
}

/// The `usage` hook as a user adds it: granted one status line, with its
/// usage fields off.
fn plain_usage_hook() -> String {
    format!(
        "\n[[hook]]\nname = \"usage\"\nkind = \"output\"\npath = '{}'\npermissions = {{ status = 1 }}\n",
        component("aw-status-usage").display()
    )
}

/// aw's default agent with the Anthropic model talking to `fake`, and
/// `extra` hooks.
fn anthropic_agent(home: &TestHome, fake: &FakeAnthropic, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        r#"{}{extra}
[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-fable-5-2", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address()
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

/// aw's default agent with the OpenAI model, configured with `config`,
/// talking to `fake`, and `extra` hooks.
fn openai_agent(home: &TestHome, fake: &FakeOpenAi, config: &str, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        r#"{}{extra}
[[hook]]
name = "openai"
kind = "model"
path = '{}'
config = {{ {config}, api_key = {{ env = "OPENAI_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        component("aw-model-openai").display(),
        fake.url(),
        fake.address()
    );
    let env = home.env().with_var("OPENAI_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

/// Every status board the session drew that differs from the one before,
/// one per line.
fn boards(terminal: &ScriptedTerminal) -> String {
    let mut boards: Vec<Vec<String>> = terminal.status();
    boards.dedup();
    boards.iter().map(|board| format!("{}\n", board.join(" | "))).collect()
}

/// The lines the session's usage hook kept in its `totals` state.
fn totals(run: &Run) -> serde_json::Value {
    serde_json::from_slice(&run.outcome().state("usage", "totals").unwrap()).unwrap()
}

#[test]
fn the_line_shows_anthropic_usage_with_cache_and_context() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("cached"), Reply::fixture("cached")])
        .with_models(Reply::Status(200, ANTHROPIC_MODELS.into()));
    let terminal = ScriptedTerminal::chat(["hi", "again"]);
    anthropic_agent(&home, &fake, &usage_hook("", "status = 1"), &terminal).outcome();
    // 3.2k input, 28k read from the cache and 1.5k written to it: 32.7k of
    // 200k is 16%. Anthropic reports no cost and nothing prices the model.
    assert_eq!(
        terminal.status()[0],
        ["anthropic · claude-fable-5-2 · 3.2k in / 410 out · cache 28k · ctx 16%"]
    );
    assert_eq!(
        terminal.status().iter().rev().find(|board| !board.is_empty()).unwrap(),
        &["anthropic · claude-fable-5-2 · 6.4k in / 820 out · cache 56k · ctx 16%"]
    );
    snapshot!("anthropic_boards", boards(&terminal));
    assert_eq!(fake.model_requests().len(), 1, "models() is asked once a session");
    assert_eq!(fake.requests().len(), 2, "listing takes no completion's reply");
}

#[test]
fn config_prices_estimate_the_cost_and_turns_are_summarised() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("cached"), Reply::fixture("cached")])
        .with_models(Reply::Status(200, ANTHROPIC_MODELS.into()));
    let terminal = ScriptedTerminal::chat(["hi", "again"]).color(false);
    let usage = usage_hook(
        r#"turn_summary = true, session_summary = true, prices = { "claude-fable-5-2" = { input = 3, output = 15, cache-read = 0.3, cache-write = 3.75 } }"#,
        "status = 1, terminal = true",
    );
    anthropic_agent(&home, &fake, &usage, &terminal).outcome();
    // Per turn: 3.2k at $3, 410 at $15, 28k at $0.30 and 1.5k at $3.75 per
    // million: $0.029775.
    let last = terminal
        .status()
        .into_iter()
        .rev()
        .find(|board| !board.is_empty())
        .unwrap();
    assert_eq!(
        last,
        ["anthropic · claude-fable-5-2 · 6.4k in / 820 out · cache 56k · ~$0.06 · ctx 16%"]
    );
    snapshot!("priced_screen", terminal.screen());
}

#[test]
fn openai_usage_counts_cached_and_reasoning_tokens() {
    let home = TestHome::new();
    let fake = FakeOpenAi::start([Reply::openai_fixture("reasoning")]).with_models(Reply::Status(
        200,
        r#"{"object":"list","data":[{"id":"gpt-6.2-astra","object":"model","created":1,"context_window":400000}]}"#
            .into(),
    ));
    let terminal = ScriptedTerminal::chat(["think"]).color(false);
    let usage = usage_hook("session_summary = true", "status = 1, terminal = true");
    openai_agent(
        &home,
        &fake,
        r#"model = "gpt-6.2-astra", provider = "openai""#,
        &usage,
        &terminal,
    )
    .outcome();
    // 12k prompt tokens of which 9k cached: 3k input. 12k of 400k is 3%.
    assert_eq!(
        terminal.status()[0],
        ["openai · gpt-6.2-astra · 3k in / 900 out · cache 9k · ctx 3%"]
    );
    snapshot!("openai_screen", terminal.screen());
}

#[test]
fn a_reported_cost_is_shown_as_reported() {
    let home = TestHome::new();
    let fake = FakeOpenAi::start([Reply::openai_fixture("reported_cost")]).with_models(Reply::Status(
        200,
        r#"{"data":[{"id":"vendor/big","context_length":100000,"pricing":{"prompt":"0.000003","completion":"0.000015"}}]}"#
            .into(),
    ));
    let terminal = ScriptedTerminal::chat(["price it"]);
    openai_agent(
        &home,
        &fake,
        r#"model = "vendor/big", provider = "openrouter""#,
        &usage_hook("", "status = 1"),
        &terminal,
    )
    .outcome();
    // The provider's $0.0123 wins over the listed prices; 5k of 100k is 5%.
    assert_eq!(
        terminal.status()[0],
        ["openrouter · vendor/big · 3k in / 300 out · cache 2k · $0.01 · ctx 5%"]
    );
}

#[test]
fn a_session_that_switches_models_keeps_totals_per_model() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("cached"),
        Reply::fixture("switched"),
        Reply::fixture("cached"),
    ])
    .with_models(Reply::Status(200, ANTHROPIC_MODELS.into()));
    let terminal = ScriptedTerminal::chat(["hi", "route me", "back"]).color(false);
    let usage = usage_hook("session_summary = true", "status = 1, terminal = true");
    let run = anthropic_agent(&home, &fake, &usage, &terminal);
    let boards = boards(&terminal);
    assert!(
        boards.contains("anthropic · claude-haiku-5-5 · 4k in / 470 out · cache 28k · ctx 1%"),
        "the line shows the latest model and the session's totals: {boards}"
    );
    snapshot!("switched_boards", boards);
    snapshot!("switched_screen", terminal.screen());
    let models: Vec<String> = totals(&run)["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| format!("{} {}", model["model"], model["completions"]))
        .collect();
    assert_eq!(models, ["\"claude-fable-5-2\" 2", "\"claude-haiku-5-5\" 1"]);
}

#[test]
fn a_failing_model_list_leaves_out_the_context_fill() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("cached")]).with_models(Reply::error(
        500,
        "api_error",
        "Internal server error",
    ));
    let terminal = ScriptedTerminal::chat(["hi"]);
    anthropic_agent(&home, &fake, &usage_hook("", "status = 1"), &terminal).outcome();
    assert_eq!(
        terminal.status()[0],
        ["anthropic · claude-fable-5-2 · 3.2k in / 410 out · cache 28k"]
    );
    assert!(
        terminal.screen().trim_end().ends_with("Read from the cache."),
        "nothing is said about it: {}",
        terminal.screen()
    );
}

#[test]
fn without_the_status_grant_nothing_is_drawn_and_the_chat_goes_on() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("cached"), Reply::fixture("cached")]);
    let terminal = ScriptedTerminal::chat(["hi", "again"]);
    let usage = usage_hook("", "");
    let run = anthropic_agent(&home, &fake, &usage, &terminal);
    run.outcome();
    assert!(terminal.status().iter().all(Vec::is_empty), "{:?}", terminal.status());
    assert_eq!(
        run.events
            .iter()
            .filter(|event| matches!(
                event,
                SessionEvent::Denied(denial) if matches!(denial.capability, DeniedCapability::Status { .. })
            ))
            .count(),
        1,
        "refused once, then not asked again: {:#?}",
        run.events
    );
}

#[test]
fn slash_usage_shows_the_totals_and_set_changes_the_fields_from_the_next_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("cached"), Reply::fixture("cached")])
        .with_models(Reply::Status(200, ANTHROPIC_MODELS.into()));
    let terminal =
        ScriptedTerminal::chat(["hi", "/usage", r#"/set usage.fields ["tokens"]"#, "again", "/usage"]).color(false);
    let run = anthropic_agent(&home, &fake, &usage_hook("", "status = 1"), &terminal);
    run.outcome();
    let boards = boards(&terminal);
    assert!(
        boards.contains("anthropic · claude-fable-5-2 · 3.2k in / 410 out · cache 28k · ctx 16%\n"),
        "{boards}"
    );
    // The changed setting re-creates the hook; its totals live on in its
    // state, so the next line counts both turns.
    assert!(
        boards
            .trim_end()
            .ends_with("\nanthropic · claude-fable-5-2 · 6.4k in / 820 out"),
        "{boards}"
    );
    let screen = terminal.screen();
    assert!(
        screen.contains(
            "usage: anthropic · claude-fable-5-2 · 1 request · 3.2k in / 410 out · cache 28k read / 1.5k written\n"
        ),
        "{screen}"
    );
    assert!(screen.contains("context: 32.7k of 200k tokens (16%)"), "{screen}");
    assert!(screen.contains("· 2 requests · 6.4k in / 820 out"), "{screen}");
    assert_eq!(totals(&run)["models"][0]["completions"], 2);
}

#[test]
fn usage_is_off_until_show_usage_switches_it_on() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("cached"),
        Reply::fixture("cached"),
        Reply::fixture("cached"),
    ])
    .with_models(Reply::Status(200, ANTHROPIC_MODELS.into()));
    let terminal = ScriptedTerminal::chat(["hi", "/show-usage", "again", "/show-usage", "once more"]).color(false);
    anthropic_agent(&home, &fake, &plain_usage_hook(), &terminal).outcome();
    let boards = boards(&terminal);
    let lines: Vec<&str> = boards.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(
        lines,
        [
            "anthropic · claude-fable-5-2",
            "anthropic · claude-fable-5-2 · 6.4k in / 820 out · cache 56k · ctx 16%",
            "anthropic · claude-fable-5-2",
        ],
        "{boards}"
    );
    let screen = terminal.screen();
    assert!(
        screen.contains("usage.show_usage is now true, from the next turn"),
        "{screen}"
    );
    assert!(
        screen.contains("usage.show_usage is now false, from the next turn"),
        "{screen}"
    );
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
    Harness::load(component("aw-status-usage"))
        .unwrap()
        .cache_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
}

async fn start(harness: Harness) -> Running {
    harness.start().await.unwrap_or_else(|error| panic!("{error}"))
}

fn table(text: &str) -> toml::Table {
    text.parse().unwrap()
}

fn completion(usage: Usage) -> Vec<ModelEvent> {
    vec![
        ModelEvent::TextDelta("hi".into()),
        ModelEvent::Usage(usage),
        ModelEvent::Stop(StopReason::EndTurn),
    ]
}

fn usage(input: u64, output: u64, model: &str, cost: Option<f64>) -> Usage {
    Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: Some(1000),
        cache_write_tokens: None,
        model: Some(model.into()),
        cost_usd: cost,
        reasoning_tokens: None,
        ext: vec![("aw.provider".into(), "\"anthropic\"".into())],
    }
}

#[test]
fn alone_without_a_model_hook_it_passes_everything_on() {
    block(async {
        let mut hook = start(harness().with_permissions(table("status = 1")).with_config(table(
            r#"show_usage = true
context_windows = { "claude-x" = 10000 }"#,
        )))
        .await;
        hook.notify(Event::TurnStart).await.unwrap().unwrap();
        hook.render(completion(usage(1200, 300, "claude-x", None)))
            .await
            .unwrap()
            .unwrap();
        hook.notify(Event::TurnEnd).await.unwrap().unwrap();
        hook.render(completion(usage(800, 100, "claude-x", Some(0.5))))
            .await
            .unwrap()
            .unwrap();
        hook.notify(Event::TurnEnd).await.unwrap().unwrap();
        let lines: Vec<String> = hook.status().iter().map(|line| line.text()).collect();
        // Context windows come from the config: models() is unsupported at
        // the end of the stack, so cost is shown only when every completion
        // reported one.
        assert_eq!(lines, ["anthropic · claude-x · 2k in / 400 out · cache 2k · ctx 18%"]);
        let record = hook.record();
        assert_eq!(record.matches("model.models").count(), 1, "asked once: {record}");
        snapshot!("harness_record", record);
    });
}

#[test]
fn completions_are_appended_to_a_jsonl_file() {
    block(async {
        let data = tempfile::tempdir().unwrap();
        let mut hook = start(
            harness()
                .with_permissions(table(
                    "status = 1\nfs = [{ host = \"{cwd}\", guest = \"/data\", mode = \"rw\" }]",
                ))
                .with_config(table(r#"jsonl = "/data/usage.jsonl""#))
                .work_dir(data.path()),
        )
        .await;
        hook.render(completion(usage(1200, 300, "claude-x", Some(0.25))))
            .await
            .unwrap()
            .unwrap();
        hook.render(completion(usage(800, 100, "claude-y", None)))
            .await
            .unwrap()
            .unwrap();
        let text = std::fs::read_to_string(data.path().join("usage.jsonl")).unwrap();
        let records: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(records.len(), 2, "{text}");
        assert_eq!(records[0]["model"], "claude-x");
        assert_eq!(records[0]["provider"], "anthropic");
        assert_eq!(records[0]["input_tokens"], 1200);
        assert_eq!(records[0]["cache_read_tokens"], 1000);
        assert_eq!(records[0]["cost_usd"], 0.25);
        assert_eq!(records[0]["context_tokens"], 2200);
        assert_eq!(records[1]["cost_usd"], serde_json::Value::Null);
        assert!(records[1]["time_ms"].as_u64().is_some());
    });
}

#[test]
fn a_jsonl_file_without_a_grant_is_logged_once_and_the_line_still_shows() {
    block(async {
        let mut hook = start(
            harness()
                .with_permissions(table("status = 1"))
                .with_config(table(r#"jsonl = "/data/usage.jsonl""#)),
        )
        .await;
        for _ in 0..2 {
            hook.render(completion(usage(10, 1, "m", None))).await.unwrap().unwrap();
        }
        let record = hook.record();
        assert_eq!(record.matches("could not append usage").count(), 1, "{record}");
        assert_eq!(hook.status().len(), 1);
    });
}

#[test]
fn slash_usage_answers_from_the_totals_and_fields_change_without_losing_them() {
    block(async {
        let mut hook = start(harness().with_permissions(table("status = 1")).with_config(table(
            r#"show_usage = true
context_windows = { "claude-x" = 10000 }"#,
        )))
        .await;
        let Some(Outcome::Done(text)) = hook.command("/usage").await.unwrap() else {
            panic!("{}", hook.record());
        };
        assert_eq!(text.as_deref(), Some("usage: nothing used yet this session"));
        hook.render(completion(usage(1200, 300, "claude-x", None)))
            .await
            .unwrap()
            .unwrap();
        hook.notify(Event::TurnEnd).await.unwrap().unwrap();
        let Some(Outcome::Done(text)) = hook.command("/usage").await.unwrap() else {
            panic!("{}", hook.record());
        };
        assert_eq!(
            text.as_deref(),
            Some(
                "usage: anthropic · claude-x · 1 request · 1.2k in / 300 out · cache 1k read\n\
                 context: 2.2k of 10k tokens (22%)"
            )
        );

        hook.command(r#"/set hook.fields ["tokens", "context"]"#).await.unwrap();
        hook.render(completion(usage(800, 100, "claude-x", None)))
            .await
            .unwrap()
            .unwrap();
        let lines: Vec<String> = hook.status().iter().map(|line| line.text()).collect();
        assert_eq!(
            lines,
            ["anthropic · claude-x · 2k in / 400 out · ctx 18%"],
            "{}",
            hook.record()
        );
    });
}
