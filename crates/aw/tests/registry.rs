//! End-to-end tests of components from a registry: the `aw` binary against
//! a loopback fake OCI registry, never a real one.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use aw_test::{FakeRegistry, Fault, MANIFEST_HEADER, TestHome, fixture, hook};
use common::{aw, transcript};

/// A registry with the model fixture published as `hooks/model:1.0`.
fn registry() -> FakeRegistry {
    let registry = FakeRegistry::start();
    registry.publish("hooks/model", "1.0", &std::fs::read(fixture("model")).unwrap());
    registry
}

/// A one-turn agent whose model hook comes from `source`.
fn agent(source: &str) -> String {
    format!(
        "{MANIFEST_HEADER}{}{}\n[[hook]]\nname = \"model\"\nkind = \"model\"\nsource = \"{source}\"\n{}",
        hook("driver", "driver", "driver", ""),
        hook("input", "input", "input", r#"config = { messages = '["hello"]' }"#),
        hook("output", "output", "output", ""),
    )
}

#[test]
fn a_registry_component_is_fetched_pinned_and_then_cached() {
    let home = TestHome::new();
    let registry = registry();
    let source = registry.source("hooks/model", "1.0");
    home.write("aw.toml", &agent(&source));
    snapshot!("registry_first_run", transcript(&home, aw(&home).arg("run")));
    let lock = std::fs::read_to_string(home.work_dir().join("aw.lock")).unwrap();
    assert!(lock.contains(&source), "{lock}");

    let requests = registry.requests().len();
    snapshot!("registry_cached_run", transcript(&home, &mut aw(&home)));
    assert_eq!(
        registry.requests().len(),
        requests,
        "a pinned, cached component needs no registry"
    );
}

#[test]
fn add_fetches_a_registry_component_and_pins_it() {
    let home = TestHome::new();
    let registry = registry();
    home.write("aw.toml", MANIFEST_HEADER);
    let source = registry.source("hooks/model", "1.0");
    snapshot!(
        "registry_add",
        transcript(&home, aw(&home).args(["add", &source, "--yes"]))
    );
    let manifest = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    assert!(manifest.contains(&format!("source = \"{source}\"")), "{manifest}");
    let lock = std::fs::read_to_string(home.work_dir().join("aw.lock")).unwrap();
    assert!(lock.contains("hook = \"model\""), "{lock}");
}

#[test]
fn inspect_reads_a_registry_component() {
    let home = TestHome::new();
    let registry = registry();
    let output = aw(&home)
        .args(["inspect", "--json", &registry.source("hooks/model", "1.0")])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["hooks"][0]["kind"], "model");
}

#[test]
fn a_tampered_component_is_rejected_and_not_cached() {
    let home = TestHome::new();
    let registry = registry();
    home.write("aw.toml", &agent(&registry.source("hooks/model", "1.0")));
    registry.fault(Fault::TamperBlob);
    snapshot!("registry_tampered", transcript(&home, aw(&home).arg("check")));
    aw(&home).arg("check").assert().success();
}

#[test]
fn registry_failures_are_designed_errors() {
    let home = TestHome::new();
    let registry = registry();
    home.write("aw.toml", &agent(&registry.source("hooks/model", "2.0")));
    snapshot!("registry_not_found", transcript(&home, aw(&home).arg("check")));

    home.write("aw.toml", &agent("oci://127.0.0.1:9/hooks/model:1.0"));
    snapshot!("registry_unreachable", transcript(&home, aw(&home).arg("check")));

    home.write("aw.toml", &agent("aw:model"));
    snapshot!("registry_invalid_source", transcript(&home, aw(&home).arg("check")));
}

#[test]
fn private_components_need_a_token_for_their_registry() {
    let home = TestHome::new();
    let registry = registry().with_private_token("me", "s3cret");
    home.write("aw.toml", &agent(&registry.source("hooks/model", "1.0")));
    snapshot!("registry_denied", transcript(&home, aw(&home).arg("check")));

    let auth = format!("{}=me:s3cret", registry.address());
    aw(&home).arg("check").env("AW_REGISTRY_AUTH", auth).assert().success();

    snapshot!(
        "registry_auth_invalid",
        transcript(&home, aw(&home).arg("check").env("AW_REGISTRY_AUTH", "s3cret"))
    );
}
