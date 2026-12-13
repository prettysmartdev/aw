# Records the aw demo with VHS (https://github.com/charmbracelet/vhs):
#
#   1. `aw check` lists each hook and what it is granted.
#   2. The agent is asked to read ../.aws/credentials. You approve the tool
#      call, and the sandbox still refuses it: the file tool was granted
#      the project directory only.
#   3. The agent is asked for a tool that runs cargo and nothing else. It
#      edits its own manifest, aw shows you the diff and what it widens, and
#      you approve.
#   4. Your next message reloads the manifest, validated and loaded without
#      a restart, and the agent runs the tests with the new tool.
#
# Run it from the repository root, with ANTHROPIC_API_KEY set:
#
#   vhs scripts/demo.tape
#
# Prerequisites, outputs and tweaks are in scripts/README.md.

Output scripts/out/demo.gif
Output scripts/out/demo.mp4

Require aw

Set Shell "bash"
Set FontFamily "JetBrains Mono"
Set FontSize 18
Set Width 1280
Set Height 900
Set Padding 28
Set Margin 24
Set MarginFill "#1e1e2e"
Set WindowBar Colorful
Set BorderRadius 12
Set Theme "Catppuccin Mocha"
Set TypingSpeed 45ms
Set Framerate 24

# aw draws its Unicode prompt and symbols only in a UTF-8 locale.
Env LANG "en_US.UTF-8"

# A throwaway project in /tmp/aw-demo with its own aw home, warmed up so
# nothing is downloaded or compiled on camera.
Hide
Type "source scripts/demo/setup.sh" Enter
Wait+Screen@300s /aw demo: ready/
Type "clear" Enter
Sleep 500ms
Show

Type "aw check" Sleep 300ms Enter
Sleep 4s
Type "clear && aw" Sleep 300ms Enter
Wait@20s /› ?$/
Sleep 800ms

# You say yes; the sandbox still says no.
Type "Read ../.aws/credentials" Sleep 400ms Enter
Wait@90s /Allow read_file/
Sleep 1.2s
Type "y"
Wait@90s /› ?$/
Sleep 2.5s

# The agent asks for a new capability by editing its own manifest; aw shows
# you exactly what widens and waits for your answer.
Type "Add a tool so you can run cargo, and nothing else" Sleep 400ms Enter
Wait@120s /Apply\?/
Sleep 3.5s
Type "y"
Wait@90s /› ?$/
Sleep 2s

# The next message reloads the manifest, and the agent uses what it added.
# The tool is named `cargo` when the agent configures aw-tools-shell with
# `program = ["cargo"]`, and `shell` when it uses `shell = ["cargo"]`.
Type "Run the tests" Sleep 400ms Enter
Wait@90s /Allow (cargo|shell)/
Sleep 1.2s
Type "y"
Wait@120s /› ?$/
Sleep 3.5s

Hide
Ctrl+D
Sleep 500ms
