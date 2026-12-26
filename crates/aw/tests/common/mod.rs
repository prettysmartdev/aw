//! Helpers shared by the end-to-end tests of the `aw` binary.

#![allow(dead_code, unused_macros, clippy::unwrap_used)]

use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use aw_test::TestHome;

/// How long one run of `aw` may take before it is killed and its test fails.
/// The first run compiles every component; `aw test` builds a crate.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// The `aw` binary with an empty environment: `AW_HOME` and `HOME` in the
/// temporary directory, run from its working directory, killed after
/// [`RUN_TIMEOUT`].
pub fn aw(home: &TestHome) -> Command {
    // The working directory's `aw.toml` is the test's own.
    home.trust();
    aw_untrusted(home)
}

/// [`aw`], without approving the working directory's `aw.toml` first.
pub fn aw_untrusted(home: &TestHome) -> Command {
    let mut command = Command::from_std(aw_process(home));
    command.timeout(RUN_TIMEOUT);
    command
}

/// [`aw_untrusted`] for a test that starts `aw` and kills it itself: nothing
/// else ends it.
pub fn aw_process(home: &TestHome) -> std::process::Command {
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"));
    command
        .env_clear()
        .env("AW_HOME", home.aw_home())
        .env("HOME", home.user_home())
        .env("LANG", "C.UTF-8")
        // Nothing listens there: setup lists no models from a provider or a
        // local Ollama, and offers the ones the presets suggest.
        .env("OLLAMA_HOST", "127.0.0.1:9")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")
        // The default components as `make guest` built them, as the
        // repository's cargo config sets for `cargo run`.
        .env("AW_DEV_COMPONENTS", aw_test::components_dir())
        .current_dir(home.work_dir());
    command
}

/// The exit code, stdout and stderr of a run, with temporary paths, session
/// ids, digests and durations replaced so snapshots are stable.
pub fn transcript(home: &TestHome, command: &mut Command) -> String {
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
                (r#""digest": "[0-9a-f]{12}""#, r#""digest": "[DIGEST]""#),
                (r"\d+ bytes", "[SIZE] bytes"),
                (r"\d+m \d+s|\d+\.\ds", "[TIME]"),
                (r"127\.0\.0\.1:\d+", "[REGISTRY]"),
                (r"\b\d+(\.\d)? (B|kB|MB)\b", "[SIZE]"),
            ],
        }, {
            insta::assert_snapshot!($name, $text);
        });
    };
}

/// `examples/aw.toml`, written to the working directory as `aw.toml`, with
/// its components found in this checkout and its model talking to `fake`.
pub fn example(home: &TestHome, fake: &aw_test::FakeAnthropic, extra: &str) {
    example_file(
        home,
        "aw.toml",
        &[
            (
                "\"api.anthropic.com:443\"]",
                format!("\"{}\"], schemes = [\"http\"]", fake.address()),
            ),
            (
                "api_key = { env = \"ANTHROPIC_API_KEY\" } }",
                format!(
                    "api_key = {{ env = \"ANTHROPIC_API_KEY\" }}, base_url = \"{}\" }}",
                    fake.url()
                ),
            ),
        ],
        extra,
    );
}

/// An agent of aw's default hooks whose model streams `Partial` and then
/// ends without saying that it stopped, as the working directory's
/// `aw.toml`.
pub fn cut_short(home: &TestHome) {
    cut_short_with(home, r#"config = { reply = "Partial", ends_early = "true" }"#);
}

/// [`cut_short`], whose answer has a second word and ends only once a line is
/// queued: the first is on screen until then.
pub fn cut_short_once_queued(home: &TestHome) {
    cut_short_with(
        home,
        "config = { reply = \"Partial answer\", ends_early = \"queued\" }\npermissions = { terminal = true }",
    );
}

fn cut_short_with(home: &TestHome, extra: &str) {
    let model = aw_test::hook("model", "model", "model", extra);
    home.write("aw.toml", &format!("[aw]\nmanifest = 1\n{model}"));
}

/// `examples/<file>`, written to the working directory as `aw.toml` with
/// its components found in this checkout, each `(from, to)` of `changes`
/// made, and `extra` added.
pub fn example_file(home: &TestHome, file: &str, changes: &[(&str, String)], extra: &str) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut text = std::fs::read_to_string(repo.join("examples").join(file)).unwrap();
    let components = ("\"../target/", format!("\"{}/target/", repo.display()));
    for (from, to) in std::iter::once(&components).chain(changes) {
        assert!(text.contains(from), "examples/{file} no longer has {from}");
        text = text.replace(from, to);
    }
    home.write("aw.toml", &format!("{text}{extra}"));
}
