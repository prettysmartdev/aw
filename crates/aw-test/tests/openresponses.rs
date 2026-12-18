//! `aw-openresponses` in whole sessions run in stdio mode against a fake
//! Anthropic API: every line it writes is checked against the Open
//! Responses schema, and the scenarios of the upstream compliance suite
//! that need no continuation are ported to the stdio transport. Those that
//! continue a response by id run through the binary, in
//! `crates/aw/tests/stdio.rs`.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_test::openresponses::check_lines;
use aw_test::{FakeAnthropic, MANIFEST_HEADER, Reply, ScriptedTerminal, TestHome, component};
use serde_json::{Value, json};

/// aw's defaults with `aw-openresponses` for input and output, the
/// Anthropic model talking to `fake`, and the file tools.
fn session(home: &TestHome, fake: &FakeAnthropic, config: &str, stdin: &[Value]) -> Vec<Value> {
    let manifest = format!(
        r#"{}
[[hook]]
name = "openresponses"
path = '{}'
config = {{ {config} }}
permissions = {{ stdio = true, conversation = "write" }}

[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}

[[hook]]
name = "fs"
kind = "tools"
path = '{}'
permissions = {{ fs = [{{ host = "{{cwd}}", guest = "/work", mode = "ro" }}] }}
"#,
        MANIFEST_HEADER.replace("defaults = false\n", "remove = [\"input\", \"ui\"]\n"),
        component("aw-openresponses").display(),
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address(),
        component("aw-tools-fs").display(),
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    let terminal = ScriptedTerminal::chat(Vec::<String>::new()).stdio(stdin.iter().map(Value::to_string));
    let run = home.run_on(&manifest, &env, &terminal);
    run.outcome();
    check_lines(&terminal.stdout()).unwrap_or_else(|error| panic!("{error}"))
}

fn create(input: Value) -> Value {
    json!({"type": "response.create", "input": input})
}

fn types(lines: &[Value]) -> Vec<&str> {
    lines.iter().map(|line| line["type"].as_str().unwrap()).collect()
}

/// The last event of each response.
fn ends(lines: &[Value]) -> Vec<&Value> {
    lines
        .iter()
        .filter(|line| {
            matches!(
                line["type"].as_str(),
                Some("response.completed" | "response.incomplete" | "response.failed")
            )
        })
        .collect()
}

#[test]
fn a_response_streams_reasoning_and_text_and_completes_with_usage() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let lines = session(&home, &fake, "", &[create(json!("hi"))]);
    let kinds = types(&lines);
    assert_eq!(kinds[..2], ["response.created", "response.in_progress"]);
    assert!(kinds.contains(&"response.reasoning.delta"), "{kinds:?}");
    assert!(kinds.contains(&"response.output_text.delta"), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"response.completed"));
    let sequence: Vec<u64> = lines
        .iter()
        .map(|line| line["sequence_number"].as_u64().unwrap())
        .collect();
    assert_eq!(sequence, (0..lines.len() as u64).collect::<Vec<_>>());
    let response = &lines.last().unwrap()["response"];
    assert_eq!(response["status"], "completed");
    assert_eq!(response["output"][0]["type"], "reasoning");
    assert_eq!(response["output"][1]["role"], "assistant");
    assert!(
        response["output"][1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("# Hello")
    );
    assert!(response["usage"]["output_tokens"].as_u64().unwrap() > 0);
    assert_eq!(response["model"], "claude-opus-5-5");
}

#[test]
fn sequential_responses_each_complete() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("summary"), Reply::fixture("done")]);
    let lines = session(&home, &fake, "", &[create(json!("one")), create(json!("two"))]);
    let ends = ends(&lines);
    assert_eq!(ends.len(), 2);
    assert_ne!(ends[0]["response"]["id"], ends[1]["response"]["id"]);
    assert_eq!(ends[1]["response"]["output"][0]["content"][0]["text"], "Done.");
    // The second turn sees the first.
    assert!(fake.requests()[1].transcript().contains("user: text \"one\""));
}

#[test]
fn instructions_reach_the_system_prompt_for_their_turn_only() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("summary"), Reply::fixture("done")]);
    let mut first = create(json!("hi"));
    first["instructions"] = json!("Answer like a pirate.");
    session(&home, &fake, "", &[first, create(json!("again"))]);
    let requests = fake.requests();
    assert!(requests[0].transcript().contains("Answer like a pirate."));
    assert!(!requests[1].transcript().contains("Answer like a pirate."));
}

#[test]
fn an_image_reaches_the_model() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let input = json!([{
        "type": "message",
        "role": "user",
        "content": [
            {"type": "input_text", "text": "what is this?"},
            {"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo="}
        ]
    }]);
    let lines = session(&home, &fake, "", &[create(input)]);
    assert_eq!(ends(&lines)[0]["response"]["status"], "completed");
    let content = &fake.requests()[0].body["messages"][0]["content"];
    assert_eq!(content[1]["type"], "image", "{content}");
    assert_eq!(content[1]["source"]["media_type"], "image/png", "{content}");
}

#[test]
fn earlier_items_of_a_first_request_seed_the_conversation() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let input = json!([
        {"type": "message", "role": "user", "content": "my name is Ada"},
        {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Hello Ada."}]},
        {"type": "message", "role": "user", "content": "what is my name?"}
    ]);
    session(&home, &fake, "", &[create(input)]);
    let transcript = fake.requests()[0].transcript();
    assert!(
        transcript
            .contains("user: text \"my name is Ada\"\nassistant: text \"Hello Ada.\"\nuser: text \"what is my name?\""),
        "{transcript}"
    );
}

#[test]
fn client_tools_are_refused_and_the_next_request_runs() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("done")]);
    let mut tools = create(json!("weather?"));
    tools["tools"] = json!([{"type": "function", "name": "get_weather", "parameters": {"type": "object"}}]);
    let lines = session(&home, &fake, "", &[tools, create(json!("hi"))]);
    assert_eq!(lines[0]["type"], "error");
    assert_eq!(lines[0]["error"]["code"], "unsupported_parameter");
    assert_eq!(lines[0]["error"]["param"], "tools");
    assert_eq!(ends(&lines)[0]["response"]["status"], "completed");
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn an_approval_escapes_the_preview_and_preserves_the_arguments() {
    let home = TestHome::new();
    let path = "x\x1b[2K\x1b]0;title\x07\r\x08\u{202e}txt";
    let fake = FakeAnthropic::start([
        Reply::tool_use("read_file", json!({"path": path})),
        Reply::fixture("done"),
    ]);
    let lines = session(&home, &fake, "", &[create(json!("read"))]);
    let approval = approvals(&lines)[0];
    assert_eq!(
        approval["text"],
        concat!(
            "Allow read_file?\n  ",
            r#"path = "x\e[2K\e]0;title\x07\r\x08\u{202e}txt""#
        )
    );
    assert_eq!(approval["tool_call"]["arguments"], json!({"path": path}));
    assert!(!approval.to_string().contains("sk-test"));
}

#[test]
fn aw_tools_are_aw_items_and_questions_are_declined_by_default() {
    let home = TestHome::new();
    let content = "x\u{1b}[2J ".repeat(400);
    let fake = FakeAnthropic::start([Reply::write_file("answer.txt", &content), Reply::fixture("done")]);
    let lines = session(&home, &fake, "", &[create(json!("read my notes"))]);
    assert_eq!(approvals(&lines).len(), 1, "the gate asks once per call");
    let approval = lines.iter().find(|line| line["type"] == "aw:approval_request").unwrap();
    assert_eq!(approval["auto_denied"], true);
    assert_eq!(approval["choice"], "n");
    // A long argument is cut in the question's text, escaped, and whole in
    // the call it carries.
    let text = approval["text"].as_str().unwrap();
    assert!(text.starts_with("Allow write_file?\n  content = \"x\\e[2J x"), "{text}");
    assert!(text.contains("(2.3 KB, truncated)"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
    assert_eq!(approval["tool_call"]["arguments"]["content"], content.as_str());
    assert_eq!(approval["tool_call"]["arguments"]["path"], "answer.txt");
    let response = &ends(&lines)[0]["response"];
    let output = response["output"].as_array().unwrap();
    let result = output.iter().find(|item| item["type"] == "aw:tool_result").unwrap();
    assert_eq!(result["status"], "refused");
    assert!(fake.requests()[1].transcript().contains("tool_result error"));
}

#[test]
fn with_client_approvals_the_client_answers_and_the_tool_runs() {
    let home = TestHome::new();
    home.write("notes.txt", "buy milk\n");
    let fake = FakeAnthropic::start([
        Reply::tool_use("read_file", json!({"path": "notes.txt"})),
        Reply::fixture("summary"),
    ]);
    let stdin = [
        create(json!("read my notes")),
        json!({"type": "aw:approval_response", "id": "appr_1", "choice": "y"}),
    ];
    let lines = session(&home, &fake, r#"approvals = "client""#, &stdin);
    assert_eq!(approvals(&lines).len(), 1, "the gate asks once per call");
    let approval = lines.iter().find(|line| line["type"] == "aw:approval_request").unwrap();
    assert_eq!(approval.get("auto_denied"), None);
    // The request carries the call, its arguments as JSON, and the
    // question with them.
    assert_eq!(
        approval["tool_call"],
        json!({"id": "toolu_09", "name": "read_file", "arguments": {"path": "notes.txt"}})
    );
    assert_eq!(approval["text"], "Allow read_file?\n  path = \"notes.txt\"");
    let output = ends(&lines)[0]["response"]["output"].as_array().unwrap().clone();
    let kinds: Vec<&str> = output.iter().map(|item| item["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["aw:tool_call", "aw:tool_result", "message"]);
    assert_eq!(output[0]["name"], "read_file");
    assert_eq!(output[1]["output"], "buy milk\n");
    assert_eq!(output[1]["call_id"], output[0]["call_id"]);
}

/// The approval requests in `lines`.
fn approvals(lines: &[Value]) -> Vec<&Value> {
    lines
        .iter()
        .filter(|line| line["type"] == "aw:approval_request")
        .collect()
}

/// The client's `n` refuses the call: the gate asks once, the call still
/// shows as an `aw:tool_call` item, and its `aw:tool_result` is `refused`
/// with the gate's reason; the model is told.
#[test]
fn with_client_approvals_no_refuses_the_call() {
    let home = TestHome::new();
    home.write("notes.txt", "buy milk\n");
    let fake = FakeAnthropic::start([
        Reply::tool_use("read_file", json!({"path": "notes.txt"})),
        Reply::fixture("done"),
    ]);
    let stdin = [
        create(json!("read my notes")),
        json!({"type": "aw:approval_response", "id": "appr_1", "choice": "n"}),
    ];
    let lines = session(&home, &fake, r#"approvals = "client""#, &stdin);
    assert_eq!(approvals(&lines).len(), 1, "the gate asks once per call");
    let output = ends(&lines)[0]["response"]["output"].as_array().unwrap().clone();
    let kinds: Vec<&str> = output.iter().map(|item| item["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["aw:tool_call", "aw:tool_result", "message"]);
    assert_eq!(output[1]["status"], "refused");
    assert_eq!(output[1]["output"], "the user said no");
    assert_eq!(output[1]["is_error"], true);
    assert_eq!(output[1]["call_id"], output[0]["call_id"]);
    assert!(
        fake.requests()[1]
            .transcript()
            .contains(r#"tool_result error "the call was refused: the user said no""#)
    );
}

/// `a` allows the tool for the rest of the session: the gate asks about
/// the first call only, and both run.
#[test]
fn with_client_approvals_always_asks_once_for_the_session() {
    let home = TestHome::new();
    home.write("notes.txt", "buy milk\n");
    let fake = FakeAnthropic::start([
        Reply::tool_use("read_file", json!({"path": "notes.txt"})),
        Reply::fixture("summary"),
        Reply::tool_use("read_file", json!({"path": "notes.txt"})),
        Reply::fixture("done"),
    ]);
    let stdin = [
        create(json!("read my notes")),
        json!({"type": "aw:approval_response", "id": "appr_1", "choice": "a"}),
        create(json!("again")),
    ];
    let lines = session(&home, &fake, r#"approvals = "client""#, &stdin);
    assert_eq!(approvals(&lines).len(), 1, "asked about the first call only");
    let ends = ends(&lines);
    assert_eq!(ends.len(), 2);
    for end in ends {
        let output = end["response"]["output"].as_array().unwrap();
        let result = output.iter().find(|item| item["type"] == "aw:tool_result").unwrap();
        assert_eq!(result["status"], "completed", "{result}");
        assert_eq!(result["output"], "buy milk\n");
    }
}

#[test]
fn a_failed_completion_fails_the_response_and_the_session_goes_on() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("overloaded_midway"), Reply::fixture("done")]);
    let lines = session(&home, &fake, "", &[create(json!("one")), create(json!("two"))]);
    let ends = ends(&lines);
    assert_eq!(ends[0]["type"], "response.failed");
    assert_eq!(ends[0]["response"]["error"]["code"], "unavailable");
    assert_eq!(ends[0]["response"]["output"][0]["status"], "incomplete");
    assert_eq!(ends[1]["type"], "response.completed");
}
