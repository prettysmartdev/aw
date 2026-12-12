//! End-to-end tests of chatting with `examples/aw.toml` in a pseudo-terminal:
//! approving and refusing tool calls, and Ctrl-C.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use aw_test::{FakeAnthropic, FakeRegistry, MANIFEST_HEADER, Reply, TestHome, fixture, hook};
use common::example;
use expectrl::{Session, WaitStatus};

/// `aw` chatting in a pseudo-terminal, without colour so the text can be
/// matched as it is.
fn chat(home: &TestHome) -> Session {
    spawn(home, &[])
}

/// `aw args` in a pseudo-terminal, without colour.
fn spawn(home: &TestHome, args: &[&str]) -> Session {
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"));
    command
        .args(args)
        .env_clear()
        .env("AW_HOME", home.aw_home())
        .env("HOME", home.user_home())
        .env("LANG", "C.UTF-8")
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("ANTHROPIC_API_KEY", "sk-test")
        // Nothing listens there: setup lists no models from a provider or a
        // local Ollama, and offers the ones the presets suggest.
        .env("OLLAMA_HOST", "127.0.0.1:9")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")
        .env("AW_DEV_COMPONENTS", aw_test::components_dir())
        .current_dir(home.work_dir());
    let mut session = Session::spawn(command).unwrap();
    // The first run compiles every component.
    session.set_expect_timeout(Some(Duration::from_secs(120)));
    session
}

fn expect(session: &mut Session, text: &str) {
    if let Err(error) = session.expect(text) {
        panic!("waiting for {text:?}: {error}");
    }
}

fn expect_re(session: &mut Session, pattern: &str) {
    if let Err(error) = session.expect(expectrl::Regex(pattern)) {
        panic!("waiting for /{pattern}/: {error}");
    }
}

fn exit_code(session: &Session) -> i32 {
    match session.get_process().wait().unwrap() {
        WaitStatus::Exited(_, code) => code,
        other => panic!("aw did not exit: {other:?}"),
    }
}

#[test]
fn tool_calls_are_approved_or_refused_and_ctrl_c_twice_exits() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("write_answer"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    let mut aw = chat(&home);

    expect(&mut aw, "› ");
    aw.send("what do my notes say?\r").unwrap();
    expect(&mut aw, "Allow read_file notes.txt?");
    aw.send("y").unwrap();
    expect(&mut aw, "read_file notes.txt");
    // The status line is redrawn under the answer as it streams, between
    // its chunks.
    expect(&mut aw, "milk**.");

    expect(&mut aw, "› ");
    aw.send("write the answer\r").unwrap();
    expect(&mut aw, "Allow write_file answer.txt?");
    aw.send("n").unwrap();
    expect(&mut aw, "refused: the user said no");
    expect(&mut aw, "Done.");

    expect(&mut aw, "› ");
    aw.send("\x03").unwrap();
    expect(&mut aw, "Press Ctrl-C again to exit");
    expect(&mut aw, "› ");
    aw.send("\x03").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&aw), 0);

    assert!(!home.work_dir().join("answer.txt").exists());
    let refused = fake.requests()[3].transcript();
    assert!(
        refused.ends_with(r#"tool_result error "the call was refused: the user said no""#),
        "{refused}"
    );
}

#[test]
fn ctrl_c_stops_the_turn_and_keeps_the_chat() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::stall_after("summary", 3), Reply::fixture("done")]);
    example(&home, &fake, "");
    let mut aw = chat(&home);

    expect(&mut aw, "› ");
    aw.send("what do my notes say?\r").unwrap();
    expect(&mut aw, "The notes say");
    aw.send("\x03").unwrap();
    expect(&mut aw, "interrupted");

    expect(&mut aw, "› ");
    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, "› ");
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&aw), 0);

    let resumed = fake.requests()[1].transcript();
    assert!(
        resumed.ends_with("assistant: text \"The notes say \"\nuser: text \"go on\""),
        "{resumed}"
    );
}

#[test]
fn first_run_sets_up_an_agent_from_the_defaults_and_starts_chat() {
    let home = TestHome::new();
    let mut aw = chat(&home);

    expect(&mut aw, "Welcome to aw. Let's set up your first agent.");
    expect(&mut aw, "ANTHROPIC_API_KEY found");
    aw.send("\r").unwrap();
    expect_re(&mut aw, r"\? Model provider [›>] Anthropic\r\n");
    expect(&mut aw, "(recommended)");
    aw.send("\r").unwrap();
    expect_re(&mut aw, r"\? Model [›>] claude-fable-5-2\r\n");
    expect(&mut aw, "Let the agent read and edit files in the current directory");
    aw.send("\r").unwrap();
    expect_re(&mut aw, r"current directory [›>] Yes\r\n");
    expect(&mut aw, "manifests/default.toml");
    expect(&mut aw, "› ");
    let manifest = std::fs::read_to_string(home.aw_home().join("manifests/default.toml")).unwrap();
    assert!(manifest.contains(r#"model = "claude-fable-5-2""#), "{manifest}");
    assert!(manifest.contains(r#"host = "{cwd}""#), "{manifest}");

    aw.send("\x03").unwrap();
    expect(&mut aw, "Press Ctrl-C again to exit");
    expect(&mut aw, "› ");
    aw.send("\x03").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&aw), 0);
}

#[test]
fn fetching_draws_a_live_block_that_collapses_to_one_summary_line() {
    let home = TestHome::new();
    let registry = FakeRegistry::start();
    registry.publish("hooks/model", "1.0", &std::fs::read(fixture("model")).unwrap());
    home.write(
        "aw.toml",
        &format!(
            "{MANIFEST_HEADER}{}\n[[hook]]\nname = \"model\"\nkind = \"model\"\nsource = \"{}\"\n{}",
            hook("driver", "driver", "driver", ""),
            registry.source("hooks/model", "1.0"),
            hook("output", "output", "output", ""),
        ),
    );
    let mut aw = spawn(&home, &["check"]);

    expect_re(&mut aw, r"hooks/model:1\.0  fetching .");
    let summary = match aw.expect(expectrl::Regex(r"[✓+] Ready  1 fetched, 3 compiled  \d+\.\ds")) {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the summary: {error}"),
    };
    assert!(
        !summary.contains("fetched  "),
        "rows are erased, not printed: {summary:?}"
    );
    assert!(
        summary.contains("\x1b[1A\x1b[2K"),
        "rows are redrawn in place: {summary:?}"
    );
    assert_eq!(exit_code(&aw), 0);
}

#[test]
fn a_granted_hook_draws_status_lines_under_the_input() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let status = hook(
        "fill",
        "context",
        "context",
        "config = { status = 'ctx 12%' }\npermissions = { status = 1 }",
    );
    example(&home, &fake, &status);
    let mut aw = chat(&home);

    expect(&mut aw, "› ");
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, "› ");
    let drawn = match aw.expect("ctx 12%") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the status line: {error}"),
    };
    assert!(drawn.contains('\n'), "the line is under the input: {drawn:?}");

    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&aw), 0);
}

#[test]
fn model_flag_overrides_config_and_the_model_picker_changes_it_with_the_arrows() {
    let home = TestHome::new();
    let models = serde_json::json!({
        "data": [
            {"type": "model", "id": "claude-opus-5-5", "display_name": "Claude Opus 5.5"},
            {"type": "model", "id": "claude-sonnet-5-5", "display_name": "Claude Sonnet 5.5"},
            {"type": "model", "id": "claude-haiku-5-5", "display_name": "Claude Haiku 5.5"},
        ],
        "has_more": false,
    });
    let fake = FakeAnthropic::start([Reply::fixture("done"), Reply::fixture("done")])
        .with_models(Reply::Status(200, models.to_string()));
    example(&home, &fake, "");
    let mut aw = spawn(&home, &["--model", "claude-haiku-5-5"]);

    expect(&mut aw, "› ");
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, "› ");
    aw.send("/model\r").unwrap();
    expect(&mut aw, "Claude Haiku 5.5 (current)");
    aw.send("\x1b[A").unwrap();
    expect(&mut aw, "Claude Sonnet 5.5");
    aw.send("\r").unwrap();
    expect(&mut aw, "anthropic.model is now claude-sonnet-5-5, from the next turn");
    expect(&mut aw, "› ");
    aw.send("again\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, "› ");
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&aw), 0);

    let requests = fake.requests();
    assert_eq!(
        requests[0].body["model"], "claude-haiku-5-5",
        "--model overrides the config"
    );
    assert!(
        fake.model_requests()[0].path.starts_with("/v1/models"),
        "{}",
        fake.model_requests()[0].path
    );
    assert_eq!(requests[1].body["model"], "claude-sonnet-5-5");
    assert_eq!(
        requests[1].body["messages"].as_array().unwrap().len(),
        3,
        "the conversation carries over"
    );
}

#[test]
fn help_lists_the_flags_of_the_manifest() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    let mut aw = spawn(&home, &["--help"]);
    expect(&mut aw, "From your manifest:");
    expect_re(
        &mut aw,
        r"--effort <EFFORT>\s+How much effort the model spends: low, medium, high, xhigh, max \[hook: anthropic\]",
    );
    expect_re(&mut aw, r"--model <MODEL>\s+The model to use: claude-");
    assert_eq!(exit_code(&aw), 0);
}

#[test]
fn the_usage_line_appears_after_the_first_turn_and_updates_after_the_next() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done"), Reply::fixture("done")]);
    let usage = format!(
        "\n[[hook]]\nname = \"usage\"\nkind = \"output\"\npath = '{}'\nconfig = {{ show_usage = true }}\npermissions = {{ status = 1 }}\n",
        aw_test::components_dir().join("aw_status_usage.wasm").display()
    );
    example(&home, &fake, &usage);
    let mut aw = chat(&home);

    expect(&mut aw, "› ");
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    let drawn = match aw.expect("anthropic · claude-opus-5-5 · 120 in / 42 out · cache 100") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the usage line: {error}"),
    };
    assert!(drawn.contains('\n'), "the line is under the input: {drawn:?}");

    aw.send("again\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, "anthropic · claude-opus-5-5 · 240 in / 84 out · cache 200");

    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&aw), 0);
    assert_eq!(fake.model_requests().len(), 1, "the model list is asked once");
}
