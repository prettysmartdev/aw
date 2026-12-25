//! Every key a `[[hook]]` table, its `permissions` and its `limits` take,
//! worded for a hook to tell the model, so an agent that edits its own
//! manifest through `aw:host/manifest` need not guess a key's name.
//!
//! The lists are checked against the parser's own fields, and every
//! example against the parser, so they cannot drift from what aw reads.

use super::parse::{MAX_CALL_TIMEOUT_MS, MAX_MEMORY_MB};
use super::{HookKind, MAX_STATUS_LINES};
use crate::resolve::{DEFAULT_CALL_TIMEOUT_MS, DEFAULT_MEMORY_MB};

/// One key of a `[[hook]]` table, of its `permissions` or of its `limits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestKey {
    /// The key, as the table names it.
    pub key: &'static str,
    /// What it takes, in words.
    pub takes: String,
    /// What it is when left out, as TOML writes it or in words; `None`
    /// when leaving it out means nothing.
    pub default: Option<String>,
    /// The key with an example value, as a line of its table.
    pub example: &'static str,
    /// What it does.
    pub doc: &'static str,
}

/// Every key of a `[[hook]]` table, its `permissions` and its `limits`, and
/// the `[aw]` keys aw writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReference {
    /// The keys of `[aw]` that aw itself writes, so a reader of a manifest
    /// knows what they are. No edit sets them.
    pub aw: Vec<ManifestKey>,
    /// The keys of a `[[hook]]` table.
    pub hook: Vec<ManifestKey>,
    /// The grants a `permissions` table may hold.
    pub permissions: Vec<ManifestKey>,
    /// The keys of a `limits` table.
    pub limits: Vec<ManifestKey>,
}

fn key(
    key: &'static str,
    takes: impl Into<String>,
    default: Option<&str>,
    example: &'static str,
    doc: &'static str,
) -> ManifestKey {
    ManifestKey {
        key,
        takes: takes.into(),
        default: default.map(str::to_string),
        example,
        doc,
    }
}

/// Every key a `[[hook]]` table, its `permissions` and its `limits` take.
pub fn reference() -> HookReference {
    let kinds = HookKind::NAMES.map(|name| format!("\"{name}\"")).join(", ");
    HookReference {
        aw: vec![key(
            "forked_from",
            "an absolute path",
            None,
            r#"forked_from = "/home/me/proj/aw.toml""#,
            "The manifest this one was forked from, written by `aw --fork`. Information only: it selects nothing and grants nothing.",
        )],
        hook: vec![
            key(
                "name",
                "lowercase letters, digits, `-` and `_`, at most 64 characters",
                None,
                r#"name = "cargo""#,
                "The hook's name, unique in the manifest. The name of one of aw's default hooks needs `replace = true`.",
            ),
            key(
                "replace",
                "true or false",
                Some("false"),
                "replace = true",
                "Replaces the hook of the same name from the layers below, such as one of aw's default hooks, in its place.",
            ),
            key(
                "kind",
                format!("one of {kinds}, or a list of them"),
                Some("every kind the component exports"),
                r#"kind = "tools""#,
                "Narrows the hook to these kinds; it may name only kinds its component exports. A manifest has exactly one driver.",
            ),
            key(
                "source",
                "`aw:<name>@<version>` for one of aw's components, or `oci://<registry>/<repository>:<tag>` or `…@sha256:<digest>`",
                None,
                r#"source = "aw:tools-shell@0.2""#,
                "The component, from a registry. A hook has `source` or `path`, not both.",
            ),
            key(
                "path",
                "a file path, relative to the manifest's directory",
                None,
                r#"path = "components/my_hook.wasm""#,
                "Instead of `source`, a component file.",
            ),
            key(
                "sha256",
                "64 hex digits",
                None,
                r#"sha256 = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08""#,
                "The digest the component must match.",
            ),
            key(
                "stack",
                "a stack name",
                Some(r#""main""#),
                r#"stack = "cheap""#,
                "The named stack the hook joins within its kinds. A hook in a named stack serves the hooks whose `uses` name that stack, not the agent's main loop.",
            ),
            key(
                "uses",
                "a table of kind = stack name",
                Some("the main stacks"),
                r#"uses = { model = "cheap" }"#,
                "The stacks the hook calls, by kind.",
            ),
            key(
                "config",
                "a table of the component's config keys",
                None,
                r#"config = { program = ["cargo"] }"#,
                "Values the component reads. Each component declares the keys it takes, with their types and defaults, and aw refuses any other key or a value of another type.",
            ),
            key(
                "settings",
                "a table of `<setting> = { flag, runtime, command }`",
                None,
                "settings.model = { flag = false }",
                "How the component's settings are offered: `flag = false` hides the command-line flag and `flag = \"name\"` renames it, `command` does the same for the slash command, and `runtime = false` locks the setting for the session.",
            ),
            key(
                "permissions",
                "a table of grants",
                Some("nothing granted"),
                r#"permissions = { process = ["sh"], fs = [{ host = "{cwd}", mode = "rw" }] }"#,
                "What the component may touch: nothing without a grant. Granting more is approved by the user.",
            ),
            key(
                "limits",
                "a table of limits",
                None,
                "limits = { call_timeout_ms = 300000 }",
                "Caps on the component's memory and on the time one call may take. Raising them is approved by the user.",
            ),
        ],
        permissions: vec![
            key(
                "fs",
                r#"a list of { host = "<dir>", guest = "<path>", mode = "ro" or "rw" }, `guest` and `mode` optional"#,
                None,
                r#"fs = [{ host = "{cwd}", mode = "rw" }]"#,
                "Directories the hook may use. `{cwd}` is the directory aw was started in, `{home}` the user's home, and `{add-dir}` (the whole `host`, without `guest`) every directory given with `--add-dir`; a relative `host` is relative to the manifest's directory. The hook sees each at its host path, or at `guest` when given. `mode` is `ro` (the default) or `rw`. Programs the hook starts run in its first granted directory.",
            ),
            key(
                "http",
                r#"a list of "host:port", or patterns such as "*.example.com:443", "*:443" or "example.com:*""#,
                None,
                r#"http = ["api.example.com:443"]"#,
                "Hosts the hook may send HTTP requests to. `*.example.com` is any subdomain of `example.com`, not `example.com` itself, and `*:*` is refused. A pattern never matches an IP address or `localhost`; those need a grant that names them exactly.",
            ),
            key(
                "schemes",
                r#"a list holding only "http""#,
                None,
                r#"schemes = ["http"]"#,
                "`http` for plain-HTTP requests, the only scheme to grant. `https` is always allowed, `file:` URLs are governed by `fs` and `data:` URLs need no grant.",
            ),
            key(
                "env",
                "a list of environment variable names",
                None,
                r#"env = ["PATH", "HOME"]"#,
                "Environment variables the hook, and the programs it starts, can read.",
            ),
            key(
                "process",
                "a list of programs: names found on aw's PATH, or absolute paths",
                None,
                r#"process = ["sh"]"#,
                "Programs the hook may start, exactly as written: `git` grants `git`, not `/usr/bin/git`. They run natively with the user's rights, and are killed when waiting for one takes longer than the hook's `limits.call_timeout_ms`.",
            ),
            key(
                "conversation",
                r#""write""#,
                Some("read only"),
                r#"conversation = "write""#,
                "Appending to and replacing the conversation, as compaction does. Every hook may read it.",
            ),
            key(
                "status",
                format!("a whole number from 1 to {MAX_STATUS_LINES}"),
                None,
                "status = 1",
                "Up to that many status lines kept on screen under the input.",
            ),
            key(
                "terminal",
                "true or false",
                Some("false"),
                "terminal = true",
                "Reading the user's lines and keys, writing to the terminal and running slash commands for the user.",
            ),
            key(
                "suggest",
                "true or false",
                Some("false"),
                "suggest = true",
                "Suggesting the user's next message, which the user may take with Tab.",
            ),
            key(
                "stdio",
                "true or false",
                Some("false"),
                "stdio = true",
                "In `aw -s`, reading stdin and writing stdout one line at a time, to speak a protocol such as Open Responses.",
            ),
            key(
                "manifest",
                "true or false",
                Some("false"),
                "manifest = true",
                "Reading and changing the agent's manifest. No hook may change its own entry or one that holds `manifest`.",
            ),
        ],
        limits: vec![
            ManifestKey {
                key: "memory_mb",
                takes: format!("a whole number from 1 to {MAX_MEMORY_MB}"),
                default: Some(DEFAULT_MEMORY_MB.to_string()),
                example: "memory_mb = 512",
                doc: "Megabytes of memory the component may use. A call that needs more fails, and the next call gets a fresh instance.",
            },
            ManifestKey {
                key: "call_timeout_ms",
                takes: format!("a whole number from 1 to {MAX_CALL_TIMEOUT_MS}"),
                default: Some(DEFAULT_CALL_TIMEOUT_MS.to_string()),
                example: "call_timeout_ms = 300000",
                doc: "Milliseconds the component may compute during one call, and how long it may wait for a program it started, such as a shell command, before that program is killed. Time spent waiting on other hooks, the network or the user does not count.",
            },
        ],
    }
}
