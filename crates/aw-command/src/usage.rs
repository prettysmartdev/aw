//! [`UsageError`]: a command line aw cannot run, worded here so that no
//! parser's own text reaches the user.

use crate::catalogue::{ArgSpec, CommandCatalogue, CommandId, FlagKind, FlagSpec, Invocation};

/// What is wrong with a command line. Frontends translate their parser's
/// failures into it; layer 2 finds the rest, such as a value outside a
/// flag's choices.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UsageError {
    /// A flag aw does not have, or not for this command.
    #[error("unknown flag `{flag}`")]
    UnknownFlag {
        /// The flag as typed.
        flag: String,
        /// The command it was given to, if one was named.
        command: Option<CommandId>,
    },
    /// A flag of the command, written before the command's name.
    #[error("{flag} goes after `{}`, not before it", name_of(*command))]
    MisplacedFlag {
        /// The flag as typed.
        flag: String,
        /// The command that takes it.
        command: CommandId,
    },
    /// A command aw does not have.
    #[error("unknown command `{name}`")]
    UnknownCommand {
        /// The word as typed.
        name: String,
    },
    /// A positional argument the command does not take.
    #[error("unexpected argument `{value}`")]
    UnexpectedArgument {
        /// The argument as typed.
        value: String,
        /// The command it was given to, if one was named.
        command: Option<CommandId>,
    },
    /// A flag that takes a value was given none.
    #[error("{flag} needs a value")]
    MissingValue {
        /// The flag, as `--name`.
        flag: String,
    },
    /// A switch was given a value.
    #[error("{flag} takes no value")]
    UnexpectedValue {
        /// The flag, as `--name`.
        flag: String,
    },
    /// A flag was given twice.
    #[error("{flag} is given more than once")]
    Repeated {
        /// The flag, as `--name`.
        flag: String,
    },
    /// A command was not given an argument it needs.
    #[error("aw {command} needs <{arg}>")]
    MissingArgument {
        /// The command.
        command: &'static str,
        /// The argument's placeholder.
        arg: &'static str,
    },
    /// A flag or argument was given a value outside its choices.
    #[error("{what} cannot be `{value}`: use one of {}", choices.join(", "))]
    InvalidChoice {
        /// The flag as `--name`, or the argument as `<NAME>`.
        what: String,
        /// The value as given.
        value: String,
        /// The values it takes.
        choices: &'static [&'static str],
    },
    /// `aw new` was not told which kind of hook to create.
    #[error("aw new needs --kind <KIND>, one of {}", choices.join(", "))]
    MissingKind {
        /// The kinds it creates.
        choices: &'static [&'static str],
    },
    /// Two flags that cannot be given together.
    #[error("{a} cannot be given with {b}")]
    Conflicts {
        /// The flag, as `-s/--name`.
        a: String,
        /// The flag it conflicts with, the same way.
        b: String,
    },
    /// The prompt given with `-p` is empty.
    #[error("the prompt given with -p/--prompt is empty")]
    EmptyPrompt,
    /// The id given with `--resume` is too short to name a session.
    #[error("`{given}` is too short for --resume: give at least 8 characters of the session's id, or `last`")]
    SessionIdTooShort {
        /// The id as given.
        given: String,
    },
    /// The message given with `--message` is empty.
    #[error("the message given with --message is empty")]
    EmptyMessage,
    /// `--message` starts a chat, and no one is at a terminal to chat.
    #[error("--message starts a chat, which needs a terminal to type in")]
    MessageWithoutTerminal,
    /// The command line is not text aw can read.
    #[error("the command line is not valid UTF-8")]
    NotUtf8,
    /// The parser refused the command line for another reason.
    #[error("aw cannot read this command line")]
    Malformed,
}

impl UsageError {
    /// The error for `flag`, as typed, that is not one where it was written
    /// on a line that names `command`. The command takes its own flags after
    /// its name, so one of those was written before it.
    pub fn unknown_flag(flag: String, command: Option<CommandId>) -> Self {
        match command {
            Some(command) if flag_of(command, &flag).is_some() => UsageError::MisplacedFlag { flag, command },
            command => UsageError::UnknownFlag { flag, command },
        }
    }

    /// The fix: the help to read.
    pub fn help(&self) -> String {
        if let UsageError::SessionIdTooShort { .. } = self {
            return "list the sessions and their ids:\naw ls --sessions".to_string();
        }
        if matches!(self, UsageError::MessageWithoutTerminal) {
            return "run aw in a terminal, or run one prompt without a chat with `aw -p <TEXT>`".to_string();
        }
        if let UsageError::MisplacedFlag { flag, command } = self {
            let value = match flag_of(*command, flag).map(|spec| spec.kind) {
                Some(FlagKind::Value { name, .. } | FlagKind::Values { name }) => format!(" <{name}>"),
                _ => String::new(),
            };
            return format!("write it after the command: `aw {} {flag}{value}`", name_of(*command));
        }
        let command = match self {
            UsageError::UnknownFlag { command, .. } | UsageError::UnexpectedArgument { command, .. } => *command,
            _ => None,
        };
        let catalogue = CommandCatalogue::get();
        match command.and_then(|id| catalogue.command(id)) {
            Some(spec) => format!("run `aw {} --help` to see what it takes", spec.name),
            None => "run `aw --help` to see the commands and flags".to_string(),
        }
    }
}

/// The name of `command`, as typed.
fn name_of(command: CommandId) -> &'static str {
    CommandCatalogue::get().command(command).map_or("", |spec| spec.name)
}

/// The flag of `command` alone that `typed`, as `--name` or `-n`, is.
fn flag_of(command: CommandId, typed: &str) -> Option<&'static FlagSpec> {
    let spec = CommandCatalogue::get().command(command)?;
    spec.flags.iter().find(|flag| match typed.strip_prefix("--") {
        Some(long) => flag.long == long,
        None => flag.short.is_some_and(|short| typed == format!("-{short}")),
    })
}

/// Checks the values of `invocation` against the catalogue: arguments a
/// command needs, and values with a fixed set of choices.
pub(crate) fn check(invocation: &Invocation) -> Result<(), UsageError> {
    let catalogue = CommandCatalogue::get();
    let Some(spec) = catalogue.command(invocation.command) else {
        return Ok(());
    };
    if let Some(missing) = spec
        .args
        .iter()
        .find(|arg| arg.required && invocation.arg(arg.id).is_none())
    {
        return Err(UsageError::MissingArgument {
            command: spec.name,
            arg: missing.name,
        });
    }
    for arg in spec.args {
        if let (Some(value), Some(choices)) = (invocation.arg(arg.id), arg.choices) {
            in_choices(&placeholder(arg), value, choices)?;
        }
    }
    for flag in catalogue.global_flags.iter().chain(spec.flags) {
        if invocation.flags.contains_key(&flag.id)
            && let Some(other) = flag
                .conflicts
                .iter()
                .filter(|other| invocation.flags.contains_key(other))
                .find_map(|other| catalogue.flag(*other))
        {
            return Err(UsageError::Conflicts {
                a: named(flag),
                b: named(other),
            });
        }
        if let (
            Some(value),
            FlagKind::Value {
                choices: Some(choices), ..
            },
        ) = (invocation.text(flag.id), flag.kind)
        {
            in_choices(&long(flag), value, choices)?;
        }
    }
    Ok(())
}

/// A flag as `-s/--name`, or `--name` without a short name.
fn named(flag: &FlagSpec) -> String {
    match flag.short {
        Some(short) => format!("-{short}/--{}", flag.long),
        None => format!("--{}", flag.long),
    }
}

fn in_choices(what: &str, value: &str, choices: &'static [&'static str]) -> Result<(), UsageError> {
    if choices.contains(&value) {
        Ok(())
    } else {
        Err(UsageError::InvalidChoice {
            what: what.to_string(),
            value: value.to_string(),
            choices,
        })
    }
}

fn placeholder(arg: &ArgSpec) -> String {
    format!("<{}>", arg.name)
}

fn long(flag: &FlagSpec) -> String {
    format!("--{}", flag.long)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::{ArgId, FlagId, FlagValue};

    #[test]
    fn choices_are_checked_from_the_catalogue() {
        let color = Invocation::bare().with_flag(FlagId::Color, FlagValue::Text("sometimes".into()));
        assert_eq!(
            check(&color).unwrap_err().to_string(),
            "--color cannot be `sometimes`: use one of auto, always, never"
        );
        let cache = Invocation::new(CommandId::Cache).with_arg(ArgId::CacheAction, "sweep");
        assert_eq!(
            check(&cache).unwrap_err().to_string(),
            "<ACTION> cannot be `sweep`: use one of prune, clean"
        );
        let kind = Invocation::new(CommandId::Add)
            .with_arg(ArgId::Source, "a.wasm")
            .with_flag(FlagId::Kind, FlagValue::Text("modle".into()));
        assert!(
            check(&kind)
                .unwrap_err()
                .to_string()
                .starts_with("--kind cannot be `modle`")
        );
        assert_eq!(
            check(&Invocation::new(CommandId::Explain)).unwrap_err(),
            UsageError::MissingArgument {
                command: "explain",
                arg: "CODE"
            }
        );
        assert!(check(&Invocation::new(CommandId::Cache).with_arg(ArgId::CacheAction, "clean")).is_ok());
    }

    #[test]
    fn stdio_mode_runs_no_one_shot_prompt() {
        let both = Invocation::bare()
            .with_flag(FlagId::Stdio, FlagValue::On)
            .with_flag(FlagId::Prompt, FlagValue::Text("hi".into()));
        assert_eq!(
            check(&both).unwrap_err().to_string(),
            "-s/--stdio cannot be given with -p/--prompt"
        );
        assert!(check(&Invocation::bare().with_flag(FlagId::Stdio, FlagValue::On)).is_ok());
    }

    #[test]
    fn a_session_id_too_short_names_the_list() {
        let error = UsageError::SessionIdTooShort { given: "0193".into() };
        let least = aw_data::session::MIN_ID_PREFIX;
        assert!(
            error.to_string().contains(&format!("at least {least} characters")),
            "{error}"
        );
        assert!(error.help().contains("aw ls --sessions"));
    }

    #[test]
    fn a_message_starts_a_chat_so_it_goes_with_no_other_mode() {
        let message = Invocation::bare().with_flag(FlagId::Message, FlagValue::Text("hi".into()));
        assert!(check(&message).is_ok());
        let prompt = message.clone().with_flag(FlagId::Prompt, FlagValue::Text("hi".into()));
        assert_eq!(
            check(&prompt).unwrap_err().to_string(),
            "--message cannot be given with -p/--prompt"
        );
        let stdio = message.with_flag(FlagId::Stdio, FlagValue::On);
        assert_eq!(
            check(&stdio).unwrap_err().to_string(),
            "--message cannot be given with -s/--stdio"
        );
    }

    #[test]
    fn a_commands_own_flag_goes_after_its_name() {
        for (flag, command, message, help) in [
            (
                "--json",
                CommandId::Check,
                "--json goes after `check`, not before it",
                "write it after the command: `aw check --json`",
            ),
            (
                "-y",
                CommandId::Trust,
                "-y goes after `trust`, not before it",
                "write it after the command: `aw trust -y`",
            ),
            (
                "--to",
                CommandId::Add,
                "--to goes after `add`, not before it",
                "write it after the command: `aw add --to <NAME>`",
            ),
            (
                "--json",
                CommandId::Update,
                "unknown flag `--json`",
                "run `aw update --help` to see what it takes",
            ),
        ] {
            let error = UsageError::unknown_flag(flag.into(), Some(command));
            assert_eq!(error.to_string(), message);
            assert_eq!(error.help(), help);
            let error = crate::AwError::from(error);
            assert_eq!((error.code(), error.exit_class().code()), ("AW0500", 2));
        }
    }

    #[test]
    fn help_names_the_command() {
        let error = UsageError::UnknownFlag {
            flag: "--nope".into(),
            command: Some(CommandId::Add),
        };
        assert_eq!(error.help(), "run `aw add --help` to see what it takes");
        assert_eq!(
            UsageError::Malformed.help(),
            "run `aw --help` to see the commands and flags"
        );
    }
}
