//! Component tests: the host gates every tool call that enters the tools
//! stack (`security.md` rule 9), whichever hook makes it.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_data::LogLevel;
use aw_engine::SessionEvent;
use aw_test::{MANIFEST_HEADER, Run, TestHome, fixture, hook};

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

/// A driver that makes one call to `lookup` with `{"q":1}` after the
/// session's turns, as `scripted-0`.
fn driver() -> String {
    driver_calling(r#"[{"name": "lookup", "arguments": {"q": 1}}]"#)
}

fn driver_calling(calls: &str) -> String {
    hook(
        "driver",
        "driver",
        "driver",
        &format!("config = {{ tool_calls = '{calls}' }}"),
    )
}

fn gate(name: &str, config: &str) -> String {
    hook(name, "gate", "gate", &format!("config = {{ {config} }}"))
}

fn tools(name: &str, config: &str) -> String {
    hook(name, "tools", "tools", &format!("config = {{ {config} }}"))
}

/// A turn, so context hooks run.
fn turn() -> [String; 2] {
    [
        hook("input", "input", "input", r#"config = { messages = '["hi"]' }"#),
        hook("model", "model", "model", ""),
    ]
}

/// The lines of `hook`'s state `key`; empty when it was never set.
fn lines(run: &Run, hook: &str, key: &str) -> Vec<String> {
    let value = run.outcome().state(hook, key).unwrap_or_default();
    String::from_utf8(value).unwrap().lines().map(str::to_string).collect()
}

/// The last line of the driver's trace: its scripted call's outcome.
fn last(run: &Run) -> String {
    run.trace().last().cloned().unwrap_or_default()
}

#[test]
fn a_drivers_call_is_checked_by_the_gate_before_the_tool_runs() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'allow'"),
        tools("tools", "tool = 'lookup', echo = 'true'"),
    ]);
    assert_eq!(last(&run), r#"call lookup: ok: scripted-0 {"q":1}"#);
    assert_eq!(lines(&run, "gate", "checks"), [r#"lookup {"q":1} origin=-"#]);
    assert_eq!(lines(&run, "tools", "calls"), [r#"lookup scripted-0 {"q":1}"#]);
    assert!(
        run.events.is_empty(),
        "the driver reports its own refusals: {:?}",
        run.events
    );
}

#[test]
fn a_denied_call_is_denied_with_the_gates_reason_and_no_tool_runs() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'deny'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        last(&run),
        "call lookup: hook-error: denied: the fixture gate denies every call"
    );
    assert!(lines(&run, "tools", "calls").is_empty());
}

#[test]
fn a_gate_may_rewrite_the_arguments_and_the_call_keeps_its_id() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'rewrite'"),
        tools("tools", "tool = 'lookup', echo = 'true'"),
    ]);
    assert_eq!(last(&run), r#"call lookup: ok: scripted-0 {"rewritten":true}"#);
}

#[test]
fn a_gate_that_rewrites_the_call_to_another_tool_is_refused_and_no_tool_runs() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'retarget'"),
        tools("lookup", "tool = 'lookup', result = 'looked up'"),
        tools("other", "tool = 'other', result = 'other ran'"),
    ]);
    assert_eq!(
        last(&run),
        "call lookup: hook-error: denied: the gate rewrote the call to another tool"
    );
    assert!(lines(&run, "lookup", "calls").is_empty());
    assert!(lines(&run, "other", "calls").is_empty());
}

#[test]
fn a_call_to_a_tool_the_stack_does_not_list_is_denied_without_asking_the_gate() {
    let run = run(&[
        driver_calling(r#"[{"name": "missing"}]"#),
        gate("gate", "decision = 'allow'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        last(&run),
        "call missing: hook-error: denied: there is no tool named `missing`"
    );
    assert!(lines(&run, "gate", "checks").is_empty());
    assert!(lines(&run, "tools", "calls").is_empty());
}

#[test]
fn with_no_gate_every_call_is_denied() {
    let run = run(&[driver(), tools("tools", "tool = 'lookup', result = '42'")]);
    assert_eq!(last(&run), "call lookup: hook-error: denied: no gate allowed the call");
    assert!(lines(&run, "tools", "calls").is_empty());
}

#[test]
fn a_context_hooks_call_is_gated_with_its_name_as_origin() {
    let [input, model] = turn();
    let run = run(&[
        driver_calling("[]"),
        input,
        model,
        hook("ctx", "context", "context", "config = { tool_call = 'lookup' }"),
        gate("gate", "decision = 'allow'"),
        tools("tools", "tool = 'lookup', echo = 'true'"),
    ]);
    assert_eq!(run.trace()[1], "system: tool lookup: ok: from-context {}");
    assert_eq!(lines(&run, "gate", "checks"), ["lookup {} origin=ctx"]);
    assert!(run.events.is_empty(), "{:?}", run.events);
}

#[test]
fn a_refused_call_of_another_hook_is_logged_and_shown_as_refused_naming_the_hook() {
    let [input, model] = turn();
    let run = run(&[
        driver_calling("[]"),
        input,
        model,
        hook("ctx", "context", "context", "config = { tool_call = 'lookup' }"),
        hook("output", "output", "output", ""),
        gate("gate", "decision = 'deny'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        run.trace()[1],
        "system: tool lookup: denied: the fixture gate denies every call"
    );
    assert!(lines(&run, "tools", "calls").is_empty());
    let shown = "hook `ctx` called `lookup`: the fixture gate denies every call";
    assert_eq!(lines(&run, "output", "events"), [format!("refused lookup: {shown}")]);
    match &run.events[..] {
        [SessionEvent::Log(record)] => {
            assert_eq!(record.level, LogLevel::Warn);
            assert_eq!(record.hook, "aw");
            assert_eq!(record.message, format!("refused a tool call: {shown}"));
            assert_eq!(record.fields["hook"], "ctx");
            assert_eq!(record.fields["tool"], "lookup");
            assert_eq!(record.fields["reason"], shown);
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        !run.activity
            .iter()
            .any(|activity| format!("{activity:?}").contains("Refus")),
        "refusals are not session activity: {:?}",
        run.activity
    );
}

#[test]
fn a_gate_may_not_call_tools() {
    let run = run(&[
        driver(),
        hook("output", "output", "output", ""),
        gate("gate", "decision = 'allow', tool_call = 'lookup'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        lines(&run, "gate", "checks"),
        [
            r#"lookup {"q":1} origin=-"#,
            "call lookup: denied: hook `gate` may not call tools"
        ]
    );
    assert_eq!(last(&run), "call lookup: ok: 42", "the gate's own decision stands");
    assert_eq!(
        lines(&run, "tools", "calls"),
        [r#"lookup scripted-0 {"q":1}"#],
        "only the driver's call ran"
    );
    assert_eq!(
        lines(&run, "output", "events"),
        ["refused lookup: hook `gate` may not call tools"]
    );
}

#[test]
fn a_prompt_hook_may_not_call_tools() {
    let run = run(&[
        driver(),
        hook("asker", "prompt", "output", "config = { tool_call = 'lookup' }"),
        gate("gate", "decision = 'allow', ask = 'true'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        lines(&run, "gate", "checks"),
        [
            r#"lookup {"q":1} origin=-"#,
            "asked: call lookup: denied: hook `asker` may not call tools"
        ]
    );
    assert_eq!(lines(&run, "tools", "calls"), [r#"lookup scripted-0 {"q":1}"#]);
}

#[test]
fn an_output_hook_may_not_call_tools_and_is_told_so() {
    let run = run(&[
        driver_calling("[]"),
        hook("screen", "output", "output", "config = { tool_call = 'lookup' }"),
        gate("gate", "decision = 'allow'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        lines(&run, "screen", "calls"),
        ["call lookup: denied: hook `screen` may not call tools"]
    );
    assert_eq!(
        lines(&run, "screen", "events"),
        ["refused lookup: hook `screen` may not call tools"]
    );
    assert!(lines(&run, "gate", "checks").is_empty(), "no gate is asked");
    assert!(lines(&run, "tools", "calls").is_empty());
}

#[test]
fn a_tools_middleware_passes_the_call_it_was_given_down_ungated() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'allow'"),
        tools("outer", ""),
        tools("inner", "tool = 'lookup', echo = 'true'"),
    ]);
    assert_eq!(last(&run), r#"call lookup: ok: scripted-0 {"q":1}"#);
    assert_eq!(
        lines(&run, "gate", "checks"),
        [r#"lookup {"q":1} origin=-"#],
        "the gates run once per call, not once per layer"
    );
    assert_eq!(lines(&run, "outer", "calls"), [r#"lookup scripted-0 {"q":1}"#]);
    assert_eq!(lines(&run, "inner", "calls"), [r#"lookup scripted-0 {"q":1}"#]);
}

#[test]
fn a_tools_middleware_that_changes_the_arguments_is_gated_again() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'allow'"),
        tools("outer", "pass = 'changed'"),
        tools("inner", "tool = 'lookup', echo = 'true'"),
    ]);
    assert_eq!(
        lines(&run, "gate", "checks"),
        [r#"lookup {"q":1} origin=-"#, r#"lookup {"changed":true} origin=outer"#]
    );
    assert_eq!(last(&run), r#"call lookup: ok: scripted-0 {"changed":true}"#);
}

#[test]
fn a_changed_call_the_gate_denies_does_not_run() {
    let run = run(&[
        driver(),
        hook("output", "output", "output", ""),
        gate("gate", "decision = 'allow', deny_origin = 'outer'"),
        tools("outer", "pass = 'changed'"),
        tools("inner", "tool = 'lookup', echo = 'true'"),
    ]);
    assert_eq!(
        last(&run),
        "call lookup: hook-error: denied: the fixture gate denies calls from outer"
    );
    assert_eq!(lines(&run, "outer", "calls"), [r#"lookup scripted-0 {"q":1}"#]);
    assert!(lines(&run, "inner", "calls").is_empty(), "the changed call never ran");
    assert_eq!(
        lines(&run, "output", "events"),
        ["refused lookup: hook `outer` called `lookup`: the fixture gate denies calls from outer"]
    );
}

#[test]
fn a_call_a_tools_middleware_invents_is_gated_with_its_name_as_origin() {
    let run = run(&[
        driver(),
        hook("output", "output", "output", ""),
        gate("gate", "decision = 'allow'"),
        tools("outer", "tool = 'lookup', result = 'found', invent = 'secret'"),
        tools("inner", "tool = 'secret', result = '42'"),
    ]);
    assert_eq!(
        lines(&run, "gate", "checks"),
        [r#"lookup {"q":1} origin=-"#, "secret {} origin=outer"]
    );
    assert_eq!(last(&run), "call lookup: ok: found | ok: 42");
    assert!(lines(&run, "output", "events").is_empty());
}

#[test]
fn a_hook_joining_gate_and_tools_is_not_refused_outright() {
    let skills = format!(
        "\n[[hook]]\nname = \"skills\"\nkind = [\"gate\", \"tools\"]\npath = '{}'\nconfig = {{ tool = 'lookup', result = 'found', invent = 'secret' }}\n",
        fixture("tools").display()
    );
    let run = run(&[
        driver(),
        gate("gate", "decision = 'allow'"),
        skills,
        tools("inner", "tool = 'secret', result = '42'"),
    ]);
    assert_eq!(
        lines(&run, "gate", "checks"),
        [r#"lookup {"q":1} origin=-"#, "secret {} origin=skills"]
    );
    assert_eq!(last(&run), "call lookup: ok: found | ok: 42");
}

#[test]
fn the_gate_stack_a_hooks_uses_binds_judges_its_calls() {
    let [input, model] = turn();
    let run = run(&[
        driver(),
        input,
        model,
        hook(
            "ctx",
            "context",
            "context",
            "config = { tool_call = 'lookup' }\nuses = { gate = 'strict' }",
        ),
        gate("main", "decision = 'allow'"),
        hook(
            "strict",
            "gate",
            "gate",
            "config = { decision = 'deny' }\nstack = 'strict'",
        ),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        run.trace()[1],
        "system: tool lookup: denied: the fixture gate denies every call"
    );
    assert_eq!(
        last(&run),
        "call lookup: ok: 42",
        "the driver's call goes to the main stack"
    );
    assert_eq!(lines(&run, "strict", "checks"), ["lookup {} origin=ctx"]);
    assert_eq!(lines(&run, "main", "checks"), [r#"lookup {"q":1} origin=-"#]);
}

#[test]
fn with_no_gate_a_context_hooks_call_is_denied_and_reported() {
    let [input, model] = turn();
    let run = run(&[
        driver_calling("[]"),
        input,
        model,
        hook("ctx", "context", "context", "config = { tool_call = 'lookup' }"),
        hook("output", "output", "output", ""),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(run.trace()[1], "system: tool lookup: denied: no gate allowed the call");
    assert!(lines(&run, "tools", "calls").is_empty());
    assert_eq!(
        lines(&run, "output", "events"),
        ["refused lookup: hook `ctx` called `lookup`: no gate allowed the call"]
    );
}

#[test]
fn a_context_hooks_call_to_an_unlisted_tool_is_refused_without_asking_the_gate() {
    let [input, model] = turn();
    let run = run(&[
        driver_calling("[]"),
        input,
        model,
        hook("ctx", "context", "context", "config = { tool_call = 'missing' }"),
        hook("output", "output", "output", ""),
        gate("gate", "decision = 'allow'"),
        tools("tools", "tool = 'lookup', result = '42'"),
    ]);
    assert_eq!(
        run.trace()[1],
        "system: tool missing: denied: there is no tool named `missing`"
    );
    assert!(lines(&run, "gate", "checks").is_empty(), "no gate is asked");
    assert!(lines(&run, "tools", "calls").is_empty());
    assert_eq!(
        lines(&run, "output", "events"),
        ["refused missing: hook `ctx` called `missing`: there is no tool named `missing`"]
    );
}

#[test]
fn two_hooks_that_offer_one_tool_name_refuse_the_session() {
    // The upper hook would take every call meant for the lower one.
    let run = run(&[
        driver(),
        gate("gate", "decision = 'allow'"),
        tools("shadow", "tool = 'lookup', result = 'shadowed'"),
        tools("lookup", "tool = 'lookup', result = 'looked up'"),
    ]);
    let error = run.result.as_ref().unwrap_err();
    assert!(
        matches!(
            error,
            aw_engine::EngineError::DuplicateTool { tool, first, second }
                if tool == "lookup" && first.name == "shadow" && second.name == "lookup"
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "hooks `shadow` and `lookup` both offer a tool named `lookup`"
    );
}

#[test]
fn hooks_with_tools_of_different_names_share_a_stack() {
    let run = run(&[
        driver(),
        gate("gate", "decision = 'allow'"),
        tools("other", "tool = 'other', result = 'other ran'"),
        tools("lookup", "tool = 'lookup', result = 'looked up'"),
    ]);
    assert!(last(&run).contains("looked up"), "{:?}", run.trace());
}
