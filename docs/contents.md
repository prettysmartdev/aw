# aw documentation

Start with [Getting started](00-getting-started.md). The guides then follow in order, from running an agent to building your own hooks; the references are for exact syntax, flags and error codes.

## Learn the basics

1. [Getting started](00-getting-started.md): install aw, set up an agent and chat with it.
2. [Concepts](01-concepts.md): hooks, kinds, stacks, grants and sessions.
3. [Chatting with an agent](02-chatting.md): typing, slash commands, live tool output, approving tool calls, stopping, one-shot prompts and serving an agent to other programs over stdio.

## Build agents

4. [Manifests](03-manifests.md): add, replace and stack hooks; default hooks and their settings; layers, Agent Plugins, the lock file and preparing a container image.
5. [Capabilities and limits](04-capabilities-and-limits.md): what a hook gets without grants, every grant, limits and fetching.

## Write hooks

6. [Writing hooks](05-writing-hooks.md): build, test and add a component with `aw-sdk`.
7. [WIT interfaces](06-wit-interfaces.md): the contracts between hooks and the host, for reading what crosses the boundary or writing components in other languages.

## Reference

8. [Command reference](07-command-reference.md): every command, flag and environment variable, files and locations. Generated from the command catalogue.
9. [Error reference](08-error-reference.md): every error code and its fix. Generated from the error table.

## More

10. [How aw compares](09-comparisons.md) with similar WebAssembly agent projects.
11. [The journal protocol](10-journal-protocol.md): write the service that records an agent's calls and lets a killed run start again.
12. [Release notes](releases/): what each release changed.
13. [Blog](blog/): posts about each release.

Contributing to aw? See [`AGENTS.md`](../AGENTS.md) and the authoritative specs in [`aspec/`](../aspec/).
