//! `aw-context-system` in aw's default agent: several prompts in manifest
//! order before the default one, and a file that follows its edits and that
//! can appear during a session. Then the hook alone: files the sandbox or
//! the hook refuses.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_data::Defaults;
use aw_engine::SessionEvent;
use aw_test::hooks::{HookError, Message, Part, Request, Role};
use aw_test::{
    FakeAnthropic, Harness, Reply, Run, Running, ScriptedTerminal, TestHome, component, components_dir, hook,
};
use serde_json::json;

const DEFAULT_PROMPT: &str = "You are a helpful assistant working in the user's terminal through aw.";

fn prompt_hook(name: &str, config: &str, permissions: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"{name}\"\npath = '{}'\nconfig = {{ {config} }}\n{permissions}\n",
        component("aw-context-system").display()
    )
}

/// The entry `aw init` writes.
fn project() -> String {
    prompt_hook(
        "project",
        "file = \"AGENTS.md\", required = false",
        "permissions = { fs = [{ host = \"{cwd}\", mode = \"ro\" }] }",
    )
}

/// aw's default hooks with `prompts`, the Anthropic model, the file and
/// manifest tools and a gate that allows every call, given `lines`.
fn agent(home: &TestHome, fake: &FakeAnthropic, prompts: &str, lines: &[&str]) -> Run {
    let manifest = format!(
        r#"[aw]
manifest = 1
remove = ["gate"]
{prompts}{}
[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}

[[hook]]
name = "fs"
kind = "tools"
path = '{}'
permissions = {{ fs = [{{ host = "{{cwd}}", mode = "rw" }}] }}

[[hook]]
name = "manifest"
kind = "tools"
path = '{}'
permissions = {{ manifest = true }}
"#,
        hook("allow", "gate", "gate", "config = { decision = \"allow\" }"),
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address(),
        component("aw-tools-fs").display(),
        component("aw-tools-manifest").display(),
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    let terminal = ScriptedTerminal::chat(lines.iter().copied());
    let run = home.run_reloading(&manifest, Defaults::local(&components_dir()), &env, Some(&terminal));
    run.outcome();
    run
}

/// The system prompts of each request the model was sent, the default one
/// cut to its first sentence.
fn systems(fake: &FakeAnthropic) -> Vec<Vec<String>> {
    fake.requests()
        .iter()
        .map(|request| {
            request.body["system"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|block| block["text"].as_str().unwrap().to_string())
                .map(|text| match text.starts_with(DEFAULT_PROMPT) {
                    true => DEFAULT_PROMPT.to_string(),
                    false => text,
                })
                .collect()
        })
        .collect()
}

fn logged(run: &Run) -> Vec<&str> {
    run.events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Log(record) => Some(record.message.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn prompts_come_in_manifest_order_before_the_default_one() {
    let home = TestHome::new();
    home.write("AGENTS.md", "Use tabs.\n");
    let fake = FakeAnthropic::start([Reply::fixture("hello")]);
    let prompts = prompt_hook("team", "text = \"You work for Acme.\"", "") + &project();
    agent(&home, &fake, &prompts, &["hi"]);
    assert_eq!(systems(&fake), [["You work for Acme.", "Use tabs.\n", DEFAULT_PROMPT]]);
}

#[test]
fn a_file_that_appears_or_changes_applies_from_the_next_request() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::write_file("AGENTS.md", "Use tabs.\n"),
        Reply::write_file("AGENTS.md", "Use spaces.\n"),
        Reply::fixture("done"),
    ]);
    let run = agent(&home, &fake, &project(), &["hi"]);
    assert_eq!(
        systems(&fake),
        [
            vec![DEFAULT_PROMPT],
            vec!["Use tabs.\n", DEFAULT_PROMPT],
            vec!["Use spaces.\n", DEFAULT_PROMPT],
        ]
    );
    assert_eq!(logged(&run), [""; 0], "a missing file says nothing");
}

#[test]
fn a_file_that_cannot_be_used_is_logged_once_also_by_the_next_instance() {
    let home = TestHome::new();
    home.write("AGENTS.md", &"a".repeat(64 * 1024 + 1));
    // The changed limit replaces the hook's instance before the second
    // request; its state stays.
    let fake = FakeAnthropic::start([
        Reply::tool_use(
            "manifest_set_limits",
            json!({"hook": "project", "toml": "call_timeout_ms = 20000"}),
        ),
        Reply::fixture("done"),
        Reply::fixture("done"),
    ]);
    let run = agent(&home, &fake, &project(), &["hi", "thanks"]);
    assert_eq!(run.offers.len(), 1, "{:?}", run.offers);
    assert_eq!(systems(&fake), [[DEFAULT_PROMPT]; 3], "never cut, always left out");
    let path = home.work_dir().canonicalize().unwrap().join("AGENTS.md");
    assert_eq!(
        logged(&run),
        [format!(
            "could not read the prompt file {}: it is larger than 64 KiB; requests go without it",
            path.display()
        )]
    );
}

/// The hook alone, reading `file` with a read-only grant of `dir`.
async fn start(dir: &std::path::Path, file: &str, required: bool) -> Running {
    let toml = |text: String| text.parse::<toml::Table>().unwrap();
    Harness::load(component("aw-context-system"))
        .unwrap()
        .with_config(toml(format!("file = '{file}'\nrequired = {required}")))
        .with_permissions(toml("fs = [{ host = \"{cwd}\", mode = \"ro\" }]".to_string()))
        .work_dir(dir)
        .start()
        .await
        .unwrap()
}

fn request() -> Request {
    Request {
        system: vec![],
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text("hi".to_string())],
        }],
        tools: vec![],
        params: vec![],
        meta: vec![],
    }
}

/// What `AGENTS.md` in `home`'s working directory does for a request, when
/// it is there but cannot be used: the error with `required = true`. With
/// `false` two requests go on without it, and it is logged once.
async fn unusable(home: &TestHome) -> String {
    let mut hook = start(&home.work_dir(), "AGENTS.md", true).await;
    let error = match hook.prepare(request()).await.unwrap() {
        Err(HookError::Backend(message)) => message,
        other => panic!("{other:?}"),
    };
    hook.stop().await;

    let mut hook = start(&home.work_dir(), "AGENTS.md", false).await;
    for _ in 0..2 {
        assert_eq!(hook.prepare(request()).await.unwrap().unwrap().system, [""; 0]);
    }
    let record = hook.record();
    let warning = format!("log warn: {error}; requests go without it");
    assert_eq!(record.matches("log ").count(), 1, "{record}");
    assert!(record.contains(&warning), "{record}");
    hook.stop().await;
    error
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_symbolic_link_is_followed_only_inside_the_granted_directory() {
    let home = TestHome::new();
    let link = home.work_dir().join("AGENTS.md");
    home.write("docs/agents.md", "Use tabs.\n");
    std::os::unix::fs::symlink("docs/agents.md", &link).unwrap();
    let mut hook = start(&home.work_dir(), "AGENTS.md", true).await;
    assert_eq!(hook.prepare(request()).await.unwrap().unwrap().system, ["Use tabs.\n"]);
    hook.stop().await;

    std::fs::write(home.user_home().join("private.md"), "private").unwrap();
    for target in ["../user/private.md".into(), home.user_home().join("private.md")] {
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = unusable(&home).await;
        assert!(
            error.ends_with(
                "/AGENTS.md: reading it is not permitted; a symbolic link that leads out of the granted directory \
                 is not followed"
            ),
            "{error}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_not_utf_8_is_not_used() {
    let home = TestHome::new();
    std::fs::write(home.work_dir().join("AGENTS.md"), b"caf\xe9").unwrap();
    let error = unusable(&home).await;
    assert!(error.ends_with("/AGENTS.md: it is not UTF-8 text"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_outside_the_grant_is_refused_and_names_the_grant_with_its_real_directory() {
    let home = TestHome::new();
    let root = home.root().canonicalize().unwrap();
    std::fs::write(root.join("user/team.md"), "private").unwrap();
    for file in [
        "../user/team.md".to_string(),
        root.join("user/team.md").display().to_string(),
    ] {
        let mut hook = start(&home.work_dir(), &file, true).await;
        let answer = hook.prepare(request()).await.unwrap();
        assert_eq!(
            answer.unwrap_err(),
            HookError::Backend(format!(
                "could not read the prompt file {root}/user/team.md: it is outside the directories the hook is \
                 granted ({root}/work); add `{{ host = \"{root}/user\", mode = \"ro\" }}` to its `permissions.fs`",
                root = root.display()
            ))
        );
        hook.stop().await;
    }
}
