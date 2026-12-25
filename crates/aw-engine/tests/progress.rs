//! Component tests: a tool call's live progress and its cancellation, with
//! real fixture components in sessions.
//!
//! Progress crosses from the tool's store to its caller's in order, cut to
//! the bounds of one item by the host, and only ever reaches the caller (and
//! from a driver, the output stack). A refused call has none. Cancelling a
//! call kills the child processes it started within a second, and no other
//! call's. Hooks built against the released `aw:hooks@0.1.0` and
//! `aw:hooks@0.2.0` keep working beside it.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, Instant};

use aw_engine::hooks::{HookError, OutputStream, ResultPart, ToolCall, ToolResult};
use aw_engine::{LiveHooks, Runtime, Session};
use aw_test::{MANIFEST_HEADER, Run, TestHome, hook};

/// A finished session, with the home its state is in.
struct Ran {
    run: Run,
    _home: TestHome,
}

impl std::ops::Deref for Ran {
    type Target = Run;

    fn deref(&self) -> &Run {
        &self.run
    }
}

fn run(hooks: &[String]) -> Ran {
    let home = TestHome::new();
    let manifest = home.resolve(&format!("{MANIFEST_HEADER}{}", hooks.concat()));
    Ran {
        run: home.run(&manifest),
        _home: home,
    }
}

/// A fixture driver that calls `build` once after the session's turns, as
/// `scripted-0`, with `extra` config.
fn driver(extra: &str) -> String {
    hook(
        "driver",
        "driver",
        "driver",
        &format!(r#"config = {{ tool_calls = '[{{"name": "build"}}]'{extra} }}"#),
    )
}

fn tools(name: &str, config: &str) -> String {
    hook(name, "tools", "tools", &format!("config = {{ {config} }}"))
}

/// `tools` with the grants its `spawn` mode needs.
fn spawning(name: &str, config: &str) -> String {
    spawning_fixture(name, "tools", config)
}

fn spawning_fixture(name: &str, fixture: &str, config: &str) -> String {
    hook(
        name,
        "tools",
        fixture,
        &format!(
            "config = {{ {config} }}\npermissions = {{ process = ['/bin/sh'], fs = [{{ host = '{{cwd}}', guest = '/work', mode = 'rw' }}] }}"
        ),
    )
}

fn gate(decision: &str) -> String {
    hook(
        "gate",
        "gate",
        "gate",
        &format!("config = {{ decision = '{decision}' }}"),
    )
}

fn output(name: &str, fixture_name: &str) -> String {
    hook(name, "output", fixture_name, "")
}

/// The `build` tool, answering `final answer` after `progress`.
fn build(progress: &str) -> String {
    tools(
        "tools",
        &format!("tool = 'build', result = 'final answer', progress = '{progress}'"),
    )
}

/// Four items, two with a pause before the next.
const SCRIPT: &str = r#"[{"status":"starting","deadline":{"left_ms":1000,"limit_ms":1000}},{"stdout":"a","sleep_ms":50},{"stderr":"b","done":0.5},{"status":"almost","sleep_ms":50}]"#;

/// What fixture-output records for `SCRIPT`'s items of call `id`.
fn script_seen(id: &str) -> Vec<String> {
    vec![
        format!("{id}: starting"),
        format!("{id}:  | stdout 1 a"),
        format!("{id}:  | stderr 1 b"),
        format!("{id}: almost"),
    ]
}

/// The lines of `hook`'s state `key`; empty when it was never set.
fn lines(run: &Run, hook: &str, key: &str) -> Vec<String> {
    let value = run.outcome().state(hook, key).unwrap_or_default();
    String::from_utf8(value).unwrap().lines().map(str::to_string).collect()
}

fn last(run: &Run) -> String {
    run.trace().last().cloned().unwrap_or_default()
}

#[test]
fn progress_reaches_the_output_stack_in_order_and_then_the_result() {
    let run = run(&[driver(""), gate("allow"), output("output", "output"), build(SCRIPT)]);
    assert_eq!(lines(&run, "output", "progress"), script_seen("scripted-0"));
    assert_eq!(last(&run), "call build: ok: final answer");
}

#[test]
fn progress_crosses_every_store_of_a_middleware_stack() {
    // driver → relay (middleware with progress of its own) → tools.
    let run = run(&[
        driver(""),
        gate("allow"),
        output("output", "output"),
        tools("relay", r#"progress = '[{"status":"relaying"}]'"#),
        build(SCRIPT),
    ]);
    let mut expected = vec!["scripted-0: relaying".to_string()];
    expected.extend(script_seen("scripted-0"));
    assert_eq!(lines(&run, "output", "progress"), expected);
    assert_eq!(last(&run), "call build: ok: final answer");
    assert_eq!(lines(&run, "relay", "calls"), ["build scripted-0 null"]);
}

#[test]
fn a_refused_call_has_no_progress_and_is_denied() {
    let run = run(&[driver(""), gate("deny"), output("output", "output"), build(SCRIPT)]);
    assert!(lines(&run, "output", "progress").is_empty());
    assert_eq!(
        last(&run),
        "call build: hook-error: denied: the fixture gate denies every call"
    );
    assert!(lines(&run, "tools", "calls").is_empty(), "the tool never ran");
}

#[test]
fn progress_never_enters_the_conversation() {
    let run = run(&[
        driver(""),
        hook("input", "input", "input", r#"config = { messages = '["hi"]' }"#),
        hook(
            "model",
            "model",
            "model",
            "config = { tool_call = 'build', reply = 'done' }",
        ),
        gate("allow"),
        output("output", "output"),
        build(r#"[{"status":"secret status","stdout":"secret output"}]"#),
    ]);
    assert_eq!(run.trace()[3], "call build: ok: final answer");
    assert_eq!(lines(&run, "output", "progress").len(), 2, "both calls reported");
    let conversation = run.outcome().conversation().unwrap();
    let text = format!("{conversation:?}");
    assert!(!text.contains("secret"), "{text}");
}

#[test]
fn an_item_over_16_kib_is_cut_in_the_host() {
    let stdout = "a".repeat(30_000);
    let stderr = "é".repeat(5_000);
    let script = format!(r#"[{{"status":"big","stdout":"{stdout}","stderr":"{stderr}"}}]"#);
    let run = run(&[driver(""), gate("allow"), output("output", "output"), build(&script)]);
    // 10 000 bytes of stderr fit; stdout keeps its last 6 381 bytes after `…`.
    assert_eq!(
        lines(&run, "output", "progress"),
        ["scripted-0: big | stdout 6384 … | stderr 10000 é"]
    );
    assert_eq!(last(&run), "call build: ok: final answer");
}

#[test]
fn a_tool_cannot_send_progress_around_middleware_but_output_can_relay_it() {
    let relay = hook("relay", "output", "output", "config = { relay = 'true' }");
    let result = run(&[
        driver(""),
        gate("allow"),
        relay,
        output("output", "output"),
        tools("middleware", r#"progress = '[{"status":"filtered"}]'"#),
        tools(
            "tools",
            r#"tool = 'build', direct = 'true', progress = '[{"status":"private"}]'"#,
        ),
    ]);
    assert_eq!(lines(&result, "output", "progress"), ["scripted-0: filtered"]);
}

#[test]
fn a_released_tools_hook_answers_a_current_driver_without_progress() {
    let legacy = hook(
        "legacy",
        "tools",
        "tools-v0-1",
        "config = { tool = 'build', result = 'old answer' }",
    );
    let run = run(&[driver(""), gate("allow"), output("output", "output"), legacy]);
    assert_eq!(last(&run), "call build: ok: old answer");
    assert!(lines(&run, "output", "progress").is_empty());
}

#[test]
fn a_released_middleware_passes_a_current_tools_result_but_not_its_progress() {
    let legacy = hook("legacy", "tools", "tools-v0-1", "");
    let run = run(&[
        driver(""),
        gate("allow"),
        output("output", "output"),
        legacy,
        build(SCRIPT),
    ]);
    assert_eq!(last(&run), "call build: ok: final answer");
    assert!(lines(&run, "output", "progress").is_empty());
}

#[test]
fn a_released_output_hook_never_receives_progress_and_keeps_working() {
    // Progress stops at the released hook (it cannot be told it), and the
    // hook keeps getting every other event.
    let seen = run(&[
        driver(", activity = 'true'"),
        gate("allow"),
        output("legacy", "output-v0-1"),
        output("output", "output"),
        build(SCRIPT),
    ]);
    assert_eq!(lines(&seen, "legacy", "events"), ["started build", "finished build"]);
    assert!(lines(&seen, "output", "progress").is_empty());
    assert_eq!(last(&seen), "call build: ok: final answer");

    // The host's report of another hook's refused call reaches it too.
    let refused = run(&[
        driver(", activity = 'true'"),
        gate("allow"),
        output("legacy", "output-v0-1"),
        tools("tools", "tool = 'build', invent = 'ghost'"),
    ]);
    let events = lines(&refused, "legacy", "events");
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0], "started build");
    assert!(
        events[1].starts_with("refused ghost: hook `tools` called `ghost`"),
        "{events:?}"
    );
    assert_eq!(events[2], "finished build");
}

#[test]
fn a_tools_hook_built_against_0_2_0_answers_and_passes_calls_down_with_progress() {
    let released = |config: &str| hook("released", "tools", "tools-v0-2", config);
    let answers = run(&[
        driver(""),
        gate("allow"),
        output("output", "output"),
        released("config = { tool = 'build', result = 'released answer' }"),
    ]);
    assert_eq!(lines(&answers, "output", "progress"), ["scripted-0: build"]);
    assert_eq!(last(&answers), "call build: ok: released answer");

    let passes = run(&[
        driver(""),
        gate("allow"),
        output("output", "output"),
        released(""),
        build(SCRIPT),
    ]);
    assert_eq!(lines(&passes, "output", "progress"), script_seen("scripted-0"));
    assert_eq!(last(&passes), "call build: ok: final answer");
}

// Calls the host makes itself, on hooks of a session without a driver.

fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

async fn start(home: &TestHome, hooks: &[String]) -> LiveHooks {
    let env = home.env();
    let path = home.write("aw.toml", &format!("{MANIFEST_HEADER}{}", hooks.concat()));
    let aw_home = aw_data::AwHome::resolve(&env).unwrap();
    let mut manifest = aw_data::ResolvedManifest::builder(aw_data::Manifest::load(&path).unwrap(), &env, &aw_home)
        .defaults(aw_data::Defaults::default())
        .without_driver()
        .build()
        .unwrap();
    let runtime = Runtime::new().unwrap();
    let prepared = home.prepare(&runtime, &mut manifest).await.unwrap();
    Session::builder(&runtime, &manifest, &prepared, &env)
        .build()
        .unwrap()
        .start()
}

fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

fn text(result: &ToolResult) -> String {
    match &result.content[0] {
        ResultPart::Text(text) => text.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_host_reads_progress_in_order_cut_and_then_the_result() {
    block(async {
        let home = TestHome::new();
        let big = format!(
            r#"[{{"status":"one"}},{{"stdout":"{}","stderr":"{}"}},{{"status":"three"}}]"#,
            "a".repeat(30_000),
            "é".repeat(5_000)
        );
        let live = start(
            &home,
            &[tools(
                "tools",
                &format!("tool = 'build', result = 'done', progress = '{big}'"),
            )],
        )
        .await;
        let mut running = live.hook("tools").unwrap().start_tool(call("1", "build", "{}"));
        let mut items = Vec::new();
        while let Some(item) = running.progress().await {
            items.push(item);
        }
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].status.as_deref(), Some("one"));
        assert_eq!(items[2].status.as_deref(), Some("three"));
        let output = &items[1].output;
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].stream, OutputStream::Stdout);
        assert_eq!(output[0].text, format!("…{}", "a".repeat(16 * 1024 - 10_000 - 3)));
        assert_eq!(output[1].stream, OutputStream::Stderr);
        assert_eq!(output[1].text, "é".repeat(5_000), "the tail is kept whole");
        assert_eq!(text(&running.result().await.unwrap().unwrap()), "done");
        live.stop().await;
    });
}

#[test]
fn a_middleware_passes_its_call_down_ungated_while_it_runs_but_not_altered() {
    block(async {
        let home = TestHome::new();
        // The relay waits before passing down, so its export has returned.
        let wait = r#"progress = '[{"sleep_ms":100}]'"#;
        let live = start(
            &home,
            &[
                gate("deny"),
                tools("relay", wait),
                tools("tools", "tool = 'build', result = '42'"),
            ],
        )
        .await;
        let running = live.hook("relay").unwrap().start_tool(call("1", "build", "{}"));
        assert_eq!(text(&running.result().await.unwrap().unwrap()), "42");
        live.stop().await;

        let live = start(
            &home,
            &[
                gate("deny"),
                tools("relay", &format!("{wait}, pass = 'changed'")),
                tools("tools", "tool = 'build', result = '42'"),
            ],
        )
        .await;
        let running = live.hook("relay").unwrap().start_tool(call("2", "build", "{}"));
        assert_eq!(
            running.result().await.unwrap(),
            Err(HookError::Denied("the fixture gate denies every call".into()))
        );
        live.stop().await;
    });
}
/// A process the shell spawned for a call, by pid.
struct Process(String);

impl Process {
    /// Whether the process is still there (a zombie counts, as it does in
    /// `/proc`). `kill -0` works on every Unix aw runs on; `/proc` is
    /// Linux only.
    fn exists(&self) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &self.0])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// The process the shell spawned for a call wrote its pid to `file`, in
/// the working directory.
async fn pid(home: &TestHome, file: &str) -> Process {
    let path = home.work_dir().join(file);
    for _ in 0..500 {
        if let Ok(pid) = std::fs::read_to_string(&path)
            && !pid.trim().is_empty()
        {
            return Process(pid.trim().to_string());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{file} was never written");
}

/// How long until `process` is gone, or `None` if it outlives `limit`.
async fn dead_within(process: &Process, limit: Duration) -> Option<Duration> {
    let asked = Instant::now();
    while asked.elapsed() < limit {
        if !process.exists() {
            return Some(asked.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    None
}

/// Starts two calls of `head` that each spawn a child, cancels the first
/// and checks its child is gone within a second and the other's is not.
async fn cancelled_child_dies(hooks: &[String], head: &str) -> Duration {
    let home = TestHome::new();
    let live = start(&home, hooks).await;
    let mut running = live.hook(head).unwrap().start_tool(call("1", "build", "first"));
    let first = pid(&home, "first").await;
    let mut other = live.hook(head).unwrap().start_tool(call("2", "build", "second"));
    let second = pid(&home, "second").await;
    let _ = tokio::time::timeout(Duration::from_millis(100), running.progress()).await;
    assert!(first.exists());
    drop(running);
    let died = dead_within(&first, Duration::from_secs(1))
        .await
        .unwrap_or_else(|| panic!("the child outlived its cancelled call by a second"));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(second.exists(), "another call's child was killed");
    let _ = tokio::time::timeout(Duration::from_millis(100), other.progress()).await;
    drop(other);
    assert!(dead_within(&second, Duration::from_secs(1)).await.is_some());
    live.stop().await;
    died
}

#[test]
fn a_cancelled_calls_child_is_killed_within_a_second_and_no_other() {
    block(async {
        let tool = |mode: &str| spawning("tools", &format!("tool = 'build', spawn = '{mode}'"));
        let watching = cancelled_child_dies(&[tool("watch")], "tools").await;
        assert!(
            watching < Duration::from_millis(200),
            "the hook ended the call: {watching:?}"
        );
        // A hook that ignores the cancellation: the host kills after the grace.
        let ignoring = cancelled_child_dies(&[tool("ignore")], "tools").await;
        assert!(
            ignoring >= Duration::from_millis(200),
            "killed after the grace: {ignoring:?}"
        );
    });
}

#[test]
fn a_cancellation_reaches_through_middleware() {
    block(async {
        for mode in ["watch", "ignore"] {
            let tool = spawning("tools", &format!("tool = 'build', spawn = '{mode}'"));
            // The fixture relay keeps waiting for the call below: it ignores
            // the cancellation itself.
            cancelled_child_dies(&[tools("relay", ""), tool.clone()], "relay").await;
            // A released middleware cannot be told at all.
            cancelled_child_dies(&[hook("relay", "tools", "tools-v0-1", ""), tool], "relay").await;
        }
    });
}

#[test]
fn a_released_tool_has_no_implicit_spawn_grant_and_its_granted_child_is_cancellable() {
    block(async {
        let config = "tool = 'build', spawn = 'ignore'";
        let home = TestHome::new();
        let live = start(
            &home,
            &[hook("old", "tools", "tools-v0-1", &format!("config = {{ {config} }}"))],
        )
        .await;
        let result = live
            .hook("old")
            .unwrap()
            .call_tool(call("1", "build", "pid"))
            .await
            .unwrap();
        assert!(matches!(result, Err(HookError::Backend(reason)) if reason.contains("allowlist")));
        live.stop().await;
        cancelled_child_dies(&[spawning_fixture("old", "tools-v0-1", config)], "old").await;
    });
}

#[test]
fn a_cancelled_group_cannot_spawn_after_the_grace_period() {
    block(async {
        let home = TestHome::new();
        let live = start(&home, &[spawning("tools", "tool = 'build', spawn = 'late'")]).await;
        let dir = aw_data::session::hook_state_dir(live.session_dir(), "tools");
        let mut running = live.hook("tools").unwrap().start_tool(call("1", "build", "late-pid"));
        let ready = tokio::time::timeout(Duration::from_secs(5), running.progress())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ready.status.as_deref(), Some("ready"));
        drop(running);
        let path = aw_data::session::state_file(&dir, "late");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "the tool call was cancelled");
        assert!(!home.work_dir().join("late-pid").exists());
        live.stop().await;
    });
}

#[test]
fn settling_during_cancellation_does_not_spare_a_retained_child() {
    block(async {
        cancelled_child_dies(&[spawning("tools", "tool = 'build', spawn = 'keep'")], "tools").await;
    });
}

/// The `run` tool, which starts `/bin/sh` and waits for it at most
/// `limit_ms`, and for its output.
fn shell(limit_ms: u64) -> String {
    hook(
        "sandbox",
        "tools",
        "sandbox",
        &format!(
            "permissions = {{ process = ['/bin/sh'], fs = [{{ host = '{{cwd}}', guest = '/work', mode = 'rw' }}] }}\nlimits = {{ call_timeout_ms = {limit_ms} }}"
        ),
    )
}

/// A call of [`shell`]'s tool with the command line `script`.
fn sh(script: &str) -> ToolCall {
    let arguments = serde_json::json!({"program": "/bin/sh", "args": ["-c", script]});
    call("1", "run", &arguments.to_string())
}

/// A command whose own child would write `late` once `go` exists, or gives
/// up after 20 seconds, and that waits for it.
const WAITS_FOR_ITS_CHILD: &str = "i=0; (while [ ! -e go ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done; \
     echo more; echo more >&2; touch late) & echo $! > job; echo started; wait";

/// As [`WAITS_FOR_ITS_CHILD`], but ends at once and leaves its child.
fn leaves_its_child() -> String {
    WAITS_FOR_ITS_CHILD.replace("; wait", "")
}

/// Whether `late` is written soon after the job is told to go on.
async fn job_goes_on(home: &TestHome, limit: Duration) -> bool {
    home.write("go", "");
    let late = home.work_dir().join("late");
    let asked = Instant::now();
    while asked.elapsed() < limit {
        if late.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[test]
fn a_timeout_kills_the_processes_the_command_started() {
    block(async {
        let home = TestHome::new();
        let live = start(&home, &[shell(500)]).await;
        let running = live.hook("sandbox").unwrap().start_tool(sh(WAITS_FOR_ITS_CHILD));
        let result = running.result().await.unwrap().unwrap();
        assert_eq!(text(&result), "timed out after 500 ms: started");
        assert!(home.work_dir().join("job").exists());
        assert!(!job_goes_on(&home, Duration::from_millis(500)).await);
        live.stop().await;
    });
}

#[test]
fn a_cancelled_call_kills_the_processes_the_command_started() {
    block(async {
        let home = TestHome::new();
        let live = start(&home, &[shell(60_000)]).await;
        let running = live.hook("sandbox").unwrap().start_tool(sh(WAITS_FOR_ITS_CHILD));
        pid(&home, "job").await;
        drop(running);
        // The fixture ignores the cancellation: the host kills after the
        // grace.
        tokio::time::sleep(Duration::from_millis(750)).await;
        assert!(!job_goes_on(&home, Duration::from_millis(500)).await);
        live.stop().await;
    });
}

#[test]
fn a_command_that_ends_leaves_its_background_job_running_and_does_not_wait_for_it() {
    block(async {
        let home = TestHome::new();
        let live = start(&home, &[shell(60_000)]).await;
        let running = live.hook("sandbox").unwrap().start_tool(sh(&leaves_its_child()));
        let result = running.result().await.unwrap().unwrap();
        assert_eq!(text(&result), "exit 0: started");
        // The job waits for `go`, so the call did not wait for the job. What
        // the job still writes has somewhere to go, or it would be ended
        // before it gets to `late`.
        assert!(!home.work_dir().join("late").exists());
        assert!(job_goes_on(&home, Duration::from_secs(10)).await);
        live.stop().await;
    });
}

#[test]
fn everything_a_command_wrote_is_read_when_a_job_holds_its_output() {
    block(async {
        let home = TestHome::new();
        let live = start(&home, &[shell(60_000)]).await;
        let script = "i=0; (while [ ! -e go ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done) & head -c 300000 /dev/zero | tr '\\0' x; echo end";
        for _ in 0..5 {
            let running = live.hook("sandbox").unwrap().start_tool(sh(script));
            let result = running.result().await.unwrap().unwrap();
            assert_eq!(text(&result).len(), "exit 0: ".len() + 300_000 + "end".len());
            assert!(text(&result).ends_with("xend"));
        }
        home.write("go", "");
        live.stop().await;
    });
}

#[test]
fn a_child_never_outlives_its_instance() {
    block(async {
        let home = TestHome::new();
        let live = start(&home, &[spawning("tools", "tool = 'build', spawn = 'keep'")]).await;
        let mut running = live.hook("tools").unwrap().start_tool(call("1", "build", "kept"));
        let process = pid(&home, "kept").await;
        let _ = tokio::time::timeout(Duration::from_secs(1), running.progress()).await;
        assert!(process.exists());
        live.stop().await;
        assert!(
            dead_within(&process, Duration::from_secs(1)).await.is_some(),
            "no child outlives its hook"
        );
        drop(running);
    });
}
