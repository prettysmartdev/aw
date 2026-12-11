//! End-to-end tests: the `aw` binary against fixture manifests in a temporary
//! aw home, with nothing from the real environment.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use assert_cmd::Command;
use aw_test::{MANIFEST_HEADER, TestHome, fixture, hook};

/// The `aw` binary with an empty environment: `AW_HOME` and `HOME` in the
/// temporary directory, run from its working directory.
fn aw(home: &TestHome) -> Command {
    let mut command = Command::cargo_bin("aw").unwrap();
    command
        .env_clear()
        .env("AW_HOME", home.aw_home())
        .env("HOME", home.user_home())
        .env("LANG", "C.UTF-8")
        .current_dir(home.work_dir());
    command
}

/// The exit code, stdout and stderr of a run, with temporary paths, session
/// ids, digests and durations replaced so snapshots are stable.
fn transcript(home: &TestHome, command: &mut Command) -> String {
    let output = command.output().unwrap();
    let root = home.root().canonicalize().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let redact = |text: &[u8]| {
        String::from_utf8_lossy(text)
            .replace(&root.display().to_string(), "[TMP]")
            .replace(&home.root().display().to_string(), "[TMP]")
            .replace(&repo.display().to_string(), "[REPO]")
    };
    format!(
        "exit: {}\n--- stdout\n{}--- stderr\n{}",
        output.status.code().unwrap_or(-1),
        redact(&output.stdout),
        redact(&output.stderr)
    )
}

macro_rules! snapshot {
    ($name:expr, $text:expr) => {
        insta::with_settings!({
            filters => vec![
                (r"[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}", "[SESSION]"),
                (r"sha256:[0-9a-f]{12}", "sha256:[DIGEST]"),
                (r"\b[0-9a-f]{64}\b", "[DIGEST]"),
                (r"\d+\.\ds", "[TIME]"),
            ],
        }, {
            insta::assert_snapshot!($name, $text);
        });
    };
}

fn manifest(hooks: &[String]) -> String {
    format!("{MANIFEST_HEADER}{}", hooks.concat())
}

/// A small agent: one turn through input, model and output.
fn agent() -> String {
    manifest(&[
        hook("driver", "driver", "driver", ""),
        hook("input", "input", "input", r#"config = { messages = '["hello"]' }"#),
        hook("model", "model", "model", ""),
        hook("output", "output", "output", ""),
    ])
}

fn trace(state: &Path) -> String {
    let sessions = state.join("sessions");
    let mut dirs: Vec<_> = std::fs::read_dir(&sessions)
        .unwrap_or_else(|error| panic!("{}: {error}", sessions.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    dirs.sort();
    std::fs::read_to_string(dirs.last().unwrap().join("state/trace")).unwrap()
}

#[test]
fn run_runs_the_driver_and_pins_components() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    snapshot!("run_first", transcript(&home, aw(&home).arg("run")));
    assert_eq!(
        trace(&home.aw_home().join("state")),
        "input: hello\nsystem: \nassistant: hello"
    );
    assert!(home.work_dir().join("aw.lock").is_file());
    snapshot!("run_again_is_quiet", transcript(&home, &mut aw(&home)));
}

#[test]
fn check_shows_hooks_and_grants_without_writing_the_lock() {
    let home = TestHome::new();
    home.write(
        "aw.toml",
        &format!(
            "{}{}",
            agent(),
            hook(
                "sandbox",
                "tools",
                "sandbox",
                "permissions = { fs = [{ host = '{cwd}', guest = '/work' }], http = ['api.example.com:443'], env = ['TERM'] }",
            )
        ),
    );
    snapshot!("check", transcript(&home, aw(&home).arg("check")));
    assert!(!home.work_dir().join("aw.lock").exists());
}

#[test]
fn a_changed_component_fails_until_update_pins_it() {
    let home = TestHome::new();
    let model = home.work_dir().join("model.wasm");
    std::fs::copy(fixture("model"), &model).unwrap();
    let text = agent().replace(&format!("'{}'", fixture("model").display()), "'model.wasm'");
    home.write("aw.toml", &text);
    aw(&home).arg("run").assert().success();

    let mut rebuilt = std::fs::read(fixture("model")).unwrap();
    rebuilt.extend_from_slice(b"\x00\x05\x04test");
    std::fs::write(&model, rebuilt).unwrap();
    snapshot!("lock_mismatch", transcript(&home, aw(&home).arg("run")));
    snapshot!("update", transcript(&home, aw(&home).arg("update")));
    snapshot!("update_again_is_quiet", transcript(&home, aw(&home).arg("update")));
    aw(&home).arg("run").assert().success();
}

/// A session whose driver makes `calls` directly to the one tools hook given.
fn calls(calls: &str, tools: String) -> String {
    manifest(&[
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{calls}' }}"),
        ),
        tools,
    ])
}

#[test]
fn a_denied_request_is_shown_and_the_session_continues() {
    let home = TestHome::new();
    home.write(
        "aw.toml",
        &calls(
            r#"[{"name": "http_get", "arguments": {"url": "https://api.example.com/"}}]"#,
            hook("sandbox", "tools", "sandbox", ""),
        ),
    );
    snapshot!("denied", transcript(&home, aw(&home).arg("run")));
    assert_eq!(
        trace(&home.aw_home().join("state")),
        "call http_get: error: http request denied"
    );
}

#[test]
fn a_hook_over_its_limit_is_shown_and_the_session_continues() {
    let home = TestHome::new();
    home.write(
        "aw.toml",
        &calls(
            r#"[{"name": "grow", "arguments": {"mb": 64}}, {"name": "ping"}]"#,
            hook("limits", "tools", "limits", "limits = { memory_mb = 32 }"),
        ),
    );
    snapshot!("memory_limit", transcript(&home, aw(&home).arg("run")));
    assert_eq!(
        trace(&home.aw_home().join("state")),
        "call grow: hook-error: failed: hook `limits` exceeded its memory limit of 32 MiB\ncall ping: ok: pong"
    );
}

#[test]
fn errors_render_with_code_pointer_and_fix() {
    let cases: Vec<(&str, String, Vec<&str>)> = vec![
        ("no_manifest", String::new(), vec!["run"]),
        ("syntax", format!("{MANIFEST_HEADER}[[hook]\nname = 1\n"), vec!["run"]),
        (
            "unknown_kind",
            manifest(&[
                hook("driver", "driver", "driver", ""),
                hook("x", "planner", "driver", ""),
            ]),
            vec!["check"],
        ),
        (
            "missing_secret",
            manifest(&[hook(
                "driver",
                "driver",
                "driver",
                "config = { key = { env = 'FIXTURE_KEY' } }",
            )]),
            vec!["run"],
        ),
        (
            "missing_component",
            format!("{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"gone.wasm\"\n"),
            vec!["run"],
        ),
        (
            "wrong_kind",
            manifest(&[hook("driver", "driver", "input", "")]),
            vec!["run"],
        ),
        (
            "driver_error",
            manifest(&[
                hook("driver", "driver", "driver", ""),
                hook("input", "input", "input", "config = { messages = 'not json' }"),
            ]),
            vec!["run"],
        ),
        ("bad_flag", agent(), vec!["run", "--frobnicate"]),
        ("named_not_found", agent(), vec!["run", "work"]),
    ];
    for (name, text, args) in cases {
        let home = TestHome::new();
        if !text.is_empty() {
            home.write("aw.toml", &text);
        }
        snapshot!(name, transcript(&home, aw(&home).args(&args)));
    }
}

#[test]
fn wasi_0_2_components_are_rejected() {
    let home = TestHome::new();
    let component = home.work_dir().join("old.wasm");
    let wat = r#"(component (import "wasi:cli/environment@0.2.0" (instance (export "get-arguments" (func (result (list string)))))))"#;
    std::fs::write(&component, wat::parse_str(wat).unwrap()).unwrap();
    home.write(
        "aw.toml",
        &format!("{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"old.wasm\"\n"),
    );
    snapshot!("wasi_0_2", transcript(&home, aw(&home).arg("run")));
}

#[test]
fn verbose_errors_show_their_causes() {
    let home = TestHome::new();
    std::fs::write(home.work_dir().join("bad.wasm"), b"\0asm\x0d\x00\x01\x00\xff\xff").unwrap();
    home.write(
        "aw.toml",
        &format!("{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"bad.wasm\"\n"),
    );
    snapshot!("verbose", transcript(&home, aw(&home).args(["run", "-v"])));
}

#[test]
fn colour_follows_the_flag_and_the_environment() {
    let home = TestHome::new();
    let has_colour = |command: &mut Command| {
        String::from_utf8(command.output().unwrap().stderr)
            .unwrap()
            .contains("\x1b[")
    };
    assert!(!has_colour(&mut aw(&home)), "plain when stderr is not a terminal");
    assert!(has_colour(aw(&home).args(["--color", "always"])));
    assert!(has_colour(aw(&home).env("CLICOLOR_FORCE", "1")));
    assert!(!has_colour(aw(&home).env("CLICOLOR_FORCE", "1").env("NO_COLOR", "1")));
    assert!(!has_colour(
        aw(&home).env("CLICOLOR_FORCE", "1").args(["--color", "never"])
    ));
    snapshot!("colour", transcript(&home, aw(&home).args(["--color", "always"])));
}

#[test]
fn manifests_are_selected_in_order() {
    let home = TestHome::new();
    let named = home.aw_home().join("manifests");
    std::fs::create_dir_all(&named).unwrap();
    let with_reply = |reply: &str| {
        manifest(&[
            hook("driver", "driver", "driver", ""),
            hook("input", "input", "input", r#"config = { messages = '["hello"]' }"#),
            hook("model", "model", "model", &format!("config = {{ reply = '{reply}' }}")),
            hook("output", "output", "output", ""),
        ])
    };
    std::fs::write(named.join("default.toml"), with_reply("from default")).unwrap();
    std::fs::write(named.join("work.toml"), with_reply("from work")).unwrap();
    home.write("aw.toml", &with_reply("from cwd"));
    home.write("other.toml", &with_reply("from flag"));
    let state = home.aw_home().join("state");
    let last_reply = || trace(&state).lines().last().unwrap().to_string();

    aw(&home).args(["run", "-m", "other.toml", "work"]).assert().success();
    assert_eq!(last_reply(), "assistant: from flag");
    aw(&home)
        .args(["run", "work"])
        .env("AW_MANIFEST", "other.toml")
        .assert()
        .success();
    assert_eq!(last_reply(), "assistant: from work");
    aw(&home).env("AW_MANIFEST", "work").assert().success();
    assert_eq!(last_reply(), "assistant: from work");
    aw(&home).assert().success();
    assert_eq!(last_reply(), "assistant: from cwd");
    std::fs::remove_file(home.work_dir().join("aw.toml")).unwrap();
    aw(&home).assert().success();
    assert_eq!(last_reply(), "assistant: from default");
    assert!(
        named.join("default.lock").is_file(),
        "a named manifest keeps its lock beside it"
    );
}

#[test]
fn role_directories_move_by_flag_then_variable_then_manifest() {
    let home = TestHome::new();
    home.write(
        "aw.toml",
        &agent().replace("[aw]\n", "[aw]\npaths = { state = 'from-manifest' }\n"),
    );
    let work = home.work_dir();

    aw(&home).assert().success();
    trace(&work.join("from-manifest"));
    aw(&home).env("AW_STATE_DIR", "from-env").assert().success();
    trace(&work.join("from-env"));
    aw(&home)
        .env("AW_STATE_DIR", "from-env")
        .args(["--state-dir", "from-flag", "--cache-dir", "cache"])
        .assert()
        .success();
    trace(&work.join("from-flag"));
    assert!(std::fs::read_dir(work.join("cache/compiled")).unwrap().next().is_some());
    assert!(
        !home.aw_home().join("state").exists(),
        "the default state dir was never used"
    );
}
