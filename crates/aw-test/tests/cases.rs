//! The `aw test` cases of aw's default components: each component's
//! `tests/<case>.toml` replayed in the hook harness and compared with its
//! golden file, as `aw test` does.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use aw_test::{CaseOptions, CaseOutcome, component, find_cases, run_case};

#[test]
fn every_component_matches_its_golden_files() {
    let components = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../guest/components");
    let options = CaseOptions {
        cache_dir: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache")),
        live_model: None,
        path: std::env::var("PATH").ok(),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut problems = Vec::new();
    let mut dirs = std::fs::read_dir(&components)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let cases = find_cases(&dir).unwrap();
        if cases.is_empty() {
            problems.push(format!("{name} has no test cases"));
        }
        for case in cases {
            let case_name = case.file_stem().unwrap().to_string_lossy().into_owned();
            match runtime.block_on(run_case(&component(&name), &case, &options)) {
                Ok(CaseOutcome::Passed) => {}
                Ok(CaseOutcome::Recorded) => {
                    problems.push(format!("{name}/{case_name}: recorded; check the golden file"))
                }
                Ok(CaseOutcome::Failed { diff }) => problems.push(format!("{name}/{case_name}:\n{diff}")),
                Err(error) => problems.push(format!("{name}/{case_name}: {error}")),
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
