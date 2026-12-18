//! Component tests: the host reports each of the driver's tool calls to the
//! output stack, `started` once the gates allow it and `finished` with the
//! time the host measured; and live lines need the `terminal` grant.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_engine::{DeniedCapability, SessionEvent};
use aw_test::{MANIFEST_HEADER, Run, ScriptedTerminal, TestHome, hook};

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

/// A driver that calls `lookup` with `{"q":1}` after the session's turns,
/// as `scripted-0`.
fn driver() -> String {
    hook(
        "driver",
        "driver",
        "driver",
        r#"config = { tool_calls = '[{"name": "lookup", "arguments": {"q": 1}}]' }"#,
    )
}

fn gate(config: &str) -> String {
    hook("gate", "gate", "gate", &format!("config = {{ {config} }}"))
}

fn tools(config: &str) -> String {
    hook(
        "tools",
        "tools",
        "tools",
        &format!("config = {{ tool = 'lookup', {config} }}"),
    )
}

/// The output fixture, recording the calls it is told about.
fn output() -> String {
    hook("output", "output", "output", "")
}

/// What the output stack was told about tool calls: `started <tool> <id>`
/// and `finished <tool> <id> <outcome> <ms>`.
fn reported(run: &Run) -> Vec<String> {
    let value = run.outcome().state("output", "tools").unwrap_or_default();
    String::from_utf8(value).unwrap().lines().map(str::to_string).collect()
}

/// The reports without the durations, and the durations.
fn split(reported: &[String]) -> (Vec<String>, Vec<u64>) {
    let mut lines = Vec::new();
    let mut durations = Vec::new();
    for line in reported {
        match line.strip_prefix("finished ") {
            Some(rest) => {
                let (head, ms) = rest.rsplit_once(' ').unwrap();
                lines.push(format!("finished {head}"));
                durations.push(ms.parse().unwrap());
            }
            None => lines.push(line.clone()),
        }
    }
    (lines, durations)
}

#[test]
fn an_allowed_call_is_reported_started_then_finished_once() {
    let run = run(&[driver(), gate("decision = 'allow'"), tools("result = '42'"), output()]);
    assert_eq!(run.trace().last().unwrap(), "call lookup: ok: 42");
    let (lines, _) = split(&reported(&run));
    assert_eq!(lines, ["started lookup scripted-0", "finished lookup scripted-0 ok"]);
}

#[test]
fn a_denied_call_is_never_reported_started() {
    let run = run(&[driver(), gate("decision = 'deny'"), tools("result = '42'"), output()]);
    assert_eq!(
        run.trace().last().unwrap(),
        "call lookup: hook-error: denied: the fixture gate denies every call"
    );
    assert!(reported(&run).is_empty(), "{:?}", reported(&run));
}

#[test]
fn the_duration_is_the_calls_own_and_leaves_out_the_gates_time() {
    // The gate takes 400 ms to decide; the tool answers at once.
    let run = run(&[
        driver(),
        gate("decision = 'allow', wait_ms = '400'"),
        tools("result = '42'"),
        output(),
    ]);
    let (_, durations) = split(&reported(&run));
    assert!(durations[0] < 400, "the gate's time is not the call's: {durations:?}");

    // The tool takes 300 ms.
    let run = self::run(&[
        driver(),
        gate("decision = 'allow'"),
        tools("sleep_ms = '300'"),
        output(),
    ]);
    let (_, durations) = split(&reported(&run));
    assert!(durations[0] >= 300, "{durations:?}");
}

#[test]
fn a_failed_result_is_reported_finished_as_failed() {
    let run = run(&[driver(), gate("decision = 'allow'"), tools("fail = 'boom'"), output()]);
    assert_eq!(run.trace().last().unwrap(), "call lookup: error: boom");
    let (lines, _) = split(&reported(&run));
    assert_eq!(
        lines,
        ["started lookup scripted-0", "finished lookup scripted-0 failed"]
    );
}

#[test]
fn a_driver_that_reports_its_calls_itself_is_not_reported_twice() {
    // A driver built before the host reported calls: it sends `started`
    // and `finished` (0 ms) itself; the host adds nothing.
    let driver = hook("driver", "driver", "driver", r#"config = { activity = "true" }"#);
    let turn = [
        hook("input", "input", "input", r#"config = { messages = '["hi"]' }"#),
        hook("model", "model", "model", "config = { tool_call = 'lookup' }"),
    ];
    let run = run(&[
        driver,
        turn[0].clone(),
        turn[1].clone(),
        gate("decision = 'allow'"),
        tools("result = '42'"),
        output(),
    ]);
    assert_eq!(reported(&run), ["started lookup call-1", "finished lookup call-1 ok 0"]);
}

#[test]
fn a_driver_that_does_not_report_its_calls_gets_them_reported_by_the_host() {
    let turn = [
        hook("driver", "driver", "driver", ""),
        hook("input", "input", "input", r#"config = { messages = '["hi"]' }"#),
        hook("model", "model", "model", "config = { tool_call = 'lookup' }"),
    ];
    let run = run(&[
        turn.concat(),
        gate("decision = 'allow'"),
        tools("sleep_ms = '50'"),
        output(),
    ]);
    let (lines, durations) = split(&reported(&run));
    assert_eq!(lines, ["started lookup call-1", "finished lookup call-1 ok"]);
    assert!(durations[0] >= 50, "{durations:?}");
}

#[test]
fn live_lines_need_the_terminal_grant() {
    let home = TestHome::new();
    let manifest = home.resolve(&format!(
        "{MANIFEST_HEADER}{}{}",
        hook("driver", "driver", "driver", ""),
        hook("output", "output", "output", "config = { live = 'working' }")
    ));
    let terminal = ScriptedTerminal::chat(Vec::<String>::new());
    let run = home.run_on(&manifest, &home.env(), &terminal);
    let calls = String::from_utf8(run.outcome().state("output", "calls").unwrap()).unwrap();
    assert!(
        calls.starts_with("live: Error::Io(") && calls.contains("grant it with `permissions = { terminal = true }`"),
        "{calls}"
    );
    assert!(terminal.live_history().is_empty());
    match &run.events[..] {
        [SessionEvent::Denied(denial)] => {
            assert_eq!(denial.hook.name, "output");
            assert_eq!(denial.capability, DeniedCapability::Terminal);
        }
        other => panic!("unexpected {other:?}"),
    }

    let manifest = home.resolve(&format!(
        "{MANIFEST_HEADER}{}{}",
        hook("driver", "driver", "driver", ""),
        hook(
            "output",
            "output",
            "output",
            "config = { live = 'working' }\npermissions = { terminal = true }"
        )
    ));
    let terminal = ScriptedTerminal::chat(Vec::<String>::new());
    let run = home.run_on(&manifest, &home.env(), &terminal);
    let calls = String::from_utf8(run.outcome().state("output", "calls").unwrap()).unwrap();
    assert_eq!(calls, "live: ok");
    assert_eq!(
        terminal.live_history().first(),
        Some(&("output".to_string(), vec!["working".to_string()]))
    );
    assert!(terminal.live_now().is_empty(), "the session ended");

    let piped = ScriptedTerminal::chat(Vec::<String>::new()).piped_status();
    home.run_on(&manifest, &home.env(), &piped).outcome();
    assert!(piped.live_history().is_empty());
}
