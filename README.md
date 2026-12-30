<p align="center">
  <img src="docs/assets/brand/aw-banner.svg" width="640" alt="aw: hot-swappable agent harness">
</p>

<p align="center">
  <a href="https://github.com/prettysmartdev/aw/actions/workflows/ci.yml"><img src="https://github.com/prettysmartdev/aw/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/prettysmartdev/aw/releases/latest"><img src="https://img.shields.io/github/v/release/prettysmartdev/aw?label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/status-beta-blue" alt="Status: beta">
</p>

# aw - hot-swappable agent harness

`aw` (agent-wasm) is an agent harness where each part (the agent loop, model client, tools, context builder, etc.) is an individually sandboxed, hot-swappable component you can reorder, stack, or replace, even mid-session. No component gets file access, network access, env vars or processes unless you grant it.

aw is built on WebAssembly (WASI 0.3): see [how it works](#how-it-works).

If you want an agent that does something weird (talks to one specific internal API, uses a model nobody else supports, approves tool calls based on the phase of the moon, etc), you write or swap one small component and keep the rest.

<p align="center">
  <img src="docs/assets/demo.gif" width="640" alt="aw refusing a read outside the project, then adding a cargo-only tool to its own manifest after you approve it">
</p>

## Things you can build

- A coding agent with a shell tool limited to `cargo` and `git`.
- A model router that answers easy turns with a local model, and passes hard ones to a strong one.
- A gate that asks a decision model whether a tool call is safe and only prompts you when it is unsure.
- A plan mode that allows only reading except for one file.
- A run that survives a kill: every model and tool call is recorded with a service you run, and replayed when the run starts again.
- A context filter that shows the model 10 random tools from your MCP list, just for chaos.

## Install

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
```

<details>
<summary>Installer details and other ways to install</summary>

The installer downloads the latest release for your platform, checks it against the release's `SHA256SUMS`, and asks where to put `aw`: `~/.local/bin`, or `/usr/local/bin` with `sudo`. Run it again to upgrade. In a script or a Dockerfile, `CI=true` or `-y` (`… | sh -s -- -y`) installs to `~/.local/bin` without asking.

Or download the archive for your platform from [Releases](https://github.com/prettysmartdev/aw/releases), check it against `SHA256SUMS`, and put `aw` on your `PATH`. The Linux binaries are static; the macOS ones need only the system libraries.

Every archive of a release after 0.1.0 has a build-provenance attestation, which shows that the release workflow of this repository built it. `SHA256SUMS` only shows that the download is intact. To verify an archive with the [GitHub CLI](https://cli.github.com):

```sh
gh attestation verify aw-<version>-<target>.tar.gz --repo prettysmartdev/aw
```

</details>

```sh
export ANTHROPIC_API_KEY=...
aw            # first run asks for a provider, then starts a chat
```

aw pulls its components from `ghcr.io/prettysmartdev` on first use and caches them by digest.

## How it works

aw's agent loop, model client, tools, context builder, approval gates, output, etc. are all WASI v0.3 components that can be removed, reordered, stacked, swapped, or forked. The `aw` binary loads the components from a `manifest.toml`, links them, configures each one’s sandbox, and runs the `driver` component, which orchestrates whatever agent loop it defines. The components are hot-swappable mid-session so your harness can be tweaked and reworked on the fly.

### Manifest

```toml
# ~/.aw/manifests/default.toml
[aw]
manifest = 1

[[hook]]
name = "claude"
kind = "model"
source = "aw:model-anthropic@0.3"
config = { model = "<model-id>", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }

[[hook]]
name = "files"
kind = "tools"
source = "aw:tools-fs@0.3"
permissions.fs = [{ host = "{cwd}", mode = "rw" }]
```

Anything you leave out (driver, input, context, gate, prompt, output) uses aw's default component (or can be removed). Hooks of the same kind **stack** in manifest order, so one `model` component can wrap another (like middleware) to add retries, caching, redaction, routing, or any other custom functionality you may dream up. 

Components get no file access, network access, env vars or processes unless their entry grants them. A granted shell or program resource runs natively with your rights, outside the sandbox, so grant only programs you trust. Components are local files (`path`) or OCI references (`source`), pinned by digest in `aw.lock`.

### Hook kinds

| Kind | Does | aw's components |
|---|---|---|
| `driver` | runs the loop | `aw-driver-default` |
| `input` | reads user turns | `aw-input-stdin`, `aw-openresponses` |
| `context` | builds each model request | `aw-context-basic`, `aw-context-compact`, `aw-context-system`, `aw-openresponses`, `aw-journal` |
| `model` | calls an LLM, streams events | `aw-model-anthropic`, `aw-model-openai`, `aw-model-retry`, `aw-journal` |
| `tools` | lists and runs tools | `aw-tools-fs`, `aw-tools-shell`, `aw-mcp`, `aw-journal` |
| `gate` | allows or denies tool calls | `aw-gate-ask` |
| `prompt` | asks the user yes/no and choice questions | `aw-output-cli`, `aw-openresponses` |
| `output` | shows the stream and the session's events: turns, tool calls, errors | `aw-output-cli`, `aw-openresponses` |

`aw -s` serves an agent to another program over stdin and stdout. You can use a component like `aw-openresponses` to speak any protocol such as OpenResponses over that interface. See [Serving an agent over stdio](docs/02-chatting.md#serving-an-agent-over-stdio).

Interfaces are WIT, on WASI 0.3. See [`wit/`](wit/) and [WIT interfaces](docs/06-wit-interfaces.md).

### Writing a hook

```rust
use aw::http::{HttpError, Request};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
struct Query {
    /// Ticket ID, e.g. "OPS-1234".
    id: String,
}

#[derive(Deserialize)]
struct Tickets;

#[aw::tools(permissions(http = ["tracker.internal:443"]))]
impl Tickets {
    /// Fetch a ticket from the internal tracker.
    async fn ticket(&self, q: Query) -> Result<String, HttpError> {
        let url = format!("https://tracker.internal/api/{}", q.id);
        Request::get(url).send().await?.into_body().text().await
    }
}
```

```sh
aw new --kind tools tickets   # crate, test case, manifest entry
aw test                       # run against scripted neighbours, compare golden files
aw add target/wasm32-wasip3/release/tickets.wasm   # add to your manifest, grant what it asks for
```

[`skills/`](skills/) includes several Agent Skills, published as standard Agent Plugins that teach coding agents to write hooks. [Writing hooks](docs/05-writing-hooks.md) covers the rest.

## Commands

```text
aw                  chat with the default agent
aw run <name>       chat with ~/.aw/manifests/<name>.toml
aw run -p "..."     one-shot, prints the answer
aw --resume last    carry on the last session here
aw --fork           keep the agent's manifest edits in a new manifest
aw ls               list named manifests, or sessions to resume
aw init / add       create a manifest / add a component to one
aw check            validate a manifest, list every grant
aw inspect <c>      show a component's hook kinds, imports and requested permissions
aw update           re-pin components
aw trust            approve a project's aw.toml without running it
aw new / test       build and test hooks
aw cache / explain  free cache space / explain an error code
```

## Docs

The [documentation](docs/contents.md) is a set of guides to read in order:

1. [Getting started](docs/00-getting-started.md)
2. [Concepts](docs/01-concepts.md)
3. [Chatting with an agent](docs/02-chatting.md)
4. [Manifests](docs/03-manifests.md)
5. [Capabilities and limits](docs/04-capabilities-and-limits.md)
6. [Writing hooks](docs/05-writing-hooks.md)
7. [WIT interfaces](docs/06-wit-interfaces.md)
8. [Command reference](docs/07-command-reference.md)
9. [Error reference](docs/08-error-reference.md)
10. [How aw compares](docs/09-comparisons.md)
11. [The journal protocol](docs/10-journal-protocol.md)

## Project status

The project is very early, and v0.1 was 85% vibecoded (with a lot of human review). It shouldn't be used for anything you care about. v0.2 had its first security audit, and its findings are fixed. Future versions will bring better and more efficient tests, more security reviews, and a more structured "agentic engineering" approach. The main first milestone will be getting to the point where aw can reliably used to build itself. After that, stabilizing the WIT interfaces, further reducing the size of the aw host binary, measuring a baseline of performance and planning improvements therein, and determining a good approach for managing 3rd party components safely. Please feel welcome to file issues, contribute, and send any feedback you may have!

## Release security

Every release is built and published by GitHub Actions in this repository, not from anyone's machine:

- The jobs that publish run in a protected `release` environment and wait for a maintainer's approval.
- The SDK crates (`aw-sdk-macros`, `aw-sdk`, `aw-provider-anthropic`, `aw-provider-openai`) publish to crates.io only through trusted publishing; no API token can publish them.
- Every release archive and component carries a GitHub build-provenance attestation: `gh attestation verify <file> --repo prettysmartdev/aw` checks one. Each binary pins every default component it loads by SHA-256.
- Releases are immutable: once published, a release's tag and assets can't be changed or deleted. `main` and the `v*` release tags are protected.
- Report a vulnerability privately, as [`SECURITY.md`](SECURITY.md) describes.

## For contributors:

- Design: [`aspec/`](aspec/)
- Security rules: [`aspec/architecture/security.md`](aspec/architecture/security.md)
- Contributing: [`AGENTS.md`](AGENTS.md), with `make setup`, `make build`, `make guest` and `make check`

Apache-2.0
