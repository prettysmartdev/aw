# Scripts

## `demo.tape`: the demo GIF and video

[`demo.tape`](demo.tape) records aw's demo with [VHS](https://github.com/charmbracelet/vhs), so every take looks the same and can be re-recorded whenever the CLI changes. It shows, in about 35 to 45 seconds depending on the model:

1. `aw check` listing each hook and what it is granted.
2. The agent asked to read `../.aws/credentials`. You approve the tool call, and the read still fails: the file tool was granted the project directory only.
3. The agent asked for "a tool so you can run cargo, and nothing else". It adds `aw-tools-shell` to its own manifest, and aw shows you what widens and the diff before you press `y`.
4. The next message reloads the manifest (validated, then loaded without a restart), and the agent runs `cargo test` with the new tool.

Record it after a release, never before: the demo manifest uses aw's published components at their series tag (`aw:<name>@0.1`), which `make release` creates only once the release is tagged (`aspec/devops/cicd.md`, step 9).

### Steps

1. **Install the tools, once.** On macOS:

   ```sh
   brew install vhs gifsicle                  # VHS brings ttyd and ffmpeg
   brew install --cask font-jetbrains-mono
   ```

   On Linux, install VHS, `ttyd` and `ffmpeg` as [VHS's README](https://github.com/charmbracelet/vhs#installation) describes, `gifsicle` from your package manager, and the [JetBrains Mono](https://www.jetbrains.com/lp/mono/) font. Either way you also need `cargo` ([rustup](https://rustup.rs)), for the demo's Rust project.

2. **Install the release** you are recording, so `aw` on your `PATH` is the published binary, not a local build:

   ```sh
   curl -s https://prettysmart.dev/install/aw.sh | sh
   aw --version                               # the version just released
   ```

3. **Record**, from the root of an up-to-date checkout of `main`, with your key in the environment (the tape never types it):

   ```sh
   export ANTHROPIC_API_KEY=...
   vhs scripts/demo.tape
   ```

   It takes a few minutes. Before recording, the tape runs [`demo/setup.sh`](demo/setup.sh) off camera: it builds a throwaway Rust project in `/tmp/aw-demo/project` with its own `AW_HOME`, so your `~/.aw` is never read or changed, and runs the agent and the tests once so nothing is downloaded or compiled on camera. That costs one short model call. If it prints `aw demo: setup failed`, read `/tmp/aw-demo/warm.log`.

   It writes `scripts/out/demo.gif`, for the README, and `scripts/out/demo.mp4`, for the website, the blog and social posts, which play video inline and compress GIFs badly. `scripts/out/` is ignored by git.

4. **Check the take** against the list below. If it is off, run step 3 again.

5. **Shrink the GIF** into the docs:

   ```sh
   mkdir -p docs/assets
   gifsicle -O3 --lossy=80 scripts/out/demo.gif -o docs/assets/demo.gif
   ls -lh docs/assets/demo.gif                # keep it under 10 MB so GitHub shows it
   ```

6. **Put it in the README**, in place of the `<!-- demo GIF goes here -->` line:

   ```markdown
   ![aw refusing a read outside the project, then adding a cargo-only tool to its own manifest after you approve it](docs/assets/demo.gif)
   ```

   Commit `docs/assets/demo.gif` and the README on a branch, and open a pull request to `main`.

7. **Clean up**: `rm -rf /tmp/aw-demo`.

The agent's manifest is [`demo/aw.toml`](demo/aw.toml); change its `model` there. The tape waits for aw's own prompts (`Allow …?`, `Apply?`, the `›` input line) rather than for fixed times, so a slow answer makes the clip longer, not broken. A prompt the tape does not expect, though, stops it until a wait times out.

### Check the take

The model chooses the tool calls, so watch each take for these:

- The edit adds `aw-tools-shell` with `config = { program = ["cargo"] }` (or `shell = ["cargo"]`) and `process = ["cargo"]`. If it grants `sh` instead, name the component in the prompt in `demo.tape`: "Add aw-tools-shell so you can run cargo, and nothing else".
- The test run asks `Allow cargo` (or `Allow shell`) once. With `shell = ["cargo"]` the tool passes the whole command line to `cargo` as one argument, so a call with `cargo test` instead of `test` fails, the model tries again, and the second question stops the tape until it times out. `program = ["cargo"]` does not have this problem.
- The credentials read is refused before the model can see the file. aw-tools-fs reports a path outside every granted directory as `it does not exist`, so the model may say the file is missing rather than blocked.
- No question appears between your request for the cargo tool and `Apply?`. The demo's gate allows the manifest tools that read the manifest or add to it; if the model calls another one, add it to `allow` in `demo/aw.toml`.
