# Errors

Every error aw shows has a stable code, a one-sentence message, a pointer into the manifest when one is involved, and a fix:

```
error[AW0213]: hook `fetch` was denied network access to api.example.com:443
  --> aw.toml:14:1
   |
14 | [[hook]]
15 | name = "fetch"
   |
help: grant it in the hook's permissions:
      permissions = { http = ["api.example.com:443"] }
```

Run with `-v` to see the underlying causes beneath an error.

## Exit codes

| Code | Meaning | Error codes |
|---|---|---|
| 0 | Success | |
| 1 | Runtime failure | `AW02xx` |
| 2 | Invalid usage or configuration | `AW01xx`, `AW05xx` |
| 3 | Integrity failure | `AW03xx` |
| 4 | Not found | `AW04xx` |
| 130 | Interrupted | `AW0600` |

## Manifest and configuration

## AW0100
The manifest exists but could not be read. Check that it is a readable file.

## AW0101
The manifest is not valid TOML. The pointer marks where parsing stopped.

## AW0102
A field is unknown, missing or has the wrong type, for example `nmae = "x"` or `limits = 5`. See [manifest.md](manifest.md) for every field.

## AW0103
`[aw] manifest` names a format version this aw cannot read. This release reads `manifest = 1`.

## AW0104
Two `[[hook]]` entries have the same `name`. Names must be unique; a manifest entry with the name of a default hook replaces it.

## AW0105
`kind` is not one of `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`, `lifecycle`.

## AW0106
A hook has no component. Add `path = "<file>.wasm"`.

## AW0107
A hook uses `source = "…"`. This release loads local files only: build the component and point `path` at it.

## AW0108
`uses` binds a kind to a named stack that has no hooks of that kind. Add a hook with that `stack`, or remove the entry from `uses`.

## AW0109
A hook or stack name has characters aw does not allow. Use lowercase letters, digits, `-` and `_`, starting with a letter or digit.

## AW0110
A permission grant is malformed. Grants look like:

```toml
permissions = { fs = [{ host = "{cwd}", guest = "/work", mode = "ro" }], http = ["api.example.com:443"], env = ["NAME"] }
```

`guest` must be an absolute path, `mode` is `ro` (default) or `rw`, HTTP grants are `host:port`.

## AW0111
A limit is out of range. `memory_mb` is 1 to 4096, `call_timeout_ms` is 1 to 3600000.

## AW0112
No hook has `kind = "driver"`. A session needs exactly one driver to run its loop.

## AW0113
More than one hook is a driver. Remove one, or give it another kind.

## AW0114
A config value reads a secret with `{ env = "NAME" }`, but `NAME` is not set. Set it before running aw. The value is passed only to that hook.

## AW0115
`sha256` is not a SHA-256 digest. Use 64 lowercase hex digits, as `sha256sum` prints them.

## AW0116
`uses` or `stack` names the driver kind. A session has one driver, so drivers have no stacks.

## AW0120
No manifest was given and none was found. aw looks, in order, at `-m <path>`, `aw run <name>`, `$AW_MANIFEST`, `./aw.toml` and `manifests/default.toml` in the aw home. Create `aw.toml` or pass `-m <path>`.

## AW0121
aw cannot find a home directory: `AW_HOME` is not set and the user has none. Set `AW_HOME`.

## Runtime

## AW0200
The WebAssembly engine could not start. This is a bug in aw; please report it.

## AW0201
A hook trapped. Inside a session, the call fails, the error is shown and the session continues with a fresh instance of the hook; if the driver traps, the session ends. Run with `-v` to see the trap.

## AW0202
A hook tried to grow its memory past its cap (`limits.memory_mb`, default 256). Raise the cap in the hook's `limits`.

## AW0203
A hook computed for longer than its per-call deadline (`limits.call_timeout_ms`, default 30000). Time spent waiting on other hooks, the network or the user does not count. Raise the deadline in the hook's `limits`.

## AW0204
The driver returned an error, ending the session. Check the hooks it calls and the session log.

## AW0205
A file in the aw home (the compile cache or session state) could not be written. Check that the directory is writable, or move it with `--cache-dir` or `--state-dir`.

## AW0206
The lock file could not be read or written. Check that its directory is writable.

## AW0207
A component file exists but could not be read.

## AW0208
A hook could not be linked to its neighbours. Rebuild the component against `aw:hooks@0.1.0`.

## AW0209
A directory granted with `permissions.fs` could not be opened.

## AW0210
The working directory could not be read, for example because it was deleted. Run aw from a directory that exists.

## AW0211
aw could not set up its runtime, usually because the process hit a resource limit such as the number of threads or open files. Run with `-v` to see the cause.

## AW0213
A hook made an HTTP request to a host it was not granted. The request fails inside the hook and the session continues. Grant the host in the hook's `permissions.http` if it should be allowed.

## Integrity

## AW0301
A component's bytes no longer match the digest pinned in the lock file. If the change is expected, run `aw update` to pin the new digest.

## AW0302
A component's bytes do not match the `sha256` in its manifest entry (or, for a default hook, the digest the release pins). Update `sha256` if the change is expected.

## AW0303
The file is a core WebAssembly module or not WebAssembly at all. Build it as a WASI 0.3 component for the `wasm32-wasip3` target.

## AW0304
The component targets WASI 0.2. aw runs WASI 0.3 components only; rebuild it for `wasm32-wasip3`.

## AW0305
The component does not export the interface of its hook's `kind`, for example a model hook without `aw:hooks/model@0.1.0`.

## AW0306
The component imports an interface aw does not provide. aw provides WASI 0.3, `wasi:config/store`, `aw:host/state`, `aw:host/log` and the `aw:hooks` interfaces.

## AW0307
The component failed validation or compilation; the file may be truncated or corrupt.

## AW0308
The lock file is not valid. Delete it and run `aw update` to pin the current components.

## Not found

## AW0401
The manifest given with `-m` or `$AW_MANIFEST` does not exist.

## AW0402
No manifest with that name is in the aw home's `manifests/` directory. The fix lists the names that exist.

## AW0403
A hook's component file does not exist. Build it, or fix `path`.

## AW0404
A directory granted with `permissions.fs` does not exist.

## Usage

## AW0500
The command line is invalid. Run `aw --help`.

## AW0501
A hook asked the user something, such as whether a tool call may run, but aw is not running in a terminal: its input or output is piped. Run aw in a terminal, or use hooks that do not ask, such as a gate that allows the tools you trust.

## AW0600
aw was interrupted with Ctrl-C.
