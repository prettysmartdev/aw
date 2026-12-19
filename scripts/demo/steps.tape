# What every take of aw's demo shows. scripts/demo/dark.tape and light.tape
# source it after their own settings; scripts/demo.sh runs them both.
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

# A throwaway project in a new temporary directory with its own aw home, warmed up so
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
Wait+Screen@90s /Allow read_file/
Sleep 1.2s
Type "y"
Wait@90s /› ?$/
Sleep 2.5s

# The agent asks for a new capability by editing its own manifest; aw shows
# you exactly what widens and waits for your answer. This frame is the
# website's poster: scripts/demo.sh renames it for each take.
Type "Add a tool so you can run cargo, and nothing else" Sleep 400ms Enter
Wait+Screen@120s /Apply\?/
Sleep 1s
Screenshot scripts/out/raw/poster.png
Sleep 2.5s
Type "y"
Wait@90s /› ?$/
Sleep 2s

# The next message reloads the manifest, and the agent uses what it added.
# The tool is named `cargo` when the agent configures aw-tools-shell with
# `program = ["cargo"]`, and `shell` when it uses `shell = ["cargo"]`.
Type "Run the tests" Sleep 400ms Enter
Wait+Screen@120s /Allow (cargo|shell)/
Sleep 1.2s
Type "y"
Wait@120s /› ?$/

# End on the result.
Sleep 2s
