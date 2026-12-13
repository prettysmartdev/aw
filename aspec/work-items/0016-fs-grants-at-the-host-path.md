# Work Item: Feature

Title: Filesystem grants seen at their host path
Issue: none; requested by the owner

## Summary
- An `fs` grant's `guest` is optional. Left out, the hook sees the directory at its host path, symbolic links resolved, so the file tools, the shell and the user name a file by the same absolute path. `aw init` and `aw add` write grants without `guest`, and the default components no longer ask for `/work`.

## User stories

### User story 1
As a: user

I want to:
let the agent read files and run commands in my project

So I can:
see it name `/home/me/proj/src/x.rs` the same way whether it read the file or ran `ls`, instead of mixing `/work/src/x.rs` with the host path and getting confused.

### User story 2
As a: hook author

I want to:
request a directory with `permissions(fs = [{ mode = "rw" }])`, without choosing a guest path

So I can:
work in whatever directory the user grants, at the path its programs see.

## Implementation details
- `aw-data` (L0): `FsGrant::guest` is `Option<String>`; parsing checks a given one is absolute. Resolution canonicalizes the host directory and, without `guest`, uses that path as the guest path (`Preopen::guest` stays a `String`). A path that is not UTF-8 or does not start with `/` is `ManifestError::GrantGuestPath`; two grants of one hook at one guest path are `ManifestError::DuplicateGuestPath`, a check that did not exist before.
- Symbolic links are resolved because a program started in the directory reports it that way: the shell is started without `PWD`, so `pwd` prints `getcwd()`, which is the resolved path, and `aw:host/process` already resolves a named `cwd`. Resolving keeps the string the fs tools report, the process default `cwd` and `pwd` identical.
- `PermissionRequest::Fs::guest` is `Option<String>`, read from `aw:metadata` (`{"mode": "rw"}`) and written by the SDK macro `permissions(fs = [{ mode = "rw" }])`. A request without a guest path is satisfied by any granted directory with the mode. The manifest writer writes `guest` only when requested and merges requests for the same guest path (or none) into one grant with the wider mode, since each maps `{cwd}`.
- `aw-command` (L2): `aw init` writes `fs = [{ host = "{cwd}", mode = "rw" }]`; `aw check` shows a grant seen at its host path as `fs <path> (mode)`.
- Components: `aw-tools-fs`, `aw-tools-shell` and `aw-mcp` request a directory without a guest path. `aw-tools-fs` reports absolute paths in its results and errors, resolved against the first granted directory.
- No WIT change.

## UX
- AW0143 (usage): a granted directory cannot be seen at its host path; fix: give the grant an explicit `guest`.
- AW0144 (usage): two grants of one hook at one guest path; fix: remove one, or give one a different `guest`.
- Help texts that suggested `guest = "/work"` (AW0110, AW0224) show the form without it and mention `guest` as optional.
- A request without a guest path reads `fs a directory (read-write)` in `aw inspect`, `aw add` and `aw check`.

## Security
- No grant widens: a grant still preopens exactly the directory the user names; only the path it is seen at changes. The component learns the host path of a directory the user granted it (for example the user name in `/home/me/proj`); `guest` hides it where that matters.
- Symbolic links inside a granted directory lead only to places inside it: wasmtime's preopens refuse absolute links and links out. There is no grant to follow a link out, which would grant its target silently; the user grants the target instead. Granted programs run natively and are not confined by this. `security.md` rule 24 records this.

## Edge cases
- `{cwd}` that is itself a symbolic link: the hook sees the resolved path, as `pwd -P` and the shell see it.
- Two grants that name the same directory differently (`{cwd}` and `.`) resolve to one guest path: AW0144.
- Windows paths and non-UTF-8 paths need an explicit `guest` (AW0143).
- A component built with this SDK that requests a directory without a guest path is refused by older aw (its metadata lacks a field they require), as invalid metadata rather than read wrongly.

## Tests
- Unit (`aw-data`): parsing with and without `guest`; the writer with and without it, and merging; resolution to the canonical host path, through a symbolic link, with `..`; AW0144 for explicit and implicit clashes; AW0143 for non-UTF-8 and non-`/` paths; metadata parsing, display and `is_granted` for requests without a guest path. SDK macro: requests without `guest`.
- Unit (`aw-command`): error codes, fixes and their docs; `aw init`'s manifest.
- Component (`aw-engine` sandbox): a grant without `guest` is read at its host path, and a program's `pwd` and `ls` print the same path; symbolic links inside a grant work only while they stay inside, and links out are refused.
- End to end (`aw-test`): the real `aw-tools-fs` and `aw-tools-shell` report the same absolute path for a file. Snapshots of `aw add`, `aw check` and `aw inspect` updated.

## Documentation
- `docs/manifest.md` (fs grant fields), `docs/capabilities.md`, `docs/writing-hooks.md`, `docs/wit.md`, `README.md`, `docs/errors.md` (generated), the skills, `aspec/architecture/wit.md` and `security.md`.
