## Output

Results go to stdout; progress, warnings and errors go to stderr. Nothing is printed for work that was not needed, such as components already compiled. Errors follow one shape, documented with their codes in the [error reference](08-error-reference.md).

Colour follows `--color`, then `NO_COLOR` (disables), then `CLICOLOR_FORCE` (enables), then whether the stream is a terminal. Symbols fall back to ASCII when the locale is not UTF-8.

`aw inspect` runs a component that joins the `tools` stack, without config or grants, to list its tools. When that fails, for example because the component needs config, aw warns with the cause and shows the rest; `--json` then gives `null` for `tools`, and `[]` for a component that offers none.

`aw check` warns about a hook whose component asks to stand first in a stack (`outermost` in its [metadata](06-wit-interfaces.md#metadata)) when other hooks stand above it there, since it does not see the calls those make or answer themselves. The manifest is still valid and the exit code 0. The warning ends with what to do, usually to move the hook's `[[hook]]` entry above the ones named:

```
warning: hook `journal` asks to stand first in the `model` stack, but `retry` stands above it, so it does not see the calls `retry` makes or answers itself; move its `[[hook]]` entry above `retry`
```

`aw inspect` shows such a request as `outermost`.

### JSON of `aw check` and `aw inspect`

Some fields of `aw check --json` and `aw inspect --json` hold text written for people. Beside each is a field for programs. The text fields will be removed in a later release, so read these instead:

| Command | Text field | Read instead |
|---|---|---|
| `aw check` | `manifest` | `manifest_path`: the absolute path |
| | `hooks[].kind` | `hooks[].kinds`, a list, and `hooks[].stack` |
| | `hooks[].digest` | `hooks[].sha256`: the whole digest |
| | `hooks[].grants[]` | `hooks[].granted_permissions[]`: permissions, as below |
| | `hooks[].ungranted[]` | `hooks[].ungranted_permissions[]`: permissions |
| | `hooks[].settings[]` | `hooks[].setting_values[]`: `{ key, value, secret, source, flag, command }`; `value` is `null` when the setting is not set or `secret` is true, and `source` is `default`, `manifest` or `null` |
| | `hooks[].references[]` | `hooks[].secret_references[]`: `{ var, path }` |
| `aw inspect` | `path` | `source`: `{ "kind": "file", "path" }` with the absolute path, or `{ "kind": "registry", "source" }` |
| | `world` | `hooks_version`: the version of the `aw:hooks` package |
| | `requested[]` | `requested_permissions[]`: permissions |
| | `setup[]` | `setup_presets[]`: `{ id, label, permissions, key_var }`; `key_var` is the variable the key is read from, or `null` |
| | `tools[].description` | `tools[].full_description` |
| | `settings[].takes`, `config[].takes` | `type`, as the component's [metadata](06-wit-interfaces.md) declares it, such as `"int"`, `{"list": "string"}` or `{"map": "secret"}`; the shape of a `"json"` setting is the `type` of the config key of the same name |
| | `config[].default` | `default_value`, a JSON value, or `default_doc`, words for a default worked out at run time; the other is `null` |

In the report of a manifest you have not approved, `sha256`, `ungranted_permissions` and `setting_values` are `null`, and so is `kinds` for a hook whose entry has no `kind`: nothing was loaded that says.

A permission is an object with a `kind`:

| `kind` | Other fields |
|---|---|
| `fs` | `host`, the absolute directory granted (left out of a request); `guest`, where the hook sees it, or `null`; `mode`: `read-only` or `read-write` |
| `add-dir` | `mode`, for every directory given with `--add-dir` |
| `http` | `host`, a name or a pattern such as `*.example.com`; `port`, or `null` for any |
| `scheme` | `scheme`: `http` |
| `env` | `var` |
| `process` | `program` |
| `conversation` | `access`: `write` |
| `status` | `lines`, the most it may show |
| `terminal`, `manifest`, `suggest`, `stdio` | none |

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

A manifest you did not name (`./aw.toml`, or a path in `$AW_MANIFEST`) could have come with a cloned repository, and it decides which hooks run and what they may do. Before aw fetches, writes or runs anything of it, it shows what the manifest adds to the defaults and asks `Trust this manifest? [y/N]`; type `y` or `yes` and Enter to approve. aw asks again only when the file, its lock or its plugins change in a way that widens what the agent can do (the same test as for a [reload](03-manifests.md#reloading)). Without a terminal to ask, aw stops with [AW0152](08-error-reference.md#aw0152); a no is [AW0153](08-error-reference.md#aw0153). What you approved is kept in the state directory under `trust/`. A manifest named with `-m` or `aw run <NAME>`, and the default manifest, are never asked about.

`aw update` asks the same question before it fetches anything. `aw check` never asks: it reads an unapproved manifest offline, lists its hooks as written without fetching or running them, and says how to approve it. Neither needs the variables a manifest's config reads, such as an API key: `aw check` warns about each one that is not set, and `aw check --json` lists them under `unset`. [`aw trust`](#aw-trust) shows the question without running the agent; `aw trust --yes` approves without a terminal (in CI, after you have read the manifest), and `aw trust --forget` makes aw ask again.

When a hook that may start programs (a `process` grant) names a `file` in its config, such as the `mcpServers` file of `aw-mcp`, that file decides what runs, so it is part of what you approve: the question lists the servers it names, and aw asks again when the file's contents change.

### The aw home

`$AW_HOME` if set; else `~/.aw` if it exists; else the XDG base directories (`$XDG_CONFIG_HOME/aw`, `$XDG_CACHE_HOME/aw`, `$XDG_DATA_HOME/aw`, `$XDG_STATE_HOME/aw`).

| Role | In `$AW_HOME` or `~/.aw` | Holds |
|---|---|---|
| config | `manifests/` | named manifests and their locks |
| cache | `cache/` | compiled components, `compiled/<digest>-<engine>.cwasm`, shared by every manifest; safe to delete |
| data | `data/` | data components keep across sessions |
| state | `state/` | `sessions/<id>/`, each session: its conversation (`conversation.jsonl`, its blobs in `blobs/`), each hook's `aw:host/state` values (`hooks/<hook>/<key>`), what it runs (`session.json`) and the `lock` the running aw holds; `logs/<manifest>/<id>.jsonl`, its log; `history/<manifest>-<hash>`, the chat's line history |

Each of state, data and cache moves with its flag, then its `AW_*` variable; state and data also with `[aw.paths]` in the manifest. A manifest cannot move the cache, because aw runs the compiled code in it natively. The log file moves with `--log-file`, then `AW_LOG_FILE`, then `file` in the manifest's `[aw.log]`. Apart from its lock file, aw writes nothing next to a manifest.

Never share the compiled cache or put it in a synced folder: aw runs the code in it natively, outside the sandbox, so anyone who can write to it can run code as you. aw keeps `compiled/` readable and writable by you only.

### Session logs

Each line of a session log is one JSON record:

```json
{"time":"2026-12-11T09:30:00.123Z","level":"info","session":"0193…","hook":"context","message":"prepared request","fields":{"tokens":1200}}
```

Records at or above `[aw] log.stderr` (default `warn`) are also shown on stderr.

[← WIT interfaces](06-wit-interfaces.md) · [Back to contents](contents.md) · [Next: Error reference →](08-error-reference.md)
