# WIT contracts

The WIT packages in `wit/` are the only interface between the host and components. They are designed, versioned and reviewed like a public API.

## Packages

- **`aw:hooks`**: shared types and one interface per hook kind (`driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`). There are no reserved interfaces: adding one is a new package version either way. Settings are not designed yet; when they are, they will be declared in component metadata and a changed setting will re-create the hook's instance at the turn boundary (rule 10), so no hook will export a settings interface.
- **`aw:host`**: what only the host can provide: `state`, `conversation`, `log`, `process`, `terminal`, `status`. It uses the `aw:hooks` types.
- **`aw:worlds`**: the worlds components target. `world hook` imports everything a hook may import: the WASI 0.3 CLI imports, `wasi:http/client`, `wasi:config/store`, every `aw:host` interface and every hook kind but `driver`. Each kind has `world <kind> { include hook; export aw:hooks/<kind>; }`, and the SDK builds against these worlds. A component imports only what it uses, and imports grant nothing: capabilities come only from the manifest. The worlds name both packages above, so they live in a package of their own; WIT packages may not depend on each other in a cycle.
- **WASI 0.3**: `wasi:http`, `wasi:filesystem`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:sockets`, vendored in `wit/deps/`. `wasi:config` has no 0.3 release yet; `wasi:config/store@0.2.0-rc.1` (synchronous functions only) is vendored beside them and is the one non-0.3 interface components may import.

## Component metadata

A component may carry custom sections named `aw:metadata`, in any of its core modules. Each holds one or more JSON objects; the host reads them all and merges them. The SDK's `#[aw::hook(permissions(...), setup(...), commands(...))]` and `#[aw::tools(permissions(...))]` write them.

```json
{"aw": 1, "requires": [">=0.2"], "permissions": {"http": ["api.anthropic.com:443"], "env": ["LANG"], "fs": [{"guest": "/work", "mode": "rw"}], "process": ["git"], "conversation": "write", "status": 1, "terminal": true}}
```

`aw` is the metadata format's version, 1 here; an object without it is version 1. A host refuses a version it does not know (AW0316) rather than ignore restrictions it cannot read. `requires` lists semver requirements on aw's version, all of which must hold (a single string is read as a list of one); an unmet one is AW0316 too, naming the requirement. `permissions` lists what the component asks for, in the shape of a manifest grant; an `fs` request names only the guest path and mode, since the host path is the user's choice. A request grants nothing: `aw inspect` shows it, `aw add` offers it for the user to accept, and `aw check` compares it with the manifest's grants. Within version 1 the host ignores keys it does not know, so a later minor change can add a field whose absence changes no meaning; a field an old host must not ignore needs a new `aw` version.

`setup` (model components only) lists presets the host sets a model hook up from, so the host keeps no table of providers:

```json
{"setup": [{"id": "ollama", "label": "Ollama", "model": "model", "models": ["qwen3:8b"],
  "key": {"env": "OLLAMA_API_KEY", "config": "api_key"},
  "endpoint": {"config": "base_url", "default": "http://localhost:11434/v1", "env": "OLLAMA_HOST"},
  "http": ["example.com:443"], "config": {"provider": "ollama"}}]}
```

`id` is a lowercase name and `label` the name setup shows; `model` is the config key the chosen model id is written to, and `models` the suggested ids, the first recommended. `key` names the environment variable holding the API key and the config key that reads it as `{ env = "NAME" }`: the host only checks that the variable is set and never reads or writes the key. `endpoint` names the config key for the API's URL, its default, and a variable whose value (a URL or `host[:port]`) moves the scheme, host and port, and the path if it has one; a value the host cannot read is AW0130. The hook is offered an `http` grant for the endpoint's host and port and each `host:port` of `http`, for consent like any request. `config` holds literal strings, numbers and booleans only, so a preset can never carry a secret reference. An invalid preset makes the metadata invalid (AW0309). The release workflow copies the presets of the default model components into the published-components table next to their digests, and `cargo xtask sync` checks that the copy matches the built components.

`commands` (input components only) lists the slash commands the input hook dispatches, each a `name` without the `/` and a one-line `summary`; the host completes them in its line editor and dispatches none itself.

## Rules

1. **WASI 0.3 only.** Interfaces use native `async func`, `stream<T>` and `future<T>`.
2. **Versions and extension points.** While aw is 0.x, every change to a released WIT package is a new package version, shipped with a host adapter so that components built against every earlier version aw has released keep loading; a version no release has shipped yet changes in place. Additive data that changes no meaning goes in the extension points instead and needs no version: `ext` (a list of namespaced keys with JSON values, on `request`, `tool-spec`, `tool-result`, `usage`, `check-request`, `question` and `model-info`) and `custom` (a namespaced type with JSON data, a case of `part`, `result-part` and `model-event`). Open sets of names (`stop-reason`) end in an `other(string)` case for the same reason.
3. **Middleware symmetry.** A middleware imports and exports the same interface, so any entry can be removed or reordered without changing its neighbours.
4. **No host-specific leaks.** Interfaces describe agent concepts (requests, events, tool calls, decisions), never host internals such as paths, Wasmtime types or CLI details.
5. **Data in, data out.** Structured data crosses as WIT records and variants. JSON strings are used only where the payload is itself JSON by nature (tool arguments, JSON Schema, nested config).
6. **Host interfaces are a last resort.** A new `aw:host` interface needs a short entry below explaining why a component cannot provide it.
7. **Data at rest is language-neutral.** Whatever the host persists for components (state values as the bytes a hook wrote, the conversation as a versioned, append-only JSON Lines log with WIT names and its blobs stored by SHA-256) is documented in `docs/wit.md`; it is never the serde output of one language's bindings. A format that grows during a session is written so a crash loses at most the write in flight: appends are whole lines synced before they return, a torn last line is ignored on load, and rewrites go through a temporary file and a rename. One process owns a session's files at a time, through an exclusive lock on `sessions/<id>/lock` that fails fast (AW0221), and within it one lock orders every conversation operation, so memory and disk agree.
8. **The SDK hides bindings.** Every WIT change ships with the matching `aw-sdk` change, so component authors never write against raw bindings. The SDK never re-exports a generated type: it owns `#[non_exhaustive]` types with constructors and builders and converts them at the boundary, so a later WIT version does not break hook code.
9. **One way to fail.** A function has one failure channel. `model.complete` returns only its stream, and every failure, also one before anything streamed, is the stream's `error` event; the other functions return `result<_, hook-error>`. There is no "no opinion" answer: a middleware without one passes the call to the next hook, and the end of each stack answers (the gate denies, the tools end refuses an unknown tool with `invalid-input`, the model end streams `unsupported` and answers `models` with `unsupported`). `model.models` lists the backend's models for setup; the keys `aw.context-window` and `aw.pricing` of `model-info.ext` are reserved for the host.
10. **Turns.** A turn starts at the driver's call to the head of the `input` stack, which the host routes. That call is the turn boundary: reloads, run-time setting changes and manifest edits apply there and nowhere else.
11. **Kinds come from exports.** A component may export several kinds. A manifest entry is one instance that joins the stack of every kind its component exports; its optional `kind` narrows that set and names only kinds the component exports.
12. **Output observes.** The driver assembles each assistant message from the model's events, with the SDK's `aw::driver::render`, while `output.render` shows the same events; nothing an output hook returns changes the message. Session events (start and end, turn start and end, tool activity, a failure that ended a turn, `custom`) reach the output stack through `output.notify`. A stream that ends without `stop` or `error` was interrupted. The end of the output stack shows nothing, so a session runs without an output hook.

## Why each host interface exists

| Interface | Why it cannot be a component |
|---|---|
| `state` | A hook's values must outlive any single instance so it can be replaced or restarted mid-session, and the host must keep each hook's keys apart, by its manifest name, so no hook reads or forges another's (a gate's "always allow" list, for one). |
| `conversation` | The conversation is the one shared, trusted record of the session: every request is built from it, so a hook that could rewrite it could make an injected prompt persist. The host keeps it and enforces who writes it: the driver, and hooks granted `conversation = "write"`. It is typed with `aw:hooks/types.message` and stored as documented JSON (`docs/wit.md`), so hooks and tools in any language read it. |
| `log` | Logs from every component must reach one place the host controls, with consistent fields. |
| `process` | Spawning processes needs the host OS; the allowlist must be enforced outside the guest. It is only spawn, standard streams, wait and kill: shells, MCP and policy are components. |
| `terminal` | Raw-mode line editing, terminal size and colour capability belong to the host's terminal. `read-line` returns lines as typed, slash commands included, so they are dispatched in one place, the input hook; `read-key` returns printable characters, Enter, Escape, Tab, the arrows and `named` keys (`backspace`, `delete`, `home`, `end`, `page-up`, `page-down`, `back-tab`, `insert`, `f1` to `f12`). Reading and writing need `terminal = true`, which the default `input` and `ui` hooks carry; `get-info` and `interrupted` need no grant, so the driver reads whether the user chats and stops a turn on Ctrl-C without one. The host keeps only styling and line redraws in written text (security rule 16). |
| `status` | Lines that stay on screen under the input and the spinner (usage, running threads, a gate's mode) share the terminal with the line editor, which only the host can redraw around. Each hook granted `status = N` has one slot of at most N lines, ordered as in the manifest; the host strips control characters, cuts lines to the width, coalesces redraws and draws nothing without a terminal. |
