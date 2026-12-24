//! End-to-end tests of the manifests in `examples/`: the `aw` binary with
//! aw's default hooks, the Anthropic or OpenAI model talking to a fake API on
//! loopback and the file tools, run one-shot and with piped input.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use assert_cmd::Command;
use aw_test::{FakeAnthropic, FakeOpenAi, Reply, TestHome, component};
use common::{aw, example, example_file, transcript};

/// A gate that allows `read_file` without asking, replacing the default one.
fn allow_reads() -> String {
    format!(
        "\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\npath = '{}'\nconfig = {{ allow = [\"read_file\"] }}\n",
        component("aw-gate-ask").display()
    )
}

fn run(home: &TestHome) -> Command {
    let mut command = aw(home);
    command.arg("run").env("ANTHROPIC_API_KEY", "sk-test");
    command
}

#[test]
fn a_prompt_prints_only_the_answer() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    example(&home, &fake, &allow_reads());
    home.write("notes.txt", "buy milk\n");
    snapshot!(
        "prompt",
        transcript(&home, run(&home).args(["-p", "what do my notes say?"]))
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].transcript().contains(r#"tool_result "buy milk\n""#),
        "{}",
        requests[1].transcript()
    );
}

#[test]
fn piped_input_is_the_prompt() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    example(&home, &fake, &allow_reads());
    home.write("notes.txt", "buy milk\n");
    let output = run(&home)
        .write_stdin("what do my notes say?\nbe brief\n")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "The notes say **buy milk**.\n"
    );
    let first = fake.requests()[0].transcript();
    assert!(
        first.ends_with(r#"user: text "what do my notes say?\nbe brief\n""#),
        "{first}"
    );
}

#[test]
fn a_tool_call_that_needs_approval_fails_without_a_terminal() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    snapshot!(
        "prompt_needs_terminal",
        transcript(&home, run(&home).args(["-p", "what do my notes say?"]))
    );
}

#[test]
fn a_failed_model_call_fails_a_prompt() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::error(401, "authentication_error", "invalid x-api-key")]);
    example(&home, &fake, "");
    snapshot!("prompt_failed", transcript(&home, run(&home).args(["-p", "hi"])));
}

#[test]
fn an_empty_prompt_is_a_usage_error() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    snapshot!("prompt_empty", transcript(&home, run(&home).args(["-p", ""])));
    assert!(fake.requests().is_empty());
}

#[test]
fn a_message_that_cannot_start_a_chat_is_a_usage_error() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    snapshot!(
        "message_empty",
        transcript(&home, run(&home).args(["--message", " \n"]))
    );
    snapshot!(
        "message_and_prompt",
        transcript(&home, run(&home).args(["--message", "hi", "-p", "hi"]))
    );
    snapshot!(
        "message_and_stdio",
        transcript(&home, run(&home).args(["--message", "hi", "-s"]))
    );
    snapshot!("message_missing", transcript(&home, run(&home).arg("--message")));
    // stdin is not a terminal here, so nobody could go on chatting.
    snapshot!(
        "message_no_terminal",
        transcript(&home, run(&home).args(["--message", "hi"]))
    );
    assert!(fake.requests().is_empty());
    assert!(!home.work_dir().join("aw.lock").exists(), "nothing ran");
}

#[test]
fn a_prompt_may_start_with_a_dash() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    example(&home, &fake, "");
    run(&home).args(["-p", "- say done"]).assert().success();
    let sent = fake.requests()[0].transcript();
    assert!(sent.ends_with("user: text \"- say done\""), "{sent}");
}

/// `examples/openai.toml` talking to `fake`.
fn openai_example(home: &TestHome, fake: &FakeOpenAi) {
    example_file(
        home,
        "openai.toml",
        &[
            (
                "\"api.openai.com:443\"]",
                format!("\"{}\"], schemes = [\"http\"]", fake.address()),
            ),
            (
                "api_key = { env = \"OPENAI_API_KEY\" } }",
                format!(
                    "api_key = {{ env = \"OPENAI_API_KEY\" }}, base_url = \"{}\" }}",
                    fake.url()
                ),
            ),
        ],
        &allow_reads(),
    );
}

#[test]
fn the_openai_example_answers_a_prompt_with_a_tool() {
    let home = TestHome::new();
    let fake = FakeOpenAi::start([Reply::openai_fixture("read_notes"), Reply::openai_fixture("summary")]);
    openai_example(&home, &fake);
    home.write("notes.txt", "buy milk\n");
    let output = aw(&home)
        .args(["run", "-p", "what do my notes say?"])
        .env("OPENAI_API_KEY", "sk-test")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "The notes say **buy milk**.\n"
    );
    let second = fake.requests()[1].transcript();
    assert!(second.ends_with(r#"tool: tool_result "buy milk\n""#), "{second}");
}

#[test]
fn the_openai_example_offers_the_shell() {
    let home = TestHome::new();
    let fake = FakeOpenAi::start([Reply::openai_fixture("summary")]);
    openai_example(&home, &fake);
    let output = aw(&home)
        .args(["run", "-p", "hi"])
        .env("OPENAI_API_KEY", "sk-test")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let tools: Vec<String> = fake.requests()[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap().to_string())
        .collect();
    assert!(tools.contains(&"shell".to_string()), "{tools:?}");
}

#[test]
fn the_ollama_and_mcp_examples_are_valid() {
    let home = TestHome::new();
    for file in ["ollama.toml", "mcp.toml"] {
        example_file(&home, file, &[], "");
        let output = aw(&home)
            .arg("check")
            .env("ANTHROPIC_API_KEY", "sk-test")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{file}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Without a terminal each tool call is two plain lines on stderr, one when
/// it starts and one when it ends, with no escape sequences.
#[test]
fn a_prompt_shows_each_tool_call_as_a_start_line_and_an_end_line() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("probe", serde_json::json!({"ms": 200})),
        Reply::tool_use("probe", serde_json::json!({"fail": "boom"})),
        Reply::fixture("done"),
    ]);
    let probe = format!(
        "\n[[hook]]\nname = \"probe\"\nkind = \"tools\"\npath = '{}'\nconfig = {{ tool = \"probe\", result = \"done\" }}\n\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\npath = '{}'\nconfig = {{ allow = [\"probe\"] }}\n",
        aw_test::fixture("tools").display(),
        component("aw-gate-ask").display()
    );
    example(&home, &fake, &probe);
    let output = run(&home).args(["-p", "go"]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "Done.\n");
    assert!(!stderr.contains(['\x1b', '\r']), "{stderr:?}");
    let lines: Vec<&str> = stderr.lines().collect();
    let started = lines.iter().position(|line| *line == "probe ms = 200: started");
    let ended = lines
        .iter()
        .position(|line| line.starts_with("probe ms = 200: ok (0.") && line.ends_with("s)"));
    assert!(
        matches!((started, ended), (Some(started), Some(ended)) if started < ended),
        "{stderr}"
    );
    let failed = lines
        .iter()
        .position(|line| line.starts_with("probe fail = \"boom\": failed (0.") && line.ends_with("s)"));
    let failed = failed.unwrap_or_else(|| panic!("{stderr}"));
    assert!(lines.contains(&"probe fail = \"boom\": started"), "{stderr}");
    assert_eq!(lines[failed + 1].trim(), "boom", "{stderr}");
}

#[test]
fn a_resumed_prompt_continues_the_conversation_with_the_sessions_own_manifest_and_flags() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello"), Reply::fixture("done")]);
    example(&home, &fake, "");
    run(&home).args(["-p", "hi"]).assert().success();
    let session = std::fs::read_dir(home.aw_home().join("state/sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .next()
        .unwrap();

    // Elsewhere, where no manifest is found: `--model` is a flag of the
    // session's manifest.
    let there = home.root().join("there");
    std::fs::create_dir(&there).unwrap();
    run(&home)
        .current_dir(&there)
        .args([
            "--resume",
            &session[..13],
            "--model",
            "claude-haiku-5-5",
            "-p",
            "thanks",
        ])
        .assert()
        .success()
        .stdout("Done.\n");
    let request = &fake.requests()[1];
    assert_eq!(request.body["model"], "claude-haiku-5-5");
    let sent = request.transcript();
    assert!(sent.contains("user: text \"hi\"\nassistant: "), "{sent}");
    assert!(sent.ends_with("user: text \"thanks\""), "{sent}");
}
