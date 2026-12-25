//! What every error code means, at length: the source of `aw explain` and
//! `docs/08-error-reference.md`.

use crate::error::AwError;
use crate::frontend::Frontend;

/// One error code and its explanation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorDoc {
    /// The code, e.g. `AW0213`.
    pub code: &'static str,
    /// What went wrong, as a phrase.
    pub summary: &'static str,
    /// The longer explanation, in Markdown.
    pub explanation: &'static str,
}

/// Every error code, in order.
pub const ERRORS: &[ErrorDoc] = &[
    ErrorDoc {
        code: "AW0100",
        summary: "the manifest could not be read",
        explanation: r#"The manifest exists but could not be read. Check that it is a readable file."#,
    },
    ErrorDoc {
        code: "AW0101",
        summary: "the manifest is not valid TOML",
        explanation: r#"The manifest is not valid TOML. The pointer marks where parsing stopped."#,
    },
    ErrorDoc {
        code: "AW0102",
        summary: "a manifest field is unknown, missing or of the wrong type",
        explanation: r#"A field is unknown, missing or has the wrong type, for example `nmae = "x"` or `limits = 5`. See [03-manifests.md](03-manifests.md) for every field."#,
    },
    ErrorDoc {
        code: "AW0103",
        summary: "unsupported manifest format version",
        explanation: r#"`[aw] manifest` names a format version this aw cannot read. This release reads `manifest = 1`. aw checks the version before any other field, so a manifest written for a newer aw gets this message rather than an unknown-field error; update aw to read it."#,
    },
    ErrorDoc {
        code: "AW0104",
        summary: "two hooks share a name",
        explanation: r#"Two `[[hook]]` entries have the same `name`. Names must be unique within a manifest. To replace a default hook, give the entry its name and `replace = true`."#,
    },
    ErrorDoc {
        code: "AW0105",
        summary: "unknown hook kind",
        explanation: r#"`kind` is not one of `driver`, `input`, `context`, `model`, `tools`, `gate`, `prompt`, `output`."#,
    },
    ErrorDoc {
        code: "AW0106",
        summary: "a hook has no component",
        explanation: r#"A hook has no component. Name one with `source = "aw:<name>@<version>"`, `source = "oci://<registry>/<repository>:<tag>"` or `path = "<file>.wasm"`."#,
    },
    ErrorDoc {
        code: "AW0107",
        summary: "a component source is not a valid reference",
        explanation: r#"A hook's `source`, or the source given to `aw add`, is not a reference aw can fetch. aw's own components are written `aw:<name>@<version>`, such as `aw:tools-fs@0.2`; any other OCI artifact `oci://<registry>/<repository>:<tag>` or `oci://<registry>/<repository>@sha256:<digest>`. Local files use `path` instead."#,
    },
    ErrorDoc {
        code: "AW0108",
        summary: "`uses` names a stack with no hooks",
        explanation: r#"`uses` binds a kind to a named stack that has no hooks of that kind. Add a hook with that `stack`, or remove the entry from `uses`."#,
    },
    ErrorDoc {
        code: "AW0109",
        summary: "invalid hook or stack name",
        explanation: r#"A hook or stack name has characters aw does not allow. Use lowercase letters, digits, `-` and `_`, starting with a letter or digit."#,
    },
    ErrorDoc {
        code: "AW0110",
        summary: "invalid permission grant",
        explanation: r#"A permission grant is malformed. Grants look like:

```toml
permissions = { fs = [{ host = "{cwd}", mode = "ro" }], http = ["api.example.com:443"], env = ["NAME"] }
```

An fs grant needs a non-empty `host`. `guest` is optional: left out, the hook sees the directory at its host path; given, it must be an absolute path. `mode` is `ro` (default) or `rw`. HTTP grants are `host:port`."#,
    },
    ErrorDoc {
        code: "AW0111",
        summary: "invalid limit",
        explanation: r#"A limit is out of range. `memory_mb` is 1 to 4096, `call_timeout_ms` is 1 to 3600000."#,
    },
    ErrorDoc {
        code: "AW0112",
        summary: "no driver hook",
        explanation: r#"No hook is a driver: none has a component that exports `aw:hooks/driver` without a `kind` that leaves `driver` out. A session needs exactly one driver to run its loop."#,
    },
    ErrorDoc {
        code: "AW0113",
        summary: "more than one driver hook",
        explanation: r#"More than one hook is a driver. A hook joins every kind its component exports, so a component that exports `driver` is a driver unless its `kind` leaves `driver` out. Remove one, or narrow its `kind` to other kinds."#,
    },
    ErrorDoc {
        code: "AW0114",
        summary: "a config secret names an unset variable",
        explanation: r#"A config value reads a secret with `{ env = "NAME" }`, but `NAME` is not set. The error points at the reference, at any depth of the config. Set it before running aw. The value is passed only to that hook.

The commands that start hooks need the variable: `aw`, `aw run` and `aw test`, and a reload or a manifest edit while an agent runs. `aw check`, `aw update` and `aw trust` do not: they start no hook, so they work without it, and `aw check` warns about each variable that is not set. A variable set to an empty value counts as not set."#,
    },
    ErrorDoc {
        code: "AW0115",
        summary: "invalid sha256",
        explanation: r#"`sha256` is not a SHA-256 digest. Use 64 lowercase hex digits, as `sha256sum` prints them."#,
    },
    ErrorDoc {
        code: "AW0116",
        summary: "a driver stack was named",
        explanation: r#"`uses` or `stack` names the driver kind. A session has one driver, so drivers have no stacks."#,
    },
    ErrorDoc {
        code: "AW0117",
        summary: "the manifest needs a newer aw",
        explanation: r#"`[aw] requires` says which aw versions the manifest is written for, as a version requirement such as `">=0.2"`, and this aw is not one of them. aw checks it before anything else in the manifest, so a manifest that uses fields a newer aw added gets this message rather than an unknown-field error. Update aw, or change `requires` if the manifest works with this version."#,
    },
    ErrorDoc {
        code: "AW0118",
        summary: "a hook is named like a hook of a layer below",
        explanation: r#"Hooks come together in layers: the release's defaults, then the manifest (and, later, bases, plugins and agent overrides). A hook named like a hook of a layer below would replace it, so aw asks you to say so: add `replace = true` to the entry to replace that hook in its place. To keep both, give the new hook another name. To drop the hook below, list it in `[aw] remove`. See the layers in [03-manifests.md](03-manifests.md#layers)."#,
    },
    ErrorDoc {
        code: "AW0119",
        summary: "`replace` or `remove` names no hook below",
        explanation: r#"`replace = true` replaces a hook of a layer below, and `[aw] remove` drops one, by name. The name given is not the name of any hook below the manifest, for example because of a typo, or because `defaults = false` left the defaults out. The message lists the names there are."#,
    },
    ErrorDoc {
        code: "AW0120",
        summary: "no manifest found",
        explanation: r#"No manifest was given and none was found. aw looks, in order, at `-m <path>`, `aw run <name>`, `$AW_MANIFEST`, `./aw.toml` and `manifests/default.toml` in the aw home. Create `aw.toml` or pass `-m <path>`."#,
    },
    ErrorDoc {
        code: "AW0121",
        summary: "no aw home",
        explanation: r#"aw cannot find a home directory: `AW_HOME` is not set and the user has none. Set `AW_HOME`."#,
    },
    ErrorDoc {
        code: "AW0122",
        summary: "a manifest with that name already exists",
        explanation: r#"`aw init` would overwrite a manifest that already exists. Edit it, delete it, or create another with `aw init --global <name>`."#,
    },
    ErrorDoc {
        code: "AW0123",
        summary: "the model provider's API key is not set",
        explanation: r#"The provider chosen during setup reads its API key from an environment variable that is not set. Set it, for example in your shell profile, and run `aw` again. aw never asks for the key itself or writes it to a manifest: the manifest reads it with `{ env = "NAME" }` when the agent runs."#,
    },
    ErrorDoc {
        code: "AW0124",
        summary: "the manifest already has a hook with that name",
        explanation: r#"`aw add` names the new hook after the component file, and the manifest already has a hook with that name. Pick another with `--name`."#,
    },
    ErrorDoc {
        code: "AW0125",
        summary: "a hook test case is invalid",
        explanation: r#"A test case file in a hook crate's `tests/` directory is not valid TOML or has a field `aw test` does not know. The pointer marks the field. See [05-writing-hooks.md](05-writing-hooks.md#testing) for the format."#,
    },
    ErrorDoc {
        code: "AW0126",
        summary: "the manifest has no model hook to record with",
        explanation: r#"`aw test --record` sends the test's model requests to the model hooks of the selected manifest, and that manifest has none. Select one that has, with `-m <path>` or a name."#,
    },
    ErrorDoc {
        code: "AW0127",
        summary: "invalid manifest name",
        explanation: r#"`aw init --global` names a manifest in the aw home's `manifests/` directory. Names are 1 to 64 lowercase letters, digits, `-` and `_`, starting with a letter or digit."#,
    },
    ErrorDoc {
        code: "AW0128",
        summary: "`AW_REGISTRY_AUTH` is invalid",
        explanation: r#"`AW_REGISTRY_AUTH` gives aw tokens for private registries, as comma-separated `<registry>=<token>` or `<registry>=<user>:<token>` entries, for example `ghcr.io=ghp_…`. aw sends each token only to its own registry."#,
    },
    ErrorDoc {
        code: "AW0129",
        summary: "`:` in a hook name is reserved for plugins",
        explanation: r#"Hooks a plugin brings are named `<plugin>:<hook>`, so they never share a name with your own hooks and never replace one by accident. A manifest entry may use such a name only to replace that plugin hook, with `replace = true`. Name your own hooks without `:`."#,
    },
    ErrorDoc {
        code: "AW0130",
        summary: "a variable that moves a model's endpoint holds no address",
        explanation: r#"A model setup preset can read its endpoint from an environment variable, as the Ollama preset reads `OLLAMA_HOST`. The variable is set but holds neither a host and port, such as `localhost:11434`, nor an `http://` or `https://` URL, so aw cannot tell where the model runs. Set it to an address, or unset it to use the preset's default endpoint."#,
    },
    ErrorDoc {
        code: "AW0131",
        summary: "a test case picks a kind its component does not export",
        explanation: r#"The test case's `kind` names a kind the hook crate's component does not export. Fix `kind` in the case, or leave it out when the component exports one kind; `aw inspect` lists the kinds it exports."#,
    },
    ErrorDoc {
        code: "AW0132",
        summary: "a model component declares no setup presets",
        explanation: r#"`aw init --model <source>` and `aw add` set a model hook up from the setup presets its component declares in its `aw:metadata`: the model to use, where its API key comes from and the hosts it talks to. This component declares none. Build it with a preset, `#[aw::hook(setup(id = "...", label = "...", model = "..."))]` in aw-sdk, or add it with `aw add` and write its `config` by hand."#,
    },
    ErrorDoc {
        code: "AW0133",
        summary: "the manifest changes a setting its component does not declare",
        explanation: r#"A hook's `settings.<key>` entry names a setting its component does not declare. A component declares its settings in its `aw:metadata`; `aw inspect <component>` lists them. Fix the key, or remove the entry."#,
    },
    ErrorDoc {
        code: "AW0134",
        summary: "two hooks claim one flag or slash command",
        explanation: r#"Settings and commands from different hooks would take the same flag, such as `--model`, or the same slash command, such as `/model`. aw does not pick one for you. Pick the one the bare name reaches in `[aw.aliases]`, as `model = "router.model"`, or rename one in its hook's entry with `settings.<key> = { flag = "<new-name>" }` or `command = "<new-name>"`. A hidden or renamed flag or command frees the name. `aw check` reports every collision."#,
    },
    ErrorDoc {
        code: "AW0135",
        summary: "an alias names no setting or command",
        explanation: r#"An `[aw.aliases]` entry names a hook's setting as `<hook>.<key>` or a hook's command as `<hook>:<command>`. This one names a hook the manifest does not have, a setting its component does not declare, or is not written in either form."#,
    },
    ErrorDoc {
        code: "AW0136",
        summary: "a setting would take one of aw's own flags or commands",
        explanation: r#"aw's own flags, such as `--manifest` and `--prompt`, and its own slash commands, such as `/set`, cannot be taken by a hook's setting or an alias. Rename the setting's flag or command in its hook's entry, as `settings.<key> = { flag = "<new-name>" }`, or hide it with `flag = false`."#,
    },
    ErrorDoc {
        code: "AW0137",
        summary: "the manifest gives a setting more than its component allows",
        explanation: r#"A manifest can hide, rename or lock what a component declares: `settings.<key> = { flag = false, runtime = false, command = "e" }`. It cannot let a setting change while the session runs when the component does not allow it, and a setting that holds a secret can never be a flag or command. Remove the entry, or the part of it that widens the setting."#,
    },
    ErrorDoc {
        code: "AW0138",
        summary: "a flag or `/set` value is not of the setting's type",
        explanation: r#"Each setting takes one type: a string, `true` or `false`, a whole number, a number, one of a fixed set of values, or JSON. The value given is not one it takes, so nothing changed. `/set <hook>.<key>` without a value shows the values a setting takes, and `aw --help` lists each flag's values."#,
    },
    ErrorDoc {
        code: "AW0139",
        summary: "a flag or `/set` value is a reference",
        explanation: r#"Values given with a flag or `/set` are literal: aw never reads `{ env = "NAME" }`, `{ env = "NAME", format = "Bearer {}" }` or any other reference from them, at any depth, so a command line or chat cannot make a hook read a secret it was not given. Put secrets in the hook's `config` in the manifest, where `{ env = "NAME" }` is read when the session starts."#,
    },
    ErrorDoc {
        code: "AW0140",
        summary: "no setting has that name",
        explanation: r#"`/set` takes a setting as `<hook>.<key>`, or as `<key>` when only one hook has it. Only settings that may change while the session runs can be set; `/set` without arguments lists them with their values."#,
    },
    ErrorDoc {
        code: "AW0141",
        summary: "the setting cannot change while the session runs",
        explanation: r#"The component does not allow this setting to change during a session or the manifest locks it with `runtime = false`. Set it before the session starts, in the hook's `config` or with its flag."#,
    },
    ErrorDoc {
        code: "AW0142",
        summary: "a manifest edit names a hook the manifest file does not have",
        explanation: r#"A hook granted `manifest = true` edits the running agent's manifest through `aw:host/manifest`, one structured edit at a time. Edits that change an entry (its config, permissions, limits, place or binding) need the entry to be in the manifest file. A hook from aw's defaults is not: replace it with an entry of the same name and `replace = true`, which the edit can then change, or remove it, which adds it to `[aw] remove`."#,
    },
    ErrorDoc {
        code: "AW0143",
        summary: "a granted directory cannot be seen at its host path",
        explanation: r#"An fs grant without `guest` lets the hook see the directory at its host path, symbolic links resolved, so a file the hook names has the same path as in the shell and the programs it starts. A WASI path is UTF-8 and starts with `/`, and this directory's path is not one: it is not UTF-8, or not in that form (as on Windows). Give the grant the absolute path the hook should see it at instead:

```toml
permissions = { fs = [{ host = "{cwd}", guest = "/work" }] }
```

The hook then reports paths under `/work`, which programs it starts do not see. A directory given with `--add-dir` is always seen at its own path; grant one like this in the manifest instead."#,
    },
    ErrorDoc {
        code: "AW0144",
        summary: "two granted directories at one guest path",
        explanation: r#"Two fs grants of one hook would show their directories at the same path inside the sandbox, so one would hide the other. A grant without `guest` is seen at its host path, symbolic links resolved, so two grants of the same directory clash too. Remove one of the grants, or give one a different `guest` path. A directory given with `--add-dir` that the hook is granted already is no error: it keeps the grant the manifest names. It is one only when another grant's `guest` is that directory's own path."#,
    },
    ErrorDoc {
        code: "AW0145",
        summary: "the manifest's `[aw.terminal]` table is not valid",
        explanation: r#"`[aw.terminal]` says what aw tells the terminal during a chat: `osc` is "auto" (only terminals aw knows show progress and titles), "on" or "off", and `title` is the window title while aw runs, using `{state}` (working, needs you, error, or nothing when idle) and `{manifest}` (the manifest's name). `program_status` is "on" or "off": whether aw reports its state with OSC 7501, which `osc = "off"` turns off too. Use one of those values and placeholders; an empty `title` leaves the title alone."#,
    },
    ErrorDoc {
        code: "AW0146",
        summary: "a hook's config does not match what its component reads",
        explanation: r#"A component built with aw-sdk declares every config key it reads, with its type and whether it is required, and aw checks a hook's `config` against that before the hook starts: when the agent starts, and before a manifest edit is written. The error names the key: it is not one the component reads, its value is of the wrong type (such as a string where the component takes a list of strings), it is not one of the values the key takes, or a required key is missing. The fix shows the key written correctly and what it does. `aw inspect <component>` lists every key; the model sees them through `manifest_available`.

```toml
config = { program = ["cargo"] }   # a list of strings, not program = "cargo"
```

A problem inside a value, such as a key of a table or an item of a list, is [AW0147](#aw0147) or [AW0148](#aw0148)."#,
    },
    ErrorDoc {
        code: "AW0147",
        summary: "a table in a hook's config has a key its component does not read",
        explanation: r#"A hook's config holds a table the component declares with fixed keys (such as a price per model, `{ input, output }`), and one of its keys is not one of them. The message names the table by its path and the fix lists the keys it takes. `aw inspect <component>` shows every key's type.

```toml
config = { prices = { claude-opus-5-5 = { input = 5.0, output = 25.0 } } }   # not `inptu`
```"#,
    },
    ErrorDoc {
        code: "AW0148",
        summary: "a value inside a hook's config is not of its type",
        explanation: r#"A value inside a hook's config, such as an item of a list or a value of a table, is not of the type the component declares for it, is not one of the values it takes, or a key the table needs is missing. The message names the value by its path, as `headers."api.github.com".Authorization` or `fields[1]`, and the fix shows it written right. `aw inspect <component>` shows every key's type with an example."#,
    },
    ErrorDoc {
        code: "AW0149",
        summary: "a secret reference in a hook's config is malformed",
        explanation: r#"A secret reference has exactly `env`, the variable, and optionally `format`, a string with one `{}` where the value goes. At a secret position, other keys (such as `prefix`), a missing or misspelt `env`, and a non-string or invalid variable name are refused rather than read as plain text. Inside opaque config that takes secrets, scalar `env` values and case mistakes are checked too; an `env` dictionary remains data, with its values checked recursively. A table of exactly `env` and a non-string `format` is refused before any variable is read.

```toml
headers = { "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {}" } } }
```"#,
    },
    ErrorDoc {
        code: "AW0150",
        summary: "a secret reference is where the hook's component takes no secret",
        explanation: r#"A component says where its config takes secrets, such as `api_key` or the header values of `aw-tools-fetch`. A `{ env = "NAME" }` anywhere else is refused, so a secret cannot be routed to a place that was not meant to hold one. Write a literal value there, or move the reference to a position the message lists. `aw inspect <component>` lists where it takes secrets."#,
    },
    ErrorDoc {
        code: "AW0151",
        summary: "a secret reference's `format` is invalid",
        explanation: r#"`format` puts the secret into a fixed text: `format = "Bearer {}"` sends `Bearer <value>`. It must hold exactly one `{}`, write a literal brace as `{{` or `}}`, have no control characters such as line breaks, and be at most 256 bytes. aw checks it before reading the variable."#,
    },
    ErrorDoc {
        code: "AW0152",
        summary: "a manifest you did not choose is not approved, and aw cannot ask",
        explanation: r#"With no `-m` and no name, aw uses the `aw.toml` of the directory it starts in, or the path in `$AW_MANIFEST`. Such a file can come from anywhere (a cloned repository ships one like any other file) and it decides which hooks run and what they are granted, so aw runs it only after you approve it at the terminal: the first time, and again when it changes in a way that widens what the agent can do. Here no one could be asked (input is not a terminal, or aw runs in stdio mode), so nothing of the manifest was fetched, written or run. Run `aw trust` (or `aw`) in a terminal in that directory to read and approve it, or name the manifest yourself with `-m <path>`: a manifest you name is your own choice and is not asked about. Where no one can ever be asked, such as a script, `aw trust --yes` approves the manifest as it is now without showing it; read it first with `aw check`, which fetches and runs nothing of an unapproved manifest. `aw update` asks the same question before it fetches anything, and `aw trust` itself reports this error when it has no terminal and no `--yes`."#,
    },
    ErrorDoc {
        code: "AW0153",
        summary: "you did not trust the manifest, so nothing ran",
        explanation: r#"aw asked whether to trust a manifest you did not choose with `-m` (the `aw.toml` of the directory it started in, or the path in `$AW_MANIFEST`) and the answer was not yes. Nothing of it was fetched, written or run. `aw check` shows what it grants without fetching or running anything; `aw trust` asks again and records a yes; `-m <path>` or `aw run <name>` runs another manifest."#,
    },
    ErrorDoc {
        code: "AW0154",
        summary: "two hooks offer a tool of the same name",
        explanation: r#"The model calls a tool by its name, and the hooks of a tools stack are asked in order, so of two tools with one name only the first hook's would ever run: a hook added later could take the place of a tool you trust, or be hidden by one. aw therefore lists every tools hook's tools when a session starts and when a reload changes the hooks, and refuses to start, or to reload, when two hooks offer the same name, or one hook offers a name twice. Give one of the tools another name where its hook has a setting for that (an MCP server's name is the first part of its tools' names), or remove one of the hooks. A tools stack whose tools cannot be listed at that moment is not checked, with a warning. If a hook starts to offer another hook's tool name later, while the session runs, aw keeps the tool with the hook that had it, leaves the other out of the list with a warning, and refuses calls to that name if the new one would take them."#,
    },
    ErrorDoc {
        code: "AW0155",
        summary: "a session's record cannot be used",
        explanation: r#"Each session keeps a record of what it runs, `session.json` in its directory, and `--resume` reads it. This one states a format version this aw does not know, so a newer aw wrote it, or it is not a record aw wrote at all. aw resumes nothing from a record it cannot read whole. Update aw to carry the session on, or start a new session. See [06-wit-interfaces.md](06-wit-interfaces.md) for the format."#,
    },
    ErrorDoc {
        code: "AW0156",
        summary: "`AW_PROGRAM_STATUS` holds a value aw does not know",
        explanation: r#"`AW_PROGRAM_STATUS` says whether a chat reports its state to the terminal with OSC 7501: `on` or `1`, or `off` or `0`. It goes before the manifest's `[aw.terminal] program_status`, but not before `osc = "off"`, which turns off everything aw tells the terminal. Set one of those values, or unset the variable to follow the manifest."#,
    },
    ErrorDoc {
        code: "AW0160",
        summary: "an fs grant's path holds a placeholder aw does not know",
        explanation: r#"An fs grant's `host` path may hold three placeholders: `{cwd}`, the directory aw was started in, `{home}`, your home directory, and `{add-dir}`, every directory given with `--add-dir`, which must be the whole path and takes no `guest`. Any other `{…}` is refused rather than read as part of a directory name, so a typo cannot grant a directory you did not mean. Use one of the three, or write the path out:

```toml
permissions = { fs = [{ host = "{cwd}", mode = "ro" }, { host = "{home}/.agents/skills", mode = "ro" }] }
```"#,
    },
    ErrorDoc {
        code: "AW0161",
        summary: "an fs grant names `{home}` and there is no home directory",
        explanation: r#"An fs grant's `host` path uses `{home}`, and aw found no home directory for the user running it (`HOME` is unset). Write the directory out in full instead, or set `HOME`."#,
    },
    ErrorDoc {
        code: "AW0162",
        summary: "`--add-dir` was given, and no hook takes the directories",
        explanation: r#"`--add-dir` names more directories for one run, and the manifest says which hooks get them and with what access: those with an fs grant of `{add-dir}`. No hook of this manifest has one, so the agent could not open the directories, and nothing ran. Add the grant to each hook that should have them, such as the file tools:

```toml
permissions = { fs = [{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "rw" }] }
```

`mode = "ro"` lets the hook only read them. `aw init` writes this grant when you let the agent edit files; a manifest made by an older aw does not have it. aw 0.2 refuses a manifest that does, with AW0160. See [03-manifests.md](03-manifests.md)."#,
    },
    ErrorDoc {
        code: "AW0170",
        summary: "a plugin's `process` grant is not a program inside the plugin",
        explanation: r#"A `[[plugin]]` entry grants a program as `./path`, which names a file in the plugin's directory, and that path does not resolve to a file inside it, symbolic links resolved. Grant a program the plugin ships, a program name found on PATH, or an absolute path."#,
    },
    ErrorDoc {
        code: "AW0171",
        summary: "a `[[plugin]]` entry needs `path` or `name`",
        explanation: r#"Each `[[plugin]]` entry names its directory with exactly one of `path`, relative to the manifest, and `name`, a directory in the `plugins` directory of your aw config."#,
    },
    ErrorDoc {
        code: "AW0172",
        summary: "`hooks.<name>` names a hook the plugin does not ship",
        explanation: r#"A `[[plugin]]` entry gives grants or config to an aw hook the plugin does not ship under `extensions."dev.prettysmart.aw".hooks`. Use one of the names the message lists, or remove the entry."#,
    },
    ErrorDoc {
        code: "AW0180",
        summary: "an http grant is not a valid pattern",
        explanation: r#"An `http` grant is `host:port`, or a pattern: `*.example.com:443` for any subdomain of `example.com` (not `example.com` itself), `*:443` for any public host on port 443, or `example.com:*` for any port of one host. `*` may stand only for the whole leftmost label or the whole host, and `*:*`, any host on any port, is refused. A pattern never matches an IP address or `localhost`, and never reaches an address that is not public: grant such hosts by name.

```toml
permissions = { http = ["docs.rs:443", "*.github.com:443"] }
```"#,
    },
    ErrorDoc {
        code: "AW0181",
        summary: "a `schemes` grant is not `http`",
        explanation: r#"The only scheme to grant is `http`; `https` is always allowed; `file:` URLs are governed by `fs`; `data:` URLs need no grant. aw enforces every grant itself, and it has no way to enforce a grant of any other scheme, so a manifest that lists one does not load.

Remove `data` from `schemes`. Replace `schemes = ["file"]` with an `fs` grant for the directory the hook reads:

```toml
permissions = { fs = [{ host = "{cwd}", mode = "ro" }] }
```

Plain-HTTP requests still need `http`, as a plugin's `permissions` do:

```toml
permissions = { http = ["localhost:11434"], schemes = ["http"] }
```"#,
    },
    ErrorDoc {
        code: "AW0200",
        summary: "the WebAssembly engine could not start",
        explanation: r#"The WebAssembly engine could not start. This is a bug in aw; please report it."#,
    },
    ErrorDoc {
        code: "AW0201",
        summary: "a hook trapped",
        explanation: r#"A hook trapped. Inside a session, the call fails, the error is shown and the session continues with a fresh instance of the hook; if the driver traps, the session ends. Run with `-v` to see the trap."#,
    },
    ErrorDoc {
        code: "AW0202",
        summary: "a hook exceeded its memory limit",
        explanation: r#"A hook tried to grow its memory past its cap (`limits.memory_mb`, default 256). Raise the cap in the hook's `limits`."#,
    },
    ErrorDoc {
        code: "AW0203",
        summary: "a hook exceeded its call deadline",
        explanation: r#"A hook computed for longer than its per-call deadline (`limits.call_timeout_ms`, default 30000). Time spent waiting on other hooks, the network or the user does not count. Raise the deadline in the hook's `limits`."#,
    },
    ErrorDoc {
        code: "AW0204",
        summary: "the driver returned an error",
        explanation: r#"The driver returned an error, ending the session. Check the hooks it calls and the session log."#,
    },
    ErrorDoc {
        code: "AW0205",
        summary: "a file aw writes could not be written",
        explanation: r#"A file in the aw home, such as the compile cache, session state or a named manifest, or a file of a new hook crate could not be written or removed. Files aw could not read are AW0225. Check that the directory is writable, or move the aw home's directories with `--cache-dir` or `--state-dir`."#,
    },
    ErrorDoc {
        code: "AW0206",
        summary: "the lock file could not be read or written",
        explanation: r#"The lock file could not be read or written. Check that its directory is writable."#,
    },
    ErrorDoc {
        code: "AW0207",
        summary: "a component file could not be read",
        explanation: r#"A component file exists but could not be read."#,
    },
    ErrorDoc {
        code: "AW0208",
        summary: "a hook could not be linked",
        explanation: r#"A hook could not be linked to its neighbours. Rebuild the component against the current `aw-sdk`."#,
    },
    ErrorDoc {
        code: "AW0209",
        summary: "a granted directory could not be opened",
        explanation: r#"A directory granted with `permissions.fs` could not be opened."#,
    },
    ErrorDoc {
        code: "AW0210",
        summary: "the working directory could not be read",
        explanation: r#"The working directory could not be read, for example because it was deleted. Run aw from a directory that exists."#,
    },
    ErrorDoc {
        code: "AW0211",
        summary: "aw could not start",
        explanation: r#"aw could not set up its runtime, usually because the process hit a resource limit such as the number of threads or open files. Run with `-v` to see the cause."#,
    },
    ErrorDoc {
        code: "AW0212",
        summary: "a hook crate did not build",
        explanation: r#"`aw test` builds the hook crate with `cargo build --release --target wasm32-wasip3` before testing it, and the build failed. Cargo's errors are shown above. Check that the `wasm32-wasip3` target is installed for the crate's toolchain."#,
    },
    ErrorDoc {
        code: "AW0213",
        summary: "a hook was denied network access",
        explanation: r#"A hook made an HTTP request to a host it was not granted. The request fails inside the hook and the session continues. Grant the host in the hook's `permissions.http` if it should be allowed."#,
    },
    ErrorDoc {
        code: "AW0214",
        summary: "a hook test failed",
        explanation: r#"A test case's calls did not produce what its golden file records, or a call failed. The difference is shown. If the new behaviour is right, delete the golden file and run `aw test` again to record it."#,
    },
    ErrorDoc {
        code: "AW0215",
        summary: "cargo could not be run",
        explanation: r#"`aw test` builds the hook crate with `cargo`, and it could not be started. Install Rust with rustup (https://rustup.rs) and check that `cargo` is on `PATH`."#,
    },
    ErrorDoc {
        code: "AW0216",
        summary: "a hook was denied starting a program",
        explanation: r#"A hook tried to start a program it was not granted. Programs must be granted exactly as the hook names them: `git` allows `git` found on `PATH`, not `/usr/bin/git`, `./git` or `sh -c git`. The start fails inside the hook and the session continues. Grant the program in the hook's `permissions.process` if it should be allowed; it then runs natively, with your rights. A hook that keeps trying is shown five times in a minute; after that aw says once that further denials are not shown, and goes on refusing them."#,
    },
    ErrorDoc {
        code: "AW0217",
        summary: "a registry could not be reached",
        explanation: r#"aw could not connect to the registry a component comes from, after retrying. Check the network connection and any proxy settings. With `-v` the underlying network error is shown. Components already in the cache load without the network."#,
    },
    ErrorDoc {
        code: "AW0218",
        summary: "a registry refused access to a component",
        explanation: r#"The registry answered 401 or 403. Registries such as ghcr.io answer this way both for private components and for names that do not exist, so check the source first. aw's own components (`aw:<name>@<version>`) are public, so for them this means the name or version is not published; a build of aw from source can use components built with `make guest` through `AW_DEV_COMPONENTS`. For a private component, give aw a token in `AW_REGISTRY_AUTH`, for example `export AW_REGISTRY_AUTH=ghcr.io=<token>`; a GitHub token needs the `read:packages` scope."#,
    },
    ErrorDoc {
        code: "AW0219",
        summary: "a registry answered with an unexpected status",
        explanation: r#"The registry answered with an HTTP status aw cannot act on, such as a server error that persisted after retries. Try again later."#,
    },
    ErrorDoc {
        code: "AW0220",
        summary: "a hook was denied writing the conversation",
        explanation: r#"Every hook may read the conversation, but only the driver may append to it or replace it, because it is the one record of the session the model sees. Any other hook needs `conversation = "write"` in its permissions, as a compaction hook does. The write fails inside the hook and the session continues. Grant it only to hooks you trust to rewrite what the model is told."#,
    },
    ErrorDoc {
        code: "AW0221",
        summary: "another aw is using the session",
        explanation: r#"Each session belongs to one aw process at a time, which holds a lock on `sessions/<id>/lock` until it exits, so two processes never interleave writes to the session's conversation or state. aw does not wait for the lock. Close the other aw, or start a new session."#,
    },
    ErrorDoc {
        code: "AW0222",
        summary: "a hook was denied status lines",
        explanation: r#"Hooks show status lines, such as a session's usage, through `aw:host/status`, and only with a grant of the most lines they may show: `permissions = { status = 2 }`, from 1 to 8. The hook asked to show lines without the grant, or more lines than it is granted. The call fails inside the hook, its lines stay as they were, and the session continues. `aw inspect` shows how many lines a component asks for."#,
    },
    ErrorDoc {
        code: "AW0223",
        summary: "a hook was denied the terminal",
        explanation: r#"Hooks read lines and keys from the user's terminal and write to it through `aw:host/terminal`, and only with `permissions = { terminal = true }`. aw's own input and chat output hooks have it; any other hook that reads input or shows output needs it in its manifest entry, which `aw add` offers when the component asks for it. Without it, reading and writing fail inside the hook, nothing reaches the terminal, and the session continues; aw says so once for each instance of the hook. Even with the grant, aw removes control characters and escape sequences other than colour and style, so a hook cannot move the cursor, clear the screen or rewrite lines above its own. Asking what the terminal supports and waiting for Ctrl-C need no grant."#,
    },
    ErrorDoc {
        code: "AW0224",
        summary: "a hook started a program with no directory to run it in",
        explanation: r#"A program a hook starts through `aw:host/process` runs in the working directory the hook names, which must be inside a directory the hook is granted, or else in the hook's first granted directory. This hook named none and is granted no directory, so the program did not start: aw never runs it in the directory aw itself was started in. Grant the hook the directory the program should work in, with `permissions = { fs = [{ host = "{cwd}" }] }`; `mode = "ro"` is the default. The hook sees the directory at its host path, so the paths it names are the ones the program uses."#,
    },
    ErrorDoc {
        code: "AW0225",
        summary: "a file aw reads could not be read",
        explanation: r#"A file aw reads outside a session, such as a component given on the command line, a hook crate's test case or a manifest to record with, exists but could not be read. Check that it exists and that you can read it."#,
    },
    ErrorDoc {
        code: "AW0226",
        summary: "the terminal could not be used",
        explanation: r#"aw asked a question, such as which model to use during first-run setup, but could not read the answer from the terminal or write the question to it. Run aw in a terminal it can read keys from, or write a manifest and pass it with `-m <path>`."#,
    },
    ErrorDoc {
        code: "AW0227",
        summary: "a hook could not start with its changed settings",
        explanation: r#"A setting changed with a slash command applies at the next turn: aw starts a new instance of the hook with the new value, keeping its state and the conversation. The new instance could not start, for example because a directory the hook is granted is gone or it ran out of memory, so the hook keeps running as it was, with its old settings. Fix the cause and change the setting again; `-v` shows why it failed."#,
    },
    ErrorDoc {
        code: "AW0228",
        summary: "a slash command failed",
        explanation: r#"A hook's slash command returned an error or failed. The session goes on. The message says what the hook reported; the session log has the rest."#,
    },
    ErrorDoc {
        code: "AW0229",
        summary: "several hooks have a command of that name",
        explanation: r#"More than one hook offers a slash command of this name, so the bare name reaches none of them. Type it with the hook's name, as `/<hook>:<command>`, or pick the one the bare name reaches in the manifest: `[aw.aliases]` then `<command> = "<hook>:<command>"`."#,
    },
    ErrorDoc {
        code: "AW0230",
        summary: "a changed manifest needs your approval, and aw is not chatting",
        explanation: r#"aw reloads the manifest when it changes on disk, on `/reload` and on `SIGHUP`. A change that widens what the agent can do (a new grant, secret, higher limit, registry or directory outside the manifest's, new code for a hook with grants, or replacing an input, prompt or output hook or changing a gate’s policy) applies only after you approve it at the terminal. Without a chat, as with `aw run -p` or piped input, nobody can approve it, so the agent runs on as it was. The file stays as it is. Restart aw to load the changed manifest."#,
    },
    ErrorDoc {
        code: "AW0231",
        summary: "a changed manifest could not be loaded",
        explanation: r#"After the manifest changes, aw reloads it at the next boundary that may take the change: between two tool steps of a turn when the driver allows and the change only touches model, context, tools or gate hooks, otherwise at the start of the next turn. The changed file could not be read or resolved, a component could not be fetched or started, or the change needs a restart because it changes the driver, `[aw.paths]` or `[aw.log]`. The agent runs on as it was, with the conversation and every hook's state. The message gives the cause and its fix; fix the manifest and save it again, or type `/reload`.

A plugin whose files changed since `aw.lock` pinned them has this error too: at a reload, and when aw starts one of the plugin's hooks while the agent runs (at its first use, again after a failure, or when `/set` re-creates it). Then the hook is not started, nothing of it runs, and the calls that needed it fail. Put the plugin's files back as they were, or, if you trust the change, pin the plugin again with `aw update`, which reloads the manifest."#,
    },
    ErrorDoc {
        code: "AW0232",
        summary: "the manifest could not be watched",
        explanation: r#"aw watches the manifest it runs, and its lock file, so changes apply without a restart. It could not read the file to watch it. This is a warning: the session goes on, and `/reload` still queues a reload."#,
    },
    ErrorDoc {
        code: "AW0233",
        summary: "a hook was denied the manifest",
        explanation: r#"Hooks read and change the running agent's manifest through `aw:host/manifest`, and only with `permissions = { manifest = true }`, which `aw add` offers when the component asks for it (`aw-tools-manifest` does). Without it, the call fails inside the hook and the session continues. Even with the grant, every change goes through the same classification as a reload: anything that widens what the agent can do asks you first."#,
    },
    ErrorDoc {
        code: "AW0234",
        summary: "a hook may not edit that manifest entry",
        explanation: r#"A hook granted `manifest = true` changes the manifest, but never its own entry nor any entry that holds the `manifest` grant, whatever the change and even when you would approve it: otherwise a hook could raise its own grants or limits, or those of another hook that edits the manifest. Nothing was changed. Edit that entry in the manifest file yourself; aw reloads it when the driver allows or at the next turn, and asks before anything widens."#,
    },
    ErrorDoc {
        code: "AW0235",
        summary: "the manifest changed on disk since the session loaded it",
        explanation: r#"A hook edits the manifest file the session runs, so each edit starts from that file. Someone else changed it since (you, an editor or another program), or another aw is editing it now, so the edit was not made and nothing changed. Try the edit again after the changed file reloads. aw asks first if the change widens what the agent can do. `aw add` fails with it too when another aw is editing the manifest: run it again once that edit is made."#,
    },
    ErrorDoc {
        code: "AW0236",
        summary: "there is no manifest edit to undo",
        explanation: r#"`/manifest undo` restores the manifest file as it was before the last edit a hook made through `aw:host/manifest`. aw keeps a backup of each edit under the state directory, in `manifest-history/`. There is none for this manifest, or the last was already undone. With `--fork`, edits go to a fork that has a history of its own, so there is nothing to undo until the first edit made it. A backup is restored only over the file its edit wrote; edit the file yourself to change it back."#,
    },
    ErrorDoc {
        code: "AW0237",
        summary: "a hook was denied suggesting the next message",
        explanation: r#"A hook suggests what you might send next through `aw:host/terminal.suggest`: aw shows it dim in the input line, and it becomes your message only if you press Tab and then Enter. Even so, a suggestion can steer you, so a hook makes one only with `permissions = { suggest = true }`, which `aw add` offers when the component asks for it. Without it, the call fails inside the hook and the session continues."#,
    },
    ErrorDoc {
        code: "AW0238",
        summary: "a hook was not started because a file it names changed since you approved it",
        explanation: r#"In a manifest aw asks about before it runs (`./aw.toml`, or the path in `$AW_MANIFEST`), a hook that may start programs and whose config names a `file`, as `aw-mcp` does for an `mcp.json`, runs what that file says. So the file's contents are part of what you approve, and aw compares them with what you approved each time it makes a new instance of the hook while the session runs: at the hook's first use, after it trapped, and when `/set` re-creates it. Here they differ, so the instance was not made and nothing of the file ran; the calls that needed the hook failed, and a setting change was not applied. Read the file, then type `/reload`: aw shows what the file starts now and asks, and a yes lets the hook start. Putting the file back as it was works too, as does `aw trust` in another terminal."#,
    },
    ErrorDoc {
        code: "AW0240",
        summary: "a hook used stdin and stdout without the `stdio` grant",
        explanation: r#"In stdio mode (`aw -s`) stdin and stdout are a line protocol, such as Open Responses, that one hook speaks through `aw:host/stdio`. Only a hook granted `stdio = true` may read or write them; the call fails inside the hook and the session continues. Grant it to the hook that speaks the protocol, and to no other."#,
    },
    ErrorDoc {
        code: "AW0241",
        summary: "a hook used stdin and stdout outside stdio mode",
        explanation: r#"`aw:host/stdio` works only in stdio mode (`aw -s`), where stdin and stdout belong to the hook's protocol. In a chat or a one-shot run they belong to the terminal, so the call fails inside the hook. Run the agent with `aw -s`, or use a hook that talks to the terminal."#,
    },
    ErrorDoc {
        code: "AW0242",
        summary: "a hook passed too much to the host in one call",
        explanation: r#"What a hook passes in one call, to aw or to another hook, is copied out of the hook's memory into aw's, where the hook's memory cap does not count it. So one call, one result and one write to a stream carry at most as much as the hook's memory cap (`limits.memory_mb`), never less than 32 MiB and never more than 128 MiB. The hook passed more and was stopped as for a trap: the call fails and the next call gets a fresh instance. Have the hook pass the data in smaller pieces, or raise its memory cap if that is below 128."#,
    },
    ErrorDoc {
        code: "AW0243",
        summary: "a hook held too many handles at once",
        explanation: r#"aw keeps a record of every file, HTTP request, set of headers, body, child process, stream, future and call in flight a hook holds, in its own memory, where the hook's memory cap does not count it. One instance of a hook holds at most 4096 of them at once. The hook asked for more and was stopped as for a trap: the call fails and the next call gets a fresh instance. This is a bug in the component: it opens such things without closing them. No limit raises this bound."#,
    },
    ErrorDoc {
        code: "AW0270",
        summary: "a hook's request resolved to an address that is not public",
        explanation: r#"A hook sent an HTTP request to a host its grants allow through a pattern, such as `*:443`, and the host's name resolved to an address that is not public: loopback, private, shared, link-local (where cloud metadata services live), multicast or unspecified, in IPv4 or IPv6 form. aw resolves the name itself, checks every address, and connects only to one it checked, so a name cannot be re-pointed after the check. The request fails inside the hook and the session continues. If the hook should reach that host, grant it by name:

```toml
permissions = { http = ["intranet.example.com:443"] }
```"#,
    },
    ErrorDoc {
        code: "AW0271",
        summary: "a hook used a URL scheme it was not granted",
        explanation: r#"Every hook may use `https`. Any other scheme, plain `http` included, must be granted in `permissions.schemes`. A redirect from `https` to `http` is a new request and needs the grant too. The request fails inside the hook and the session continues.

```toml
permissions = { http = ["localhost:11434"], schemes = ["http"] }
```"#,
    },
    ErrorDoc {
        code: "AW0301",
        summary: "a component does not match the lock file",
        explanation: r#"A component's bytes no longer match the digest pinned in the lock file. If the change is expected, run `aw update` to pin the new digest."#,
    },
    ErrorDoc {
        code: "AW0302",
        summary: "a component does not match its sha256",
        explanation: r#"A component's bytes do not match the `sha256` in its manifest entry (or, for a default hook, the digest the release pins). If the change is expected, update `sha256`, then run `aw update` to pin the new digest in the lock file."#,
    },
    ErrorDoc {
        code: "AW0303",
        summary: "not a WebAssembly component",
        explanation: r#"The file is a core WebAssembly module or not WebAssembly at all. Build it as a WASI 0.3 component for the `wasm32-wasip3` target."#,
    },
    ErrorDoc {
        code: "AW0304",
        summary: "a WASI 0.2 component",
        explanation: r#"The component targets WASI 0.2. aw runs WASI 0.3 components only: build it as a WASI 0.3 component for the `wasm32-wasip3` target."#,
    },
    ErrorDoc {
        code: "AW0305",
        summary: "a component does not export its hook kind",
        explanation: r#"The hook's `kind` names a kind its component does not export, for example `kind = "model"` for a component without `aw:hooks/model`. `kind` only narrows the kinds a component exports; `aw inspect` lists them. Leave `kind` out to use them all."#,
    },
    ErrorDoc {
        code: "AW0306",
        summary: "a component imports something aw does not provide",
        explanation: r#"The component imports an interface aw does not provide. aw provides the WASI 0.3 interfaces, `wasi:config/store`, the `aw:host` interfaces and the `aw:hooks` interfaces."#,
    },
    ErrorDoc {
        code: "AW0307",
        summary: "an invalid component",
        explanation: r#"The component failed validation or compilation; the file may be truncated or corrupt."#,
    },
    ErrorDoc {
        code: "AW0308",
        summary: "the lock file is invalid",
        explanation: r#"The lock file is not valid. Delete it and run `aw update` to pin the current components."#,
    },
    ErrorDoc {
        code: "AW0309",
        summary: "a component's `aw:metadata` section is invalid",
        explanation: r#"The component carries an `aw:metadata` custom section that is not the JSON aw expects, so the permissions it asks for cannot be read. Components built with `aw-sdk` write it with `#[aw::hook(permissions(...))]`; rebuild the component."#,
    },
    ErrorDoc {
        code: "AW0310",
        summary: "a component exports no hook interface",
        explanation: r#"The component is a valid WASI 0.3 component, but it exports none of the `aw:hooks` interfaces, so it cannot be a hook. Build it with `aw-sdk` and `#[aw::hook]` or `#[aw::tools]`."#,
    },
    ErrorDoc {
        code: "AW0311",
        summary: "a fetched component does not match its digest",
        explanation: r#"The bytes a registry sent do not hash to the digest they were fetched by. aw discards them and caches nothing. A one-off can be a broken transfer; if it repeats, the registry or something between it and you is serving modified content."#,
    },
    ErrorDoc {
        code: "AW0312",
        summary: "an OCI artifact is not a component",
        explanation: r#"The artifact the source names is not a WebAssembly component: it has no single `application/wasm` layer, for example because it is a container image. Push components with one `application/wasm` layer, as `oras push` or `wkg oci push` do."#,
    },
    ErrorDoc {
        code: "AW0313",
        summary: "a default component is not pinned by this build",
        explanation: r#"aw's default hooks come from the registry, pinned by digests built into each release. This build was not made by the release workflow and has no digests, so it will not fetch them. Install a release, or build the components with `make guest` and point `AW_DEV_COMPONENTS` at `target/wasm32-wasip3/release`, which `cargo run` in the repository does for you."#,
    },
    ErrorDoc {
        code: "AW0314",
        summary: "a session's conversation log is corrupt",
        explanation: r#"The session's `conversation.jsonl` is not what aw writes: its first line is not the `{"version":1}` header, a newer aw wrote it, or a complete line in it is not a message. aw only appends whole lines and replaces the file by renaming, so this means the file was changed outside aw. (A last line that a crash cut short is not an error: aw ignores it.) The message names the line; restore it, or start a new session. See the session files in docs/06-wit-interfaces.md."#,
    },
    ErrorDoc {
        code: "AW0315",
        summary: "a conversation blob is missing or changed",
        explanation: r#"Blob parts of the conversation keep their bytes in `sessions/<id>/blobs/`, in a file named by the bytes' SHA-256. The file a message names is gone, or its bytes no longer hash to its name, so the files were changed outside aw. Restore the file, or start a new session."#,
    },
    ErrorDoc {
        code: "AW0316",
        summary: "a component needs a newer aw",
        explanation: r#"A component's `aw:metadata` section says which aw it is for: `"aw"`, the version of the metadata format, and `"requires"`, a version requirement such as `">=0.2"`. This aw does not know that metadata version, or is not a version the requirement allows. aw refuses the component rather than ignore restrictions it does not understand. Update aw, or use a version of the component built for this one."#,
    },
    ErrorDoc {
        code: "AW0317",
        summary: "a component is larger than aw fetches",
        explanation: r#"The registry's manifest gives the component a size larger than 256 MiB, the most aw downloads, so aw fetched none of it. No component aw runs is that large: check that the source names the component you meant, and the registry it comes from."#,
    },
    ErrorDoc {
        code: "AW0318",
        summary: "a component given on the command line exports no hook interface",
        explanation: r#"The component given to `aw add`, `aw init --model` or `aw test` is a valid WASI 0.3 component, but it exports none of the `aw:hooks` interfaces, so it cannot be a hook. Build it with `aw-sdk` and `#[aw::hook]` or `#[aw::tools]`."#,
    },
    ErrorDoc {
        code: "AW0319",
        summary: "a registry sent more bytes than it announced",
        explanation: r#"The registry's manifest gives the component a size, and the registry sent more bytes than that. aw discards them and caches nothing. A one-off can be a broken transfer; if it repeats, the registry or something between it and you is serving modified content."#,
    },
    ErrorDoc {
        code: "AW0320",
        summary: "a component declares an invalid setting or config key",
        explanation: r#"A component's `aw:metadata` declares a setting aw cannot use: two settings share a key, flag or command, a type or default is invalid, a flag or command name is not a lowercase word, a command is given to a setting that cannot change while the session runs, or a setting that holds a secret is a flag or command; or a config key aw cannot use: two keys share a name, a type or default is invalid, a required key has a default, or a secret is not a string. Rebuild the component; with aw-sdk, `#[derive(aw::Settings)]` and `#[derive(aw::Config)]` check these when it compiles."#,
    },
    ErrorDoc {
        code: "AW0321",
        summary: "a plugin's mcp.json is invalid, so its MCP servers are left out",
        explanation: r#"A warning. A plugin's `mcp.json` is not valid JSON, targets another Agent Plugins version than 1.0.0, or has fields other than `$schema` and `mcpServers`. aw leaves its MCP servers out and loads the plugin's other parts. An invalid server entry inside a valid file is skipped by the MCP hook, with a warning in the log."#,
    },
    ErrorDoc {
        code: "AW0322",
        summary: "a plugin's aw hook is invalid, so it is left out",
        explanation: r#"A warning. An entry under `extensions."dev.prettysmart.aw".hooks` in a plugin's `plugin.json` is not a valid `[[hook]]` table, names a file outside the plugin or a registry source, reads an environment variable in its config, or reuses a name. aw leaves that hook out and loads the plugin's other parts."#,
    },
    ErrorDoc {
        code: "AW0323",
        summary: "a plugin's plugin.json is invalid",
        explanation: r#"A plugin's `plugin.json` is missing, is not valid JSON, or breaks the closed Agent Plugins 1.0.0 schema: `$schema` must be `https://agent-plugins.org/schemas/1.0.0/plugin.schema.json`, `name` must be 1 to 64 lowercase letters, digits, `-` and `.`, and every field must have its type. The manifest asked for the plugin, so aw does not start without it."#,
    },
    ErrorDoc {
        code: "AW0324",
        summary: "aw ignores part of a plugin",
        explanation: r#"A notice. A plugin has fields `plugin.json` does not define, an `extensions` that is not an object, or a `hooks.json` (an Agent Plugins 1.1.0 draft feature aw does not run). aw ignores them and loads the rest."#,
    },
    ErrorDoc {
        code: "AW0325",
        summary: "a plugin changed since it was pinned",
        explanation: r#"The lock file pins a digest of every file in each plugin, and on Unix of whether each file is executable, and the plugin's files no longer match it. A plugin's MCP servers and hooks run its code, so a change is never taken silently. If you changed the plugin or trust the change, run `aw update` to pin it again. A lock file written before aw recorded executable bits reports this once for a plugin that ships an executable file; `aw update` pins it again."#,
    },
    ErrorDoc {
        code: "AW0326",
        summary: "a component imports an interface aw removed",
        explanation: r#"The component imports `aw:host/grants`, which aw no longer provides at any version. A hook used it to read its scheme grants and enforce them itself; every grant is now enforced by aw, so there is nothing left for a hook to read. Rebuild the component against the current `aw-sdk` and drop any use of `aw::grants`. A hook that reads `file:` URLs needs an `fs` grant for the directories it reads instead, which aw enforces; `data:` URLs need no grant."#,
    },
    ErrorDoc {
        code: "AW0401",
        summary: "the manifest path does not exist",
        explanation: r#"The manifest given with `-m` or `$AW_MANIFEST` does not exist."#,
    },
    ErrorDoc {
        code: "AW0402",
        summary: "no manifest with that name",
        explanation: r#"No manifest with that name is in the aw home's `manifests/` directory. The fix lists the names that exist."#,
    },
    ErrorDoc {
        code: "AW0403",
        summary: "a component file does not exist",
        explanation: r#"A hook's component file does not exist. Build it, or fix `path`."#,
    },
    ErrorDoc {
        code: "AW0404",
        summary: "a granted directory does not exist",
        explanation: r#"A directory granted with `permissions.fs` does not exist, or is not a directory. When the message names `--add-dir`, it is a directory given with that flag: a relative path starts in the directory aw was started in. During a session it also means that a directory given with the flag was removed, or that its path now leads somewhere else; the agent runs on as before."#,
    },
    ErrorDoc {
        code: "AW0405",
        summary: "no hook crate at that path",
        explanation: r#"`aw test` needs the directory of a hook crate, with a `Cargo.toml`. Run it in the crate, or pass its path."#,
    },
    ErrorDoc {
        code: "AW0406",
        summary: "unknown error code",
        explanation: r#"`aw explain` was given a code that is not one of aw's. Codes look like `AW0213`; the full list is in this file."#,
    },
    ErrorDoc {
        code: "AW0407",
        summary: "a registry does not have the component",
        explanation: r#"The registry has no component with that name and tag, or no longer has the exact component the lock file pins. Check the source; if a pinned component was removed on purpose, `aw update` pins what the registry has now."#,
    },
    ErrorDoc {
        code: "AW0408",
        summary: "a plugin directory does not exist",
        explanation: r#"A `[[plugin]]` entry names a directory that does not exist: `path` relative to the manifest, or `name` in the `plugins` directory of your aw config. Create it or fix the entry."#,
    },
    ErrorDoc {
        code: "AW0409",
        summary: "there is no such session to resume",
        explanation: r#"`--resume <id>` found no session whose id is, or starts with, the one given, or the session was made by an aw from before `--resume`, which kept no record to resume it from. `--resume last` found no session of the manifest selected here that ran in this directory and has a message. aw does not start a new session instead. `aw ls --sessions` lists the sessions that can be resumed; `--resume <id>` works from any directory. A session kept in another state directory is found when you give the same `--state-dir`, or name the manifest that moves it with `-m`."#,
    },
    ErrorDoc {
        code: "AW0500",
        summary: "invalid command line",
        explanation: r#"The command line is invalid: an unknown command or flag, a flag written before the command it belongs to, a flag without its value, a missing argument, or a value that is not one of the choices it takes. The error names what is wrong; run `aw --help`, or `aw <command> --help`, to see what each command takes."#,
    },
    ErrorDoc {
        code: "AW0501",
        summary: "a hook needs a terminal",
        explanation: r#"A hook asked the user something, such as whether a tool call may run, but aw is not running in a terminal: its input or output is piped. Run aw in a terminal, or use hooks that do not ask, such as a gate that allows the tools you trust."#,
    },
    ErrorDoc {
        code: "AW0502",
        summary: "first run needs a terminal",
        explanation: r#"No manifest exists yet and aw is not running in a terminal, so it cannot ask the setup questions. Run `aw init` in a terminal, or write a manifest and pass it with `-m <path>`."#,
    },
    ErrorDoc {
        code: "AW0503",
        summary: "the component exports several hook kinds",
        explanation: r#"A test case without `[[call]]` makes the default call of one kind, and the component exports several. Name the kind in the case with `kind = "<kind>"`, or list the calls to make."#,
    },
    ErrorDoc {
        code: "AW0504",
        summary: "the new crate's directory already exists",
        explanation: r#"`aw new` creates a directory named after the crate and will not write into one that exists. Pick another name, or move the directory away."#,
    },
    ErrorDoc {
        code: "AW0505",
        summary: "invalid crate name",
        explanation: r#"`aw new` names the crate, its directory and the hook after its argument. Names are 1 to 64 lowercase letters, digits, `-` and `_`, starting with a letter."#,
    },
    ErrorDoc {
        code: "AW0506",
        summary: "aw new cannot create that kind of hook",
        explanation: r#"`aw new` creates hooks of every kind, and middleware of each kind but `driver`: a session has one driver, so there is no next driver to wrap."#,
    },
    ErrorDoc {
        code: "AW0507",
        summary: "a component does not export the kind given with --kind",
        explanation: r#"`--kind` picks which of a component's hook interfaces to use, and the component does not export the one given. `aw inspect` lists the kinds it exports; pick one of them, or leave `--kind` out when it exports one."#,
    },
    ErrorDoc {
        code: "AW0508",
        summary: "several sessions match the id given with --resume",
        explanation: r#"`--resume` takes a session's id or the start of one, at least 8 characters, and the start given is that of several sessions: ids begin with the time a session started, so sessions started within about a minute share it. The error lists them. Give more characters, or the whole id; `aw ls --sessions` shows which is which."#,
    },
    ErrorDoc {
        code: "AW0509",
        summary: "the manifest named is not the session's",
        explanation: r#"A resumed session runs the manifest it was started with, and the command line names another one with `-m` or `aw run <name>`. Leave the manifest out, or start a new session with the one you named."#,
    },
    ErrorDoc {
        code: "AW0600",
        summary: "interrupted",
        explanation: r#"aw was interrupted with Ctrl-C."#,
    },
];

/// The documentation of `code`, in any case.
pub fn error_doc(code: &str) -> Option<&'static ErrorDoc> {
    ERRORS.iter().find(|doc| doc.code.eq_ignore_ascii_case(code))
}

/// `aw explain <code>`.
#[derive(Debug)]
pub struct ExplainCommand {
    doc: &'static ErrorDoc,
}

/// Builds an [`ExplainCommand`].
#[derive(Debug)]
pub struct ExplainCommandBuilder {
    code: String,
}

impl ExplainCommandBuilder {
    /// Finds the code's explanation.
    pub fn build(self) -> Result<ExplainCommand, AwError> {
        let doc = error_doc(&self.code).ok_or(AwError::UnknownCode { code: self.code })?;
        Ok(ExplainCommand { doc })
    }
}

impl ExplainCommand {
    /// Starts building `aw explain <code>`.
    pub fn builder(code: &str) -> ExplainCommandBuilder {
        ExplainCommandBuilder { code: code.to_string() }
    }

    /// Prints the explanation.
    pub fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<&'static ErrorDoc, AwError> {
        let doc = self.doc;
        frontend.print(&format!("{}: {}\n\n{}\n", doc.code, doc.summary, doc.explanation));
        Ok(doc)
    }
}
