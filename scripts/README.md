# Scripts

## `demo.tape`: the demo GIF and video

[`demo.tape`](demo.tape) records aw's demo with [VHS](https://github.com/charmbracelet/vhs), so every take looks the same and can be re-recorded whenever the CLI changes. It shows, in about 35 to 45 seconds depending on the model:

1. `aw check` listing each hook and what it is granted.
2. The agent asked to read `../.aws/credentials`. You approve the tool call, and the read still fails: the file tool was granted the project directory only.
3. The agent asked for "a tool so you can run cargo, and nothing else". It adds `aw-tools-shell` to its own manifest, and aw shows you what widens and the diff before you press `y`.
4. The next message reloads the manifest (validated, then loaded without a restart), and the agent runs `cargo test` with the new tool.

### Before you record

- VHS, which brings `ttyd` and `ffmpeg`: `brew install vhs`
- The JetBrains Mono font: `brew install --cask font-jetbrains-mono`
- A release of aw on your `PATH` (the demo manifest uses aw's published components), and `cargo`
- `ANTHROPIC_API_KEY` in your environment. The tape never types it.

### Record

From the repository root:

```sh
vhs scripts/demo.tape
```

It writes `scripts/out/demo.gif`, for the README, and `scripts/out/demo.mp4`, for the website, the blog and social posts, which play video inline and compress GIFs badly. `scripts/out/` is ignored by git. To shrink the GIF: `gifsicle -O3 --lossy=80 scripts/out/demo.gif -o demo.gif`.

Before recording, the tape runs [`demo/setup.sh`](demo/setup.sh) off camera: it builds a throwaway Rust project in `/tmp/aw-demo/project` with its own `AW_HOME`, so your `~/.aw` is never read or changed, and runs the agent and the tests once so nothing is downloaded or compiled on camera. That costs one short model call. The agent's manifest is [`demo/aw.toml`](demo/aw.toml); change its `model` there.

The tape waits for aw's own prompts (`Allow …?`, `Apply?`, the `›` input line) rather than for fixed times, so a slow answer makes the clip longer, not broken.

### Check the take

The model chooses the tool calls, so watch the first take for these:

- The edit sets `config = { shell = ["cargo"] }` and `process = ["cargo"]`. If it adds `sh` instead, name the component in the prompt: "Add aw-tools-shell so you can run cargo, and nothing else".
- The test run calls the tool with `test`, not `cargo test`. The tool passes the whole command line to `cargo` as one argument, so `cargo test` fails, the model tries again, and the second `Allow shell` question stops the tape until it times out.
- The credentials read is refused before the model can see the file. aw-tools-fs reports a path outside every granted directory as `it does not exist`, so the model may say the file is missing rather than blocked.
