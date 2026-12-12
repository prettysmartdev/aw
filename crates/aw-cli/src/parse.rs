//! The command line, parsed with a clap definition projected from the
//! catalogue. clap only splits the line: what is wrong with it is a
//! [`UsageError`] layer 2 words, and choices are checked there too.

use std::ffi::OsString;

use aw_command::{CommandCatalogue, CommandId, FlagKind, FlagSpec, FlagValue, Invocation, UsageError};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, ArgAction, ArgMatches};

/// Parses `args`, including the program name.
pub(crate) fn parse(args: Vec<OsString>) -> Result<Invocation, UsageError> {
    let catalogue = CommandCatalogue::get();
    let named = command_named(catalogue, &args);
    let matches = command(catalogue)
        .try_get_matches_from(args)
        .map_err(|error| usage_error(&error, named))?;
    invocation(catalogue, &matches)
}

/// The command the arguments name: the first word that is not a flag or a
/// flag's value.
fn command_named(catalogue: &CommandCatalogue, args: &[OsString]) -> Option<CommandId> {
    let takes_value = |word: &str| {
        catalogue.global_flags.iter().any(|flag| {
            matches!(flag.kind, FlagKind::Value { .. })
                && (word.strip_prefix("--") == Some(flag.long)
                    || flag.short.is_some_and(|short| word == format!("-{short}")))
        })
    };
    let mut words = args.iter().skip(1).filter_map(|arg| arg.to_str());
    while let Some(word) = words.next() {
        if word.starts_with('-') {
            if takes_value(word) {
                words.next();
            }
            continue;
        }
        return catalogue.command_named(word).map(|spec| spec.id);
    }
    None
}

/// What clap found wrong, without its words.
fn usage_error(error: &clap::Error, command: Option<CommandId>) -> UsageError {
    let context = |kind| match error.get(kind) {
        Some(ContextValue::String(value)) => Some(value.clone()),
        Some(ContextValue::Strings(values)) => values.first().cloned(),
        _ => None,
    };
    // clap names an argument with its placeholder, as `--manifest <PATH>`.
    let flag = || {
        context(ContextKind::InvalidArg)
            .and_then(|arg| arg.split_whitespace().next().map(str::to_string))
            .unwrap_or_default()
    };
    match error.kind() {
        ErrorKind::InvalidSubcommand => UsageError::UnknownCommand {
            name: context(ContextKind::InvalidSubcommand).unwrap_or_default(),
        },
        ErrorKind::UnknownArgument => {
            let arg = flag();
            if arg.starts_with('-') {
                UsageError::UnknownFlag { flag: arg, command }
            } else {
                UsageError::UnexpectedArgument { value: arg, command }
            }
        }
        ErrorKind::InvalidValue | ErrorKind::NoEquals | ErrorKind::WrongNumberOfValues => {
            UsageError::MissingValue { flag: flag() }
        }
        ErrorKind::TooManyValues => UsageError::UnexpectedArgument {
            value: context(ContextKind::InvalidValue).unwrap_or_default(),
            command,
        },
        ErrorKind::ArgumentConflict => UsageError::Repeated { flag: flag() },
        ErrorKind::InvalidUtf8 => UsageError::NotUtf8,
        _ => UsageError::Malformed,
    }
}

fn command(catalogue: &CommandCatalogue) -> clap::Command {
    let mut root = clap::Command::new(catalogue.name)
        .disable_version_flag(true)
        .disable_colored_help(true)
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .subcommand_required(false);
    for flag in catalogue.global_flags {
        root = root.arg(arg(flag).global(true));
    }
    if let Some(default) = catalogue.command(catalogue.default_command) {
        for flag in default.flags {
            root = root.arg(arg(flag));
        }
    }
    for spec in catalogue.commands {
        let mut command = clap::Command::new(spec.name).disable_help_flag(true);
        for positional in spec.args {
            command = command.arg(Arg::new(positional.name).value_name(positional.name).required(false));
        }
        for flag in spec.flags {
            command = command.arg(arg(flag));
        }
        root = root.subcommand(command);
    }
    root
}

fn arg(flag: &FlagSpec) -> Arg {
    let mut arg = Arg::new(flag.long).long(flag.long);
    if let Some(short) = flag.short {
        arg = arg.short(short);
    }
    match flag.kind {
        FlagKind::Value { name, .. } => arg.value_name(name).action(ArgAction::Set),
        FlagKind::Switch => arg.action(ArgAction::SetTrue),
        FlagKind::Count => arg.action(ArgAction::Count),
    }
}

fn invocation(catalogue: &CommandCatalogue, matches: &ArgMatches) -> Result<Invocation, UsageError> {
    let (id, sub) = match matches.subcommand() {
        Some((name, sub)) => {
            let spec = catalogue
                .command_named(name)
                .ok_or_else(|| UsageError::UnknownCommand { name: name.to_string() })?;
            (spec.id, Some(sub))
        }
        None => (catalogue.default_command, None),
    };
    let mut invocation = match sub {
        Some(_) => Invocation::new(id),
        None => Invocation::bare(),
    };
    if let (Some(sub), Some(spec)) = (sub, catalogue.command(id)) {
        for positional in spec.args {
            if let Some(value) = sub.get_one::<String>(positional.name) {
                invocation = invocation.with_arg(positional.id, value.clone());
            }
        }
    }
    let matched = sub.unwrap_or(matches);
    let command_flags = catalogue.command(id).map_or(&[][..], |spec| spec.flags);
    for flag in catalogue.global_flags.iter().chain(command_flags) {
        let value = match flag.kind {
            FlagKind::Value { .. } => matched.get_one::<String>(flag.long).cloned().map(FlagValue::Text),
            FlagKind::Switch => matched.get_flag(flag.long).then_some(FlagValue::On),
            FlagKind::Count => {
                Some(FlagValue::Count(matched.get_count(flag.long))).filter(|count| *count != FlagValue::Count(0))
            }
        };
        if let Some(value) = value {
            invocation = invocation.with_flag(flag.id, value);
        }
    }
    Ok(invocation)
}

#[cfg(test)]
fn parse_ok(args: &[&str]) -> Invocation {
    match parse(args.iter().map(OsString::from).collect()) {
        Ok(invocation) => invocation,
        Err(error) => panic!("{error}"),
    }
}

#[cfg(test)]
fn parse_err(args: &[&str]) -> UsageError {
    match parse(args.iter().map(OsString::from).collect()) {
        Ok(invocation) => panic!("parsed: {invocation:?}"),
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use aw_command::{ArgId, CommandId, FlagId};

    use super::*;

    #[test]
    fn bare_aw_runs() {
        assert_eq!(parse_ok(&["aw"]), Invocation::bare());
        assert!(parse_ok(&["aw", "run"]).named);
    }

    #[test]
    fn commands_arguments_and_flags() {
        assert_eq!(
            parse_ok(&["aw", "run", "work", "-m", "a.toml", "--color", "never", "-vv"]),
            Invocation::new(CommandId::Run)
                .with_arg(ArgId::ManifestName, "work")
                .with_flag(FlagId::Manifest, FlagValue::Text("a.toml".into()))
                .with_flag(FlagId::Color, FlagValue::Text("never".into()))
                .with_flag(FlagId::Verbose, FlagValue::Count(2))
        );
        assert_eq!(
            parse_ok(&["aw", "--state-dir", "s", "check"]),
            Invocation::new(CommandId::Check).with_flag(FlagId::StateDir, FlagValue::Text("s".into()))
        );
        assert_eq!(parse_ok(&["aw", "update"]), Invocation::new(CommandId::Update));
    }

    #[test]
    fn run_takes_a_prompt_bare_or_named() {
        let prompt = FlagValue::Text("hi".into());
        assert_eq!(
            parse_ok(&["aw", "-p", "hi"]),
            Invocation::bare().with_flag(FlagId::Prompt, prompt.clone())
        );
        assert_eq!(
            parse_ok(&["aw", "run", "--prompt", "hi"]),
            Invocation::new(CommandId::Run).with_flag(FlagId::Prompt, prompt)
        );
        assert_eq!(
            parse_err(&["aw", "check", "-p", "x"]),
            UsageError::UnknownFlag {
                flag: "-p".into(),
                command: Some(CommandId::Check)
            }
        );
    }

    #[test]
    fn errors_are_typed_not_worded_by_clap() {
        assert_eq!(
            parse_err(&["aw", "--nope"]),
            UsageError::UnknownFlag {
                flag: "--nope".into(),
                command: None
            }
        );
        assert_eq!(
            parse_err(&["aw", "sweep"]),
            UsageError::UnknownCommand { name: "sweep".into() }
        );
        assert_eq!(
            parse_err(&["aw", "check", "-m"]),
            UsageError::MissingValue {
                flag: "--manifest".into()
            }
        );
        assert_eq!(
            parse_err(&["aw", "explain", "AW0100", "AW0101"]),
            UsageError::UnexpectedArgument {
                value: "AW0101".into(),
                command: Some(CommandId::Explain)
            }
        );
    }

    #[test]
    fn choices_and_help_and_version_are_layer_2s() {
        assert_eq!(
            parse_ok(&["aw", "--color", "sometimes"]),
            Invocation::bare().with_flag(FlagId::Color, FlagValue::Text("sometimes".into()))
        );
        assert_eq!(
            parse_ok(&["aw", "cache", "sweep"]),
            Invocation::new(CommandId::Cache).with_arg(ArgId::CacheAction, "sweep")
        );
        assert_eq!(
            parse_ok(&["aw", "--help"]),
            Invocation::bare().with_flag(FlagId::Help, FlagValue::On)
        );
        assert_eq!(
            parse_ok(&["aw", "-V"]),
            Invocation::bare().with_flag(FlagId::Version, FlagValue::On)
        );
        assert_eq!(
            parse_ok(&["aw", "add", "-h"]),
            Invocation::new(CommandId::Add).with_flag(FlagId::Help, FlagValue::On)
        );
        assert_eq!(
            parse_ok(&["aw", "new", "--kind", "gate", "--middleware", "no-rm"]),
            Invocation::new(CommandId::New)
                .with_arg(ArgId::CrateName, "no-rm")
                .with_flag(FlagId::Kind, FlagValue::Text("gate".into()))
                .with_flag(FlagId::Middleware, FlagValue::On)
        );
    }
}
