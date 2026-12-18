//! Component tests: deny-by-default capabilities, secrets and limits.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{Read, Write};
use std::net::TcpListener;

use aw_engine::{DeniedCapability, FailureReason, SessionEvent};
use aw_test::{MANIFEST_HEADER, TestHome, hook};

/// A session whose driver makes `calls` (a JSON array) to the tools hooks
/// given, through a gate that allows every call.
fn calls(calls: &str, tools: &[String]) -> String {
    let driver = hook(
        "driver",
        "driver",
        "driver",
        &format!("config = {{ tool_calls = '{calls}' }}"),
    );
    format!("{MANIFEST_HEADER}{driver}{}{}", allow_gate(), tools.concat())
}

/// A gate that allows every call: the host asks the gates before any tool
/// call runs, and with none every call is refused.
fn allow_gate() -> String {
    hook("gate", "gate", "gate", "config = { decision = 'allow' }")
}

fn sandbox(extra: &str) -> String {
    hook("sandbox", "tools", "sandbox", extra)
}

#[test]
fn files_are_reachable_only_through_granted_preopens() {
    let home = TestHome::new();
    home.write("notes.txt", "hello from the host");
    let manifest = home.resolve(&calls(
        r#"[{"name": "read_file", "arguments": {"path": "/work/notes.txt"}}, {"name": "write_file", "arguments": {"path": "/work/new.txt", "content": "x"}}, {"name": "read_file", "arguments": {"path": "/etc/hostname"}}]"#,
        &[sandbox("permissions = { fs = [{ host = '{cwd}', guest = '/work' }] }")],
    ));
    let trace = home.run(&manifest).trace();
    assert_eq!(trace[0], "call read_file: ok: hello from the host");
    assert!(
        trace[1].starts_with("call write_file: error: "),
        "read-only grant: {}",
        trace[1]
    );
    assert!(
        trace[2].starts_with("call read_file: error: "),
        "ungranted path: {}",
        trace[2]
    );
    assert!(!home.work_dir().join("new.txt").exists());
}

#[test]
fn a_read_write_grant_allows_writes() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "write_file", "arguments": {"path": "/work/new.txt", "content": "written by a hook"}}]"#,
        &[sandbox(
            "permissions = { fs = [{ host = '{cwd}', guest = '/work', mode = 'rw' }] }",
        )],
    ));
    assert_eq!(home.run(&manifest).trace(), ["call write_file: ok: written"]);
    assert_eq!(
        std::fs::read_to_string(home.work_dir().join("new.txt")).unwrap(),
        "written by a hook"
    );
}

#[test]
fn without_grants_a_hook_sees_no_files() {
    let home = TestHome::new();
    home.write("notes.txt", "secret");
    let manifest = home.resolve(&calls(
        r#"[{"name": "read_file", "arguments": {"path": "notes.txt"}}]"#,
        &[sandbox("")],
    ));
    let trace = home.run(&manifest).trace();
    assert!(trace[0].starts_with("call read_file: error: "), "{}", trace[0]);
}

#[test]
fn only_granted_environment_variables_are_visible() {
    let home = TestHome::new();
    let env = home
        .env()
        .with_var("FIXTURE_GRANTED", "visible")
        .with_var("FIXTURE_HIDDEN", "invisible");
    let manifest = home.resolve_with(
        &calls(
            r#"[{"name": "env", "arguments": {"name": "FIXTURE_GRANTED"}}, {"name": "env", "arguments": {"name": "FIXTURE_HIDDEN"}}]"#,
            &[sandbox("permissions = { env = ['FIXTURE_GRANTED'] }")],
        ),
        Default::default(),
        &env,
    );
    let trace = home.run_in(&manifest, &env).trace();
    assert_eq!(trace[0], "call env: ok: visible");
    assert!(trace[1].starts_with("call env: error: "), "{}", trace[1]);
}

#[test]
fn a_secret_reaches_only_the_hook_whose_config_names_it() {
    let home = TestHome::new();
    let env = home.env().with_var("FIXTURE_SECRET", "s3cret");
    let text = format!(
        "{MANIFEST_HEADER}{}{}{}{}{}{}",
        hook(
            "driver",
            "driver",
            "driver",
            r#"config = { tool_calls = '[{"name": "env", "arguments": {"name": "FIXTURE_SECRET"}}]' }"#
        ),
        hook("input", "input", "input", r#"config = { messages = '["hi"]' }"#),
        hook(
            "model",
            "model",
            "model",
            "config = { reply = { env = 'FIXTURE_SECRET' } }"
        ),
        hook("output", "output", "output", ""),
        allow_gate(),
        sandbox(""),
    );
    let manifest = home.resolve_with(&text, Default::default(), &env);
    let trace = home.run_in(&manifest, &env).trace();
    assert_eq!(trace[2], "assistant: s3cret");
    assert!(trace[3].starts_with("call env: error: "), "{}", trace[3]);
    let lock = std::fs::read_to_string(home.work_dir().join("aw.lock")).unwrap();
    assert!(!lock.contains("s3cret"));
}

/// Answers one HTTP request on localhost with `204 No Content`.
fn local_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0; 4096];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n");
        }
    });
    port
}

#[test]
fn http_requests_go_only_to_granted_hosts() {
    let home = TestHome::new();
    let port = local_server();
    let manifest = home.resolve(&calls(
        &format!(
            r#"[{{"name": "http_get", "arguments": {{"url": "http://127.0.0.1:{port}/"}}}}, {{"name": "http_get", "arguments": {{"url": "http://localhost:{port}/"}}}}]"#
        ),
        &[sandbox(&format!("permissions = {{ http = ['127.0.0.1:{port}'], schemes = ['http'] }}"))],
    ));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call http_get: ok: status 204".to_string(),
            "call http_get: error: http request denied".to_string(),
        ]
    );
    match &run.events[..] {
        [SessionEvent::Denied(denial)] => {
            assert_eq!(denial.hook.name, "sandbox");
            assert_eq!(
                denial.capability,
                DeniedCapability::Http {
                    authority: format!("localhost:{port}")
                }
            );
            assert!(denial.hook.location.is_some(), "points at the manifest entry");
        }
        other => panic!("unexpected {other:?}"),
    }
}

fn limits(extra: &str) -> String {
    hook("limits", "tools", "limits", extra)
}

fn failure(events: &[SessionEvent]) -> &FailureReason {
    match events {
        [SessionEvent::HookFailed(failure)] => {
            assert_eq!(failure.hook.name, "limits");
            &failure.reason
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_hook_that_outgrows_its_memory_cap_fails_and_is_replaced() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "grow", "arguments": {"mb": 64}}, {"name": "ping"}]"#,
        &[limits("limits = { memory_mb = 32 }")],
    ));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call grow: hook-error: failed: hook `limits` exceeded its memory limit of 32 MiB",
            "call ping: ok: pong",
        ]
    );
    assert_eq!(failure(&run.events), &FailureReason::MemoryLimit { limit_mb: 32 });
}

#[test]
fn a_hook_within_its_memory_cap_runs() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "grow", "arguments": {"mb": 8}}]"#,
        &[limits("limits = { memory_mb = 32 }")],
    ));
    assert_eq!(home.run(&manifest).trace(), ["call grow: ok: grew 8388608"]);
}

#[test]
fn a_hook_that_computes_past_its_deadline_fails_and_is_replaced() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "spin"}, {"name": "ping"}]"#,
        &[limits("limits = { call_timeout_ms = 200 }")],
    ));
    // `spin` never returns, so the run ending at all, with the deadline
    // error, proves the deadline stopped it; no wall-clock bound is needed.
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call spin: hook-error: failed: hook `limits` exceeded its call deadline of 200 ms",
            "call ping: ok: pong",
        ]
    );
    assert_eq!(failure(&run.events), &FailureReason::Deadline { limit_ms: 200 });
}

#[test]
fn a_hook_that_holds_too_many_resources_fails_and_is_replaced() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "fields", "arguments": {"n": 2000}}, {"name": "fields", "arguments": {"n": 5000}}, {"name": "ping"}]"#,
        &[limits("")],
    ));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call fields: ok: held 2000",
            "call fields: hook-error: failed: hook `limits` held more than 4096 handles at once",
            "call ping: ok: pong",
        ]
    );
    assert_eq!(failure(&run.events), &FailureReason::HandleLimit { limit: 4096 });
}

#[test]
fn one_set_of_http_headers_takes_a_bounded_amount_of_host_memory() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "header", "arguments": {"bytes": 16000}}, {"name": "header", "arguments": {"bytes": 40000}}]"#,
        &[limits("")],
    ));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call header: ok: set",
            "call header: ok: refused: HeaderError::SizeExceeded"
        ]
    );
    assert!(run.events.is_empty(), "the call fails, not the hook: {:?}", run.events);
}

#[test]
fn a_hook_that_passes_more_in_one_call_than_its_memory_limit_fails_and_is_replaced() {
    let home = TestHome::new();
    // An empty string takes less of the hook's memory than of the host's,
    // so a list of them is larger there than the hook's whole memory.
    let manifest = home.resolve(&calls(
        r#"[{"name": "lines", "arguments": {"n": 1000}}, {"name": "lines", "arguments": {"n": 4200000}}, {"name": "ping"}]"#,
        &[limits("limits = { memory_mb = 96 }")],
    ));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call lines: ok: not shown",
            "call lines: hook-error: failed: hook `limits` passed more than 96 MiB to the host in one call",
            "call ping: ok: pong",
        ]
    );
    let failed: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::HookFailed(failure) => Some(&failure.reason),
            _ => None,
        })
        .collect();
    assert_eq!(failed, [&FailureReason::TransferLimit { limit_mb: 96 }]);
}

#[test]
fn a_hook_has_a_bounded_number_of_calls_to_other_hooks_in_flight() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "checks", "arguments": {"n": 256}}, {"name": "checks", "arguments": {"n": 300}}, {"name": "checks", "arguments": {"n": 10}}]"#,
        &[limits("")],
    ));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call checks: ok: 256 answered",
            "call checks: ok: 256 answered; HookError::Failed(\"hook `limits` has 256 calls to other hooks in flight, the most a hook may have at once\")",
            "call checks: ok: 10 answered",
        ]
    );
    assert!(run.events.is_empty(), "the calls fail, not the hook: {:?}", run.events);
}

/// A `run` call of the sandbox fixture.
fn run(program: &str, args: &[&str], extra: &str) -> String {
    let args = serde_json::to_string(args).unwrap();
    format!(r#"{{"name": "run", "arguments": {{"program": "{program}", "args": {args}{extra}}}}}"#)
}

/// The host environment of the process tests: a `PATH` with the usual
/// programs.
fn process_env(home: &TestHome) -> aw_data::ProcessEnv {
    home.env()
        .with_var("PATH", "/usr/bin:/bin")
        .with_var("FIXTURE_GRANTED", "visible")
        .with_var("FIXTURE_HIDDEN", "invisible")
}

#[test]
fn only_granted_programs_start_named_exactly_as_granted() {
    let home = TestHome::new();
    let env = process_env(&home);
    let runs = [
        run("echo", &["hi"], ""),
        run("sh", &["-c", "echo smuggled"], ""),
        run("/bin/echo", &["hi"], ""),
        run("./echo", &["hi"], ""),
        run("echo hi", &[], ""),
        run("env", &["echo", "hi"], ""),
    ];
    let manifest = home.resolve_with(
        &calls(
            &format!("[{}]", runs.join(", ")),
            &[sandbox(
                "permissions = { process = ['echo'], fs = [{ host = '{cwd}', guest = '/work' }] }",
            )],
        ),
        Default::default(),
        &env,
    );
    let run = home.run_in(&manifest, &env);
    let trace = run.trace();
    assert_eq!(trace[0], "call run: ok: exit 0: hi");
    for (refused, line) in ["sh", "/bin/echo", "./echo", "echo hi", "env"].iter().zip(&trace[1..]) {
        assert!(
            line.starts_with("call run: error: Error::NotAllowed("),
            "{refused}: {line}"
        );
        assert!(!line.contains("smuggled"), "{line}");
    }
    let denied = run
        .events
        .iter()
        .map(|event| match event {
            SessionEvent::Denied(denial) => denial.capability.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        denied,
        ["sh", "/bin/echo", "./echo", "echo hi", "env"].map(|program| DeniedCapability::Process {
            program: program.to_string()
        })
    );
}

#[test]
fn without_a_grant_no_program_starts() {
    let home = TestHome::new();
    let env = process_env(&home);
    let manifest = home.resolve_with(
        &calls(&format!("[{}]", run("echo", &["hi"], "")), &[sandbox("")]),
        Default::default(),
        &env,
    );
    let trace = home.run_in(&manifest, &env).trace();
    assert!(
        trace[0].starts_with("call run: error: Error::NotAllowed("),
        "{}",
        trace[0]
    );
}

#[test]
fn a_program_sees_granted_variables_its_overlay_and_its_input() {
    let home = TestHome::new();
    let env = process_env(&home);
    let script =
        "read line; echo \"$line ${FIXTURE_GRANTED:-unset} ${FIXTURE_HIDDEN:-unset} $OVERLAY\"; echo oops >&2; exit 3";
    let runs = [
        run(
            "sh",
            &["-c", script],
            r#", "env": {"OVERLAY": "set"}, "stdin": "piped\n""#,
        ),
        run("sh", &["-c", "true"], r#", "env": {"LD_PRELOAD": "/tmp/x.so"}"#),
        run("sh", &["-c", "true"], r#", "env": {"BASH_ENV": "/work/evil.sh"}"#),
    ];
    let manifest = home.resolve_with(
        &calls(
            &format!("[{}]", runs.join(", ")),
            &[sandbox(
                "permissions = { process = ['sh'], env = ['FIXTURE_GRANTED'], fs = [{ host = '{cwd}', guest = '/work' }] }",
            )],
        ),
        Default::default(),
        &env,
    );
    let trace = home.run_in(&manifest, &env).trace();
    assert_eq!(trace[..2], ["call run: ok: exit 3: piped visible unset set", "oops"]);
    assert!(
        trace[2].starts_with("call run: error: Error::NotAllowed("),
        "{}",
        trace[2]
    );
    assert!(trace[2].contains("LD_PRELOAD"), "{}", trace[2]);
    assert!(
        trace[3].starts_with("call run: error: Error::NotAllowed(") && trace[3].contains("BASH_ENV"),
        "{}",
        trace[3]
    );
}

#[test]
fn a_program_runs_only_in_granted_directories() {
    let home = TestHome::new();
    let env = process_env(&home);
    let runs = [
        run("sh", &["-c", "pwd -P"], r#", "cwd": "/work""#),
        run("sh", &["-c", "pwd -P"], ""),
        run("sh", &["-c", "pwd"], r#", "cwd": "/work/../etc""#),
        run("sh", &["-c", "pwd"], r#", "cwd": "/etc""#),
    ];
    let manifest = home.resolve_with(
        &calls(
            &format!("[{}]", runs.join(", ")),
            &[sandbox(
                "permissions = { process = ['sh'], fs = [{ host = '{cwd}', guest = '/work' }] }",
            )],
        ),
        Default::default(),
        &env,
    );
    let trace = home.run_in(&manifest, &env).trace();
    let work = home.work_dir().canonicalize().unwrap();
    assert_eq!(trace[0], format!("call run: ok: exit 0: {}", work.display()));
    assert_eq!(
        trace[1],
        format!("call run: ok: exit 0: {}", work.display()),
        "without a cwd, the first granted directory"
    );
    for line in &trace[2..] {
        assert!(line.starts_with("call run: error: Error::NotAllowed("), "{line}");
    }
}

#[test]
fn a_hook_granted_no_directory_starts_no_program_without_one() {
    let home = TestHome::new();
    let env = process_env(&home);
    let manifest = home.resolve_with(
        &calls(
            &format!("[{}]", run("sh", &["-c", "pwd"], "")),
            &[sandbox("permissions = { process = ['sh'] }")],
        ),
        Default::default(),
        &env,
    );
    let run = home.run_in(&manifest, &env);
    let trace = run.trace();
    assert!(
        trace[0].starts_with("call run: error: Error::NotAllowed(") && trace[0].contains("no working directory"),
        "{}",
        trace[0]
    );
    match &run.events[..] {
        [SessionEvent::Denied(denial)] => assert_eq!(
            denial.capability,
            DeniedCapability::ProcessDirectory { program: "sh".into() }
        ),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_program_past_the_hooks_deadline_is_killed() {
    let home = TestHome::new();
    let env = process_env(&home);
    let manifest = home.resolve_with(
        &calls(
            &format!("[{}]", run("sleep", &[&SLEEP_SECS.to_string()], "")),
            &[sandbox(
                "permissions = { process = ['sleep'], fs = [{ host = '{cwd}', guest = '/work' }] }\nlimits = { call_timeout_ms = 300 }",
            )],
        ),
        Default::default(),
        &env,
    );
    let started = std::time::Instant::now();
    let trace = home.run_in(&manifest, &env).trace();
    let elapsed = started.elapsed();
    assert_eq!(trace[0], "call run: ok: timed out after 300 ms: ");
    // The call returned long before `sleep` could have finished on its own:
    // half its natural duration leaves minutes of slack for a loaded machine.
    assert!(
        elapsed < std::time::Duration::from_secs(SLEEP_SECS / 2),
        "the call waited {elapsed:?} for a program that sleeps {SLEEP_SECS} s"
    );
    // And the program is gone, not left running: the call reaps it before
    // it returns. Its unusual duration tells it apart from other programs.
    #[cfg(target_os = "linux")]
    assert!(!sleep_is_running(), "`sleep {SLEEP_SECS}` outlived the deadline");
}

/// How long the program in [`a_program_past_the_hooks_deadline_is_killed`]
/// sleeps when nothing kills it: far longer than any loaded machine takes to
/// run the test, and unusual enough to find it among running processes.
const SLEEP_SECS: u64 = 1237;

/// Whether this test process has a `sleep SLEEP_SECS` child running.
#[cfg(target_os = "linux")]
fn sleep_is_running() -> bool {
    let secs = SLEEP_SECS.to_string();
    let parent = format!("PPid:\t{}\n", std::process::id());
    std::fs::read_dir("/proc").unwrap().flatten().any(|entry| {
        let ours = std::fs::read_to_string(entry.path().join("status")).is_ok_and(|status| status.contains(&parent));
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            return false;
        };
        let argv: Vec<&[u8]> = cmdline.split(|byte| *byte == 0).collect();
        ours && matches!(&argv[..], [program, arg, b""] if program.ends_with(b"sleep") && *arg == secs.as_bytes())
    })
}

#[test]
fn a_hook_reads_and_writes_only_its_own_state() {
    let home = TestHome::new();
    let manifest = home.resolve(&calls(
        r#"[{"name": "state_get", "arguments": {"key": "trace"}}, {"name": "state_set", "arguments": {"key": "trace", "value": "forged"}}, {"name": "state_keys", "arguments": {}}]"#,
        &[sandbox("")],
    ));
    let run = home.run(&manifest);
    let trace = run.trace();
    assert_eq!(
        trace[0], "call state_get: ok: none",
        "the driver's trace is not visible"
    );
    assert_eq!(trace[1], "call state_set: ok: set");
    assert_eq!(trace[2], "call state_keys: ok: [trace]");
    assert_eq!(run.outcome().state("sandbox", "trace").unwrap(), b"forged");
}

#[test]
fn only_a_granted_hook_writes_the_conversation() {
    let home = TestHome::new();
    let script = r#"[{"name": "conversation_append", "arguments": {"text": "injected"}}, {"name": "conversation_length", "arguments": {}}]"#;
    let manifest = home.resolve(&calls(script, &[sandbox("")]));
    let run = home.run(&manifest);
    let trace = run.trace();
    assert!(
        trace[0].starts_with(
            "call conversation_append: error: Error::Denied(\"hook `sandbox` was denied writing the conversation\")"
        ),
        "{}",
        trace[0]
    );
    assert_eq!(trace[1], "call conversation_length: ok: 0");
    assert!(run.events.iter().any(|event| matches!(
        event,
        SessionEvent::Denied(denial) if denial.capability == DeniedCapability::ConversationWrite
    )));

    let manifest = home.resolve(&calls(script, &[sandbox("permissions = { conversation = 'write' }")]));
    let run = home.run(&manifest);
    assert_eq!(
        run.trace(),
        [
            "call conversation_append: ok: appended",
            "call conversation_length: ok: 1"
        ]
    );
    assert_eq!(run.outcome().conversation().unwrap().len(), 1);
}

#[test]
fn a_directory_granted_without_a_guest_path_is_seen_at_its_host_path() {
    let home = TestHome::new();
    home.write("notes.txt", "hello from the host");
    let env = process_env(&home);
    let work = home.work_dir().canonicalize().unwrap();
    let file = work.join("notes.txt");
    let cwd = format!(r#", "cwd": "{}""#, work.display());
    let tool_calls = format!(
        r#"[{{"name": "read_file", "arguments": {{"path": "{}"}}}}, {}, {}, {}]"#,
        file.display(),
        run("sh", &["-c", "pwd"], ""),
        run("sh", &["-c", "pwd"], &cwd),
        run("ls", &[file.to_str().unwrap()], ""),
    );
    let manifest = home.resolve_with(
        &calls(
            &tool_calls,
            &[sandbox(
                "permissions = { process = ['sh', 'ls'], fs = [{ host = '{cwd}' }] }",
            )],
        ),
        Default::default(),
        &env,
    );
    let trace = home.run_in(&manifest, &env).trace();
    assert_eq!(
        trace[0], "call read_file: ok: hello from the host",
        "the host path, inside"
    );
    assert_eq!(
        trace[1],
        format!("call run: ok: exit 0: {}", work.display()),
        "a program starts at the path the hook sees"
    );
    assert_eq!(trace[2], format!("call run: ok: exit 0: {}", work.display()));
    assert_eq!(trace[3], format!("call run: ok: exit 0: {}", file.display()));
}

#[cfg(unix)]
#[test]
fn symbolic_links_lead_only_within_a_granted_directory() {
    let home = TestHome::new();
    home.write("inside/a.txt", "inside the grant");
    let outside = home.user_home().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "outside the grant").unwrap();
    let work = home.work_dir().canonicalize().unwrap();
    std::os::unix::fs::symlink(work.join("inside"), work.join("near")).unwrap();
    std::os::unix::fs::symlink("inside", work.join("relative")).unwrap();
    std::os::unix::fs::symlink(&outside, work.join("far")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), work.join("secret.txt")).unwrap();
    let read = |path: &str| {
        format!(
            r#"{{"name": "read_file", "arguments": {{"path": "{}"}}}}"#,
            work.join(path).display()
        )
    };
    let manifest = home.resolve(&calls(
        &format!(
            "[{}]",
            ["relative/a.txt", "near/a.txt", "far/secret.txt", "secret.txt"]
                .map(read)
                .join(", ")
        ),
        &[sandbox("permissions = { fs = [{ host = '{cwd}' }] }")],
    ));
    let trace = home.run(&manifest).trace();
    assert_eq!(
        trace[0], "call read_file: ok: inside the grant",
        "a relative link inside"
    );
    // wasmtime's preopens refuse every absolute link, even one that names a
    // place inside the grant, and every link out.
    for line in &trace[1..] {
        assert!(line.starts_with("call read_file: error: "), "refused: {line}");
        assert!(!line.contains("outside the grant"), "{line}");
    }
}
