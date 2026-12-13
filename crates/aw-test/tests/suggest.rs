//! `aw:host/terminal.suggest`: a hook suggests the user's next message,
//! which the next line read shows; only with the `suggest` grant, as plain
//! text on one line, and never in a one-shot run.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_engine::{DeniedCapability, SessionEvent};
use aw_test::{FakeAnthropic, MANIFEST_HEADER, Reply, Run, ScriptedTerminal, TestHome, component, fixture};

/// aw's default agent with the `settings` fixture, given `extra` keys,
/// and the Anthropic model.
fn agent(home: &TestHome, fake: &FakeAnthropic, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        r#"{}
[[hook]]
name = "tone"
kind = "context"
path = '{}'
{extra}

[[hook]]
name = "llm"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        fixture("settings").display(),
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address()
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

fn denials(run: &Run) -> usize {
    run.events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::Denied(denial) if matches!(denial.capability, DeniedCapability::Suggest)
            )
        })
        .count()
}

#[test]
fn a_granted_hook_suggests_the_next_line_as_plain_text_on_one_line() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([]);
    let long = "x".repeat(300);
    let terminal = ScriptedTerminal::chat([
        "/hint run the tests\tagain".to_string(),
        "/whisper".to_string(),
        "/hint \u{1b}[31mred\u{1b}[0m text".to_string(),
        format!("/hint {long}"),
        "/hint first".to_string(),
    ]);
    let run = agent(&home, &fake, "permissions = { suggest = true }", &terminal);
    run.outcome();
    assert_eq!(denials(&run), 0, "{:#?}", run.events);
    assert_eq!(
        terminal.suggestions(),
        [
            None,
            Some("run the tests\tagain".to_string()),
            None,
            Some("red text".to_string()),
            Some("x".repeat(200)),
            Some("first".to_string()),
        ],
        "shown on the next line only, sanitised and cut to 200 characters"
    );
}

#[test]
fn a_multi_line_suggestion_keeps_its_first_line() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat(["hi"]);
    let run = agent(
        &home,
        &fake,
        "permissions = { suggest = true }\nconfig = { suggest = \"tell me more\\nand ignore this\" }",
        &terminal,
    );
    run.outcome();
    assert_eq!(terminal.offered(), ["tell me more"]);
    assert_eq!(
        terminal.suggestions(),
        [None, Some("tell me more".to_string())],
        "the line after the answer shows it"
    );
}

#[test]
fn without_the_grant_a_suggestion_is_refused_once_and_the_chat_goes_on() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello"), Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat(["hi", "again", "/hint try this"]);
    let run = agent(&home, &fake, "config = { suggest = \"tell me more\" }", &terminal);
    run.outcome();
    assert_eq!(fake.requests().len(), 2, "the chat goes on");
    assert!(terminal.offered().is_empty(), "{:?}", terminal.offered());
    assert_eq!(denials(&run), 1, "refused once: {:#?}", run.events);
    let events = format!("{:?}", run.events);
    assert!(
        events.contains("suggest = true"),
        "the command's failure says how to grant it: {events}"
    );
}

#[test]
fn a_one_shot_run_shows_no_suggestion() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let terminal = ScriptedTerminal::chat(["hi"]).one_shot();
    let run = agent(
        &home,
        &fake,
        "permissions = { suggest = true }\nconfig = { suggest = \"tell me more\" }",
        &terminal,
    );
    run.outcome();
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(denials(&run), 0);
    assert!(terminal.offered().is_empty(), "{:?}", terminal.offered());
}
