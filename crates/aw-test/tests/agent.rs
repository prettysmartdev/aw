//! Golden transcripts of the default agent: aw's default hooks with the
//! Anthropic model and file tools, run in-process against a fake Anthropic
//! API on loopback and a scripted terminal.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_test::{FakeAnthropic, Key, MANIFEST_HEADER, Reply, Run, ScriptedTerminal, TestHome, component};

macro_rules! snapshot {
    ($name:expr, $text:expr) => {
        insta::with_settings!({
            filters => vec![(r"\d+m \d+s|\d+\.\ds", "[TIME]")],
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
permissions = {{ http = ["{}"] }}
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

fn fs_hook() -> String {
    format!(
        "\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ fs = [{{ host = \"{{cwd}}\", guest = \"/work\", mode = \"rw\" }}] }}\n",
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
    assert_eq!(tools, ["read_file", "write_file", "list_dir", "edit_file"]);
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
    snapshot!("approved_screen", terminal.screen());
    snapshot!("approved_requests", requests(&fake));
}

#[test]
fn a_denied_tool_call_is_refused_and_the_model_is_told() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("write_answer"), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["write the answer"]).keys([Key::Char('n')]);
    agent(&home, &fake, "", &terminal).outcome();
    assert!(!home.work_dir().join("answer.txt").exists());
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
    let terminal = ScriptedTerminal::chat(["write the answer", "again"]).keys([Key::Char('a')]);
    agent(&home, &fake, "", &terminal).outcome();
    assert_eq!(
        std::fs::read_to_string(home.work_dir().join("answer.txt")).unwrap(),
        "42\n"
    );
    snapshot!("always_screen", terminal.screen());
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
        Err(aw_test::EngineError::NeedsTerminal { hook }) => assert_eq!(hook.name, "prompt"),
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
