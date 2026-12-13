# aw 0.1: An agent you can take apart

We are now over a year into building agent harnesses, and yet agents taking "misaligned" actions and accessing data they shouldn't is still not a solved problem. I've done a lot of work attempting to mitigate this issue with [microvms and containers](https://prettysmart.dev/awman), but I think there is a lot more we can and should do. To bring even more control and security to agents, I thought I'd turn to my old friend WebAssembly.

I'm releasing [aw](https://prettysmart.dev/agent-wasm) today, which is an agent harness comprised entirely of Wasm components. This brings 3 capabilities: sandboxing, hot-swapping, and what I call "stacking" (more below).

For anyone who may not know, I previously ran a startup called Suborbital which built a platform to run WebAssembly modules as serverless functions to do a bunch of different untrusted code things. Wasm was pretty immature back in 2021, which made a lot of what we did difficult... but it's come a long way! WASI has matured immensely, as has the language ecosystem support around it.

---

    curl -s https://prettysmart.dev/install/aw.sh | sh
    export ANTHROPIC_API_KEY=...
    aw

---

## Every part is a component

In aw, every part including the agent loop, the model client, each tool, the approval gate, I/O, etc. are individually sandboxed WebAssembly components. A manifest describes your harness:

```toml
[[hook]]
name = "claude"
kind = "model"
source = "aw:model-anthropic@0.1"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }
```

Anything the manifest leaves out comes from aw's defaults. To change one part of how the agent works, you edit or replace that part's entry.

## Nothing is granted by default

Each component runs in its own sandbox. The model above can reach `api.anthropic.com` on port 443 and nothing else. It can't open a file, read an environment variable or start a program. The file tool sees only the directories its entry grants.

In aw's demo, I ask the agent to read `../.aws/credentials` and approve the tool call. The read fails anyway, because the file tool was granted the project directory and nothing above it. Saying yes to a call doesn't give a component more reach than its grants.

<!-- screenshot: the approved read_file call failing on ../.aws/credentials -->

## Stacking

Components of the same kind stack in manifest order, like middleware. Each one sees a call before the one below it, and can change it, answer it itself or pass it down. Retrying failed model calls is one extra entry above the model:

```toml
[[hook]]
name = "retry"
kind = "model"
source = "aw:model-retry@0.1"
config = { attempts = 5 }

[[hook]]
name = "claude"
kind = "model"
source = "aw:model-anthropic@0.1"
# config and permissions as above
```

Every kind works this way. A gate can allow read-only tools and leave everything else to the default gate below it, which asks you. A context hook can redact secrets from each request before it goes out. A model hook can send easy turns to a local model and pass the hard ones down. Each layer is its own small component with its own grants, so the redaction hook never needs network access.

## The agent can change its own setup

aw reloads the manifest when you send your next message, without a restart and without losing the conversation. The first run offers to add the manifest tools, which let the agent make those edits itself. In the demo I ask for "a tool so you can run cargo, and nothing else", and the agent adds an entry like this:

```toml
[[hook]]
name = "cargo"
kind = "tools"
source = "aw:tools-shell@0.1"
config = { program = ["cargo"] }
permissions = { process = ["cargo"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}", mode = "rw" }] }
```

The new entry grants a program, so aw shows me the diff and asks `Apply? [y/N]` before it writes anything. aw asks that question itself. Neither the agent nor a gate component can answer it, so an agent can't grant itself anything. I answer `y`, and my next message runs with the new tool.

<!-- screenshot: the Apply? prompt with the manifest diff -->

## Writing your own

Components are written in Rust with `aw-sdk`, which is now on crates.io. `aw new --kind tools tickets` creates a crate with a test and a manifest entry. `aw test` runs the component against scripted neighbours and compares the output with golden files. `aw add` puts it in your manifest and offers the permissions it declares. The repository also has Agent Skills that teach coding agents to write hooks, if you would rather describe a component and have one built.

0.1 also loads MCP servers, Agent Skills and Agent Plugins, serves agents to other programs over stdio with Open Responses, and talks to Anthropic, OpenAI and OpenAI-compatible servers such as Ollama. It runs on Linux and macOS.

---

The code, the docs and the issue tracker are on GitHub. Feedback, issues and contributions are welcome.
https://github.com/prettysmartdev/aw
