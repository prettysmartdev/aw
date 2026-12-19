# aw 0.2: Put walls around your walls

This was a rough couple of weeks for agent security. On December 8, [Xint](https://xint.io/blog/4-vulnerabilities-that-enabled-a-gvisor-escape) chained four gVisor bugs to get from a malicious container image to root on the host, in gVisor's default configuration. Two days later, [AIR Research Lab](https://www.air.security/blog-posts/ai-hulud) described AI Hulud, a worm that commits agent config files into GitHub repos so that Claude Code, Gemini CLI and Cursor run a credential stealer as soon as someone opens the folder. And on December 15, [Bloom Security](https://bloom.security/blog/skill-rotsquatting) showed that agent skills point at thousands of package names, repos and domains that anyone can now register, a problem they call skill rotsquatting. One sandbox broke, one harness trusted a file it shouldn't have, and one supply chain rotted out from under its users. All of these end in data exfiltration risks that I believe are unacceptable.

One of the main goals of aw is to make problems like this categorically impossible by splitting the harness into compartmentalized hooks, give each hook only what it needs, and have layered enforcement at every stage. v0.2 is about making that true in every layer, and ensuring you know exactly what the agent is doing while it does it.

---

    curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
    export ANTHROPIC_API_KEY=...
    aw

---

## A security audit

While working on this release I used Fable/Astra models to audit aw against the threat model in its own spec: components, plugins, MCP servers, model output, registries and anything in a cloned repo are untrusted. The worst finding was the AI Hulud issue. With no `-m`, aw 0.1 intentionally selected the `./aw.toml` in the directory it started in, so a repo's manifest chose the grants. Worse, that manifest could point aw's compiled-code cache into the repo itself, and aw would load precompiled code from it. Bad!

In v0.2, a manifest you didn't choose is shown, with what it adds to the defaults, and aw asks `Trust this manifest? [y/N]` before it fetches, writes or runs anything. It asks again any time a change widens it, and `aw trust` lets you read and approve one without running it. Manifests can no longer move the cache, and a cached file loads only if you own it and nobody else can write it.

<!-- screenshot: the Trust this manifest? prompt in a cloned repo -->

Every other finding is fixed too. Adding a gate, or changing the config of a hook that can start programs, now asks you like any other widening change. A plugin listed for its skills no longer brings hooks you didn't name. Two hooks can't offer the same tool name, so a new one can't stand in for a tool you trust. Escape sequences can't redraw the approval prompt, and keys typed ahead can't answer it. And a hook can no longer make aw itself hold memory far beyond the hook's own limit. The release binaries and components now carry build-provenance attestations, too.

## The aw host enforces every grant

0.1 had two places where a component was trusted to police itself: one tool checked its own scheme grants, and the driver was the one sending tool calls to the gate. Both are gone. aw enforces every grant itself, and every tool call goes through the gates before any tool runs, whichever component makes it. Nested hook config is checked when the manifest loads, and a misspelt secret reference is an error instead of quietly becoming a string.

## Seeing what the agent does

The approval prompt now shows every argument, so `gh` is `gh repo delete prettysmartdev/aw` and not just `gh`. Each tool call is drawn the moment it starts, its last few lines of output stream underneath while it runs, and Ctrl-C kills it at once. You can keep typing during a turn; your messages are queued and the driver takes them between tool steps. And when the agent adds a tool to its own manifest, it can use it in the same turn.

<!-- screenshot: a cargo test call streaming its output under the tool line -->

## What doesn't change

A granted program or shell tool still runs natively with your rights (as intended), and Wasmtime is "only software" too. aw doesn't and isn't meant to replace the sandbox around your agent; it's layered protection at the harness layer, so a compromised tool gets that tool's grants and not the whole harness's.

---

The [release notes](https://github.com/prettysmartdev/aw/releases/tag/v0.2.0) have every change, including what breaks. The code, the docs and the issue tracker are on GitHub, and feedback, issues and contributions are very welcome.
https://github.com/prettysmartdev/aw
