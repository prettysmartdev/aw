//! `aw-model-openai` against a fake Chat Completions API on loopback: a
//! whole agent turn with tool calls, Ollama's whole tool calls, and the
//! errors a user meets first.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_test::hooks::{Message, ModelEvent, Part, Request, Role};
use aw_test::{FakeOpenAi, Harness, Key, MANIFEST_HEADER, Reply, Running, ScriptedTerminal, TestHome, component};

macro_rules! snapshot {
    ($name:expr, $text:expr) => {
        insta::with_settings!({
            filters => vec![(r"\d+\.\ds", "[TIME]"), (r"127\.0\.0\.1:\d+", "[ADDRESS]")],
        }, {
            insta::assert_snapshot!($name, $text);
        });
    };
}

/// aw's default agent with the OpenAI model hook, talking to `fake`, and
/// the file tools.
fn agent(home: &TestHome, fake: &FakeOpenAi, model: &str, terminal: &ScriptedTerminal) {
    let manifest = format!(
        r#"{}
[[hook]]
name = "openai"
kind = "model"
path = '{}'
config = {{ model = "{model}", api_key = {{ env = "OPENAI_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}

[[hook]]
name = "fs"
kind = "tools"
path = '{}'
permissions = {{ fs = [{{ host = "{{cwd}}", guest = "/work", mode = "rw" }}] }}
"#,
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        component("aw-model-openai").display(),
        fake.url(),
        fake.address(),
        component("aw-tools-fs").display(),
    );
    let env = home.env().with_var("OPENAI_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal).outcome();
}

fn requests(fake: &FakeOpenAi) -> String {
    fake.requests()
        .iter()
        .enumerate()
        .map(|(n, request)| format!("--- request {}\n{}\n", n + 1, request.transcript()))
        .collect()
}

#[test]
fn a_streamed_tool_call_runs_and_its_result_goes_back() {
    let home = TestHome::new();
    home.write("notes.txt", "buy milk\n");
    let fake = FakeOpenAi::start([Reply::openai_fixture("read_notes"), Reply::openai_fixture("summary")]);
    let terminal = ScriptedTerminal::chat(["what do my notes say?"]).keys([Key::Char('y')]);
    agent(&home, &fake, "gpt-6.2-astra", &terminal);
    snapshot!("openai_screen", terminal.screen());
    snapshot!("openai_requests", requests(&fake));

    let request = &fake.requests()[0];
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(request.header("authorization"), Some("Bearer sk-test"));
    assert_eq!(request.body["model"], "gpt-6.2-astra");
    assert_eq!(request.body["stream_options"]["include_usage"], true);
    assert!(request.body.get("max_completion_tokens").is_none());
    assert_eq!(request.body["tools"][0]["type"], "function");
    assert_eq!(request.body["tools"][0]["function"]["name"], "read_file");
}

#[test]
fn whole_tool_calls_from_ollama_still_run() {
    let home = TestHome::new();
    home.write("notes.txt", "buy milk\n");
    let fake = FakeOpenAi::start([
        Reply::openai_fixture("ollama_read_notes"),
        Reply::openai_fixture("summary"),
    ]);
    let terminal = ScriptedTerminal::chat(["what do my notes say?"]).keys([Key::Char('y')]);
    agent(&home, &fake, "qwen3:8b", &terminal);
    let second = fake.requests()[1].transcript();
    assert!(second.contains(r#"tool: tool_result "buy milk\n""#), "{second}");
    assert!(terminal.screen().contains("The notes say"), "{}", terminal.screen());
}

/// The OpenAI hook alone, talking to `base_url` with `grant`.
async fn openai(base_url: &str, grant: &str, model: &str) -> Running {
    let config = format!(
        r#"model = "{model}"
api_key = {{ env = "OPENAI_API_KEY" }}
base_url = "{base_url}""#
    );
    Harness::load(component("aw-model-openai"))
        .unwrap()
        .cache_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(config.parse().unwrap())
        .with_permissions(
            format!(
                r#"http = ["{grant}"]
schemes = ["http"]"#
            )
            .parse()
            .unwrap(),
        )
        .with_var("OPENAI_API_KEY", "sk-test")
        .start()
        .await
        .unwrap_or_else(|error| panic!("{error}"))
}

fn hi() -> Request {
    Request {
        system: vec![],
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text("hi".into())],
        }],
        tools: vec![],
        params: vec![],
        meta: vec![],
    }
}

/// The error a completion's events end with.
fn failure(events: Vec<ModelEvent>) -> String {
    match events.last() {
        Some(ModelEvent::Error(error)) => format!("{error:?}"),
        other => panic!("the completion did not fail: {other:?}"),
    }
}

/// The error a completion answered with `reply` fails with.
fn error_for(reply: Reply, model: &str) -> String {
    let fake = FakeOpenAi::start([reply]);
    block(async {
        let mut hook = openai(&fake.url(), fake.address(), model).await;
        failure(hook.complete(hi()).await.unwrap())
    })
}

fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

#[test]
fn errors_say_what_to_do() {
    let rejected = error_for(
        Reply::openai_error(401, "invalid_api_key", "Incorrect API key provided: sk-test."),
        "gpt-6.2-astra",
    );
    assert!(
        rejected.contains("rejected the API key: Incorrect API key provided"),
        "{rejected}"
    );
    let quota = error_for(
        Reply::openai_error(429, "insufficient_quota", "You exceeded your current quota."),
        "gpt-6.2-astra",
    );
    assert!(quota.contains("out of credit") && quota.contains("billing"), "{quota}");
    let limited = error_for(
        Reply::openai_error(429, "rate_limit_exceeded", "Rate limit reached."),
        "gpt-6.2-astra",
    );
    assert!(limited.contains("rate limited"), "{limited}");
    let missing = error_for(
        Reply::openai_error(404, "model_not_found", "The model `gpt-9` does not exist."),
        "gpt-9",
    );
    assert!(
        missing.contains("no model `gpt-9`") && missing.contains("`model` config"),
        "{missing}"
    );
}

#[test]
fn a_server_that_is_not_running_is_named() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let error = block(async {
        let mut hook = openai(
            &format!("http://127.0.0.1:{port}/v1"),
            &format!("127.0.0.1:{port}"),
            "m",
        )
        .await;
        failure(hook.complete(hi()).await.unwrap())
    });
    assert!(
        error.contains(&format!("could not connect to 127.0.0.1:{port}")) && error.contains("running"),
        "{error}"
    );
}
