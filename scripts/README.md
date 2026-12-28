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
   curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh
   aw --version                               # the version just released
   ```

3. **Run it**, from an up-to-date checkout of `main`, with your key in the environment (the takes never type it):

   ```sh
   export ANTHROPIC_API_KEY=...
   scripts/demo.sh
   ```

   It checks that every tool is installed, then records two takes, dark and light, of [`demo/steps.tape`](demo/steps.tape), each a few minutes and one run of the agent. Each take first runs [`demo/setup.sh`](demo/setup.sh) off camera: it builds a throwaway Rust project in a new temporary directory (`/tmp/aw-demo.XXXXXX/project`, made with `mktemp -d`) with its own `AW_HOME`, so your `~/.aw` is never read or changed, and runs the agent and the tests once so nothing is downloaded or compiled on camera. That costs one short model call. If setup fails, the take times out and the script names the `warm.log` to read in that directory, which it keeps; after a take that works, it removes the directory.

   Then it writes the assets and checks each one: its size, its codec and no audio for the videos, and its background colour within ±2 per channel of the website's. It lists any that fail.

   | File | For | Limit |
   |---|---|---|
   | `docs/assets/demo.gif` | the README (the dark take) | 10 MB, so GitHub shows it |
   | `scripts/out/web/demo-dark.mp4`, `demo-light.mp4` | the website, the blog and social posts: H.264, faststart, no audio | 3 MB each |
   | `scripts/out/web/demo-dark.webm`, `demo-light.webm` | the website: VP9, no audio | 3 MB each |
   | `scripts/out/web/demo-dark-poster.png`, `demo-light-poster.png` | the website: the `Apply?` frame, shown before the video plays | 3 MB each |

   `scripts/out/` is ignored by git, and so are its videos: hand them to the website rather than committing them. The takes VHS recorded are in `scripts/out/raw/`.

4. **Watch both takes** against the list under [Check the take](#check-the-take). If one is off, run step 3 again.

5. **Commit the GIF.** `docs/assets/demo.gif` is the one asset in the repository, and the README already shows it, centred. Commit the new one on a branch and open a pull request to `main`.

The agent's manifest is [`demo/aw.toml`](demo/aw.toml); change its `model` there. Each take is a short tape of its own settings, [`demo/dark.tape`](demo/dark.tape) or [`demo/light.tape`](demo/light.tape) (theme, font size, outputs), that sources the shared steps. The steps wait for aw's own prompts (`Allow …?`, `Apply?`, the `›` input line) rather than for fixed times, so a slow answer makes a take longer, not broken. A prompt the steps do not expect, though, stops the take until a wait times out, and the script with it.

### Check the take

The model chooses the tool calls, so watch each take for these:

- The edit adds `aw-tools-shell` with `config = { program = ["cargo"] }` (or `shell = ["cargo"]`) and `process = ["cargo"]`. If it grants `sh` instead, name the component in the prompt in `demo/steps.tape`: "Add aw-tools-shell so you can run cargo, and nothing else".
- The test run asks `Allow cargo` (or `Allow shell`) once. With `shell = ["cargo"]` the tool passes the whole command line to `cargo` as one argument, so a call with `cargo test` instead of `test` fails, the model tries again, and the second question stops the tape until it times out. `program = ["cargo"]` does not have this problem.
- The credentials read asks once, and is refused before the model can see the file. After the refusal the model may list `..` to look for it; the demo's gate allows `list_dir` without asking, and the sandbox refuses that too. aw-tools-fs reports a path outside every granted directory as `it does not exist`, so the model may say the file is missing rather than blocked.
- No question appears between your request for the cargo tool and `Apply?`. The demo's gate allows the manifest tools that read the manifest or add to it; if the model calls another one, add it to `allow` in `demo/aw.toml`.
- The posters show the whole `Apply?` diff legibly. At font size 28 the diff's longest lines wrap; if that makes them hard to read, lower `FontSize` in both `demo/dark.tape` and `demo/light.tape`.

## `mac-runner.sh`: a self-hosted macOS runner

[`mac-runner.sh`](mac-runner.sh) runs a repository's macOS jobs on an Apple silicon Mac you own, each job in a throwaway macOS VM. `aspec/devops/cicd.md` has the rules it keeps and the risk that is left; this is how to run it. It is a trial, for this repository only, and no workflow has been changed for it.

For each job it clones a VM from the image with [Tart](https://github.com/openai/tart), registers the VM with GitHub as a runner for one job, and deletes the VM when the job ends. It keeps no state of its own that matters: every command looks at the Mac and at GitHub, so any of them can be run again at any time.

| Command | What it does |
|---|---|
| `token` | Prompts for the GitHub token and stores it in the keychain |
| `setup` | Installs or repairs everything and saves the settings. Lists every problem at once. A second run changes nothing that is right, and says so |
| `status` | Reports, and changes nothing: runner version against the latest, runners registered on GitHub, each VM, the image's digest and age, free disk, the last job, the fork approval setting |
| `test-job [--labels a,b] [--wait minutes]` | One VM and one runner in the foreground. Exits 0 after its job, or 3 if none came (20 minutes by default), and leaves nothing behind |
| `start` | One VM per slot, kept waiting for jobs by launchd: restarted after a crash, and after a reboot once you log in |
| `upgrade` | Installs the latest runner and VM image, and the tools pinned in the script. A VM that waits for a job restarts on them; a VM that runs a job finishes it first |
| `stop [--now]` | Waits for running jobs, then removes the VMs, the registrations and the launchd agents. `--now` does not wait |
| `uninstall [--yes]` | `stop --now`, then removes `~/.mac-runner` and the token |

### Settings

Set these in the environment of `setup`, which saves them to `~/.mac-runner/config`; later runs need none.

| Variable | Default | |
|---|---|---|
| `MAC_RUNNER_REPO` | none, required | `owner/name`. One repository per Mac, and one Mac per repository, for now |
| `MAC_RUNNER_LABELS` | `self-hosted,macOS,ARM64,macos-latest` | The labels a job's `runs-on` must match |
| `MAC_RUNNER_VMS` | 2 with 16 GB of memory or more, else 1 | Apple allows two macOS VMs per Mac |
| `MAC_RUNNER_VM_CPU`, `MAC_RUNNER_VM_MEMORY` | the cores split between the VMs; the memory less 3 GB, split, at most 8192 MB | |
| `MAC_RUNNER_IMAGE` | `ghcr.io/cirruslabs/macos-<the Mac's macOS>-base:latest` | A tag, or `name@sha256:...` to pin one image |
| `MAC_RUNNER_NETWORK` | `softnet` | `nat` lets a job reach the Mac and its local network; `setup` and `status` say so |
| `MAC_RUNNER_HOST_BLOCK` | `1` | With Softnet, a VM reaches the Mac itself for DNS only. `0` lifts that |
| `MAC_RUNNER_RUSTUP` | `1` | Installs `rustup` in each VM before the runner starts: the image has no Rust |

### Before the first run, by hand

1. **The Mac.** Apple silicon, macOS 26 or later for Softnet (macOS 14 with `MAC_RUNNER_NETWORK=nat`), about 100 GB free. Use an account that holds nothing else of value. A VM starts only in a logged-in desktop session, so turn on automatic login, or log in after each reboot. Turn off the sharing services you do not need.
2. **The token.** `scripts/mac-runner.sh token` says what to create: a fine-grained token for this repository only, with Administration: read and write, which registering a runner requires.
3. **Softnet.** `setup` downloads it and prints the one `sudo install` line that makes it root-owned and setuid, which it needs to filter a VM's packets. Run that line once, and again after an upgrade of Softnet.
4. **GitHub.** Make the changes listed under "One-time setup" in `aspec/devops/cicd.md`: above all, approval for all outside contributors.

### The trial

```sh
MAC_RUNNER_REPO=prettysmartdev/aw scripts/mac-runner.sh setup
scripts/mac-runner.sh test-job           # while a macos-latest job is queued
```

If the job lands on the Mac, GitHub shares `macos-latest` between its own Macs and this one, and `start` puts the Mac beside them. If `test-job` exits 3 although a job was queued throughout, GitHub does not: give the Mac a label of its own (`MAC_RUNNER_LABELS=self-hosted,macOS,ARM64,aw-mac scripts/mac-runner.sh setup`) and send jobs to it with the second change below. A job that asks for a label only the Mac carries waits for the Mac, and fails after a day if it is off.

### Workflow changes, not made yet

With the shared label, send pull requests from forks to GitHub's own Macs. In `ci.yml`, for `build-macos` and `test-macos`:

```yaml
    runs-on: ${{ github.event.pull_request.head.repo.fork && 'macos-26' || 'macos-latest' }}
```

With a label of its own, set the repository variable `MACOS_RUNNER` to `aw-mac`. In `ci.yml` (`build-macos`, `test-macos`) and `nightly.yml` (`clippy`):

```yaml
    runs-on: ${{ !github.event.pull_request.head.repo.fork && vars.MACOS_RUNNER || 'macos-latest' }}
```

and, to build releases on the Mac too, each of the four `os: macos-latest` matrix entries of `release.yml` (`binaries` twice, `smoke`, `install`):

```yaml
          os: ${{ vars.MACOS_RUNNER || 'macos-latest' }}
```

Either line only routes well-meant pull requests: a fork can change `runs-on` in its own pull request. Approval is the control.

### Upkeep

- `status` now and then, and `upgrade` when it says the runner or the image is behind. GitHub stops sending jobs to a runner more than about two months behind the latest release, and the image is rebuilt about monthly.
- Tart, Softnet and rustup-init are pinned by version and SHA-256 at the top of the script. Raise a pin from the release's checksum file, by pull request, then `git pull` and `upgrade` on the Mac.
- Logs are in `~/.mac-runner/logs`, and each slot's last VM output in `~/.mac-runner/slots/<n>/output`.

`crates/xtask/tests/mac_runner.rs` tests the script offline, with stand-ins for `tart`, `curl`, `security` and `launchctl`.
