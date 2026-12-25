# Getting started

aw runs agents built entirely from WebAssembly components. This guide installs aw, sets up your first agent and starts a chat with it. You need an API key for a model provider, such as Anthropic or OpenAI, or a local [Ollama](03-manifests.md#ollama) server.

## Install

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
```

The installer downloads the latest release for your platform, checks it against the release's `SHA256SUMS`, and asks where to put `aw`: `~/.local/bin`, or `/usr/local/bin` with `sudo`. Run it again to upgrade. In a script or a Dockerfile, `CI=true` or `-y` (`… | sh -s -- -y`) installs to `~/.local/bin` without asking.

Or download the archive for your platform from [Releases](https://github.com/prettysmartdev/aw/releases), check it against `SHA256SUMS`, and put `aw` on your `PATH`. Releases are built for Linux and macOS on x86_64 and aarch64. The Linux binaries are static; the macOS ones need only the system libraries.

Every archive of a release after 0.1.0 has a build-provenance attestation, which shows that the release workflow of the aw repository built it. `SHA256SUMS` only shows that the download is intact. To verify an archive with the [GitHub CLI](https://cli.github.com):

```sh
gh attestation verify aw-<version>-<target>.tar.gz --repo prettysmartdev/aw
```

## Start your first agent

```sh
export ANTHROPIC_API_KEY=...
aw
```

The first time, `aw` sets up an agent by asking up to four questions: which provider to use, which of its models, whether the agent may edit files in the current directory (and in any you name with [`--add-dir`](02-chatting.md#working-in-more-directories)), and whether it may add hooks and change its own setup. It saves the answers as `manifests/default.toml` in the [aw home](07-command-reference.md#the-aw-home), then starts a chat. To answer the questions again, or to set up another agent, run `aw init` (`aw init --global work` saves `manifests/work.toml`, which `aw run work` runs).

If you let the agent edit files, it also follows the project's instructions: when the directory you start aw in has an `AGENTS.md`, its text goes in front of the system prompt, and an edit to it applies from the next request. Without one, nothing changes. aw never changes a manifest you already have; [add the hook](03-manifests.md#prompts-from-files) to one without it.

The first run fetches aw's components from `ghcr.io/prettysmartdev` and compiles them, one spinner line each, then prints `Ready`. Later runs use the cache and start at once.

## Talk to it

Type a message and press **Enter**. Before the agent runs a tool, the default gate asks you: **y** runs the call, **n** refuses it, **a** allows that tool for the rest of the session. **Ctrl-C** stops a turn; **Ctrl-D** or `/quit` ends the chat. [Chatting with an agent](02-chatting.md) covers the rest.

For a single answer, without a chat:

```sh
aw run -p "summarise README.md"
```

## Look at what you built

```sh
aw check
```

`aw check` validates the manifest and lists every hook with what it asks for and what it is granted. Open the manifest it names: it holds only a model, the tools you said yes to and, with the file tools, the hook that reads `AGENTS.md`. Everything else (the loop, input, context, the gate, the terminal UI) comes from aw's [default hooks](03-manifests.md#default-hooks).

## Next steps

- [Concepts](01-concepts.md) explains hooks, stacks, grants and sessions.
- [Manifests](03-manifests.md) shows how to add, replace and stack hooks, and how to [prepare a container image](03-manifests.md#preparing-a-container-image).
- [Writing hooks](05-writing-hooks.md) builds a component of your own.
- [Command reference](07-command-reference.md) lists every command and flag.

[Back to contents](contents.md) · [Next: Concepts →](01-concepts.md)
