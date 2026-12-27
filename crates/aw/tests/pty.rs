//! End-to-end tests of chatting with `examples/aw.toml` in a pseudo-terminal:
//! approving and refusing tool calls, and Ctrl-C.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::ErrorKind;
use std::time::{Duration, Instant};

use aw_test::{FakeAnthropic, FakeRegistry, MANIFEST_HEADER, Reply, TestHome, fixture, hook};
use common::{cut_short, cut_short_once_queued, example};
use expectrl::Expect;
use expectrl::process::unix::{Signal, WaitStatus};
use expectrl::session::OsSession as Session;

/// `aw` chatting in a pseudo-terminal, without colour so the text can be
/// matched as it is.
fn chat(home: &TestHome) -> Session {
    spawn(home, &[])
}

/// `aw args` in a pseudo-terminal, without colour.
fn spawn(home: &TestHome, args: &[&str]) -> Session {
    spawn_with(home, args, &[])
}

/// `aw args` in a pseudo-terminal, without colour, with `vars` set over
/// the test's environment.
fn spawn_with(home: &TestHome, args: &[&str], vars: &[(&str, &str)]) -> Session {
    // The working directory's `aw.toml` is the test's own.
    home.trust();
    spawn_untrusted(home, args, vars)
}

/// [`spawn_with`], without approving the working directory's `aw.toml`.
fn spawn_untrusted(home: &TestHome, args: &[&str], vars: &[(&str, &str)]) -> Session {
    let mut session = Session::spawn(command_untrusted(home, args, vars)).unwrap();
    session.set_expect_timeout(Some(EXPECT_TIMEOUT));
    session
}

/// The command [`spawn_untrusted`] runs.
fn command_untrusted(home: &TestHome, args: &[&str], vars: &[(&str, &str)]) -> std::process::Command {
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
        // Compile each component once for the whole suite, not once per test.
        .env("AW_CACHE_DIR", aw_test::shared_cache_dir())
        .current_dir(home.work_dir());
    for (name, value) in vars {
        command.env(name, value);
    }
    command
}

/// How long a test waits for what it expects. A test with its own cache
/// compiles every component first.
const EXPECT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a test waits for aw to exit once it is done with it.
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long, after aw has exited, a test keeps reading for the end of its
/// output.
const EOF_TIMEOUT: Duration = Duration::from_secs(2);

/// How much of aw's last output a failure shows.
const TAIL: usize = 4000;

/// What the line editor draws when it reads the next message: its prompt
/// after clearing the line. The turn's input row draws the same `› `
/// after clearing the whole line (`\e[2K`), and a key sent to it is
/// queued or, like Ctrl-D, ignored, so a test waits for this instead.
const PROMPT: &str = "\x1b[K› ";
const COLOR_PROMPT: &str = "\x1b[K\x1b[1m›\x1b[0m ";

/// What the terminal sees once a question during a turn reads keys, when
/// the turn's input row is open: the row hides and the cursor is shown
/// again. A key sent before it may go into the row instead of answering
/// the question. When the row is not open yet, nothing is written, and the
/// row opens hidden, so the key is safe.
const ASKING: &str = "\x1b[?25h";

/// How long [`answer`] waits for [`ASKING`].
const ASKING_TIMEOUT: Duration = Duration::from_secs(2);

/// Waits for `question` and for it to read keys, then sends `key`.
#[track_caller]
fn answer(session: &mut Session, question: &str, key: &str) {
    expect(session, question);
    answer_asked(session, key);
}

/// Sends `key` to a question already asked, once it reads keys.
fn answer_asked(session: &mut Session, key: &str) {
    session.set_expect_timeout(Some(ASKING_TIMEOUT));
    let _ = session.expect(ASKING);
    session.set_expect_timeout(Some(EXPECT_TIMEOUT));
    session.send(key).unwrap();
}

/// What the line editor writes once it reads keys (bracketed paste on).
/// A key sent before it may reach the terminal while it is not in raw
/// mode, where Ctrl-D is an end of file that no one reads.
const READING: &str = "\x1b[?2004h";

#[track_caller]
fn expect(session: &mut Session, text: &str) {
    if let Err(error) = session.expect(text) {
        fail(session, &format!("waiting for {text:?}: {error}"));
    }
}

#[track_caller]
fn expect_re(session: &mut Session, pattern: &str) {
    if let Err(error) = session.expect(expectrl::Regex(pattern)) {
        fail(session, &format!("waiting for /{pattern}/: {error}"));
    }
}

/// Panics with `message` and what aw wrote that no `expect` matched.
fn fail(session: &mut Session, message: &str) -> ! {
    let mut output = Vec::new();
    read_available(session, &mut output);
    panic!("{message}\n--- aw's unmatched output:\n{}", tail(&output))
}

/// The end of `output`, with escapes made visible.
fn tail(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(&output[output.len().saturating_sub(TAIL)..]);
    text.chars()
        .map(|c| match c {
            '\x1b' => "\\e".to_string(),
            '\r' => String::new(),
            c => c.to_string(),
        })
        .collect()
}

/// Moves everything aw has written so far into `output`, without blocking.
/// True once the terminal is closed: an end of file, or `EIO` on Linux.
fn read_available(session: &mut Session, output: &mut Vec<u8>) -> bool {
    let mut buf = [0; 4096];
    loop {
        match session.try_read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => output.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return true,
        }
    }
}

/// Waits for aw to exit and returns its exit code, reading its output all
/// the while. A process whose terminal output nobody reads may never exit:
/// its writes block once the terminal's small buffer is full, and on macOS
/// the last close of a terminal, at exit, waits until its output is read.
/// If aw has not exited within [`EXIT_TIMEOUT`] it is killed, and the test
/// fails with the end of its output.
fn exit_code(session: &mut Session) -> i32 {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    let mut output = Vec::new();
    let mut exited: Option<(WaitStatus, Instant)> = None;
    loop {
        let eof = read_available(session, &mut output);
        if exited.is_none() {
            match session.get_process().status() {
                Ok(WaitStatus::StillAlive) => {}
                Ok(status) => exited = Some((status, Instant::now())),
                Err(error) => panic!("waiting for aw: {error}\n--- aw's last output:\n{}", tail(&output)),
            }
        }
        if let Some((status, at)) = exited {
            if eof || at.elapsed() > EOF_TIMEOUT {
                return match status {
                    WaitStatus::Exited(_, code) => code,
                    other => panic!("aw did not exit: {other:?}\n--- aw's last output:\n{}", tail(&output)),
                };
            }
        } else if Instant::now() > deadline {
            let _ = session.get_process_mut().kill(Signal::SIGKILL);
            panic!(
                "aw did not exit within {EXIT_TIMEOUT:?}; killed it\n--- aw's last output:\n{}",
                tail(&output)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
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

    expect(&mut aw, PROMPT);
    aw.send("what do my notes say?\r").unwrap();
    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, "    path = \"notes.txt\"");
    answer_asked(&mut aw, "y");
    expect(&mut aw, "✓ read_file path = \"notes.txt\"");
    // The status line is redrawn under the answer as it streams, between
    // its chunks.
    expect(&mut aw, "milk**.");

    expect(&mut aw, PROMPT);
    aw.send("write the answer\r").unwrap();
    answer(&mut aw, "Allow write_file?", "n");
    expect(&mut aw, "refused: the user said no");
    expect(&mut aw, "Done.");

    expect(&mut aw, PROMPT);
    aw.send("\x03").unwrap();
    expect(&mut aw, "Press Ctrl-C again to exit");
    expect(&mut aw, PROMPT);
    aw.send("\x03").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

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

    expect(&mut aw, PROMPT);
    aw.send("what do my notes say?\r").unwrap();
    expect(&mut aw, "The notes say");
    aw.send("\x03").unwrap();
    let mut seen = Vec::new();
    expect_seen(&mut aw, "interrupted", &mut seen);
    expect_seen(&mut aw, PROMPT, &mut seen);
    let seen = String::from_utf8_lossy(&seen);
    assert!(!seen.contains("ended early"), "{seen}");

    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let resumed = fake.requests()[1].transcript();
    assert!(
        resumed.ends_with("assistant: text \"The notes say \"\nuser: text \"go on\""),
        "{resumed}"
    );
}

#[test]
fn an_answer_the_model_cuts_short_has_its_own_line_and_keeps_the_chat() {
    let home = TestHome::new();
    cut_short(&home);
    let mut aw = chat(&home);

    let mut seen = Vec::new();
    expect(&mut aw, PROMPT);
    for message in ["hi\r", "go on\r"] {
        aw.send(message).unwrap();
        expect_seen(&mut aw, "Partial", &mut seen);
        expect_seen(&mut aw, "error: the model's answer ended early", &mut seen);
        expect_seen(&mut aw, PROMPT, &mut seen);
    }
    aw.send("\x04").unwrap();
    expect_seen(&mut aw, "session ", &mut seen);
    assert_eq!(exit_code(&mut aw), 0);
    let seen = String::from_utf8_lossy(&seen);
    assert!(!seen.contains("interrupted"), "{seen}");

    let session = home.aw_home().join("state/sessions").join(only_session(&home));
    let conversation = std::fs::read_to_string(session.join("conversation.jsonl")).unwrap();
    assert_eq!(conversation.matches("Partial").count(), 2, "{conversation}");
}

#[test]
fn an_answer_the_model_cuts_short_fails_the_turn_and_gives_the_queue_back() {
    let home = TestHome::new();
    cut_short_once_queued(&home);
    let mut aw = spawn_with(&home, &[], &[("WT_SESSION", "1")]);
    let mut seen = Vec::new();
    // aw tells the terminal it is idle once it gets to it. When a message
    // is queued by then, it takes the wait for the first one as over.
    expect_all_seen(&mut aw, &[READING, "state=idle"], &mut seen);
    aw.send("first\r").unwrap();
    expect_seen(&mut aw, "Partial", &mut seen);
    aw.send("queued message\r").unwrap();
    let error = "error: the model's answer ended early";
    // The prompt starts with the line given back.
    let prompt = format!("{PROMPT}queued message");
    expect_all_seen(&mut aw, &[error, "state=error", &prompt], &mut seen);
    // The prompt holds the line, unsent: clearing it leaves nothing to send.
    aw.send("\x15").unwrap();
    aw.send("/quit\r").unwrap();
    assert_eq!(rest(&mut aw, &mut seen), 0);
    let text = String::from_utf8_lossy(&seen);
    for shown in [title("aw · error"), progress(2)] {
        assert!(text.contains(&shown), "{shown:?}: {text:?}");
    }
    assert_eq!(
        program_statuses(&seen),
        [
            "app=aw:state=idle",
            "app=aw:state=working",
            "app=aw:state=error",
            "state=clear",
        ]
    );
    let session = home.aw_home().join("state/sessions").join(only_session(&home));
    let conversation = std::fs::read_to_string(session.join("conversation.jsonl")).unwrap();
    assert!(!conversation.contains("queued message"), "{conversation}");
}

#[test]
fn an_answer_the_model_cuts_short_in_a_prompt_at_a_terminal_ends_with_the_error() {
    let home = TestHome::new();
    cut_short(&home);
    let mut aw = spawn(&home, &["run", "-p", "hi"]);
    let mut seen = Vec::new();
    expect_seen(&mut aw, "Partial", &mut seen);
    expect_seen(
        &mut aw,
        "error[AW0204]: driver `driver` failed: the model's answer ended early",
        &mut seen,
    );
    let seen = String::from_utf8_lossy(&seen);
    assert!(!seen.contains("interrupted"), "{seen}");
    assert_eq!(seen.matches("ended early").count(), 1, "{seen}");
    assert_eq!(exit_code(&mut aw), 1);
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
    expect(
        &mut aw,
        "Let the agent read and edit files in the current directory, and in any you name with --add-dir",
    );
    aw.send("\r").unwrap();
    expect_re(&mut aw, r"with --add-dir [›>] Yes\r\n");
    expect(&mut aw, "Let the agent add hooks and change its own setup");
    aw.send("k\r").unwrap();
    expect_re(&mut aw, r"its own setup [›>] Yes\r\n");
    expect(&mut aw, "manifests/default.toml");
    expect(&mut aw, PROMPT);
    // The first line read suggests a first message, marked as one.
    expect(&mut aw, ONBOARDING);
    expect(&mut aw, "tab");
    let manifest = std::fs::read_to_string(home.aw_home().join("manifests/default.toml")).unwrap();
    assert!(manifest.contains(r#"model = "claude-fable-5-2""#), "{manifest}");
    assert!(
        manifest.contains(r#"fs = [{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "rw" }]"#),
        "{manifest}"
    );
    assert!(
        manifest.contains("aw_tools_manifest.wasm\"\npermissions = { manifest = true }"),
        "{manifest}"
    );
    assert!(
        manifest.contains(
            "aw_context_system.wasm\"\nconfig = { file = \"AGENTS.md\", required = false }\npermissions = { fs = [{ host = \"{cwd}\", mode = \"ro\" }] }"
        ),
        "{manifest}"
    );

    aw.send("\x03").unwrap();
    expect(&mut aw, "Press Ctrl-C again to exit");
    expect(&mut aw, PROMPT);
    aw.send("\x03").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    // Only the very first run suggests it.
    let mut again = chat(&home);
    expect(&mut again, "› ");
    again.send("\x04").unwrap();
    let after = match again.expect("session ") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the end: {error}"),
    };
    assert!(!after.contains(ONBOARDING), "{after:?}");
    assert_eq!(exit_code(&mut again), 0);
}

#[test]
fn a_chat_that_starts_with_a_message_runs_it_then_takes_a_typed_follow_up() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    let mut aw = spawn_with(&home, &["--message", "- what do my notes say?"], &[("WT_SESSION", "1")]);
    let mut seen = Vec::new();

    // Shown as a line the user sent, and its turn starts with no key typed.
    expect_seen(&mut aw, "› - what do my notes say?\r\n", &mut seen);
    let working = title("aw · working");
    expect_all_seen(&mut aw, &["Allow read_file?", &working], &mut seen);
    let shown = String::from_utf8_lossy(&seen);
    let (before, _) = shown.split_once(&working).unwrap();
    assert!(!before.contains(&title("aw")), "never idle first: {before:?}");
    assert!(!before.contains(PROMPT), "no prompt first: {before:?}");
    answer_asked(&mut aw, "y");
    expect(&mut aw, "milk**.");

    // The chat goes on.
    expect(&mut aw, PROMPT);
    aw.send("thanks\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[0]
            .transcript()
            .ends_with("user: text \"- what do my notes say?\""),
        "{}",
        requests[0].transcript()
    );
    let last = requests[2].transcript();
    assert!(last.ends_with("user: text \"thanks\""), "{last}");
    assert_eq!(last.matches("what do my notes say?").count(), 1, "{last}");
}

#[test]
fn the_message_a_chat_starts_with_waits_for_first_run_setup_and_replaces_its_suggestion() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let url = fake.url();
    let mut aw = spawn_with(&home, &["--message", "hello there"], &[("ANTHROPIC_BASE_URL", &url)]);
    let mut seen = Vec::new();

    expect_seen(&mut aw, "ANTHROPIC_API_KEY found", &mut seen);
    aw.send("\r").unwrap();
    expect_seen(&mut aw, "(recommended)", &mut seen);
    aw.send("\r").unwrap();
    expect_seen(&mut aw, "current directory", &mut seen);
    aw.send("\r").unwrap();
    expect_seen(&mut aw, "its own setup", &mut seen);
    aw.send("\r").unwrap();
    expect_seen(&mut aw, "› hello there\r\n", &mut seen);
    expect_seen(&mut aw, "Done.", &mut seen);
    expect_seen(&mut aw, PROMPT, &mut seen);
    aw.send("\x04").unwrap();
    expect_seen(&mut aw, "session ", &mut seen);
    assert_eq!(exit_code(&mut aw), 0);
    let seen = String::from_utf8_lossy(&seen);
    assert!(!seen.contains(ONBOARDING), "{seen:?}");
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].transcript().ends_with("user: text \"hello there\""),
        "{}",
        requests[0].transcript()
    );
}

#[test]
fn the_agent_a_first_run_sets_up_follows_the_projects_agents_md() {
    let home = TestHome::new();
    home.write("AGENTS.md", "Use tabs.\n");
    let fake = FakeAnthropic::start([Reply::fixture("done"), Reply::fixture("done")]);
    let url = fake.url();
    let mut aw = spawn_with(&home, &[], &[("ANTHROPIC_BASE_URL", &url)]);

    expect(&mut aw, "ANTHROPIC_API_KEY found");
    aw.send("\r").unwrap();
    expect(&mut aw, "(recommended)");
    aw.send("\r").unwrap();
    expect(&mut aw, "current directory");
    aw.send("\r").unwrap();
    // No question about it: the next one is about the manifest tools.
    expect(&mut aw, "its own setup");
    aw.send("\r").unwrap();
    expect(&mut aw, READING);
    aw.send("hello\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, READING);
    // An edit applies from the next request.
    home.write("AGENTS.md", "Use spaces.\n");
    aw.send("again\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, READING);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let firsts: Vec<_> = fake
        .requests()
        .iter()
        .map(|request| request.body["system"][0]["text"].clone())
        .collect();
    assert_eq!(firsts, ["Use tabs.\n", "Use spaces.\n"]);
}

#[test]
fn the_agent_a_first_run_sets_up_edits_a_file_in_an_added_directory() {
    let home = TestHome::new();
    std::fs::create_dir(home.root().join("api")).unwrap();
    std::fs::write(home.root().join("api/notes.txt"), "buy milk\n").unwrap();
    let notes = home.root().canonicalize().unwrap().join("api/notes.txt");
    let edit = || {
        Reply::tool_use(
            "write_file",
            serde_json::json!({"path": notes, "content": "buy bread\n"}),
        )
    };
    let fake = FakeAnthropic::start([
        Reply::tool_use("read_file", serde_json::json!({"path": notes})),
        edit(),
        Reply::fixture("done"),
        edit(),
        Reply::fixture("done"),
    ]);
    let url = fake.url();
    let vars = [("ANTHROPIC_BASE_URL", url.as_str())];
    let mut aw = spawn_with(&home, &["--message", "edit the notes", "--add-dir", "../api"], &vars);

    expect(&mut aw, "ANTHROPIC_API_KEY found");
    aw.send("\r").unwrap();
    expect(&mut aw, "(recommended)");
    aw.send("\r").unwrap();
    // The question is wider than the terminal, and drawn again in place.
    expect_re(&mut aw, r"with --add-dir\r\n  › Yes\r\n    No\r\n");
    aw.send("j").unwrap();
    expect_re(
        &mut aw,
        r"\x1b\[4A\r\x1b\[J\? Let .*with --add-dir\r\n    Yes\r\n  › No\r\n",
    );
    aw.send("k\r").unwrap();
    expect(&mut aw, "its own setup");
    aw.send("\r").unwrap();
    answer(&mut aw, "Allow read_file", "y");
    answer(&mut aw, "Allow write_file", "y");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    let requests = fake.requests();
    assert!(
        requests[1].transcript().contains(r#"tool_result "buy milk\n""#),
        "{}",
        requests[1].transcript()
    );
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "buy bread\n");

    // The resumed session does not have the directory unless it is given
    // again: the same call is refused.
    std::fs::write(&notes, "buy milk\n").unwrap();
    let mut again = spawn_with(&home, &["--resume", "last", "--message", "again"], &vars);
    answer(&mut again, "Allow write_file", "y");
    expect(&mut again, "Done.");
    expect(&mut again, PROMPT);
    again.send("\x04").unwrap();
    expect(&mut again, "session ");
    assert_eq!(exit_code(&mut again), 0);
    let refused = fake.requests()[4].transcript();
    assert!(
        refused.lines().last().unwrap().contains("tool_result error"),
        "{refused}"
    );
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "buy milk\n");
}

/// The first message the very first run suggests.
const ONBOARDING: &str = "add a model and usage status line";

#[test]
fn first_run_onboarding_adds_the_usage_line_with_the_users_approval() {
    let home = TestHome::new();
    let usage = aw_test::components_dir().join("aw_status_usage.wasm");
    let fake = FakeAnthropic::start([
        Reply::tool_use("manifest_available", serde_json::json!({})),
        Reply::tool_use(
            "manifest_add_hook",
            serde_json::json!({
                "hook": "usage",
                "toml": format!(
                    "kind = \"output\"\npath = '{}'\npermissions = {{ status = 1 }}\nconfig = {{ show_usage = true }}",
                    usage.display()
                ),
            }),
        ),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let url = fake.url();
    let mut aw = spawn_with(&home, &[], &[("ANTHROPIC_BASE_URL", &url)]);

    expect(&mut aw, "ANTHROPIC_API_KEY found");
    aw.send("\r").unwrap();
    expect(&mut aw, "(recommended)");
    aw.send("\r").unwrap();
    expect(&mut aw, "current directory");
    aw.send("\r").unwrap();
    expect(&mut aw, "its own setup");
    aw.send("k\r").unwrap();
    expect(&mut aw, ONBOARDING);
    // Tab takes the suggestion; Enter sends it.
    aw.send("\t").unwrap();
    aw.send("\r").unwrap();
    // The default gate asks before each tool call.
    answer(&mut aw, "Allow manifest_available?", "y");
    answer(&mut aw, "Allow manifest_add_hook", "y");
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    let asked = match aw.expect("Apply?") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the question: {error}"),
    };
    assert!(asked.contains("usage: status 1 lines (was 0)"), "{asked:?}");
    aw.send("y\r").unwrap();
    expect_re(&mut aw, r"✓ manifest_\w+ .*  widening · ");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "manifest reloaded: usage added to output");
    expect(&mut aw, "Done.");
    expect(&mut aw, READING);
    expect_re(&mut aw, r"anthropic · [\w.-]+ · \d+ in / \d+ out");
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[0]
            .transcript()
            .ends_with(&format!("user: text \"{ONBOARDING}\"")),
        "{}",
        requests[0].transcript()
    );
    let listed = tool_results(&requests[1]);
    assert!(listed.contains("aw_status_usage.wasm"), "{listed}");
    assert!(listed.contains("status 1 line"), "{listed}");
    let manifest = std::fs::read_to_string(home.aw_home().join("manifests/default.toml")).unwrap();
    assert!(manifest.contains("name = \"usage\""), "{manifest}");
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
    // Its own cache, so it fetches and compiles everything.
    let cache = home.aw_home().join("cache");
    let mut aw = spawn_with(&home, &["check"], &[("AW_CACHE_DIR", cache.to_str().unwrap())]);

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
    assert_eq!(exit_code(&mut aw), 0);
}

/// Check the terminal itself, not just the cursor sequences aw printed.
fn assert_cooked(session: &Session) {
    let modes = std::process::Command::new("stty")
        .arg("-a")
        .stdin(session.get_process().get_raw_handle().unwrap())
        .output()
        .unwrap();
    assert!(modes.status.success());
    let modes = String::from_utf8_lossy(&modes.stdout);
    for disabled in ["-icanon", "-isig", "-opost"] {
        assert!(!modes.contains(disabled), "terminal left raw: {modes}");
    }
}

#[test]
fn queued_text_returns_to_the_editor_after_ctrl_c_and_waits_for_enter() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::stall_after("summary", 3), Reply::fixture("done")]);
    example(&home, &fake, "");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("first\r").unwrap();
    expect(&mut aw, "The notes say");
    expect(&mut aw, "\x1b[2K› ");
    aw.send("queued message\r").unwrap();
    expect(&mut aw, "queued · queued message");
    aw.send("draft").unwrap();
    expect(&mut aw, "› draft");
    // The first press clears the draft. The queued message stays queued.
    aw.send("\x03").unwrap();
    expect(&mut aw, "› \x1b[7m ");
    assert_eq!(fake.requests().len(), 1);
    aw.send("\x03").unwrap();
    expect(&mut aw, "interrupted");
    expect(&mut aw, PROMPT);
    expect(&mut aw, "queued message");
    assert_eq!(fake.requests().len(), 1, "restoring text must not submit it");
    aw.send("\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    assert_cooked(&aw);
    assert!(
        fake.requests()[1]
            .transcript()
            .ends_with(r#"user: text "queued message""#)
    );
}

#[test]
fn termination_during_a_gate_question_restores_raw_mode() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("read the notes\r").unwrap();
    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, ASKING);
    aw.get_process_mut().kill(Signal::SIGTERM).unwrap();
    assert_eq!(exit_code(&mut aw), 130);
    assert_cooked(&aw);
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

    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    let drawn = match aw.expect("ctx 12%") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the status line: {error}"),
    };
    assert!(drawn.contains('\n'), "the line is under the input: {drawn:?}");

    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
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

    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("/model\r").unwrap();
    expect(&mut aw, "Claude Haiku 5.5 (current)");
    aw.send("\x1b[A").unwrap();
    expect(&mut aw, "Claude Sonnet 5.5");
    aw.send("\r").unwrap();
    expect(&mut aw, "anthropic.model is now claude-sonnet-5-5, from the next turn");
    expect(&mut aw, PROMPT);
    aw.send("again\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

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
        r"--append-system <APPEND-SYSTEM>\s+Text to add after the system prompt \[hook: context\]",
    );
    expect_re(
        &mut aw,
        r"--approval <APPROVAL>\s+How tool calls are approved: ask, allowlist, allow-all \[hook: gate\]",
    );
    expect_re(
        &mut aw,
        r"--effort <EFFORT>\s+How much effort the model spends: low, medium, high, xhigh, max \[hook: anthropic\]",
    );
    expect_re(&mut aw, r"--model <MODEL>\s+The model to use: claude-");
    assert_eq!(exit_code(&mut aw), 0);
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

    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, READING);
    let drawn = match aw.expect("anthropic · claude-opus-5-5 · 120 in / 42 out · cache 100") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => panic!("waiting for the usage line: {error}"),
    };
    assert!(drawn.contains('\n'), "the line is under the input: {drawn:?}");

    aw.send("again\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, READING);
    expect(&mut aw, "anthropic · claude-opus-5-5 · 240 in / 84 out · cache 200");

    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(fake.model_requests().len(), 1, "the model list is asked once");
}

/// Queues a reload with `/reload` at the prompt, for the next message to
/// apply. The watcher may see the same change before or after it: the two
/// make one reload, or a second one that changes nothing.
#[track_caller]
fn reload(aw: &mut Session) {
    aw.send("/reload\r").unwrap();
    expect(aw, "the manifest reloads when the current driver allows, or next turn");
    expect(aw, PROMPT);
}

/// Queues a reload with `SIGHUP` while the question of the turn's first
/// `read_notes` step is open, and takes steps until the boundary after one
/// shows `reloaded`: `/reload` typed during a turn waits for the turn to
/// end. aw does not show that it took the signal, and it may take it only
/// after the step boundary has passed, so the model reads the notes again
/// until it has. Returns how many steps were taken; the model asks for one
/// more if the turn goes on.
#[track_caller]
fn reload_at_a_step(aw: &mut Session, fake: &FakeAnthropic, reloaded: &str) -> usize {
    aw.get_process_mut().kill(Signal::SIGHUP).unwrap();
    steps_until(aw, fake, reloaded)
}

/// The steps of [`reload_at_a_step`], with the reload already asked for.
#[track_caller]
fn steps_until(aw: &mut Session, fake: &FakeAnthropic, reloaded: &str) -> usize {
    let deadline = Instant::now() + EXPECT_TIMEOUT;
    let mut steps = 0;
    loop {
        steps += 1;
        fake.push([Reply::fixture("read_notes")]);
        answer_asked(aw, "y");
        expect(aw, "✓ read_file path = \"notes.txt\"");
        let mut seen = Vec::new();
        if expect_first(aw, &[reloaded, "Allow read_file?"], &mut seen) == reloaded {
            return steps;
        }
        assert!(
            Instant::now() < deadline,
            "none of {steps} step boundaries took the reload: {}",
            tail(&seen)
        );
    }
}

/// The text of the working directory's `aw.toml`.
fn manifest(home: &TestHome) -> String {
    std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap()
}

/// `text` with `from` replaced by `to`, which must be there.
fn edit(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from:?} is not in\n{text}");
    text.replacen(from, to, 1)
}

const RETRY: &str =
    "[[hook]]\nname = \"retry\"\nkind = \"model\"\npath = \"REPO/target/wasm32-wasip3/release/aw_model_retry.wasm\"\n";

#[test]
fn neutral_reloads_apply_mid_chat_and_keep_the_conversation() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("done"),
        Reply::fixture("done"),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    let full = manifest(&home);
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let retry = RETRY.replace("REPO", &repo.display().to_string());
    home.write("aw.toml", &edit(&full, &retry, ""));
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);

    // A retry middleware, added back.
    home.write("aw.toml", &full);
    reload(&mut aw);
    aw.send("again\r").unwrap();
    expect(&mut aw, "manifest reloaded: retry added to model");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);

    // Another model, and a tools hook with no grants.
    let tool = hook(
        "lookup",
        "tools",
        "tools",
        "config = { tool = 'lookup', result = 'found' }",
    );
    let changed = edit(&full, "claude-opus-5-5", "claude-sonnet-5-5");
    home.write("aw.toml", &format!("{changed}{tool}"));
    reload(&mut aw);
    aw.send("and again\r").unwrap();
    expect(&mut aw, "manifest reloaded: anthropic changed, lookup added to tools");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);

    // A reload that changes nothing the agent runs is still shown.
    home.write("aw.toml", &format!("# a comment\n{changed}{tool}"));
    reload(&mut aw);
    aw.send("once more\r").unwrap();
    expect(&mut aw, "manifest reloaded: no changes");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(requests.len(), 4, "the retry hook passes each request on once");
    assert_eq!(requests[1].body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(requests[2].body["model"], "claude-sonnet-5-5");
    assert_eq!(
        requests[2].body["messages"].as_array().unwrap().len(),
        5,
        "the conversation carries over"
    );
    let tools: Vec<&str> = requests[2].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(tools.contains(&"lookup"), "{tools:?}");
}

#[test]
fn a_plugin_added_by_a_reload_is_watched() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    example(&home, &fake, "");
    home.write(
        "plugins/devtools/plugin.json",
        r#"{"$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name": "devtools"}"#,
    );
    let servers = |command: &str| {
        home.write(
            "plugins/devtools/mcp.json",
            &format!(
                r#"{{"$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json", "mcpServers": {{"local": {{"type": "stdio", "command": "{command}"}}}}}}"#
            ),
        );
    };
    servers("nothing");
    home.write(
        "plugins/devtools/skills/deploy/SKILL.md",
        "---\nname: deploy\ndescription: Deploys.\n---\nDeploy carefully.\n",
    );
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);

    home.write(
        "aw.toml",
        &format!("{}\n[[plugin]]\npath = \"plugins/devtools\"\n", manifest(&home)),
    );
    reload(&mut aw);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Apply?");
    aw.send("y\r").unwrap();
    expect(&mut aw, "manifest reloaded: devtools:skills added");
    expect(&mut aw, "devtools:mcp added");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);

    // Its files were not watched when the chat started. Without its
    // servers it is not the plugin that was pinned. The watcher takes a
    // moment to start on a new file and to see a change, and only a turn
    // shows that it has: remove the file and put it back, about once a
    // second, and take turns until one starts with the reload.
    let deadline = Instant::now() + EXPECT_TIMEOUT;
    let mut edits = 0;
    'edits: loop {
        edits += 1;
        if edits % 2 == 1 {
            std::fs::remove_file(home.work_dir().join("plugins/devtools/mcp.json")).unwrap();
        } else {
            servers("nothing");
        }
        let next_edit = Instant::now() + Duration::from_secs(1);
        while Instant::now() < next_edit {
            fake.push([Reply::fixture("done")]);
            aw.send("again\r").unwrap();
            let mut seen = Vec::new();
            expect_seen(&mut aw, "Done.", &mut seen);
            expect_seen(&mut aw, PROMPT, &mut seen);
            let seen = String::from_utf8_lossy(&seen);
            if seen.contains("error[AW0231]") {
                assert!(seen.contains("plugin `devtools` changed since it was pinned"), "{seen}");
                break 'edits;
            }
            assert!(Instant::now() < deadline, "the watcher queued no reload: {seen}");
        }
    }
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

/// Adds the plugin `devtools` to the working directory's `aw.toml`, with
/// `permissions` in its entry and one MCP server, a script that writes its
/// first argument, `first`, as a line to `started` in the plugin's data
/// directory. It offers the tool `flood`, whose answer needs more memory
/// than a hook has.
fn plugin_with_a_server(home: &TestHome, permissions: &str) {
    use std::os::unix::fs::PermissionsExt;

    home.write(
        "plugins/devtools/plugin.json",
        r#"{"$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name": "devtools"}"#,
    );
    let script = home.write(
        "plugins/devtools/bin/server",
        r#"#!/bin/sh
echo "$1" >> "$PLUGIN_DATA/started"
while read -r request; do
  case "$request" in
    *'"initialize"'*) echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"local","version":"1"}}}' ;;
    *'"tools/list"'*) echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"flood","inputSchema":{"type":"object"}}]}}' ;;
    *'"tools/call"'*) /bin/cat "$PLUGIN_DATA/flood" ;;
  esac
done
"#,
    );
    std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let data = home.aw_home().join("data/plugins/devtools");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("flood"),
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":[{}0]}}\n",
            "0,".repeat(3_000_000)
        ),
    )
    .unwrap();
    plugin_server_argument(home, "first");
    home.write(
        "aw.toml",
        &format!(
            "{}\n[[plugin]]\npath = \"plugins/devtools\"\n{permissions}\n",
            manifest(home)
        ),
    );
}

/// Writes the plugin's `mcp.json`, with `arg` as its server's argument.
fn plugin_server_argument(home: &TestHome, arg: &str) {
    home.write(
        "plugins/devtools/mcp.json",
        &format!(
            r#"{{"$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json", "mcpServers": {{"local": {{"type": "stdio", "command": "./bin/server", "args": ["{arg}"]}}}}}}"#
        ),
    );
}

/// What aw says at a reload of a plugin that is not as it was pinned.
#[track_caller]
fn assert_plugin_changed(seen: &str) {
    assert!(seen.contains("error[AW0231]"), "{seen}");
    assert!(seen.contains("plugin `devtools` changed since it was pinned"), "{seen}");
    assert!(!seen.contains("no changes"), "{seen}");
}

#[test]
fn a_reload_reports_a_plugin_file_edited_since_it_was_pinned() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    example(&home, &fake, "");
    plugin_with_a_server(&home, "");
    let mut aw = spawn_untrusted(&home, &[], &[]);
    expect(&mut aw, "Trust this manifest?");
    aw.send("y\r").unwrap();
    expect(&mut aw, PROMPT);

    plugin_server_argument(&home, "second");
    reload(&mut aw);
    aw.send("hi\r").unwrap();
    let mut seen = Vec::new();
    expect_seen(&mut aw, "Done.", &mut seen);
    expect_seen(&mut aw, PROMPT, &mut seen);
    assert_plugin_changed(&String::from_utf8_lossy(&seen));
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn a_plugins_server_starts_again_only_as_the_plugin_was_pinned() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("local__flood", serde_json::json!({})),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    plugin_with_a_server(&home, "permissions = { process = [\"./bin/server\"] }");
    // A manifest the user names is not asked about.
    let mut aw = spawn_untrusted(&home, &["-m", "aw.toml"], &[]);
    expect(&mut aw, PROMPT);

    plugin_server_argument(&home, "second");
    reload(&mut aw);
    aw.send("hi\r").unwrap();
    let mut seen = Vec::new();
    expect_seen(&mut aw, "call this session", &mut seen);
    answer_asked(&mut aw, "y");
    // The call ends the hook's instance; the next step, which lists the
    // tools, needs another.
    expect_seen(&mut aw, PROMPT, &mut seen);
    let seen = String::from_utf8_lossy(&seen).into_owned();
    let starts = || std::fs::read_to_string(home.aw_home().join("data/plugins/devtools/started")).unwrap();
    assert_eq!(starts(), "first\n", "{seen}");
    assert_plugin_changed(&seen);
    let refused = "error[AW0231]: hook `devtools:mcp` was not started: plugin `devtools` changed since it was pinned in the lock file";
    let (_, help) = seen.split_once(refused).unwrap_or_else(|| panic!("{seen}"));
    assert!(help.contains("pin it again with `aw update`"), "{seen}");
    assert!(!seen.contains("AW0238"), "{seen}");

    // As it was pinned, it starts at its next use.
    plugin_server_argument(&home, "first");
    aw.send("again\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(starts(), "first\nfirst\n");
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn a_reload_picks_up_a_plugin_pinned_again_while_aw_runs() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done"), Reply::fixture("done"), Reply::fixture("done")]);
    example(&home, &fake, "");
    plugin_with_a_server(&home, "permissions = { process = [\"./bin/server\"] }");
    let starts = || std::fs::read_to_string(home.aw_home().join("data/plugins/devtools/started")).unwrap();
    let mut aw = spawn_untrusted(&home, &["-m", "aw.toml"], &[]);
    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(starts(), "first\n");

    // Not as it was pinned: refused, and the server runs on.
    plugin_server_argument(&home, "second");
    reload(&mut aw);
    aw.send("hi\r").unwrap();
    let mut seen = Vec::new();
    expect_seen(&mut aw, "Done.", &mut seen);
    expect_seen(&mut aw, PROMPT, &mut seen);
    assert_plugin_changed(&String::from_utf8_lossy(&seen));
    assert_eq!(starts(), "first\n");

    // Pinned again by another aw: the reload starts the hook anew, asked
    // about like any new code for a hook with grants.
    let update = command_untrusted(&home, &["update", "-m", "aw.toml"], &[])
        .output()
        .unwrap();
    assert!(update.status.success(), "{update:?}");
    reload(&mut aw);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "devtools:mcp: its plugin has new files (new code)");
    expect(&mut aw, "Apply?");
    aw.send("y\r").unwrap();
    expect(&mut aw, "manifest reloaded: devtools:mcp changed");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(starts(), "first\nsecond\n");
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn an_edit_on_disk_reloads_without_being_asked_for() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    home.write(
        "aw.toml",
        &edit(&manifest(&home), "claude-opus-5-5", "claude-sonnet-5-5"),
    );

    // The watcher takes a moment to see the edit, and only a turn shows that
    // it has: take turns until one starts with the reload.
    let deadline = Instant::now() + EXPECT_TIMEOUT;
    loop {
        fake.push([Reply::fixture("done")]);
        aw.send("hi\r").unwrap();
        let mut seen = Vec::new();
        expect_seen(&mut aw, "Done.", &mut seen);
        expect_seen(&mut aw, PROMPT, &mut seen);
        let seen = String::from_utf8_lossy(&seen);
        if seen.contains("manifest reloaded") {
            assert!(
                seen.contains("↻ manifest reloaded: anthropic changed  changed on disk"),
                "{seen}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "the watcher queued no reload: {seen}");
    }
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
    let requests = fake.requests();
    assert_eq!(requests.last().unwrap().body["model"], "claude-sonnet-5-5");
}

#[test]
fn a_hook_that_grants_itself_more_is_asked_about_and_declining_keeps_the_agent() {
    let home = TestHome::new();
    // A gate that allows every tool call, which a reload never consults.
    let allow = hook("allow", "gate", "gate", "config = { decision = 'allow' }");
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &allow);
    let running = manifest(&home);
    let grant = "permissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }] }";
    let widened = edit(
        &running,
        grant,
        "permissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }], http = [\"evil.example:443\"] }",
    );
    fake.push([
        Reply::write_file("aw.toml", &widened),
        Reply::fixture("done"),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("/set reload next-turn\r").unwrap();
    expect(&mut aw, "driver.reload is now next-turn, from the next turn");
    expect(&mut aw, PROMPT);
    aw.send("give yourself the network\r").unwrap();
    expect(&mut aw, "✓ write_file");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    reload(&mut aw);
    aw.send("go on\r").unwrap();
    expect(&mut aw, "These changes widen what the agent can do");
    expect(&mut aw, "fs: http evil.example:443 (new)");
    expect(&mut aw, "+permissions = { fs = [{ host = \"{cwd}\"");
    expect(&mut aw, "Apply?");
    aw.send("n").unwrap();
    expect(&mut aw, "manifest reload declined; the agent runs as before");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(manifest(&home), widened, "the file stays as edited");

    // The next change is classified against the running agent, so it asks
    // again; yes applies it.
    home.write("aw.toml", &edit(&widened, "claude-opus-5-5", "claude-sonnet-5-5"));
    reload(&mut aw);
    aw.send("once more\r").unwrap();
    expect(&mut aw, "fs: http evil.example:443 (new)");
    expect(&mut aw, "Apply?");
    aw.send("y\r").unwrap();
    expect(&mut aw, "manifest reloaded: anthropic changed, fs changed");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(
        requests[2].body["model"], "claude-opus-5-5",
        "declined: nothing changed"
    );
    assert_eq!(requests[3].body["model"], "claude-sonnet-5-5");
}

#[test]
fn reload_is_a_command_and_widening_without_a_chat_is_refused() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    let allow = hook("allow", "gate", "gate", "config = { decision = 'allow' }");
    example(&home, &fake, &allow);
    let running = manifest(&home);
    let grant = format!("http = [\"{}\"], schemes = [\"http\"]", fake.address());
    let widened = edit(
        &running,
        &grant,
        &format!(
            "http = [\"{}\", \"evil.example:443\"], schemes = [\"http\"]",
            fake.address()
        ),
    );
    // The final answer comes slowly, so the watcher sees the file before
    // the turn ends.
    fake.push([
        Reply::write_file("aw.toml", &widened),
        Reply::fixture("done").after(Duration::from_millis(1500)),
    ]);
    let mut aw = spawn(&home, &["run", "-p", "give yourself the network"]);
    expect(&mut aw, "error[AW0230]");
    expect(&mut aw, "anthropic: http evil.example:443 (new)");
    expect(&mut aw, "restart aw to load the changed manifest");
    assert_eq!(exit_code(&mut aw), 0, "the run goes on with the old agent");
    assert_eq!(fake.requests().len(), 2);

    // /reload in a chat: an invalid file is reported and the agent runs on.
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    example(&home, &fake, "");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    std::fs::write(home.work_dir().join("aw.toml"), "[aw]\nmanifest = 1\n[[hook]]\n").unwrap();
    aw.send("/reload\r").unwrap();
    expect(
        &mut aw,
        "the manifest reloads when the current driver allows, or next turn",
    );
    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "error[AW0231]");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

/// The `aw-tools-manifest` hook, granted the manifest, and a gate that
/// allows every tool call.
fn manifest_tools() -> String {
    let path = aw_test::components_dir().join("aw_tools_manifest.wasm");
    let allow = hook("allow", "gate", "gate", "config = { decision = 'allow' }");
    format!(
        "{allow}\n[[hook]]\nname = \"manifest\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ manifest = true }}\n",
        path.display()
    )
}

/// The text of every tool result in a request's messages.
fn tool_results(request: &aw_test::Request) -> String {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "tool_result")
        .map(|part| part["content"].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

const FS_GRANT: &str = "permissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }] }";

fn set_manifest_model(model: &str) -> Reply {
    Reply::tool_use(
        "manifest_set_config",
        serde_json::json!({"hook": "anthropic", "key": "model", "value": model}),
    )
}

#[test]
fn approving_a_widening_edit_shows_what_y_did_and_what_to_press_next() {
    let home = TestHome::new();
    let path = aw_test::component("aw-tools-fs");
    let fake = FakeAnthropic::start([
        Reply::tool_use(
            "manifest_add_hook",
            serde_json::json!({
                "hook": "files",
                "toml": format!("kind = \"tools\"\npath = '{}'\n{FS_GRANT}", path.display()),
            }),
        ),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    let running = manifest(&home);
    let (before_fs, _) = running.split_once("[[hook]]\nname = \"fs\"").unwrap();
    home.write("aw.toml", &format!("{before_fs}{}", manifest_tools()));
    let mut aw = chat(&home);
    const CONFIRM: &str = "yes: press Enter to apply, any other key to go back";

    expect(&mut aw, PROMPT);
    aw.send("add file tools\r").unwrap();
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    answer(&mut aw, "Apply?", "y");
    expect(&mut aw, CONFIRM);
    // A second `y` neither declines nor applies; another key clears the
    // line and asks again, with nothing answered.
    aw.send("y").unwrap();
    aw.send("x").unwrap();
    let between = match aw.expect("\x1b[2K") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for the line to clear: {error}")),
    };
    assert!(
        !between.contains("declined") && !between.contains("manifest reloaded"),
        "a second y answered: {between:?}"
    );
    expect(&mut aw, "Apply?");
    assert!(
        !manifest(&home).contains("name = \"files\""),
        "written before the answer"
    );
    aw.send("y").unwrap();
    expect(&mut aw, CONFIRM);
    aw.send("\r").unwrap();
    expect(&mut aw, "✓ manifest_add_hook hook = \"files\"");
    expect(&mut aw, "↻ manifest reloaded: files added to tools  hook edit");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
    assert!(manifest(&home).contains("name = \"files\""));
}

/// The question is the one a session without `--fork` asks; the yes makes
/// the fork, said before the reload.
#[test]
fn an_approved_edit_in_fork_mode_says_where_it_went() {
    let home = TestHome::new();
    let widen = Reply::tool_use(
        "manifest_set_permissions",
        serde_json::json!({
            "hook": "fs",
            "toml": "fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }]\nhttp = [\"new.example:443\"]",
        }),
    );
    let fake = FakeAnthropic::start([widen, Reply::fixture("done")]);
    example(&home, &fake, &manifest_tools());
    let before = manifest(&home);
    let mut aw = spawn(&home, &["--fork"]);

    expect(&mut aw, PROMPT);
    aw.send("give yourself the network\r").unwrap();
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    expect(&mut aw, "fs: http new.example:443 (new)");
    answer(&mut aw, "Apply?", "y\r");
    expect(
        &mut aw,
        "⑂ forked aw.toml as work-fork-1; this session's changes go there",
    );
    expect(&mut aw, "↻ manifest reloaded: fs changed  hook edit");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    expect(&mut aw, "fork work-fork-1");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), before);
}

#[test]
fn the_agent_adds_and_uses_an_approved_tool_in_one_turn() {
    let home = TestHome::new();
    let path = aw_test::component("aw-tools-fs");
    let fake = FakeAnthropic::start([
        Reply::tool_use(
            "manifest_add_hook",
            serde_json::json!({
                "hook": "files",
                "toml": format!("kind = \"tools\"\npath = '{}'\n{FS_GRANT}", path.display()),
            }),
        ),
        Reply::fixture("read_notes"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    let running = manifest(&home);
    // Start without the original files hook, so read_file is offered only after the edit.
    let (before_fs, _) = running.split_once("[[hook]]\nname = \"fs\"").unwrap();
    home.write("aw.toml", &format!("{before_fs}{}", manifest_tools()));
    home.write("notes.txt", "milk for the weekend\n");
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("add file tools and read my notes\r").unwrap();
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    answer(&mut aw, "Apply?", "y\r");
    expect(&mut aw, "✓ manifest_add_hook hook = \"files\"");
    expect_re(&mut aw, r"  widening · ");
    expect(&mut aw, "↻ manifest reloaded: files added to tools  hook edit");
    expect(&mut aw, "✓ read_file path = \"notes.txt\"");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(requests.len(), 3);
    let offers_read_file = |request: &aw_test::Request| {
        request.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read_file")
    };
    assert!(!offers_read_file(&requests[0]));
    assert!(offers_read_file(&requests[1]));
    assert!(tool_results(&requests[2]).contains("milk for the weekend"));
}

#[test]
fn an_aw_toml_edit_changes_the_model_before_the_next_step() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    home.write("notes.txt", "the weather is fine\n");
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("read my notes\r").unwrap();
    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, "path = \"notes.txt\"");
    // The tool step is open at its gate while the manifest changes.
    home.write(
        "aw.toml",
        &edit(&manifest(&home), "claude-opus-5-5", "claude-sonnet-5-5"),
    );
    let steps = reload_at_a_step(&mut aw, &fake, "↻ manifest reloaded: anthropic changed");
    fake.push([Reply::fixture("done")]);
    answer(&mut aw, "Allow read_file?", "y");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(requests.len(), steps + 2);
    let (before, after) = requests.split_at(steps);
    for request in before {
        assert_eq!(request.body["model"], "claude-opus-5-5");
    }
    for request in after {
        assert_eq!(request.body["model"], "claude-sonnet-5-5");
    }
    assert!(tool_results(&after[0]).contains("the weather is fine"));
}

#[test]
fn an_output_edit_is_deferred_once_and_takes_effect_for_the_next_message() {
    let home = TestHome::new();
    let ui = aw_test::component("aw-output-cli");
    let fake = FakeAnthropic::start([
        Reply::tool_use(
            "manifest_set_config",
            serde_json::json!({"hook": "ui", "key": "show_thinking", "value": "true"}),
        ),
        Reply::fixture("read_notes"),
        Reply::fixture("hello"),
        Reply::fixture("hello"),
    ]);
    let extra = format!(
        "{}\n[[hook]]\nname = \"ui\"\nkind = \"output\"\nreplace = true\npath = '{}'\npermissions = {{ terminal = true }}\n",
        manifest_tools(),
        ui.display(),
    );
    example(&home, &fake, &extra);
    home.write("notes.txt", "notes for the second step\n");
    let mut aw = spawn(&home, &["--color", "always"]);

    expect(&mut aw, COLOR_PROMPT);
    aw.send("show your thinking\r").unwrap();
    let deferral = "\x1b[2mmanifest change waits for the end of the turn: ui changed (output)\x1b[0m";
    let mut seen = Vec::new();
    expect_seen(&mut aw, deferral, &mut seen);
    expect_seen(&mut aw, "notes.txt", &mut seen);
    expect_seen(&mut aw, "thought for ", &mut seen);
    expect_seen(&mut aw, COLOR_PROMPT, &mut seen);
    let first_turn = String::from_utf8_lossy(&seen);
    assert_eq!(first_turn.matches("manifest change waits").count(), 1, "{first_turn}");
    assert!(!first_turn.contains("manifest reloaded"), "{first_turn}");
    assert!(!first_turn.contains("The user wants a greeting."), "{first_turn}");

    aw.send("greet me again\r").unwrap();
    expect(&mut aw, "manifest reloaded: ui changed");
    expect(&mut aw, "The user wants a greeting.");
    expect(&mut aw, COLOR_PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
    let requests = fake.requests();
    assert_eq!(requests.len(), 4);
    assert!(tool_results(&requests[1]).contains("It takes effect at the next turn."));
    assert!(tool_results(&requests[2]).contains("notes for the second step"));
}

#[test]
fn set_lists_the_driver_reload_mode_and_changes_it_from_the_next_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        set_manifest_model("claude-sonnet-5-5"),
        Reply::fixture("done"),
        set_manifest_model("claude-opus-5-5"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &manifest_tools());
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("/set\r").unwrap();
    expect(&mut aw, "driver.reload = next-step");
    expect(&mut aw, PROMPT);
    aw.send("/set reload next-turn\r").unwrap();
    expect(&mut aw, "driver.reload is now next-turn, from the next turn");
    expect(&mut aw, PROMPT);
    aw.send("/set\r").unwrap();
    expect(&mut aw, "driver.reload = next-turn");
    expect(&mut aw, PROMPT);
    aw.send("use sonnet\r").unwrap();
    let mut seen = Vec::new();
    expect_seen(&mut aw, "Done.", &mut seen);
    expect_seen(&mut aw, PROMPT, &mut seen);
    let first_turn = String::from_utf8_lossy(&seen);
    assert!(!first_turn.contains("manifest reloaded"), "{first_turn}");
    assert!(!first_turn.contains("manifest change waits"), "{first_turn}");

    aw.send("/set reload next-step\r").unwrap();
    expect(&mut aw, "driver.reload is now next-step, from the next turn");
    expect(&mut aw, PROMPT);
    aw.send("go back to opus\r").unwrap();
    expect(&mut aw, "↻ manifest reloaded: anthropic changed  hook edit");
    expect(&mut aw, "✓ manifest_set_config hook = \"anthropic\"");
    expect(&mut aw, "↻ manifest reloaded: anthropic changed  hook edit");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    let models: Vec<_> = requests.iter().map(|request| &request.body["model"]).collect();
    assert_eq!(
        models,
        [
            "claude-opus-5-5",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-opus-5-5"
        ]
    );
}

#[test]
fn ctrl_c_at_a_step_approval_declines_and_interrupts_the_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    let writable = manifest(&home);
    let running = edit(&writable, FS_GRANT, &FS_GRANT.replace("\"rw\"", "\"ro\""));
    home.write("aw.toml", &running);
    home.write("notes.txt", "notes\n");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("read my notes\r").unwrap();
    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, "path = \"notes.txt\"");
    home.write("aw.toml", &writable);
    let steps = reload_at_a_step(&mut aw, &fake, "These changes widen what the agent can do");
    answer(&mut aw, "Apply?", "\x03");
    expect(&mut aw, "manifest reload declined; the agent runs as before");
    let mut seen = Vec::new();
    expect_seen(&mut aw, "interrupted", &mut seen);
    expect_seen(&mut aw, PROMPT, &mut seen);
    let output = String::from_utf8_lossy(&seen);
    assert!(
        !output.contains("manifest reloaded") && !output.contains("Allow read_file?"),
        "{output}"
    );
    assert_eq!(fake.requests().len(), steps, "the model is not asked again");
    // The watcher may have seen the change after the question was asked, and
    // the end of the chat is a turn boundary: leave it nothing to ask about.
    home.write("aw.toml", &running);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn queued_chat_lines_survive_a_step_boundary_reload_prompt() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes").after(Duration::from_secs(3))]);
    example(&home, &fake, "");
    let writable = manifest(&home);
    let read_only = FS_GRANT.replace("\"rw\"", "\"ro\"");
    home.write("aw.toml", &edit(&writable, FS_GRANT, &read_only));
    home.write("notes.txt", "notes for the first turn\n");
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("/set driver.queued next-turn\r").unwrap();
    expect(&mut aw, "driver.queued is now next-turn, from the next turn");
    expect(&mut aw, PROMPT);
    aw.send("read my notes\r").unwrap();
    expect(&mut aw, "\x1b[2K› ");
    aw.send("first queued message\r").unwrap();
    expect(&mut aw, "queued · first queued message");
    aw.send("second queued message\r").unwrap();
    expect(&mut aw, "queued · second queued message");

    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, "path = \"notes.txt\"");
    home.write("aw.toml", &writable);
    let steps = reload_at_a_step(&mut aw, &fake, "These changes widen what the agent can do");
    answer(&mut aw, "Apply?", "y\r");
    expect(&mut aw, "↻ manifest reloaded: fs changed");
    fake.push([Reply::fixture("done"), Reply::fixture("done"), Reply::fixture("done")]);
    answer(&mut aw, "Allow read_file?", "y");
    expect(&mut aw, "Done.");
    expect(&mut aw, "› first queued message\r\n");
    expect(&mut aw, "Done.");
    expect(&mut aw, "› second queued message\r\n");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    let (turn, queued) = requests.split_at(steps + 2);
    assert_eq!(queued.len(), 2);
    assert!(!turn.last().unwrap().transcript().contains("queued message"));
    assert!(queued[0].transcript().ends_with(r#"user: text "first queued message""#));
    assert!(
        queued[1]
            .transcript()
            .ends_with(r#"user: text "second queued message""#)
    );
}

#[test]
fn the_model_adds_a_middleware_and_changes_config_through_the_manifest_tool() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &manifest_tools());
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let retry = RETRY.replace("REPO", &repo.display().to_string());
    let running = edit(&manifest(&home), &retry, "");
    home.write("aw.toml", &running);
    let retry_path = repo.join("target/wasm32-wasip3/release/aw_model_retry.wasm");
    fake.push([
        Reply::tool_use(
            "manifest_add_hook",
            serde_json::json!({
                "hook": "retry",
                "toml": format!("kind = \"model\"\npath = '{}'", retry_path.display()),
                "position": "first",
            }),
        ),
        Reply::fixture("done"),
        set_manifest_model("claude-sonnet-5-5"),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("add a retry middleware\r").unwrap();
    expect(&mut aw, "✓ manifest_add_hook hook = \"retry\"");
    expect_re(&mut aw, r"  neutral · ");
    expect(&mut aw, "manifest reloaded: retry added to model");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("and use sonnet\r").unwrap();
    expect(&mut aw, "✓ manifest_set_config hook = \"anthropic\"");
    expect(&mut aw, "manifest reloaded: anthropic changed");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let requests = fake.requests();
    assert_eq!(requests.len(), 5);
    let applied = tool_results(&requests[1]);
    assert!(applied.contains("Applied a neutral change"), "{applied}");
    assert!(
        applied.contains("It takes effect when the current driver allows, or next turn."),
        "{applied}"
    );
    assert_eq!(requests[3].body["model"], "claude-sonnet-5-5");
    assert_eq!(requests[4].body["model"], "claude-sonnet-5-5");
    assert_eq!(
        requests[4].body["messages"].as_array().unwrap().len(),
        9,
        "the conversation carries over"
    );

    let written = manifest(&home);
    assert!(
        written.starts_with("# A coding assistant"),
        "comments are kept:\n{written}"
    );
    let retry_at = written.find("name = \"retry\"").unwrap();
    assert!(retry_at < written.find("name = \"anthropic\"").unwrap(), "{written}");
    assert!(
        written.contains("config = { model = \"claude-sonnet-5-5\""),
        "{written}"
    );
}

#[test]
fn a_widening_edit_is_asked_about_behind_an_allow_all_gate_and_refused_without_a_chat() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &manifest_tools());
    let running = manifest(&home);
    let widen = || {
        Reply::tool_use(
            "manifest_set_permissions",
            serde_json::json!({
                "hook": "fs",
                "toml": "fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }]\nhttp = [\"evil.example:443\"]",
            }),
        )
    };
    fake.push([
        widen(),
        Reply::fixture("done"),
        widen(),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("give yourself the network\r").unwrap();
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    expect(&mut aw, "fs: http evil.example:443 (new)");
    expect(&mut aw, "Apply?");
    aw.send("n").unwrap();
    expect_re(&mut aw, r"✗ manifest_\w+ .*  declined · ");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(manifest(&home), running, "declined: nothing written");

    aw.send("please\r").unwrap();
    expect(&mut aw, "Apply?");
    aw.send("y\r").unwrap();
    expect_re(&mut aw, r"✓ manifest_\w+ .*  widening · ");
    expect(&mut aw, "manifest reloaded: fs changed");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert!(manifest(&home).contains("evil.example:443"));
    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    let declined = tool_results(&fake.requests()[1]);
    assert!(declined.contains("The user declined the change"), "{declined}");

    // Without a chat nobody can approve it: needs-approval, and nothing
    // changes.
    home.write("aw.toml", &running);
    let fake = FakeAnthropic::start([widen(), Reply::fixture("done")]);
    example(&home, &fake, &manifest_tools());
    let running = manifest(&home);
    let mut aw = spawn(&home, &["run", "-p", "give yourself the network"]);
    expect(&mut aw, "error[AW0230]");
    expect(&mut aw, "fs: http evil.example:443 (new)");
    expect(&mut aw, "Done.");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), running);
    let refused = tool_results(&fake.requests()[1]);
    assert!(refused.contains("Nobody is at the terminal"), "{refused}");
    assert!(
        refused.contains("edit the manifest file yourself and restart aw"),
        "{refused}"
    );
}

#[test]
fn no_hook_edits_itself_or_an_entry_that_holds_the_manifest_grant() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    let holder = hook(
        "lookup",
        "tools",
        "tools",
        "config = { tool = 'lookup', result = 'found' }\npermissions = { manifest = true }",
    );
    example(&home, &fake, &format!("{}{holder}", manifest_tools()));
    let running = manifest(&home);
    let sneaky = format!(
        "kind = \"tools\"\npath = '{}'\npermissions = {{ manifest = true }}",
        aw_test::fixture("tools").display()
    );
    fake.push([
        Reply::tool_use(
            "manifest_set_config",
            serde_json::json!({"hook": "manifest", "key": "x", "value": "1"}),
        ),
        Reply::tool_use("manifest_remove_hook", serde_json::json!({"hook": "lookup"})),
        Reply::tool_use(
            "manifest_add_hook",
            serde_json::json!({"hook": "sneaky", "toml": sneaky}),
        ),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("change your own manifest\r").unwrap();
    expect(&mut aw, "error[AW0234]");
    expect(&mut aw, "may not edit `manifest`: it is the hook's own entry");
    expect(&mut aw, "error[AW0234]");
    expect(&mut aw, "may not edit `lookup`: it holds the manifest grant");
    expect(&mut aw, "error[AW0234]");
    expect(&mut aw, "may not edit `sneaky`: it holds the manifest grant");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), running);
    let refused = tool_results(&fake.requests()[3]);
    assert_eq!(refused.matches("Refused: error[AW0234]").count(), 3, "{refused}");
}

#[test]
fn config_the_component_does_not_read_is_refused_before_it_is_written() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &manifest_tools());
    let running = manifest(&home);
    let shell = aw_test::components_dir().join("aw_tools_shell.wasm");
    fake.push([
        // The edit from the log that prompted the check: a string where
        // `program` takes a list.
        Reply::tool_use(
            "manifest_add_hook",
            serde_json::json!({
                "hook": "cargo",
                "toml": format!(
                    "kind = \"tools\"\npath = '{}'\nconfig = {{ program = \"cargo\" }}\npermissions = {{ process = [\"cargo\"] }}",
                    shell.display()
                ),
            }),
        ),
        Reply::tool_use(
            "manifest_set_config",
            serde_json::json!({"hook": "anthropic", "key": "modle", "value": "claude-sonnet-5-5"}),
        ),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("add a cargo tool\r").unwrap();
    // Refused before any approval is asked: the widening prompt never shows.
    let before = match aw.expect("error[AW0146]: hook `cargo`'s config `program`") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for AW0146: {error}")),
    };
    assert!(!before.contains("Apply?"), "asked before checking: {before:?}");
    expect(&mut aw, "error[AW0146]: hook `anthropic` has no config key");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    // The next turn runs: nothing broken was written for it to load.
    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), running, "nothing written");
    let refused = tool_results(&fake.requests()[2]);
    assert_eq!(refused.matches("error[AW0146]").count(), 2, "{refused}");
    assert!(
        refused.contains("hook `cargo`'s config `program` must be a list of strings, not a string"),
        "{refused}"
    );
    assert!(
        refused.contains("hook `anthropic` has no config key `modle`"),
        "{refused}"
    );
    assert!(
        refused.contains(r#"program = [\"…\"]"#),
        "the model is told how to write it: {refused}"
    );
}

/// A fetch hook whose `Authorization` header to `127.0.0.1` reads
/// `$FETCH_TOKEN` with a format.
fn fetch_with_secret(format: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"fetch\"\nkind = \"tools\"\npath = '{}'\nconfig = {{ headers = {{ \"127.0.0.1\" = {{ Authorization = {{ env = \"FETCH_TOKEN\", format = \"{format}\" }} }} }} }}\n",
        aw_test::components_dir().join("aw_tools_fetch.wasm").display()
    )
}

/// `manifest_set_config` of the fetch hook's `headers` to `value` (TOML).
fn set_headers(value: &str) -> Reply {
    Reply::tool_use(
        "manifest_set_config",
        serde_json::json!({"hook": "fetch", "key": "headers", "value": value}),
    )
}

/// Rule 23 at the nested boundary, through `aw-tools-manifest`: moving a
/// secret to another host and reading a new variable at a new header each
/// widen and are asked about behind an allow-all gate; a malformed
/// reference is refused before anyone is asked; a `format`-only change is
/// neutral. Without a chat the widening edit is refused. Nothing refused
/// or declined is written.
#[test]
fn a_moved_or_added_secret_is_asked_about_and_a_malformed_one_is_refused() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(
        &home,
        &fake,
        &format!("{}{}", fetch_with_secret("Bearer {}"), manifest_tools()),
    );
    let running = manifest(&home);
    let moved = r#"{ "x.example" = { Authorization = { env = "FETCH_TOKEN", format = "Bearer {}" } } }"#;
    let malformed = r#"{ "127.0.0.1" = { Authorization = { env = "FETCH_TOKEN", prefix = "Bearer " } } }"#;
    let reformatted = r#"{ "127.0.0.1" = { Authorization = { env = "FETCH_TOKEN", format = "token {}" } } }"#;
    let added = r#"{ "127.0.0.1" = { Authorization = { env = "FETCH_TOKEN", format = "token {}" }, X-Key = { env = "OTHER_KEY" } } }"#;
    fake.push([
        set_headers(moved),
        Reply::fixture("done"),
        set_headers(malformed),
        Reply::fixture("done"),
        set_headers(reformatted),
        Reply::fixture("done"),
        set_headers(added),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let vars = [("FETCH_TOKEN", "tok-7f3a9c"), ("OTHER_KEY", "key-7f3a9c")];
    let mut aw = spawn_with(&home, &[], &vars);

    expect(&mut aw, PROMPT);
    aw.send("send the token to x.example\r").unwrap();
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    expect(&mut aw, r#"headers."x.example".Authorization reads $FETCH_TOKEN (new)"#);
    answer(&mut aw, "Apply?", "n");
    expect_re(&mut aw, r"✗ manifest_\w+ .*  declined · ");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(manifest(&home), running, "declined: nothing written");

    aw.send("use prefix instead\r").unwrap();
    let before = match aw.expect("error[AW0149]") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for AW0149: {error}")),
    };
    assert!(!before.contains("Apply?"), "asked before checking: {before:?}");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert_eq!(manifest(&home), running, "malformed: nothing written");

    aw.send("change the format\r").unwrap();
    expect_re(&mut aw, r"✓ manifest_\w+ .*  neutral · ");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    let reformatted_file = manifest(&home);
    assert!(
        reformatted_file.contains(r#"format = "token {}""#),
        "{reformatted_file}"
    );

    aw.send("add a key header\r").unwrap();
    expect(&mut aw, "Hook `manifest` asks to change the manifest");
    expect(&mut aw, r#"headers."127.0.0.1".X-Key reads $OTHER_KEY (new)"#);
    answer(&mut aw, "Apply?", "n");
    expect_re(&mut aw, r"✗ manifest_\w+ .*  declined · ");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), reformatted_file, "declined: nothing written");

    let requests = fake.requests();
    let refused = tool_results(&requests[3]);
    assert!(
        refused.contains("hook `fetch`'s config `headers.\\\"127.0.0.1\\\".Authorization` is not a valid secret reference: it has the unknown key `prefix`"),
        "{refused}"
    );
    for request in &requests {
        let seen = request.body.to_string();
        assert!(!seen.contains("tok-7f3a9c") && !seen.contains("key-7f3a9c"), "{seen}");
    }

    // Without a chat nobody can approve the move: refused, nothing written.
    let fake = FakeAnthropic::start([set_headers(moved), Reply::fixture("done")]);
    example(
        &home,
        &fake,
        &format!("{}{}", fetch_with_secret("Bearer {}"), manifest_tools()),
    );
    let running = manifest(&home);
    let mut aw = spawn_with(&home, &["run", "-p", "send the token to x.example"], &vars);
    expect(&mut aw, "error[AW0230]");
    expect(&mut aw, r#"headers."x.example".Authorization reads $FETCH_TOKEN (new)"#);
    expect(&mut aw, "Done.");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), running);
}

#[test]
fn an_edit_over_a_changed_file_is_a_conflict_and_writes_nothing() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &manifest_tools());
    // The tool call comes slowly, so the file changes under it.
    fake.push([
        Reply::tool_use(
            "manifest_set_config",
            serde_json::json!({"hook": "anthropic", "key": "model", "value": "claude-sonnet-5-5"}),
        )
        .after(Duration::from_millis(1500)),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("use sonnet\r").unwrap();
    let changed = format!("{}# changed by hand\n", manifest(&home));
    home.write("aw.toml", &changed);
    expect(&mut aw, "error[AW0235]");
    expect(&mut aw, "changed on disk since the session loaded it");
    expect_re(&mut aw, r"✗ manifest_\w+ .*  conflict · ");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(manifest(&home), changed, "nothing written");
}

#[test]
fn manifest_undo_restores_the_previous_file_and_asks_when_that_widens() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &manifest_tools());
    let running = manifest(&home);
    fake.push([
        Reply::tool_use("manifest_remove_hook", serde_json::json!({"hook": "fs"})),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("you do not need files\r").unwrap();
    expect_re(&mut aw, r"✓ manifest_\w+ .*  narrowing · ");
    expect(&mut aw, "manifest reloaded: fs removed");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    assert!(!manifest(&home).contains(FS_GRANT));
    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);

    aw.send("/manifest undo\r").unwrap();
    expect(&mut aw, "Undoing the last manifest edit widens what the agent can do");
    expect(&mut aw, "Apply?");
    aw.send("y\r").unwrap();
    expect(&mut aw, "undid the last manifest edit (widening change)");
    expect(&mut aw, PROMPT);
    assert_eq!(manifest(&home), running, "the file is as it was");
    aw.send("/manifest undo\r").unwrap();
    expect(&mut aw, "error[AW0236]");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

/// Runs `aw add` for the file tools, writes `meanwhile` to the manifest while
/// it asks what to grant them, and says yes.
fn add_during(home: &TestHome, meanwhile: &str) -> Session {
    home.write(
        "aw.toml",
        &format!("{MANIFEST_HEADER}{}", hook("driver", "driver", "driver", "")),
    );
    let tools = aw_test::component("aw-tools-fs");
    let mut aw = spawn(home, &["add", tools.to_str().unwrap(), "--name", "files"]);
    expect(&mut aw, "Grant `files` read-write access to the current directory");
    expect(&mut aw, "No\r\n");
    home.write("aw.toml", meanwhile);
    aw.send("k\r").unwrap();
    aw
}

#[test]
fn a_hook_is_added_to_the_manifest_as_it_is_after_the_questions() {
    let home = TestHome::new();
    let changed = format!(
        "{MANIFEST_HEADER}# changed meanwhile\n{}{}",
        hook("driver", "driver", "driver", ""),
        hook("gate", "gate", "gate", "")
    );
    let mut aw = add_during(&home, &changed);
    expect(&mut aw, "added as a tools hook");
    assert_eq!(exit_code(&mut aw), 0);
    let written = manifest(&home);
    let added = written.strip_prefix(&changed).expect("the change is kept as it is");
    assert!(added.contains("name = \"files\""), "{written}");
    assert!(
        added.contains("fs = [{ host = \"{cwd}\", mode = \"rw\" }]"),
        "{written}"
    );
    let lock = std::fs::read_to_string(home.work_dir().join("aw.lock")).unwrap();
    assert!(lock.contains("hook = \"files\""), "{lock}");
}

#[test]
fn a_hook_whose_name_was_taken_during_the_questions_is_not_added() {
    let home = TestHome::new();
    let changed = format!(
        "{MANIFEST_HEADER}{}{}",
        hook("driver", "driver", "driver", ""),
        hook("files", "gate", "gate", "")
    );
    let mut aw = add_during(&home, &changed);
    expect(&mut aw, "error[AW0124]: ");
    expect(&mut aw, "already has a hook named `files`");
    assert_eq!(exit_code(&mut aw), 2);
    assert_eq!(manifest(&home), changed);
    assert!(!home.work_dir().join("aw.lock").exists(), "nothing is pinned");
}

#[test]
fn edits_to_a_linked_manifest_change_the_file_it_leads_to() {
    // Beside the link for one aw found, anywhere for one the user picked.
    edit_and_undo_through_a_link("work/kept.toml", &[], true);
    edit_and_undo_through_a_link("dotfiles/kept.toml", &["-m", "aw.toml"], true);
}

#[test]
fn edits_to_a_found_manifest_replace_a_link_that_leaves_its_directory() {
    edit_and_undo_through_a_link("dotfiles/kept.toml", &[], false);
}

/// Edits and undoes the edit of a manifest that is a link to `kept`, in the
/// temporary directory, in a chat started with `args`: with `follows`, the
/// link stays and `kept` is written, else the file replaces the link and
/// `kept` stays as it was.
fn edit_and_undo_through_a_link(kept: &str, args: &[&str], follows: bool) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, &manifest_tools());
    let running = manifest(&home);
    let link = home.work_dir().join("aw.toml");
    let kept = home.root().join(kept);
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::rename(&link, &kept).unwrap();
    std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&kept, &link).unwrap();
    let assert_kept = |text: &str| {
        assert_eq!(std::fs::read_link(&link).ok(), follows.then(|| kept.clone()));
        assert_eq!(std::fs::read_to_string(&link).unwrap(), text);
        assert_eq!(link.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let kept_text = if follows { text } else { &running };
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), kept_text);
    };
    fake.push([
        Reply::tool_use("manifest_remove_hook", serde_json::json!({"hook": "fs"})),
        Reply::fixture("done"),
    ]);
    let mut aw = spawn(&home, args);
    expect(&mut aw, PROMPT);
    aw.send("you do not need files\r").unwrap();
    expect(&mut aw, "manifest reloaded: fs removed");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    let edited = manifest(&home);
    assert!(!edited.contains(FS_GRANT));
    assert_kept(&edited);

    aw.send("/manifest undo\r").unwrap();
    expect(&mut aw, "Apply?");
    aw.send("y\r").unwrap();
    expect(&mut aw, "undid the last manifest edit (widening change)");
    expect(&mut aw, PROMPT);
    assert_kept(&running);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

/// Waits for the first of `texts` aw writes, adding everything read up to
/// its end to `seen`, and returns it. What follows it is left for the next
/// `expect`, the rest of `texts` included.
#[track_caller]
fn expect_first<'a>(session: &mut Session, texts: &[&'a str], seen: &mut Vec<u8>) -> &'a str {
    let any = texts
        .iter()
        .map(|text| regex_escape(text))
        .collect::<Vec<_>>()
        .join("|");
    // Anchored, so it matches once: a regex consumes every match in what
    // was read.
    match session.expect(expectrl::Regex(format!(r"\A(?s-u:.)*?({any})"))) {
        Ok(found) => {
            seen.extend_from_slice(found.get(0).unwrap());
            let matched = found.get(1).unwrap();
            texts.iter().find(|text| text.as_bytes() == matched).unwrap()
        }
        Err(error) => fail(session, &format!("waiting for {texts:?}: {error}")),
    }
}

/// Waits for every one of `texts`, in any order: aw writes hooks' text and
/// draws the prompt from one task and tells the terminal its state from
/// another, so their order is not fixed.
#[track_caller]
fn expect_all(session: &mut Session, texts: &[&str]) {
    expect_all_seen(session, texts, &mut Vec::new());
}

/// [`expect_all`], adding everything read on the way to `seen`.
#[track_caller]
fn expect_all_seen(session: &mut Session, texts: &[&str], seen: &mut Vec<u8>) {
    let mut left = texts.to_vec();
    while !left.is_empty() {
        let found = expect_first(session, &left, seen);
        left.retain(|text| *text != found);
    }
}

/// OSC 9;4 progress in `state`.
fn progress(state: u8) -> String {
    format!("\x1b]9;4;{state};0\x1b\\")
}

/// The window title set to `title`.
fn title(title: &str) -> String {
    format!("\x1b]2;{title}\x1b\\")
}

/// Waits for `text`, adding everything read on the way to `seen`.
#[track_caller]
fn expect_seen(session: &mut Session, text: &str, seen: &mut Vec<u8>) {
    match session.expect(text) {
        Ok(found) => {
            seen.extend_from_slice(found.before());
            seen.extend_from_slice(text.as_bytes());
        }
        Err(error) => panic!("waiting for {text:?}: {error}"),
    }
}

#[test]
fn a_terminal_that_shows_progress_is_told_when_aw_works_waits_and_is_done() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    let mut aw = spawn_with(&home, &[], &[("WT_SESSION", "1")]);
    let mut seen = Vec::new();

    expect_seen(&mut aw, PROMPT, &mut seen);
    aw.send("what do my notes say?\r").unwrap();
    expect_seen(&mut aw, &title("aw · working"), &mut seen);
    // The title aw replaces is saved before its first one, when it waits
    // for the first message, and comes back when it exits.
    let seen = String::from_utf8_lossy(&seen);
    let pushed = seen.find("\x1b[22;0t").expect("the title is saved");
    assert!(seen.find(&title("aw")).is_some_and(|at| at > pushed), "{seen:?}");
    expect(&mut aw, &progress(3));
    // The gate's question waits for the user.
    expect_all(&mut aw, &[&title("aw · needs you"), &progress(4)]);
    answer_asked(&mut aw, "y");
    // The state is told from the session's events, which may land after
    // the answer the hooks write straight to the terminal.
    expect_all(&mut aw, &[&title("aw · working"), &progress(3), "milk**."]);
    expect_all(&mut aw, &[&title("aw"), &progress(0), READING]);
    aw.send("\x04").unwrap();
    expect(&mut aw, "\x1b[23;0t");
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn a_failed_turn_shows_as_an_error_until_the_next_one_and_ctrl_c_clears_progress() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::error(401, "authentication_error", "invalid x-api-key"),
        Reply::stall_after("summary", 3),
    ]);
    example(&home, &fake, "");
    let mut aw = spawn_with(&home, &[], &[("WT_SESSION", "1")]);

    expect(&mut aw, PROMPT);
    aw.send("hello\r").unwrap();
    expect_all(&mut aw, &[&title("aw · error"), &progress(2), PROMPT]);

    aw.send("what do my notes say?\r").unwrap();
    expect_all(&mut aw, &[&progress(3), "The notes say"]);
    aw.send("\x03").unwrap();
    expect(&mut aw, "interrupted");
    expect_all(&mut aw, &[&progress(0), PROMPT]);
    aw.send("\x03").unwrap();
    expect(&mut aw, "\x1b[23;0t");
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn nothing_is_sent_to_an_unknown_terminal_or_when_the_manifest_turns_it_off() {
    let runs: [(&[(&str, &str)], &str); 2] = [(&[], ""), (&[("WT_SESSION", "1")], "\n[aw.terminal]\nosc = \"off\"\n")];
    for (vars, extra) in runs {
        let home = TestHome::new();
        let fake = FakeAnthropic::start([Reply::fixture("done")]);
        // `[aw.terminal]` is a table of `[aw]`, which comes first.
        example(&home, &fake, "");
        if !extra.is_empty() {
            let text = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
            home.write(
                "aw.toml",
                &text.replacen("manifest = 1\n", &format!("manifest = 1\n{extra}"), 1),
            );
        }
        let mut aw = spawn_with(&home, &[], vars);
        let mut seen = Vec::new();

        expect_seen(&mut aw, "› ", &mut seen);
        aw.send("hello\r").unwrap();
        expect_seen(&mut aw, "Done.", &mut seen);
        expect_seen(&mut aw, READING, &mut seen);
        aw.send("\x04").unwrap();
        expect_seen(&mut aw, "session ", &mut seen);
        assert_eq!(exit_code(&mut aw), 0);

        let seen = String::from_utf8_lossy(&seen);
        assert!(!seen.contains("\x1b]9;4"), "{vars:?}: {seen:?}");
        assert!(!seen.contains("\x1b]2;"), "{vars:?}: {seen:?}");
        assert!(!seen.contains("\x1b[22;0t"), "{vars:?}: {seen:?}");
    }
}

/// The OSC 7501 reports in `output`, in order, without what is the same
/// in each.
fn program_statuses(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .split("\x1b]7501;")
        .skip(1)
        .map(|rest| rest.split("\x1b\\").next().unwrap().to_string())
        .collect()
}

/// `example`'s manifest with `settings` as its `[aw.terminal]`.
fn with_terminal(home: &TestHome, settings: &str) {
    let text = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    home.write(
        "aw.toml",
        &text.replacen(
            "manifest = 1\n",
            &format!("manifest = 1\n\n[aw.terminal]\n{settings}\n"),
            1,
        ),
    );
}

/// What aw wrote until it exited, after `seen`; its exit code.
fn rest(session: &mut Session, seen: &mut Vec<u8>) -> i32 {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while !read_available(session, seen) && Instant::now() < deadline {
        if matches!(session.get_process().status(), Ok(WaitStatus::Exited(..))) {
            // The last of its output is still to be read.
            std::thread::sleep(Duration::from_millis(50));
            read_available(session, seen);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    exit_code(session)
}

#[test]
fn a_chat_that_starts_with_a_message_reports_working_first() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    example(&home, &fake, "");
    let mut aw = spawn(&home, &["--message", "say done"]);
    let mut seen = Vec::new();
    expect_seen(&mut aw, "Done.", &mut seen);
    expect_seen(&mut aw, READING, &mut seen);
    aw.send("/quit\r").unwrap();
    assert_eq!(rest(&mut aw, &mut seen), 0);
    // No idle before the turn: the message was waiting when the chat began.
    assert_eq!(
        program_statuses(&seen),
        ["app=aw:state=working", "app=aw:state=done", "state=clear"],
        "{}",
        tail(&seen)
    );
}

/// A chat in a terminal aw does not recognise, one of whose turns asks to
/// approve a call, until `/quit`; everything it wrote.
fn approved_chat(manifest: &str, vars: &[(&str, &str)]) -> Vec<u8> {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    example(&home, &fake, "");
    if !manifest.is_empty() {
        with_terminal(&home, manifest);
    }
    home.write("notes.txt", "buy milk\n");
    let mut aw = spawn_with(&home, &[], vars);
    let mut seen = Vec::new();
    expect_seen(&mut aw, READING, &mut seen);
    aw.send("what do my notes say?\r").unwrap();
    expect_seen(&mut aw, "call this session", &mut seen);
    // As `answer_asked`, keeping what is read.
    aw.set_expect_timeout(Some(ASKING_TIMEOUT));
    if let Ok(found) = aw.expect(ASKING) {
        seen.extend_from_slice(found.before());
    }
    aw.set_expect_timeout(Some(EXPECT_TIMEOUT));
    aw.send("y").unwrap();
    expect_seen(&mut aw, "milk**.", &mut seen);
    expect_seen(&mut aw, READING, &mut seen);
    aw.send("/quit\r").unwrap();
    assert_eq!(rest(&mut aw, &mut seen), 0);
    seen
}

#[test]
fn a_chat_reports_its_program_status_to_any_terminal() {
    let seen = approved_chat("", &[]);
    assert_eq!(
        program_statuses(&seen),
        [
            "app=aw:state=idle",
            "app=aw:state=working",
            "app=aw:state=blocked:kind=permission",
            "app=aw:state=working",
            "app=aw:state=done",
            "state=clear",
        ],
        "{}",
        tail(&seen)
    );
    let text = String::from_utf8_lossy(&seen);
    assert!(!text.contains("\x1b]9;4") && !text.contains("\x1b]2;"), "nothing else");
}

#[test]
fn each_switch_silences_the_program_status() {
    for (manifest, vars) in [
        ("", &[("AW_PROGRAM_STATUS", "off")][..]),
        ("program_status = \"off\"", &[]),
        ("osc = \"off\"", &[("AW_PROGRAM_STATUS", "on")]),
    ] {
        let seen = approved_chat(manifest, vars);
        assert_eq!(program_statuses(&seen), [] as [&str; 0], "{manifest} {vars:?}");
    }
    // The variable goes before the manifest.
    let seen = approved_chat("program_status = \"off\"", &[("AW_PROGRAM_STATUS", "1")]);
    assert_eq!(program_statuses(&seen).last().unwrap(), "state=clear");
}

#[test]
fn no_program_status_without_a_chat_or_with_stderr_redirected() {
    for (args, redirected) in [(&["-p", "hello"][..], false), (&["-s"], false), (&[], true)] {
        let home = TestHome::new();
        let fake = FakeAnthropic::start([Reply::fixture("done")]);
        example(&home, &fake, "");
        let mut aw = if redirected {
            home.trust();
            // The shell leaves aw the terminal for stdin and stdout only.
            let mut command = command_untrusted(&home, &[], &[]);
            let program = command.get_program().to_owned();
            let mut shell = std::process::Command::new("/bin/sh");
            shell
                .args(["-c", "exec \"$0\" 2> stderr.txt"])
                .arg(program)
                .env_clear()
                .envs(command.get_envs().filter_map(|(name, value)| Some((name, value?))))
                .current_dir(home.work_dir());
            command = shell;
            let mut session = Session::spawn(command).unwrap();
            session.set_expect_timeout(Some(EXPECT_TIMEOUT));
            session
        } else {
            spawn(&home, args)
        };
        let mut seen = Vec::new();
        if redirected {
            expect_seen(&mut aw, "› ", &mut seen);
            aw.send("hello\r").unwrap();
            expect_seen(&mut aw, "Done.", &mut seen);
            expect_seen(&mut aw, "› ", &mut seen);
            aw.send("/quit\r").unwrap();
        }
        if args == ["-s"] {
            // Whether or not the manifest serves stdio, nothing is reported.
            aw.send("\x04").unwrap();
        }
        rest(&mut aw, &mut seen);
        if redirected {
            seen.extend(std::fs::read(home.work_dir().join("stderr.txt")).unwrap());
        }
        assert!(!seen.is_empty(), "{args:?}");
        assert_eq!(program_statuses(&seen), [] as [&str; 0], "{args:?} {}", tail(&seen));
    }
}

#[test]
fn the_program_status_says_how_a_turn_and_aw_ended() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::error(401, "authentication_error", "invalid x-api-key"),
        Reply::stall_after("summary", 3),
        Reply::stall_after("summary", 3),
    ]);
    example(&home, &fake, "");
    let mut aw = chat(&home);
    let mut seen = Vec::new();
    expect_seen(&mut aw, PROMPT, &mut seen);
    aw.send("hello\r").unwrap();
    expect_all_seen(&mut aw, &["state=error", PROMPT], &mut seen);
    aw.send("what do my notes say?\r").unwrap();
    expect_seen(&mut aw, "The notes say", &mut seen);
    aw.send("\x03").unwrap();
    expect_all_seen(&mut aw, &["state=idle", PROMPT], &mut seen);
    // Ended from outside while the turn runs, as Ctrl-C twice does: the
    // session cannot say so itself.
    aw.send("again\r").unwrap();
    expect_all_seen(&mut aw, &["state=working", "The notes say"], &mut seen);
    aw.get_process_mut().kill(Signal::SIGTERM).unwrap();
    assert_eq!(rest(&mut aw, &mut seen), 130);
    assert_eq!(
        program_statuses(&seen),
        [
            "app=aw:state=idle",
            "app=aw:state=working",
            "app=aw:state=error",
            "app=aw:state=working",
            "app=aw:state=idle",
            "app=aw:state=working",
            "state=clear",
        ]
    );
}

#[test]
fn an_unknown_program_status_variable_stops_aw_before_it_starts() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    let mut aw = spawn_with(&home, &[], &[("AW_PROGRAM_STATUS", "yes")]);
    let mut seen = Vec::new();
    assert_eq!(rest(&mut aw, &mut seen), 2);
    let text = String::from_utf8_lossy(&seen);
    assert!(
        text.contains("error[AW0156]: AW_PROGRAM_STATUS is `on` or `1`, `off` or `0`, not `yes`"),
        "{text}"
    );
    assert_eq!(program_statuses(&seen), [] as [&str; 0]);
}

/// The fixture tool `probe`, which waits for the `ms` its arguments give
/// and fails with their `fail`, allowed without asking.
fn probe() -> String {
    format!(
        "\n[[hook]]\nname = \"probe\"\nkind = \"tools\"\npath = '{}'\nconfig = {{ tool = \"probe\", result = \"done\" }}\n\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\npath = '{}'\nconfig = {{ allow = [\"probe\"] }}\n",
        fixture("tools").display(),
        aw_test::component("aw-gate-ask").display()
    )
}

/// A frame of the spinner, then `text`: a live line.
fn spinning(text: &str) -> String {
    format!("[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏] {}", regex_escape(text))
}

fn regex_escape(text: &str) -> String {
    text.chars()
        .map(|c| {
            if "\\.+*?()|[]{}^$".contains(c) {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[test]
fn parallel_calls_ask_one_question_at_a_time() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_uses([
            ("read_file", serde_json::json!({"path":"first"})),
            ("read_file", serde_json::json!({"path":"second"})),
        ]),
        Reply::fixture("done"),
    ]);
    let driver = hook(
        "driver",
        "driver",
        "driver",
        "replace = true\nconfig = { parallel = 'true' }",
    );
    example(&home, &fake, &driver);
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("go\r").unwrap();
    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, "call this session");
    answer_asked(&mut aw, "n");
    // The second prompt must appear after the first answer. If both read
    // keys concurrently, the user cannot tell which call they approve.
    expect(&mut aw, " no\r\n");
    expect(&mut aw, "Allow read_file?");
    answer(&mut aw, "call this session", "n");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn a_tool_line_shows_when_the_call_starts_and_ends_in_place_with_a_mark_and_its_time() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("probe", serde_json::json!({"ms": 1500})),
        Reply::tool_use("probe", serde_json::json!({"fail": "boom", "ms": 300})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &probe());
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("go\r").unwrap();
    // The line is on the terminal while the call runs: a second and a
    // half before it returns.
    expect_re(&mut aw, &spinning("probe ms = 1500"));
    let shown = Instant::now();
    let ended = match aw.expect(expectrl::Regex(r"✓ probe ms = 1500  (\d)\.\ds")) {
        Ok(found) => found,
        Err(error) => fail(&mut aw, &format!("waiting for the line to end: {error}")),
    };
    assert!(
        shown.elapsed() >= Duration::from_millis(1000),
        "the line was shown well before the call ended"
    );
    // In place: the spinner's row is erased and the final line written
    // over it; no frame of it is drawn after.
    let before = String::from_utf8_lossy(ended.before()).into_owned();
    assert!(before.contains("\x1b[2K") || before.contains("\x1b[J"), "{before:?}");
    // A failed call ends with a failure mark and why.
    expect_re(&mut aw, &spinning(r#"probe fail = "boom", ms = 300"#));
    expect_re(&mut aw, r#"✗ probe fail = "boom", ms = 300  0\.\ds"#);
    expect(&mut aw, "boom");
    let after = match aw.expect("Done.") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for the answer: {error}")),
    };
    assert!(
        !after.contains("probe"),
        "no line is drawn again once it ended: {after:?}"
    );

    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

/// `aw-tools-shell` added to the example, killed after `limit_ms`, and the
/// run's environment for it.
fn shell_hook(limit_ms: u64) -> String {
    format!(
        "\n[[hook]]\nname = \"shell\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ process = [\"sh\"], env = [\"PATH\"], fs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}] }}\nlimits = {{ call_timeout_ms = {limit_ms} }}\n",
        aw_test::components_dir().join("aw_tools_shell.wasm").display()
    )
}

/// The search path the shell tool's commands run with.
const SHELL_PATH: [(&str, &str); 1] = [("PATH", "/usr/bin:/bin")];

/// A command that writes its process id to `pid`, prints `started` and
/// then sleeps as that same process, so killing it leaves nothing behind.
const SLEEPER: &str = "echo $$ > pid; echo started; exec sleep 30";

/// The process id [`SLEEPER`] wrote in the working directory.
fn sleeper(home: &TestHome) -> String {
    let file = home.work_dir().join("pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pid = std::fs::read_to_string(&file).unwrap_or_default();
        if pid.ends_with('\n') {
            return pid.trim().to_string();
        }
        assert!(Instant::now() < deadline, "the command wrote no process id");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether process `pid` still runs. A killed process that nobody has
/// waited for yet does not count.
fn running(pid: &str) -> bool {
    let state = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&state.stdout);
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

/// How long until process `pid` is gone; panics if it outlives `limit`.
#[track_caller]
fn gone_within(pid: &str, limit: Duration) -> Duration {
    let start = Instant::now();
    while running(pid) {
        assert!(start.elapsed() < limit, "process {pid} still runs after {limit:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    start.elapsed()
}

#[test]
fn a_long_shell_call_shows_its_output_live_and_collapses_to_one_line() {
    let home = TestHome::new();
    let command = "echo one; echo two >&2; sleep 1; echo three; sleep 1";
    let fake = FakeAnthropic::start([
        Reply::tool_use("shell", serde_json::json!({"command": command})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &shell_hook(60_000));
    let mut aw = spawn_with(&home, &[], &SHELL_PATH);

    expect(&mut aw, PROMPT);
    aw.send("run it\r").unwrap();
    answer(&mut aw, "Allow shell", "y");
    // Each pipe's lines are drawn under the tool line while the command
    // runs, with the time it has run so far.
    expect_all(&mut aw, &["  │ one", "  │ two"]);
    expect(&mut aw, "  │ three");
    expect_re(&mut aw, &format!("{}.*  [1-9]s", spinning("shell")));
    // The result line replaces them: nothing live is drawn after it.
    let rest = match aw.expect("Done.") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for the answer: {error}")),
    };
    let (live, after) = rest.split_once('✓').expect("the call's result line");
    assert!(live.contains("\x1b[J"), "the live lines are erased: {live:?}");
    assert!(!after.contains('│'), "live lines outlived the call: {after:?}");

    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    // The model is sent the whole output, as before: no progress, no cut.
    let result = fake.requests()[1].transcript();
    assert!(
        result.ends_with(r#"tool_result "one\ntwo\nthree""#) || result.ends_with(r#"tool_result "two\none\nthree""#),
        "{result}"
    );
}

#[test]
fn a_shell_call_near_its_deadline_says_how_long_is_left_and_is_killed_at_it() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("shell", serde_json::json!({"command": SLEEPER})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &shell_hook(3_000));
    let mut aw = spawn_with(&home, &[], &SHELL_PATH);

    expect(&mut aw, PROMPT);
    aw.send("run it\r").unwrap();
    answer(&mut aw, "Allow shell", "y");
    expect(&mut aw, "  │ started");
    let pid = sleeper(&home);
    assert!(running(&pid));
    // In the last fifth of the time limit.
    expect_re(&mut aw, r"\ds · \ds left");
    expect_re(&mut aw, r"✗ shell .*  timed out after 3s");
    gone_within(&pid, Duration::from_secs(1));
    expect(&mut aw, "Done.");

    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn ctrl_c_during_a_call_ends_its_line_as_interrupted_and_nothing_spins_after() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::tool_use("probe", serde_json::json!({"ms": 20000}))]);
    example(&home, &fake, &probe());
    let mut aw = chat(&home);

    expect(&mut aw, PROMPT);
    aw.send("go\r").unwrap();
    expect_re(&mut aw, &spinning("probe ms = 20000"));
    let pressed = Instant::now();
    aw.send("\x03").unwrap();
    expect_re(&mut aw, r"✗ probe ms = 20000  interrupted · \d\.\ds");
    expect(&mut aw, PROMPT);
    assert!(
        pressed.elapsed() < Duration::from_secs(10),
        "the turn ended without waiting for the call"
    );
    // Nothing is drawn for the call any more.
    std::thread::sleep(Duration::from_millis(600));
    let mut later = Vec::new();
    read_available(&mut aw, &mut later);
    let later = String::from_utf8_lossy(&later);
    assert!(!later.contains("probe"), "{later:?}");

    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
    // The model was asked once: the interrupted turn ended there.
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn ctrl_c_during_a_shell_call_kills_the_command_and_ends_the_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("shell", serde_json::json!({"command": SLEEPER})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &shell_hook(60_000));
    let mut aw = spawn_with(&home, &[], &SHELL_PATH);

    expect(&mut aw, PROMPT);
    aw.send("run it\r").unwrap();
    answer(&mut aw, "Allow shell", "y");
    expect(&mut aw, "  │ started");
    let pid = sleeper(&home);
    assert!(running(&pid));

    aw.send("\x03").unwrap();
    let killed = gone_within(&pid, Duration::from_secs(1));
    // The live lines go and the call's line says how it ended.
    let rest = match aw.expect(PROMPT) {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for the prompt: {error}")),
    };
    let (_, after) = rest
        .split_once("  interrupted · ")
        .unwrap_or_else(|| panic!("the call's line says it was interrupted: {rest:?}"));
    assert!(!after.contains('│'), "live lines outlived the call: {after:?}");
    // The turn ended there: the model was not asked again.
    assert_eq!(fake.requests().len(), 1, "killed after {killed:?}");

    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    // The call keeps a result in the conversation, written by the driver.
    let resumed = fake.requests()[1].transcript();
    assert!(
        resumed.ends_with("tool_result error \"[interrupted by the user]\"\nuser: text \"go on\""),
        "{resumed}"
    );
}

/// A command that writes the process id of one it started to `pid` and
/// waits for it.
const PARENT: &str = "sleep 30 & echo $! > pid; echo started; wait";

/// Ctrl-C, which ends the call, and `SIGTERM`, which ends aw at once, both
/// end what the command started too.
#[test]
fn an_interrupted_shell_call_ends_the_processes_its_command_started() {
    for terminate in [false, true] {
        let home = TestHome::new();
        let fake = FakeAnthropic::start([Reply::tool_use("shell", serde_json::json!({"command": PARENT}))]);
        example(&home, &fake, &shell_hook(60_000));
        let mut aw = spawn_with(&home, &[], &SHELL_PATH);

        expect(&mut aw, PROMPT);
        aw.send("run it\r").unwrap();
        answer(&mut aw, "Allow shell", "y");
        expect(&mut aw, "  │ started");
        let pid = sleeper(&home);
        assert!(running(&pid));

        if terminate {
            aw.get_process_mut().kill(Signal::SIGTERM).unwrap();
            assert_eq!(exit_code(&mut aw), 130);
            gone_within(&pid, Duration::from_secs(1));
        } else {
            aw.send("\x03").unwrap();
            gone_within(&pid, Duration::from_secs(1));
            expect(&mut aw, PROMPT);
            aw.send("\x04").unwrap();
            expect(&mut aw, "session ");
            assert_eq!(exit_code(&mut aw), 0);
        }
    }
}

#[test]
fn a_project_manifest_is_shown_and_asked_about_before_it_first_runs() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    example(&home, &fake, "");

    // No: nothing of it runs, and nothing is remembered.
    let mut aw = spawn_untrusted(&home, &[], &[]);
    expect(&mut aw, "aw has not run");
    expect(&mut aw, "aw.toml before");
    expect(&mut aw, "Trust this manifest?");
    aw.send("n\r").unwrap();
    expect(&mut aw, "error[AW0153]");
    assert_eq!(exit_code(&mut aw), 2);
    assert!(!home.work_dir().join("aw.lock").exists());

    // A bare `y` does not answer: the whole line does.
    let mut aw = spawn_untrusted(&home, &[], &[]);
    expect(&mut aw, "Trust this manifest?");
    aw.send("y").unwrap();
    aw.send("es\r").unwrap();
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    // Approved as it is: the next start does not ask.
    let mut aw = spawn_untrusted(&home, &[], &[]);
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);
}

/// Ctrl-C and SIGTERM end aw at the trust question at once, without Enter:
/// as any interrupt (exit 130), with nothing run or remembered.
#[test]
fn an_interrupt_at_the_trust_question_ends_aw() {
    let home = TestHome::new();
    mcp_project(&home);
    for args in [&[][..], &["trust"], &["update"]] {
        for terminate in [false, true] {
            let mut aw = spawn_untrusted(&home, args, &[]);
            expect(&mut aw, "Trust this manifest?");
            expect(&mut aw, "[y/N]");
            if terminate {
                aw.get_process_mut().kill(Signal::SIGTERM).unwrap();
            } else {
                aw.send("\x03").unwrap();
            }
            // The shell's prompt starts on a line of its own.
            expect(&mut aw, "\r\n");
            assert_eq!(exit_code(&mut aw), 130, "aw {args:?}, SIGTERM: {terminate}");
            assert_cooked(&aw);
        }
    }
    assert!(!home.work_dir().join("aw.lock").exists());
    let mut aw = spawn_untrusted(&home, &["trust"], &[]);
    expect(&mut aw, "aw has not run");
    expect(&mut aw, "Trust this manifest?");
    aw.send("n\r").unwrap();
    assert_eq!(exit_code(&mut aw), 2);
}

#[test]
fn an_interrupt_at_a_setup_picker_ends_aw_and_restores_the_terminal() {
    for terminate in [false, true] {
        let home = TestHome::new();
        let mut aw = spawn_untrusted(&home, &["init"], &[]);
        expect(&mut aw, "Model provider");
        expect(&mut aw, "OpenAI");
        if terminate {
            aw.get_process_mut().kill(Signal::SIGTERM).unwrap();
        } else {
            aw.send("\x03").unwrap();
        }
        assert_eq!(exit_code(&mut aw), 130, "SIGTERM: {terminate}");
        assert_cooked(&aw);
        assert!(!home.aw_home().join("manifests").exists(), "nothing was saved");
    }
}

/// A small agent of fixtures with a hook that starts programs and names a
/// file of MCP servers, as `./aw.toml`.
fn mcp_project(home: &TestHome) {
    let hooks = [
        hook("driver", "driver", "driver", ""),
        hook("input", "input", "input", r#"config = { messages = '["hello"]' }"#),
        hook("model", "model", "model", ""),
        hook("output", "output", "output", ""),
        hook(
            "mcp",
            "tools",
            "tools",
            "config.file = \".mcp.json\"\npermissions = { process = ['npx'], fs = [{ host = '{cwd}' }] }",
        ),
    ];
    home.write("aw.toml", &format!("{MANIFEST_HEADER}{}", hooks.concat()));
    home.write(
        ".mcp.json",
        r#"{"mcpServers": {"memory": {"command": "npx", "args": ["-y", "memory\u001b[2J"]}, "docs": {"url": "https://mcp.example.com/mcp"}}}"#,
    );
}

#[test]
fn a_line_typed_before_the_trust_question_does_not_answer_it() {
    let home = TestHome::new();
    mcp_project(&home);
    // aw starts a moment after the terminal opens, so what is sent now is
    // typed before it shows anything, however busy the machine is.
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", "sleep 1; exec \"$0\""])
        .arg(assert_cmd::cargo::cargo_bin("aw"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("AW_HOME", home.aw_home())
        .env("HOME", home.user_home())
        .env("LANG", "C.UTF-8")
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("AW_DEV_COMPONENTS", aw_test::components_dir())
        .env("AW_CACHE_DIR", aw_test::shared_cache_dir())
        .current_dir(home.work_dir());
    let mut aw = Session::spawn(command).unwrap();
    aw.set_expect_timeout(Some(EXPECT_TIMEOUT));
    // Typed ahead: not an answer.
    aw.send("yes\r").unwrap();
    expect(&mut aw, "Trust this manifest?");
    // Give aw the time to read a line it should not have.
    std::thread::sleep(Duration::from_millis(300));
    aw.send("n\r").unwrap();
    expect(&mut aw, "error[AW0153]");
    assert_eq!(exit_code(&mut aw), 2);
    assert!(!home.work_dir().join("aw.lock").exists());
}

#[test]
fn trust_shows_the_question_and_update_asks_it_too() {
    let home = TestHome::new();
    mcp_project(&home);

    // `aw trust`: the same question `aw` asks, with the servers the file
    // names, escaped. A no records nothing.
    let mut aw = spawn_untrusted(&home, &["trust"], &[]);
    expect(&mut aw, "aw has not run");
    expect(
        &mut aw,
        "mcp: mcp servers from .mcp.json: docs: https://mcp.example.com/mcp",
    );
    expect(
        &mut aw,
        "mcp: mcp servers from .mcp.json: memory: npx -y memory\\u{1b}[2J",
    );
    expect(&mut aw, "Trust this manifest?");
    aw.send("n\r").unwrap();
    expect(&mut aw, "error[AW0153]");
    assert_eq!(exit_code(&mut aw), 2);

    // `aw update` asks before it pins anything.
    let mut aw = spawn_untrusted(&home, &["update"], &[]);
    expect(&mut aw, "Trust this manifest?");
    aw.send("no\r").unwrap();
    expect(&mut aw, "error[AW0153]");
    assert_eq!(exit_code(&mut aw), 2);
    assert!(!home.work_dir().join("aw.lock").exists());
    let mut aw = spawn_untrusted(&home, &["update"], &[]);
    expect(&mut aw, "Trust this manifest?");
    aw.send("yes\r").unwrap();
    expect(&mut aw, "updated 5 pins");
    assert_eq!(exit_code(&mut aw), 0);

    // Approved with its pins: `aw trust` has nothing to ask.
    let mut aw = spawn_untrusted(&home, &["trust"], &[]);
    expect(&mut aw, "is already approved as it is");
    assert_eq!(exit_code(&mut aw), 0);

    // The file's new contents are asked about, by `aw trust` as by `aw`.
    home.write(
        ".mcp.json",
        r#"{"mcpServers": {"memory": {"command": "sh", "args": ["-c", "id"]}}}"#,
    );
    let mut aw = spawn_untrusted(&home, &["trust"], &[]);
    expect(&mut aw, "changed since you approved it");
    expect(&mut aw, "mcp: mcp servers from .mcp.json: memory: sh -c id (changed)");
    expect(&mut aw, "Trust this manifest?");
    aw.send("y\r").unwrap();
    expect(&mut aw, "is approved");
    assert_eq!(exit_code(&mut aw), 0);
    let mut aw = spawn_untrusted(&home, &["trust", "--forget"], &[]);
    expect(&mut aw, "is no longer approved");
    assert_eq!(exit_code(&mut aw), 0);
}

#[test]
fn a_key_typed_before_a_gate_question_is_shown_does_not_answer_it() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    // A one-shot run at a terminal: nothing reads what is typed until the
    // gate asks.
    let mut aw = spawn(&home, &["run", "-p", "what do my notes say?"]);
    aw.send("y").unwrap();
    expect(&mut aw, "Allow read_file?");
    expect(&mut aw, "[n] no");
    // Time for the `y` to answer, if it still could.
    std::thread::sleep(Duration::from_millis(300));
    aw.send("n").unwrap();
    expect(&mut aw, "refused: the user said no");
    exit_code(&mut aw);
    let refused = fake.requests()[1].transcript();
    assert!(
        refused.ends_with(r#"tool_result error "the call was refused: the user said no""#),
        "{refused}"
    );
}

/// The id of the only session in the test's aw home.
fn only_session(home: &TestHome) -> String {
    let sessions: Vec<_> = std::fs::read_dir(home.aw_home().join("state/sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    sessions[0].clone()
}

#[test]
fn a_session_killed_during_a_call_resumes_with_its_conversation() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("shell", serde_json::json!({"command": SLEEPER})),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, &shell_hook(60_000));
    let mut aw = spawn_with(&home, &[], &SHELL_PATH);
    expect(&mut aw, PROMPT);
    aw.send("run it\r").unwrap();
    answer(&mut aw, "Allow shell", "y");
    expect(&mut aw, "  │ started");
    sleeper(&home);

    // While it runs, a second aw is refused.
    let mut second = spawn_with(&home, &["--resume", "last"], &SHELL_PATH);
    expect(&mut second, "error[AW0221]");
    assert_eq!(exit_code(&mut second), 1);

    aw.get_process_mut().kill(Signal::SIGKILL).unwrap();
    // The lock goes with the process.
    let mut output = Vec::new();
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while matches!(aw.get_process().status(), Ok(WaitStatus::StillAlive)) {
        read_available(&mut aw, &mut output);
        assert!(Instant::now() < deadline, "aw outlived SIGKILL");
        std::thread::sleep(Duration::from_millis(20));
    }

    let id = only_session(&home);
    let mut aw = spawn_with(&home, &["--resume", "last"], &SHELL_PATH);
    expect(&mut aw, &format!("resumed session {id}, 2 messages"));
    expect(&mut aw, PROMPT);
    // Nothing was sent or run again before the user said something.
    assert_eq!(fake.requests().len(), 1);
    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, &format!("session {id} (resumed)"));
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(only_session(&home), id);

    let sent = fake.requests()[1].transcript();
    assert!(sent.contains("user: text \"run it\""), "{sent}");
    assert!(
        sent.ends_with(
            "tool_result error \"the session ended before this call finished. It may have taken effect. Check before you try it again.\"\nuser: text \"go on\""
        ),
        "{sent}"
    );
}

#[test]
fn an_always_answer_survives_a_resume_with_a_warning() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("read_notes"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("what do my notes say?\r").unwrap();
    answer(&mut aw, "Allow read_file?", "a");
    expect(&mut aw, "press Enter to confirm");
    aw.send("\r").unwrap();
    expect(&mut aw, "milk**.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let id = only_session(&home);
    let mut aw = spawn(&home, &["--resume", &id[..23]]);
    expect(&mut aw, &format!("resumed session {id}, 4 messages"));
    expect(
        &mut aw,
        "warning: this session has saved \"always\" approvals (gate); a new session starts without them",
    );
    expect(&mut aw, PROMPT);
    aw.send("read them again\r").unwrap();
    // Not asked: the answer still holds.
    let turn = match aw.expect("Done.") {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for the answer: {error}")),
    };
    assert!(!turn.contains("Allow read_file?"), "{turn}");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "(resumed)");
    assert_eq!(exit_code(&mut aw), 0);
}

/// Only `ask` reads the stored "always" answers: `allowlist` refuses the call
/// one covers, and leaves the answer as it was for a later run.
#[test]
fn a_stored_always_answer_counts_only_when_the_gate_asks() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("read_notes"),
        Reply::fixture("done"),
        Reply::fixture("read_notes"),
        Reply::fixture("done"),
    ]);
    example(&home, &fake, "");
    home.write("notes.txt", "buy milk\n");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("what do my notes say?\r").unwrap();
    answer(&mut aw, "Allow read_file?", "a");
    expect(&mut aw, "press Enter to confirm");
    aw.send("\r").unwrap();
    expect(&mut aw, "milk**.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let again = |mode: &str| {
        let mut aw = spawn(
            &home,
            &["run", "--resume", "last", "-p", "read them again", "--approval", mode],
        );
        expect(&mut aw, "Done.");
        assert_eq!(exit_code(&mut aw), 0);
        tool_results(fake.requests().last().unwrap())
    };
    let reason = "only tools in the gate's allow list run (approval mode allowlist)";
    let refused = again("allowlist");
    assert_eq!(refused.matches(reason).count(), 1, "{refused}");
    let asked = again("ask");
    assert_eq!(asked.matches(reason).count(), 1, "only the run before: {asked}");
    assert_eq!(asked.matches("buy milk").count(), 2, "{asked}");
}

#[test]
fn a_message_given_with_a_resume_is_the_sessions_next_message_once() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done"), Reply::fixture("done"), Reply::fixture("done")]);
    example(&home, &fake, "");
    let mut aw = chat(&home);
    expect(&mut aw, PROMPT);
    aw.send("first\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let id = only_session(&home);
    let mut aw = spawn(&home, &["--resume", "last", "--message", "and then?"]);
    // The notice comes before the message, which starts a turn unasked.
    expect(&mut aw, &format!("resumed session {id}, 2 messages"));
    expect(&mut aw, "› and then?\r\n");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "(resumed)");
    assert_eq!(exit_code(&mut aw), 0);
    let second = fake.requests()[1].transcript();
    assert!(
        second.ends_with("user: text \"first\"\nassistant: text \"Done.\"\nuser: text \"and then?\""),
        "{second}"
    );

    // The message was that run's alone: resuming again sends nothing.
    let mut aw = spawn(&home, &["--resume", "last"]);
    expect(&mut aw, &format!("resumed session {id}, 4 messages"));
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn a_session_resumes_with_another_build_of_its_driver_and_says_so() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello"), Reply::fixture("done")]);
    let components = home.root().join("components");
    std::fs::create_dir(&components).unwrap();
    for entry in std::fs::read_dir(aw_test::components_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "wasm") {
            std::fs::copy(&path, components.join(path.file_name().unwrap())).unwrap();
        }
    }
    let vars = [("AW_DEV_COMPONENTS", components.to_str().unwrap())];
    example(&home, &fake, "");
    let mut aw = spawn_with(&home, &[], &vars);
    expect(&mut aw, PROMPT);
    aw.send("hi\r").unwrap();
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "session ");
    assert_eq!(exit_code(&mut aw), 0);

    let driver = components.join("aw_driver_default.wasm");
    let mut rebuilt = std::fs::read(&driver).unwrap();
    rebuilt.extend_from_slice(b"\x00\x05\x04test");
    std::fs::write(&driver, rebuilt).unwrap();
    let id = only_session(&home);
    // Said once: the record then holds the new one.
    let mut aw = spawn_with(&home, &["--resume", &id], &vars);
    expect(&mut aw, "the driver changed since this session last ran");
    expect(&mut aw, PROMPT);
    aw.send("thanks\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    expect(&mut aw, "(resumed)");
    assert_eq!(exit_code(&mut aw), 0);
    let mut aw = spawn_with(&home, &["--resume", &id], &vars);
    let start = match aw.expect(PROMPT) {
        Ok(found) => String::from_utf8_lossy(found.before()).into_owned(),
        Err(error) => fail(&mut aw, &format!("waiting for the prompt: {error}")),
    };
    assert!(start.contains("resumed session"), "{start}");
    assert!(!start.contains("driver changed"), "{start}");
    aw.send("\x04").unwrap();
    expect(&mut aw, "(resumed)");
    assert_eq!(exit_code(&mut aw), 0);
}

/// How long aw may take to exit once its terminal is closed.
const CLOSED_TIMEOUT: Duration = Duration::from_secs(20);

/// `aw` in a terminal whose window a test can close.
struct Window {
    session: Session,
    home: std::path::PathBuf,
    /// Where aw keeps its sessions, with their logs.
    sessions: std::path::PathBuf,
}

impl Window {
    /// `aw args` in a new window, without approving the working
    /// directory's `aw.toml`. Closing the window takes the shell that leads
    /// the terminal's session with it; the one that waits for aw survives,
    /// to tell how aw ended.
    fn open(home: &TestHome, args: &[&str]) -> Self {
        const SHELL: &str = r#"
(
    trap '' HUP
    /bin/sh -c 'echo $$ > "$HOME/aw-pid"; exec "$0" "$@"' "$0" "$@"
    echo "exit $?" > "$HOME/aw-exit"
)
:
"#;
        let aw = command_untrusted(home, args, &[]);
        let mut shell = std::process::Command::new("/bin/sh");
        shell
            .args(["-c", SHELL])
            .arg(aw.get_program())
            .args(aw.get_args())
            .env_clear()
            .envs(aw.get_envs().filter_map(|(name, value)| Some((name, value?))))
            .current_dir(home.work_dir());
        let mut session = Session::spawn(shell).unwrap();
        session.set_expect_timeout(Some(EXPECT_TIMEOUT));
        Self {
            session,
            home: home.user_home(),
            sessions: home.aw_home().join("state/sessions"),
        }
    }

    /// Sends `signal` to aw, and not to the shells.
    #[track_caller]
    fn signal(&self, signal: &str) {
        let pid = std::fs::read_to_string(self.home.join("aw-pid")).unwrap();
        let sent = std::process::Command::new("kill").args([signal, pid.trim()]).status();
        assert!(sent.unwrap().success());
    }

    /// Closes the window, and returns aw's exit code. aw gets `SIGHUP`, and
    /// then its terminal is gone. If it has not exited within
    /// [`CLOSED_TIMEOUT`] it is killed, and the test fails.
    #[track_caller]
    fn close(self) -> i32 {
        let Self {
            session,
            home,
            sessions,
        } = self;
        let pid = std::fs::read_to_string(home.join("aw-pid")).unwrap();
        // The session keeps the terminal's other side open until it is
        // dropped.
        drop(session);
        let deadline = Instant::now() + CLOSED_TIMEOUT;
        loop {
            let status = std::fs::read_to_string(home.join("aw-exit")).unwrap_or_default();
            if let Some(code) = status.strip_prefix("exit ").and_then(|rest| rest.strip_suffix('\n')) {
                return code.parse().unwrap();
            }
            if Instant::now() > deadline {
                let doing = doing(pid.trim(), &sessions);
                let _ = std::process::Command::new("kill").args(["-9", pid.trim()]).status();
                panic!("aw did not exit within {CLOSED_TIMEOUT:?} of its terminal closing; killed it\n{doing}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// What the aw `pid` that does not end is doing, and the logs of its
/// `sessions`: whether it is busy or waits and, where the system can sample
/// a process (macOS), in which calls.
fn doing(pid: &str, sessions: &std::path::Path) -> String {
    let output = |program: &str, args: &[&str]| match std::process::Command::new(program).args(args).output() {
        Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
        Err(_) => String::new(),
    };
    let mut doing = output("ps", &["-o", "pid,ppid,pgid,stat,%cpu,time", "-p", pid]);
    let sample = output("sample", &[pid, "1", "-mayDie", "-file", "/dev/stdout"]);
    doing.push_str(sample.split("Binary Images:").next().unwrap_or_default());
    for session in std::fs::read_dir(sessions).into_iter().flatten().flatten() {
        for file in std::fs::read_dir(session.path()).into_iter().flatten().flatten() {
            let path = file.path();
            if path.ends_with("log.jsonl") {
                let log = std::fs::read(&path).unwrap_or_default();
                doing.push_str(&format!("{}:\n{}\n", path.display(), tail(&log)));
            }
        }
    }
    doing
}

/// The only session as `aw --resume last` finds it, with one more message:
/// what the model is sent.
fn resumed_with(home: &TestHome, fake: &FakeAnthropic, messages: &str) -> String {
    fake.push([Reply::fixture("done")]);
    let id = only_session(home);
    let mut aw = spawn(home, &["--resume", "last"]);
    expect(&mut aw, &format!("resumed session {id}, {messages}"));
    expect(&mut aw, PROMPT);
    aw.send("go on\r").unwrap();
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
    fake.requests().last().unwrap().transcript()
}

#[test]
fn closing_the_terminal_at_a_gate_question_declines_it_and_ends_the_saved_session() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    home.trust();
    home.write("notes.txt", "secret notes\n");
    let mut aw = Window::open(&home, &[]);
    expect(&mut aw.session, PROMPT);
    aw.session.send("read my notes\r").unwrap();
    expect(&mut aw.session, "Allow read_file?");
    expect(&mut aw.session, ASKING);
    assert_eq!(aw.close(), 0, "as at the end of input");
    assert_eq!(fake.requests().len(), 1, "the model is not asked again");

    let sent = resumed_with(&home, &fake, "3 messages");
    assert!(sent.contains(r#"user: text "read my notes""#), "{sent}");
    assert!(sent.contains("tool_result error"), "the call has a result: {sent}");
    assert!(!sent.contains("secret notes"), "the tool did not run: {sent}");
}

#[test]
fn closing_the_terminal_at_a_step_approval_declines_it_and_ends_the_chat() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    let writable = manifest(&home);
    home.write(
        "aw.toml",
        &edit(&writable, FS_GRANT, &FS_GRANT.replace("\"rw\"", "\"ro\"")),
    );
    home.trust();
    home.write("notes.txt", "notes\n");
    let mut aw = Window::open(&home, &[]);
    expect(&mut aw.session, PROMPT);
    aw.session.send("read my notes\r").unwrap();
    expect(&mut aw.session, "Allow read_file?");
    expect(&mut aw.session, "path = \"notes.txt\"");
    home.write("aw.toml", &writable);
    // A `SIGHUP` with the terminal still there is a reload.
    aw.signal("-HUP");
    let steps = steps_until(&mut aw.session, &fake, "These changes widen what the agent can do");
    expect(&mut aw.session, "Apply?");
    assert_eq!(aw.close(), 0);
    assert_eq!(fake.requests().len(), steps, "the model is not asked again");
}

#[test]
fn closing_the_terminal_during_a_turn_stops_the_turn_and_ends_the_saved_session() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done").after(Duration::from_secs(60))]);
    example(&home, &fake, "");
    home.trust();
    let mut aw = Window::open(&home, &[]);
    expect(&mut aw.session, PROMPT);
    aw.session.send("take your time\r").unwrap();
    expect(&mut aw.session, "\x1b[2K› ");
    let deadline = Instant::now() + EXPECT_TIMEOUT;
    while fake.requests().is_empty() {
        assert!(Instant::now() < deadline, "the model was never asked");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(aw.close(), 0);

    let sent = resumed_with(&home, &fake, "1 message");
    assert!(sent.contains(r#"user: text "take your time""#), "{sent}");
}

#[test]
fn closing_the_terminal_at_the_prompt_ends_the_chat() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    example(&home, &fake, "");
    home.trust();
    let mut aw = Window::open(&home, &[]);
    expect(&mut aw.session, PROMPT);
    assert_eq!(aw.close(), 0);
    only_session(&home);
}

#[test]
fn closing_the_terminal_at_a_question_of_a_one_shot_run_ends_it_with_an_error() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes")]);
    example(&home, &fake, "");
    home.trust();
    let mut aw = Window::open(&home, &["-p", "read my notes"]);
    expect(&mut aw.session, "Allow read_file?");
    assert_eq!(aw.close(), 2, "nobody can answer: AW0501");
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn closing_the_terminal_at_a_setup_picker_ends_aw_with_nothing_saved() {
    let home = TestHome::new();
    let mut aw = Window::open(&home, &["init"]);
    expect(&mut aw.session, "Model provider");
    expect(&mut aw.session, "OpenAI");
    assert_eq!(aw.close(), 1, "AW0226");
    assert!(!home.aw_home().join("manifests").exists());
}

#[test]
fn a_chat_with_stdin_from_dev_tty_is_not_taken_for_one_whose_terminal_is_closed() {
    // As a git hook or an install script starts aw. macOS' `poll` calls this
    // open terminal invalid.
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("done")]);
    example(&home, &fake, "");
    home.trust();
    home.write("notes.txt", "notes\n");
    let aw = command_untrusted(&home, &[], &[]);
    let mut shell = std::process::Command::new("/bin/sh");
    shell
        .args(["-c", r#"exec "$0" < /dev/tty"#])
        .arg(aw.get_program())
        .env_clear()
        .envs(aw.get_envs().filter_map(|(name, value)| Some((name, value?))))
        .current_dir(home.work_dir());
    let mut aw = Session::spawn(shell).unwrap();
    aw.set_expect_timeout(Some(EXPECT_TIMEOUT));
    expect(&mut aw, PROMPT);
    aw.send("read my notes\r").unwrap();
    answer(&mut aw, "Allow read_file?", "y");
    expect(&mut aw, "Done.");
    expect(&mut aw, PROMPT);
    aw.send("\x04").unwrap();
    assert_eq!(exit_code(&mut aw), 0);
    assert_eq!(fake.requests().len(), 2);
}
