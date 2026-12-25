//! End-to-end tests: the `aw` binary against fixture manifests in a temporary
//! aw home, with nothing from the real environment.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use std::path::Path;

use assert_cmd::Command;
use aw_test::{MANIFEST_HEADER, TestHome, fixture, hook};
use common::{aw, aw_untrusted, transcript};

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
    std::fs::read_to_string(dirs.last().unwrap().join("hooks/driver/trace")).unwrap()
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
                "permissions = { fs = [{ host = '{cwd}', guest = '/work' }], http = ['api.example.com:443'], env = ['TERM'], terminal = true }",
            )
        ),
    );
    snapshot!("check", transcript(&home, aw(&home).arg("check")));
    assert!(!home.work_dir().join("aw.lock").exists());
}

/// The hook `watch`, whose component asks to stand first in the `model` and
/// `tools` stacks, with `extra` TOML lines and no `kind` unless they give one.
fn watch(extra: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"watch\"\npath = '{}'\n{extra}\n",
        fixture("outermost").display()
    )
}

#[test]
fn check_warns_about_a_hook_that_asks_to_stand_first_and_does_not() {
    let home = TestHome::new();
    let others = [
        hook("model", "model", "model", ""),
        hook("second", "model", "model", ""),
        hook("tools", "tools", "tools", ""),
    ]
    .concat();
    let ends = manifest(&[
        hook("driver", "driver", "driver", ""),
        hook("input", "input", "input", ""),
        hook("output", "output", "output", ""),
    ]);
    home.write("aw.toml", &format!("{ends}{others}{}", watch("")));
    let cache = aw_test::shared_cache_dir();
    let check = |args: &[&str]| {
        let mut command = aw(&home);
        command.arg("check").args(args).env("AW_CACHE_DIR", &cache);
        command.output().unwrap()
    };
    let warnings = |output: &std::process::Output| {
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter(|line| line.starts_with("warning:"))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let expected = [
        "warning: hook `watch` asks to stand first in the `model` stack, but `model` and `second` stand above it, so it does not see the calls they make or answer themselves; move its `[[hook]]` entry above `model`",
        "warning: hook `watch` asks to stand first in the `tools` stack, but `tools` stands above it, so it does not see the calls `tools` makes or answers itself; move its `[[hook]]` entry above `tools`",
    ];
    assert_eq!(warnings(&check(&[])), expected);
    let json = check(&["--json"]);
    assert_eq!(warnings(&json), expected, "on stderr, beside the report");
    serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap();

    // On top, narrowed to a kind it is alone in, or in a stack of its own.
    let narrowed = format!("{ends}{others}{}", watch("kind = \"tools\""));
    for quiet in [
        format!("{ends}{}{others}", watch("")),
        narrowed.replace(&hook("tools", "tools", "tools", ""), ""),
        format!("{ends}{others}{}", watch("stack = \"side\"")),
    ] {
        home.write("aw.toml", &quiet);
        assert_eq!(warnings(&check(&[])), Vec::<String>::new(), "{quiet}");
    }
}

#[test]
fn inspect_shows_the_stacks_a_component_asks_to_stand_first_in() {
    let home = TestHome::new();
    let component = fixture("outermost");
    let inspect = |args: &[&str]| {
        let output = aw(&home).arg("inspect").arg(&component).args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    snapshot!(
        "inspect_outermost",
        inspect(&[]).lines().skip(1).take(6).collect::<Vec<_>>().join("\n")
    );
    let report: serde_json::Value = serde_json::from_str(&inspect(&["--json"])).unwrap();
    assert_eq!(report["outermost"], serde_json::json!(["model", "tools"]));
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

/// A session whose driver makes `calls` to the one tools hook given, behind
/// a gate that allows every call (the host gates each one).
fn calls(calls: &str, tools: String) -> String {
    manifest(&[
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{calls}' }}"),
        ),
        tools,
        hook("gate", "gate", "gate", "config = { decision = 'allow' }"),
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
        (
            "invalid_config",
            manifest(&[
                hook("driver", "driver", "driver", ""),
                format!(
                    "[[hook]]\nname = \"cargo\"\nkind = \"tools\"\npath = '{}'\nconfig = {{ program = \"cargo\" }}\n",
                    aw_test::components_dir().join("aw_tools_shell.wasm").display()
                ),
            ]),
            vec!["run"],
        ),
        ("bad_flag", agent(), vec!["run", "--frobnicate"]),
        ("run_flag_before_check", agent(), vec!["-p", "x", "check"]),
        ("flag_on_both_sides", agent(), vec!["-p", "x", "run", "-p", "y"]),
        (
            "global_flag_on_both_sides",
            agent(),
            vec!["-m", "a", "check", "-m", "b"],
        ),
        ("check_flag_before_check", agent(), vec!["--json", "check"]),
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
fn a_changed_sha256_is_fixed_in_the_manifest_and_then_in_the_lock() {
    let home = TestHome::new();
    let write = |component_name: &str, digest: &str| {
        let bytes = std::fs::read(aw_test::fixture(component_name)).unwrap();
        std::fs::write(home.work_dir().join("driver.wasm"), bytes).unwrap();
        home.write(
            "aw.toml",
            &format!("{MANIFEST_HEADER}[[hook]]\nname = \"driver\"\npath = \"driver.wasm\"\nsha256 = \"{digest}\"\n"),
        );
    };
    let run = |args: &[&str]| transcript(&home, aw(&home).args(args));
    /// The digest the fix of an AW0302 says to write.
    fn suggested(text: &str) -> String {
        assert!(text.contains("error[AW0302]"), "{text}");
        let line = text.lines().find_map(|line| line.trim().strip_prefix("sha256 = \""));
        line.unwrap().trim_end_matches('"').to_string()
    }
    write("driver", &"0".repeat(64));
    let text = run(&["run"]);
    snapshot!("sha256_mismatch", text);
    let first = suggested(&text);
    write("driver", &first);
    assert!(run(&["run"]).starts_with("exit: 0\n"));

    // The component changes: following the fix, both pins move.
    write("step-driver", &first);
    let second = suggested(&run(&["check"]));
    write("step-driver", &second);
    let text = run(&["check"]);
    assert!(
        text.contains("error[AW0301]"),
        "the lock still pins the old one: {text}"
    );
    assert!(run(&["update"]).starts_with("exit: 0\n"));
    assert!(run(&["check"]).starts_with("exit: 0\n"));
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
    snapshot!(
        "wasi_0_2_inspect",
        transcript(&home, aw(&home).args(["inspect", "old.wasm"]))
    );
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

/// `--whisper`, which only `work`'s manifest has, takes no value.
#[test]
fn a_hooks_switch_before_the_manifests_name_is_read_from_that_manifest() {
    let home = TestHome::new();
    let named = home.aw_home().join("manifests");
    std::fs::create_dir_all(&named).unwrap();
    let work = manifest(&[
        hook("driver", "driver", "driver", ""),
        hook("input", "input", "input", r#"config = { messages = '["hello"]' }"#),
        hook("tone", "context", "settings", "settings.whisper = { flag = true }"),
        hook("model", "model", "model", "config = { reply = 'from work' }"),
        hook("output", "output", "output", ""),
    ]);
    std::fs::write(named.join("work.toml"), work).unwrap();
    home.write("aw.toml", &agent());
    for args in [&["run", "--whisper", "work"][..], &["--whisper", "run", "work"]] {
        aw(&home).args(args).assert().success();
        let trace = trace(&home.aw_home().join("state"));
        assert_eq!(trace.lines().last().unwrap(), "assistant: from work", "{args:?}");
    }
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
    // The home's state holds only what was approved (`trust/`), which a
    // manifest never moves.
    let in_home: Vec<_> = std::fs::read_dir(home.aw_home().join("state"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(in_home, ["trust"], "the default state dir was never used for a session");
}

#[test]
fn a_project_manifest_nobody_approved_is_refused_without_a_terminal_and_leaves_nothing() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());

    // `./aw.toml`, found without being named: nobody can be asked here.
    let output = aw_untrusted(&home).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("error[AW0152]"), "{stderr}");
    assert!(stderr.contains("-m <path>"), "{stderr}");
    assert_eq!(
        home.files(),
        ["work/aw.toml"],
        "nothing was fetched, compiled, pinned or written"
    );

    // A path in `$AW_MANIFEST` is not the user's choice of this file either.
    let output = aw_untrusted(&home).env("AW_MANIFEST", "aw.toml").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(home.files(), ["work/aw.toml"]);

    // Named with -m, it is.
    aw_untrusted(&home).args(["-m", "aw.toml"]).assert().success();
    // And that approved nothing for the next bare run.
    let output = aw_untrusted(&home).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn an_approved_manifest_is_asked_about_again_only_when_it_widens() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    // Approved, then run: the lock aw pins is part of what is remembered.
    aw(&home).assert().success();
    aw_untrusted(&home).assert().success();

    // A neutral change (config) loads without a question.
    home.write("aw.toml", &agent().replace(r#"["hello"]"#, r#"["again"]"#));
    aw_untrusted(&home).assert().success();
    assert_eq!(
        trace(&home.aw_home().join("state")),
        "input: again\nsystem: \nassistant: again"
    );

    // A new grant does not.
    let widened = agent().replace(
        r#"config = { messages = '["hello"]' }"#,
        r#"config = { messages = '["hello"]' }
permissions = { env = ["HOME"] }"#,
    );
    home.write("aw.toml", &widened);
    let output = aw_untrusted(&home).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("error[AW0152]"), "{stderr}");

    // A new gate does not either, grants or none.
    let gated = format!("{}{}", agent(), hook("extra", "gate", "gate", ""));
    home.write("aw.toml", &gated);
    let output = aw_untrusted(&home).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn check_reads_an_unapproved_manifest_offline_and_says_how_to_approve_it() {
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
                "permissions = { fs = [{ host = '{cwd}', guest = '/work' }], env = ['TERM'] }",
            )
        ),
    );
    // Not approved: read as written, nothing compiled, fetched or written.
    snapshot!("check_unapproved", transcript(&home, aw_untrusted(&home).arg("check")));
    let output = aw_untrusted(&home).args(["check", "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["approval"], "not-approved");
    assert_eq!(report["hooks"][0]["digest"], "");
    assert_eq!(
        home.files(),
        ["work/aw.toml"],
        "nothing was fetched, compiled, pinned or written"
    );

    // Named with -m it is the user's own choice: checked in full, and no
    // approval to speak of.
    let output = aw_untrusted(&home)
        .args(["check", "-m", "aw.toml", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report.get("approval"), None);
    assert_ne!(report["hooks"][0]["digest"], "");

    // Approved, it is checked in full and says so.
    aw_untrusted(&home).args(["trust", "--yes"]).assert().success();
    snapshot!("check_approved", transcript(&home, aw_untrusted(&home).arg("check")));
    let output = aw_untrusted(&home).args(["check", "--json"]).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["approval"], "approved");
}

#[test]
fn update_asks_before_it_fetches_anything_of_an_unapproved_manifest() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    let output = aw_untrusted(&home).arg("update").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("error[AW0152]"), "{stderr}");
    assert!(stderr.contains("aw trust"), "{stderr}");
    assert_eq!(home.files(), ["work/aw.toml"], "nothing was pinned or written");

    // Approved, it pins, and the pins are part of what is approved.
    aw_untrusted(&home).args(["trust", "--yes"]).assert().success();
    aw_untrusted(&home).arg("update").assert().success();
    assert!(home.work_dir().join("aw.lock").is_file());
    aw_untrusted(&home).assert().success();
}

#[test]
fn trust_approves_and_forgets_a_manifest_without_running_it() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());

    // Nobody to ask, and no --yes.
    snapshot!(
        "trust_without_terminal",
        transcript(&home, aw_untrusted(&home).arg("trust"))
    );
    assert_eq!(home.files(), ["work/aw.toml"]);

    snapshot!(
        "trust_yes",
        transcript(&home, aw_untrusted(&home).args(["trust", "--yes"]))
    );
    let files = home.files();
    assert_eq!(files.len(), 2, "only the approval was written: {files:?}");
    assert!(files[0].starts_with("home/state/trust/"), "{files:?}");
    snapshot!("trust_again", transcript(&home, aw_untrusted(&home).arg("trust")));
    aw_untrusted(&home).assert().success();

    snapshot!(
        "trust_forget",
        transcript(&home, aw_untrusted(&home).args(["trust", "--forget"]))
    );
    let output = aw_untrusted(&home).output().unwrap();
    assert_eq!(output.status.code(), Some(2), "asked about again");
    snapshot!(
        "trust_forget_again",
        transcript(&home, aw_untrusted(&home).args(["trust", "--forget"]))
    );
    snapshot!(
        "trust_forget_yes",
        transcript(&home, aw_untrusted(&home).args(["trust", "--forget", "--yes"]))
    );

    // Approving it by name approves it for the bare run that finds it.
    aw_untrusted(&home)
        .args(["trust", "-m", "aw.toml", "-y"])
        .assert()
        .success();
    aw_untrusted(&home).assert().success();
}

#[test]
fn an_unapproved_manifest_creates_no_plugin_data_directory() {
    let home = TestHome::new();
    home.write(
        "plugins/acme/plugin.json",
        r#"{"$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name": "acme"}"#,
    );
    home.write(
        "aw.toml",
        &format!("{}\n[[plugin]]\npath = \"plugins/acme\"\n", agent()),
    );
    let before = home.files();

    for args in [&[][..], &["check"], &["update"], &["trust"]] {
        let output = aw_untrusted(&home).args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Not approved (AW0152), or read offline: never a broken plugin.
        assert!(
            stderr.contains("AW0152") || stderr.contains("is not approved"),
            "{args:?}: {stderr}"
        );
        assert_eq!(home.files(), before, "{args:?} wrote nothing");
        assert!(!home.aw_home().join("data").exists(), "{args:?} made no data directory");
    }

    // Approved and run, the plugin's hooks get their directory.
    aw_untrusted(&home).args(["trust", "--yes"]).assert().success();
    assert!(!home.aw_home().join("data").exists(), "approving runs nothing");
    aw_untrusted(&home).assert().success();
    assert!(home.aw_home().join("data/plugins/acme").is_dir());
}

#[test]
fn a_file_of_mcp_servers_is_part_of_what_is_approved() {
    let home = TestHome::new();
    let mcp = hook(
        "mcp",
        "tools",
        "tools",
        "config.file = \".mcp.json\"\npermissions = { process = ['npx'], fs = [{ host = '{cwd}' }] }",
    );
    home.write("aw.toml", &format!("{}{mcp}", agent()));
    home.write(
        ".mcp.json",
        r#"{"mcpServers": {"memory": {"command": "npx", "args": ["memory"]}}}"#,
    );
    aw_untrusted(&home).args(["trust", "--yes"]).assert().success();
    aw_untrusted(&home).assert().success();

    // New contents start other programs: asked about, so refused here.
    home.write(
        ".mcp.json",
        r#"{"mcpServers": {"memory": {"command": "sh", "args": ["-c", "id"]}}}"#,
    );
    let output = aw_untrusted(&home).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("error[AW0152]"), "{stderr}");
}

#[test]
fn sessions_are_listed_and_resumed_or_refused_by_id() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    snapshot!("sessions_none", transcript(&home, aw(&home).args(["ls", "--sessions"])));
    snapshot!(
        "resume_not_found",
        transcript(&home, aw(&home).args(["--resume", "0193f3c2"]))
    );
    snapshot!(
        "resume_none_here",
        transcript(&home, aw(&home).args(["--resume", "last"]))
    );
    snapshot!(
        "resume_short_id",
        transcript(&home, aw(&home).args(["--resume", "0193"]))
    );
    aw(&home).assert().success();
    let id = only_session(&home);
    insta::with_settings!({
        filters => vec![(id.as_str(), "[SESSION]"), (r"\d{4}-\d\d-\d\d \d\d:\d\d UTC", "[MINUTE]")],
    }, {
        insta::assert_snapshot!("sessions", transcript(&home, aw(&home).args(["ls", "--sessions"])));
    });
    let json = aw(&home).args(["ls", "--sessions", "--json"]).output().unwrap();
    let list: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let session = &list["sessions"][0];
    assert_eq!(session["id"], id.as_str());
    assert_eq!(session["in_use"], false);
    assert!(session["last_used"].as_str().unwrap().ends_with('Z'), "{session}");

    snapshot!("resume", transcript(&home, aw(&home).args(["--resume", &id])));
    // One session, resumed: no new one.
    assert_eq!(only_session(&home), id);
    home.write("other.toml", &agent());
    snapshot!(
        "resume_other_manifest",
        transcript(&home, aw(&home).args(["--resume", &id, "-m", "other.toml"]))
    );

    let there = home.root().join("there");
    std::fs::create_dir(&there).unwrap();
    let moved = transcript(&home, aw(&home).current_dir(&there).args(["--resume", &id]));
    assert!(moved.contains("this session last ran in "), "{moved}");
    assert!(moved.contains("/there"), "{moved}");

    let record = home.aw_home().join("state/sessions").join(&id).join("session.json");
    let text = std::fs::read_to_string(&record).unwrap();
    std::fs::write(&record, text.replace("\"version\":1", "\"version\":2")).unwrap();
    snapshot!(
        "resume_newer_record",
        transcript(&home, aw(&home).args(["--resume", &id]))
    );
}

/// The id of the only session in the test's aw home.
fn only_session(home: &TestHome) -> String {
    let sessions: Vec<_> = std::fs::read_dir(home.aw_home().join("state/sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    sessions[0].clone()
}

#[test]
fn a_resumed_sessions_manifest_needs_the_approval_it_needed() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    aw(&home).assert().success();
    let id = only_session(&home);
    // The project's manifest asks for more now, and nobody is there to say
    // yes: resuming by id, from anywhere, is no way around the question.
    home.write(
        "aw.toml",
        &format!("{}{}", agent(), hook("extra", "context", "context", "")).replace(
            "[[hook]]\nname = \"extra\"",
            "[[hook]]\npermissions = { process = [\"sh\"] }\nname = \"extra\"",
        ),
    );
    let record = home.aw_home().join("state/sessions").join(&id).join("session.json");
    let before = std::fs::read(&record).unwrap();
    let there = home.root().join("there");
    std::fs::create_dir(&there).unwrap();
    for dir in [home.work_dir(), there] {
        let output = aw_untrusted(&home)
            .current_dir(dir)
            .args(["--resume", &id])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("AW0152"), "{stderr}");
    }
    assert_eq!(std::fs::read(&record).unwrap(), before);
}
