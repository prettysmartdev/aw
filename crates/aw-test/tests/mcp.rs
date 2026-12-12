//! `aw-mcp` against fake MCP servers: one over streamable HTTP on loopback
//! and one over stdio, with invalid and ungranted servers skipped.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_test::hooks::ToolCall;
use aw_test::{FakeMcp, Harness, Running, component};

fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

/// The MCP hook with `servers` (TOML) and `permissions` (TOML).
async fn mcp(servers: &str, permissions: &str) -> Running {
    Harness::load(component("aw-mcp"))
        .unwrap()
        .cache_dir(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(format!("mcpServers = {{ {servers} }}").parse().unwrap())
        .with_permissions(permissions.parse().unwrap())
        .start()
        .await
        .unwrap_or_else(|error| panic!("{error}"))
}

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: "call-1".into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

#[test]
fn tools_of_http_and_stdio_servers_are_offered_and_called() {
    let fake = FakeMcp::start();
    let stdio = env!("CARGO_BIN_EXE_fake-mcp-stdio");
    let record = block(async {
        let mut hook = mcp(
            &format!(
                r#"web = {{ type = "streamable-http", url = "{}" }}, local = {{ command = '{stdio}' }}"#,
                fake.url()
            ),
            &format!(
                "http = [\"{}\"]\nschemes = [\"http\"]\nprocess = ['{stdio}']\nfs = [{{ host = '{{cwd}}', guest = '/work' }}]",
                fake.address()
            ),
        )
        .await;
        let tools = hook.list().await.unwrap().unwrap();
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["local__echo", "local__fail", "web__echo", "web__fail"]);
        hook.call_tool(call("web__echo", r#"{"text":"over http"}"#))
            .await
            .unwrap()
            .unwrap();
        hook.call_tool(call("local__echo", r#"{"text":"over stdio"}"#))
            .await
            .unwrap()
            .unwrap();
        hook.call_tool(call("local__fail", "{}")).await.unwrap().unwrap();
        hook.call_tool(call("read_file", "{}")).await.unwrap().unwrap_err();
        hook.record()
    });
    insta::assert_snapshot!(
        "mcp_calls",
        record
            .replace(env!("CARGO_BIN_EXE_fake-mcp-stdio"), "[FAKE]")
            .replace(fake.address(), "[ADDRESS]")
    );

    let requests = fake.requests();
    let methods: Vec<_> = requests
        .iter()
        .map(|request| request.body["method"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "tools/call"
        ]
    );
    assert_eq!(requests[0].header("mcp-session-id"), None);
    for request in &requests[1..] {
        assert_eq!(request.header("mcp-session-id"), Some(aw_test::mcp::SESSION));
        assert_eq!(request.header("mcp-protocol-version"), Some("2025-06-18"));
    }
}

#[test]
fn invalid_and_ungranted_servers_are_skipped() {
    let fake = FakeMcp::start();
    let record = block(async {
        let mut hook = mcp(
            &format!(
                r#"web = {{ url = "{}" }}, shell = {{ command = "sh", args = ["-c", "echo"] }}, odd = {{ type = "stdio", command = "x", shell = true }}, old = {{ type = "sse", url = "{}" }}, closed = {{ url = "http://127.0.0.1:9/mcp" }}"#,
                fake.url(),
                fake.url()
            ),
            &format!(r#"http = ["{}", "127.0.0.1:9"], schemes = ["http"]"#, fake.address()),
        )
        .await;
        let tools = hook.list().await.unwrap().unwrap();
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["web__echo", "web__fail"]);
        hook.record()
    });
    insta::assert_snapshot!("mcp_skipped", record.replace(fake.address(), "[ADDRESS]"));
}
