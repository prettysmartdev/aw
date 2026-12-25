//! End-to-end tests of hook config checked against the shape its component
//! declares, at every depth: `aw check` and `aw inspect` on fixture
//! manifests, each nested error's code, exit class, location and fix,
//! references listed by their full paths, values from flags kept literal,
//! and a secret's value never shown, logged or stored.

#![allow(clippy::unwrap_used, clippy::panic)]

#[macro_use]
mod common;

use std::path::Path;

use aw_test::{FakeWeb, MANIFEST_HEADER, Page, TestHome, component, hook};
use common::{aw, aw_untrusted, transcript};

/// The secret every test gives its manifest's variables; it must never
/// appear in anything aw shows, logs or writes.
const SECRET: &str = "ghp_7f3a9c0e5b";

/// A small agent of fixtures, which `aw check` accepts, and `extra`.
fn agent(extra: &str) -> String {
    format!(
        "{MANIFEST_HEADER}{}{extra}",
        [
            hook("driver", "driver", "driver", ""),
            hook("input", "input", "input", ""),
            hook("model", "model", "model", ""),
            hook("output", "output", "output", ""),
        ]
        .concat()
    )
}

/// A `[[hook]]` entry for the default component `component_name`, with
/// `extra` TOML lines inside it.
fn entry(name: &str, kind: &str, component_name: &str, extra: &str) -> String {
    format!(
        "\n[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = '{}'\n{extra}\n",
        component(component_name).display()
    )
}

/// Every file under `dir` that holds `needle`.
fn files_holding(dir: &Path, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path)
                && bytes.windows(needle.len()).any(|window| window == needle.as_bytes())
            {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

#[test]
fn check_lists_every_reference_by_its_path_and_never_a_value() {
    let home = TestHome::new();
    let fetch = entry(
        "fetch",
        "tools",
        "aw-tools-fetch",
        r#"config = { user_agent = "aw-test", headers = { "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {}" }, Accept = "application/json" }, "uploads.example.com" = { "X-Key" = { env = "UPLOAD_KEY" } } } }"#,
    );
    let mcp = entry(
        "mcp",
        "tools",
        "aw-mcp",
        r#"config = { mcpServers = { docs = { url = "http://127.0.0.1:9/mcp", headers = { Authorization = { env = "MCP_TOKEN", format = "Bearer {}" } } }, local = { command = "server", args = ["--key", { env = "MCP_TOKEN" }] } } }"#,
    );
    home.write("aw.toml", &agent(&format!("{fetch}{mcp}")));
    let run = |args: &[&str]| {
        transcript(
            &home,
            aw(&home)
                .args(args)
                .env("GH_TOKEN", SECRET)
                .env("UPLOAD_KEY", SECRET)
                .env("MCP_TOKEN", SECRET),
        )
    };
    let text = run(&["check"]);
    assert!(!text.contains(SECRET), "{text}");
    snapshot!("check_references", stdout_of(&text));

    let json = run(&["check", "--json"]);
    assert!(!json.contains(SECRET), "{json}");
    let stdout = json
        .split("--- stdout\n")
        .nth(1)
        .unwrap()
        .split("--- stderr")
        .next()
        .unwrap();
    let checked: serde_json::Value = serde_json::from_str(stdout).unwrap();
    let references = |name: &str| {
        checked["hooks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hook| hook["name"] == name)
            .unwrap_or_else(|| panic!("no hook {name}: {checked}"))["references"]
            .clone()
    };
    assert_eq!(
        references("fetch"),
        serde_json::json!([
            "config headers.\"api.github.com\".Authorization reads $GH_TOKEN",
            "config headers.\"uploads.example.com\".X-Key reads $UPLOAD_KEY",
        ])
    );
    assert_eq!(
        references("mcp"),
        serde_json::json!([
            "config mcpServers.docs.headers.Authorization reads $MCP_TOKEN",
            "config mcpServers.local.args[1] reads $MCP_TOKEN",
        ])
    );
    assert_eq!(references("driver"), serde_json::json!([]));
}

/// One `aw check` of the agent with `hook` added, the variables set.
///
/// Each check compiles its components into the shared cache rather than a
/// fresh home's, so a test of many checks compiles them once.
fn checked(name: &str, hook: &str) {
    let home = TestHome::new();
    home.write("aw.toml", &agent(hook));
    let text = transcript(
        &home,
        aw(&home)
            .arg("check")
            .env("GH_TOKEN", SECRET)
            .env("OTHER", SECRET)
            .env("AW_CACHE_DIR", aw_test::shared_cache_dir()),
    );
    assert!(text.starts_with("exit: 2\n"), "{name}: usage errors exit 2:\n{text}");
    assert!(!text.contains(SECRET), "{name}: {text}");
    snapshot!(name, report(&text));
}

/// The work item's manifest: `prefix` reads like an option of the
/// reference, and was once passed to the component as a literal table. It
/// is refused, pointing at `prefix`, by `aw check` and by `aw run`, before
/// anything starts.
#[test]
fn the_work_items_manifest_is_refused_at_the_unknown_key() {
    let fetch = entry(
        "fetch",
        "tools",
        "aw-tools-fetch",
        "\n[hook.config.headers.\"api.github.com\"]\nAuthorization = { env = \"GH_TOKEN\", prefix = \"Bearer \" }",
    );
    checked("prefix_check", &fetch);

    let home = TestHome::new();
    home.write("aw.toml", &agent(&fetch));
    let text = transcript(&home, aw(&home).args(["run", "-p", "hi"]).env("GH_TOKEN", SECRET));
    assert!(text.starts_with("exit: 2\n"), "{text}");
    assert!(text.contains("error[AW0149]: hook `fetch`'s config `headers.\"api.github.com\".Authorization` is not a valid secret reference: it has the unknown key `prefix`"), "{text}");
    assert!(!text.contains(SECRET), "{text}");
    assert!(!home.aw_home().join("state/sessions").exists(), "no session started");
}

#[test]
fn nested_errors_have_their_own_codes_locations_and_fixes() {
    let fetch = |config: &str| entry("fetch", "tools", "aw-tools-fetch", config);
    let usage = |config: &str| {
        entry(
            "usage",
            "output",
            "aw-status-usage",
            &format!("{config}\npermissions = {{ status = 1 }}"),
        )
    };
    // AW0147: a typo in a key of a closed nested table.
    checked(
        "nested_unknown_key",
        &usage(r#"config = { prices = { "my-model" = { input = 3.0, outptu = 15.0 } } }"#),
    );
    // AW0148: a nested required key missing, a list item not one of the
    // values it takes, a map value of the wrong type.
    checked(
        "nested_missing_key",
        &usage(r#"config = { prices = { "my-model" = { input = 3.0 } } }"#),
    );
    checked(
        "nested_not_one_of",
        &usage(r#"config = { fields = ["tokens", "price"] }"#),
    );
    checked(
        "nested_wrong_type",
        &fetch(r#"config = { headers = { "api.github.com" = { Authorization = 1 } } }"#),
    );
    // AW0146 stays the top-level code.
    checked("top_level_wrong_type", &fetch(r#"config = { headers = "Bearer x" }"#));
    // AW0150: a reference where the component takes none, at the top and
    // nested.
    checked(
        "reference_not_taken",
        &fetch(r#"config = { user_agent = { env = "GH_TOKEN" } }"#),
    );
    checked(
        "nested_reference_not_taken",
        &usage(r#"config = { prices = { "my-model" = { input = { env = "OTHER" }, output = 1.0 } } }"#),
    );
    // AW0151: an invalid format.
    checked(
        "invalid_format",
        &fetch(
            r#"config = { headers = { "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {token}" } } } }"#,
        ),
    );
    // AW0149: `Env` is not `env`.
    checked(
        "not_a_reference",
        &fetch(r#"config = { headers = { "api.github.com" = { Authorization = { Env = "GH_TOKEN" } } } }"#),
    );
}

/// `format` is checked before the variable is read: an unset variable with
/// a bad format reports the format.
#[test]
fn format_is_checked_before_the_variable_is_read() {
    let home = TestHome::new();
    home.write(
        "aw.toml",
        &agent(&entry(
            "fetch",
            "tools",
            "aw-tools-fetch",
            r#"config = { headers = { "api.github.com" = { Authorization = { env = "UNSET_TOKEN", format = "Bearer" } } } }"#,
        )),
    );
    let text = transcript(&home, aw(&home).arg("check"));
    assert!(text.starts_with("exit: 2\n"), "{text}");
    assert!(
        text.contains("error[AW0151]: hook `fetch`'s config `headers.\"api.github.com\".Authorization` has an invalid format: it has no {}"),
        "{text}"
    );
}

#[test]
fn inspect_shows_nested_types_secret_positions_and_examples() {
    let home = TestHome::new();
    let fetch = component("aw-tools-fetch");
    snapshot!(
        "inspect_fetch",
        config_section(&transcript(&home, aw(&home).args(["inspect", fetch.to_str().unwrap()])))
    );
    let usage = component("aw-status-usage");
    snapshot!(
        "inspect_usage",
        config_section(&transcript(&home, aw(&home).args(["inspect", usage.to_str().unwrap()])))
    );
    let output = aw(&home)
        .args(["inspect", "--json", fetch.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let headers = info["config"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["key"] == "headers")
        .unwrap_or_else(|| panic!("{info}"));
    assert_eq!(
        headers["secret_positions"],
        serde_json::json!(["headers.*.*"]),
        "{headers}"
    );
    let anthropic = aw(&home)
        .args(["inspect", "--json", component("aw-model-anthropic").to_str().unwrap()])
        .output()
        .unwrap();
    let info: serde_json::Value = serde_json::from_slice(&anthropic.stdout).unwrap();
    let api_key = info["config"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["key"] == "api_key")
        .unwrap();
    assert_eq!(api_key["secret_positions"], serde_json::json!(["api_key"]), "{api_key}");
}

#[test]
fn inspect_says_why_a_components_tools_could_not_be_listed() {
    let home = TestHome::new();
    let needy = with_metadata(
        &aw_test::fixture("tools"),
        r#"{"aw":1,"config":[{"key":"layout","doc":"How to lay out.","type":"string","required":true}]}"#,
    );
    std::fs::write(home.work_dir().join("needy.wasm"), needy).unwrap();
    const WARNING: &str = "warning: could not list needy.wasm's tools: hook `hook` needs config `layout`\n";
    let text = transcript(&home, aw(&home).args(["inspect", "needy.wasm"]));
    assert!(text.starts_with("exit: 0\n"), "{text}");
    assert!(text.ends_with(&format!("--- stderr\n{WARNING}")), "{text}");
    assert!(!text.contains("\n  tools\n"), "{text}");

    let inspect = |component: &std::path::Path| {
        let output = aw(&home)
            .args(["inspect", "--json", component.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        (report["tools"].clone(), String::from_utf8(output.stderr).unwrap())
    };
    assert_eq!(
        inspect("needy.wasm".as_ref()),
        (serde_json::Value::Null, WARNING.to_string())
    );
    // One that lists none, and one that is no tools hook, have none.
    for component in [aw_test::fixture("tools"), aw_test::fixture("gate")] {
        assert_eq!(inspect(&component), (serde_json::json!([]), String::new()));
    }
}

/// A component built before config declarations were structured declares
/// its structured keys `json`: it still loads, the key takes any value,
/// and, since it does not say it takes secrets, a reference there is
/// refused rather than passed on as the literal text of its name.
#[test]
fn an_older_json_key_takes_any_value_but_no_reference() {
    let home = TestHome::new();
    let legacy = home.work_dir().join("legacy.wasm");
    std::fs::write(
        &legacy,
        with_metadata(
            &aw_test::fixture("tools"),
            r#"{"aw":1,"config":[{"key":"layout","doc":"How to lay out, as JSON.","type":"json"}]}"#,
        ),
    )
    .unwrap();
    let legacy_hook =
        |config: &str| format!("\n[[hook]]\nname = \"legacy\"\nkind = \"tools\"\npath = 'legacy.wasm'\n{config}\n");
    home.write(
        "aw.toml",
        &agent(&legacy_hook(
            r#"config = { layout = { rows = [1, { span = "two" }], names = { a = true } } }"#,
        )),
    );
    let text = transcript(&home, aw(&home).arg("check"));
    assert!(text.starts_with("exit: 0\n"), "{text}");
    let inspected = transcript(&home, aw(&home).args(["inspect", "legacy.wasm"]));
    assert!(inspected.contains("layout"), "{inspected}");
    assert!(inspected.contains("any value"), "{inspected}");

    home.write(
        "aw.toml",
        &agent(&legacy_hook(
            r#"config = { layout = { token = { env = "GH_TOKEN" } } }"#,
        )),
    );
    let text = transcript(&home, aw(&home).arg("check").env("GH_TOKEN", SECRET));
    assert!(text.starts_with("exit: 2\n"), "{text}");
    assert!(
        text.contains(
            "error[AW0150]: hook `legacy`'s config `layout.token` reads $GH_TOKEN, and `layout.token` takes no secret"
        ),
        "{text}"
    );
    assert!(
        text.contains("the hook's component takes no secrets in its config"),
        "{text}"
    );
    assert!(!text.contains(SECRET), "{text}");
}

/// `fixture` with one more `aw:metadata` custom section, as an older SDK
/// wrote it.
fn with_metadata(fixture: &Path, metadata: &str) -> Vec<u8> {
    let leb128 = |mut n: usize| {
        let mut out = Vec::new();
        loop {
            let byte = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    };
    let mut bytes = std::fs::read(fixture).unwrap();
    let name = b"aw:metadata";
    let mut body = leb128(name.len());
    body.extend_from_slice(name);
    body.extend_from_slice(metadata.as_bytes());
    bytes.push(0);
    bytes.extend(leb128(body.len()));
    bytes.extend(body);
    bytes
}

/// Rule 21: a flag's value is a literal. One that reads like a reference,
/// a `format` table included, in TOML or JSON, is refused before anything
/// starts, so a flag never moves a secret into a hook.
#[test]
fn a_flag_value_that_reads_like_a_reference_is_refused() {
    let home = TestHome::new();
    let model = entry(
        "llm",
        "model",
        "aw-model-anthropic",
        r#"config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" }, base_url = "http://127.0.0.1:9" }
permissions = { http = ["127.0.0.1:9"], schemes = ["http"] }"#,
    );
    home.write(
        "aw.toml",
        &format!(
            "{MANIFEST_HEADER}{}{}{}{model}",
            hook("driver", "driver", "driver", ""),
            hook("input", "input", "input", ""),
            hook("output", "output", "output", ""),
        ),
    );
    for value in [
        r#"{ env = "ANTHROPIC_API_KEY", format = "Bearer {}" }"#,
        r#"{"env": "ANTHROPIC_API_KEY", "format": "{}"}"#,
        r#"{ env = "ANTHROPIC_API_KEY" }"#,
    ] {
        let text = transcript(
            &home,
            aw(&home)
                .args(["run", "--model", value, "-p", "hi"])
                .env("ANTHROPIC_API_KEY", SECRET),
        );
        assert!(text.starts_with("exit: 2\n"), "{value}: {text}");
        assert!(
            text.contains(
                "error[AW0139]: setting `llm.model` takes a literal value, not a reference such as `{ env = \"NAME\" }`"
            ),
            "{value}: {text}"
        );
        assert!(!text.contains(SECRET), "{value}: {text}");
    }
    let text = transcript(
        &home,
        aw(&home)
            .args([
                "run",
                "--model",
                r#"{ env = "ANTHROPIC_API_KEY", format = "{}" }"#,
                "-p",
                "hi",
            ])
            .env("ANTHROPIC_API_KEY", SECRET),
    );
    snapshot!("flag_format_table", report(&text));
}

/// Rule 4: a secret's value goes only to the component, formatted, and to
/// the host it is configured for; it never shows in what aw prints, its
/// logs, its session state or any file it writes, even at the most
/// detailed log level.
#[test]
fn a_secret_value_never_reaches_output_logs_or_files() {
    let home = TestHome::new();
    let web = FakeWeb::start([("/page", Page::ok("text/plain", "fetched"))]);
    let calls = format!(
        r#"[{{"name": "fetch", "arguments": {{"url": "{}"}}}}]"#,
        web.url("/page")
    );
    let manifest = format!(
        "{}{}{}",
        MANIFEST_HEADER.replace(
            "defaults = false\n",
            "defaults = false\nlog = { level = \"trace\", stderr = \"trace\" }\n"
        ),
        hook(
            "driver",
            "driver",
            "driver",
            &format!("config = {{ tool_calls = '{calls}' }}")
        ),
        hook("gate", "gate", "gate", "config = { decision = 'allow' }"),
    ) + &entry(
        "fetch",
        "tools",
        "aw-tools-fetch",
        &format!(
            r#"config = {{ headers = {{ "http://{}" = {{ Authorization = {{ env = "FETCH_TOKEN", format = "Bearer {{}}" }} }} }} }}
permissions = {{ http = ["{}"], schemes = ["http"] }}"#,
            web.address(),
            web.address()
        ),
    );
    home.write("aw.toml", &manifest);
    let text = transcript(&home, aw(&home).args(["run", "-p", "go"]).env("FETCH_TOKEN", SECRET));
    assert!(text.starts_with("exit: 0\n"), "{text}");
    let requests = web.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {SECRET}").as_str())
    );
    assert!(!text.contains(SECRET), "printed: {text}");
    // The session was logged at the most detailed level, the fetch
    // included, so the search below looks where a leak would be.
    let logged = files_holding(&home.aw_home(), &web.url("/page"));
    assert!(!logged.is_empty(), "no log names the fetched URL");
    assert_eq!(
        files_holding(home.root(), SECRET),
        Vec::<String>::new(),
        "written to a file"
    );
}

/// The exit line and the error report of a transcript, without the
/// progress lines before it, whose order depends on compiling.
fn report(text: &str) -> String {
    let exit = text.lines().next().unwrap_or_default();
    let at = text.find("error[").unwrap_or_else(|| panic!("no error in:\n{text}"));
    format!("{exit}\n{}", &text[at..])
}

/// The stdout of a transcript.
fn stdout_of(text: &str) -> String {
    let exit = text.lines().next().unwrap_or_default();
    let stdout = text
        .split("--- stdout\n")
        .nth(1)
        .unwrap()
        .split("--- stderr")
        .next()
        .unwrap();
    format!("{exit}\n{stdout}")
}

/// The `config` section of `aw inspect`'s text, up to `imports`.
fn config_section(text: &str) -> String {
    assert!(text.starts_with("exit: 0\n"), "{text}");
    let start = text
        .find("\n  config\n")
        .unwrap_or_else(|| panic!("no config in:\n{text}"));
    let end = text[start..]
        .find("\n  imports\n")
        .map_or(text.len(), |end| start + end);
    text[start + 1..end].to_string()
}

/// The JSON `aw args` prints.
fn json_of(home: &TestHome, args: &[&str]) -> serde_json::Value {
    let output = aw(home).args(args).env("ANTHROPIC_API_KEY", SECRET).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains(SECRET), "{stdout}");
    serde_json::from_str(&stdout).unwrap()
}

/// The entry of `list` whose `field` is `name`.
#[track_caller]
fn named<'a>(list: &'a serde_json::Value, field: &str, name: &str) -> &'a serde_json::Value {
    let found = list.as_array().unwrap().iter().find(|entry| entry[field] == name);
    found.unwrap_or_else(|| panic!("no {name} in {list}"))
}

#[test]
fn check_json_gives_each_hook_field_by_field() {
    let home = TestHome::new();
    let anthropic = entry(
        "anthropic",
        "model",
        "aw-model-anthropic",
        r#"config = { model = "m-1", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }, { host = "{add-dir}" }], http = ["*:443"], env = ["LANG"] }"#,
    );
    let fetch = entry("fetch", "tools", "aw-tools-fetch", r#"stack = "web""#);
    let guarded = with_metadata(
        &aw_test::fixture("tools"),
        r#"{"aw":1,"settings":[{"key":"token","doc":"T.","type":"string","secret":true}]}"#,
    );
    std::fs::write(home.work_dir().join("guarded.wasm"), guarded).unwrap();
    let guarded = r#"
[[hook]]
name = "guarded"
path = "guarded.wasm"
config = { token = { env = "ANTHROPIC_API_KEY" } }
"#;
    home.write("aw.toml", &agent(&format!("{anthropic}{fetch}{guarded}")));
    let work = home.work_dir().canonicalize().unwrap();
    let granted = serde_json::json!([
        {"kind": "fs", "host": work, "guest": "/work", "mode": "read-write"},
        {"kind": "add-dir", "mode": "read-only"},
        {"kind": "http", "host": "*", "port": 443},
        {"kind": "env", "var": "LANG"},
    ]);
    let references = serde_json::json!([{"var": "ANTHROPIC_API_KEY", "path": "api_key"}]);

    // Not approved, nothing is loaded: what only the component says is null.
    let output = aw_untrusted(&home).args(["check", "--json"]).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["approval"], "not-approved");
    let hook = named(&report["hooks"], "name", "anthropic");
    assert_eq!(hook["kinds"], serde_json::json!(["model"]));
    assert_eq!(hook["granted_permissions"], granted);
    assert_eq!(hook["secret_references"], references);
    for unknown in ["sha256", "ungranted_permissions", "setting_values"] {
        assert_eq!(hook.get(unknown), Some(&serde_json::Value::Null), "{unknown}: {hook}");
    }
    let guarded = named(&report["hooks"], "name", "guarded");
    assert_eq!(guarded.get("kinds"), Some(&serde_json::Value::Null), "{guarded}");

    let report = json_of(&home, &["check", "-m", "aw.toml", "--json"]);
    let path = std::path::PathBuf::from(report["manifest_path"].as_str().unwrap());
    assert!(path.is_absolute(), "{path:?}");
    assert_eq!(path.canonicalize().unwrap(), work.join("aw.toml"));
    let hook = named(&report["hooks"], "name", "anthropic");
    assert_eq!(hook["kinds"], serde_json::json!(["model"]));
    assert_eq!(hook["stack"], "main");
    let sha256 = hook["sha256"].as_str().unwrap();
    assert_eq!(sha256.len(), 64, "{sha256}");
    assert!(sha256.starts_with(hook["digest"].as_str().unwrap()));
    assert_eq!(hook["granted_permissions"], granted);
    assert_eq!(hook["grants"].as_array().unwrap().len(), 4);
    assert_eq!(hook["ungranted_permissions"], serde_json::json!([]));
    assert_eq!(hook["secret_references"], references);
    assert_eq!(
        hook["setting_values"],
        serde_json::json!([
            {"key": "model", "value": "m-1", "secret": false, "source": "manifest", "flag": "model", "command": "model"},
            {"key": "effort", "value": null, "secret": false, "source": null, "flag": "effort", "command": "effort"},
        ])
    );
    assert_eq!(hook["settings"].as_array().unwrap().len(), 2);
    assert_eq!(
        named(&report["hooks"], "name", "guarded")["setting_values"],
        serde_json::json!([
            {"key": "token", "value": null, "secret": true, "source": "manifest", "flag": null, "command": null},
        ])
    );
    let fetch = named(&report["hooks"], "name", "fetch");
    assert_eq!(fetch["kind"], "tools/web", "the text stays");
    assert_eq!(fetch["kinds"], serde_json::json!(["tools"]));
    assert_eq!(fetch["stack"], "web");
    let ungranted = &fetch["ungranted_permissions"];
    assert_eq!(
        *named(ungranted, "kind", "http"),
        serde_json::json!({"kind": "http", "host": "*", "port": 443})
    );
}

#[test]
fn inspect_json_gives_each_part_field_by_field() {
    let home = TestHome::new();
    let file = component("aw-model-anthropic");
    let report = json_of(&home, &["inspect", "--json", file.to_str().unwrap()]);
    let source = &report["source"];
    assert_eq!(source["kind"], "file");
    let path = Path::new(source["path"].as_str().unwrap());
    assert_eq!(path.canonicalize().unwrap(), file.canonicalize().unwrap());
    let version = report["hooks_version"].as_str().unwrap();
    assert_eq!(report["world"], format!("aw:hooks@{version}"));
    assert_eq!(
        report["requested_permissions"],
        serde_json::json!([{"kind": "http", "host": "api.anthropic.com", "port": 443}])
    );
    // The endpoint is where the test's variables move it.
    assert_eq!(
        report["setup_presets"],
        serde_json::json!([{
            "id": "anthropic",
            "label": "Anthropic",
            "permissions": [
                {"kind": "http", "host": "127.0.0.1", "port": 9},
                {"kind": "scheme", "scheme": "http"},
            ],
            "key_var": "ANTHROPIC_API_KEY",
        }])
    );
    let efforts = serde_json::json!({"enum": ["low", "medium", "high", "xhigh", "max"]});
    assert_eq!(named(&report["settings"], "key", "effort")["type"], efforts);
    let key = |name| named(&report["config"], "key", name);
    assert_eq!(key("api_key")["type"], "secret");
    assert_eq!(key("max_tokens")["type"], "int");
    assert_eq!(key("max_tokens")["default"], "64000", "the text stays");
    assert_eq!(key("max_tokens")["default_value"], 64000);
    assert_eq!(key("max_tokens")["default_doc"], serde_json::Value::Null);

    let fetch = json_of(
        &home,
        &["inspect", "--json", component("aw-tools-fetch").to_str().unwrap()],
    );
    assert_eq!(
        named(&fetch["config"], "key", "headers")["type"],
        serde_json::json!({"map": {"map": "secret"}})
    );
    let tool = named(&fetch["tools"], "name", "fetch");
    let (first, full) = (&tool["description"], &tool["full_description"]);
    assert!(full.as_str().unwrap().len() > first.as_str().unwrap().len(), "{tool}");
}

#[test]
fn check_warns_about_each_unset_variable_and_still_passes() {
    let home = TestHome::new();
    let fetch = entry(
        "fetch",
        "tools",
        "aw-tools-fetch",
        r#"config = { headers = { "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {}" }, "X-Key" = { env = "GH_TOKEN" } }, "uploads.example.com" = { "X-Key" = { env = "UPLOAD_KEY" } }, "set.example.com" = { "X-Key" = { env = "SET_KEY" } } } }"#,
    );
    home.write("aw.toml", &agent(&fetch));
    let check = |args: &[&str]| {
        let mut command = aw_untrusted(&home);
        command.arg("check").args(args).env("SET_KEY", SECRET);
        command
    };
    let expected = serde_json::json!([
        {"hook": "fetch", "var": "GH_TOKEN", "path": "headers.\"api.github.com\".Authorization"},
        {"hook": "fetch", "var": "GH_TOKEN", "path": "headers.\"api.github.com\".X-Key"},
        {"hook": "fetch", "var": "UPLOAD_KEY", "path": "headers.\"uploads.example.com\".X-Key"},
    ]);
    // Both when it only reads an unapproved manifest and when it checks the
    // components; a variable read twice by a hook is one warning.
    for args in [&[][..], &["-m", "aw.toml"]] {
        let text = transcript(&home, &mut check(args));
        assert!(text.starts_with("exit: 0\n"), "{text}");
        assert!(!text.contains(SECRET), "{text}");
        let warnings: Vec<&str> = text.lines().filter(|line| line.contains("which is not set")).collect();
        assert_eq!(
            warnings,
            [
                "warning: hook `fetch` reads GH_TOKEN, which is not set; `aw run` needs it",
                "warning: hook `fetch` reads UPLOAD_KEY, which is not set; `aw run` needs it",
            ],
            "{text}"
        );
        assert!(
            text.contains("config headers.\"api.github.com\".Authorization reads $GH_TOKEN"),
            "{text}"
        );

        let output = check(&[args, &["--json"]].concat()).output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("not set"));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["unset"], expected);
    }

    // A reference that is wrong for its component is an error, set or not.
    let wrong = entry(
        "fetch",
        "tools",
        "aw-tools-fetch",
        r#"config = { user_agent = { env = "GH_TOKEN" } }"#,
    );
    home.write("aw.toml", &agent(&wrong));
    let text = transcript(&home, &mut check(&["-m", "aw.toml"]));
    assert!(
        text.starts_with("exit: 2\n") && text.contains("error[AW0150]"),
        "{text}"
    );
}

#[test]
fn trust_and_update_need_no_variable_and_say_nothing_about_one() {
    let home = TestHome::new();
    let fetch = entry(
        "fetch",
        "tools",
        "aw-tools-fetch",
        r#"config = { headers = { "api.github.com" = { Authorization = { env = "GH_TOKEN" } } } }"#,
    );
    home.write("aw.toml", &agent(&fetch));
    for args in [&["trust", "--yes"][..], &["update"], &["trust"]] {
        let text = transcript(&home, aw_untrusted(&home).args(args));
        assert!(text.starts_with("exit: 0\n"), "{text}");
        assert!(!text.contains("GH_TOKEN") && !text.contains("warning"), "{text}");
    }
    // Approved without the key, it runs with it and is not asked about.
    let text = transcript(&home, aw_untrusted(&home).arg("run"));
    assert!(
        text.starts_with("exit: 2\n") && text.contains("error[AW0114]"),
        "{text}"
    );
    aw_untrusted(&home)
        .arg("run")
        .env("GH_TOKEN", SECRET)
        .assert()
        .success();
}
