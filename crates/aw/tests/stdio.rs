//! End-to-end tests of stdio mode (`aw -s`) with
//! `examples/openresponses.toml`: a client holding a session over the
//! binary's stdin and stdout, against a fake Anthropic API. Every stdout
//! line is checked against the Open Responses schema, and stderr is JSONL.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use aw_test::openresponses::check_line;
use aw_test::{FakeAnthropic, Reply, TestHome};
use common::{aw, example_file};
use serde_json::{Value, json};

/// `examples/openresponses.toml` talking to `fake`.
fn manifest(home: &TestHome, fake: &FakeAnthropic) {
    example_file(
        home,
        "openresponses.toml",
        &[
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
        ],
        "",
    );
}

/// How long one exchange may take: from the wait for an answer to its last
/// line. The first run compiles every component.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(180);

/// How long aw may take to exit, and to close its output, once it is told to.
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);

/// A client of `aw -s`: its stdin, and its stdout and stderr lines, both
/// read as they come so that aw never waits for room in a pipe.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    errors: Receiver<String>,
    seen: Vec<Value>,
}

/// The lines of `pipe`, read on a thread until it closes.
fn lines(pipe: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

impl Client {
    fn start(home: &TestHome) -> Self {
        // The working directory's `aw.toml` is the test's own.
        home.trust();
        let mut command = Command::new(assert_cmd::cargo::cargo_bin("aw"));
        command
            .arg("-s")
            .env_clear()
            .env("AW_HOME", home.aw_home())
            .env("HOME", home.user_home())
            .env("LANG", "C.UTF-8")
            .env("ANTHROPIC_API_KEY", "sk-test")
            .env("AW_DEV_COMPONENTS", aw_test::components_dir())
            .current_dir(home.work_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = lines(child.stdout.take().unwrap());
        let stderr = lines(child.stderr.take().unwrap());
        Self {
            child,
            stdin,
            lines: stdout,
            errors: stderr,
            seen: Vec::new(),
        }
    }

    fn send(&mut self, line: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// The lines up to and including the first of type `kind`, each
    /// checked against the schema, all within [`EXCHANGE_TIMEOUT`].
    fn until(&mut self, kind: &str) -> Vec<Value> {
        let deadline = Instant::now() + EXCHANGE_TIMEOUT;
        let mut lines = Vec::new();
        loop {
            let line = match self.lines.recv_timeout(left(deadline)) {
                Ok(line) => line,
                Err(error) => self.fail(&format!("waiting for {kind} after {lines:?}: {error}")),
            };
            let value = check_line(&line).unwrap_or_else(|error| panic!("{error}"));
            self.seen.push(value.clone());
            let done = value["type"] == kind;
            lines.push(value);
            if done {
                return lines;
            }
        }
    }

    /// The last line up to the first of type `kind`.
    fn last(&mut self, kind: &str) -> Value {
        self.until(kind).pop().unwrap()
    }

    /// Closes stdin; the exit code, after any remaining stdout lines are
    /// checked, and stderr.
    fn finish(mut self) -> (Option<i32>, String) {
        drop(self.stdin.take());
        self.wait()
    }

    /// The exit code, after any remaining stdout lines are checked, and
    /// stderr, all within [`EXIT_TIMEOUT`].
    fn wait(mut self) -> (Option<i32>, String) {
        let deadline = Instant::now() + EXIT_TIMEOUT;
        loop {
            match self.lines.recv_timeout(left(deadline)) {
                Ok(line) => check_line(&line).unwrap_or_else(|error| panic!("{error}")),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => self.fail("aw did not close its stdout"),
            };
        }
        let mut stderr = String::new();
        loop {
            match self.errors.recv_timeout(left(deadline)) {
                Ok(line) => {
                    stderr.push_str(&line);
                    stderr.push('\n');
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => self.fail(&format!("aw did not close its stderr:\n{stderr}")),
            }
        }
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return (status.code(), stderr);
            }
            if left(deadline).is_zero() {
                self.fail(&format!("aw did not exit; its stderr:\n{stderr}"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kills aw and panics with `message` and the stderr not read yet.
    fn fail(&mut self, message: &str) -> ! {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let stderr: Vec<String> = self.errors.try_iter().collect();
        panic!("{message}\n--- aw's stderr:\n{}", stderr.join("\n"))
    }
}

/// What is left until `deadline`; zero once it has passed.
fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn create(input: &str, previous: Option<&Value>) -> Value {
    let mut line = json!({"type": "response.create", "input": input});
    if let Some(previous) = previous {
        line["previous_response_id"] = previous.clone();
    }
    line
}

/// Every stderr line is a JSON log record.
fn assert_jsonl(stderr: &str) {
    for line in stderr.lines() {
        let record: Value = serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}"));
        assert!(record["level"].is_string() && record["message"].is_string(), "{line}");
    }
}

#[test]
fn one_request_on_stdin_streams_a_response_and_exits_0() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("summary")]);
    manifest(&home, &fake);
    let output = aw(&home)
        .arg("-s")
        .env("ANTHROPIC_API_KEY", "sk-test")
        .write_stdin(format!("{}\n", create("what do my notes say?", None)))
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| check_line(line).unwrap_or_else(|error| panic!("{error}")))
        .collect();
    assert_eq!(lines[0]["type"], "response.created");
    let last = lines.last().unwrap();
    assert_eq!(last["type"], "response.completed");
    assert_eq!(
        last["response"]["output"][0]["content"][0]["text"],
        "The notes say **buy milk**."
    );
    assert_jsonl(&stderr);
}

#[test]
fn a_client_holds_three_turns_and_bad_lines_are_answered_with_errors() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::fixture("summary"),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    manifest(&home, &fake);
    let mut client = Client::start(&home);
    client.send(&create("one", None));
    let first = client.last("response.completed")["response"]["id"].clone();
    client.send(&create("two", Some(&first)));
    let second = client.last("response.completed")["response"]["id"].clone();
    assert_ne!(first, second);

    client.send_raw("this is not json");
    let error = client.last("error");
    assert_eq!(error["error"]["code"], "invalid_request");
    client.send(&create("three", Some(&first)));
    let error = client.last("error");
    assert_eq!(error["status"], 404);
    assert_eq!(error["error"]["code"], "previous_response_not_found");

    client.send(&create("three", Some(&second)));
    let third = client.last("response.completed");
    assert_eq!(third["response"]["previous_response_id"], second);
    let (code, stderr) = client.finish();
    assert_eq!(code, Some(0), "{stderr}");
    assert_jsonl(&stderr);
    assert_eq!(fake.requests().len(), 3);
    assert!(fake.requests()[2].transcript().contains("user: text \"one\""));
}

#[test]
fn a_failed_response_cannot_be_continued() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("overloaded_midway"), Reply::fixture("done")]);
    manifest(&home, &fake);
    let mut client = Client::start(&home);
    client.send(&create("one", None));
    let failed = client.last("response.failed")["response"]["id"].clone();
    client.send(&create("two", Some(&failed)));
    assert_eq!(client.last("error")["error"]["code"], "previous_response_not_found");
    client.send(&create("two", None));
    assert_eq!(client.last("response.completed")["response"]["status"], "completed");
    let (code, stderr) = client.finish();
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn sigterm_mid_turn_ends_the_response_as_incomplete_and_exits_0() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::stall_after("summary", 3)]);
    manifest(&home, &fake);
    let mut client = Client::start(&home);
    client.send(&create("one", None));
    client.until("response.output_text.delta");
    let status = Command::new("kill")
        .args(["-TERM", &client.child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let incomplete = client.last("response.incomplete");
    assert_eq!(incomplete["response"]["incomplete_details"]["reason"], "interrupted");
    let (code, stderr) = client.wait();
    assert_eq!(code, Some(0), "{stderr}");
    assert_jsonl(&stderr);
}

#[test]
fn stdio_cannot_be_given_with_a_prompt() {
    let home = TestHome::new();
    let output = aw(&home).args(["-s", "-p", "hi"]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(stderr.contains("AW0500"), "{stderr}");
    assert!(
        stderr.contains("-s/--stdio cannot be given with -p/--prompt"),
        "{stderr}"
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn a_resumed_session_continues_its_last_response() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("summary"), Reply::fixture("done")]);
    manifest(&home, &fake);
    let mut client = Client::start(&home);
    client.send(&create("one", None));
    let first = client.last("response.completed")["response"]["id"].clone();
    let (code, stderr) = client.finish();
    assert_eq!(code, Some(0), "{stderr}");

    let output = aw(&home)
        .args(["-s", "--resume", "last"])
        .env("ANTHROPIC_API_KEY", "sk-test")
        .write_stdin(format!("{}\n", create("two", Some(&first))))
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert_jsonl(&stderr);
    assert!(stderr.contains("resumed session "), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("response.completed"), "{stdout}");
    assert!(fake.requests()[1].transcript().contains("user: text \"one\""));
}
