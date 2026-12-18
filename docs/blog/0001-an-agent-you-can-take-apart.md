# Agent trust is a real problem, so I built a harness you can take apart

We are now over a year into building agent harnesses, and yet agents taking "misaligned" actions and accessing data they shouldn't is still not a solved problem. I've done a lot of work attempting to mitigate this issue with [microvms and containers](https://prettysmart.dev/awman), but I think there is a lot more we can and should do. To bring even more control and security to agents, I thought I'd turn to my old friend WebAssembly.

I'm releasing [aw](https://prettysmart.dev/agent-wasm) today, which is an agent harness comprised entirely of Wasm components. This brings 3 capabilities: sandboxing, hot-swapping, and what I call "stacking" (more below).

The sandboxing aspect is very important, and it was the initial reason I started this project, but it's not the fun part. Hot-swapping entire parts of your harness has some really exciting implications; you can change the interface, add a tool, tweak the permission gate or the context builder in the middle of a conversation, and aw picks it up at the next turn without a restart and without losing the conversation. You can even give the agent permission to edit its own harness mid-run.

---

    curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
    export ANTHROPIC_API_KEY=...
    aw

---

## Every part is a component

In aw, every part including the agent loop, the model client, each tool, the approval gate, I/O, etc. are individually sandboxed WebAssembly components. A manifest describes your harness, which aw loads and dynamically links at runtime:

```toml
[[hook]]
name = "claude"
kind = "model"
source = "aw:model-anthropic@0.1"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }
```

The available hook types are: `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt` and `output`.

## Nothing is granted by default

Each component runs in its own sandbox. The model above can reach `api.anthropic.com` on port 443 and nothing else. It can't open a file, read an environment variable or start a program. The file tool sees only the directories its entry grants.

The Wasm sandbox (Wasmtime) puts a very strict boundary on what aw's guest components can access, and it is deny-by-default so even if you press 'y' for the 20th time on an approval and accidentally tell the model it can read your prod cluster credentials, it will still be blocked by the sandbox since those files were never granted to it.

<!-- screenshot: the approved read_file call failing on ../.aws/credentials -->

## Stacking

Components of the same kind stack in manifest order, like middleware. Each hook in each stack is able to act on the current turn before calling the next one, so each one can change it, answer itself or pass it down the stack. Retrying failed model calls is one extra entry above the model:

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

aw reloads the manifest when it changes at each turn, without a restart and without losing the conversation. There are an optional set of `manifest` tools which let the agent discover and learn about its manifest and make those edits itself (with your permission). So you can ask for "a tool that lets you run cargo, and nothing else", and the agent adds an entry like this:

```toml
[[hook]]
name = "cargo"
kind = "tools"
source = "aw:tools-shell@0.1"
config = { program = ["cargo"] }
permissions = { process = ["cargo"], env = ["PATH", "HOME"], fs = [{ host = "{cwd}", mode = "rw" }] }
```

The new entry grants a program (which is statically classified at runtime as "widening permissions"), so aw shows the manifest diff and asks `Apply? [y/N]` before it writes anything. aw asks that question itself; neither the agent nor any component can answer it, so an agent can't grant itself anything. Answering 'y' allows my next message to run with the new tool.

<!-- screenshot: the Apply? prompt with the manifest diff -->

## Writing your own

Components are written in Rust with `aw-sdk`, which is now on crates.io. `aw new --kind tools tickets` creates a crate with a test and a manifest entry. `aw test` runs the component against scripted neighbours and compares the output with golden files. `aw add` puts it in your manifest and offers the permissions it declares. A component can also add to aw's interface: settings it declares become command-line flags and slash commands (that's where `aw-model-anthropic`'s `--model` and `/model` come from), and it can offer slash commands of its own that run its code. The repository also has Agent Skills that teach coding agents to write hooks, if you would rather describe a component and have one built.

0.1 includes components that can load MCP servers, Agent Skills and Agent Plugins. It can also serve agents to other programs over stdio with an Open Responses component. It can use Anthropic and OpenAI shaped APIs including Ollama and others. It runs on Linux and macOS.

For anyone who may not know, I previously ran a startup called Suborbital which was a platform that ran WebAssembly modules to do a bunch of untrusted code things (which is a fun coincidence because agents do untrusted things!). Wasm was pretty immature back in 2021, which made a lot of what we did difficult... but it's come a long way! WASI has matured immensely, as has the language ecosystem support around it. I'm happy to be working with it again, it's been a while.

---

The code, the docs and the issue tracker are on GitHub. Feedback, issues and contributions are very welcome, but I'm most excited to see what weird things you could do with this!
https://github.com/prettysmartdev/aw
