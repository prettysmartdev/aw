# Concepts

These are the pieces you will meet as you use aw. Start with [Getting started](00-getting-started.md) if you have not run an agent yet.

## The host and the components

aw has two sides. The `aw` binary is the **host**: it reads a manifest, fetches and verifies components, links them, gives each its sandbox and runs the CLI. Everything the agent does is a **component**: a WASI 0.3 WebAssembly component, compiled for `wasm32-wasip3`. The host holds no agent loop, model client, tool or approval policy of its own, so any of them can be swapped for another component.

Components and the host meet only through the WIT interfaces in [`wit/`](../wit), described in [WIT interfaces](06-wit-interfaces.md).

## Hooks and kinds

A **hook** is one component instance in an agent, named in the manifest. Every step of the agent loop is a **kind** of hook:

| Kind | Does | aw's components |
|---|---|---|
| `driver` | runs the loop | `aw-driver-default` |
| `input` | reads user turns and handles slash commands | `aw-input-stdin` |
| `context` | builds each model request | `aw-context-basic`, `aw-context-compact`, `aw-context-system`, `aw-journal` |
| `model` | calls an LLM and streams its answer | `aw-model-anthropic`, `aw-model-openai`, `aw-model-retry`, `aw-journal` |
| `tools` | lists and runs tools | `aw-tools-fs`, `aw-tools-shell`, `aw-mcp`, `aw-journal` |
| `gate` | allows or denies each tool call | `aw-gate-ask` |
| `prompt` | asks the user yes/no and choice questions | `aw-output-cli` |
| `output` | shows the answer as it streams, and the session's events | `aw-output-cli` |

A component joins every kind it exports, so one instance can serve several kinds: the default `ui` hook is `aw-output-cli` serving both `output` and `prompt`. A manifest has exactly one driver.

## Manifests and default hooks

A **manifest** (`aw.toml`, or a named manifest in the aw home) lists an agent's hooks: which component each runs, its config, and what it may touch. aw adds its **default hooks** (driver, input, context, gate and UI) beneath the manifest's own, so a manifest needs only a model and the tools it offers. A hook named like a default, with `replace = true`, takes its place; `[aw] remove` drops one. See [Manifests](03-manifests.md).

Components come from a local file (`path`) or a registry (`source`, such as `aw:tools-fs@0.2` or any `oci://` reference). Each is pinned by its SHA-256 digest in the manifest's lock file, so it cannot change under you.

## Stacks and middleware

Hooks of one kind **stack** in manifest order. A **middleware** hook imports and exports the same interface: aw links its import to the next hook of the stack, so it can wrap what is below it. An `aw-model-retry` hook above a model retries its failures; an `aw-journal` hook above the model and tools hooks [records their calls](03-manifests.md#restarting-a-killed-run), so a killed run can start again; a context hook above another can filter what it builds. When a stack runs out, a built-in answer ends it; for a gate, that answer is deny.

A kind can have several named stacks. A hook that calls another kind uses that kind's `main` stack, or the one its `uses` names, so a compaction hook can summarise with a cheaper model than the one you chat with. `uses` covers only kinds the hook does not join itself: a middleware always passes calls of its own kind to the next hook of its own stack.

## Tool calls and gates

aw sends every tool call through the gates before any tool runs, whichever hook makes it. The driver calls the head of the tools stack; aw first asks the head of the gate stack (the main one, or the one the calling hook's `uses` names) and runs the call only if the gates allow it. A gate may change the call's arguments, but not the tool it calls. When the gates deny the call, or there is no gate, the hook that made it gets `denied` with the reason and no tool runs. The driver never asks the gates itself.

All the policy is in the gates: aw itself refuses only a call to a tool the stack does not list, a gate's answer that names another tool, and a call from a gate, prompt or output hook that is not also a tools hook. Context, input, model, driver and tools hooks may call tools; a call from any hook but the driver reaches the gates with that hook's name as its `origin`, and when refused it is logged and shown as a refused tool call naming the hook.

A tools middleware passes on the call it was given without asking the gates again, so the gates judge each call once. If it changes that call or makes another, such as a code-mode tool that runs several, aw sends that call through the gates too, with the middleware as its `origin`.

## Grants

Every hook starts with nothing: no files, no network, no environment variables, no programs, no terminal. It gets exactly what its manifest entry grants in `permissions`, and nothing (settings, commands, other hooks) can widen a grant. Components can say what they need; `aw add` asks before granting it and `aw check` lists every grant. Memory and computing time are capped per hook by `limits`. See [Capabilities and limits](04-capabilities-and-limits.md).

A granted program (`process`) runs natively with your rights, outside the sandbox, so grant only programs you trust.

## Sessions and state

A **session** is one run of an agent. The conversation lives in the host (`aw:host/conversation`), not in any component, and so does each hook's own state (`aw:host/state`). Any hook can be restarted or swapped without losing the session. Every hook reads the conversation; only the driver writes it, unless a hook is granted `conversation = "write"`, as compaction is.

Each session has an id, printed when the chat ends. Its conversation, state and log are kept under that id in the [aw home](07-command-reference.md#the-aw-home).

## Errors

Every failure aw shows has a stable code (such as `AW0213`), a one-line message, the manifest location when there is one, and a fix. `aw explain <code>` explains a code at length; [Error reference](08-error-reference.md) lists them all.

[← Getting started](00-getting-started.md) · [Back to contents](contents.md) · [Next: Chatting with an agent →](02-chatting.md)
