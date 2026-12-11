//! `CommandCatalogue`: the single source of aw's commands, arguments and
//! flags. Frontends project their parsers, help and completions from it.

use std::collections::BTreeMap;

/// A command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandId {
    /// `aw run`, also bare `aw`.
    Run,
    /// `aw check`.
    Check,
    /// `aw update`.
    Update,
}

/// A positional argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArgId {
    /// The name of a manifest in the aw home's `manifests/`.
    ManifestName,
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
    /// `-p, --prompt <text>`.
    Prompt,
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
    /// Its optional positional arguments, in order.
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
    /// The commands, most used first.
    pub commands: &'static [CommandSpec],
    /// Flags every command takes.
    pub global_flags: &'static [FlagSpec],
}

const MANIFEST_NAME: ArgSpec = ArgSpec {
    id: ArgId::ManifestName,
    name: "NAME",
    help: "Use the named manifest in the aw home's manifests/ directory",
};

const PROMPT: FlagSpec = FlagSpec {
    id: FlagId::Prompt,
    long: "prompt",
    short: Some('p'),
    kind: FlagKind::Value {
        name: "TEXT",
        choices: None,
        default: None,
    },
    help: "Run this one prompt to completion, print the answer and exit",
    env: None,
};

/// The `--color` values.
pub const COLOR_CHOICES: &[&str] = &["auto", "always", "never"];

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
            flags: &[PROMPT],
            examples: &[
                (
                    "aw run",
                    "chat with the agent of the manifest selected from this directory",
                ),
                ("aw run work", "chat with manifests/work.toml from the aw home"),
                (
                    "aw run -p \"summarise README.md\"",
                    "run one prompt and print the answer",
                ),
            ],
        },
        CommandSpec {
            id: CommandId::Check,
            name: "check",
            about: "Validate a manifest and its components, and show what each hook is granted.",
            args: &[MANIFEST_NAME],
            flags: &[],
            examples: &[("aw check -m agent.toml", "check agent.toml without running it")],
        },
        CommandSpec {
            id: CommandId::Update,
            name: "update",
            about: "Pin every component of a manifest to its current digest in the lock file.",
            args: &[MANIFEST_NAME],
            flags: &[],
            examples: &[("aw update", "rewrite aw.lock after rebuilding a component")],
        },
    ],
    global_flags: &[
        FlagSpec {
            id: FlagId::Manifest,
            long: "manifest",
            short: Some('m'),
            kind: FlagKind::Value {
                name: "PATH",
                choices: None,
                default: None,
            },
            help: "Use the manifest at this path",
            env: Some("AW_MANIFEST"),
        },
        FlagSpec {
            id: FlagId::StateDir,
            long: "state-dir",
            short: None,
            kind: FlagKind::Value {
                name: "DIR",
                choices: None,
                default: None,
            },
            help: "Keep sessions and logs in this directory",
            env: Some("AW_STATE_DIR"),
        },
        FlagSpec {
            id: FlagId::DataDir,
            long: "data-dir",
            short: None,
            kind: FlagKind::Value {
                name: "DIR",
                choices: None,
                default: None,
            },
            help: "Keep plugin data in this directory",
            env: Some("AW_DATA_DIR"),
        },
        FlagSpec {
            id: FlagId::CacheDir,
            long: "cache-dir",
            short: None,
            kind: FlagKind::Value {
                name: "DIR",
                choices: None,
                default: None,
            },
            help: "Keep compiled components in this directory",
            env: Some("AW_CACHE_DIR"),
        },
        FlagSpec {
            id: FlagId::LogFile,
            long: "log-file",
            short: None,
            kind: FlagKind::Value {
                name: "PATH",
                choices: None,
                default: None,
            },
            help: "Write the session log to this file",
            env: Some("AW_LOG_FILE"),
        },
        FlagSpec {
            id: FlagId::Color,
            long: "color",
            short: None,
            kind: FlagKind::Value {
                name: "WHEN",
                choices: Some(COLOR_CHOICES),
                default: Some("auto"),
            },
            help: "When to use colour",
            env: None,
        },
        FlagSpec {
            id: FlagId::Verbose,
            long: "verbose",
            short: Some('v'),
            kind: FlagKind::Count,
            help: "Show the causes beneath errors",
            env: None,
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
}

/// A flag's value on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlagValue {
    /// The value of a [`FlagKind::Value`] flag.
    Text(String),
    /// How often a [`FlagKind::Count`] flag was given.
    Count(u8),
}

/// A parsed command line: which command, with which arguments and flags.
/// Frontends build it; [`crate::Command::from_invocation`] gives it meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The command.
    pub command: CommandId,
    /// The positional arguments given.
    pub args: BTreeMap<ArgId, String>,
    /// The flags given.
    pub flags: BTreeMap<FlagId, FlagValue>,
}

impl Invocation {
    /// An invocation of `command` with no arguments or flags.
    pub fn new(command: CommandId) -> Self {
        Self {
            command,
            args: BTreeMap::new(),
            flags: BTreeMap::new(),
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

    pub(crate) fn text(&self, flag: FlagId) -> Option<&str> {
        match self.flags.get(&flag) {
            Some(FlagValue::Text(text)) => Some(text),
            _ => None,
        }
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
        for id in [CommandId::Run, CommandId::Check, CommandId::Update] {
            assert!(catalogue.command(id).is_some(), "{id:?}");
        }
        assert_eq!(catalogue.default_command, CommandId::Run);
        assert_eq!(
            catalogue.command_named("check").map(|command| command.id),
            Some(CommandId::Check)
        );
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
