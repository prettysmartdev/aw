//! End-to-end tests of `examples/aw.toml`: the `aw` binary with aw's
//! default hooks, the Anthropic model talking to a fake API on loopback and
//! the file tools, run one-shot and with piped input.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use assert_cmd::Command;
use aw_test::{FakeAnthropic, Reply, TestHome, component};
use common::{aw, example, transcript};

/// A gate that allows `read_file` without asking, replacing the default one.
fn allow_reads() -> String {
    format!(
        "\n[[hook]]\nname = \"gate\"\nkind = \"gate\"\npath = '{}'\nconfig = {{ allow = [\"read_file\"] }}\n",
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
