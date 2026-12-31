//! Tests of the release scripts' failure paths (`scripts/`), offline: with a
//! stand-in for `oras`, tables in a temporary directory and scripted answers.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use expectrl::process::unix::WaitStatus;
use expectrl::{Expect, Session};
use tempfile::TempDir;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// --- component-published.sh ---

const REFERENCE: &str = "ghcr.io/prettysmartdev/aw-tools-fs:0.3.0";

/// What oras 1.4.0 writes when the registry has no such manifest.
const NOT_FOUND: &str = "Error response from registry: failed to fetch the content of \"ghcr.io/prettysmartdev/aw-tools-fs:0.3.0\": ghcr.io/prettysmartdev/aw-tools-fs:0.3.0: not found";
const TIMEOUT: &str = "Error: failed to fetch the content of \"ghcr.io/prettysmartdev/aw-tools-fs:0.3.0\": Get \"https://ghcr.io/v2/prettysmartdev/aw-tools-fs/manifests/0.3.0\": net/http: TLS handshake timeout";

/// Fails its nth call with the text in `<n>` beside it, and succeeds when
/// there is none; counts its calls in `calls`.
const ORAS: &str = r#"#!/bin/sh
cd "$(dirname "$0")"
echo "$*" >> calls
call=$(($(wc -l < calls)))
if [ -f "$call" ]; then
  cat "$call" >&2
  exit 1
fi
echo '{"schemaVersion":2}'
"#;

/// Looks `REFERENCE` up with an oras whose first calls fail with `errors`:
/// the script's result, and how often it called oras.
fn look_up(errors: &[&str]) -> (Output, usize) {
    let bin = TempDir::new().unwrap();
    let oras = bin.path().join("oras");
    std::fs::write(&oras, ORAS).unwrap();
    std::fs::set_permissions(&oras, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (index, error) in errors.iter().enumerate() {
        std::fs::write(bin.path().join((index + 1).to_string()), error).unwrap();
    }
    let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap());
    let output = Command::new(root().join("scripts/component-published.sh"))
        .arg(REFERENCE)
        .env("PATH", path)
        .env("AW_RELEASE_RETRY", "0")
        .output()
        .unwrap();
    let calls = std::fs::read_to_string(bin.path().join("calls")).unwrap();
    assert!(
        calls.lines().all(|call| call == format!("manifest fetch {REFERENCE}")),
        "{calls}"
    );
    (output, calls.lines().count())
}

#[test]
fn a_component_is_unpublished_only_when_the_registry_says_not_found() {
    let (found, calls) = look_up(&[]);
    assert_eq!((found.status.code(), calls), (Some(0), 1), "{}", stderr(&found));
    let (missing, calls) = look_up(&[NOT_FOUND]);
    assert_eq!((missing.status.code(), calls), (Some(2), 1), "{}", stderr(&missing));
}

#[test]
fn a_failed_lookup_is_retried() {
    let (found, calls) = look_up(&[TIMEOUT, TIMEOUT]);
    assert_eq!((found.status.code(), calls), (Some(0), 3), "{}", stderr(&found));
    let (missing, calls) = look_up(&[TIMEOUT, NOT_FOUND]);
    assert_eq!((missing.status.code(), calls), (Some(2), 2), "{}", stderr(&missing));
}

#[test]
fn a_lookup_that_keeps_failing_stops_with_oras_error() {
    let denied = "Error response from registry: denied: requested access to the resource is denied";
    let token = "Error response from registry: GET \"https://ghcr.io/token\": response status code 404: Not Found";
    let other = "Error response from registry: ghcr.io/prettysmartdev/aw-tools-fs:0.3.0-rc: not found";
    for error in [TIMEOUT, denied, token, other] {
        let (output, calls) = look_up(&[error; 9]);
        assert_eq!((output.status.code(), calls), (Some(1), 4), "{}", stderr(&output));
        let last = format!("component-published.sh: cannot tell whether {REFERENCE} is published: {error}\n");
        assert!(stderr(&output).ends_with(&last), "{}", stderr(&output));
    }
}

// --- the published digests, in release.sh ---

const VERSION: &str = "0.3.0";

/// A published-components table at `version` with the digest of each of
/// `rows`, as `cargo xtask published` writes its lines.
fn table(version: &str, rows: &[(&str, Option<char>)]) -> String {
    let mut text =
        format!("pub(crate) const VERSION: &str = \"{version}\";\npub(crate) const COMPONENTS: &[Published] = &[\n");
    for (name, digest) in rows {
        let digest = digest.map_or("None".to_string(), |c| {
            format!("Some(\"{}\")", c.to_string().repeat(64))
        });
        text.push_str(&format!(
            "    (\"{name}\", {digest}, None, Some(r#\"[{{\"key\":\"mode\"}}]\"#), r#\"{{\"config\":[]}}\"#),\n"
        ));
    }
    text.push_str("];\n");
    text
}

/// `bash` running `script` with the functions of `release.sh run 0.3.0`
/// defined and `committed.rs` in `dir` as the committed table. The script's
/// `$1` is `dir`.
fn release(dir: &Path, script: &str) -> Command {
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(format!(
            ". scripts/release.sh run {VERSION}\nTABLE=$1/committed.rs\n{script}"
        ))
        .arg("bash")
        .arg(dir)
        .env("NO_COLOR", "1")
        .current_dir(root());
    command
}

/// Runs `pin_digests` on `run`, the table a run wrote, with `committed` as
/// the committed one: its result, and the table it made.
fn pin(committed: &str, run: &str) -> (Output, String) {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("committed.rs"), committed).unwrap();
    std::fs::write(dir.path().join("run.rs"), run).unwrap();
    let output = release(dir.path(), "pin_digests \"$1/run.rs\" \"$1/pinned.rs\" \"$1/pairs\"")
        .output()
        .unwrap();
    let pinned = std::fs::read_to_string(dir.path().join("pinned.rs")).unwrap_or_default();
    (output, pinned)
}

#[test]
fn only_the_digests_of_a_runs_table_are_pinned() {
    let committed = table(VERSION, &[("mcp", None), ("tools-fs", Some('a'))]);
    let expected = table(VERSION, &[("mcp", Some('b')), ("tools-fs", Some('c'))]);
    let (output, pinned) = pin(&committed, &expected);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(pinned, expected);

    // Whatever else the run's file says stays out of the source.
    let run = format!("{}const EXTRA: u8 = 1;\n", expected.replace("mode", "other"));
    let (output, pinned) = pin(&committed, &run);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(pinned, expected);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("only its digests are used"), "{stdout}");
}

#[test]
fn a_runs_table_that_is_not_this_releases_is_refused() {
    let committed = table(VERSION, &[("mcp", None), ("tools-fs", None)]);
    let incomplete = "does not pin every component at 0.3.0";
    let cases = [
        (
            table("0.2.0", &[("mcp", Some('b')), ("tools-fs", Some('c'))]),
            incomplete,
        ),
        (table(VERSION, &[("mcp", Some('b')), ("tools-fs", None)]), incomplete),
        (table(VERSION, &[("mcp", Some('b'))]), "published other components than"),
        (
            table(VERSION, &[("mcp", Some('b')), ("tools-other", Some('c'))]),
            "published other components than",
        ),
    ];
    for (run, reason) in cases {
        let (output, pinned) = pin(&committed, &run);
        let stderr = stderr(&output);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
        assert!(stderr.contains("The release stopped"), "{stderr}");
        assert_eq!(pinned, "");
    }
}

/// Asks to confirm the digests; `went on` follows a yes.
const CONFIRM: &str = "confirm_digests \"$1/pairs\"\necho 'went on'";

fn pairs() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("pairs"), format!("mcp {}\n", "b".repeat(64))).unwrap();
    dir
}

#[test]
fn digests_are_committed_only_after_a_yes() {
    for (answer, after, code) in [
        ("y", "went on", 0),
        ("q", "nothing was committed", 1),
        ("n", "nothing was committed", 1),
    ] {
        let dir = pairs();
        let mut session = Session::spawn(release(dir.path(), CONFIRM)).unwrap();
        session.set_expect_timeout(Some(Duration::from_secs(30)));
        let mut expect = |text: &str| {
            session
                .expect(text)
                .unwrap_or_else(|error| panic!("{answer}: waiting for {text:?}: {error}"));
        };
        expect(&format!("aw-mcp  {}", "b".repeat(64)));
        expect("push? y, or q to stop:");
        // Any other answer asks again.
        session.send("maybe\r").unwrap();
        session.expect("push? y, or q to stop:").unwrap();
        session.send(format!("{answer}\r")).unwrap();
        session.expect(after).unwrap();
        session.expect(expectrl::Eof).unwrap();
        let status = session.get_process().wait().unwrap();
        assert!(
            matches!(status, WaitStatus::Exited(_, exit) if exit == code),
            "{answer}: {status:?}"
        );
    }
}

#[test]
fn digests_are_not_committed_without_a_terminal() {
    let dir = pairs();
    let output = release(dir.path(), CONFIRM).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no terminal to confirm the digests at"),
        "{}",
        stderr(&output)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("went on"));
}
