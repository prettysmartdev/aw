//! `aw-skills` in aw's default agent: the model activates a skill, its
//! instructions go into the system prompt and stay there through `/compact`,
//! `/<skill>` activates one and submits the request, and an edited `SKILL.md`
//! applies on the next step.

#![allow(clippy::unwrap_used, clippy::panic)]

use aw_test::{FakeAnthropic, Key, MANIFEST_HEADER, Reply, ScriptedTerminal, TestHome, component};

fn model(name: &str, stack: &str, fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "{name}"
kind = "model"
stack = "{stack}"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address()
    )
}

/// The system prompt of each request the model was sent, joined.
fn systems(fake: &FakeAnthropic) -> Vec<String> {
    fake.requests()
        .iter()
        .map(|request| {
            request.body["system"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

const SKILL: &str = "---\nname: pdf\ndescription: Extracts text from PDF files.\n---\nRun the extractor.\n";
const EDITED: &str = "---\nname: pdf\ndescription: Extracts text from PDF files.\n---\nRun the new extractor, twice.\n";

#[test]
fn an_active_skill_stays_in_the_system_prompt_and_follows_its_file() {
    let home = TestHome::new();
    home.write("skills/pdf/SKILL.md", SKILL);
    let main = FakeAnthropic::start([
        Reply::tool_use("skill_activate", serde_json::json!({"name": "pdf"})),
        Reply::fixture("done"),
        Reply::fixture("done"),
        Reply::write_file("skills/pdf/SKILL.md", EDITED),
        Reply::fixture("done"),
    ]);
    let summariser = FakeAnthropic::start([Reply::fixture("summary")]);
    let manifest = format!(
        r#"{}
[[hook]]
name = "skills"
path = '{}'
permissions = {{ fs = [{{ host = "{{cwd}}", mode = "ro" }}] }}

[[hook]]
name = "compact"
kind = "context"
path = '{}'
config = {{ keep_turns = 1 }}
uses = {{ model = "summary" }}
permissions = {{ conversation = "write" }}

[[hook]]
name = "fs"
kind = "tools"
path = '{}'
permissions = {{ fs = [{{ host = "{{cwd}}", mode = "rw" }}] }}
{}{}"#,
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        component("aw-skills").display(),
        component("aw-context-compact").display(),
        component("aw-tools-fs").display(),
        model("main", "main", &main),
        model("summariser", "summary", &summariser),
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    let terminal = ScriptedTerminal::chat(["read a.pdf", "/pdf extract b.pdf", "/compact", "update the skill"])
        .keys([Key::Char('y'), Key::Char('y')]);
    let run = home.run_on(&manifest, &env, &terminal);
    run.outcome();
    let screen = terminal.screen();

    let systems = systems(&main);
    assert_eq!(systems.len(), 5, "{screen}");
    assert!(systems[0].contains("<name>pdf</name>"), "the catalogue: {}", systems[0]);
    assert!(!systems[0].contains("Run the extractor."), "{}", systems[0]);
    assert!(
        systems[1].contains("<skill_content name=\"pdf\">\nRun the extractor."),
        "activated: {}",
        systems[1]
    );
    let submitted = &main.requests()[2].body["messages"];
    let last = submitted.as_array().unwrap().last().unwrap();
    assert_eq!(last["content"][0]["text"], "extract b.pdf", "/pdf submits its request");
    assert_eq!(summariser.requests().len(), 1, "{screen}");
    assert!(
        systems[3].contains("Run the extractor."),
        "after /compact: {}",
        systems[3]
    );
    assert!(
        systems[4].contains("Run the new extractor, twice."),
        "edited: {}",
        systems[4]
    );
    assert!(!systems[4].contains("Run the extractor."), "{}", systems[4]);
}
