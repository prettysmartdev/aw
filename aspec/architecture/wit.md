# WIT contracts

The WIT packages in `wit/` are the only interface between the host and components. They are designed, versioned and reviewed like a public API.

## Packages

- **`aw:hooks`**: shared types and one interface per hook kind (`driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`, `lifecycle`, `decide`), the `commands` and `settings` interfaces any hook may also export, and the worlds components target: a terminal world (export only) and a middleware world (import and export the same interface) per stackable kind.
- **`aw:host`**: what only the host can provide: `state`, `log`, `process`, `terminal`, `commands`, `model-stacks`, `threads`.
- **WASI 0.3**: `wasi:http`, `wasi:filesystem`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:sockets`, vendored in `wit/deps/`. `wasi:config` has no 0.3 release yet; `wasi:config/store@0.2.0-rc.1` (synchronous functions only) is vendored beside them and is the one non-0.3 interface components may import.

## Component metadata

A component may carry custom sections named `aw:metadata`, in any of its core modules. Each holds one or more JSON objects; the host reads them all and merges them. The SDK's `#[aw::hook(permissions(...))]` and `#[aw::tools(permissions(...))]` write them.

```json
{"permissions": {"http": ["api.anthropic.com:443"], "env": ["LANG"], "fs": [{"guest": "/work", "mode": "rw"}], "process": ["git"]}}
```

`permissions` lists what the component asks for, in the shape of a manifest grant; an `fs` request names only the guest path and mode, since the host path is the user's choice. A request grants nothing: `aw inspect` shows it, `aw add` offers it for the user to accept, and `aw check` compares it with the manifest's grants. The host ignores keys it does not know, so later versions can add fields such as declared settings.

## Rules

1. **WASI 0.3 only.** Interfaces use native `async func`, `stream<T>` and `future<T>`.
2. **Semver.** Adding a function, a variant case at the end, or a new interface is a minor version. Anything else is a major version. The host supports every `aw:hooks` major version it has shipped, with separate bindings per version.
3. **Middleware symmetry.** A stackable kind's middleware world imports and exports the same interface, so any entry can be removed or reordered without changing its neighbours.
4. **No host-specific leaks.** Interfaces describe agent concepts (requests, events, tool calls, decisions), never host internals such as paths, Wasmtime types or CLI details.
5. **Data in, data out.** Structured data crosses as WIT records and variants. JSON strings are used only where the payload is itself JSON by nature (tool arguments, JSON Schema, nested config).
6. **Host interfaces are a last resort.** A new `aw:host` interface needs a short entry below explaining why a component cannot provide it.
7. **The SDK hides bindings.** Every WIT change ships with the matching `aw-sdk` change, so component authors never write against raw bindings.

## Why each host interface exists

| Interface | Why it cannot be a component |
|---|---|
| `state` | Conversation state must outlive any single component so hooks can be swapped mid-session. |
| `log` | Logs from every component must reach one place the host controls, with consistent fields. |
| `process` | Spawning processes needs the host OS; the allowlist must be enforced outside the guest. It is only spawn, standard streams, wait and kill: shells, MCP and policy are components. |
| `terminal` | Raw-mode line editing, terminal size and colour capability belong to the host's terminal. |
| `commands` | The slash-command registry spans every component and the host's own built-ins. |
| `model-stacks` | Calling a named stack chosen at run time needs the host's linker. |
| `threads` | Starting an agent loop needs the host's linker, sandbox and engine, and only the host can hold a thread to the grants of its manifest definition. |

## `aw:host/threads`

Hooks granted `permissions.threads = ["<agent>", …]` may start those agents, as defined by `[[agent]]` entries in the manifest, and talk to them:

```wit
interface threads {
    use aw:hooks/types@0.1.0.{message};

    record agent-info { name: string, describe: string }
    record thread-result { summary: string, messages: list<message> }
    variant event { text(string), tool-call(string), done(thread-result), failed(string) }

    resource thread {
        /// More input for a running thread.
        send: async func(msg: message);
        /// Progress and completion, as they happen.
        events: func() -> stream<event>;
        /// Waits for the thread to finish.
        result: async func() -> result<thread-result, string>;
        cancel: func();
    }

    /// The agents this hook may start.
    agents: func() -> list<agent-info>;
    /// Starts `agent` on `task`. Fails for an agent the hook is not granted,
    /// or when `[aw] max_threads` threads run and the queue is full.
    spawn: async func(agent: string, task: message) -> result<thread, string>;
}
```

A thread is a whole agent: its hooks, gates, limits and grants come from its own resolved manifest and never exceed the parent's (`security.md` rule 14). Nothing is shared between threads except the messages passed through this interface.
