//! End-to-end tests of fork mode (`aw --fork`): the `aw` binary with
//! `examples/aw.toml` and the `aw-tools-manifest` hook, its model talking to
//! a fake API on loopback.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use std::path::PathBuf;
use std::process::Output;

use aw_test::{FakeAnthropic, MANIFEST_HEADER, Reply, TestHome, component, hook};
use common::{aw, aw_untrusted, example, example_file, transcript};
use serde_json::{Value, json};

/// The `aw-tools-manifest` hook, granted the manifest, and `extra`.
fn manifest_tools(extra: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"manifest\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ manifest = true }}\n{extra}",
        component("aw-tools-manifest").display()
    )
}

/// The model's call that sets the `anthropic` hook's model to `model`.
fn set_model(model: &str) -> Reply {
    Reply::tool_use(
        "manifest_set_config",
        json!({"hook": "anthropic", "key": "model", "value": model}),
    )
}

fn source(home: &TestHome) -> String {
    std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap()
}

fn fork(home: &TestHome, name: &str) -> PathBuf {
    home.aw_home().join(format!("manifests/{name}.toml"))
}

/// Runs `aw args -p <prompt>`, every tool call allowed.
fn prompt(command: &mut assert_cmd::Command, args: &[&str]) -> Output {
    command
        .args(args)
        .args(["-p", "change yourself", "--approval", "allow-all"])
        .env("ANTHROPIC_API_KEY", "sk-test")
        .output()
        .unwrap()
}

/// stderr of a run that worked.
#[track_caller]
fn succeeded(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    stderr
}

#[test]
fn a_fork_keeps_the_edits_and_runs_by_name_from_anywhere() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        set_model("claude-sonnet-5-5"),
        Reply::fixture("done"),
        Reply::fixture("done"),
        set_model("claude-haiku-5-5"),
        Reply::fixture("done"),
    ]);
    // A component the manifest names relative to its own directory.
    let extra = "\n[[hook]]\nname = \"more\"\nkind = \"tools\"\npath = \"build/more.wasm\" # built here\n";
    example(&home, &fake, &manifest_tools(extra));
    std::fs::create_dir(home.work_dir().join("build")).unwrap();
    std::fs::copy(aw_test::fixture("tools"), home.work_dir().join("build/more.wasm")).unwrap();
    let before = source(&home);

    let stderr = succeeded(&prompt(&mut aw(&home), &["--fork"]));
    assert!(
        stderr.contains("forked aw.toml as work-fork-1; this session's changes go there\n"),
        "{stderr}"
    );
    let last: Vec<&str> = stderr.lines().rev().take(2).collect();
    assert_eq!(last[0], "fork work-fork-1", "{stderr}");
    assert!(last[1].starts_with("session "), "{stderr}");
    assert_eq!(source(&home), before, "the source is never written");
    let text = std::fs::read_to_string(fork(&home, "work-fork-1")).unwrap();
    assert!(text.starts_with("# A coding assistant"), "comments are kept:\n{text}");
    assert!(text.contains("model = \"claude-sonnet-5-5\""), "{text}");
    // aw writes the path as its working directory resolves, links followed.
    let path = home.work_dir().canonicalize().unwrap().join("build/more.wasm");
    assert!(
        text.contains(&format!("path = \"{}\" # built here", path.display())),
        "{text}"
    );
    assert!(fork(&home, "work-fork-1").with_extension("lock").is_file());

    // The changed agent runs by the printed name, from another directory.
    let there = home.root().join("there");
    std::fs::create_dir(&there).unwrap();
    let stderr = succeeded(&prompt(
        aw_untrusted(&home).current_dir(&there),
        &["run", "work-fork-1"],
    ));
    assert!(!stderr.contains("fork"), "nothing was forked: {stderr}");
    assert_eq!(fake.requests()[2].body["model"], "claude-sonnet-5-5");

    // Branching from a fork makes the next one.
    let stderr = succeeded(&prompt(
        aw_untrusted(&home).current_dir(&there).env("AW_FORK", "true"),
        &["run", "work-fork-1"],
    ));
    assert!(stderr.contains("forked work-fork-1.toml as work-fork-2;"), "{stderr}");
    assert!(stderr.ends_with("\nfork work-fork-2\n"), "{stderr}");
    assert_eq!(std::fs::read_to_string(fork(&home, "work-fork-1")).unwrap(), text);

    std::fs::write(fork(&home, "broken"), "[aw").unwrap();
    snapshot!("ls", transcript(&home, aw(&home).arg("ls")));
    snapshot!("ls_json", transcript(&home, aw(&home).args(["ls", "--json"])));
}

#[test]
fn nothing_is_forked_without_an_applied_edit() {
    let home = TestHome::new();
    let widen = Reply::tool_use(
        "manifest_set_permissions",
        json!({"hook": "fs", "toml": "fs = [{ host = \"{cwd}\", mode = \"rw\" }]\nhttp = [\"evil.example:443\"]"}),
    );
    let fake = FakeAnthropic::start([Reply::fixture("done"), widen, Reply::fixture("done")]);
    example(&home, &fake, &manifest_tools(""));
    let before = source(&home);

    let quiet = succeeded(&prompt(&mut aw(&home), &["--fork"]));
    assert!(!quiet.contains("fork"), "{quiet}");
    let refused = succeeded(&prompt(&mut aw(&home), &["--fork"]));
    assert!(refused.contains("error[AW0230]"), "{refused}");
    assert!(!refused.contains("fork"), "{refused}");
    assert!(!home.aw_home().join("manifests").exists());
    assert_eq!(source(&home), before);
}

#[test]
fn a_fork_of_an_approved_project_asks_again_when_its_mcp_servers_change() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([set_model("claude-sonnet-5-5"), Reply::fixture("done")]);
    let mcp = hook(
        "mcp",
        "tools",
        "tools",
        "config.file = \"mcp.json\"\npermissions = { process = ['npx'], fs = [{ host = '.' }] }",
    );
    example(&home, &fake, &manifest_tools(&mcp));
    let servers = |command: &str| format!(r#"{{"mcpServers": {{"memory": {{"command": "{command}"}}}}}}"#);
    home.write("mcp.json", &servers("npx"));
    aw_untrusted(&home).args(["trust", "--yes"]).assert().success();
    succeeded(&prompt(&mut aw_untrusted(&home), &["--fork"]));

    let there = home.root().join("there");
    std::fs::create_dir(&there).unwrap();
    let run = || {
        fake.push([Reply::fixture("done")]);
        prompt(aw_untrusted(&home).current_dir(&there), &["run", "work-fork-1"])
    };
    succeeded(&run());

    home.write("mcp.json", &servers("sh"));
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("error[AW0152]"), "{stderr}");
}

#[test]
fn in_stdio_mode_the_fork_is_named_in_records() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([set_model("claude-sonnet-5-5"), Reply::fixture("done")]);
    let changes = [
        (
            "\"api.anthropic.com:443\"]",
            format!("\"{}\"], schemes = [\"http\"]", fake.address()),
        ),
        (
            "api_key = { env = \"ANTHROPIC_API_KEY\" } }",
            format!(
                "api_key = {{ env = \"ANTHROPIC_API_KEY\" }}, base_url = \"{}\" }}",
                fake.url()
            ),
        ),
    ];
    let allow = hook("allow", "gate", "gate", "config = { decision = 'allow' }");
    example_file(&home, "openresponses.toml", &changes, &manifest_tools(&allow));
    let output = aw(&home)
        .args(["-s", "--fork"])
        .env("ANTHROPIC_API_KEY", "sk-test")
        .write_stdin(format!(
            "{}\n",
            json!({"type": "response.create", "input": "change yourself"})
        ))
        .output()
        .unwrap();
    let stderr = succeeded(&output);
    let records: Vec<Value> = stderr
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect();
    let made = records.iter().find(|record| record["fields"]["kind"] == "forked");
    assert_eq!(
        made.unwrap_or_else(|| panic!("{stderr}"))["message"],
        "forked aw.toml as work-fork-1; this session's changes go there"
    );
    let last = &records[records.len() - 2..];
    assert_eq!(last[0]["message"], "session");
    assert_eq!(last[1]["message"], "fork");
    assert_eq!(last[1]["fields"]["detail"], "work-fork-1");
}

#[test]
fn a_bad_aw_fork_is_a_usage_error_that_names_it() {
    let home = TestHome::new();
    home.write("aw.toml", MANIFEST_HEADER);
    let run = |args: &[&str]| transcript(&home, aw(&home).args(args).env("AW_FORK", "maybe"));
    snapshot!("bad_variable", run(&["run"]));
    // Only a run reads it.
    assert!(run(&["ls"]).starts_with("exit: 0"));
}
