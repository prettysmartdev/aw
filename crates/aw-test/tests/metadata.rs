//! The `aw:metadata` of aw's default components, as `make guest` builds them
//! with the SDK: the host reads every config declaration (no AW0316, no
//! AW0320), each default is a value of its own type, and secrets are taken
//! exactly where the component means them. A component built with an older
//! SDK, whose structured keys are `json`, still loads, as `any` without
//! secrets.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_data::{ConfigPath, ConfigType, Shape, check_value};
use aw_engine::ComponentInfo;
use aw_test::{component, fixture};

const DEFAULTS: [&str; 18] = [
    "aw-context-basic",
    "aw-context-compact",
    "aw-context-system",
    "aw-driver-default",
    "aw-gate-ask",
    "aw-input-stdin",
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
    for name in DEFAULTS {
        if !["aw-tools-fetch", "aw-model-anthropic", "aw-model-openai", "aw-mcp"].contains(&name) {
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
