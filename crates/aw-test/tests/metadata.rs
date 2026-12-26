//! The `aw:metadata` of aw's default components, as `make guest` builds them
//! with the SDK: the host reads every config declaration (no AW0316, no
//! AW0320), each default is a value of its own type, and secrets are taken
//! exactly where the component means them. Every tool they offer declares its
//! effect. A component built with an older
//! SDK, whose structured keys are `json`, still loads, as `any` without
//! secrets.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use aw_data::{ConfigPath, ConfigType, HookKind, Shape, check_value};
use aw_engine::ComponentInfo;
use aw_test::{FakeMcp, Harness, component, fixture};

const DEFAULTS: [&str; 19] = [
    "aw-context-basic",
    "aw-context-compact",
    "aw-context-system",
    "aw-driver-default",
    "aw-gate-ask",
    "aw-input-stdin",
    "aw-journal",
    "aw-mcp",
    "aw-model-anthropic",
    "aw-model-openai",
    "aw-model-retry",
    "aw-openresponses",
    "aw-output-cli",
    "aw-skills",
    "aw-status-usage",
    "aw-tools-fetch",
    "aw-tools-fs",
    "aw-tools-manifest",
    "aw-tools-shell",
];

/// Every position, in every key of `name`, where a reference is accepted.
fn secret_positions(info: &ComponentInfo) -> Vec<String> {
    info.metadata
        .config
        .iter()
        .flatten()
        .flat_map(|decl| decl.ty.secret_positions(&ConfigPath::key(&decl.key)))
        .collect()
}

#[test]
fn every_default_component_declares_config_the_host_reads() {
    for name in DEFAULTS {
        let info = ComponentInfo::read(&component(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        let config = info
            .metadata
            .config
            .as_ref()
            .unwrap_or_else(|| panic!("{name} declares no config: every default component does"));
        for decl in config {
            assert!(!decl.doc.is_empty(), "{name}.{} has no doc", decl.key);
            if let Some(default) = &decl.default {
                let at = ConfigPath::key(&decl.key);
                check_value(&decl.ty, &Shape::of_json(default), &at, false).unwrap_or_else(|(path, problem)| {
                    panic!(
                        "{name}: the default of `{}` is not a value of its type: {path}: {problem:?}",
                        decl.key
                    )
                });
            }
        }
        // A setting never targets a key that takes secrets (AW0320 would
        // have refused the component above, but say it here too).
        for setting in &info.metadata.settings {
            let target = config.iter().find(|decl| decl.key == setting.key);
            assert!(
                !target.is_some_and(|decl| decl.ty.takes_secrets()),
                "{name}: setting `{}` takes secrets",
                setting.key
            );
        }
    }
}

#[test]
fn default_components_take_secrets_exactly_where_they_mean_to() {
    let positions = |name: &str| secret_positions(&ComponentInfo::read(&component(name)).unwrap());
    assert_eq!(positions("aw-tools-fetch"), ["headers.*.*"]);
    assert_eq!(positions("aw-model-anthropic"), ["api_key"]);
    assert_eq!(positions("aw-model-openai"), ["api_key"]);
    assert_eq!(positions("aw-mcp"), ["mcpServers.*.**"]);
    assert_eq!(positions("aw-journal"), ["token"]);
    for name in DEFAULTS {
        if ![
            "aw-tools-fetch",
            "aw-model-anthropic",
            "aw-model-openai",
            "aw-mcp",
            "aw-journal",
        ]
        .contains(&name)
        {
            assert_eq!(positions(name), Vec::<String>::new(), "{name} takes no secret");
        }
    }
    // The structured keys are declared to their depth, not as `json`.
    let fetch = ComponentInfo::read(&component("aw-tools-fetch")).unwrap();
    let headers = fetch
        .metadata
        .config
        .unwrap()
        .into_iter()
        .find(|decl| decl.key == "headers")
        .unwrap();
    assert_eq!(
        headers.ty,
        ConfigType::Map(Box::new(ConfigType::Map(Box::new(ConfigType::Secret))))
    );
    let usage = ComponentInfo::read(&component("aw-status-usage")).unwrap();
    let config = usage.metadata.config.unwrap();
    let prices = config.iter().find(|decl| decl.key == "prices").unwrap();
    let ConfigType::Map(price) = &prices.ty else {
        panic!("{:?}", prices.ty);
    };
    let ConfigType::Table(keys) = price.as_ref() else {
        panic!("{price:?}");
    };
    let keys: Vec<_> = keys.iter().map(|key| (key.key.as_str(), key.required)).collect();
    assert_eq!(
        keys,
        [
            ("input", true),
            ("output", true),
            ("cache-read", false),
            ("cache-write", false)
        ]
    );
}

/// The tools `name` offers with `config` and `permissions` (TOML) in `dir`,
/// each with the value of its `aw.effect`, if it declares one.
async fn effects(name: &str, config: &str, permissions: &str, dir: &Path) -> Vec<(String, Option<String>)> {
    let mut hook = Harness::load(component(name))
        .unwrap()
        .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(config.parse().unwrap())
        .with_permissions(permissions.parse().unwrap())
        .work_dir(dir)
        .start()
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    let tools = hook.list().await.unwrap().unwrap();
    tools
        .into_iter()
        .map(|tool| {
            let effect = tool.ext.into_iter().find(|(key, _)| key == "aw.effect");
            (tool.name, effect.map(|(_, value)| value))
        })
        .collect()
}

/// A component, its config and permissions (TOML), and the effect each of its
/// tools declares.
type EffectCase<'a> = (&'a str, &'a str, &'a str, &'a [(&'a str, &'a str)]);

#[test]
fn every_tool_of_the_default_components_declares_its_effect() {
    let mcp = FakeMcp::start();
    let servers = format!("mcpServers = {{ web = {{ url = \"{}\" }} }}", mcp.url());
    let web = format!("http = [\"{}\"]\nschemes = [\"http\"]", mcp.address());
    let read = "fs = [{ host = '{cwd}', mode = 'ro' }]";
    let write = "fs = [{ host = '{cwd}', mode = 'rw' }]";
    let shell = format!("{write}\nprocess = ['sh', 'git']");
    let cases: [EffectCase; 9] = [
        // It passes on the tools below it and has none of its own.
        ("aw-journal", "url = 'http://127.0.0.1:1'", "", &[]),
        (
            "aw-mcp",
            &servers,
            &web,
            &[("web__echo", "once"), ("web__fail", "once")],
        ),
        (
            "aw-skills",
            "",
            read,
            &[("skill_activate", "once"), ("skill_read", "pure")],
        ),
        ("aw-tools-fetch", "", write, &[("fetch", "pure"), ("download", "once")]),
        (
            "aw-tools-fetch",
            "methods = ['GET', 'POST']",
            write,
            &[("fetch", "once"), ("download", "once")],
        ),
        (
            "aw-tools-fs",
            "",
            write,
            &[
                ("read_file", "pure"),
                ("write_file", "idempotent"),
                ("list_dir", "pure"),
                ("edit_file", "once"),
                ("delete_file", "once"),
            ],
        ),
        (
            "aw-tools-manifest",
            "",
            "manifest = true",
            &[
                ("manifest_show", "once"),
                ("manifest_available", "once"),
                ("manifest_reference", "once"),
                ("manifest_add_hook", "once"),
                ("manifest_remove_hook", "once"),
                ("manifest_set_config", "once"),
                ("manifest_set_permissions", "once"),
                ("manifest_set_limits", "once"),
                ("manifest_move_hook", "once"),
                ("manifest_bind", "once"),
                ("manifest_preview", "once"),
            ],
        ),
        ("aw-tools-shell", "", &shell, &[("shell", "once")]),
        ("aw-tools-shell", "program = ['git']", &shell, &[("git", "once")]),
    ];
    // A new component with tools needs a case here.
    for name in DEFAULTS {
        let info = ComponentInfo::read(&component(name)).unwrap();
        assert_eq!(
            info.hooks.iter().any(|hook| hook.kind == HookKind::Tools),
            cases.iter().any(|(case, ..)| *case == name),
            "{name}: whether it offers tools, and whether this test lists them"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join("skills/pdf");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: pdf\ndescription: Reads PDF files.\n---\nRun the extractor.\n",
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    for (name, config, permissions, expected) in cases {
        let declared = runtime.block_on(effects(name, config, permissions, dir.path()));
        let expected: Vec<_> = expected
            .iter()
            .map(|(tool, effect)| (tool.to_string(), Some(format!("\"{effect}\""))))
            .collect();
        assert_eq!(declared, expected, "{name} with `{config}`");
    }
}

/// `fixture` with one more `aw:metadata` custom section holding `json`, as
/// a component built before config declarations were structured.
fn with_metadata(fixture_name: &str, metadata: &str) -> Vec<u8> {
    let mut bytes = std::fs::read(fixture(fixture_name)).unwrap();
    let name = b"aw:metadata";
    let mut body = leb128(name.len());
    body.extend_from_slice(name);
    body.extend_from_slice(metadata.as_bytes());
    bytes.push(0);
    bytes.extend(leb128(body.len()));
    bytes.extend(body);
    bytes
}

fn leb128(mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

#[test]
fn an_older_json_declaration_still_loads_as_any_without_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.wasm");
    std::fs::write(
        &path,
        with_metadata(
            "output",
            r#"{"aw":1,"config":[{"key":"layout","doc":"How to lay out, as JSON.","type":"json"},{"key":"names","doc":"Names.","type":"strings"},{"key":"token","doc":"A token.","type":"string","secret":true}]}"#,
        ),
    )
    .unwrap();
    let info = ComponentInfo::read(&path).unwrap_or_else(|error| panic!("{error}"));
    let config = info.metadata.config.unwrap();
    let types: Vec<_> = config.iter().map(|decl| (decl.key.as_str(), decl.ty.clone())).collect();
    assert_eq!(
        types,
        [
            ("layout", ConfigType::Any { secrets: false }),
            ("names", ConfigType::List(Box::new(ConfigType::String))),
            ("token", ConfigType::Secret),
        ]
    );
}
