# Work Item: Feature

Title: v0 phase 1: core host
Issue: https://github.com/prettysmartdev/aw/issues/2

## Summary
- A core `aw` binary that loads a manifest, pins and verifies its components, links hook stacks, sandboxes every hook and runs a driver component. Only test fixtures exist as hooks; default components come in phase 2 (#3).

## User stories

### User story 1
As a: user

I want to:
run `aw` in a directory with an `aw.toml`

So I can:
run an agent whose every step is a sandboxed WebAssembly component, with errors that tell me what to fix.

### User story 2
As a: hook author

I want to:
stack my middleware component on top of another, or bind it to a named stack with `uses`

So I can:
change one step of the loop without touching the others.

### User story 3
As a: user

I want to:
know that a component runs only with the bytes I pinned and the capabilities I granted

So I can:
run components I did not write.

## Implementation details
- `wit/`: `aw:hooks@0.1.0` (types with the extended `usage` record, one interface per kind, `driver` without a `decide` kind, `gate` without `ask`, reserved `commands` and `settings`, a terminal and a middleware world per kind) and `aw:host@0.1.0` (`state`, `log`, `terminal`; `process` defined for phase 4; reserved `commands`). Every hook function returns `result<_, hook-error>`; the host answers `failed` when the callee trapped. Every shared type lives in `types` so a hook importing and exporting one interface sees one set of types. WASI 0.3 and `wasi:config@0.2.0-rc.1` vendored in `wit/deps/`.
- `aw-data` (L0): `Manifest` with spans, `ResolvedManifest` (defaults merge, `{cwd}`, secrets, named stacks, `uses`, exactly one driver), `Lockfile`, `AwHome`, `RolePaths`, `ManifestLocator`, `Digest`, `ProcessEnv`.
- `aw-engine` (L1): `Runtime` (WASI 0.3 component-model async, epoch ticker), `ComponentStore` (digest checks against manifest and lock, WASI 0.2 and contract checks, compile cache keyed by digest and engine hash, `FetchObserver`), `Graph` (one store and one task per hook; imports are host trampolines to the next entry, the `uses` stack or a terminal default; streams are piped between stores), `Sandbox` (preopens, HTTP allowlist, env grants, memory cap, compute-time deadline), host `state`, `log` and `wasi:config`, `Session` with `SessionFrontend`.
- `aw-command` (L2): `AwError` with codes, `ExitClass` and fixes, `Report`; `CommandCatalogue`, `Invocation`; `RunCommand`, `CheckCommand`, `UpdateCommand` with `RunFrontend`, `CheckFrontend`, `UpdateFrontend`; colour and Unicode resolution.
- `aw-cli` (L3): clap projected from the catalogue, the terminal frontend, the error renderer, Ctrl-C. `aw` (L4): `main`.
- `aw-test`: temporary aw homes, fixture paths, in-process sessions. `xtask`: WIT validation and the layer-dependency check.
- `guest/fixtures/`: driver, input, context, model, output, gate, tools, sandbox and limits fixtures.

## UX
- `aw run`, `aw check`, `aw update`; bare `aw` runs. Error codes `AW01xx` (configuration, exit 2), `AW02xx` (runtime, exit 1), `AW03xx` (integrity, exit 3), `AW04xx` (not found, exit 4), `AW0500` (usage, exit 2), `AW0600` (interrupted, exit 130), each listed in `docs/errors.md`.
- Errors inside a session (denied request, hook over a limit, trap) are shown in the error shape and the session continues; a failing driver ends it.

## Security
- Deny by default: no preopens, no environment, no sockets, HTTP only to granted `host:port`, checked per request.
- Pinned bytes: first load records digests; mismatches are errors; `aw update` re-pins; `aw check` never writes the lock.
- Secrets: `{ env = "NAME" }` resolved by the host, passed only to that hook's `wasi:config`, redacted from `Debug`.
- Limits: memory cap per store; deadline on the hook's own compute time per call; a broken limit fails the call and the hook is re-instantiated.

## Edge cases
- A trap ends a store's event loop, so every call in flight in that hook fails and the next call gets a fresh instance. Hook memory (but not `aw:host/state`) is lost.
- Concurrent calls into one hook share the budget of the most recent call.
- Filesystem and environment denials are invisible to the host (the component sees no preopen or variable), so only HTTP denials are reported.

## Tests
- Unit: manifest parsing and validation, resolution order of home, roles and manifests, defaults merge, lock format, config secrets, budget and memory accounting, import classification, every error's code, class and fix, rendering, colour precedence, catalogue.
- Component (`aw-engine/tests`): every kind in one turn, two-entry middleware order, terminal defaults, named stacks and `uses`, defaults placement and replacement, lock and `sha256` mismatches, WASI 0.2 and non-component rejection, missing exports and imports, fs, env and HTTP grants, secret scoping, memory cap and deadline, writes confined to the aw home and the lock.
- End-to-end (`aw/tests`): the binary in a temporary `AW_HOME`, with snapshots of output and errors and colour on and off.

## Documentation
- `docs/manifest.md`, `docs/commands.md`, `docs/errors.md`.
