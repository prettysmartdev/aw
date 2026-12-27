//! `examples/journal.toml` with the service of `examples/journal-service.rs`,
//! each a process of its own: runs of `aw -p` that are killed and started
//! again, runs that have to stop, runs that carry on a conversation on
//! another machine, and the examples of the protocol page.
//!
//! Every kill comes at a known point. The journal's requests go through a
//! [`Wire`], which kills `aw` when a named request arrives, before or after
//! the service has it, and never answers that request. `aw` acts on nothing
//! before it has the answer, so what it had done by then is always the same.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use aw_test::{FakeAnthropic, Reply, TestHome, component};
use common::{RUN_TIMEOUT, aw, aw_process, example_file};
use serde_json::{Value, json};

const TOKEN: &str = "t0k3n-of-this-run";

/// How long one request to the service may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// What the model is told of a call whose outcome nobody knows.
const UNKNOWN: &str =
    "This call was cut off before its result was stored. It may have taken effect. Check before you try it again.";

/// `examples/journal-service.rs` as a process, killed when dropped.
struct Service {
    process: Child,
    address: String,
    log: PathBuf,
}

impl Service {
    fn start(home: &TestHome) -> Self {
        Self::start_in(home, &home.root().join("journal"))
    }

    /// The same, with its runs in `directory`.
    fn start_in(home: &TestHome, directory: &Path) -> Self {
        // Beside `aw`, wherever cargo or the test archive put it.
        let aw = assert_cmd::cargo::cargo_bin("aw");
        let program = aw.with_file_name(format!("journal-service{}", std::env::consts::EXE_SUFFIX));
        assert!(
            program.is_file(),
            "{} is missing: test the whole workspace, or run `cargo build -p aw-test` first",
            program.display()
        );
        let log = home.root().join("service.log");
        let mut process = Command::new(program)
            .arg(directory)
            .arg("127.0.0.1:0")
            .stdout(Stdio::piped())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap();
        // It says where it listens or exits, which ends the read too.
        let mut line = String::new();
        let stdout = process.stdout.take().unwrap();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let address = line.trim().strip_prefix("listening on http://").unwrap().to_string();
        Self { process, address, log }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    /// The service never gets the request.
    Before,
    /// The service has done what the request asks.
    After,
}

type Victim = Arc<Mutex<Option<Child>>>;

#[derive(Default)]
struct Switchboard {
    /// The request to kill at, and which process.
    cut: Mutex<Option<(String, When, Victim)>>,
    /// The request to keep back, until this is taken away again.
    held: Mutex<Option<String>>,
    released: Condvar,
    /// Every request that came, as `begin model/1` or `history`, and its
    /// body.
    requests: Mutex<Vec<(String, Value)>>,
}

/// The way from `aw` to the service: a proxy on loopback.
struct Wire {
    address: String,
    board: Arc<Switchboard>,
}

impl Wire {
    fn to(service: &Service) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let board = Arc::new(Switchboard::default());
        let (shared, target) = (Arc::clone(&board), service.address.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (board, target) = (Arc::clone(&shared), target.clone());
                std::thread::spawn(move || board.pass(stream, &target));
            }
        });
        Self { address, board }
    }

    /// Kills `victim` when the request `line` arrives, once.
    fn cut(&self, line: &str, when: When, victim: &Victim) {
        *self.board.cut.lock().unwrap() = Some((line.to_string(), when, Arc::clone(victim)));
    }

    /// Keeps the request `line` from the service until [`Wire::release`].
    fn hold(&self, line: &str) {
        *self.board.held.lock().unwrap() = Some(line.to_string());
    }

    fn release(&self) {
        *self.board.held.lock().unwrap() = None;
        self.board.released.notify_all();
    }

    fn lines(&self) -> Vec<String> {
        let requests = self.board.requests.lock().unwrap();
        requests.iter().map(|(line, _)| line.clone()).collect()
    }

    /// The body of each `begin` so far.
    fn begins(&self) -> Vec<Value> {
        let requests = self.board.requests.lock().unwrap();
        let begins = requests.iter().filter(|(line, _)| line.starts_with("begin "));
        begins.map(|(_, body)| body.clone()).collect()
    }

    /// The keys of the model calls so far that have `part` in their input.
    fn sending(&self, part: &str) -> Vec<String> {
        let mut begins = self.begins();
        begins.retain(|begin| begin["kind"] == "model" && !begin["input"][part].is_null());
        begins
            .iter()
            .map(|begin| begin["key"].as_str().unwrap().to_string())
            .collect()
    }

    /// The key of each `begin` so far, with the hash a rerun has again: that
    /// of the conversation of a model call, or of the input of a tool call.
    fn hashes(&self) -> Vec<String> {
        let hash = |begin: &Value| match begin["kind"].as_str() {
            Some("model") => begin["input"]["messages"]["sha256"].to_string(),
            _ => begin["input_sha256"].to_string(),
        };
        let begins = self.begins();
        let lines = begins.iter().map(|begin| format!("{} {}", begin["key"], hash(begin)));
        lines.collect()
    }
}

impl Switchboard {
    fn pass(&self, mut stream: TcpStream, target: &str) {
        let Some((line, body, request)) = read_request(&stream) else {
            return;
        };
        self.requests.lock().unwrap().push((line.clone(), body));
        let held = self.held.lock().unwrap();
        drop(
            self.released
                .wait_while(held, |held| held.as_ref() == Some(&line))
                .unwrap(),
        );
        let cut = self.cut.lock().unwrap().take_if(|(at, ..)| *at == line);
        if let Some((_, When::Before, victim)) = &cut {
            return kill(victim);
        }
        // A service that is gone gives no answer, and neither does this.
        let Ok(answer) = exchange(target, &request) else {
            return;
        };
        if let Some((_, _, victim)) = &cut {
            return kill(victim);
        }
        let _ = stream.write_all(&answer);
    }
}

/// One request: what it is, as `begin model/1` or `history`, its body and all its bytes.
fn read_request(stream: &TcpStream) -> Option<(String, Value, Vec<u8>)> {
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).ok()?;
    let mut reader = BufReader::new(stream);
    let (mut bytes, mut length) = (Vec::new(), 0);
    loop {
        let start = bytes.len();
        reader.read_until(b'\n', &mut bytes).ok()?;
        let line = String::from_utf8_lossy(&bytes[start..]).to_lowercase();
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let head = String::from_utf8_lossy(&bytes).into_owned();
    let function = head.split(' ').nth(1)?.trim_start_matches("/v1/").to_string();
    let function = function.trim_start_matches("calls/");
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    bytes.extend(&body);
    if function == "history" {
        return Some((function.to_string(), Value::Null, bytes));
    }
    let body: Value = serde_json::from_slice(&body).ok()?;
    let line = format!("{function} {}", body["key"].as_str()?);
    Some((line, body, bytes))
}

fn exchange(target: &str, request: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut service = TcpStream::connect(target)?;
    service.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    service.write_all(request)?;
    let mut answer = Vec::new();
    service.read_to_end(&mut answer)?;
    Ok(answer)
}

/// Kills the process with `SIGKILL`, and returns once it is gone.
fn kill(victim: &Victim) {
    let mut victim = victim.lock().unwrap();
    let process = victim.as_mut().unwrap();
    process.kill().unwrap();
    process.wait().unwrap();
}

/// How a run of `aw` ended.
struct Ended {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// An agent of `examples/journal.toml`, whose model is `fake`.
struct Agent {
    home: TestHome,
    fake: FakeAnthropic,
    service: Service,
    wire: Wire,
    token: &'static str,
    /// How many runs it had.
    runs: AtomicUsize,
}

impl Agent {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        let home = TestHome::new();
        let fake = FakeAnthropic::start(replies);
        let service = Service::start(&home);
        let wire = Wire::to(&service);
        manifest(&home, &fake, &wire.address, "", "");
        Self {
            home,
            fake,
            service,
            wire,
            token: TOKEN,
            runs: AtomicUsize::default(),
        }
    }

    /// Runs `aw -p <prompt>` to its end, killed when `cut` says so.
    fn prompt(&self, prompt: &str, cut: Option<(&str, When)>) -> Ended {
        self.run(&["-p", prompt], cut)
    }

    /// Runs `aw` with `args` to its end, killed when `cut` says so.
    fn run(&self, args: &[&str], cut: Option<(&str, When)>) -> Ended {
        self.run_as(self.token, args, cut)
    }

    /// The same, with this token.
    fn run_as(&self, token: &str, args: &[&str], cut: Option<(&str, When)>) -> Ended {
        self.home.trust();
        // Of its own, since two runs can be under way.
        let run = self.runs.fetch_add(1, Ordering::Relaxed);
        let output = |name: &str| self.home.root().join(format!("{name}-{run}"));
        let (stdout, stderr) = (output("stdout"), output("stderr"));
        let mut command = aw_process(&self.home);
        command
            .args(args)
            .args(["--approval", "allow-all"])
            .env("AW_CACHE_DIR", aw_test::shared_cache_dir())
            .env("ANTHROPIC_API_KEY", "sk-test")
            .env("JOURNAL_TOKEN", token)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .stdin(Stdio::null())
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap());
        let victim = Victim::default();
        if let Some((line, when)) = cut {
            self.wire.cut(line, when, &victim);
        }
        // Held until the process is there to kill.
        let mut slot = victim.lock().unwrap();
        *slot = Some(command.spawn().unwrap());
        drop(slot);
        let deadline = Instant::now() + RUN_TIMEOUT;
        let status = loop {
            let mut slot = victim.lock().unwrap();
            let process = slot.as_mut().unwrap();
            if let Some(status) = process.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                process.kill().unwrap();
                panic!("aw did not end: {}", std::fs::read_to_string(&stderr).unwrap());
            }
            drop(slot);
            std::thread::sleep(Duration::from_millis(10));
        };
        let ended = Ended {
            status,
            stdout: std::fs::read_to_string(stdout).unwrap(),
            stderr: std::fs::read_to_string(stderr).unwrap(),
        };
        assert!(!ended.stderr.contains(token), "{}", ended.stderr);
        ended
    }

    /// Runs `go` and has it killed at the request `line`.
    fn killed(&self, line: &str, when: When) {
        let ended = self.prompt("go", Some((line, when)));
        assert_eq!(ended.status.code(), None, "not killed: {}", ended.stderr);
        assert_eq!(self.wire.lines().last().unwrap(), line);
    }

    /// Runs `go` to its answer.
    fn finished(&self) -> Ended {
        let ended = self.prompt("go", None);
        assert!(ended.status.success(), "{}", ended.stderr);
        assert_eq!(ended.stdout, "Done.\n");
        ended
    }

    /// Runs `prompt`, which fails, and returns the error and its fix.
    fn failed(&self, prompt: &str) -> String {
        self.stopped(&["-p", prompt])
    }

    /// Runs `aw` with `args`, which fails, and returns the error and its fix.
    fn stopped(&self, args: &[&str]) -> String {
        let ended = self.run(args, None);
        assert_eq!(ended.status.code(), Some(1), "{}", ended.stderr);
        assert_eq!(ended.stdout, "");
        let at = ended
            .stderr
            .find("error[")
            .unwrap_or_else(|| panic!("{}", ended.stderr));
        ended.stderr[at..].to_string()
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.home.work_dir().join(name)).unwrap_or_default()
    }

    /// The last thing the model was told, as one line.
    fn told(&self) -> String {
        let requests = self.fake.requests();
        requests
            .last()
            .unwrap()
            .transcript()
            .lines()
            .last()
            .unwrap()
            .to_string()
    }
}

/// `examples/journal.toml` as the working directory's `aw.toml`, with the
/// journal at `address` and `config` added to it, and `extra` at the end.
fn manifest(home: &TestHome, fake: &FakeAnthropic, address: &str, config: &str, extra: &str) {
    let changes = [
        (
            "token = { env = \"JOURNAL_TOKEN\" } }",
            format!("token = {{ env = \"JOURNAL_TOKEN\" }}{config} }}"),
        ),
        ("127.0.0.1:7071", address.to_string()),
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
    example_file(home, "journal.toml", &changes, extra);
}

fn shell(command: &str) -> Reply {
    Reply::tool_use("shell", json!({ "command": command }))
}

/// Two steps that each add a line to `ledger`, then the answer. The scripted
/// model gives both calls one id, so the second has the key `toolu_09#2`.
fn two_steps() -> [Reply; 3] {
    [
        shell("echo one >> ledger"),
        shell("echo two >> ledger"),
        Reply::fixture("done"),
    ]
}

// ---- killed between two calls

/// Kills a run of [`two_steps`] between two of its calls and starts it again.
fn survives(line: &str, when: When, replayed: usize) {
    let agent = Agent::new(two_steps());
    agent.killed(line, when);
    let ended = agent.finished();
    assert_eq!(agent.file("ledger"), "one\ntwo\n", "each command ran once");
    assert_eq!(agent.fake.requests().len(), 3, "no answered request came again");
    let shown = ended
        .stderr
        .lines()
        .filter(|line| line.contains("ok (replayed, "))
        .count();
    assert_eq!(shown, replayed, "{}", ended.stderr);
}

#[test]
fn a_run_that_is_not_killed_makes_each_call_once() {
    let agent = Agent::new(two_steps());
    let ended = agent.finished();
    assert_eq!(agent.file("ledger"), "one\ntwo\n");
    assert_eq!(agent.fake.requests().len(), 3);
    assert!(!ended.stderr.contains("replayed"), "{}", ended.stderr);
    let calls = ["model/1", "toolu_09", "model/2", "toolu_09#2", "model/3"];
    let lines: Vec<String> = calls
        .iter()
        .flat_map(|key| [format!("begin {key}"), format!("end {key}")])
        .collect();
    assert_eq!(agent.wire.lines(), lines);
}

#[test]
fn killed_before_the_first_call() {
    survives("begin model/1", When::Before, 0);
    survives("begin model/1", When::After, 0);
}

#[test]
fn killed_between_the_first_answer_and_its_tool_call() {
    survives("end model/1", When::After, 0);
    survives("begin toolu_09", When::Before, 0);
}

#[test]
fn killed_between_a_tool_call_and_the_next_answer() {
    survives("end toolu_09", When::After, 1);
    survives("begin model/2", When::Before, 1);
    survives("begin model/2", When::After, 1);
}

#[test]
fn killed_between_the_second_answer_and_its_tool_call() {
    survives("end model/2", When::After, 1);
    survives("begin toolu_09#2", When::Before, 1);
}

#[test]
fn killed_before_the_last_answer() {
    survives("end toolu_09#2", When::After, 2);
    survives("begin model/3", When::Before, 2);
    survives("begin model/3", When::After, 2);
}

#[test]
fn killed_after_the_last_answer() {
    survives("end model/3", When::After, 2);
}

#[test]
fn a_run_killed_again_and_again_gets_to_its_end() {
    let agent = Agent::new(two_steps());
    for line in [
        "end model/1",
        "end toolu_09",
        "end model/2",
        "end toolu_09#2",
        "end model/3",
    ] {
        agent.killed(line, When::After);
    }
    agent.finished();
    assert_eq!(agent.file("ledger"), "one\ntwo\n");
    assert_eq!(agent.fake.requests().len(), 3);
}

#[test]
fn a_replayed_failure_shows_its_status_and_that_it_was_replayed() {
    let agent = Agent::new([shell("echo one >> ledger; exit 3"), Reply::fixture("done")]);
    agent.killed("end model/2", When::After);
    let ended = agent.finished();
    assert!(ended.stderr.contains("failed (exit 3, replayed, "), "{}", ended.stderr);
    assert_eq!(agent.file("ledger"), "one\n");
    assert_eq!(agent.fake.requests().len(), 2);
}

/// A replayed result says so to the user only: each call of the rerun has
/// the input it had, also after a result with a status of its own.
#[test]
fn a_rerun_asks_with_the_same_inputs() {
    let agent = Agent::new([
        shell("echo one >> ledger"),
        shell("echo two >> ledger; exit 3"),
        Reply::fixture("done"),
    ]);
    agent.finished();
    let first = agent.wire.hashes();
    assert_eq!(first.len(), 5);
    let ended = agent.finished();
    assert!(ended.stderr.contains("(exit 3, replayed, "), "{}", ended.stderr);
    assert_eq!(agent.wire.hashes()[first.len()..], first);
}

/// A long run sends each thing once: what a model call sends stays as small
/// as at the start, a tool's result is in the `end` of its call only, and the
/// service still has every request whole.
#[test]
fn a_long_run_sends_what_is_new() {
    const STEPS: usize = 12;
    // Each prints a thousand numbers of its own.
    let steps = (1..=STEPS).map(|step| shell(&format!("seq {step}000 {step}999")));
    let agent = Agent::new(steps.chain([Reply::fixture("done")]));
    let middle = |step: usize| format!("{step}500\\n{step}501");
    // Also in a rerun, whose results are replayed.
    for run in 0..2 {
        let before = agent.wire.lines().len();
        agent.finished();
        let requests = agent.wire.board.requests.lock().unwrap()[before..].to_vec();
        let models: Vec<usize> = requests
            .iter()
            .filter(|(line, _)| line.starts_with("begin model/"))
            .map(|(_, body)| body.to_string().len())
            .collect();
        assert_eq!(models.len(), STEPS + 1);
        // A key such as `toolu_09#12` is longer than the first.
        assert!(models[STEPS] < models[1] + 20, "{models:?}");
        for step in 1..=STEPS {
            let having: Vec<&str> = requests
                .iter()
                .filter(|(_, body)| body.to_string().contains(&middle(step)))
                .map(|(line, _)| line.as_str())
                .collect();
            let key = if step == 1 { String::new() } else { format!("#{step}") };
            let expected = if run == 0 {
                vec![format!("end toolu_09{key}")]
            } else {
                Vec::new()
            };
            assert_eq!(having, expected);
        }
    }
    let hashes = agent.wire.hashes();
    assert_eq!(hashes[..hashes.len() / 2], hashes[hashes.len() / 2..]);
    for part in ["system", "tools"] {
        assert_eq!(agent.wire.sending(part), ["model/1", "model/1"], "once in each run");
    }
    assert_eq!(agent.fake.requests().len(), STEPS + 1);

    let (status, last) = send(&agent.service, &format!("GET /requests/model/{}", STEPS + 1), "");
    assert_eq!(status, 200, "{last}");
    let last: Value = serde_json::from_str(&last).unwrap();
    // The prompt, and an answer and a result for each step.
    assert_eq!(last["messages"].as_array().unwrap().len(), 1 + 2 * STEPS);
    assert_eq!(
        last["tools"].as_array().unwrap()[0]["name"].as_str().map(str::is_empty),
        Some(false)
    );
    let entry = std::fs::read_dir(agent.home.root().join("journal")).unwrap().next();
    let kept = std::fs::read_to_string(entry.unwrap().unwrap().path()).unwrap();
    for step in 1..=STEPS {
        assert!(last.to_string().contains(&middle(step)), "step {step}");
        assert_eq!(kept.matches(&middle(step)).count(), 1, "step {step}");
    }
}

/// A resumed session has a new instance of the hook, which sends the
/// conversation once, and still names the results the service has.
#[test]
fn a_resumed_session_sends_its_conversation_once_and_no_result_again() {
    let done = || Reply::fixture("done");
    let agent = Agent::new([shell("seq 1000 1999"), done(), done()]);
    agent.finished();
    let ended = agent.run(&["--resume", "last", "-p", "go on"], None);
    assert!(ended.status.success(), "{}", ended.stderr);
    let begins = agent.wire.begins();
    let messages = &begins.last().unwrap()["input"]["messages"];
    assert_eq!(messages["base"], Value::Null);
    let new = messages["new"].as_array().unwrap();
    assert_eq!(new.len(), 5, "{messages}");
    assert_eq!(
        new[2]["parts"][0],
        json!({"type": "tool-result", "call-id": "toolu_09", "stored": "toolu_09"})
    );
}

/// Another service, or another run of the same one, has none of the results
/// of the session it is asked to go on with, so they are sent to it.
#[test]
fn a_session_resumed_with_another_journal_sends_its_results_again() {
    let done = || Reply::fixture("done");
    let agent = Agent::new([shell("seq 1000 1999"), done(), done(), shell("seq 2000 2999"), done()]);
    agent.finished();
    let go_on = |token: &str| {
        let before = agent.wire.begins().len();
        let ended = agent.run_as(token, &["--resume", "last", "-p", "go on"], None);
        assert!(ended.status.success(), "{}", ended.stderr);
        agent.wire.begins().split_off(before)
    };
    let part = |begin: &Value, at: usize| {
        let messages = &begin["input"]["messages"];
        assert_eq!(messages["base"], Value::Null);
        messages["new"][at]["parts"][0].clone()
    };
    let begins = go_on("another-token");
    assert_eq!(begins[0]["key"], "model/3");
    let first = part(&begins[0], 2);
    assert!(
        first["content"][0]["text"].as_str().unwrap().contains("1500\n1501"),
        "{first}"
    );

    // Another service, with the first token again.
    let root = agent.home.root().join("second");
    let service = Service::start_in(&agent.home, &root);
    let wire = Wire::to(&service);
    manifest(&agent.home, &agent.fake, &wire.address, "", "");
    let agent = Agent { service, wire, ..agent };
    let ended = agent.run(&["--resume", "last", "-p", "go on"], None);
    assert!(ended.status.success(), "{}", ended.stderr);
    let begins = agent.wire.begins();
    let keys: Vec<&str> = begins.iter().map(|begin| begin["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["model/4", "toolu_09#2", "model/5"]);
    assert_eq!(part(&begins[0], 2), first);
    // What this service has is named, and only that.
    let new = &begins[2]["input"]["messages"]["new"];
    assert_eq!(new[1]["parts"][0]["stored"], "toolu_09#2", "{new}");
    // Nothing the hook keeps on disk gives the token away.
    let state = Command::new("grep")
        .args(["-r", "-l", TOKEN])
        .arg(agent.home.root())
        .output()
        .unwrap();
    assert_eq!((state.status.code(), state.stdout.as_slice()), (Some(1), &b""[..]));
}

// ---- killed during a call

/// Kills a run while its first call, to `call`, is under way, restarts it and
/// returns what the model was told of the call.
fn cut_off(call: Reply, when: When, line: &str, prepare: impl Fn(&Agent), between: impl Fn(&Agent)) -> (Agent, String) {
    let agent = Agent::new([call, Reply::fixture("done")]);
    prepare(&agent);
    agent.killed(line, when);
    between(&agent);
    agent.finished();
    assert_eq!(agent.fake.requests().len(), 2);
    let told = agent.told();
    (agent, told)
}

#[test]
fn a_command_cut_off_after_it_ran_is_left_to_the_model() {
    let agent = Agent::new([
        shell("echo one >> ledger"),
        // Told to check first, the model does, and sees that it had run.
        Reply::tool_use("read_file", json!({"path": "ledger"})),
        Reply::fixture("done"),
    ]);
    agent.killed("end toolu_09", When::Before);
    assert_eq!(agent.file("ledger"), "one\n");
    agent.finished();
    let requests = agent.fake.requests();
    assert_eq!(requests.len(), 3);
    let first = requests[1].transcript();
    assert!(first.contains(&format!("tool_result error \"{UNKNOWN}")), "{first}");
    assert!(agent.told().contains("one"), "{}", agent.told());
    assert_eq!(agent.file("ledger"), "one\n", "it did not run again");
}

#[test]
fn a_command_cut_off_before_it_ran_is_left_to_the_model_too() {
    let nothing = |_: &Agent| {};
    let call = shell("echo one >> ledger");
    let (agent, told) = cut_off(call, When::After, "begin toolu_09", nothing, nothing);
    assert!(told.contains(UNKNOWN), "{told}");
    assert_eq!(agent.file("ledger"), "");
}

#[test]
fn a_read_that_was_cut_off_runs_again() {
    let call = Reply::tool_use("read_file", json!({"path": "notes.txt"}));
    let write = |text: &'static str| move |agent: &Agent| drop(agent.home.write("notes.txt", text));
    let (_, told) = cut_off(call, When::Before, "end toolu_09", write("first\n"), write("second\n"));
    assert!(told.contains("second"), "{told}");
}

#[test]
fn a_whole_file_write_that_was_cut_off_runs_again() {
    let remove = |agent: &Agent| std::fs::remove_file(agent.home.work_dir().join("a.txt")).unwrap();
    let call = Reply::write_file("a.txt", "whole");
    let (agent, told) = cut_off(call, When::Before, "end toolu_09", |_| {}, remove);
    assert!(!told.contains(UNKNOWN), "{told}");
    assert_eq!(agent.file("a.txt"), "whole");
}

#[test]
fn an_answer_that_was_not_stored_is_asked_for_again() {
    let [first, second, done] = two_steps();
    let agent = Agent::new([first.clone(), first, second, done]);
    agent.killed("end model/1", When::Before);
    agent.finished();
    assert_eq!(agent.fake.requests().len(), 4);
    assert_eq!(agent.file("ledger"), "one\ntwo\n");
}

/// What a killed run had sent can arrive after the run was started again.
#[test]
fn a_late_result_of_a_killed_run_does_not_change_what_the_new_one_was_told() {
    let agent = Agent::new([shell("echo one >> ledger"), Reply::fixture("done")]);
    agent.killed("end toolu_09", When::Before);
    let late = agent.wire.board.requests.lock().unwrap().last().unwrap().1.to_string();
    agent.finished();
    let first = agent.wire.hashes();
    let (status, answer) = post(&agent.service, "end", &late);
    assert_eq!(status, 409, "{answer}");
    agent.finished();
    // The rerun asked the same as the run before it, to the end.
    let hashes = agent.wire.hashes();
    assert_eq!(hashes[hashes.len() - 3..], first[first.len() - 3..]);
    assert_eq!(agent.fake.requests().len(), 2);
}

/// Carries on the session of a run that was killed, with a model that makes
/// another call with the same id, which must not reach the journal.
fn refuses_to_be_resumed(agent: &Agent, at: &str) {
    let (asked, answered) = (agent.wire.lines().len(), agent.fake.requests().len());
    let error = agent.stopped(&["--resume", "last", "-p", "go on"]);
    assert!(
        error.contains("was lost during an earlier tool call, so this run cannot go on; start it again"),
        "{at}: {error}"
    );
    assert_eq!(agent.wire.lines().len(), asked, "{at}");
    assert_eq!(agent.fake.requests().len(), answered, "{at}");
}

/// The session's own call has no result in the journal, so carrying it on
/// would leave a gap. The run is started again instead. That holds from
/// before the service is asked about the call.
#[test]
fn a_session_killed_during_a_tool_call_cannot_be_resumed() {
    for (line, when) in [
        ("begin toolu_09", When::Before),
        ("begin toolu_09", When::After),
        ("end toolu_09", When::Before),
        ("end toolu_09", When::After),
    ] {
        let agent = Agent::new(two_steps());
        agent.killed(line, when);
        refuses_to_be_resumed(&agent, line);
    }
}

/// The session does not have the stored result yet, and would take it for
/// that of its next call.
#[test]
fn a_rerun_killed_while_a_tool_call_is_replayed_cannot_be_resumed() {
    let agent = Agent::new(two_steps());
    agent.finished();
    agent.killed("begin toolu_09", When::After);
    refuses_to_be_resumed(&agent, "replay");
    agent.finished();
    assert_eq!(agent.file("ledger"), "one\ntwo\n");
}

// ---- a rerun that differs

#[test]
fn a_run_that_edits_its_own_system_prompt_is_replayed() {
    let agent = Agent::new([
        Reply::write_file("AGENTS.md", "Be kind."),
        shell("echo one >> ledger"),
        Reply::fixture("done"),
    ]);
    agent.home.write("AGENTS.md", "Be brief.");
    let project = format!(
        "\n[[hook]]\nname = \"project\"\nkind = \"context\"\npath = '{}'\nconfig = {{ file = \"AGENTS.md\" }}\npermissions = {{ fs = [{{ host = \"{{cwd}}\", mode = \"ro\" }}] }}\n",
        component("aw-context-system").display()
    );
    manifest(&agent.home, &agent.fake, &agent.wire.address, "", &project);
    agent.killed("end toolu_09#2", When::After);
    agent.finished();
    let requests = agent.fake.requests();
    assert_eq!(requests.len(), 3);
    let asked: Vec<String> = requests.iter().map(aw_test::Request::transcript).collect();
    assert!(
        asked[0].contains("Be brief.") && asked[1].contains("system: Be kind."),
        "{asked:?}"
    );
    assert_eq!(agent.file("ledger"), "one\n");
    let log = agent.service.log();
    assert_eq!(
        log, "model/1: `system` differs from the recorded call; replaying it\n",
        "only the first answer was asked for with the old prompt"
    );
    // The first run sent the prompt again once it had changed, the second
    // started with the new one.
    assert_eq!(agent.wire.sending("system"), ["model/1", "model/2", "model/1"]);
    assert_eq!(agent.wire.sending("tools"), ["model/1", "model/1"]);
}

#[test]
fn another_prompt_with_the_same_token_is_refused() {
    let agent = Agent::new([Reply::fixture("done")]);
    agent.finished();
    let error = agent.failed("something else");
    let reason = "it answered HTTP 409: this run asks for something else than the recorded one: the conversation of call model/1 differs";
    assert!(error.contains(reason), "{error}");
    assert_eq!(agent.fake.requests().len(), 1);
}

/// Two runs share a token by mistake, and the second asks its question while
/// the model still thinks about that of the first. The answer is stored for
/// the question it answers, not for the last one asked.
#[test]
fn an_answer_is_never_replayed_to_another_question() {
    let agent = Agent::new([Reply::fixture("done")]);
    agent.wire.hold("end model/1");
    std::thread::scope(|scope| {
        let first = scope.spawn(|| agent.finished());
        let deadline = Instant::now() + RUN_TIMEOUT;
        while !agent.wire.lines().contains(&"end model/1".to_string()) {
            assert!(Instant::now() < deadline, "no answer: {:?}", agent.wire.lines());
            std::thread::sleep(Duration::from_millis(10));
        }
        // It is let through, and ends before it has an answer of its own.
        let other = agent.prompt("something else", Some(("begin model/1", When::After)));
        assert_eq!(other.status.code(), None, "not killed: {}", other.stderr);
        agent.wire.release();
        first.join().unwrap();
    });
    let error = agent.failed("something else");
    let reason = "it answered HTTP 409: this run asks for something else than the recorded one: the conversation of call model/1 differs";
    assert!(error.contains(reason), "{error}");
    agent.finished();
    assert_eq!(agent.fake.requests().len(), 1, "the first run's own answer came again");
}

// ---- a run whose journal is gone

#[test]
fn a_run_without_its_service_stops_before_the_first_call() {
    let mut agent = Agent::new([]);
    agent.service.process.kill().unwrap();
    agent.service.process.wait().unwrap();
    manifest(&agent.home, &agent.fake, &agent.service.address, "", "");
    let error = agent.failed("go");
    let address = &agent.service.address;
    let expected = format!(
        "error[AW0204]: driver `driver` failed: the call did not run, because the journal at http://{address} did not accept it: "
    );
    assert!(error.starts_with(&expected), "{error}");
    assert!(error.contains("\nhelp: "), "{error}");
    assert!(agent.fake.requests().is_empty());
}

#[test]
fn a_run_whose_service_dies_during_a_tool_call_stops() {
    let Agent {
        home,
        fake,
        mut service,
        wire,
        token,
        runs,
    } = Agent::new(two_steps());
    // The proxy kills the service instead of `aw`.
    let process = std::mem::replace(&mut service.process, Command::new("true").spawn().unwrap());
    let victim: Victim = Arc::new(Mutex::new(Some(process)));
    wire.cut("end toolu_09", When::Before, &victim);
    manifest(&home, &fake, &wire.address, ", timeout_ms = 1000", "");
    let agent = Agent {
        home,
        fake,
        service,
        wire,
        token,
        runs,
    };
    let error = agent.failed("go");
    let expected = format!(
        "error[AW0204]: driver `driver` failed: the journal at http://{} was lost during an earlier tool call, so this run cannot go on; start it again",
        agent.wire.address
    );
    assert!(error.starts_with(&expected), "{error}");
    assert_eq!(agent.fake.requests().len(), 1, "the model was not asked again");
    assert_eq!(agent.file("ledger"), "one\n");
}

// ---- a conversation carried on

const HISTORY: &str = ", history = true";

/// Moves `agent` to a machine that has seen nothing of it: a new home and
/// working directory, a model that gives `replies`, and the token of
/// another run. The service goes on, with its files in the returned home.
fn on_another_machine(
    agent: Agent,
    token: &'static str,
    replies: impl IntoIterator<Item = Reply>,
) -> (Agent, TestHome) {
    let (home, fake) = (TestHome::new(), FakeAnthropic::start(replies));
    manifest(&home, &fake, &agent.wire.address, HISTORY, "");
    let moved = Agent {
        home,
        fake,
        token,
        ..agent
    };
    (moved, agent.home)
}

/// What the model was asked in each request, without the system prompt.
fn conversations(agent: &Agent) -> Vec<Vec<String>> {
    let requests = agent.fake.requests();
    let transcripts = requests.iter().map(aw_test::Request::transcript);
    let messages = |text: String| {
        let lines = text.lines().filter(|line| !line.starts_with("system: "));
        lines.map(str::to_string).collect()
    };
    transcripts.map(messages).collect()
}

/// The first run of a conversation: a command, and the answer.
fn first_run(replies: impl IntoIterator<Item = Reply>) -> Agent {
    let mut agent = Agent::new(replies);
    agent.token = "t0k3n.1";
    agent
}

const FIRST: [&str; 4] = [
    "user: text \"go\"",
    "assistant: tool_use shell {\"command\":\"echo one\"}",
    "user: tool_result \"one\"",
    "assistant: text \"Done.\"",
];

#[test]
fn a_new_session_carries_on_a_conversation_another_machine_had() {
    let agent = first_run([shell("echo one"), Reply::fixture("done")]);
    agent.finished();
    let (agent, _first) = on_another_machine(agent, "t0k3n.2", [Reply::fixture("done")]);
    let ended = agent.prompt("and now?", None);
    assert!(ended.status.success(), "{}", ended.stderr);
    assert_eq!(ended.stdout, "Done.\n");
    let expected = [&FIRST[..], &["user: text \"and now?\""]].concat();
    assert_eq!(conversations(&agent), std::slice::from_ref(&expected));

    // And a third one has both.
    let (agent, _second) = on_another_machine(agent, "t0k3n.3", [Reply::fixture("done")]);
    agent.finished();
    let more = ["assistant: text \"Done.\"", "user: text \"go\""];
    assert_eq!(conversations(&agent), [[&expected[..], &more].concat()]);
}

#[test]
fn a_killed_run_that_carries_on_a_conversation_is_replayed() {
    let agent = first_run([shell("echo one"), Reply::fixture("done")]);
    agent.finished();
    let (agent, _first) = on_another_machine(agent, "t0k3n.2", two_steps());
    for (line, when) in [
        ("history", When::Before),
        ("history", When::After),
        ("end toolu_09", When::After),
        ("begin model/3", When::Before),
    ] {
        agent.killed(line, when);
    }
    let first = agent.wire.hashes();
    let ended = agent.finished();
    assert!(ended.stderr.contains("ok (replayed, "), "{}", ended.stderr);
    assert_eq!(agent.file("ledger"), "one\ntwo\n", "each command ran once");
    let asked = conversations(&agent);
    assert_eq!(asked.len(), 3, "no answered request came again");
    for conversation in &asked {
        assert_eq!(conversation[..5], [&FIRST[..], &["user: text \"go\""]].concat());
    }
    // The last run asked with the same inputs as the one before it, which
    // was killed at its fifth call.
    let hashes = agent.wire.hashes();
    assert_eq!(hashes[first.len()..], first[first.len() - 5..]);
}

/// The history crosses once, in the answer of the service: no model call has
/// a message of the run before in it, also after a kill of `aw` and of the
/// service, and the service still has the whole conversation.
#[test]
fn a_run_that_carries_on_a_conversation_does_not_send_it_back() {
    let agent = first_run([shell("seq 1000 1999"), Reply::fixture("done")]);
    agent.finished();
    let before = agent.wire.lines().len();
    let (mut agent, first) =
        on_another_machine(agent, "t0k3n.2", [shell("echo two >> ledger"), Reply::fixture("done")]);
    agent.killed("end toolu_09", When::After);
    let calls = agent.wire.lines().split_off(before);
    assert_eq!(
        calls,
        [
            "history",
            "begin model/1",
            "end model/1",
            "begin toolu_09",
            "end toolu_09"
        ]
    );
    let mut begins = agent.wire.begins();
    let hashes = agent.wire.hashes();
    // The service comes back with nothing but its files.
    agent.service = Service::start(&first);
    agent.wire = Wire::to(&agent.service);
    manifest(&agent.home, &agent.fake, &agent.wire.address, HISTORY, "");
    let ended = agent.finished();
    assert!(ended.stderr.contains("ok (replayed, "), "{}", ended.stderr);
    assert_eq!(agent.file("ledger"), "two\n", "the command ran once");
    assert_eq!(agent.fake.requests().len(), 2, "no answered request came again");
    assert_eq!(
        agent.wire.lines(),
        [
            "history",
            "begin model/1",
            "begin toolu_09",
            "begin model/2",
            "end model/2"
        ]
    );
    assert_eq!(agent.wire.hashes()[..2], hashes[hashes.len() - 2..]);

    // The model call and the tool call of the killed run, and the rerun's.
    let mut begins = begins.split_off(begins.len() - 2);
    begins.extend(agent.wire.begins());
    assert_eq!(begins.len(), 5);
    for begin in &begins {
        assert!(!begin.to_string().contains("1500\\n1501"), "{begin}");
    }
    for first in [&begins[0], &begins[2]] {
        let messages = &first["input"]["messages"];
        assert_eq!(messages["base"]["count"], 4);
        let prompt = json!([{"role": "user", "parts": [{"type": "text", "text": "go"}]}]);
        assert_eq!(messages["new"], prompt);
    }

    let (status, whole) = send_as(agent.token, &agent.service, "GET /requests/model/1", "");
    assert_eq!(status, 200, "{whole}");
    let whole: Value = serde_json::from_str(&whole).unwrap();
    let messages = whole["messages"].as_array().unwrap();
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant", "user"]);
    let result = messages[2]["parts"][0]["content"][0]["text"].as_str().unwrap();
    assert!(result.contains("1500\n1501"), "{result}");
    assert_eq!(messages[3]["parts"][0]["text"], "Done.");
}

#[test]
fn a_run_that_was_killed_for_good_is_carried_on_with_its_call_closed() {
    // Only the service can tell a call that began from one that did not.
    let not_run = "not run: the session ended before this call finished";
    for (line, ran, told) in [("end toolu_09", "one\n", UNKNOWN), ("begin toolu_09", "", not_run)] {
        let agent = first_run([shell("echo one >> ledger")]);
        agent.killed(line, When::Before);
        assert_eq!(agent.file("ledger"), ran);
        let (agent, _first) = on_another_machine(agent, "t0k3n.2", [Reply::fixture("done")]);
        agent.finished();
        assert_eq!(
            conversations(&agent),
            [[
                "user: text \"go\"",
                "assistant: tool_use shell {\"command\":\"echo one >> ledger\"}",
                &format!("user: tool_result error \"{told}\""),
                "user: text \"go\"",
            ]]
        );
        assert_eq!(agent.file("ledger"), "", "the command did not run here");
    }
}

#[test]
fn a_run_with_nothing_to_carry_on_stops() {
    let agent = Agent::new([]);
    let (agent, _first) = on_another_machine(agent, "t0k3n.2", []);
    let error = agent.failed("go");
    let expected = format!(
        "error[AW0204]: driver `driver` failed: the journal at http://{} did not give the history: it answered HTTP 409: the run before this one has no model call, so there is no conversation to carry on",
        agent.wire.address
    );
    assert!(error.starts_with(&expected), "{error}");
    assert!(agent.fake.requests().is_empty());
    assert_eq!(agent.wire.lines(), ["history"]);
}

// ---- check and inspect

/// The warnings of `aw check` about the working directory's `aw.toml`.
fn warnings(home: &TestHome) -> Vec<String> {
    let output = aw(home)
        .arg("check")
        .env("AW_CACHE_DIR", aw_test::shared_cache_dir())
        .env("ANTHROPIC_API_KEY", "sk-test")
        .env("JOURNAL_TOKEN", TOKEN)
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    );
    assert!(output.status.success(), "{stderr}");
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN), "{stdout}{stderr}");
    let warnings = stderr.lines().filter(|line| line.starts_with("warning:"));
    warnings.map(str::to_string).collect()
}

#[test]
fn check_warns_when_the_journal_stands_below_a_hook_it_should_record() {
    let home = TestHome::new();
    example_file(&home, "journal.toml", &[], "");
    assert_eq!(warnings(&home), Vec::<String>::new());

    let text = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    let start = text.find("[[hook]]\nname = \"journal\"").unwrap();
    let end = text.find("[[hook]]\nname = \"anthropic\"").unwrap();
    let (journal, retry) = text[start..end].split_at(text[start..end].find("[[hook]]\nname = \"retry\"").unwrap());
    home.write(
        "aw.toml",
        &format!("{}{retry}{journal}{}", &text[..start], &text[end..]),
    );
    assert_eq!(
        warnings(&home),
        [
            "warning: hook `journal` asks to stand first in the `model` stack, but `retry` stands above it, so it does not see the calls `retry` makes or answers itself; move its `[[hook]]` entry above `retry`"
        ]
    );
}

#[test]
fn inspect_shows_what_the_journal_takes_and_no_token() {
    let home = TestHome::new();
    let inspect = |args: &[&str]| {
        let output = aw(&home)
            .arg("inspect")
            .arg(component("aw-journal"))
            .args(args)
            .env("JOURNAL_TOKEN", TOKEN)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
        assert!(!text.contains(TOKEN), "{text}");
        text
    };
    let text = inspect(&[]);
    let (start, end) = (text.find("  config\n").unwrap(), text.find("  imports\n").unwrap());
    snapshot!("inspect_config", &text[start..end]);
    inspect(&["--json"]);
}

#[test]
fn check_refuses_a_list_of_plain_http_hosts() {
    let home = TestHome::new();
    example_file(&home, "journal.toml", &[], "");
    let text = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    let url = "url = \"http://127.0.0.1:7071\"";
    assert!(text.contains(url));
    let list = format!("{url}, plain_http_host = [\"journal.internal:7071\"]");
    home.write("aw.toml", &text.replace(url, &list));
    let output = aw(&home)
        .args(["check", "-m", "aw.toml"])
        .env("AW_CACHE_DIR", aw_test::shared_cache_dir())
        .env("ANTHROPIC_API_KEY", "sk-test")
        .env("JOURNAL_TOKEN", TOKEN)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains(TOKEN), "{stderr}");
    // Not what is said before it, which depends on the cache.
    snapshot!("a_list_of_plain_http_hosts", &stderr[stderr.find("error[").unwrap()..]);
}

// ---- the protocol page

/// Sends `body` to a function of `service` and returns the status and body
/// of its answer.
fn post(service: &Service, function: &str, body: &str) -> (u16, String) {
    send(service, &format!("POST /v1/calls/{function}"), body)
}

fn send(service: &Service, function: &str, body: &str) -> (u16, String) {
    send_as(TOKEN, service, function, body)
}

fn send_as(token: &str, service: &Service, function: &str, body: &str) -> (u16, String) {
    let request = format!(
        "{function} HTTP/1.1\r\nauthorization: Bearer {token}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let answer = String::from_utf8(exchange(&service.address, request.as_bytes()).unwrap()).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), body.to_string())
}

#[test]
fn the_examples_of_the_protocol_page_are_what_a_service_takes() {
    let page = include_str!("../../../docs/10-journal-protocol.md");
    let bodies: Vec<&str> = page
        .split("```json\n")
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap())
        // The call that builds on the history belongs to another run: the
        // tests of the hook have it.
        .filter(|body| body.contains("\"kind\"") && !body.contains("\"count\":4"))
        .collect();
    let [first, tool, second, third, first_end, tool_end] = bodies[..] else {
        panic!("{bodies:?}");
    };
    let home = TestHome::new();
    let service = Service::start(&home);
    // It has nothing yet to build on.
    let whole = (200, r#"{"action":"whole"}"#.to_string());
    assert!(page.contains(&whole.1.replace(':', ": ")));
    assert_eq!(post(&service, "begin", second), whole);
    let value = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let asked = |begin: &str| value(begin)["input"]["messages"]["sha256"].clone();
    assert_eq!(value(first_end)["messages_sha256"], asked(first));
    assert_eq!(value(tool_end).get("messages_sha256"), None);
    let ends = [("model/2", second), ("model/3", third)].map(|(key, begin)| {
        json!({"kind": "model", "key": key, "messages_sha256": asked(begin), "output": []}).to_string()
    });
    for (begin, end) in [
        (first, first_end),
        (tool, tool_end),
        (second, &ends[0]),
        (third, &ends[1]),
    ] {
        let run = (200, r#"{"action":"run"}"#.to_string());
        assert_eq!(post(&service, "begin", begin), run);
        assert_eq!(post(&service, "end", end), (204, String::new()));
        let (status, replay) = post(&service, "begin", begin);
        assert_eq!(status, 200);
        assert_eq!(value(&replay)["output"], value(end)["output"]);
    }
    let (_, request) = send(&service, "GET /requests/model/2", "");
    let request: Value = serde_json::from_str(&request).unwrap();
    assert_eq!(request["messages"][2]["parts"][0]["content"][0]["text"], "buy milk");
}
