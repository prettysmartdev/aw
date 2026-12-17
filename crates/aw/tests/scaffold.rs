//! End-to-end tests of writing a hook: `aw new` for every kind, then
//! `aw test` builds it and runs its case, `aw check` loads it in a manifest,
//! and `aw test --record` records with a model.
//!
//! Each crate builds offline against aw-sdk in this checkout (patched in
//! for the released version `aw new` names), with the guest
//! workspace's lock file and one shared target directory, so after the first
//! crate each build takes seconds. Set `AW_SKIP_SCAFFOLD=1` to skip them.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use aw_test::{FakeAnthropic, MANIFEST_HEADER, Reply, TestHome, hook};
use common::aw;

fn skipped() -> bool {
    std::env::var_os("AW_SKIP_SCAFFOLD").is_some()
}

/// `aw` able to run cargo: the toolchain's variables pass through, builds
/// go offline into one target directory shared by every crate.
fn aw_building(home: &TestHome) -> Command {
    let mut command = aw(home);
    let real_home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let var = |name: &str, default: PathBuf| std::env::var_os(name).map_or(default, PathBuf::from);
    command
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("RUSTUP_HOME", var("RUSTUP_HOME", real_home.join(".rustup")))
        .env("CARGO_HOME", var("CARGO_HOME", real_home.join(".cargo")))
        .env("CARGO_TARGET_DIR", target_dir())
        .env("CARGO_NET_OFFLINE", "true");
    command
}

fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("scaffold-target")
}

/// Creates hook crate `name` with `aw new`, locked like the guest workspace,
/// and returns its directory and the manifest entry `aw new` printed.
fn scaffold(home: &TestHome, name: &str, kind: &str, middleware: bool) -> (PathBuf, String) {
    let mut command = aw(home);
    command.args(["new", "--kind", kind, name]);
    if middleware {
        command.arg("--middleware");
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let dir = home.work_dir().join(name);
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guest/aw-sdk");
    let cargo = dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&cargo).unwrap();
    let patch = format!(
        "\n[patch.crates-io]\naw-sdk = {{ path = '{}' }}\n",
        sdk.canonicalize().unwrap().display()
    );
    std::fs::write(&cargo, text + &patch).unwrap();
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guest/Cargo.lock");
    std::fs::copy(lock, dir.join("Cargo.lock")).unwrap();
    (dir, String::from_utf8(output.stdout).unwrap())
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    text
}

fn scaffolds_builds_tests_and_checks(kind: &str) {
    if skipped() {
        return;
    }
    let home = TestHome::new();
    for middleware in [false, true] {
        if kind == "driver" && middleware {
            continue;
        }
        let name = if middleware {
            format!("{kind}-mw")
        } else {
            kind.to_string()
        };
        let (dir, entry) = scaffold(&home, &name, kind, middleware);
        let first = run(aw_building(&home).arg("test").current_dir(&dir));
        assert!(first.contains("hello  recorded"), "{name}: {first}");
        let again = run(aw_building(&home).arg("test").current_dir(&dir));
        assert!(again.contains("1 case passed"), "{name}: {again}");
        let driver = if kind == "driver" {
            String::new()
        } else {
            hook("driver", "driver", "driver", "")
        };
        // The entry names the crate's own target directory, canonical
        // (`/private/var/…` on macOS); these builds share one.
        let entry = entry.replace(
            &dir.canonicalize().unwrap().join("target").display().to_string(),
            &target_dir().display().to_string(),
        );
        let manifest = home.write(&format!("{name}.toml"), &format!("{MANIFEST_HEADER}{driver}\n{entry}"));
        let checked = run(aw(&home).args(["check", "-m"]).arg(&manifest));
        assert!(checked.contains(&format!("{name}  ")), "{name}: {checked}");
    }
}

macro_rules! scaffold_tests {
    ($($kind:ident),+ $(,)?) => {
        $(
            #[test]
            fn $kind() {
                scaffolds_builds_tests_and_checks(stringify!($kind));
            }
        )+
    };
}

scaffold_tests!(model, tools, gate, output, context, driver, input, prompt);

#[test]
fn a_changed_hook_fails_its_golden_file() {
    if skipped() {
        return;
    }
    let home = TestHome::new();
    // The context test can be reading its artifact after cargo releases the build lock.
    let (dir, _) = scaffold(&home, "changed-context", "context", false);
    run(aw_building(&home).arg("test").current_dir(&dir));
    let source = dir.join("src/lib.rs");
    let text = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&source, text.replace("a helpful assistant", "a terse assistant")).unwrap();
    let output = aw_building(&home).arg("test").current_dir(&dir).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stdout.contains("- golden, + now"), "{stdout}");
    assert!(stdout.contains("a terse assistant"), "{stdout}");
    assert!(stderr.contains("error[AW0214]: 1 of 1 test cases failed"), "{stderr}");
}

#[test]
fn record_replays_a_real_model_into_the_transcript() {
    if skipped() {
        return;
    }
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let (dir, _) = scaffold(&home, "short", "model", true);
    let anthropic = aw_test::component("aw-model-anthropic");
    let manifest = home.write(
        "record.toml",
        &format!(
            "{MANIFEST_HEADER}\n[[hook]]\nname = \"anthropic\"\nkind = \"model\"\npath = '{}'\nconfig = {{ model = \"claude-opus-5-5\", api_key = {{ env = \"ANTHROPIC_API_KEY\" }}, base_url = \"{}\" }}\npermissions = {{ http = [\"{}\"], schemes = [\"http\"] }}\n",
            anthropic.display(),
            fake.url(),
            fake.address()
        ),
    );
    let recorded = run(aw_building(&home)
        .args(["test", "--record", "-m"])
        .arg(&manifest)
        .env("ANTHROPIC_API_KEY", "sk-test")
        .current_dir(&dir));
    assert!(recorded.contains("hello  recorded"), "{recorded}");
    assert_eq!(fake.requests().len(), 1);
    assert!(fake.requests()[0].transcript().contains("Answer in one sentence."));
    assert!(dir.join("tests/hello.transcript.json").is_file());
    let golden = std::fs::read_to_string(dir.join("tests/hello.golden")).unwrap();
    // Replaying the recorded transcript gives the same calls, offline.
    let replayed = run(aw_building(&home).arg("test").current_dir(&dir));
    assert!(replayed.contains("1 case passed"), "{replayed}");
    assert!(golden.contains("TextDelta"), "{golden}");
}
