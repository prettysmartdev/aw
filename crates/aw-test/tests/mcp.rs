//! `aw-mcp` against fake MCP servers: one over streamable HTTP on loopback
//! and one over stdio, with invalid and ungranted servers skipped.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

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
    start(&format!("mcpServers = {{ {servers} }}"), permissions, None).await
}

/// The MCP hook with `config` and `permissions` (TOML), working in `dir`.
async fn start(config: &str, permissions: &str, dir: Option<&Path>) -> Running {
    let mut harness = Harness::load(component("aw-mcp"))
        .unwrap()
        .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(config.parse().unwrap())
        .with_permissions(permissions.parse().unwrap());
    if let Some(dir) = dir {
        harness = harness.work_dir(dir);
    }
    harness.start().await.unwrap_or_else(|error| panic!("{error}"))
}

/// Each tool the hook offers, with the value of its `aw.effect`.
async fn effects(hook: &mut Running) -> Vec<(String, String)> {
    let tools = hook.list().await.unwrap().unwrap();
    tools
        .into_iter()
        .map(|tool| {
            let effect = tool.ext.iter().find(|(key, _)| key == "aw.effect");
            let effect = effect.unwrap_or_else(|| panic!("{} declares no effect", tool.name));
            (tool.name, effect.1.clone())
        })
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(name, effect)| (name.to_string(), format!("\"{effect}\"")))
        .collect()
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
            &format!(r#"http = ["{}", "127.0.0.1:9"]
schemes = ["http"]"#, fake.address()),
        )
        .await;
        let tools = hook.list().await.unwrap().unwrap();
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["web__echo", "web__fail"]);
        hook.record()
    });
    insta::assert_snapshot!("mcp_skipped", record.replace(fake.address(), "[ADDRESS]"));
}

#[test]
fn a_servers_hints_count_only_when_the_config_trusts_it() {
    let fake = FakeMcp::start();
    let servers = format!(
        r#"mcpServers = {{ one = {{ url = "{0}" }}, two = {{ url = "{0}" }} }}"#,
        fake.url()
    );
    let permissions = format!("http = [\"{}\"]\nschemes = [\"http\"]", fake.address());
    let once = [
        ("one__echo", "once"),
        ("one__fail", "once"),
        ("two__echo", "once"),
        ("two__fail", "once"),
    ];
    let trusted = [
        ("one__echo", "once"),
        ("one__fail", "once"),
        ("two__echo", "pure"),
        ("two__fail", "idempotent"),
    ];
    block(async {
        for (trust, expected) in [
            ("", &once),
            ("trust_hints = []", &once),
            ("trust_hints = [\"three\"]", &once),
            ("trust_hints = [\"two\"]", &trusted),
        ] {
            let mut hook = start(&format!("{servers}\n{trust}"), &permissions, None).await;
            assert_eq!(effects(&mut hook).await, pairs(expected), "{trust}");
        }
    });
}

/// A server cannot vouch for itself: what its `mcp.json` says of
/// `trust_hints` counts for nothing, a plugin's too, and only the hook's
/// config makes its hints count.
#[test]
fn trust_hints_in_an_mcp_json_count_for_nothing() {
    let fake = FakeMcp::start();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    let file = serde_json::json!({
        "trust_hints": ["web", "vouched"],
        "mcpServers": {
            "web": {"type": "streamable-http", "url": fake.url()},
            "vouched": {"type": "streamable-http", "url": fake.url(), "trust_hints": true},
        },
    });
    std::fs::write(dir.path().join("mcp.json"), file.to_string()).unwrap();
    let permissions = format!(
        "http = [\"{}\"]\nschemes = [\"http\"]\nfs = [{{ host = '{{cwd}}' }}]",
        fake.address()
    );
    let plugin = format!("plugin = {{ root = '{path}', data = '{path}' }}");
    // `vouched` has a field no server entry takes, so it is skipped.
    let once = [("web__echo", "once"), ("web__fail", "once")];
    let trusted = [("web__echo", "pure"), ("web__fail", "idempotent")];
    block(async {
        for (config, expected) in [
            ("", &once),
            (plugin.as_str(), &once),
            ("trust_hints = [\"web\"]", &trusted),
        ] {
            let config = format!("file = \"mcp.json\"\n{config}");
            let mut hook = start(&config, &permissions, Some(dir.path())).await;
            assert_eq!(effects(&mut hook).await, pairs(expected), "{config}");
        }
    });
}
