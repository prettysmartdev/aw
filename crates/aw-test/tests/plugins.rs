//! Agent Plugins in aw's default agent: the specification's example plugin
//! loads with its broken and unsupported parts left out, a plugin's skills,
//! MCP servers and own aw hooks join the agent with only the grants the
//! manifest gives, and its files are pinned in the lock.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use aw_data::{HookOrigin, Lockfile, ManifestError};
use aw_engine::{EngineError, Runtime};
use aw_test::{FakeAnthropic, FakeMcp, MANIFEST_HEADER, Reply, ScriptedTerminal, TestHome, component};

fn model(fake: &FakeAnthropic) -> String {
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

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The tools and system prompt of the first request the model was sent.
fn first_request(fake: &FakeAnthropic) -> (Vec<String>, String) {
    let request = &fake.requests()[0];
    let tools = request.body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    let system = request.body["system"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (tools, system)
}

#[test]
fn the_specifications_example_plugin_loads() {
    let home = TestHome::new();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/plugins/reports-plugin");
    copy_dir(&fixture, &home.work_dir().join("plugins/reports-plugin"));
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let manifest = format!(
        "{}\n[[plugin]]\npath = \"plugins/reports-plugin\"\n{}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        model(&fake)
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let resolved = home.resolve_with_builtin(&manifest, &env);
    let names: Vec<_> = resolved
        .hooks()
        .iter()
        .filter(|hook| matches!(hook.origin, HookOrigin::Plugin { .. }))
        .map(|hook| hook.name.as_str())
        .collect();
    assert_eq!(names, ["reports-plugin:skills", "reports-plugin:mcp"]);
    assert!(resolved.warnings().is_empty(), "{:?}", resolved.warnings());
    let terminal = ScriptedTerminal::chat(["hi"]);
    home.run_on(&resolved, &env, &terminal).outcome();
    let (tools, system) = first_request(&fake);
    // The validator is not in the plugin and the API is not granted, so
    // both are skipped, and the `sse` server is a transport aw does not
    // speak: none fails the session.
    assert_eq!(tools, ["skill_activate", "skill_read"]);
    assert!(system.contains("<name>summarize</name>"), "{system}");
}

/// A plugin with a skill, an HTTP and a stdio MCP server, and an aw hook
/// of its own (the default context component, saying where it is from).
fn write_plugin(home: &TestHome, mcp: &FakeMcp) {
    let root = home.work_dir().join("plugins/devtools");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("dev.prettysmart.aw")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_fake-mcp-stdio"), root.join("bin/server")).unwrap();
    std::fs::copy(
        component("aw-context-basic"),
        root.join("dev.prettysmart.aw/context.wasm"),
    )
    .unwrap();
    home.write(
        "plugins/devtools/plugin.json",
        r#"{"$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name": "devtools",
            "extensions": {"dev.prettysmart.aw": {"hooks": [{"name": "context", "kind": "context", "path": "context.wasm", "config": {"system": "From the plugin."}, "permissions": {"process": ["sh"]}}]}}}"#,
    );
    home.write(
        "plugins/devtools/mcp.json",
        &format!(
            r#"{{"$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json", "mcpServers": {{
                "web": {{"type": "streamable-http", "url": "{}"}},
                "local": {{"type": "stdio", "command": "./bin/server", "args": ["${{PLUGIN_DATA}}"]}}}}}}"#,
            mcp.url()
        ),
    );
    home.write(
        "plugins/devtools/skills/deploy/SKILL.md",
        "---\nname: deploy\ndescription: Deploys.\n---\nDeploy carefully.\n",
    );
}

#[test]
fn a_plugins_parts_join_the_agent_with_the_manifests_grants() {
    let home = TestHome::new();
    let mcp = FakeMcp::start();
    write_plugin(&home, &mcp);
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    // The plugin's context hook is a second `aw-context-basic`: the alias says
    // whose `--append-system` is the default one's.
    let manifest = format!(
        "{}\n[aw.aliases]\nappend-system = \"context.append_system\"\n\n[[plugin]]\npath = \"plugins/devtools\"\npermissions = {{ http = [\"{}\"], schemes = [\"http\"], process = [\"./bin/server\"] }}\nhooks = {{ context = {{}} }}\n{}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        mcp.address(),
        model(&fake)
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let resolved = home.resolve_with_builtin(&manifest, &env);
    let context = resolved.hook("devtools:context").unwrap();
    assert!(
        context.grants.process.is_empty(),
        "a plugin's own grants are never applied"
    );
    let terminal = ScriptedTerminal::chat(["hi"]);
    let run = home.run_on(&resolved, &env, &terminal);
    run.outcome();
    let (tools, system) = first_request(&fake);
    assert_eq!(
        tools,
        [
            "local__echo",
            "local__fail",
            "web__echo",
            "web__fail",
            "skill_activate",
            "skill_read"
        ],
        "{}",
        terminal.screen()
    );
    assert!(system.starts_with("From the plugin."), "{system}");
    assert!(system.contains("<name>deploy</name>"), "{system}");
    let data = home.aw_home().join("data/plugins/devtools");
    assert!(data.is_dir(), "the plugin's data directory is made for it");

    let lock = Lockfile::load(&resolved.lock_path()).unwrap();
    assert_eq!(
        lock.plugin_pin("devtools", "plugins/devtools"),
        Some(&resolved.plugins()[0].digest),
        "the plugin's files are pinned"
    );
}

#[test]
fn a_changed_plugin_is_refused_until_it_is_pinned_again() {
    let home = TestHome::new();
    let mcp = FakeMcp::start();
    write_plugin(&home, &mcp);
    let manifest = format!(
        "{}\n[[plugin]]\npath = \"plugins/devtools\"\nmcp = false\n",
        MANIFEST_HEADER.replace("defaults = false\n", "")
    );
    let env = home.env();
    let runtime = Runtime::new().unwrap();
    let block = |future| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    };
    let mut resolved = home.resolve_with_builtin(&manifest, &env);
    assert!(resolved.hook("devtools:mcp").is_none(), "`mcp = false` leaves it out");
    block(home.prepare(&runtime, &mut resolved)).unwrap();
    home.write(
        "plugins/devtools/skills/deploy/SKILL.md",
        "---\nname: deploy\ndescription: Deploys anything.\n---\n",
    );
    let mut changed = home.resolve_with_builtin(&manifest, &env);
    match block(home.prepare(&runtime, &mut changed)) {
        Err(EngineError::Manifest(error)) => {
            assert!(matches!(*error, ManifestError::PluginChanged { ref plugin, .. } if plugin == "devtools"));
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
}
