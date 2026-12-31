#!/usr/bin/env bash
# Re-runs the failed jobs of a `ci` run on main whose only failures are jobs
# GitHub never gave a runner, for the ci-retry workflow:
#   scripts/ci-rerun-unacquired.sh prettysmartdev/aw 52812641236
# A job counts as such only when no runner took it, it ran no step and GitHub
# says so in its annotation. When any other job failed, nothing is re-run.
# The `ci` job is not judged: it fails because of the others.
#
# It then waits for the re-run and judges it again, until the run has had
# MAX_RERUNS re-runs. It waits, rather than leave that to the workflow's
# trigger, because GitHub does not promise that a re-run asked for with a
# workflow's own token starts another workflow when it ends.
#
# Exits 0 whether or not it re-ran anything: the `ci` run carries the result.
# Exits 1 when it cannot tell, and then re-runs nothing. Needs gh and jq.
set -euo pipefail

repo=${1:?usage: ci-rerun-unacquired.sh <owner/name> <run id>}
run=${2:?usage: ci-rerun-unacquired.sh <owner/name> <run id>}
MAX_RERUNS=3
poll=${AW_CI_RETRY_POLL:-60}

# Reads from the GitHub API. A failed read is retried: a wait makes many.
# gh prints the body of an error too, so only a good read's is passed on.
get() {
  local try body
  for try in 1 2 3 4 5; do
    if body=$(gh api "repos/$repo/$1"); then
      printf '%s\n' "$body"
      return 0
    fi
    sleep $((try * poll / 6))
  done
  echo "ci-rerun-unacquired.sh: cannot read $1" >&2
  return 1
}

last_attempt=0
while :; do
  # Right after a re-run is asked for, GitHub can still report the attempt
  # before it as completed.
  while :; do
    state=$(get "actions/runs/$run")
    attempt=$(jq -er .run_attempt <<< "$state")
    if [ "$attempt" -gt "$last_attempt" ] && [ "$(jq -r .status <<< "$state")" = completed ]; then break; fi
    sleep "$poll"
  done
  last_attempt=$attempt

  conclusion=$(jq -r .conclusion <<< "$state")
  if [ "$conclusion" != failure ]; then
    echo "attempt $attempt: $conclusion, nothing to re-run"
    exit 0
  fi

  jobs=$(get "actions/runs/$run/attempts/$attempt/jobs?per_page=100")
  if ! jq -e '.total_count == (.jobs | length)' <<< "$jobs" > /dev/null; then
    echo "ci-rerun-unacquired.sh: GitHub did not list every job of attempt $attempt" >&2
    exit 1
  fi
  failed=$(jq -r '.jobs[]
    | select(.name != "ci" and .conclusion != "success" and .conclusion != "skipped")
    | [.id, ((.runner_id // 0) != 0 or (.steps | length) > 0), .name] | @tsv' <<< "$jobs")
  if [ -z "$failed" ]; then
    echo "attempt $attempt: no job failed but ci, not re-running"
    exit 0
  fi
  while IFS=$'\t' read -r id ran name; do
    if [ "$ran" = true ]; then
      echo "attempt $attempt: '$name' ran and did not pass, not re-running"
      exit 0
    fi
    annotations=$(get "check-runs/$id/annotations")
    if ! jq -e 'any(.[]; .message | contains("was not acquired by Runner"))' <<< "$annotations" > /dev/null; then
      echo "attempt $attempt: '$name' did not start, but not for want of a runner, not re-running"
      exit 0
    fi
    echo "attempt $attempt: '$name' never got a runner"
  done <<< "$failed"

  if [ "$attempt" -gt "$MAX_RERUNS" ]; then
    echo "attempt $attempt: re-run $MAX_RERUNS times already, leaving it failed"
    exit 0
  fi
  # Runs on main share a concurrency group, so re-running an old commit would
  # cancel the run of a newer one.
  head=$(get commits/main)
  if [ "$(jq -r .sha <<< "$head")" != "$(jq -r .head_sha <<< "$state")" ]; then
    echo "attempt $attempt: main has moved on, not re-running"
    exit 0
  fi
  gh api -X POST "repos/$repo/actions/runs/$run/rerun-failed-jobs" > /dev/null
  echo "attempt $attempt: re-running its failed jobs"
done
