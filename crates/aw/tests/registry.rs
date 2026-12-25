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

/// Preparing a container image: everything is fetched, pinned and compiled
/// without the key, then the agent runs with the key and no registry.
#[test]
fn an_agent_prepared_without_its_key_runs_with_it_and_without_the_registry() {
    const KEY: &str = "sk-image-s3cret";
    let home = TestHome::new();
    let registry = registry();
    let source = registry.source("hooks/model", "1.0");
    let line = format!("source = \"{source}\"\n");
    let manifest = agent(&source).replace(
        &line,
        &format!("{line}config = {{ reply = {{ env = \"MODEL_KEY\", format = \"key {{}}\" }} }}\n"),
    );
    home.write("agent.toml", &manifest);
    let agent = |args: &[&str]| {
        let mut command = aw(&home);
        command.args(args).args(["-m", "agent.toml"]);
        command
    };

    snapshot!("prepare_update", transcript(&home, &mut agent(&["update"])));
    let lock = home.work_dir().join("agent.lock");
    let pinned = std::fs::read(&lock).unwrap();
    let modified = std::fs::metadata(&lock).unwrap().modified().unwrap();
    assert!(String::from_utf8_lossy(&pinned).contains(&source));
    assert!(
        home.files().iter().any(|file| file.ends_with(".cwasm")),
        "compiled: {:?}",
        home.files()
    );

    snapshot!("prepare_check", transcript(&home, &mut agent(&["check"])));
    snapshot!(
        "prepare_run_without_key",
        transcript(&home, &mut agent(&["run", "-p", "hello"]))
    );
    assert!(
        !home.aw_home().join("state/sessions").exists(),
        "no session started without the key"
    );

    registry.block();
    let requests = registry.requests().len();
    let output = agent(&["run", "-p", "hello"]).env("MODEL_KEY", KEY).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let trace = home
        .files()
        .into_iter()
        .find(|file| file.ends_with("hooks/driver/trace"))
        .unwrap();
    let trace = std::fs::read_to_string(home.root().join(trace)).unwrap();
    assert!(
        trace.contains(&format!("assistant: key {KEY}")),
        "the hook got its key: {trace}"
    );
    assert_eq!(registry.requests().len(), requests, "nothing was asked of the registry");
    assert_eq!(std::fs::read(&lock).unwrap(), pinned);
    assert_eq!(std::fs::metadata(&lock).unwrap().modified().unwrap(), modified);

    // The registry really is unreachable: without the cache the run fails.
    let output = agent(&["run", "-p", "hello"])
        .env("MODEL_KEY", KEY)
        .env("AW_CACHE_DIR", home.root().join("empty-cache"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("could not reach"), "{stderr}");
}

/// `aw check` prepares an image too, on the lock's pins: it fetches by the
/// pinned digest when the tag has moved, and leaves the lock as it is.
#[test]
fn check_prepares_the_pinned_components_when_a_tag_has_moved() {
    let home = TestHome::new();
    let registry = registry();
    home.write("agent.toml", &agent(&registry.source("hooks/model", "1.0")));
    let run = |command: &str, cache: &str| {
        aw(&home)
            .args([command, "-m", "agent.toml"])
            .env("AW_CACHE_DIR", home.root().join(cache))
            .assert()
            .success();
    };
    run("update", "author");
    let lock = home.work_dir().join("agent.lock");
    let pinned = std::fs::read(&lock).unwrap();

    registry.publish("hooks/model", "1.0", &std::fs::read(fixture("settings")).unwrap());
    run("check", "image");
    registry.block();
    run("run", "image");
    assert_eq!(std::fs::read(&lock).unwrap(), pinned);
}
