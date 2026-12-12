# Work Item: Feature

Title: Web access (`aw-tools-fetch`), pattern and scheme grants, and the address policy
Issue: https://github.com/prettysmartdev/aw/issues/48

## Summary
- A published, non-default component, `aw-tools-fetch`, with two tools: `fetch` (a response as text the model can read) and `download` (a body saved to a file in a granted directory).
- The host learns pattern `http` grants (`*.example.com:443`, `*:443`, `example.com:*`), `schemes` grants (`https` the only scheme without one), and an address policy: it resolves names itself, refuses addresses that are not public unless the host is granted by name, and connects to the address it checked.
- A new host interface, `aw:host/grants`, tells a hook the schemes it holds, for schemes the host never sees used (`file:`, `data:`). `aw:host@0.1.0` is unreleased, so it changes in place.

## User stories

### User story 1
As a: user

I want to:
let the agent read documentation and download release assets from the hosts I name

So I can:
give it web access without `curl` through a shell, which needs a `process` grant and has no network policy.

### User story 2
As a: user

I want to:
know that a granted name can never lead to my machine, my network or the cloud metadata service

So I can:
grant patterns such as `*.github.com:443` safely.

## Implementation details
- **L0 (`aw-data`).**
  - `HttpGrant { host: HttpHost::{Name, Subdomains, Any}, port: Option<u16> }`: parsing, display, `allows(host, port)` (a pattern never matches an IP address or `localhost`), `names(host)`, `is_pattern()`. Invalid patterns are `ManifestError::InvalidHttpPattern` (AW0180).
  - `Permissions.schemes` / `Grants.schemes`, validated by `validate_scheme` (AW0181). Plugins' `permissions` accept `schemes` too.
  - `PermissionRequest::Scheme`; metadata `"schemes"`; `aw add`/`aw init` write it; a setup preset whose endpoint is `http://` asks for `schemes = ["http"]`.
  - `classify`: a new pattern, a grown pattern or a new scheme is widening; `aw check` and `aw inspect` mark patterns `(pattern)` and list schemes.
- **L1 (`aw-engine`).**
  - `sandbox::HttpPolicy::allows`: the scheme (`HttpScheme`, AW0271), then the grant; whether a matching grant names the host exactly.
  - `net`: `non_public(ip)` (loopback, unspecified, private, CGNAT, link-local, multicast, broadcast; IPv4-mapped, IPv4-compatible, NAT64, 6to4); `checked` resolves once through a `Resolve` (system resolver, stub in tests) and refuses non-public addresses unless named (`HttpAddress`, AW0270); `send` connects to the checked addresses with TLS for the original host name (rustls, webpki roots), following `wasmtime_wasi_http::default_send_request` with the connect replaced.
  - `aw:host/grants.schemes()`.
- **L2 (`aw-command`).** Codes, help, `aw explain`.
- **SDK.** `aw::grants::schemes()`, `aw::http::Request::with_method`, `Response::headers`; `permissions(http = [patterns], schemes = [...])`.
- **Component `guest/components/aw-tools-fetch`.**
  - `url`: a small absolute-URL type (parse, join for redirects); no WHATWG parser, so internationalised hosts must be written as `xn--`.
  - `pattern`: `allow`/`deny` as host patterns or URL globs.
  - `content`: kinds by content type and bytes; HTML → Markdown with `htmd` 0.5 (pure Rust, verified to build for `wasm32-wasip3`), skipping `script`, `style`, `nav`, `footer`, `noscript`, `template`, `head`, links made absolute; JSON pretty-printed; truncation.
  - `data`: `data:` decoding.
  - Tools: scheme check (`https`, plus `http`/`file`/`data` when granted; `ftp` refused), methods, `deny`, `allow`, guarded model headers, per-host secret headers (never across a redirect to another host), redirects followed by the component (each hop checked; `https` → `http` only with `downgrade`), `timeout_ms`, `max_bytes`, `max_output_bytes`, atomic downloads with SHA-256 and `max_download_bytes` (by `Content-Length` before writing, else while streaming).
  - Requests `http = ["*:443"]` and a read-write `fs` grant. Published, not a default.

## UX
- `docs/03-manifests.md` (Web access, the component row, Ollama), `docs/04-capabilities-and-limits.md` (patterns, schemes, the address policy), `docs/06-wit-interfaces.md`, `docs/05-writing-hooks.md`, `examples/fetch.toml`, `examples/ollama.toml`.
- New codes: AW0180 (usage, invalid pattern), AW0181 (usage, invalid scheme), AW0270 (runtime, non-public address), AW0271 (runtime, scheme not granted). Released: AW0182–0184, AW0272–0274.

## Security
- `security.md` rule 6 rewritten: patterns, schemes, the address policy and rebinding, other schemes through `aw:host/grants`.
- Behaviour change for every hook: plain HTTP now needs `schemes = ["http"]`, and a granted name that resolves to a private address needs the name granted exactly. Shipped before 0.1, so no released manifest breaks; setup writes the scheme for `http://` presets.

## Edge cases
- `*:*`, `ex*.com`, `*.*.com`, `*.com`, `*.10.0.0.1`; `*` never matching IPs or `localhost`; a name with one public and one private address (refused unless named); a second, different DNS answer (never used for the checked request); redirects to `file:`/`data:` (refused); 303 and POST→GET on 301/302; a download larger than the limit with and without `Content-Length`; an existing target without `overwrite`.

## Tests
- `aw-data`: grant parsing and display, invalid patterns, matching, schemes, classify (new, grown, removed), setup's scheme for Ollama, parse errors.
- `aw-engine` unit: `HttpPolicy::allows` (exact, patterns, IPs, schemes), `non_public` over every range and form, a rebinding resolver, a mixed answer.
- `aw-sdk-macros`: pattern and scheme requests.
- `aw-tools-fetch` guest unit tests: URLs, joins, patterns, kinds, Markdown, truncation, `data:`.
- aw-test `fetch.rs` against a loopback web server: Markdown, JSON, text, binary, 404; limits; `allow`/`deny`/methods/guarded headers (no request reaches the network); redirects (followed, limited, each hop checked); secret headers dropped across hosts; downloads (atomic, hashed, bounded, outside the grant); schemes (`http` without the grant, `data:`, `file:` inside and outside `fs`, `ftp:`); a pattern grant refused for an IP and allowed by name.
- `aw` e2e: `aw add` of the component shows `http *:443 (pattern)` and `aw check` lists it.

## Decisions
- The `aw.fetch.url` / `aw.fetch.method` tool-spec `ext` from the issue is left out: the URL is per call, and `aw-gate-ask` already shows a call's arguments.
- No HTTPS fake: the `https` → `http` downgrade refusal is covered by the component's logic only, not an end-to-end test.
- Cookies are never kept between calls.
