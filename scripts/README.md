# Scripts

## `demo.sh`: the demo GIF and videos

[`demo.sh`](demo.sh) records aw's demo with [VHS](https://github.com/charmbracelet/vhs) and makes every asset the README and the website use, so the demo can be re-recorded the same way for each release. The demo shows, in about 35 to 45 seconds depending on the model:

1. `aw check` listing each hook and what it is granted.
2. The agent asked to read `../.aws/credentials`. You approve the tool call, and the read still fails: the file tool was granted the project directory only.
3. The agent asked for "a tool so you can run cargo, and nothing else". It adds `aw-tools-shell` to its own manifest, and aw shows you what widens and the diff before you press `y`.
4. The next message reloads the manifest (validated, then loaded without a restart), and the agent runs `cargo test` with the new tool.

Record it after a release, never before: the demo manifest uses aw's published components at their series tag (`aw:<name>@0.1`), which `make release` creates only once the release is tagged (`aspec/devops/cicd.md`, step 9).

### Record

1. **Install the tools, once.** On macOS:

   ```sh
   brew install vhs ffmpeg gifsicle
   brew install --cask font-jetbrains-mono
   ```

   On Linux, install VHS, `ttyd` and `ffmpeg` as [VHS's README](https://github.com/charmbracelet/vhs#installation) describes, `gifsicle` from your package manager, and the [JetBrains Mono](https://www.jetbrains.com/lp/mono/) font. Either way you also need `cargo` ([rustup](https://rustup.rs)), for the demo's Rust project.

2. **Install the release** you are recording, so `aw` on your `PATH` is the published binary, not a local build:

   ```sh
   curl -s https://prettysmart.dev/install/aw.sh | sh
   aw --version                               # the version just released
   ```

3. **Run it**, from an up-to-date checkout of `main`, with your key in the environment (the takes never type it):

   ```sh
   export ANTHROPIC_API_KEY=...
   scripts/demo.sh
   ```

   It checks that every tool is installed, then records two takes, dark and light, of [`demo/steps.tape`](demo/steps.tape), each a few minutes and one run of the agent. Each take first runs [`demo/setup.sh`](demo/setup.sh) off camera: it builds a throwaway Rust project in `/tmp/aw-demo/project` with its own `AW_HOME`, so your `~/.aw` is never read or changed, and runs the agent and the tests once so nothing is downloaded or compiled on camera. That costs one short model call. If setup fails, the take times out and the script says to read `/tmp/aw-demo/warm.log`.

   Then it writes the assets and checks each one: its size, its codec and no audio for the videos, and its background colour within ±2 per channel of the website's. It lists any that fail.

   | File | For | Limit |
   |---|---|---|
   | `docs/assets/demo.gif` | the README (the dark take) | 10 MB, so GitHub shows it |
   | `scripts/out/web/demo-dark.mp4`, `demo-light.mp4` | the website, the blog and social posts: H.264, faststart, no audio | 3 MB each |
   | `scripts/out/web/demo-dark.webm`, `demo-light.webm` | the website: VP9, no audio | 3 MB each |
   | `scripts/out/web/demo-dark-poster.png`, `demo-light-poster.png` | the website: the `Apply?` frame, shown before the video plays | 3 MB each |

   `scripts/out/` is ignored by git, and so are its videos: hand them to the website rather than committing them. The takes VHS recorded are in `scripts/out/raw/`.

4. **Watch both takes** against the list under [Check the take](#check-the-take). If one is off, run step 3 again.

5. **Commit the GIF.** `docs/assets/demo.gif` is the one asset in the repository. The first time, put it in the README in place of the `<!-- demo GIF goes here -->` line:

   ```markdown
   ![aw refusing a read outside the project, then adding a cargo-only tool to its own manifest after you approve it](docs/assets/demo.gif)
   ```

   Commit it on a branch and open a pull request to `main`. For later releases, commit the new GIF the same way.

The agent's manifest is [`demo/aw.toml`](demo/aw.toml); change its `model` there. Each take is a short tape of its own settings, [`demo/dark.tape`](demo/dark.tape) or [`demo/light.tape`](demo/light.tape) (theme, font size, outputs), that sources the shared steps. The steps wait for aw's own prompts (`Allow …?`, `Apply?`, the `›` input line) rather than for fixed times, so a slow answer makes a take longer, not broken. A prompt the steps do not expect, though, stops the take until a wait times out, and the script with it.

### Check the take

The model chooses the tool calls, so watch each take for these:

- The edit adds `aw-tools-shell` with `config = { program = ["cargo"] }` (or `shell = ["cargo"]`) and `process = ["cargo"]`. If it grants `sh` instead, name the component in the prompt in `demo/steps.tape`: "Add aw-tools-shell so you can run cargo, and nothing else".
- The test run asks `Allow cargo` (or `Allow shell`) once. With `shell = ["cargo"]` the tool passes the whole command line to `cargo` as one argument, so a call with `cargo test` instead of `test` fails, the model tries again, and the second question stops the tape until it times out. `program = ["cargo"]` does not have this problem.
- The credentials read asks once, and is refused before the model can see the file. After the refusal the model may list `..` to look for it; the demo's gate allows `list_dir` without asking, and the sandbox refuses that too. aw-tools-fs reports a path outside every granted directory as `it does not exist`, so the model may say the file is missing rather than blocked.
- No question appears between your request for the cargo tool and `Apply?`. The demo's gate allows the manifest tools that read the manifest or add to it; if the model calls another one, add it to `allow` in `demo/aw.toml`.
- The posters show the whole `Apply?` diff legibly. At font size 28 the diff's longest lines wrap; if that makes them hard to read, lower `FontSize` in both `demo/dark.tape` and `demo/light.tape`.
