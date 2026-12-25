//! Messages sent while a turn runs: aw's default agent, with the Anthropic
//! model against a fake API on loopback and the file tools, on a scripted
//! terminal. A line is queued while the model's tool call waits for
//! approval, and the driver decides when it is taken: between tool steps
//! (`queued = "between-steps"`, the default) or as the next turn
//! (`queued = "next-turn"`). Slash commands are never taken mid-turn.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_test::{FakeAnthropic, Key, MANIFEST_HEADER, Reply, Run, ScriptedTerminal, TestHome, component, fixture, hook};

fn model_hook(fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "llm"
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

fn fs_hook() -> String {
    format!(
        "\n[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = '{}'\npermissions = {{ fs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}] }}\n",
        component("aw-tools-fs").display()
    )
}

/// The default driver in place of aw's, with `config`.
fn driver(config: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"driver\"\nkind = \"driver\"\nreplace = true\npath = '{}'\nconfig = {{ {config} }}\n",
        component("aw-driver-default").display()
    )
}

/// Input fixture `fixture_name` in place of aw's input hook, yielding
/// `messages`, with `extra` lines in its entry.
fn input(fixture_name: &str, messages: &[&str], extra: &str) -> String {
    let messages = serde_json::to_string(messages).unwrap();
    format!(
        "\n[[hook]]\nname = \"input\"\nkind = \"input\"\nreplace = true\npath = '{}'\nconfig = {{ messages = '{messages}'{extra} }}\npermissions = {{ terminal = true }}\n",
        fixture(fixture_name).display()
    )
}

/// aw's default agent with `extra` hooks, the Anthropic model and the file
/// tools, on `terminal`.
fn agent(home: &TestHome, fake: &FakeAnthropic, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        "{}{extra}{}{}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        model_hook(fake),
        fs_hook()
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    let run = home.run_on(&manifest, &env, terminal);
    run.outcome();
    run
}

/// A home with notes for `read_notes` to read.
fn home() -> TestHome {
    let home = TestHome::new();
    home.write("notes.txt", "buy milk\n");
    home
}

/// The person asks to read the notes, approves the tool call and, while
/// it waits for approval, sends `queued`.
fn chat(lines: &[&str], queued: &[&str]) -> ScriptedTerminal {
    ScriptedTerminal::chat(lines.iter().copied())
        .keys([Key::Char('y')])
        .queue_when_asked(queued.iter().copied())
}

/// What the model was sent in each request, one line per content block.
fn transcripts(fake: &FakeAnthropic) -> Vec<String> {
    fake.requests().iter().map(|request| request.transcript()).collect()
}

/// The lines of `transcript` after the system prompt.
fn conversation(transcript: &str) -> Vec<&str> {
    transcript
        .lines()
        .filter(|line| !line.starts_with("system: "))
        .collect()
}

const ASKED: &str = r#"user: text "what do my notes say?""#;
const RESULT: &str = r#"user: tool_result "buy milk\n""#;

fn tool_use(transcript: &str) -> bool {
    transcript
        .lines()
        .any(|line| line.starts_with("assistant: tool_use read_file"))
}

#[test]
fn between_steps_puts_a_message_queued_during_a_tool_call_after_the_tool_results() {
    let home = home();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    let terminal = chat(&["what do my notes say?"], &["and the date?"]);
    agent(&home, &fake, &driver(r#"queued = "between-steps""#), &terminal);

    let requests = transcripts(&fake);
    assert_eq!(requests.len(), 2, "one turn: {requests:#?}");
    let second = conversation(&requests[1]);
    assert!(tool_use(&requests[1]), "{}", requests[1]);
    let result = second.iter().position(|line| *line == RESULT).unwrap();
    assert_eq!(
        second[result + 1..],
        [r#"user: text "and the date?""#],
        "the queued message comes last, after the tool result: {second:#?}"
    );
    assert_eq!(second[0], ASKED);
    assert_eq!(terminal.taken(), ["and the date?"]);
    assert!(terminal.still_queued().is_empty());
}

#[test]
fn without_queued_config_the_default_driver_takes_messages_between_steps() {
    let home = home();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    let terminal = chat(&["what do my notes say?"], &["and the date?", "and the time?"]);
    // aw's own default driver, no config.
    agent(&home, &fake, "", &terminal);

    let requests = transcripts(&fake);
    assert_eq!(requests.len(), 2, "one turn: {requests:#?}");
    let second = conversation(&requests[1]);
    let result = second.iter().position(|line| *line == RESULT).unwrap();
    assert_eq!(
        second[result + 1..],
        [r#"user: text "and the date?""#, r#"user: text "and the time?""#],
        "{second:#?}"
    );
    assert_eq!(terminal.taken(), ["and the date?", "and the time?"]);
}

#[test]
fn next_turn_makes_a_message_queued_during_a_tool_call_the_next_turn() {
    let home = home();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("hello"),
    ]);
    let terminal = chat(&["what do my notes say?"], &["and the date?"]);
    agent(&home, &fake, &driver(r#"queued = "next-turn""#), &terminal);

    let requests = transcripts(&fake);
    assert_eq!(requests.len(), 3, "{requests:#?}");
    assert!(
        !requests[1].contains("and the date?"),
        "not taken mid-turn: {}",
        requests[1]
    );
    let third = conversation(&requests[2]);
    assert_eq!(third.last(), Some(&r#"user: text "and the date?""#), "{third:#?}");
    assert!(third.contains(&RESULT), "the second turn follows the first: {third:#?}");
    assert!(terminal.taken().is_empty(), "the driver took nothing");
    assert!(terminal.still_queued().is_empty(), "the input hook read it");
}

#[test]
fn a_queued_set_waits_for_the_boundary_and_what_follows_it_stays_behind_it() {
    let home = home();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("hello"),
    ]);
    let terminal = chat(
        &["what do my notes say?"],
        &["and the date?", "/set llm.model claude-sonnet-5-5", "and then?"],
    );
    agent(&home, &fake, "", &terminal);

    let requests = fake.requests();
    assert_eq!(requests.len(), 3, "{:#?}", transcripts(&fake));
    // The plain line before the command is taken between steps; the command
    // and what follows it are not.
    let second = requests[1].transcript();
    let second = conversation(&second);
    assert_eq!(second.last(), Some(&r#"user: text "and the date?""#), "{second:#?}");
    assert!(
        !second
            .iter()
            .any(|line| line.contains("/set") || line.contains("and then?"))
    );
    assert_eq!(terminal.taken(), ["and the date?"]);
    // The setting applies at the boundary, before the line queued after it.
    assert_eq!(requests[0].body["model"], "claude-opus-5-5");
    assert_eq!(requests[1].body["model"], "claude-opus-5-5", "not mid-turn");
    assert_eq!(requests[2].body["model"], "claude-sonnet-5-5");
    let third = requests[2].transcript();
    let third = conversation(&third);
    assert_eq!(third.last(), Some(&r#"user: text "and then?""#), "{third:#?}");
    assert!(!third.iter().any(|line| line.contains("/set")), "{third:#?}");
    assert!(terminal.still_queued().is_empty());
    let screen = terminal.screen();
    assert!(
        screen.contains("llm.model is now claude-sonnet-5-5, from the next turn"),
        "{screen}"
    );
}

#[test]
fn a_queued_quit_ends_the_chat_after_the_turn_and_nothing_after_it_runs() {
    let home = home();
    let fake = FakeAnthropic::start([Reply::fixture("read_notes"), Reply::fixture("summary")]);
    let terminal = chat(&["what do my notes say?", "never typed"], &["/quit", "never sent"]);
    agent(&home, &fake, "", &terminal);

    let requests = transcripts(&fake);
    assert_eq!(
        requests.len(),
        2,
        "the turn finished and nothing ran after it: {requests:#?}"
    );
    assert!(!requests[1].contains("never sent"), "{}", requests[1]);
    assert!(terminal.taken().is_empty(), "a slash command is never taken mid-turn");
    assert_eq!(terminal.still_queued(), ["never sent"]);
    let screen = terminal.screen();
    assert!(screen.contains("The notes say"), "the turn ran to its end: {screen}");
    assert!(!screen.contains("never typed"), "no prompt after /quit: {screen}");
}

#[test]
fn an_input_hook_built_against_0_1_0_gets_one_turn_per_message() {
    let home = home();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("hello"),
    ]);
    let terminal = chat(&["what do my notes say?"], &["and the date?"]);
    let hooks = input("input-v0-1", &[], ", read_terminal = true");
    agent(&home, &fake, &hooks, &terminal);

    let requests = transcripts(&fake);
    assert_eq!(requests.len(), 3, "{requests:#?}");
    let second = conversation(&requests[1]);
    assert_eq!(second.last(), Some(&RESULT), "nothing taken between steps: {second:#?}");
    let third = conversation(&requests[2]);
    assert_eq!(third.last(), Some(&r#"user: text "and the date?""#), "{third:#?}");
    assert!(terminal.taken().is_empty());
    assert!(terminal.still_queued().is_empty());
}

#[test]
fn the_end_of_the_input_stack_gives_one_turn_per_message() {
    let home = home();
    let fake = FakeAnthropic::start([
        Reply::fixture("read_notes"),
        Reply::fixture("summary"),
        Reply::fixture("hello"),
    ]);
    let terminal = chat(&["what do my notes say?"], &["and the date?"]);
    // Middleware that passes `take-waiting` on, with nothing below it.
    let hooks = input("input", &[], r#", queue = "next", read_terminal = true"#);
    agent(&home, &fake, &hooks, &terminal);

    let requests = transcripts(&fake);
    assert_eq!(requests.len(), 3, "{requests:#?}");
    let second = conversation(&requests[1]);
    assert_eq!(second.last(), Some(&RESULT), "nothing taken between steps: {second:#?}");
    let third = conversation(&requests[2]);
    assert_eq!(third.last(), Some(&r#"user: text "and the date?""#), "{third:#?}");
    assert!(terminal.taken().is_empty());
    assert!(terminal.still_queued().is_empty());
}

/// Input middleware written with the SDK that implements only `next`, on top
/// of an input hook that queues: `#[aw::hook]` passes the calls it leaves out
/// to the hook below.
#[test]
fn sdk_input_middleware_passes_waiting_messages_on() {
    let home = TestHome::new();
    let hooks = [
        hook(
            "driver",
            "driver",
            "step-driver",
            r#"config = { steps = '[{"calls": [], "waiting": true}]' }"#,
        ),
        hook("middleware", "input", "step-driver", "config = { steps = '[]' }"),
        hook(
            "input",
            "input",
            "input",
            "config = { messages = '[\"go\"]', queue = 'terminal' }\npermissions = { terminal = true }",
        ),
    ];
    let manifest = home.resolve(&format!("{MANIFEST_HEADER}{}", hooks.concat()));
    let terminal = ScriptedTerminal::chat(Vec::<String>::new());
    terminal.queue(["also this"]);
    let run = home.run_on(&manifest, &home.env(), &terminal);
    run.outcome();
    let trace = run.trace();
    assert!(trace.contains(&"input: go".to_string()), "{trace:?}");
    assert!(trace.contains(&"waiting: also this".to_string()), "{trace:?}");
    assert_eq!(terminal.taken(), ["also this"]);
}
