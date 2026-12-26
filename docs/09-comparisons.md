# How aw compares

Other projects also run agents, or parts of agents, as WebAssembly. This page compares aw with the closest of them, so you can tell which one fits what you are building. Each entry describes the project from its own repository and documentation as of December 2026. They all move quickly, so check their current docs before relying on a detail.

In short: aw is a local CLI harness in which every step of the agent loop is a WASI 0.3 component you can replace, wrap or stack, and the host holds no loop, model, tool or policy code of its own.

| | aw | [Cosmonic Agent SDK](#cosmonic-agent-sdk) | [Wassette](#wassette) | [AgentWOS](#agentwos) | [Golem](#golem) | [Spin and wasmcp](#spin-and-wasmcp) |
|---|---|---|---|---|---|---|
| What it is | Agent harness (CLI) | Agent contract and reference harnesses | MCP tool runtime, plus an experimental agent mode | Experimental agent OS | Durable agent runtime | Serverless framework and MCP kit |
| What is a component | Each step of the loop | The whole loop, and each tool | Each tool, or a whole agent in ACP mode | Each agent, tool, model client and control | Each agent | Each function or MCP feature |
| WASI | 0.3 | 0.3 | 0.2 | 0.2 | earlier than 0.3 | 0.2; 0.3 in progress |
| Runs on | Your terminal | Cosmonic Desktop, Kubernetes | Any MCP or ACP client | Native host or browser | Golem server or cloud | Spin, the edge, Kubernetes |

## Cosmonic Agent SDK

[cosmonic-labs/agent-sdk](https://github.com/cosmonic-labs/agent-sdk) defines `cosmonic:agent`, a WIT package that agents, tools and hosts are built against. It also has reference harnesses: a minimal Rust agent, and ports of the Codex and Pi agent loops. An agent harness is one component that exports `run`. The host makes the model calls, keeps the session, dispatches tools and owns approvals. Any component that exports an ordinary WIT interface can serve as a "typed tool", with its JSON schema derived from the WIT. Agents run on Cosmonic Desktop and on Cosmonic Control on Kubernetes, both built on wasmCloud.

| | aw | Cosmonic Agent SDK |
|---|---|---|
| Loop | Split into eight hook kinds that stack as middleware | One harness component; it is replaced whole |
| Model calls and keys | A model component, granted the provider's host and the key | The host; the agent sees only a model alias and never a key |
| Tools | `tools` hooks: built-in, shell, MCP bridge | Typed tools from any WIT interface, plus MCP bridges |
| Approvals | `gate` components you can swap, which the host applies to every tool call | Held at the host's gates |
| Subagents | Not yet | `spawn`, `session-tree` and `mailbox` (unstable) |
| Native programs | Allowlisted, outside the sandbox | No interface for them |
| Host | The `aw` binary | Cosmonic Desktop, Cosmonic Control, or your own host for the contract |

## Wassette

[microsoft/wassette](https://github.com/microsoft/wassette) is a Rust MCP server on Wasmtime. It loads WebAssembly components, often from OCI, and presents their WIT functions as MCP tools to clients such as Claude Code, Copilot or Codex CLI. Permissions are deny-by-default and set through policy files. They can also be granted at run time, including by asking the agent. An experimental `wassette acp` mode runs the agent itself as a chain of components behind the Agent Client Protocol. That mode is the closest Wassette comes to aw's design.

| | aw | Wassette |
|---|---|---|
| Role | The agent harness itself | Tools for someone else's agent; the agent itself in ACP mode (experimental) |
| Tool definition | aw's `tools` WIT interface | Any component's exported WIT functions |
| Grants | Only in the manifest, never widened at run time | Policy files, CLI, or MCP tools the agent can call to request grants |
| Front end | Built-in terminal chat | The MCP or ACP client (editor, CLI) |
| WASI | 0.3 | 0.2 |
| Status | Early | Early ("not production ready") |

## AgentWOS

[ismaelfaro/AgentWOS](https://github.com/ismaelfaro/AgentWOS) is an experimental "operating system for agents". Agents, tools, model clients and "OS controls" are each a WASM component with its own WASI context. A Rust host on Wasmtime mediates and logs every call between them. Controls see every action and can allow, change or block it. The same components also run in a browser. Its examples include a CLI coding harness in which a lead agent delegates to small expert agents.

| | aw | AgentWOS |
|---|---|---|
| Unit | Hooks of one agent's loop | Many agents that message each other through the host |
| Policy | `gate` hooks before tool calls | Control components that see every action |
| Model access | A model component with an `http` grant | An LLM-call component, the only one with network access |
| Browser | No | Yes, components transpiled with `jco` |
| WASI | 0.3 | 0.2 (`wasm32-wasip2`) |
| Focus | A daily-use harness, with designed errors and UX | Research and demos |

## Golem

[Golem](https://golem.cloud/) is an open-source durable runtime for agents written in Rust, TypeScript, Go or MoonBit and compiled to WebAssembly. Every agent runs in its own instance, keeps its state between calls, and journals each external effect in an operation log. After a crash it replays the log and resumes without repeating side effects. Its `golem-ai` crates give agents model and tool access as libraries inside the agent.

| | aw | Golem |
|---|---|---|
| Purpose | Running one agent interactively | Hosting many long-lived agents as a service |
| State | Conversation and hook state in `aw:host` interfaces; any hook can be swapped mid-session | The whole instance made durable by replaying its oplog |
| Loop | Composed from hooks | Your own code in one agent component |
| Model access | Swappable `model` hook | Libraries in the agent (`golem-ai`) |
| Deployment | A local binary | Golem server or Golem Cloud |

## Spin and wasmcp

[Spin](https://spinframework.dev/) is a CNCF framework for serverless WebAssembly apps, which Fermyon (now part of Akamai) started. Each component declares its outbound hosts, files and key-value stores in `spin.toml`. Fermyon shows how to package agents built with the OpenAI Agents SDK as Spin components. [wasmcp](https://spinframework.dev/blog/mcp-with-wasmcp) composes separate components into one MCP server binary.

| | aw | Spin and wasmcp |
|---|---|---|
| Purpose | An agent harness | A general app and MCP server platform |
| Agent loop | Hooks, with a default driver | Your own code (for example the OpenAI Agents SDK) inside a component |
| Composition | Hook stacks linked by the host at run time | Components composed into one binary, or wired by `spin.toml` |
| Grants | Per-hook manifest grants | Per-component `spin.toml` declarations |
| Runs on | The terminal | HTTP triggers locally, on the edge, or on Kubernetes |

[← Error reference](08-error-reference.md) · [Back to contents](contents.md) · [Next: The journal protocol →](10-journal-protocol.md)
