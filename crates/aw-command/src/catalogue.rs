//! `CommandCatalogue`: the single source of aw's commands, arguments and
//! flags. Frontends project their parsers, help and completions from it.

use std::collections::BTreeMap;

use aw_data::{HookKind, vars};

/// A command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandId {
    /// `aw run`, also bare `aw`.
    Run,
    /// `aw init`.
    Init,
    /// `aw add`.
    Add,
    /// `aw check`.
    Check,
    /// `aw ls`.
    Ls,
    /// `aw new`.
    New,
    /// `aw test`.
    Test,
    /// `aw inspect`.
    Inspect,
    /// `aw update`.
    Update,
    /// `aw trust`.
    Trust,
    /// `aw cache`.
    Cache,
    /// `aw explain`.
    Explain,
}

/// A positional argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArgId {
    /// The name of a manifest in the aw home's `manifests/`.
    ManifestName,
    /// A component to add.
    Source,
    /// A component file to inspect.
    Component,
    /// The name of a new hook crate.
    CrateName,
    /// A hook crate's directory.
    CrateDir,
    /// What to do with the cache.
    CacheAction,
    /// An error code.
    Code,
}

/// A flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FlagId {
    /// `-m, --manifest <path>`.
    Manifest,
    /// `--state-dir <dir>`.
    StateDir,
    /// `--data-dir <dir>`.
    DataDir,
    /// `--cache-dir <dir>`.
    CacheDir,
    /// `--log-file <path>`.
    LogFile,
    /// `--color <when>`.
    Color,
    /// `-v, --verbose`.
    Verbose,
    /// `-h, --help`.
    Help,
    /// `-V, --version`.
    Version,
    /// `--model <source>`.
    Model,
    /// `-p, --prompt <text>`.
    Prompt,
    /// `--message <text>`.
    Message,
    /// `--json`.
    Json,
    /// `--global <name>`.
    Global,
    /// `--to <name>`.
    To,
    /// `--kind <kind>`.
    Kind,
    /// `--name <name>`.
    Name,
    /// `-y, --yes`.
    Yes,
    /// `--middleware`.
    Middleware,
    /// `--record`.
    Record,
    /// `-s, --stdio`.
    Stdio,
    /// `--forget`.
    Forget,
    /// `--resume <id|last>`.
    Resume,
    /// `--sessions`.
    Sessions,
    /// `--add-dir <dir>`.
    AddDir,
    /// `--fork`.
    Fork,
}

/// What a flag takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagKind {
    /// A value, e.g. `--manifest <path>`.
    Value {
        /// The placeholder shown in help.
        name: &'static str,
        /// The accepted values, when they are a fixed set.
        choices: Option<&'static [&'static str]>,
        /// The value when the flag is absent, shown in help.
        default: Option<&'static str>,
    },
    /// A value for each time it is given, e.g. `--add-dir <dir>`.
    Values {
        /// The placeholder shown in help.
        name: &'static str,
    },
    /// A switch that is on when given, e.g. `--json`.
    Switch,
    /// A counted switch, e.g. `-v`, `-vv`.
    Count,
}

/// One flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSpec {
    /// Its id.
    pub id: FlagId,
    /// The long name, without `--`.
    pub long: &'static str,
    /// The short name, without `-`.
    pub short: Option<char>,
    /// What it takes.
    pub kind: FlagKind,
    /// One line of help.
    pub help: &'static str,
    /// The environment variable that sets the same thing.
    pub env: Option<&'static str>,
    /// The flags it cannot be given with.
    pub conflicts: &'static [FlagId],
    /// Whether its value is free text: the argument after the flag is
    /// always its value, also one that starts with `-`.
    pub free_text: bool,
}

/// One positional argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgSpec {
    /// Its id.
    pub id: ArgId,
    /// The placeholder shown in help.
    pub name: &'static str,
    /// One line of help.
    pub help: &'static str,
    /// Whether the command needs it.
    pub required: bool,
    /// The accepted values, when they are a fixed set.
    pub choices: Option<&'static [&'static str]>,
}

/// An environment variable aw reads that no flag sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvVarSpec {
    /// Its name.
    pub name: &'static str,
    /// One line saying what it does.
    pub help: &'static str,
}

/// One command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// Its id.
    pub id: CommandId,
    /// The verb, as typed after `aw`.
    pub name: &'static str,
    /// One sentence saying what it does.
    pub about: &'static str,
    /// Its positional arguments, in order.
    pub args: &'static [ArgSpec],
    /// Flags only this command takes.
    pub flags: &'static [FlagSpec],
    /// Examples, each a command line and what it does.
    pub examples: &'static [(&'static str, &'static str)],
}

/// Every command and flag aw has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandCatalogue {
    /// The program name.
    pub name: &'static str,
    /// The release version.
    pub version: &'static str,
    /// One sentence saying what aw is.
    pub about: &'static str,
    /// The command bare `aw` runs.
    pub default_command: CommandId,
    /// The commands, most used first; help lists the first
    /// [`MOST_USED`] apart from the rest.
    pub commands: &'static [CommandSpec],
    /// Flags every command takes.
    pub global_flags: &'static [FlagSpec],
    /// Environment variables aw reads that no flag sets; those a flag sets
    /// are its [`FlagSpec::env`].
    pub env_vars: &'static [EnvVarSpec],
}

/// How many commands, from the start of [`CommandCatalogue::commands`], help
/// lists as the most used.
pub const MOST_USED: usize = 5;

const fn arg(id: ArgId, name: &'static str, help: &'static str, required: bool) -> ArgSpec {
    ArgSpec {
        id,
        name,
        help,
        required,
        choices: None,
    }
}

const fn value(id: FlagId, long: &'static str, name: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        id,
        long,
        short: None,
        kind: FlagKind::Value {
            name,
            choices: None,
            default: None,
        },
        help,
        env: None,
        conflicts: &[],
        free_text: false,
    }
}

const fn switch(id: FlagId, long: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        id,
        long,
        short: None,
        kind: FlagKind::Switch,
        help,
        env: None,
        conflicts: &[],
        free_text: false,
    }
}

const MANIFEST_NAME: ArgSpec = arg(
    ArgId::ManifestName,
    "NAME",
    "Use the named manifest in the aw home's manifests/ directory",
    false,
);

const PROMPT: FlagSpec = FlagSpec {
    short: Some('p'),
    free_text: true,
    ..value(
        FlagId::Prompt,
        "prompt",
        "TEXT",
        "Run this one prompt to completion, print the answer and exit",
    )
};

const MESSAGE: FlagSpec = FlagSpec {
    conflicts: &[FlagId::Prompt, FlagId::Stdio],
    free_text: true,
    ..value(
        FlagId::Message,
        "message",
        "TEXT",
        "Start the chat with this message, sent as if you had typed it, and stay open for more",
    )
};

const STDIO: FlagSpec = FlagSpec {
    short: Some('s'),
    conflicts: &[FlagId::Prompt],
    ..switch(
        FlagId::Stdio,
        "stdio",
        "Run until stdin ends, speaking the hook's protocol (such as Open Responses) over stdin and stdout",
    )
};

const RESUME: FlagSpec = value(
    FlagId::Resume,
    "resume",
    "ID|last",
    "Carry on an earlier session: its id, the first 8 or more characters of it, or `last` for the latest one here",
);

const ADD_DIR: FlagSpec = FlagSpec {
    kind: FlagKind::Values { name: "DIR" },
    ..value(
        FlagId::AddDir,
        "add-dir",
        "DIR",
        "Also give this directory, for this run, to the hooks whose fs grants name `{add-dir}`; can be given more than once",
    )
};

const FORK: FlagSpec = FlagSpec {
    env: Some(vars::AW_FORK),
    ..switch(
        FlagId::Fork,
        "fork",
        "Keep the changes the agent makes to its manifest in a new named manifest, a fork, instead of the one it runs",
    )
};

const JSON: FlagSpec = switch(FlagId::Json, "json", "Print the result as JSON");

/// The `--color` values.
pub const COLOR_CHOICES: &[&str] = &["auto", "always", "never"];

/// The `aw cache` actions.
pub const CACHE_ACTIONS: &[&str] = &["prune", "clean"];

/// The hook kinds, as manifests name them: what `--kind` takes.
const HOOK_KINDS: &[&str] = &HookKind::NAMES;

const CATALOGUE: CommandCatalogue = CommandCatalogue {
    name: "aw",
    version: env!("CARGO_PKG_VERSION"),
    about: "Run agents built from WebAssembly components.",
    default_command: CommandId::Run,
    commands: &[
        CommandSpec {
            id: CommandId::Run,
            name: "run",
            about: "Run an agent: load its manifest, link its hooks and start its driver.",
            args: &[MANIFEST_NAME],
            flags: &[PROMPT, MESSAGE, STDIO, RESUME, ADD_DIR, FORK],
            examples: &[
                ("aw", "chat with the agent of the manifest selected from this directory"),
                ("aw run work", "chat with manifests/work.toml from the aw home"),
                (
                    "aw --message \"fix the failing test\"",
                    "start a chat with this message and stay in it",
                ),
                (
                    "aw run -p \"summarise README.md\"",
                    "run one prompt and print the answer",
                ),
                (
                    "aw --resume last",
                    "carry on the latest session of this manifest and directory",
                ),
                (
                    "aw --add-dir ../api --add-dir ../docs",
                    "let the agent work in two more directories",
                ),
                (
                    "aw -s -m agent.toml",
                    "serve the agent over stdin and stdout, to a program that speaks its hook's protocol",
                ),
            ],
        },
        CommandSpec {
            id: CommandId::Init,
            name: "init",
            about: "Set up an agent by answering up to four questions, and save it as a named manifest.",
            args: &[],
            flags: &[
                value(
                    FlagId::Global,
                    "global",
                    "NAME",
                    "Save it as manifests/NAME.toml instead of manifests/default.toml",
                ),
                value(
                    FlagId::Model,
                    "model",
                    "SOURCE",
                    "Also offer this model component, a .wasm file or registry source, with its setup presets",
                ),
            ],
            examples: &[
                ("aw init", "create the default agent"),
                (
                    "aw init --global work",
                    "create manifests/work.toml, run it with `aw run work`",
                ),
                (
                    "aw init --model oci://ghcr.io/acme/aw-model-acme:1",
                    "set the agent up with a third-party model component",
                ),
            ],
        },
        CommandSpec {
            id: CommandId::Add,
            name: "add",
            about: "Add a component to a manifest as a hook, pinning its digest and granting the permissions you accept.",
            args: &[arg(
                ArgId::Source,
                "SOURCE",
                "The component: a .wasm file, `aw:<name>@<version>` or `oci://<registry>/<repository>:<tag>`",
                true,
            )],
            flags: &[
                value(FlagId::To, "to", "NAME", "Add it to manifests/NAME.toml in the aw home"),
                FlagSpec {
                    kind: FlagKind::Value {
                        name: "KIND",
                        choices: Some(HOOK_KINDS),
                        default: None,
                    },
                    ..value(
                        FlagId::Kind,
                        "kind",
                        "KIND",
                        "Narrow the hook to this kind; without it, it joins every kind its component exports",
                    )
                },
                value(
                    FlagId::Name,
                    "name",
                    "NAME",
                    "The hook's name, instead of one from the file name",
                ),
                FlagSpec {
                    short: Some('y'),
                    ..switch(
                        FlagId::Yes,
                        "yes",
                        "Grant every permission the component asks for without asking",
                    )
                },
            ],
            examples: &[
                (
                    "aw add target/wasm32-wasip3/release/my_gate.wasm",
                    "add a hook to the manifest selected here",
                ),
                ("aw add aw:tools-shell@0.2", "add one of aw's published components"),
                (
                    "aw add clock.wasm --to work -y",
                    "add it to manifests/work.toml with what it asks for",
                ),
            ],
        },
        CommandSpec {
            id: CommandId::Check,
            name: "check",
            about: "Validate a manifest and its components, and show what each hook asks for and is granted.",
            args: &[MANIFEST_NAME],
            flags: &[JSON],
            examples: &[
                ("aw check", "check the manifest selected here without running it"),
                ("aw check -m agent.toml --json", "report on agent.toml as JSON"),
            ],
        },
        CommandSpec {
            id: CommandId::Ls,
            name: "ls",
            about: "List the named manifests in the aw home, or the sessions that can be resumed.",
            args: &[],
            flags: &[
                switch(
                    FlagId::Sessions,
                    "sessions",
                    "List the sessions `aw --resume` can carry on, the latest first",
                ),
                JSON,
            ],
            examples: &[
                (
                    "aw ls",
                    "show each manifest's name and path, and what a fork was forked from",
                ),
                (
                    "aw ls --sessions",
                    "show each session's id, manifest, directory and last use",
                ),
            ],
        },
        CommandSpec {
            id: CommandId::New,
            name: "new",
            about: "Create a hook crate with a test case, and print the manifest entry that runs its hook.",
            args: &[arg(ArgId::CrateName, "NAME", "The crate's name and directory", true)],
            flags: &[
                FlagSpec {
                    kind: FlagKind::Value {
                        name: "KIND",
                        choices: Some(HOOK_KINDS),
                        default: None,
                    },
                    ..value(FlagId::Kind, "kind", "KIND", "The kind of hook")
                },
                switch(
                    FlagId::Middleware,
                    "middleware",
                    "Wrap the next hook of the stack instead of ending it",
                ),
            ],
            examples: &[
                ("aw new --kind gate no-rm", "create ./no-rm, a gate hook"),
                ("aw new --kind model --middleware cache", "create a model middleware"),
            ],
        },
        CommandSpec {
            id: CommandId::Test,
            name: "test",
            about: "Build a hook crate and run its test cases against scripted neighbours, comparing golden files.",
            args: &[arg(
                ArgId::CrateDir,
                "PATH",
                "The hook crate; this directory when left out",
                false,
            )],
            flags: &[switch(
                FlagId::Record,
                "record",
                "Record model replies from the selected manifest's model hooks into transcripts",
            )],
            examples: &[
                ("aw test", "test the hook crate in this directory"),
                ("aw test --record", "record transcripts and goldens with a real model"),
            ],
        },
        CommandSpec {
            id: CommandId::Inspect,
            name: "inspect",
            about: "Show a component's hook kinds, imports, requested permissions and tools.",
            args: &[arg(
                ArgId::Component,
                "COMPONENT",
                "The component: a .wasm file or a registry source",
                true,
            )],
            flags: &[JSON],
            examples: &[
                ("aw inspect my_hook.wasm", "see what a component is and asks for"),
                ("aw inspect aw:tools-fs@0.2", "fetch a published component and show it"),
            ],
        },
        CommandSpec {
            id: CommandId::Update,
            name: "update",
            about: "Pin every component of a manifest to its current digest in the lock file, fetching registry components again.",
            args: &[MANIFEST_NAME],
            flags: &[],
            examples: &[(
                "aw update",
                "rewrite aw.lock after rebuilding a component or when a tag moved",
            )],
        },
        CommandSpec {
            id: CommandId::Trust,
            name: "trust",
            about: "Read what a manifest allows and approve it, so aw runs it without asking until it widens; nothing of it is fetched or run.",
            args: &[],
            flags: &[
                FlagSpec {
                    short: Some('y'),
                    ..switch(FlagId::Yes, "yes", "Approve the manifest as it is now without asking")
                },
                FlagSpec {
                    conflicts: &[FlagId::Yes],
                    ..switch(
                        FlagId::Forget,
                        "forget",
                        "Forget the approval, so aw asks again before it runs the manifest",
                    )
                },
            ],
            examples: &[
                ("aw trust", "read and approve ./aw.toml without running it"),
                (
                    "aw trust -m ci/agent.toml --yes",
                    "approve a manifest from a script, where no one can be asked",
                ),
                ("aw trust --forget", "make aw ask about ./aw.toml again"),
            ],
        },
        CommandSpec {
            id: CommandId::Cache,
            name: "cache",
            about: "Free space in the cache: `prune` removes compiled code no longer usable and unfinished downloads, `clean` removes everything.",
            args: &[ArgSpec {
                choices: Some(CACHE_ACTIONS),
                ..arg(ArgId::CacheAction, "ACTION", "prune or clean", true)
            }],
            flags: &[],
            examples: &[
                ("aw cache prune", "remove code compiled by other versions of aw"),
                ("aw cache clean", "remove all compiled code and fetched components"),
            ],
        },
        CommandSpec {
            id: CommandId::Explain,
            name: "explain",
            about: "Explain an error code at length.",
            args: &[arg(ArgId::Code, "CODE", "The code, such as AW0213", true)],
            flags: &[],
            examples: &[("aw explain AW0213", "why a hook was denied network access")],
        },
    ],
    global_flags: &[
        FlagSpec {
            short: Some('m'),
            env: Some(vars::AW_MANIFEST),
            ..value(FlagId::Manifest, "manifest", "PATH", "Use the manifest at this path")
        },
        FlagSpec {
            env: Some(vars::AW_STATE_DIR),
            ..value(
                FlagId::StateDir,
                "state-dir",
                "DIR",
                "Keep sessions and logs in this directory",
            )
        },
        FlagSpec {
            env: Some(vars::AW_DATA_DIR),
            ..value(FlagId::DataDir, "data-dir", "DIR", "Keep plugin data in this directory")
        },
        FlagSpec {
            env: Some(vars::AW_CACHE_DIR),
            ..value(
                FlagId::CacheDir,
                "cache-dir",
                "DIR",
                "Keep compiled components in this directory",
            )
        },
        FlagSpec {
            env: Some(vars::AW_LOG_FILE),
            ..value(
                FlagId::LogFile,
                "log-file",
                "PATH",
                "Write the session log to this file",
            )
        },
        FlagSpec {
            kind: FlagKind::Value {
                name: "WHEN",
                choices: Some(COLOR_CHOICES),
                default: Some("auto"),
            },
            ..value(FlagId::Color, "color", "WHEN", "When to use colour")
        },
        FlagSpec {
            short: Some('v'),
            kind: FlagKind::Count,
            ..switch(FlagId::Verbose, "verbose", "Show the causes beneath errors")
        },
        FlagSpec {
            short: Some('h'),
            ..switch(FlagId::Help, "help", "Show help")
        },
        FlagSpec {
            short: Some('V'),
            ..switch(FlagId::Version, "version", "Show aw's version")
        },
    ],
    env_vars: &[
        EnvVarSpec {
            name: vars::AW_HOME,
            help: "The aw home, where named manifests, sessions and the cache live",
        },
        EnvVarSpec {
            name: vars::AW_REGISTRY_AUTH,
            help: "Tokens for private registries, as `registry=token` pairs separated by commas",
        },
        EnvVarSpec {
            name: vars::AW_DEV_COMPONENTS,
            help: "A directory of default components built from source, used instead of the published ones",
        },
        EnvVarSpec {
            name: vars::AW_PROGRAM_STATUS,
            help: "Whether a chat reports its state to the terminal with OSC 7501: on or 1, off or 0; goes before the manifest's program_status",
        },
        EnvVarSpec {
            name: vars::NO_COLOR,
            help: "Set to anything to turn colour off, unless --color says otherwise",
        },
        EnvVarSpec {
            name: vars::CLICOLOR_FORCE,
            help: "Set to anything but 0 to use colour even when output is not a terminal",
        },
        EnvVarSpec {
            name: vars::XDG_CONFIG_HOME,
            help: "Where the aw home is, as $XDG_CONFIG_HOME/aw, when AW_HOME is not set",
        },
        EnvVarSpec {
            name: vars::XDG_STATE_HOME,
            help: "Where sessions and logs go when AW_HOME is not set",
        },
        EnvVarSpec {
            name: vars::XDG_DATA_HOME,
            help: "Where plugin data goes when AW_HOME is not set",
        },
        EnvVarSpec {
            name: vars::XDG_CACHE_HOME,
            help: "Where compiled and fetched components go when AW_HOME is not set",
        },
        EnvVarSpec {
            name: vars::WT_SESSION,
            help: "Set by Windows Terminal: aw shows its state in the tab and title",
        },
        EnvVarSpec {
            name: vars::TERM_PROGRAM,
            help: "The terminal program; vscode, ghostty, iTerm.app and WezTerm show aw's state",
        },
        EnvVarSpec {
            name: vars::TERM_FEATURES,
            help: "iTerm2's features; with P, aw shows its progress",
        },
        EnvVarSpec {
            name: vars::VTE_VERSION,
            help: "Set by VTE terminals; from 5000, aw shows its state",
        },
        EnvVarSpec {
            name: vars::KITTY_WINDOW_ID,
            help: "Set by kitty: aw shows its state",
        },
    ],
};

impl CommandCatalogue {
    /// The catalogue of this release.
    pub fn get() -> &'static CommandCatalogue {
        &CATALOGUE
    }

    /// The command with id `id`.
    pub fn command(&self, id: CommandId) -> Option<&CommandSpec> {
        self.commands.iter().find(|command| command.id == id)
    }

    /// The command named `name`.
    pub fn command_named(&self, name: &str) -> Option<&CommandSpec> {
        self.commands.iter().find(|command| command.name == name)
    }

    /// The flag with id `id`, global or a command's.
    pub fn flag(&self, id: FlagId) -> Option<&FlagSpec> {
        self.global_flags
            .iter()
            .chain(self.commands.iter().flat_map(|command| command.flags))
            .find(|flag| flag.id == id)
    }

    /// What `aw --version` prints.
    pub fn version_text(&self) -> String {
        format!("{} {}\n", self.name, self.version)
    }
}

/// A flag's value on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlagValue {
    /// The value of a [`FlagKind::Value`] flag.
    Text(String),
    /// The values of a [`FlagKind::Values`] flag, in the order given.
    Texts(Vec<String>),
    /// A [`FlagKind::Switch`] flag that was given.
    On,
    /// How often a [`FlagKind::Count`] flag was given.
    Count(u8),
}

/// A parsed command line: which command, with which arguments and flags.
/// Frontends build it; [`crate::Command::from_invocation`] gives it meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The command.
    pub command: CommandId,
    /// Whether the command was named, rather than run as bare `aw`'s
    /// default.
    pub named: bool,
    /// The positional arguments given.
    pub args: BTreeMap<ArgId, String>,
    /// The flags given.
    pub flags: BTreeMap<FlagId, FlagValue>,
    /// The flags the manifest's hooks add that were given, by long name,
    /// with their values as typed; a switch given alone is `true`.
    pub settings: BTreeMap<String, String>,
}

impl Invocation {
    /// An invocation of the named `command` with no arguments or flags.
    pub fn new(command: CommandId) -> Self {
        Self {
            command,
            named: true,
            args: BTreeMap::new(),
            flags: BTreeMap::new(),
            settings: BTreeMap::new(),
        }
    }

    /// Bare `aw`: the default command, not named.
    pub fn bare() -> Self {
        Self {
            named: false,
            ..Self::new(CommandCatalogue::get().default_command)
        }
    }

    /// Returns this invocation with `arg` set to `value`.
    pub fn with_arg(mut self, arg: ArgId, value: impl Into<String>) -> Self {
        self.args.insert(arg, value.into());
        self
    }

    /// Returns this invocation with `flag` set to `value`.
    pub fn with_flag(mut self, flag: FlagId, value: FlagValue) -> Self {
        self.flags.insert(flag, value);
        self
    }

    /// Returns this invocation with the hooks' flag `long` set to `value`.
    pub fn with_setting(mut self, long: impl Into<String>, value: impl Into<String>) -> Self {
        self.settings.insert(long.into(), value.into());
        self
    }

    pub(crate) fn text(&self, flag: FlagId) -> Option<&str> {
        match self.flags.get(&flag) {
            Some(FlagValue::Text(text)) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn texts(&self, flag: FlagId) -> &[String] {
        match self.flags.get(&flag) {
            Some(FlagValue::Texts(texts)) => texts,
            _ => &[],
        }
    }

    pub(crate) fn switch(&self, flag: FlagId) -> bool {
        self.flags.get(&flag) == Some(&FlagValue::On)
    }

    pub(crate) fn arg(&self, arg: ArgId) -> Option<&str> {
        self.args.get(&arg).map(String::as_str)
    }

    pub(crate) fn count(&self, flag: FlagId) -> u8 {
        match self.flags.get(&flag) {
            Some(FlagValue::Count(count)) => *count,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn names_are_unique() {
        let catalogue = CommandCatalogue::get();
        let commands: BTreeSet<_> = catalogue.commands.iter().map(|command| command.name).collect();
        assert_eq!(commands.len(), catalogue.commands.len());
        for command in catalogue.commands {
            let flags: Vec<_> = catalogue.global_flags.iter().chain(command.flags).collect();
            let longs: BTreeSet<_> = flags.iter().map(|flag| flag.long).collect();
            assert_eq!(longs.len(), flags.len(), "{}", command.name);
            let shorts: Vec<_> = flags.iter().filter_map(|flag| flag.short).collect();
            assert_eq!(
                shorts.iter().collect::<BTreeSet<_>>().len(),
                shorts.len(),
                "{}",
                command.name
            );
        }
    }

    #[test]
    fn every_command_is_listed_and_bare_aw_runs() {
        let catalogue = CommandCatalogue::get();
        for id in [
            CommandId::Run,
            CommandId::Init,
            CommandId::Add,
            CommandId::Check,
            CommandId::Ls,
            CommandId::New,
            CommandId::Test,
            CommandId::Inspect,
            CommandId::Update,
            CommandId::Trust,
            CommandId::Cache,
            CommandId::Explain,
        ] {
            assert!(catalogue.command(id).is_some(), "{id:?}");
        }
        assert_eq!(catalogue.default_command, CommandId::Run);
        assert_eq!(
            catalogue.command_named("check").map(|command| command.id),
            Some(CommandId::Check)
        );
    }

    #[test]
    fn a_run_may_fork_by_flag_or_variable() {
        let run = CommandCatalogue::get().command(CommandId::Run).unwrap();
        let fork = run.flags.iter().find(|flag| flag.id == FlagId::Fork).unwrap();
        assert_eq!(
            (fork.long, fork.kind, fork.env),
            ("fork", FlagKind::Switch, Some("AW_FORK"))
        );
        assert!(fork.conflicts.is_empty());
    }

    #[test]
    fn help_is_one_sentence_and_flags_with_variables_name_them() {
        let catalogue = CommandCatalogue::get();
        for command in catalogue.commands {
            assert!(command.about.ends_with('.'), "{}", command.name);
            assert!(!command.examples.is_empty(), "{}", command.name);
        }
        let env = |id| {
            catalogue
                .global_flags
                .iter()
                .find(|flag| flag.id == id)
                .and_then(|flag| flag.env)
        };
        assert_eq!(env(FlagId::Manifest), Some("AW_MANIFEST"));
        assert_eq!(env(FlagId::StateDir), Some("AW_STATE_DIR"));
        assert_eq!(env(FlagId::LogFile), Some("AW_LOG_FILE"));
    }
}
