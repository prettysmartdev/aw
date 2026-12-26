//! Manifest reloads at the driver's step boundary (`aw:host/turn.step`).
//!
//! A reload queued mid-turn applies when the session's driver says it is
//! between steps, if it changes only model, context, tools and gate hooks;
//! anything else, and every reload of a driver that offers no step
//! boundary, waits for the turn. Each session runs in-process with
//! [`TestHome::run_reloading`], whose frontend writes the manifest tool's
//! edits to the file and answers reloads as `aw run` does, recording each
//! one offered ([`Run::offers`]).
//!
//! The default driver runs against a fake Anthropic API on loopback;
//! `fixture-step-driver` scripts steps without a model and traces what
//! `turn.step` answered; `fixture-driver` is a driver built without `turn`.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_data::Defaults;
use aw_engine::{Boundary, ReloadTrigger};
use aw_test::{
    FakeAnthropic, MANIFEST_HEADER, Offer, Offered, Reply, Run, ScriptedTerminal, TestHome, component, components_dir,
    fixture, hook,
};
use serde_json::{Value, json};

// ---- the default driver, against the fake Anthropic API

fn model_hook(fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address()
    )
}

fn manifest_tools() -> String {
    format!(
        "\n[[hook]]\nname = \"manifest\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ manifest = true }}\n",
        component("aw-tools-manifest").display()
    )
}

/// A gate that allows every call, so nobody is asked.
fn allow_gate() -> String {
    hook("allow", "gate", "gate", "config = { decision = \"allow\" }")
}

/// The default driver in place of aw's, with `config`.
fn driver(config: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"driver\"\nkind = \"driver\"\nreplace = true\npath = '{}'\nconfig = {{ {config} }}\n",
        component("aw-driver-default").display()
    )
}

/// aw's default hooks but its asking gate, with `extra` hooks, the
/// Anthropic model, an allowing gate and the manifest tools, on `terminal`.
fn agent(home: &TestHome, fake: &FakeAnthropic, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        "[aw]\nmanifest = 1\nremove = [\"gate\"]\n{extra}{}{}{}",
        model_hook(fake),
        allow_gate(),
        manifest_tools()
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    let run = home.run_reloading(&manifest, Defaults::local(&components_dir()), &env, Some(terminal));
    run.outcome();
    run
}

/// The TOML of a `fixture-tools` hook offering tool `tool`, which answers
/// `result`, as the model passes it to `manifest_add_hook`. No single
/// quotes: the scripted drivers take it as JSON in a TOML literal string.
fn tools_toml(tool: &str, result: &str) -> String {
    format!(
        "kind = \"tools\"\npath = {:?}\nconfig = {{ tool = \"{tool}\", result = \"{result}\" }}",
        fixture("tools").display().to_string()
    )
}

/// An Anthropic stream: `thinking`, signed, if given, then a call to tool
/// `name` with `input` and id `id`.
fn tool_use(id: &str, thinking: Option<(&str, &str)>, name: &str, input: Value) -> Reply {
    let event = |data: Value| format!("event: {}\ndata: {data}\n\n", data["type"].as_str().unwrap());
    let mut events = vec![
        json!({"type": "message_start", "message": {"id": "msg_01", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": [], "stop_reason": null, "usage": {"input_tokens": 120, "output_tokens": 1}}}),
    ];
    let mut index = 0;
    if let Some((text, signature)) = thinking {
        events.extend([
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": text}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": signature}}),
            json!({"type": "content_block_stop", "index": 0}),
        ]);
        index = 1;
    }
    events.extend([
        json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
        json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
        json!({"type": "content_block_stop", "index": index}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 42}}),
        json!({"type": "message_stop"}),
    ]);
    Reply::Stream(events.into_iter().map(event).collect())
}

/// The model adds hook `hook`, a `fixture-tools` tool `tool` answering
/// `result`.
fn add_tool(id: &str, hook: &str, tool: &str, result: &str) -> Reply {
    tool_use(
        id,
        None,
        "manifest_add_hook",
        json!({"hook": hook, "toml": tools_toml(tool, result)}),
    )
}

/// The tools offered in each request, by name.
fn offered(fake: &FakeAnthropic) -> Vec<Vec<String>> {
    fake.requests()
        .iter()
        .map(|request| {
            request.body["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|tool| tool["name"].as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}

fn offer(boundary: Boundary, outcome: Offered) -> Offer {
    Offer {
        trigger: ReloadTrigger::Manifest,
        boundary,
        outcome,
    }
}

#[test]
fn the_default_driver_offers_a_tool_the_model_added_in_the_next_step_of_the_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        add_tool("toolu_01", "extra", "greet", "hello from extra"),
        tool_use("toolu_02", None, "greet", json!({})),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["add a greeting tool and use it"]);
    let run = agent(&home, &fake, "", &terminal);

    let tools = offered(&fake);
    assert_eq!(tools.len(), 3, "one turn of three steps: {tools:?}");
    assert!(!tools[0].contains(&"greet".to_string()), "{tools:?}");
    assert!(
        tools[1].contains(&"greet".to_string()),
        "offered in the next step: {tools:?}"
    );
    let last = fake.requests()[2].transcript();
    assert!(
        last.contains(r#"tool_result "hello from extra""#),
        "the new tool's result reaches the conversation:\n{last}"
    );
    assert!(
        last.contains("It takes effect when the current driver allows, or next turn."),
        "the manifest tool told the model when:\n{last}"
    );
    assert_eq!(run.offers, [offer(Boundary::Step, Offered::Applied)]);
    assert!(home.work_dir().join("aw.toml").is_file());
    let file = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    assert!(file.contains("name = \"extra\""), "{file}");
}

#[test]
fn ctrl_c_at_a_step_reload_ends_the_turn_without_asking_the_model_again() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        add_tool("toolu_01", "extra", "greet", "hello from extra"),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["add a greeting tool", "go on"]).interrupt_at_reload();
    let run = agent(&home, &fake, "", &terminal);

    assert_eq!(run.offers.first(), Some(&offer(Boundary::Step, Offered::Interrupted)));
    let sent: Vec<String> = fake.requests().iter().map(aw_test::Request::transcript).collect();
    assert_eq!(sent.len(), 2, "one request per turn: {sent:#?}");
    assert!(
        sent[1].contains("tool_result") && sent[1].ends_with(r#"user: text "go on""#),
        "the results of the stopped turn are kept: {}",
        sent[1]
    );
    let screen = terminal.screen();
    assert_eq!(screen.matches("interrupted").count(), 1, "{screen}");
}

#[test]
fn with_reload_next_turn_the_default_driver_offers_the_new_tool_from_the_next_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        add_tool("toolu_01", "extra", "greet", "hello from extra"),
        Reply::fixture("done"),
        tool_use("toolu_02", None, "greet", json!({})),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["add a greeting tool", "now use it"]);
    let run = agent(&home, &fake, &driver(r#"reload = "next-turn""#), &terminal);

    let tools = offered(&fake);
    assert_eq!(tools.len(), 4, "{tools:?}");
    assert!(
        !tools[1].contains(&"greet".to_string()),
        "not within the turn that added it: {tools:?}"
    );
    assert!(tools[2].contains(&"greet".to_string()), "from the next turn: {tools:?}");
    let last = fake.requests()[3].transcript();
    assert!(last.contains(r#"tool_result "hello from extra""#), "{last}");
    // Never offered at a step, so nothing was deferred and no deferral
    // line could be shown.
    assert_eq!(run.offers, [offer(Boundary::Turn, Offered::Applied)]);
}

#[test]
fn set_driver_reload_switches_the_mode_from_the_next_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        add_tool("toolu_01", "first", "greet", "hello"),
        Reply::fixture("done"),
        add_tool("toolu_02", "second", "wave", "bye"),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat([
        "/set driver.reload next-turn",
        "add a greeting tool",
        "/set driver.reload next-step",
        "add a waving tool",
    ]);
    let run = agent(&home, &fake, "", &terminal);

    let tools = offered(&fake);
    assert_eq!(tools.len(), 4, "{tools:?}");
    assert!(
        !tools[1].contains(&"greet".to_string()),
        "after `/set driver.reload next-turn` no mid-turn pickup: {tools:?}"
    );
    assert!(tools[2].contains(&"greet".to_string()), "{tools:?}");
    assert!(!tools[2].contains(&"wave".to_string()), "{tools:?}");
    assert!(
        tools[3].contains(&"wave".to_string()),
        "after `/set driver.reload next-step` the next step picks it up: {tools:?}"
    );
    assert_eq!(
        run.offers,
        [
            offer(Boundary::Turn, Offered::Applied),
            offer(Boundary::Step, Offered::Applied)
        ]
    );
    let screen = terminal.screen();
    assert!(
        screen.contains("driver.reload is now next-turn, from the next turn"),
        "{screen}"
    );
}

#[test]
fn a_model_hook_swapped_mid_loop_gets_the_conversation_with_its_thinking_and_call_ids() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        tool_use(
            "toolu_swap",
            Some(("Sonnet will do.", "c2lnbmF0dXJl")),
            "manifest_set_config",
            json!({"hook": "anthropic", "key": "model", "value": "\"claude-sonnet-5-5\""}),
        ),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["use sonnet"]);
    let run = agent(&home, &fake, "", &terminal);

    assert_eq!(run.offers, [offer(Boundary::Step, Offered::Applied)]);
    let requests = fake.requests();
    assert_eq!(requests.len(), 2, "one turn: {:#?}", requests.len());
    assert_eq!(requests[0].body["model"], "claude-opus-5-5");
    assert_eq!(
        requests[1].body["model"], "claude-sonnet-5-5",
        "the swapped model hook answers the next step"
    );
    // The signed thinking goes back, and the new model may drop it.
    assert_eq!(
        requests[1].body["thinking"],
        json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}})
    );
    let messages = requests[1].body["messages"].as_array().unwrap();
    let assistant = &messages[1]["content"];
    assert_eq!(
        assistant[0],
        json!({"type": "thinking", "thinking": "Sonnet will do.", "signature": "c2lnbmF0dXJl"})
    );
    assert_eq!(assistant[1]["type"], "tool_use");
    assert_eq!(assistant[1]["id"], "toolu_swap", "the call id survives the swap");
    let results = messages[2]["content"].as_array().unwrap();
    assert!(
        results
            .iter()
            .any(|block| block["type"] == "tool_result" && block["tool_use_id"] == "toolu_swap"),
        "the result answers the same id: {results:#?}"
    );
    let file = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    assert!(file.contains("claude-sonnet-5-5"), "{file}");
}

// ---- scripted drivers

/// A manifest of `driver`, an input hook yielding `messages`, an allowing
/// gate, the manifest tools and `extra` hooks, run so it reloads.
fn scripted(home: &TestHome, driver: &str, messages: &[&str], extra: &str) -> Run {
    let messages = serde_json::to_string(messages).unwrap();
    let manifest = format!(
        "{MANIFEST_HEADER}{driver}{}{}{}{extra}",
        hook(
            "input",
            "input",
            "input",
            &format!("config = {{ messages = '{messages}' }}")
        ),
        allow_gate(),
        manifest_tools(),
    );
    // For the model hook of the test that has one.
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with(&manifest, Defaults::default(), &env);
    let run = home.run_reloading(&manifest, Defaults::default(), &env, None);
    run.outcome();
    run
}

/// `fixture-step-driver` making `steps` in its first turn.
fn step_driver(steps: Value) -> String {
    hook(
        "driver",
        "driver",
        "step-driver",
        &format!("config = {{ steps = '{steps}' }}"),
    )
}

/// A call to `manifest_add_hook` adding hook `hook` with `toml`.
fn add_hook(hook: &str, toml: &str) -> Value {
    json!({"name": "manifest_add_hook", "arguments": {"hook": hook, "toml": toml}})
}

fn set_config(hook: &str, key: &str, value: &str) -> Value {
    json!({"name": "manifest_set_config", "arguments": {"hook": hook, "key": key, "value": value}})
}

fn call(name: &str) -> Value {
    json!({"name": name, "arguments": {}})
}

/// The lines of `trace` that start with `prefix`.
#[test]
fn a_reload_that_adds_a_second_hook_with_a_tools_name_is_refused() {
    let home = TestHome::new();
    let extra = hook(
        "same",
        "tools",
        "tools",
        "config = { tool = \"same\", result = \"the first\" }",
    );
    let steps = json!([
        // A second hook offering `same`, below the first, would never be
        // called.
        {"calls": [add_hook("twin", &tools_toml("same", "the twin"))], "step": "after"},
        {"calls": [call("same")], "step": "after"},
    ]);
    let run = scripted(&home, &step_driver(steps), &["go"], &extra);
    let trace = run.trace();
    let failed = "hooks `same` and `twin` both offer a tool named `same`".to_string();
    assert!(
        matches!(run.offers.first(), Some(Offer { outcome: Offered::Failed(why), .. }) if *why == failed),
        "{:#?}",
        run.offers
    );
    // The hooks that ran before still run, and the tool is the first's.
    assert!(
        lines(&trace, "call same: ")
            .iter()
            .any(|line| line.contains("the first")),
        "{trace:#?}"
    );
    assert_eq!(lines(&trace, "call same: "), ["call same: ok: the first"], "{trace:#?}");
    assert!(
        lines(&trace, "tools: ")
            .iter()
            .all(|tools| tools.matches("same").count() == 1),
        "the tool is listed once: {trace:#?}"
    );
}

fn lines<'a>(trace: &'a [String], prefix: &str) -> Vec<&'a str> {
    trace
        .iter()
        .filter(|line| line.starts_with(prefix))
        .map(String::as_str)
        .collect()
}

#[test]
fn turn_step_from_a_hook_that_is_not_the_driver_changes_nothing() {
    let home = TestHome::new();
    let stepper = hook(
        "stepper",
        "tools",
        "tools",
        "config = { tool = \"poke\", result = \"poked\", step = \"true\" }",
    );
    let steps = json!([
        {"calls": [add_hook("extra", &tools_toml("greet", "hi"))], "step": "none"},
        {"calls": [call("poke")], "step": "none"},
        {"calls": [], "step": "after"},
    ]);
    let run = scripted(&home, &step_driver(steps), &["go"], &stepper);
    let trace = run.trace();
    assert!(
        trace.contains(&"call poke: ok: poked | step: unchanged".to_string()),
        "{trace:#?}"
    );
    let tools = lines(&trace, "tools: ");
    assert!(
        !tools[2].contains("greet"),
        "the tools hook's `step` applied nothing: {trace:#?}"
    );
    assert!(
        trace.contains(&"step: reloaded".to_string()),
        "the reload was still queued for the driver's step: {trace:#?}"
    );
    assert!(tools[3].contains("greet"), "{trace:#?}");
    assert_eq!(run.offers, [offer(Boundary::Step, Offered::Applied)]);
}

#[test]
fn turn_step_while_another_hook_serves_a_call_changes_nothing() {
    let home = TestHome::new();
    let slow = hook(
        "slow",
        "tools",
        "tools",
        "config = { tool = \"wait\", result = \"waited\", sleep_ms = \"300\" }",
    );
    let steps = json!([
        {"calls": [add_hook("extra", &tools_toml("greet", "hi"))], "step": "none"},
        {"calls": [call("wait")], "step": "during"},
        {"calls": [], "step": "after"},
    ]);
    let run = scripted(&home, &step_driver(steps), &["go"], &slow);
    let trace = run.trace();
    assert!(trace.contains(&"call wait: ok: waited".to_string()), "{trace:#?}");
    assert!(trace.contains(&"step during call: unchanged".to_string()), "{trace:#?}");
    let tools = lines(&trace, "tools: ");
    assert!(!tools[2].contains("greet"), "{trace:#?}");
    assert!(trace.contains(&"step: reloaded".to_string()), "{trace:#?}");
    assert!(tools[3].contains("greet"), "{trace:#?}");
    assert_eq!(run.offers, [offer(Boundary::Step, Offered::Applied)]);
}

#[test]
fn an_output_hook_change_waits_for_the_end_of_the_turn() {
    let home = TestHome::new();
    let output = hook("out", "output", "output", "config = { label = \"a\" }");
    let steps = json!([
        {"calls": [set_config("out", "label", "\"b\"")], "step": "after"},
        {"calls": [], "step": "after"},
    ]);
    let run = scripted(&home, &step_driver(steps), &["go", "again"], &output);
    let trace = run.trace();
    assert_eq!(
        lines(&trace, "step: "),
        ["step: deferred", "step: deferred"],
        "{trace:#?}"
    );
    // Asked once at a step; the later step answers without asking again.
    assert_eq!(
        run.offers,
        [
            offer(Boundary::Step, Offered::Deferred),
            offer(Boundary::Turn, Offered::Applied)
        ]
    );
}

#[test]
fn a_step_with_nothing_to_change_is_unchanged_and_later_reloads_still_classify() {
    let home = TestHome::new();
    let extra = format!(
        "{}{}",
        hook(
            "same",
            "tools",
            "tools",
            "config = { tool = \"same\", result = \"same\" }"
        ),
        hook("out", "output", "output", "config = { label = \"a\" }"),
    );
    let steps = json!([
        // The manifest already says this: the file is written unchanged.
        {"calls": [set_config("same", "result", "\"same\"")], "step": "after"},
        {"calls": [add_hook("extra", &tools_toml("greet", "hi"))], "step": "after"},
        {"calls": [set_config("out", "label", "\"b\"")], "step": "after"},
    ]);
    let run = scripted(&home, &step_driver(steps), &["go"], &extra);
    let trace = run.trace();
    assert_eq!(
        lines(&trace, "step: "),
        ["step: unchanged", "step: reloaded", "step: deferred"],
        "{trace:#?}"
    );
    assert!(
        lines(&trace, "call manifest_set_config: ok: ")[0].contains("nothing changed"),
        "{trace:#?}"
    );
    assert!(lines(&trace, "tools: ")[2].contains("greet"), "{trace:#?}");
    assert_eq!(
        run.offers,
        [
            offer(Boundary::Step, Offered::Unchanged),
            offer(Boundary::Step, Offered::Applied),
            offer(Boundary::Step, Offered::Deferred),
            offer(Boundary::Turn, Offered::Applied),
        ]
    );
}

#[test]
fn a_driver_built_without_turn_keeps_reloads_at_the_turn() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        add_tool("toolu_01", "extra", "greet", "hello from extra"),
        Reply::fixture("done"),
        tool_use("toolu_02", None, "greet", json!({})),
        Reply::fixture("done"),
    ]);
    // `fixture-driver` does not import `aw:host/turn`.
    let driver = hook("driver", "driver", "driver", "");
    let run = scripted(&home, &driver, &["add a tool", "use it"], &model_hook(&fake));

    let tools = offered(&fake);
    assert_eq!(tools.len(), 4, "{tools:?}");
    assert!(!tools[1].contains(&"greet".to_string()), "{tools:?}");
    assert!(tools[2].contains(&"greet".to_string()), "{tools:?}");
    let trace = run.trace();
    assert!(
        trace.contains(&"call greet: ok: hello from extra".to_string()),
        "{trace:#?}"
    );
    assert_eq!(run.offers, [offer(Boundary::Turn, Offered::Applied)]);
}

#[test]
fn a_step_cannot_reload_while_the_driver_still_has_a_model_stream() {
    let home = TestHome::new();
    let model = hook("model", "model", "model", "config = { reply = \"original\" }");
    let steps = json!([
        {"calls": [set_config("model", "reply", "\"changed\"")], "step": "stream"},
        {"calls": []},
    ]);
    let run = scripted(&home, &step_driver(steps), &["go"], &model);
    let trace = run.trace();
    assert!(
        trace.contains(&"step during stream: unchanged".to_string()),
        "{trace:#?}"
    );
    assert!(trace.contains(&"original".to_string()), "{trace:#?}");
    assert!(trace.contains(&"step: reloaded".to_string()), "{trace:#?}");
    assert_eq!(run.offers, [offer(Boundary::Step, Offered::Applied)]);
}

#[test]
fn a_step_reload_leaves_a_pending_setting_for_the_next_turn() {
    let home = TestHome::new();
    let tone = hook("tone", "context", "settings", "");
    let steps = json!([
        {"command": "/set tone.tone pirate", "calls": [add_hook("extra", &tools_toml("greet", "hi"))]},
    ]);
    let driver = format!("{}\npermissions = {{ terminal = true }}\n", step_driver(steps));
    let run = scripted(&home, &driver, &["go", "again"], &tone);
    let trace = run.trace();
    assert!(
        trace.iter().any(|line| line.contains("pirate, from the next turn")),
        "{trace:#?}"
    );
    assert_eq!(lines(&trace, "tone: "), ["tone: plain", "tone: pirate"], "{trace:#?}");
    assert_eq!(run.offers, [offer(Boundary::Step, Offered::Applied)]);
}
