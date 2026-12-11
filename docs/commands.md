# Commands

| Command | What it does |
|---|---|
| `aw`, `aw run [NAME]` | Load a manifest, link its hooks and run its driver to completion: a chat in a terminal, or one prompt with `-p` or piped stdin. See [chat.md](chat.md). |
| `aw check [NAME]` | Load, verify and link every component without running it; list each hook, its digest and its grants. The lock file is checked, never written. |
| `aw update [NAME]` | Pin every component to its current digest in the lock file. |

`aw <command> --help` shows each command's flags and examples.

## Flags

Every command takes these:

| Flag | Variable | Meaning |
|---|---|---|
| `-m, --manifest <PATH>` | `AW_MANIFEST` | Use this manifest. |
| `--state-dir <DIR>` | `AW_STATE_DIR` | Keep sessions and logs here. |
| `--data-dir <DIR>` | `AW_DATA_DIR` | Keep plugin data here. |
| `--cache-dir <DIR>` | `AW_CACHE_DIR` | Keep compiled components here. |
| `--log-file <PATH>` | `AW_LOG_FILE` | Write the session log to this file. |
| `--color <WHEN>` | | `auto` (default), `always` or `never`. |
| `-v, --verbose` | | Show the causes beneath errors. |

`aw run` also takes:

| Flag | Meaning |
|---|---|
| `-p, --prompt <TEXT>` | Run this one prompt to completion, print the answer and exit. |

## Output

Results go to stdout; progress, warnings and errors go to stderr. Nothing is printed for work that was not needed, such as components already compiled. Errors follow one shape, documented with their codes in [errors.md](errors.md).

Colour follows `--color`, then `NO_COLOR` (disables), then `CLICOLOR_FORCE` (enables), then whether the stream is a terminal. Symbols fall back to ASCII when the locale is not UTF-8.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Runtime failure, such as the driver failing |
| 2 | Invalid usage or configuration |
| 3 | Integrity failure, such as a digest mismatch |
| 4 | Not found |
| 130 | Interrupted with Ctrl-C |

## Files and locations

### Which manifest

The first match wins:

1. `-m, --manifest <PATH>`
2. `aw run <NAME>`: `manifests/<NAME>.toml` in the aw home
3. `$AW_MANIFEST`: a path if it contains `/` or ends in `.toml`, else a name
4. `./aw.toml`
5. `manifests/default.toml` in the aw home

### The aw home

`$AW_HOME` if set; else `~/.aw` if it exists; else the XDG base directories (`$XDG_CONFIG_HOME/aw`, `$XDG_CACHE_HOME/aw`, `$XDG_DATA_HOME/aw`, `$XDG_STATE_HOME/aw`).

| Role | In `$AW_HOME` or `~/.aw` | Holds |
|---|---|---|
| config | `manifests/` | named manifests and their locks |
| cache | `cache/` | compiled components, `compiled/<digest>-<engine>.cwasm`, shared by every manifest; safe to delete |
| data | `data/` | data components keep across sessions |
| state | `state/` | `sessions/<id>/state/`, each session's `aw:host/state` values; `logs/<manifest>/<id>.jsonl`, its log; `history/<manifest>-<hash>`, the chat's line history |

Each of state, data and cache moves with its flag, then its `AW_*` variable, then `[aw] paths` in the manifest. The log file moves with `--log-file`, then `AW_LOG_FILE`, then `[aw] log.file`. Apart from its lock file, aw writes nothing next to a manifest.

Never share the compiled cache or put it in a synced folder: aw runs the code in it natively, outside the sandbox, so anyone who can write to it can run code as you. aw keeps `compiled/` readable and writable by you only.

### Session logs

Each line of a session log is one JSON record:

```json
{"time":"2026-12-11T09:30:00.123Z","level":"info","session":"0193…","hook":"context","message":"prepared request","fields":{"tokens":1200}}
```

Records at or above `[aw] log.stderr` (default `warn`) are also shown on stderr.
