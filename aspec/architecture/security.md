# Security

aw runs untrusted code (components, plugins, MCP servers) next to the user's files and credentials. The host is the only trusted party; every component is sandboxed and gets exactly what its manifest entry grants.

## Non-negotiable rules

1. **Deny by default.** A component with no `permissions` has no filesystem, network, environment or process access, cannot write the conversation and shows no status lines. Grants are per component, never per manifest.
2. **Grants come only from the manifest.** Settings, slash commands, plugins, `extends` overlays, packaging and reloads can narrow grants or leave them unchanged; they can never add or widen one. A reload or fork that would widen a grant shows the difference and needs explicit approval.
3. **Pinned bytes.** Every component runs from bytes whose digest matches `aw.lock`, `sha256` in the manifest, or, for a default hook, the digest the release pins. A mismatch is an error, never a warning. Digests change only through `aw update`, `aw add` or a new release. A build that pins no digest for a registry default refuses to fetch it.
4. **Secrets stay scoped.** `{ env = "NAME" }` config values are resolved by the host and passed through `wasi:config` to that one component. Components never receive the host environment. `Secret<T>` values never appear in logs, errors or `Debug` output.
5. **Narrow process spawning.** `aw:host/process` starts only programs on the hook's `permissions.process` allowlist, matched exactly as written: a bare name is looked up on the host's `PATH` (never one the hook sets), an absolute path is used as it is, and nothing else (`./x`, `..`, spaces) can be granted. Arguments are passed separately; there is no shell interpretation, so `sh -c` needs `sh` granted. A process gets only the variables the hook's `env` grant names, plus the hook's own overlay, which may not set dynamic-loader variables (`LD_*`, `DYLD_*`). Its working directory must be inside a granted directory, symbolic links resolved. Waiting for it is bounded by the hook's call deadline, after which it is killed, and it is killed when the hook drops it or its instance ends. A granted program runs natively with the user's rights, outside the Wasm sandbox, so granting one trusts it.
6. **Network allowlist.** Outgoing HTTP goes only to `host:port` pairs the hook is granted. Redirects to other hosts are refused.
7. **Limits always apply.** Every component runs with a memory cap and a per-call deadline (defaults, or manifest `limits`). A component that exceeds them fails that call; the session continues.
8. **Host paths stay host-side.** State, logs, cache and data directories are never visible to components unless a preopen grants them. Components reach state through `aw:host/state`, the conversation through `aw:host/conversation` and logs through `aw:host/log`.
9. **Tool calls are gated.** The default driver runs a tool call only after the gate stack allows it, and refuses calls to tools that were not offered in the request. The terminal gate decision is `deny`.
10. **Packaged agents are frozen.** A packaged binary uses only its embedded manifest and components; it ignores manifests on disk and exposes only the settings its publisher chose.
11. **No `unsafe` by default.** The host and guest workspaces deny `unsafe_code`. Each exception carries `#[allow(unsafe_code)]` on the smallest scope that needs it and a `// SAFETY:` comment that states the invariant, says who could break it and says why the safe alternative was rejected. Every pull request that adds or changes `unsafe` lists it under "Decisions for review".
12. **The compiled cache is the user's alone.** Loading compiled code runs it natively, outside the sandbox, so aw keeps the compiled cache directory owner-only (`0700` on Unix). A cache on a shared or synced location breaks this rule.

13. **Registries are transport, not trust.** Bytes fetched from a registry are hashed and checked against the digest they were fetched by (the manifest's, the lock's or the release's, else the registry manifest's) before they are cached, compiled or run; mismatched bytes are discarded. aw speaks plain HTTP only to registries on the loopback interface. Credentials from `AW_REGISTRY_AUTH` go only to the registry they name and the token service it points to over HTTPS, and never appear in logs, errors or `Debug` output.
14. **State is per hook.** The host scopes every `aw:host/state` key to the calling hook's manifest name. No hook can read, write, delete or list another hook's state, whatever key it names. On disk, hook names and keys are escaped so that no two names share a file on any file system.
15. **The conversation has one writer by default.** Every hook may read the conversation; only the driver may append to it or replace it. Any other hook writes only with an explicit `conversation = "write"` grant, which `aw add` offers, `aw inspect` shows and `aw check` lists. A refused write fails inside the hook with a designed error (AW0220) and the session continues. Each write is atomic: readers see the conversation before or after it, never part of it.
16. **Status lines are granted.** A hook draws on the terminal only through `aw:host/status`, and only with a `status = N` grant (1 to 8 lines), which `aw add` offers, `aw inspect` shows and `aw check` lists. A call without the grant, or with more lines than granted, is refused whole (AW0222): no part of it is shown and the hook's earlier lines stay. The host removes control characters, so a hook cannot move the cursor, clear the screen or write outside its slot, and it cuts each line to the width.
17. **Names cannot be taken over.** `:` in a hook name is reserved for plugin hooks (`<plugin>:<hook>`). A hook replaces another only with `replace = true` on an entry of the same name, in a layer above it; a name already used below without it is an error (AW0118). A plugin only adds hooks, so it can never replace a default or a user's hook, nor inherit its state.
18. **A newer format is never half-read.** A manifest's `[aw] requires` and its `manifest` version are checked before any other field, and a component's metadata version and `requires` before its permissions, so an old aw refuses what it cannot understand (AW0117, AW0316) instead of ignoring restrictions.

## Trust boundaries

| Party | Trust | Enforced by |
|---|---|---|
| `aw` host | trusted | code review, this document |
| Manifest author (the user) | trusted to grant | grants are explicit and shown by `aw check` |
| Components, plugins, skills, MCP servers | untrusted | Wasm sandbox, grants, limits, gates; a granted program runs outside the sandbox |
| Model output | untrusted | tool calls go through gates; nothing is executed on the host directly |
| Registries | untrusted transport | digests in `aw.lock`, the manifest or the release |

## Reviews
Any change to `aw-engine`'s `Sandbox`, the host interfaces, manifest permission parsing or digest verification gets a security-focused review and tests at the boundary it touches (see `aspec/devops/testing.md`).
