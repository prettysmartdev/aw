//! Tests of `scripts/ci-rerun-unacquired.sh`, offline, with a stand-in for
//! `gh`: which failed `ci` runs it re-runs, and when it stops.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

/// Answers from files beside it. After a re-run is asked for, the run reads
/// once more as the old attempt and once as queued, as GitHub's can. Fails
/// the reads `broken` names, and a single read of a run while `flaky` exists.
const GH: &str = r#"#!/bin/sh
cd "$(dirname "$0")"
attempt=$(cat attempt)
if [ "$1 $2 $3" = "api -X POST" ]; then
  echo "$4" >> reruns
  echo $((attempt + 1)) > attempt
  touch stale queued
  exit 0
fi
if [ -f broken ] && echo "$2" | grep -q "$(cat broken)"; then
  echo "gh: Server Error (HTTP 502)" >&2
  exit 1
fi
case $2 in
  repos/o/r/actions/runs/7)
    if [ -f flaky ]; then rm flaky; echo '{"message":"Server Error"}'; exit 1; fi
    if [ -f stale ]; then rm stale; cat "run.$((attempt - 1))"; exit 0; fi
    if [ -f queued ]; then rm queued; echo "{\"run_attempt\":$attempt,\"status\":\"queued\"}"; exit 0; fi
    cat "run.$attempt" ;;
  "repos/o/r/actions/runs/7/attempts/$attempt/jobs?per_page=100") cat "jobs.$attempt" ;;
  repos/o/r/check-runs/*/annotations) cat "annotations.$(echo "$2" | cut -d/ -f5)" ;;
  repos/o/r/commits/main) cat head ;;
  *) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#;

/// A job that passed.
const PASSED: &str = r#"{"id":1,"name":"lint","conclusion":"success","runner_id":5,"steps":[{}]}"#;
/// A job GitHub cancelled because no runner took it, and what depends on it.
const NO_RUNNER: &str = r#"{"id":2,"name":"build (macos-latest)","conclusion":"cancelled","runner_id":0,"steps":[]}"#;
const SKIPPED: &str = r#"{"id":3,"name":"test (macos-latest)","conclusion":"skipped","runner_id":0,"steps":[]}"#;
/// A job that ran and failed.
const FAILED: &str = r#"{"id":4,"name":"test (ubuntu-latest, 1/3)","conclusion":"failure","runner_id":6,"steps":[{}]}"#;
/// A job that did not start for a reason of its own.
const NOT_STARTED: &str = r#"{"id":5,"name":"build (ubuntu-latest)","conclusion":"failure","runner_id":0,"steps":[]}"#;
/// The gate, which fails with any other job.
const GATE: &str = r#"{"id":6,"name":"ci","conclusion":"failure","runner_id":7,"steps":[{}]}"#;

/// A `ci` run of commit `a`: the conclusion and jobs of each of its attempts.
struct Run {
    dir: TempDir,
}

impl Run {
    fn new(attempts: &[(&str, &[&str])]) -> Self {
        let run = Self {
            dir: TempDir::new().unwrap(),
        };
        run.write("gh", GH);
        std::fs::set_permissions(run.dir.path().join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        run.write("attempt", "1");
        run.write("head", r#"{"sha":"a"}"#);
        run.write(
            "annotations.2",
            r#"[{"message":"The job was not acquired by Runner of type hosted even after multiple attempts"},
                {"message":"Due to capacity constraints, jobs may queue longer."}]"#,
        );
        run.write(
            "annotations.5",
            r#"[{"message":"The job was not started because of a billing issue."}]"#,
        );
        for (index, (conclusion, jobs)) in attempts.iter().enumerate() {
            let attempt = index + 1;
            run.write(
                &format!("run.{attempt}"),
                &format!(
                    r#"{{"run_attempt":{attempt},"status":"completed","conclusion":"{conclusion}","head_sha":"a"}}"#
                ),
            );
            run.write(
                &format!("jobs.{attempt}"),
                &format!(r#"{{"total_count":{},"jobs":[{}]}}"#, jobs.len(), jobs.join(",")),
            );
        }
        run
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.dir.path().join(name), text).unwrap();
    }

    /// The script's result, and how many re-runs it asked for.
    fn judge(&self) -> (Output, usize) {
        let path = format!("{}:{}", self.dir.path().display(), std::env::var("PATH").unwrap());
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ci-rerun-unacquired.sh");
        let output = Command::new(script)
            .args(["o/r", "7"])
            .env("PATH", path)
            .env("AW_CI_RETRY_POLL", "0")
            .output()
            .unwrap();
        let reruns = std::fs::read_to_string(self.dir.path().join("reruns")).unwrap_or_default();
        assert!(
            reruns
                .lines()
                .all(|path| path == "repos/o/r/actions/runs/7/rerun-failed-jobs"),
            "{reruns}"
        );
        (output, reruns.lines().count())
    }

    /// Asserts that the script succeeds after `reruns` re-runs, and that the
    /// last line it prints is `last`.
    fn expect(&self, reruns: usize, last: &str) {
        let (output, count) = self.judge();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
        assert_eq!(count, reruns, "{stdout}{stderr}");
        assert_eq!(stdout.lines().last(), Some(last), "{stdout}{stderr}");
    }
}

const SHORT: (&str, &[&str]) = ("failure", &[PASSED, NO_RUNNER, SKIPPED, GATE]);

#[test]
fn a_run_short_of_runners_is_re_run_until_it_passes() {
    Run::new(&[SHORT, SHORT, ("success", &[PASSED])]).expect(2, "attempt 3: success, nothing to re-run");
}

#[test]
fn a_run_is_re_run_three_times_at_most() {
    let last = "attempt 4: re-run 3 times already, leaving it failed";
    let run = Run::new(&[SHORT; 5]);
    run.expect(3, last);
    // Started again on the same run, it adds none.
    run.expect(3, last);
}

#[test]
fn a_job_that_ran_and_failed_is_never_re_run() {
    let last = "attempt 1: 'test (ubuntu-latest, 1/3)' ran and did not pass, not re-running";
    Run::new(&[("failure", &[FAILED, GATE])]).expect(0, last);
    Run::new(&[("failure", &[NO_RUNNER, FAILED, GATE])]).expect(0, last);
    let last = "attempt 2: 'test (ubuntu-latest, 1/3)' ran and did not pass, not re-running";
    Run::new(&[SHORT, ("failure", &[FAILED, GATE])]).expect(1, last);
}

#[test]
fn a_job_that_did_not_start_for_another_reason_is_not_re_run() {
    let last = "attempt 1: 'build (ubuntu-latest)' did not start, but not for want of a runner, not re-running";
    Run::new(&[("failure", &[NO_RUNNER, NOT_STARTED, GATE])]).expect(0, last);
}

#[test]
fn a_failure_of_the_gate_alone_is_not_re_run() {
    Run::new(&[("failure", &[PASSED, GATE])]).expect(0, "attempt 1: no job failed but ci, not re-running");
}

#[test]
fn a_run_main_has_left_behind_is_not_re_run() {
    let run = Run::new(&[SHORT]);
    run.write("head", r#"{"sha":"b"}"#);
    run.expect(0, "attempt 1: main has moved on, not re-running");
    // A newer push cancels the re-run it was waiting for.
    Run::new(&[SHORT, ("cancelled", &[NO_RUNNER])]).expect(1, "attempt 2: cancelled, nothing to re-run");
}

#[test]
fn a_failed_read_is_retried_and_then_re_runs_nothing() {
    let run = Run::new(&[SHORT, ("success", &[PASSED])]);
    run.write("flaky", "");
    run.expect(1, "attempt 2: success, nothing to re-run");

    for (broken, path) in [
        ("runs/7$", "actions/runs/7"),
        ("jobs", "actions/runs/7/attempts/1/jobs?per_page=100"),
        ("annotations", "check-runs/2/annotations"),
        ("commits", "commits/main"),
    ] {
        let run = Run::new(&[SHORT]);
        run.write("broken", broken);
        let (output, reruns) = run.judge();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!((output.status.code(), reruns), (Some(1), 0), "{stderr}");
        let last = format!("ci-rerun-unacquired.sh: cannot read {path}\n");
        assert!(stderr.ends_with(&last), "{stderr}");
    }
}

#[test]
fn an_incomplete_list_of_jobs_re_runs_nothing() {
    let run = Run::new(&[SHORT]);
    run.write("jobs.1", &format!(r#"{{"total_count":2,"jobs":[{NO_RUNNER}]}}"#));
    let (output, reruns) = run.judge();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((output.status.code(), reruns), (Some(1), 0), "{stderr}");
    assert_eq!(
        stderr,
        "ci-rerun-unacquired.sh: GitHub did not list every job of attempt 1\n"
    );
}
