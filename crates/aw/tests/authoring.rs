//! End-to-end tests of the authoring commands without a terminal: init, ls,
//! add, check's requested permissions, inspect, cache and explain.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use aw_test::{MANIFEST_HEADER, TestHome, component, hook};
use common::{aw, transcript};

/// A manifest that checks: a driver and nothing else.
fn agent() -> String {
    format!("{MANIFEST_HEADER}{}", hook("driver", "driver", "driver", ""))
}

#[test]
fn init_without_a_terminal_takes_the_defaults_and_names_a_missing_key() {
    let home = TestHome::new();
    // Without a key nothing is listed, so the real endpoint is never asked.
    snapshot!(
        "init_missing_key",
        transcript(&home, aw(&home).arg("init").env_remove("ANTHROPIC_BASE_URL"))
    );
    let manifest = std::fs::read_to_string(home.aw_home().join("manifests/default.toml")).unwrap();
    assert!(manifest.contains(r#"model = "claude-fable-5-2""#), "{manifest}");
    assert!(
        manifest.contains(r#"base_url = "https://api.anthropic.com""#),
        "{manifest}"
    );
    assert!(manifest.contains(r#"permissions = { http = ["api.anthropic.com:443"] }"#));
    assert!(
        !manifest.contains("tools-fs") && !manifest.contains("fs = "),
        "nobody agreed to file access: {manifest}"
    );
    snapshot!("init_exists", transcript(&home, aw(&home).arg("init")));
    aw(&home)
        .args(["init", "--global", "work"])
        .env("ANTHROPIC_API_KEY", "sk-test")
        .assert()
        .success();
    snapshot!(
        "init_bad_name",
        transcript(&home, aw(&home).args(["init", "--global", "Work"]))
    );
    snapshot!("ls", transcript(&home, aw(&home).arg("ls")));
    snapshot!("ls_json", transcript(&home, aw(&home).args(["ls", "--json"])));
}

#[test]
fn an_added_fetch_tool_shows_its_pattern_grant() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    let fetch = component("aw-tools-fetch");
    let added = transcript(
        &home,
        aw(&home).args(["add", fetch.to_str().unwrap(), "--name", "fetch", "-y"]),
    );
    assert!(added.contains("http *:443 (pattern)"), "{added}");
    let manifest = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    assert!(
        manifest.contains(r#"permissions = { fs = [{ host = "{cwd}", mode = "rw" }], http = ["*:443"] }"#),
        "{manifest}"
    );
    let check = transcript(&home, aw(&home).arg("check"));
    assert!(check.contains("http *:443 (pattern)"), "{check}");
}

#[cfg(unix)]
#[test]
fn adding_to_a_linked_manifest_writes_the_files_the_links_lead_to() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = TestHome::new();
    let kept = home.work_dir().join("kept");
    std::fs::create_dir(&kept).unwrap();
    std::fs::write(kept.join("aw.toml"), agent()).unwrap();
    std::fs::write(kept.join("aw.lock"), "version = 1\n").unwrap();
    for name in ["aw.toml", "aw.lock"] {
        std::fs::set_permissions(kept.join(name), std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(kept.join(name), home.work_dir().join(name)).unwrap();
    }
    let fs = component("aw-tools-fs");
    aw(&home).args(["add", fs.to_str().unwrap(), "-y"]).assert().success();
    for name in ["aw.toml", "aw.lock"] {
        assert_eq!(
            std::fs::read_link(home.work_dir().join(name)).unwrap(),
            kept.join(name),
            "still a link"
        );
        let text = std::fs::read_to_string(kept.join(name)).unwrap();
        assert!(text.contains("aw-tools-fs"), "{name}: {text}");
        let mode = kept.join(name).metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

/// Runs `aw add` with `args` and `vars` on the manifest at `path`, which is,
/// as its lock is, a link to a file in another directory; what the two files
/// it leads to and the two links hold afterwards, and whether both links are
/// still there.
#[cfg(unix)]
fn add_through_links(path: &str, args: &[&str], vars: &[(&str, &str)]) -> ([String; 2], [String; 2], bool) {
    let home = TestHome::new();
    let kept = home.root().join("dotfiles");
    std::fs::create_dir(&kept).unwrap();
    let manifest = home.root().join(path);
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let links = [manifest.clone(), manifest.with_extension("lock")];
    let files = [kept.join("kept.toml"), kept.join("kept.lock")];
    std::fs::write(&files[0], agent()).unwrap();
    std::fs::write(&files[1], "version = 1\n").unwrap();
    for (file, link) in files.iter().zip(&links) {
        std::os::unix::fs::symlink(file, link).unwrap();
    }
    aw(&home)
        .args(["add", component("aw-tools-fs").to_str().unwrap(), "-y"])
        .args(args)
        .envs(vars.iter().copied())
        .assert()
        .success();
    let read = |paths: &[std::path::PathBuf; 2]| paths.clone().map(|path| std::fs::read_to_string(path).unwrap());
    let linked = links.iter().all(|link| link.is_symlink());
    assert_eq!(linked, links.iter().any(|link| link.is_symlink()), "both or neither");
    (read(&files), read(&links), linked)
}

#[cfg(unix)]
#[test]
fn adding_to_a_linked_manifest_the_user_picked_writes_the_files_wherever_they_are() {
    let home_manifests = "home/manifests/work.toml";
    for (path, args) in [("work/aw.toml", ["-m", "aw.toml"]), (home_manifests, ["--to", "work"])] {
        let (files, _, linked) = add_through_links(path, &args, &[]);
        assert!(linked, "{args:?}: still links");
        for text in files {
            assert!(text.contains("aw-tools-fs"), "{args:?}: {text}");
        }
    }
}

#[cfg(unix)]
#[test]
fn adding_to_a_linked_manifest_aw_found_replaces_links_that_leave_its_directory() {
    for vars in [&[][..], &[("AW_MANIFEST", "./aw.toml")]] {
        let (files, written, linked) = add_through_links("work/aw.toml", &[], vars);
        assert!(!linked, "{vars:?}: replaced by the files");
        assert_eq!(files, [agent(), "version = 1\n".to_string()], "{vars:?}");
        for text in written {
            assert!(text.contains("aw-tools-fs"), "{vars:?}: {text}");
        }
    }
}

#[cfg(unix)]
#[test]
fn pins_are_written_through_a_linked_lock_as_far_as_the_manifest_allows() {
    for command in ["run", "update"] {
        for (args, follows) in [(&["-m", "aw.toml"][..], true), (&[], false)] {
            let home = TestHome::new();
            home.write("aw.toml", &agent());
            let (kept, link) = (home.root().join("kept.lock"), home.work_dir().join("aw.lock"));
            std::fs::write(&kept, "version = 1\n").unwrap();
            std::os::unix::fs::symlink(&kept, &link).unwrap();
            aw(&home).arg(command).args(args).assert().success();
            assert_eq!(link.is_symlink(), follows, "{command} {args:?}");
            let read = |path| std::fs::read_to_string(path).unwrap();
            assert!(read(&link).contains("hook = \"driver\""), "{command} {args:?}");
            assert_eq!(read(&kept).contains("hook = \"driver\""), follows, "{command} {args:?}");
        }
    }
}

#[test]
fn add_pins_the_component_and_grants_only_what_is_accepted() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    let fs = component("aw-tools-fs");
    let fs = fs.to_str().unwrap();
    snapshot!("add_without_terminal", transcript(&home, aw(&home).args(["add", fs])));
    snapshot!("add_again", transcript(&home, aw(&home).args(["add", fs])));
    snapshot!(
        "add_granted",
        transcript(&home, aw(&home).args(["add", fs, "--name", "files", "-y"]))
    );
    let manifest = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
    // Without `--kind` the entry joins every kind the component exports.
    assert!(manifest.contains("name = \"aw-tools-fs\"\npath = "), "{manifest}");
    assert!(
        manifest.contains(r#"permissions = { fs = [{ host = "{cwd}", mode = "rw" }] }"#),
        "{manifest}"
    );
    let lock = std::fs::read_to_string(home.work_dir().join("aw.lock")).unwrap();
    assert!(
        lock.contains("hook = \"aw-tools-fs\"") && lock.contains("hook = \"files\""),
        "{lock}"
    );
    snapshot!("check_requested", transcript(&home, aw(&home).arg("check")));
    snapshot!("check_json", transcript(&home, aw(&home).args(["check", "--json"])));
    snapshot!(
        "add_wrong_kind",
        transcript(&home, aw(&home).args(["add", fs, "--kind", "gate", "--name", "x"]))
    );
}

#[test]
fn add_with_an_invalid_lock_leaves_the_manifest_as_it_was() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    home.write("aw.lock", "not a lock");
    let fs = component("aw-tools-fs");
    let output = aw(&home).args(["add", fs.to_str().unwrap()]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("error[AW0308]: lock file is invalid"), "{stderr}");
    let read = |name: &str| std::fs::read_to_string(home.work_dir().join(name)).unwrap();
    assert_eq!(read("aw.toml"), agent(), "no entry is added without its pin");
    assert_eq!(read("aw.lock"), "not a lock");
}

#[test]
fn add_while_another_process_edits_the_manifest_changes_nothing() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    let path = home.work_dir().join("aw.toml");
    let add = || {
        let mut command = aw(&home);
        command.args(["add", component("aw-tools-fs").to_str().unwrap(), "-y"]);
        command
    };
    let mut adding = add();
    let held = std::fs::File::open(&path).unwrap();
    held.lock().unwrap();
    snapshot!("add_held", transcript(&home, &mut adding));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), agent());
    assert!(!home.work_dir().join("aw.lock").exists());
    drop(held);
    add().assert().success();
}

#[test]
fn inspect_shows_kinds_requests_and_tools() {
    let home = TestHome::new();
    let fs = component("aw-tools-fs");
    snapshot!(
        "inspect",
        transcript(&home, aw(&home).args(["inspect", fs.to_str().unwrap()]))
    );
    let output = aw(&home)
        .args(["inspect", "--json", component("aw-model-anthropic").to_str().unwrap()])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["hooks"][0]["kind"], "model");
    assert_eq!(json["requested"][0], "http api.anthropic.com:443");
    for ui in ["aw-output-cli", "aw-input-stdin"] {
        let output = aw(&home)
            .args(["inspect", "--json", component(ui).to_str().unwrap()])
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["requested"], serde_json::json!(["terminal"]), "{ui}");
    }
    snapshot!(
        "inspect_missing",
        transcript(&home, aw(&home).args(["inspect", "nope.wasm"]))
    );
}

#[test]
fn cache_prune_keeps_code_this_aw_can_use_and_clean_removes_all() {
    let home = TestHome::new();
    home.write("aw.toml", &agent());
    aw(&home).arg("check").assert().success();
    let compiled = home.aw_home().join("cache/compiled");
    std::fs::write(compiled.join("old-0000.cwasm"), b"stale").unwrap();
    let count = || std::fs::read_dir(&compiled).unwrap().count();
    assert_eq!(count(), 2);
    aw(&home).args(["cache", "prune"]).assert().success();
    assert_eq!(count(), 1);
    aw(&home).args(["cache", "clean"]).assert().success();
    assert_eq!(count(), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&compiled).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the compiled cache is owner-only");
    }
}

#[test]
fn explain_and_help_come_from_the_catalogue() {
    let home = TestHome::new();
    snapshot!("explain", transcript(&home, aw(&home).args(["explain", "aw0213"])));
    snapshot!(
        "explain_unknown",
        transcript(&home, aw(&home).args(["explain", "AW9999"]))
    );
    snapshot!("help", transcript(&home, aw(&home).arg("--help")));
    snapshot!("help_add", transcript(&home, aw(&home).args(["add", "--help"])));
    snapshot!("missing_argument", transcript(&home, aw(&home).arg("inspect")));
}

#[test]
fn new_refuses_bad_names_kinds_and_existing_directories() {
    let home = TestHome::new();
    snapshot!("new_no_kind", transcript(&home, aw(&home).args(["new", "x"])));
    snapshot!(
        "new_driver_middleware",
        transcript(&home, aw(&home).args(["new", "--kind", "driver", "--middleware", "x"]))
    );
    snapshot!(
        "new_bad_name",
        transcript(&home, aw(&home).args(["new", "--kind", "gate", "No-Rm"]))
    );
    home.write("taken/keep", "");
    snapshot!(
        "new_exists",
        transcript(&home, aw(&home).args(["new", "--kind", "gate", "taken"]))
    );
    snapshot!("test_not_a_crate", transcript(&home, aw(&home).arg("test")));
}
