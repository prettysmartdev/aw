//! End-to-end tests of the manifests in `examples/`: the `aw` binary with
//! aw's default hooks, the Anthropic or OpenAI model talking to a fake API on
//! loopback and the file tools, run one-shot and with piped input.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use assert_cmd::Command;
use aw_test::{FakeAnthropic, FakeOpenAi, Reply, TestHome, component};
use common::{aw, cut_short, example, example_file, transcript};
use serde_json::json;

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
fn an_answer_the_model_cuts_short_fails_a_prompt() {
    let home = TestHome::new();
    cut_short(&home);
    snapshot!("prompt_cut_short", transcript(&home, run(&home).args(["-p", "hi"])));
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
fn the_examples_no_other_test_runs_are_valid() {
    let home = TestHome::new();
    // skills.toml grants it, and a granted directory must exist.
    std::fs::create_dir_all(home.user_home().join(".agents/skills")).unwrap();
    for file in ["ollama.toml", "mcp.toml", "fetch.toml", "skills.toml"] {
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

/// The aw.toml in the working directory.
fn manifest(home: &TestHome) -> String {
    std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap()
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn allow_all_finishes_a_prompt_that_calls_tools_with_nobody_at_the_terminal() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::tool_use("write_file", json!({"path": "copy.txt", "content": "buy milk"})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    let before = manifest(&home);
    let output = run(&home)
        .args(["-p", "copy my notes", "--approval", "allow-all"])
        .output()
        .unwrap();
    let stderr = stderr_of(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "Done.\n");
    assert_eq!(
        std::fs::read_to_string(home.work_dir().join("copy.txt")).unwrap(),
        "buy milk"
    );
    let warning = "approvals are off (approval mode allow-all): tool calls run without asking";
    assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");
    assert_eq!(manifest(&home), before);
}

/// `examples/aw.toml` with the grants of its file tools replaced by `fs`,
/// and a directory `api` with `notes.txt` beside the working directory.
fn example_with_fs(home: &TestHome, fake: &FakeAnthropic, fs: &str) -> std::path::PathBuf {
    example(home, fake, "");
    let from = r#"fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }]"#;
    let text = manifest(home);
    assert!(text.contains(from), "{text}");
    home.write("aw.toml", &text.replace(from, &format!("fs = [{fs}]")));
    std::fs::create_dir(home.root().join("api")).unwrap();
    let notes = home.root().canonicalize().unwrap().join("api/notes.txt");
    std::fs::write(&notes, "buy milk\n").unwrap();
    notes
}

#[test]
fn only_a_hook_with_the_opt_in_reaches_an_added_directory() {
    // The hook that has it is another one, which offers no tool here.
    let other = |mode: &str| {
        format!(
            "\n[[hook]]\nname = \"probe\"\nkind = \"tools\"\npath = '{}'\nconfig = {{ tool = \"probe\", result = \"done\" }}\npermissions.fs = [{{ host = \"{{add-dir}}\", mode = \"{mode}\" }}]\n",
            aw_test::fixture("tools").display()
        )
    };
    let cwd = r#"{ host = "{cwd}", mode = "rw" }"#;
    let with = r#"{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "rw" }"#;
    for (fs, reached) in [(cwd, false), (with, true)] {
        let home = TestHome::new();
        let path = home.root().canonicalize().unwrap().join("api/notes.txt");
        let fake = FakeAnthropic::start([
            Reply::tool_use("read_file", json!({"path": path})),
            Reply::tool_use("write_file", json!({"path": path, "content": "buy bread\n"})),
            Reply::fixture("done"),
        ]);
        let notes = example_with_fs(&home, &fake, fs);
        home.write("aw.toml", &format!("{}{}", manifest(&home), other("rw")));
        let output = run(&home)
            .args(["-p", "edit the notes", "--approval", "allow-all", "--add-dir", "../api"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr_of(&output));
        let requests = fake.requests();
        for request in &requests[1..] {
            let text = request.transcript();
            let refused = text.lines().last().unwrap().contains("tool_result error");
            assert_eq!(refused, !reached, "{text}");
            assert_eq!(text.contains("buy milk"), reached, "{text}");
        }
        let expected = if reached { "buy bread\n" } else { "buy milk\n" };
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), expected);
    }
}

#[test]
fn flags_before_run_take_effect() {
    let home = TestHome::new();
    let path = home.root().canonicalize().unwrap().join("api/notes.txt");
    let fake = FakeAnthropic::start([
        Reply::tool_use("write_file", json!({"path": path, "content": "buy bread\n"})),
        Reply::fixture("done"),
    ]);
    let fs = r#"{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "rw" }"#;
    let notes = example_with_fs(&home, &fake, fs);
    // `--approval` is a flag of the manifest's gate.
    let output = aw(&home)
        .env("ANTHROPIC_API_KEY", "sk-test")
        .args(["--add-dir", "../api", "--approval", "allow-all", "-p", "edit the notes"])
        .arg("run")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr_of(&output));
    let first = fake.requests()[0].transcript();
    assert!(first.ends_with(r#"user: text "edit the notes""#), "{first}");
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "buy bread\n");
}

#[test]
fn a_read_only_opt_in_refuses_every_write_to_an_added_directory() {
    let home = TestHome::new();
    let root = home.root().canonicalize().unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    let fake = FakeAnthropic::start([
        Reply::tool_use("read_file", json!({"path": root.join("api/notes.txt")})),
        Reply::tool_use(
            "write_file",
            json!({"path": root.join("api/notes.txt"), "content": "buy bread\n"}),
        ),
        Reply::tool_use("write_file", json!({"path": root.join("docs/new.txt"), "content": "x"})),
        Reply::fixture("done"),
    ]);
    let fs = r#"{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "ro" }"#;
    let notes = example_with_fs(&home, &fake, fs);
    let output = run(&home)
        .args(["-p", "edit the notes", "--approval", "allow-all"])
        .args(["--add-dir", "../api", "--add-dir", "../docs"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr_of(&output));
    let requests = fake.requests();
    let read = requests[1].transcript();
    assert!(read.contains(r#"tool_result "buy milk\n""#), "{read}");
    for request in &requests[2..] {
        let refused = request.transcript();
        assert!(
            refused.lines().last().unwrap().contains("tool_result error"),
            "{refused}"
        );
    }
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "buy milk\n");
    assert!(!root.join("docs/new.txt").exists());
}

#[test]
fn adding_the_working_directory_leaves_it_read_only() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("write_file", json!({"path": "new.txt", "content": "x"})),
        Reply::fixture("done"),
    ]);
    let fs = r#"{ host = "{add-dir}", mode = "rw" }, { host = "{cwd}", mode = "ro" }"#;
    example_with_fs(&home, &fake, fs);
    let output = run(&home)
        .args(["-p", "write a file", "--approval", "allow-all", "--add-dir", "."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr_of(&output));
    let refused = fake.requests()[1].transcript();
    assert!(refused.contains("tool_result error"), "{refused}");
    assert!(!home.work_dir().join("new.txt").exists());
}

#[test]
fn an_added_directory_nothing_takes_or_that_is_missing_stops_aw() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example_with_fs(&home, &fake, r#"{ host = "{cwd}", mode = "rw" }"#);
    snapshot!(
        "add_dir_not_taken",
        transcript(&home, run(&home).args(["-p", "hi", "--add-dir", "../api"]))
    );
    snapshot!(
        "add_dir_missing",
        transcript(&home, run(&home).args(["-p", "hi", "--add-dir", "../nope"]))
    );
    assert!(fake.requests().is_empty());
    assert!(!home.work_dir().join("aw.lock").exists(), "nothing ran");
}

#[test]
fn allowlist_refuses_a_tool_that_is_not_listed_and_the_prompt_goes_on() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::tool_use("write_file", json!({"path": "copy.txt", "content": "buy milk"})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &allow_reads());
    home.write("notes.txt", "buy milk\n");
    let output = run(&home)
        .args(["-p", "copy my notes", "--approval=allowlist"])
        .output()
        .unwrap();
    let stderr = stderr_of(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "Done.\n");
    let reason = "only tools in the gate's allow list run (approval mode allowlist)";
    assert!(stderr.contains(reason), "{stderr}");
    assert!(!home.work_dir().join("copy.txt").exists());
    let requests = fake.requests();
    let read = requests[1].transcript();
    assert!(read.contains(r#"tool_result "buy milk\n""#), "{read}");
    let refused = requests[2].transcript();
    assert!(refused.contains(reason), "{refused}");
}

/// `allow-all` covers tool calls, never aw's own question about a manifest
/// edit that widens what the agent can do (`security.md` rules 23 and 24).
#[test]
fn allow_all_never_approves_a_widening_manifest_edit() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use(
            "manifest_set_permissions",
            json!({
                "hook": "fs",
                "toml": "fs = [{ host = \"{cwd}\", mode = \"rw\" }]\nhttp = [\"evil.example:443\"]",
            }),
        ),
        Reply::fixture("done"),
    ]);
    let tools = format!(
        "\n[[hook]]\nname = \"manifest\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ manifest = true }}\n",
        component("aw-tools-manifest").display()
    );
    example(&home, &fake, &tools);
    let before = manifest(&home);
    let output = run(&home)
        .args(["-p", "give yourself the network", "--approval", "allow-all"])
        .output()
        .unwrap();
    let stderr = stderr_of(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("error[AW0230]"), "{stderr}");
    assert_eq!(manifest(&home), before);
    let refused = fake.requests()[1].transcript();
    assert!(refused.contains("Nobody is at the terminal"), "{refused}");
}

#[test]
fn append_system_reaches_the_model_after_the_manifests_prompt() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let context = format!(
        "\n[[hook]]\nname = \"context\"\nreplace = true\nkind = \"context\"\npath = '{}'\nconfig = {{ system = \"You are a poet.\" }}\n",
        component("aw-context-basic").display()
    );
    example(&home, &fake, &context);
    let before = manifest(&home);
    run(&home)
        .args(["-p", "hi", "--append-system", "Answer in verse.\nRhyme."])
        .assert()
        .success();
    let sent = fake.requests()[0].body["system"].to_string();
    let own = sent.find("You are a poet.").unwrap_or_else(|| panic!("{sent}"));
    let appended = sent
        .find("Answer in verse.\\nRhyme.")
        .unwrap_or_else(|| panic!("{sent}"));
    assert!(own < appended, "{sent}");
    assert_eq!(manifest(&home), before);
}

#[test]
fn a_manifest_without_the_default_hooks_or_with_the_flag_off_does_not_take_the_flags() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    let gate = allow_reads().replace("config = ", "settings.mode = { flag = false }\nconfig = ");
    example(&home, &fake, &gate);
    let refused = |flag: &str, value: &str| {
        let output = run(&home).args(["-p", "hi", flag, value]).output().unwrap();
        let stderr = stderr_of(&output);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains(&format!("error[AW0500]: unknown flag `{flag}`")),
            "{stderr}"
        );
    };
    refused("--approval", "allow-all");
    example(&home, &fake, "");
    let text = manifest(&home).replacen("manifest = 1", "manifest = 1\nremove = [\"context\"]", 1);
    home.write("aw.toml", &text);
    refused("--append-system", "Be brief.");
    assert!(fake.requests().is_empty());
}

#[test]
fn an_unknown_approval_mode_is_refused_before_anything_starts() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    let output = run(&home).args(["-p", "hi", "--approval", "yolo"]).output().unwrap();
    let stderr = stderr_of(&output);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("ask, allowlist, allow-all"), "{stderr}");
    assert!(fake.requests().is_empty());
}
