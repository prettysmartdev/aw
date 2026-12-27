# aw 0.3: Pick up where it stopped

I run agents in places where things get killed: a container that is over its memory, a CI job at its time limit, a laptop whose lid I closed. Every time, the same two questions: what had the agent already done, and how much of it do I pay for again? With 0.2 the honest answers were "read the log" and "all of it".

0.3 is about carrying a run on, and doing so without pretending to know what nobody knows.

---

    curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
    export ANTHROPIC_API_KEY=...
    aw

---

## Resume a session

`aw --resume last` carries on the last session in this directory, and `aw ls --sessions` lists the ones you can name. Closing the terminal window now ends a chat cleanly: a running turn stops, the session is saved and aw exits with code 0. Messages you had queued are lost.

If aw died while a tool was running, it doesn't run the call again and doesn't claim it never ran. The model is told the call may have taken effect, and to check before it tries again.

<!-- screenshot: aw --resume last after a killed session, with the note about the unfinished call -->

## A journal for runs nobody watches

For one-shot runs I wanted more: start the same command again and have it go on. `aw-journal` is a new component that stands above the model and tools hooks and records each call with a small HTTP service that you run:

```toml
[[hook]]
name = "journal"
source = "aw:journal@0.3"
config = { url = "http://127.0.0.1:7071", token = { env = "JOURNAL_TOKEN" } }
permissions = { http = ["127.0.0.1:7071"], schemes = ["http"] }
```

```sh
export JOURNAL_TOKEN=$(uuidgen)
aw -p "tidy up my notes" --approval allow-all
```

Kill it and run the last line again with the same token. The calls the service has stored are replayed, shown as `ok (replayed, 0.0s)`, and the run goes on from there. With `history = true`, a new run can also carry on an earlier conversation.

The hard case is the call that was under way. So tools now say what a repeat would do: `pure`, `idempotent` or `once`. Reading a file can run again. A shell command can't, and the model is told to look first. An MCP server's own hints count only if you list that server in the manifest, so no server vouches for itself.

aw doesn't come with a journal service, only with an example and [the protocol](https://github.com/prettysmartdev/aw/blob/v0.3.0/docs/10-journal-protocol.md) to write one. The service sees everything the model sees, so it belongs where your conversations do. The gates judge a replayed call like any other.

## Flags for scripts, and forks

`--approval allowlist` refuses every tool call the gate's list doesn't name, and `allow-all` asks about none; either way a tool reaches only what its manifest entry grants. `--add-dir ../api` gives one run more directories, but only to hooks whose grant names `{add-dir}`. `--message` starts a chat with a task.

New agents read the project's `AGENTS.md`, through a component with a read-only grant.

And when an agent edits its own manifest, `aw --fork` puts the changes in a new manifest, such as `proj-fork-1`, and never writes the one you ran.

<!-- screenshot: the "forked aw.toml as proj-fork-1" line after the agent adds a tool -->

---

The [release notes](https://github.com/prettysmartdev/aw/releases/tag/v0.3.0) have every change, including what breaks. The code, the docs and the issue tracker are on GitHub, and feedback, issues and contributions are welcome.
https://github.com/prettysmartdev/aw
