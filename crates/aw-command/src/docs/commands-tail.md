## Output

Results go to stdout; progress, warnings and errors go to stderr. Nothing is printed for work that was not needed, such as components already compiled. Errors follow one shape, documented with their codes in the [error reference](08-error-reference.md).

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
| state | `state/` | `sessions/<id>/`, each session: its conversation (`conversation.jsonl`, its blobs in `blobs/`), each hook's `aw:host/state` values (`hooks/<hook>/<key>`) and the `lock` the running aw holds; `logs/<manifest>/<id>.jsonl`, its log; `history/<manifest>-<hash>`, the chat's line history |

Each of state, data and cache moves with its flag, then its `AW_*` variable, then `[aw.paths]` in the manifest. The log file moves with `--log-file`, then `AW_LOG_FILE`, then `file` in the manifest's `[aw.log]`. Apart from its lock file, aw writes nothing next to a manifest.

Never share the compiled cache or put it in a synced folder: aw runs the code in it natively, outside the sandbox, so anyone who can write to it can run code as you. aw keeps `compiled/` readable and writable by you only.

### Session logs

Each line of a session log is one JSON record:

```json
{"time":"2026-12-11T09:30:00.123Z","level":"info","session":"0193…","hook":"context","message":"prepared request","fields":{"tokens":1200}}
```

Records at or above `[aw] log.stderr` (default `warn`) are also shown on stderr.

[← WIT interfaces](06-wit-interfaces.md) · [Back to contents](contents.md) · [Next: Error reference →](08-error-reference.md)
