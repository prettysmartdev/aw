//! The default agent's tool calls as the user sees them, in-process against
//! a fake Anthropic API and a scripted terminal: the approval question
//! shows every argument, escaped and cut to size; each call has a line
//! from the moment it starts, which ends with a mark and its time; calls
//! running at once keep their own lines; without a terminal a call is two
//! plain lines; and Ctrl-C leaves no line running.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, Instant};

use aw_test::{FakeAnthropic, Key, MANIFEST_HEADER, Reply, Run, ScriptedTerminal, TestHome, component, fixture};
use serde_json::json;

macro_rules! snapshot {
    ($name:expr, $text:expr) => {
        insta::with_settings!({
            filters => vec![
                (r"\d+m \d+s|\d+\.\ds", "[TIME]"),
                (r"(/[^\s\x22]*)?/\.tmp[A-Za-z0-9]+", "[TMP]"),
            ],
        }, {
            insta::assert_snapshot!($name, $text);
        });
    };
}

fn model_hook(fake: &FakeAnthropic) -> String {
    format!(
        r#"
[[hook]]
name = "anthropic"
kind = "model"
path = '{}'
config = {{ model = "claude-opus-5-5", api_key = {{ env = "ANTHROPIC_API_KEY" }}, base_url = "{}" }}
permissions = {{ http = ["{}"], schemes = ["http"] }}
"#,
        component("aw-model-anthropic").display(),
        fake.url(),
        fake.address()
    )
}

/// The file tools, a `shell` tool, an `echo` program tool, and the fixture
/// tool `probe`, which waits `ms` milliseconds and fails with `fail` when
/// its arguments say so.
fn tool_hooks() -> String {
    let shell = component("aw-tools-shell");
    format!(
        r#"
[[hook]]
name = "fs"
kind = "tools"
path = '{fs}'
permissions = {{ fs = [{{ host = "{{cwd}}", mode = "rw" }}] }}

[[hook]]
name = "shell"
kind = "tools"
path = '{shell}'
permissions = {{ process = ["sh"], fs = [{{ host = "{{cwd}}", mode = "rw" }}] }}

[[hook]]
name = "echo"
kind = "tools"
path = '{shell}'
config = {{ program = ["echo"] }}
permissions = {{ process = ["echo"], fs = [{{ host = "{{cwd}}", mode = "rw" }}] }}

[[hook]]
name = "probe"
kind = "tools"
path = '{probe}'
config = {{ tool = "probe", result = "done" }}
"#,
        fs = component("aw-tools-fs").display(),
        shell = shell.display(),
        probe = fixture("tools").display(),
    )
}

/// The default gate, allowing `probe` without asking.
fn allow_probe() -> String {
    format!(
        "\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\npath = '{}'\nconfig = {{ allow = [\"probe\"] }}\n",
        component("aw-gate-ask").display()
    )
}

/// The fixture driver in place of the default one, running a step's tool
/// calls all at once.
fn parallel_driver() -> String {
    format!(
        "\n[[hook]]\nname = \"driver\"\nreplace = true\nkind = \"driver\"\npath = '{}'\nconfig = {{ parallel = \"true\" }}\n",
        fixture("driver").display()
    )
}

/// aw's default hooks with the Anthropic model, the tools of
/// [`tool_hooks`] and `extra`.
fn agent(home: &TestHome, fake: &FakeAnthropic, extra: &str, terminal: &ScriptedTerminal) -> Run {
    let manifest = format!(
        "{}{extra}{}{}",
        MANIFEST_HEADER.replace("defaults = false\n", ""),
        model_hook(fake),
        tool_hooks()
    );
    let env = home.env().with_var("ANTHROPIC_API_KEY", "sk-test");
    let manifest = home.resolve_with_builtin(&manifest, &env);
    home.run_on(&manifest, &env, terminal)
}

/// The block of `screen` that starts with the line starting `head`, up to
/// and including the next line of choices.
fn question<'a>(screen: &'a str, head: &str) -> &'a str {
    let start = screen
        .find(&format!("\n{head}"))
        .map(|at| at + 1)
        .unwrap_or_else(|| panic!("no {head:?} in\n{screen}"));
    let rest = &screen[start..];
    let end = rest
        .find("[y] yes")
        .and_then(|at| rest[at..].find('\n').map(|nl| at + nl));
    &rest[..end.unwrap_or(rest.len())]
}

#[test]
fn the_question_lists_every_argument_for_plain_program_and_shell_tools() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("write_file", json!({"path": "a.txt", "content": "hi"})),
        Reply::tool_use("echo", json!({"args": ["hello world", "--flag", "it's"]})),
        Reply::tool_use("shell", json!({"command": "ls -la | wc -l"})),
        Reply::tool_use("list_dir", json!({})),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go"])
        .keys([Key::Char('n'), Key::Char('n'), Key::Char('n'), Key::Char('n')])
        .color(false);
    agent(&home, &fake, "", &terminal).outcome();
    let screen = terminal.screen();
    assert_eq!(
        question(&screen, "? Allow write_file?"),
        "? Allow write_file?\n    content = \"hi\"\n    path = \"a.txt\"\n  [y] yes  [n] no  [a] always, every write_file call this session no"
    );
    assert_eq!(
        question(&screen, "? Allow echo?"),
        "? Allow echo?\n    echo 'hello world' --flag 'it'\\''s'\n  [y] yes  [n] no  [a] always, every echo call this session no"
    );
    assert_eq!(
        question(&screen, "? Allow shell?"),
        "? Allow shell?\n    ls -la | wc -l\n  [y] yes  [n] no  [a] always, every shell call this session no"
    );
    // No arguments: the name alone, in the question (whose choices stay on
    // its line, as for any question without arguments) and on the line.
    assert_eq!(
        question(&screen, "? Allow list_dir?"),
        "? Allow list_dir?  [y] yes  [n] no  [a] always, every list_dir call this session no"
    );
    assert!(screen.contains("\n✗ list_dir  refused: the user said no\n"), "{screen}");
    assert!(
        screen.contains("\n✗ shell ls -la | wc -l  refused: the user said no\n"),
        "{screen}"
    );
    assert!(!home.work_dir().join("a.txt").exists());
    snapshot!("tool_calls_questions_screen", screen);
}

#[test]
fn a_long_value_is_cut_and_marked_and_the_whole_value_is_one_key_away() {
    let home = TestHome::new();
    let content: String = (1..=200).map(|n| format!("line {n}\n")).collect();
    let fake = FakeAnthropic::start([
        Reply::tool_use("write_file", json!({"path": "long.txt", "content": content})),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go"])
        .keys([Key::Char('e'), Key::Char('n')])
        .color(false);
    agent(&home, &fake, "", &terminal).outcome();
    let screen = terminal.screen();
    let asked = question(&screen, "? Allow write_file?");
    assert!(asked.contains("    path = \"long.txt\"\n"), "{asked}");
    assert!(asked.contains("…\" (1.6 KB, truncated)\n"), "{asked}");
    assert!(asked.contains("[e] show all"), "{asked}");
    assert!(!asked.contains("line 200"), "{asked}");
    // `e` shows every line, then asks again, without `e`.
    let expanded = &screen[screen.find("[e] show all").unwrap()..];
    assert!(expanded.contains("    content = 1.6 KB, 201 lines:\n"), "{expanded}");
    for n in [1, 100, 200] {
        assert!(expanded.contains(&format!("    | line {n}\n")), "line {n}: {expanded}");
    }
    let again = &expanded[expanded.find("| line 200").unwrap()..];
    assert!(
        again.contains("[y] yes  [n] no  [a] always, every write_file call this session no"),
        "{again}"
    );
    assert!(!again.contains("[e]"), "{again}");
    // The tool line shows the value cut, and the model's call is whole.
    assert!(
        screen.contains("(1.6 KB, truncated), path = \"long.txt\"  refused: the user said no"),
        "{screen}"
    );
    let sent = &fake.requests()[1].body["messages"][1]["content"][0]["input"]["content"];
    assert_eq!(sent.as_str(), Some(content.as_str()));
}

#[test]
fn control_characters_and_escape_sequences_are_escaped_in_the_question_and_the_line() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use(
            "probe",
            json!({"note": "\u{1b}[31mred\u{1b}[0m\u{7}\r\n\u{1b}]0;title\u{7}", "\u{1b}[2Jkey": "x"}),
        ),
        Reply::tool_use("write_file", json!({"path": "\u{1b}[2Jx.txt", "content": "a\u{202e}b"})),
        Reply::fixture("done"),
    ]);
    // `probe` is allowed without asking; the write is asked about.
    let terminal = ScriptedTerminal::chat(["go"]).keys([Key::Char('n')]).color(false);
    agent(&home, &fake, &allow_probe(), &terminal).outcome();
    let screen = terminal.screen();
    assert!(!screen.contains("sk-test"));
    assert!(
        !screen.contains(['\u{1b}', '\u{7}', '\u{202e}', '⎋']),
        "nothing from the model reaches the terminal raw:\n{screen:?}"
    );
    assert!(
        screen.contains(r#"✓ probe "\e[2Jkey" = "x", note = "\e[31mred\e[0m\x07\r\n\e]0;title\x07"  "#),
        "{screen}"
    );
    let asked = question(&screen, "? Allow write_file?");
    assert!(asked.contains(r#"    path = "\e[2Jx.txt""#), "{asked}");
    assert!(asked.contains(r#"    content = "a\u{202e}b""#), "{asked}");
}

#[test]
fn a_line_shows_while_the_call_runs_and_ends_with_a_mark_and_its_time() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("probe", json!({"ms": 400})),
        Reply::tool_use("probe", json!({"ms": 300, "fail": "boom\nsecond line"})),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go"]).color(false);
    agent(&home, &fake, &allow_probe(), &terminal).outcome();
    let screen = terminal.screen();
    // While each call ran, its line was live, with a spinner and its time.
    let live: Vec<String> = terminal
        .live_history()
        .into_iter()
        .filter(|(hook, _)| hook == "ui")
        .flat_map(|(_, lines)| lines)
        .collect();
    assert!(
        live.iter().any(|line| line.ends_with(" probe ms = 400  0s")),
        "{live:?}"
    );
    assert!(live.iter().any(|line| line.contains(" probe fail = ")), "{live:?}");
    assert!(
        terminal.live_now().is_empty(),
        "no line is left live: {:?}",
        terminal.live_now()
    );
    // Each ended in place of its live line: a mark first, its time last.
    let done = regex(r"\n✓ probe ms = 400  0\.[4-9]s\n");
    assert!(done.is_match(&screen), "{screen}");
    let failed = regex(r#"\n✗ probe fail = "boom\\nsecond line", ms = 300  0\.[3-9]s\n +boom\n +second line\n"#);
    assert!(failed.is_match(&screen), "{screen}");
}

#[test]
fn calls_running_at_once_keep_their_own_lines_and_end_independently() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_uses([("probe", json!({"ms": 1500})), ("probe", json!({"ms": 200}))]),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go"]).color(false);
    let extra = format!("{}{}", parallel_driver(), allow_probe());
    agent(&home, &fake, &extra, &terminal).outcome();
    let screen = terminal.screen();
    let live: Vec<Vec<String>> = terminal
        .live_history()
        .into_iter()
        .filter(|(hook, _)| hook == "ui")
        .map(|(_, lines)| lines)
        .collect();
    let slow = |line: &String| line.contains(" probe ms = 1500  ");
    let fast = |line: &String| line.contains(" probe ms = 200  ");
    // Both were live at once, each on its own line.
    let both = live
        .iter()
        .position(|lines| lines.len() == 2 && lines.iter().any(slow) && lines.iter().any(fast))
        .unwrap_or_else(|| panic!("never both live: {live:?}"));
    // The fast one ended on its own: the slow one kept its line and its
    // spinner turning after that.
    let after: Vec<&Vec<String>> = live[both..]
        .iter()
        .filter(|lines| lines.len() == 1 && slow(&lines[0]))
        .collect();
    assert!(after.len() >= 2, "the slow call's line kept going alone: {live:?}");
    let frames: std::collections::BTreeSet<&str> = after.iter().map(|lines| lines[0].as_str()).collect();
    assert!(frames.len() >= 2, "its spinner turned: {frames:?}");
    // The fast call's final line comes first, each with its own time.
    let fast_end = screen
        .find("✓ probe ms = 200  0.")
        .unwrap_or_else(|| panic!("{screen}"));
    let slow_end = screen
        .find("✓ probe ms = 1500  1.")
        .unwrap_or_else(|| panic!("{screen}"));
    assert!(fast_end < slow_end, "{screen}");
    assert!(terminal.live_now().is_empty());
}

#[test]
fn without_a_terminal_a_call_is_a_start_line_and_an_end_line_with_no_escapes() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([
        Reply::tool_use("probe", json!({"ms": 100})),
        Reply::tool_use("probe", json!({"fail": "boom"})),
        Reply::fixture("done"),
    ]);
    let terminal = ScriptedTerminal::chat(["go"]).piped_status().piped_output();
    agent(&home, &fake, &allow_probe(), &terminal).outcome();
    let screen = terminal.screen();
    assert!(!screen.contains(['\u{1b}', '⎋', '\r']), "{screen:?}");
    assert!(terminal.live_history().is_empty(), "{:?}", terminal.live_history());
    let start = screen
        .find("probe ms = 100: started\n")
        .unwrap_or_else(|| panic!("{screen}"));
    let end = regex(r"probe ms = 100: ok \(0\.\ds\)\n");
    let ended = end.find(&screen).unwrap_or_else(|| panic!("{screen}"));
    assert!(start < ended.start(), "{screen}");
    assert!(screen.contains("probe fail = \"boom\": started\n"), "{screen}");
    assert!(
        regex(r#"probe fail = "boom": failed \(0\.\ds\)\n +boom\n"#).is_match(&screen),
        "{screen}"
    );
}

#[test]
fn ctrl_c_ends_a_running_call_as_interrupted_and_leaves_no_line_live() {
    let home = TestHome::new();
    let fake = FakeAnthropic::start([Reply::tool_use("probe", json!({"ms": 5000})), Reply::fixture("done")]);
    let terminal = ScriptedTerminal::chat(["go"]).color(false);
    let pressed = {
        let terminal = terminal.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(60);
            while terminal.live_now().is_empty() {
                assert!(Instant::now() < deadline, "the call never showed a live line");
                std::thread::sleep(Duration::from_millis(10));
            }
            terminal.interrupt();
            Instant::now()
        })
    };
    agent(&home, &fake, &allow_probe(), &terminal).outcome();
    let pressed = pressed.join().unwrap();
    assert!(
        pressed.elapsed() < Duration::from_secs(4),
        "the turn did not wait for the call"
    );
    let screen = terminal.screen();
    assert!(
        regex(r"\n✗ probe ms = 5000  interrupted · \d\.\ds\n").is_match(&screen),
        "{screen}"
    );
    assert!(terminal.live_now().is_empty(), "{:?}", terminal.live_now());
    let last = terminal.live_history().into_iter().rev().find(|(hook, _)| hook == "ui");
    assert_eq!(
        last.map(|(_, lines)| lines),
        Some(Vec::new()),
        "the last thing shown live is nothing"
    );
    assert_eq!(fake.requests().len(), 1, "the turn ends without asking the model again");
}

fn regex(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).unwrap()
}
