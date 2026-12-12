# Work Item: Feature

Title: Agent Skills (`aw-skills`)
Issue: https://github.com/prettysmartdev/aw/issues/18

## Summary
- A new non-default component, `aw-skills`, loads [Agent Skills](https://agentskills.io/specification) from granted directories: a catalogue in the system prompt, `skill_activate` and `skill_read` tools, `/<skill>` and `/skills` commands, and an optional gate for `allowed-tools`.
- An `fs` grant may name `{home}`, the user's home directory, so `~/.agents/skills` can be granted.

## User stories

### User story 1
As a: user

I want to:
drop skill directories into `.agents/skills/`, `skills/` or `~/.agents/skills/` and add one hook

So I can:
have the model find and follow them, or load one myself with `/<skill>`.

### User story 2
As a: user

I want to:
let a trusted skill run the commands its `allowed-tools` names without a prompt

So I can:
use skills written for other agents without approving every `git status`.

## Implementation details
- **L0 (`aw-data`).** `PLACEHOLDERS = ["{cwd}", "{home}"]`; parsing an `fs` grant refuses any other `{…}` (`ManifestError::UnknownPlaceholder`); resolution replaces `{home}` with `ProcessEnv::home_dir` or fails (`NoHomeForGrant`). The published table gains the `skills` row (published, not a default).
- **L2 (`aw-command`).** Codes, help and `aw explain` text for the two errors.
- **SDK.** `aw::export_commands!(Type)` exports a hand-written `aw::Commands` (live `list`), for commands known only at run time. `#[aw::commands]` is unchanged.
- **Component `guest/components/aw-skills`**, one instance exporting `context`, `tools`, `gate` and `commands`:
  - `frontmatter`: YAML frontmatter with `yaml-rust2` (`default-features = false`; builds for `wasm32-wasip3`), lenient as the specification's client guide suggests.
  - `discover`: roots are, per grant in order, each relative `dirs` entry under it, then the grant itself, then absolute `dirs` entries; one level deep; first name wins; cached by mtime and length so edits apply on the next call; at most 500 skills.
  - `catalog`: the instructions and `<available_skills>` (XML-escaped); `<skill_content>` with the body cut at `max_body_bytes` and the resource list (depth 4, 50 files).
  - Context: calls `next.prepare`, then appends the catalogue (when `catalog`) and each active skill's current body to `system`. The active set is hook state (`active`).
  - Tools: `skill_activate {name}` (enum of names) and `skill_read {name, path}` (text only, 100 KiB, never outside the skill's directory or through a symbolic link). Listed only when skills exist.
  - Gate: with `allowed_tools`, active skills' rules allow matching calls; otherwise `next.check`.
  - Commands: `/skills [off [name]]` and `/<skill> [request]`.
- No WIT change.

## UX
- `/skills` lists skills (active ones `●`), skills without a command, unmapped `allowed-tools` names and every load problem; with no skills, where it looked, and with no grant at all, the grant to add.
- Each load problem is logged once, as a warning.
- New codes:
  - **AW0160** (usage): an `fs` grant names an unknown placeholder. Fix: use `{cwd}` or `{home}`, with an example.
  - **AW0161** (usage): a grant names `{home}` but aw cannot tell the home directory. Fix: write the directory out in full, or set `HOME`.
- Tool errors (`is_error` results): unknown skill (listing the skills), path outside the directory, binary or missing file.

## Security
- Rule 1: the component reads only the directories granted, `ro` suffices. `{home}` is a spelling of a path the user writes into the manifest; it grants nothing by itself.
- `allowed-tools` is off by default; turning it on changes a gate's config, a widening reload (rule 23). Prefix rules refuse commands containing shell control characters, so `Bash(git:*)` never allows `git status; rm -rf /`. Unmapped names are ignored, never widened to "any tool".
- `skill_read` refuses `..` escapes and symbolic links, on top of the preopen's own confinement (rule 20).
- `security.md` gains a paragraph on skills under Trust boundaries.

## Edge cases
- BOM, CRLF, unclosed frontmatter, unquoted `: ` in a description (retried quoted), missing name (directory name, warning), name/directory mismatch (warning), two skills of one name (first wins, the other reported), names that are not valid command names (no `/<skill>`, reported), more than 500 skills (cut, reported), bodies over `max_body_bytes` (cut at a character boundary, noted).
- A skill deleted while active is dropped from `system` silently and from `/skills`.

## Tests
- Guest unit tests (native): frontmatter, discovery order and shadowing, catalogue escaping, `allowed-tools` parsing and matching, path confinement.
- `aw test` cases in `guest/components/aw-skills/tests/`: `skills.toml` (catalogue, activation, `skill_read` in and out, commands, `/skills`, `/skills off`), `empty.toml`, `gate.toml` (rules, control characters, deferral).
- aw-test session (`crates/aw-test/tests/skills.rs`, fake Anthropic): activation puts the body in `system` on the next request, `/pdf …` submits, the body survives `/compact`, and a `SKILL.md` edited by a tool call applies on the next step.
- `aw-data`: `{home}` resolution and unknown placeholders; `aw-command`: the code table.

## Documentation
- `docs/03-manifests.md`: `{home}`, the `aw-skills` row and a Skills section; `docs/02-chatting.md`: `/skills`, `/<skill>`; `docs/05-writing-hooks.md` and `skills/aw-commands`: `aw::export_commands!`; `skills/aw-manifests`: `{home}`; `examples/skills.toml`; `docs/08-error-reference.md` regenerated.
