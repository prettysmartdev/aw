//! The `aw test` cases of aw's default components: each component's
//! `tests/<case>.toml` replayed in the hook harness and compared with its
//! golden file, as `aw test` does.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

use aw_test::{CaseOptions, CaseOutcome, component, find_cases, run_case};

fn components() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guest/components")
}

fn matches_golden(name: &str, case_name: &str) {
    let case = components().join(name).join("tests").join(format!("{case_name}.toml"));
    let options = CaseOptions {
        cache_dir: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache")),
        live_model: None,
        path: std::env::var("PATH").ok(),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    match runtime.block_on(run_case(&component(name), &case, &options)) {
        Ok(CaseOutcome::Passed) => {}
        Ok(CaseOutcome::Recorded) => panic!("{name}/{case_name}: recorded; check the golden file"),
        Ok(CaseOutcome::Failed { diff }) => panic!("{name}/{case_name}:\n{diff}"),
        Err(error) => panic!("{name}/{case_name}: {error}"),
    }
}

// The case's file name: the test's own name, unless one is given because the
// file name is not a Rust identifier (`delete_readonly = "delete-readonly"`).
macro_rules! case_name {
    ($case:ident) => {
        stringify!($case)
    };
    ($case:ident, $file:literal) => {
        $file
    };
}

// A Rust test per case gives nextest a name to partition. The inventory test
// below checks those registrations against the cases discovered on disk.
macro_rules! golden_cases {
    ($($suite:ident ($component:literal) { $($case:ident $(= $file:literal)?),+ }),+ $(,)?) => {
        const REGISTERED_CASES: &[(&str, &str)] = &[
            $(
                $(($component, case_name!($case $(, $file)?)),)+
            )+
        ];
        $(
            mod $suite {
                $(
                    #[test]
                    fn $case() {
                        super::matches_golden($component, case_name!($case $(, $file)?));
                    }
                )+
            }
        )+
    };
}

golden_cases! {
    context_basic ("aw-context-basic") { append, append_alone, append_blank, prepare },
    context_compact ("aw-context-compact") { short },
    context_system ("aw-context-system") {
        blank, file, missing, missing_optional, no_grant, no_prompt, outside, text, two_prompts, unusable_optional
    },
    driver_default ("aw-driver-default") { error, tools, turn },
    gate_ask ("aw-gate-ask") { allow, ask, mode_allow_all, mode_allowlist, mode_allowlist_empty, mode_ask },
    input_stdin ("aw-input-stdin") { commands, next },
    journal ("aw-journal") { denied },
    mcp ("aw-mcp") { skipped },
    model_anthropic ("aw-model-anthropic") { denied },
    model_openai ("aw-model-openai") { denied },
    model_retry ("aw-model-retry") { pass },
    openresponses ("aw-openresponses") { client, deny, refused },
    output_cli ("aw-output-cli") { prompt, render },
    skills ("aw-skills") { empty, gate, skills },
    status_usage ("aw-status-usage") { line },
    tools_fetch ("aw-tools-fetch") { denied, narrowed, schemes },
    tools_fs ("aw-tools-fs") { delete, delete_readonly = "delete-readonly", files },
    tools_manifest ("aw-tools-manifest") { edits },
    tools_shell ("aw-tools-shell") { denied, run, timeout },
}

#[test]
fn every_component_case_is_registered() {
    let mut problems = Vec::new();
    let mut dirs = std::fs::read_dir(components())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().unwrap().to_string_lossy();
        let cases = find_cases(&dir).unwrap();
        if cases.is_empty() {
            problems.push(format!("{name} has no test cases"));
        }
        for case in cases {
            let case_name = case.file_stem().unwrap().to_string_lossy();
            if !REGISTERED_CASES.contains(&(name.as_ref(), case_name.as_ref())) {
                problems.push(format!("{name}/{case_name}: add this case to golden_cases!"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
