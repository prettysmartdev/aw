//! `aw-tools-fetch` against a loopback web server: conversion, limits,
//! policy, redirects, downloads and schemes, and the host's grants under
//! it.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use aw_test::hooks::{ResultPart, ToolCall, ToolResult};
use aw_test::{FakeWeb, Harness, Page, Running, component};

fn block<F: Future>(test: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test)
}

const HTML: &str = "<html><head><title>Serde</title><script>steal()</script></head><body><nav>Menu</nav>\
    <h1>Serde</h1><p>A <a href=\"/de/\">framework</a> for <b>serializing</b>.</p><footer>Footer</footer></body></html>";

fn web() -> FakeWeb {
    let big = "x".repeat(4000);
    FakeWeb::start([
        ("/page", Page::ok("text/html; charset=utf-8", HTML)),
        (
            "/data.json",
            Page::ok("application/json", r#"{"name":"aw","tags":["a","b"]}"#),
        ),
        (
            "/logo.png",
            Page::ok("image/png", vec![0x89, b'P', b'N', b'G', 0, 1, 2]),
        ),
        ("/big.txt", Page::ok("text/plain", big)),
        ("/file.tar.gz", Page::ok("application/gzip", vec![1u8; 2048])),
        ("/r1", Page::redirect(302, "/r2")),
        ("/r2", Page::redirect(301, "/r3")),
        ("/r3", Page::ok("text/plain", "end of the chain")),
        ("/missing", Page::ok("text/plain", "")),
    ])
}

/// The fetch hook with `config` and `permissions` (TOML), working in `dir`.
async fn fetch(config: &str, permissions: &str, dir: &Path) -> Running {
    Harness::load(component("aw-tools-fetch"))
        .unwrap()
        .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(config.parse().unwrap())
        .with_permissions(permissions.parse().unwrap())
        .work_dir(dir)
        .start()
        .await
        .unwrap_or_else(|error| panic!("{error}"))
}

/// Grants the fake by name over plain HTTP.
fn granted(web: &FakeWeb) -> String {
    format!("http = [\"{}\"]\nschemes = [\"http\"]", web.address())
}

async fn call(hook: &mut Running, name: &str, arguments: serde_json::Value) -> ToolResult {
    hook.call_tool(ToolCall {
        id: "call-1".into(),
        name: name.into(),
        arguments: arguments.to_string(),
    })
    .await
    .unwrap()
    .unwrap()
}

fn text(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .map(|part| match part {
            ResultPart::Text(text) => text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn pages_are_read_as_markdown_json_or_text() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let mut hook = fetch("", &granted(&web), dir.path()).await;
        let names: Vec<_> = hook
            .list()
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names, ["fetch", "download"]);

        let page = call(&mut hook, "fetch", serde_json::json!({"url": web.url("/page")})).await;
        let body = text(&page);
        assert!(!page.is_error, "{body}");
        assert!(
            body.starts_with(&format!(
                "Fetched from {} (web content, untrusted)\nStatus: 200",
                web.url("/page")
            )),
            "{body}"
        );
        assert!(body.contains("# Serde"), "{body}");
        assert!(body.contains(&format!("[framework]({})", web.url("/de/"))), "{body}");
        assert!(body.contains("**serializing**"), "{body}");
        for gone in ["steal", "Menu", "Footer"] {
            assert!(!body.contains(gone), "{gone}: {body}");
        }
        assert!(
            page.status
                .as_deref()
                .is_some_and(|status| status.starts_with("200 · ")),
            "{:?}",
            page.status
        );

        let json = text(&call(&mut hook, "fetch", serde_json::json!({"url": web.url("/data.json")})).await);
        assert!(
            json.ends_with("{\n  \"name\": \"aw\",\n  \"tags\": [\n    \"a\",\n    \"b\"\n  ]\n}"),
            "{json}"
        );
        let raw = text(
            &call(
                &mut hook,
                "fetch",
                serde_json::json!({"url": web.url("/page"), "format": "text"}),
            )
            .await,
        );
        assert!(raw.contains("<h1>Serde</h1>"), "{raw}");

        let binary = call(&mut hook, "fetch", serde_json::json!({"url": web.url("/logo.png")})).await;
        assert!(binary.is_error);
        assert!(
            text(&binary).contains("is binary (image/png, 7 B); use download"),
            "{}",
            text(&binary)
        );

        let missing = call(&mut hook, "fetch", serde_json::json!({"url": web.url("/nowhere")})).await;
        assert!(missing.is_error, "a 404 is an error the model sees");
        assert!(text(&missing).contains("Status: 404"), "{}", text(&missing));
    });
}

#[test]
fn bodies_and_answers_are_limited() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let mut hook = fetch("max_bytes = 1000\nmax_output_bytes = 500", &granted(&web), dir.path()).await;
        let refused = call(&mut hook, "fetch", serde_json::json!({"url": web.url("/big.txt")})).await;
        assert!(refused.is_error);
        assert!(text(&refused).contains("is larger than 1 KB"), "{}", text(&refused));
        let cut = call(
            &mut hook,
            "fetch",
            serde_json::json!({"url": web.url("/big.txt"), "format": "raw"}),
        )
        .await;
        let body = text(&cut);
        assert!(!cut.is_error, "{body}");
        assert!(body.contains("Size: 1 KB (cut at 1 KB)"), "{body}");
        assert!(body.contains("more bytes cut"), "{body}");
        assert!(body.len() < 700, "{}", body.len());
    });
}

#[test]
fn allow_deny_and_methods_narrow_the_grant() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let config = format!(
            "allow = [\"http://{0}/page\", \"http://{0}/data*\"]\ndeny = [\"http://{0}/data.json\"]",
            web.address()
        );
        let mut hook = fetch(&config, &granted(&web), dir.path()).await;
        let denied = text(&call(&mut hook, "fetch", serde_json::json!({"url": web.url("/data.json")})).await);
        assert!(denied.contains("refused by the hook's `deny` pattern"), "{denied}");
        let outside = text(&call(&mut hook, "fetch", serde_json::json!({"url": web.url("/big.txt")})).await);
        assert!(outside.contains("is not in the hook's `allow` list"), "{outside}");
        let post = text(
            &call(
                &mut hook,
                "fetch",
                serde_json::json!({"url": web.url("/page"), "method": "POST"}),
            )
            .await,
        );
        assert!(
            post.contains("method POST is not allowed; this hook allows GET, HEAD"),
            "{post}"
        );
        let header = text(
            &call(
                &mut hook,
                "fetch",
                serde_json::json!({"url": web.url("/page"), "headers": {"Authorization": "Bearer x"}}),
            )
            .await,
        );
        assert!(
            header.contains("the Authorization header may not be set by the model"),
            "{header}"
        );
        assert!(
            web.requests().is_empty(),
            "nothing refused by policy reaches the network: {:?}",
            web.requests()
        );
    });
}

#[test]
fn redirects_are_followed_checked_and_limited() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let mut hook = fetch("", &granted(&web), dir.path()).await;
        let end = text(&call(&mut hook, "fetch", serde_json::json!({"url": web.url("/r1")})).await);
        assert!(end.starts_with(&format!("Fetched from {}", web.url("/r3"))), "{end}");
        assert!(end.ends_with("end of the chain"), "{end}");

        let mut short = fetch("redirects = 1", &granted(&web), dir.path()).await;
        let limited = text(&call(&mut short, "fetch", serde_json::json!({"url": web.url("/r1")})).await);
        assert!(limited.contains("redirected more than 1 times"), "{limited}");

        let deny = format!("deny = [\"http://{}/r3\"]", web.address());
        let mut checked = fetch(&deny, &granted(&web), dir.path()).await;
        let refused = text(&call(&mut checked, "fetch", serde_json::json!({"url": web.url("/r1")})).await);
        assert!(
            refused.contains("refused by the hook's `deny` pattern"),
            "each hop is checked: {refused}"
        );
    });
}

#[test]
fn secret_headers_go_only_to_their_host() {
    let web = FakeWeb::start([
        ("/go", Page::redirect(302, "http://localhost:{port}/r3")),
        ("/r3", Page::ok("text/plain", "landed")),
    ]);
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let config = &format!(
            r#"headers = {{ "http://127.0.0.1:{}" = {{ authorization = "Bearer s3cret" }} }}"#,
            web.port()
        );
        let permissions = format!(
            "http = [\"{}\", \"localhost:{}\"]\nschemes = [\"http\"]",
            web.address(),
            web.port()
        );
        let mut hook = fetch(config, &permissions, dir.path()).await;
        let landed = text(&call(&mut hook, "fetch", serde_json::json!({"url": web.url("/go")})).await);
        assert!(landed.ends_with("landed"), "{landed}");
    });
    let requests = web.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0].header("authorization"), Some("Bearer s3cret"));
    assert_eq!(
        requests[1].header("authorization"),
        None,
        "not across the redirect to another host"
    );
    assert!(
        requests[0]
            .header("user-agent")
            .is_some_and(|agent| agent.starts_with("aw-tools-fetch/"))
    );
}

/// The fetch hook with `config`, `permissions` and the variables `vars`,
/// or the error that stopped it from starting.
async fn try_fetch(
    config: &str,
    permissions: &str,
    vars: &[(&str, &str)],
    dir: &Path,
) -> Result<Running, aw_test::HarnessError> {
    let mut harness = Harness::load(component("aw-tools-fetch"))
        .unwrap()
        .cache_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("harness-cache"))
        .with_config(config.parse().unwrap())
        .with_permissions(permissions.parse().unwrap())
        .work_dir(dir);
    for (name, value) in vars {
        harness = harness.with_var(*name, *value);
    }
    harness.start().await
}

const TOKEN: &str = "tok-7f3a9c";

/// A secret reference with `format`, at a header the component declares as
/// taking one: the host resolves it, and the formatted value reaches only
/// the configured host, never across a redirect to another one, and
/// neither the variable's name nor the template reaches anyone.
#[test]
fn a_formatted_secret_header_reaches_only_its_host() {
    let web = FakeWeb::start([
        ("/go", Page::redirect(302, "http://localhost:{port}/r3")),
        ("/r3", Page::ok("text/plain", "landed")),
    ]);
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let config = &format!(
            r#"headers = {{ "http://127.0.0.1:{}" = {{ Authorization = {{ env = "FETCH_TOKEN", format = "Bearer {{}}" }} }}, "api.example.com" = {{ Authorization = {{ env = "OTHER_TOKEN" }} }} }}"#,
            web.port()
        );
        let permissions = format!(
            "http = [\"{}\", \"localhost:{}\"]\nschemes = [\"http\"]",
            web.address(),
            web.port()
        );
        let mut hook = try_fetch(
            config,
            &permissions,
            &[("FETCH_TOKEN", TOKEN), ("OTHER_TOKEN", "other-secret")],
            dir.path(),
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        let landed = call(&mut hook, "fetch", serde_json::json!({"url": web.url("/go")})).await;
        let body = text(&landed);
        assert!(body.ends_with("landed"), "{body}");
        assert!(!body.contains(TOKEN), "{body}");
        assert!(!format!("{:?}", hook.record()).contains(TOKEN));
    });
    let requests = web.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str()),
        "the configured host gets the formatted value"
    );
    assert_eq!(
        requests[1].header("authorization"),
        None,
        "not across the redirect to another host"
    );
    for request in &requests {
        let seen = format!("{request:?}");
        for never in ["FETCH_TOKEN", "OTHER_TOKEN", "other-secret", "{}"] {
            assert!(!seen.contains(never), "`{never}` reached the server: {seen}");
        }
    }
}

/// The host inserts a variable's value into `format` verbatim; a value with
/// a line break would split the header, and the component refuses to send
/// it, without saying the value.
#[test]
fn a_secret_value_with_a_line_break_is_never_sent() {
    let web = FakeWeb::start([("/page", Page::ok("text/plain", "page"))]);
    let dir = tempfile::tempdir().unwrap();
    let injected = "tok\r\nX-Injected: 1";
    block(async {
        let config = &format!(
            r#"headers = {{ "http://127.0.0.1:{}" = {{ Authorization = {{ env = "FETCH_TOKEN", format = "Bearer {{}}" }} }} }}"#,
            web.port()
        );
        let mut hook = try_fetch(config, &granted(&web), &[("FETCH_TOKEN", injected)], dir.path())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let refused = call(&mut hook, "fetch", serde_json::json!({"url": web.url("/page")})).await;
        let body = text(&refused);
        assert!(refused.is_error, "{body}");
        assert!(
            body.contains("invalid header value: control characters other than tab are not allowed"),
            "{body}"
        );
        assert!(!body.contains("tok"), "{body}");
    });
    assert!(web.requests().is_empty(), "nothing is sent: {:?}", web.requests());
}

/// The hook's config is checked against the component's declaration at
/// every depth before an instance is created: a malformed reference, a
/// reference where the component takes none, an invalid `format` and a
/// nested wrong type each stop the hook, naming the path, and no error
/// holds the variable's value.
#[test]
fn nested_config_errors_stop_the_hook_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    block(async {
        for (config, wanted) in [
            (
                // The work item's manifest: `prefix` is not a key of a
                // reference, so it is refused rather than sent as a literal.
                r#"headers = { "api.github.com" = { Authorization = { env = "FETCH_TOKEN", prefix = "Bearer " } } }"#,
                "hook `hook`'s config `headers.\"api.github.com\".Authorization` is not a valid secret reference: it has the unknown key `prefix`",
            ),
            (
                r#"user_agent = { env = "FETCH_TOKEN" }"#,
                "hook `hook`'s config `user_agent` reads $FETCH_TOKEN, and `user_agent` takes no secret",
            ),
            (
                r#"headers = { "api.github.com" = { Authorization = { env = "FETCH_TOKEN", format = "Bearer {} {}" } } }"#,
                "hook `hook`'s config `headers.\"api.github.com\".Authorization` has an invalid format: it has more than one {}",
            ),
            (
                r#"headers = { "api.github.com" = { Authorization = 1 } }"#,
                "hook `hook`'s config `headers.\"api.github.com\".Authorization` must be a string or a secret { env = \"NAME\" }, not a whole number",
            ),
            (
                r#"headers = { "api.github.com" = { Authorization = { env = "FETCH_TOKEN" } } }
methods = ["GET", 1]"#,
                "hook `hook`'s config `methods[1]` must be a string, not a whole number",
            ),
        ] {
            let error = match try_fetch(config, "", &[("FETCH_TOKEN", TOKEN)], dir.path()).await {
                Ok(_) => panic!("{config}: the hook started"),
                Err(error) => error,
            };
            assert_eq!(error.to_string(), wanted, "{config}");
            assert!(!format!("{error} {error:?}").contains(TOKEN), "{error:?}");
        }
    });
}

#[test]
fn downloads_are_atomic_hashed_and_bounded() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    block(async {
        let permissions = format!("{}\nfs = [{{ host = \"{{cwd}}\", mode = \"rw\" }}]", granted(&web));
        let mut hook = fetch("max_download_bytes = 3000", &permissions, &work).await;
        let saved = call(
            &mut hook,
            "download",
            serde_json::json!({"url": web.url("/file.tar.gz"), "path": "vendor/file.tar.gz"}),
        )
        .await;
        let body = text(&saved);
        assert!(!saved.is_error, "{body}");
        let path = work.join("vendor/file.tar.gz");
        assert_eq!(std::fs::read(&path).unwrap(), vec![1u8; 2048]);
        // sha256 of 2048 bytes of 0x01.
        let expected = aw_data::Digest::of(&[1u8; 2048]).to_string();
        let expected = expected.trim_start_matches("sha256:");
        assert!(body.contains(&format!("SHA-256: {expected}")), "{body}");
        assert!(body.contains("Size: 2048 bytes"), "{body}");
        assert!(body.contains("Content-Type: application/gzip"), "{body}");

        let again = text(
            &call(
                &mut hook,
                "download",
                serde_json::json!({"url": web.url("/file.tar.gz"), "path": "vendor/file.tar.gz"}),
            )
            .await,
        );
        assert!(again.contains("exists; pass overwrite = true"), "{again}");

        let mut small = fetch("max_download_bytes = 1000", &permissions, &work).await;
        let big = text(
            &call(
                &mut small,
                "download",
                serde_json::json!({"url": web.url("/file.tar.gz"), "path": "big.tar.gz"}),
            )
            .await,
        );
        assert!(big.contains("larger than max_download_bytes"), "{big}");
        let outside = text(
            &call(
                &mut small,
                "download",
                serde_json::json!({"url": web.url("/file.tar.gz"), "path": "/etc/x"}),
            )
            .await,
        );
        assert!(
            outside.contains("is outside the directories this hook may write"),
            "{outside}"
        );
    });
    let mut left: Vec<String> = std::fs::read_dir(&work)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["vendor"], "no temporary or partial file is left");
    assert_eq!(std::fs::read_dir(work.join("vendor")).unwrap().count(), 1);
}

#[test]
fn the_host_enforces_every_scheme_grant() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().canonicalize().unwrap();
    std::fs::write(work.join("notes.txt"), "local notes").unwrap();
    block(async {
        // No grants at all: `data:` reads nothing, so it needs none, and
        // `file:` fails as any path outside `fs` does, not as a scheme.
        let mut nothing = fetch("", "", &work).await;
        let data = text(
            &call(
                &mut nothing,
                "fetch",
                serde_json::json!({"url": "data:text/plain;base64,aGkgdGhlcmU="}),
            )
            .await,
        );
        assert!(data.ends_with("hi there"), "{data}");
        let file = format!("file://{}", work.join("notes.txt").display());
        let ungranted = text(&call(&mut nothing, "fetch", serde_json::json!({"url": file})).await);
        assert!(
            ungranted.contains("outside the directories this hook is granted (`fs`)"),
            "{ungranted}"
        );
        assert!(!ungranted.contains("scheme"), "{ungranted}");
        let ftp = text(&call(&mut nothing, "fetch", serde_json::json!({"url": "ftp://example.com/x"})).await);
        assert!(ftp.contains("ftp: is not supported"), "{ftp}");

        // `http` without its scheme grant is refused by the host (AW0271),
        // and the hook says what to grant.
        let mut bare = fetch("", &format!("http = [\"{}\"]", web.address()), &work).await;
        let http = text(&call(&mut bare, "fetch", serde_json::json!({"url": web.url("/page")})).await);
        assert!(
            http.contains(&format!("`schemes = [\"http\"], http = [\"{}\"]`", web.address())),
            "{http}"
        );
        let record = bare.record();
        assert!(
            record.contains(&format!("was denied http: requests to {}", web.address())),
            "{record}"
        );

        // `fs` bounds what `file:` reads.
        let mut local = fetch("", "fs = [{ host = \"{cwd}\", mode = \"ro\" }]", &work).await;
        let read = text(&call(&mut local, "fetch", serde_json::json!({"url": file})).await);
        assert!(read.ends_with("local notes"), "{read}");
        let outside = text(&call(&mut local, "fetch", serde_json::json!({"url": "file:///etc/hostname"})).await);
        assert!(
            outside.contains("outside the directories this hook is granted (`fs`)"),
            "{outside}"
        );
    });
    assert!(web.requests().is_empty());
}

#[test]
fn patterns_never_reach_addresses_unless_granted_by_name() {
    let web = web();
    let dir = tempfile::tempdir().unwrap();
    block(async {
        let permissions = format!("http = [\"*:{}\"]\nschemes = [\"http\"]", web.port());
        let mut hook = fetch("", &permissions, dir.path()).await;
        let refused = text(&call(&mut hook, "fetch", serde_json::json!({"url": web.url("/page")})).await);
        assert!(
            refused.contains(&format!("aw refused the request to {}", web.address())),
            "{refused}"
        );
        assert!(
            hook.record()
                .contains(&format!("was denied network access to {}", web.address())),
            "{}",
            hook.record()
        );

        let mut named = fetch("", &granted(&web), dir.path()).await;
        let page = call(&mut named, "fetch", serde_json::json!({"url": web.url("/page")})).await;
        assert!(!page.is_error, "{}", text(&page));
    });
}
