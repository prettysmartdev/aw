# aw 0.1: An agent you can take apart

Most agent harnesses are one program. To make one behave a little differently, say to call a model nobody else supports or approve tool calls by your own rules, you fork the whole thing or wait for an extension point that fits. I wanted an agent where I could replace any one piece and keep the rest, and where no piece could touch my machine unless I let it. aw is that agent, and 0.1 is its first release.

---

    curl -s https://prettysmart.dev/install/aw.sh | sh
    export ANTHROPIC_API_KEY=...
    aw

---

## Every part is a component

In aw, the agent loop, the model client, each tool, the approval gate and the terminal UI are separate WebAssembly components. A manifest lists the ones you want:

```toml
[[hook]]
name = "claude"
kind = "model"
source = "aw:model-anthropic@0.1"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }
```

Anything the manifest leaves out comes from aw's defaults. Components of the same kind stack, so a retry component can wrap the model, and a compaction component can summarise old turns before each request. To change one part of how the agent works, you edit or replace that part's entry.

## Nothing is granted by default

Each component runs in its own sandbox. The model above can reach `api.anthropic.com` on port 443 and nothing else. It can't open a file, read an environment variable or start a program. The file tool sees only the directories its entry grants.

In aw's demo, I ask the agent to read `../.aws/credentials` and approve the tool call. The read fails anyway, because the file tool was granted the project directory and nothing above it. Saying yes to a call doesn't give a component more reach than its grants.

<!-- screenshot: the approved read_file call failing on ../.aws/credentials -->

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
