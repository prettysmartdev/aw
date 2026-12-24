//! The command line, parsed with a clap definition projected from the
//! catalogue. clap only splits the line: what is wrong with it is a
//! [`UsageError`] layer 2 words, and choices are checked there too.
//!
//! The hooks of the selected manifest add flags to `aw` and `aw run`, so a
//! line with flags the catalogue lacks is parsed twice: once without them,
//! to know the command and manifest, and once with the flags layer 2 says
//! that manifest adds.

use std::ffi::OsString;

use aw_command::{
    AwError, CommandCatalogue, CommandId, ComponentFlag, FlagKind, FlagSpec, FlagValue, Invocation, ProcessEnv,
    UsageError, component_flags,
};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, ArgAction, ArgMatches};

/// Parses `args`, including the program name, in `env`.
pub(crate) fn parse(args: Vec<OsString>, env: &ProcessEnv) -> Result<Invocation, AwError> {
    let catalogue = CommandCatalogue::get();
    let (known, dropped) = without_unknown_flags(catalogue, &args);
    if !dropped {
        return Ok(parse_with(catalogue, args, &[])?);
    }
    let first = match parse_with(catalogue, known, &[]) {
        Ok(first) if first.command == CommandId::Run => first,
        _ => return Ok(parse_with(catalogue, args, &[])?),
    };
    match component_flags(&first, env) {
        Ok(flags) => Ok(parse_with(catalogue, args, &flags)?),
        // The manifest's flags could not be read: when the line needs
        // them, why is the error to show.
        Err(error) => parse_with(catalogue, args, &[]).map_err(|usage| match usage {
            UsageError::UnknownFlag { .. } => error,
            usage => usage.into(),
        }),
    }
}

/// Parses `args` with `flags`, the flags the manifest's hooks add.
fn parse_with(
    catalogue: &CommandCatalogue,
    args: Vec<OsString>,
    flags: &[ComponentFlag],
) -> Result<Invocation, UsageError> {
    let named = command_named(catalogue, &args);
    let matches = command(catalogue, flags)
        .try_get_matches_from(args)
        .map_err(|error| usage_error(&error, named))?;
    invocation(catalogue, &matches, flags)
}

/// `args` without the long flags the command they name lacks, and whether there were
/// any. An unknown flag written without `=` takes the next word as its
/// value unless that word is a flag, so `--model sonnet` is dropped whole.
fn without_unknown_flags(catalogue: &CommandCatalogue, args: &[OsString]) -> (Vec<OsString>, bool) {
    let command = command_named(catalogue, args).unwrap_or(catalogue.default_command);
    let flags: Vec<&FlagSpec> = catalogue
        .global_flags
        .iter()
        .chain(catalogue.command(command).map_or(&[][..], |spec| spec.flags))
        .collect();
    let mut kept = Vec::with_capacity(args.len());
    let mut dropped = false;
    let mut words = args.iter().peekable();
    if let Some(program) = words.next() {
        kept.push(program.clone());
    }
    while let Some(arg) = words.next() {
        let Some(word) = arg.to_str() else {
            kept.push(arg.clone());
            continue;
        };
        if word == "--" {
            kept.push(arg.clone());
            kept.extend(words.cloned());
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, has_value) = long.split_once('=').map_or((long, false), |(name, _)| (name, true));
            match flags.iter().find(|flag| flag.long == name) {
                Some(flag) => {
                    kept.push(arg.clone());
                    if takes_value(flag)
                        && !has_value
                        && let Some(value) = words.next()
                    {
                        kept.push(value.clone());
                    }
                }
                None => {
                    dropped = true;
                    if !has_value
                        && words
                            .peek()
                            .and_then(|next| next.to_str())
                            .is_some_and(|next| !next.starts_with('-'))
                    {
                        words.next();
                    }
                }
            }
            continue;
        }
        kept.push(arg.clone());
        if short_takes_next(word, &flags)
            && let Some(value) = words.next()
        {
            kept.push(value.clone());
        }
    }
    (kept, dropped)
}

fn takes_value(flag: &FlagSpec) -> bool {
    matches!(flag.kind, FlagKind::Value { .. } | FlagKind::Values { .. })
}

/// Whether the value of a short flag in `word` is the next word: `-p`, or
/// `-vp`, but not `-phello`.
fn short_takes_next(word: &str, flags: &[&FlagSpec]) -> bool {
    let Some(shorts) = word.strip_prefix('-') else {
        return false;
    };
    let value = shorts
        .char_indices()
        .find(|(_, short)| flags.iter().any(|flag| flag.short == Some(*short) && takes_value(flag)));
    value.is_some_and(|(at, short)| at + short.len_utf8() == shorts.len())
}

/// The command the arguments name: the first word that is not a flag or a
/// flag's value. The flags before it are the default command's.
fn command_named(catalogue: &CommandCatalogue, args: &[OsString]) -> Option<CommandId> {
    let flags: Vec<&FlagSpec> = catalogue
        .global_flags
        .iter()
        .chain(
            catalogue
                .command(catalogue.default_command)
                .map_or(&[][..], |spec| spec.flags),
        )
        .collect();
    let takes_next = |word: &str| match word.strip_prefix("--") {
        Some(long) => flags.iter().any(|flag| flag.long == long && takes_value(flag)),
        None => short_takes_next(word, &flags),
    };
    let mut words = args.iter().skip(1).filter_map(|arg| arg.to_str());
    while let Some(word) = words.next() {
        if word.starts_with('-') {
            if takes_next(word) {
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

fn command(catalogue: &CommandCatalogue, flags: &[ComponentFlag]) -> clap::Command {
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
        for flag in flags {
            root = root.arg(component_arg(flag));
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
        if spec.id == catalogue.default_command {
            for flag in flags {
                command = command.arg(component_arg(flag));
            }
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
        FlagKind::Value { name, .. } => arg
            .value_name(name)
            .allow_hyphen_values(flag.free_text)
            .action(ArgAction::Set),
        FlagKind::Values { name } => arg
            .value_name(name)
            .allow_hyphen_values(flag.free_text)
            .action(ArgAction::Append),
        FlagKind::Switch => arg.action(ArgAction::SetTrue),
        FlagKind::Count => arg.action(ArgAction::Count),
    }
}

/// A hook's flag. A switch may be given a value only with `=`, as
/// `--fast=false`, so the word after it is never taken as its value.
fn component_arg(flag: &ComponentFlag) -> Arg {
    let arg = Arg::new(flag.long.clone())
        .long(flag.long.clone())
        .action(ArgAction::Set);
    match &flag.value_name {
        Some(name) => arg.value_name(name.clone()),
        None => arg.num_args(0..=1).require_equals(true).default_missing_value("true"),
    }
}

fn invocation(
    catalogue: &CommandCatalogue,
    matches: &ArgMatches,
    flags: &[ComponentFlag],
) -> Result<Invocation, UsageError> {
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
            FlagKind::Values { .. } => matched
                .get_many::<String>(flag.long)
                .map(|values| FlagValue::Texts(values.cloned().collect())),
            FlagKind::Switch => matched.get_flag(flag.long).then_some(FlagValue::On),
            FlagKind::Count => {
                Some(FlagValue::Count(matched.get_count(flag.long))).filter(|count| *count != FlagValue::Count(0))
            }
        };
        if let Some(value) = value {
            invocation = invocation.with_flag(flag.id, value);
        }
    }
    if id == catalogue.default_command {
        for flag in flags {
            if let Some(value) = matched.get_one::<String>(&flag.long) {
                invocation = invocation.with_setting(flag.long.clone(), value.clone());
            }
        }
    }
    Ok(invocation)
}

#[cfg(test)]
fn parse_ok(args: &[&str]) -> Invocation {
    match parse_with(CommandCatalogue::get(), args.iter().map(OsString::from).collect(), &[]) {
        Ok(invocation) => invocation,
        Err(error) => panic!("{error}"),
    }
}

#[cfg(test)]
fn parse_err(args: &[&str]) -> UsageError {
    match parse_with(CommandCatalogue::get(), args.iter().map(OsString::from).collect(), &[]) {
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
    fn a_repeatable_flag_keeps_every_value_in_order() {
        let dirs = |dirs: &[&str]| FlagValue::Texts(dirs.iter().map(ToString::to_string).collect());
        assert_eq!(
            parse_ok(&[
                "aw",
                "--add-dir",
                "../b",
                "-p",
                "hi",
                "--add-dir=../a",
                "--add-dir",
                "../b"
            ]),
            Invocation::bare()
                .with_flag(FlagId::Prompt, FlagValue::Text("hi".into()))
                .with_flag(FlagId::AddDir, dirs(&["../b", "../a", "../b"]))
        );
        assert_eq!(
            parse_ok(&["aw", "run", "work", "--add-dir", "check"]),
            Invocation::new(CommandId::Run)
                .with_arg(ArgId::ManifestName, "work")
                .with_flag(FlagId::AddDir, dirs(&["check"])),
            "a value is never a command"
        );
        for args in [
            &["aw", "--add-dir"][..],
            &["aw", "--add-dir", "a", "--add-dir"],
            &["aw", "--add-dir", "--prompt", "x"],
        ] {
            assert_eq!(
                parse_err(args),
                UsageError::MissingValue {
                    flag: "--add-dir".into()
                },
                "{args:?}"
            );
        }
        for command in ["check", "trust", "update", "init", "add"] {
            assert_eq!(
                parse_err(&["aw", command, "--add-dir", "a"]),
                UsageError::UnknownFlag {
                    flag: "--add-dir".into(),
                    command: CommandCatalogue::get().command_named(command).map(|spec| spec.id)
                }
            );
        }
        // Its value is kept with it while the manifest's flags are found.
        let catalogue = CommandCatalogue::get();
        let args = words(&["aw", "--add-dir", "run", "--model", "sonnet", "--add-dir", "b"]);
        assert_eq!(command_named(catalogue, &args), None);
        assert_eq!(
            without_unknown_flags(catalogue, &args),
            (words(&["aw", "--add-dir", "run", "--add-dir", "b"]), true)
        );
    }

    #[test]
    fn free_text_may_start_with_a_dash() {
        let text = |id, text: &str| Invocation::bare().with_flag(id, FlagValue::Text(text.into()));
        for (flag, id) in [
            ("--message", FlagId::Message),
            ("--prompt", FlagId::Prompt),
            ("-p", FlagId::Prompt),
        ] {
            for value in [
                "- fix the tests",
                "-x",
                "-p",
                "--",
                "--help",
                "--color",
                "--nope",
                "--message",
                "run",
                "",
            ] {
                assert_eq!(parse_ok(&["aw", flag, value]), text(id, value), "{flag} {value}");
                let joined = format!("{flag}={value}");
                assert_eq!(parse_ok(&["aw", &joined]), text(id, value), "{joined}");
                // What follows the text is parsed as ever.
                assert_eq!(
                    parse_ok(&["aw", flag, value, "--color", "never", "-v"]),
                    text(id, value)
                        .with_flag(FlagId::Color, FlagValue::Text("never".into()))
                        .with_flag(FlagId::Verbose, FlagValue::Count(1)),
                    "{flag} {value}"
                );
            }
            let long = if flag == "-p" { "--prompt" } else { flag };
            assert_eq!(
                parse_err(&["aw", "run", flag]),
                UsageError::MissingValue { flag: long.into() }
            );
        }
        assert_eq!(
            parse_ok(&["aw", "run", "work", "--message", "- a\n- b"]),
            Invocation::new(CommandId::Run)
                .with_arg(ArgId::ManifestName, "work")
                .with_flag(FlagId::Message, FlagValue::Text("- a\n- b".into()))
        );
        assert_eq!(
            parse_err(&["aw", "--message", "-p", "x"]),
            UsageError::UnknownCommand { name: "x".into() },
            "the message is `-p`"
        );
        assert_eq!(
            parse_err(&["aw", "-m", "--message", "x"]),
            UsageError::MissingValue {
                flag: "--manifest".into()
            },
            "only free text may start with a dash"
        );
    }

    #[test]
    fn free_text_is_never_read_as_a_flag_or_a_command() {
        let catalogue = CommandCatalogue::get();
        for flag in ["--message", "--prompt", "-p", "-vp"] {
            for value in ["--fix it", "--", "-p", "check", "run"] {
                let args = words(&["aw", flag, value]);
                assert_eq!(command_named(catalogue, &args), None, "{flag} {value}");
                assert_eq!(without_unknown_flags(catalogue, &args), (args.clone(), false));
                let args = words(&["aw", flag, value, "--model", "sonnet"]);
                assert_eq!(
                    without_unknown_flags(catalogue, &args),
                    (words(&["aw", flag, value]), true)
                );
                assert_eq!(
                    parse_with(catalogue, args, &[self::flag("model", Some("MODEL"))])
                        .unwrap()
                        .settings["model"],
                    "sonnet"
                );
            }
        }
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

    fn words(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn flag(long: &str, value: Option<&str>) -> ComponentFlag {
        ComponentFlag {
            long: long.into(),
            value_name: value.map(str::to_string),
            choices: Vec::new(),
            help: String::new(),
            hook: "llm".into(),
        }
    }

    #[test]
    fn unknown_flags_are_set_aside_to_find_the_manifest() {
        let catalogue = CommandCatalogue::get();
        let (kept, dropped) = without_unknown_flags(
            catalogue,
            &words(&[
                "aw",
                "run",
                "work",
                "--model",
                "sonnet",
                "-m",
                "a.toml",
                "--fast",
                "--effort=high",
            ]),
        );
        assert!(dropped);
        assert_eq!(kept, words(&["aw", "run", "work", "-m", "a.toml"]));
        let (kept, dropped) = without_unknown_flags(catalogue, &words(&["aw", "--color", "never", "-p", "hi"]));
        assert!(!dropped);
        assert_eq!(kept, words(&["aw", "--color", "never", "-p", "hi"]));
    }

    #[test]
    fn the_manifests_flags_parse_on_aw_and_aw_run_only() {
        let catalogue = CommandCatalogue::get();
        let flags = [flag("model", Some("MODEL")), flag("fast", None)];
        let parsed = parse_with(catalogue, words(&["aw", "--model", "sonnet", "--fast"]), &flags).unwrap();
        assert_eq!(
            parsed,
            Invocation::bare()
                .with_setting("model", "sonnet")
                .with_setting("fast", "true")
        );
        let parsed = parse_with(catalogue, words(&["aw", "run", "work", "--fast=false"]), &flags).unwrap();
        assert_eq!(
            parsed,
            Invocation::new(CommandId::Run)
                .with_arg(ArgId::ManifestName, "work")
                .with_setting("fast", "false")
        );
        assert_eq!(
            parse_with(catalogue, words(&["aw", "check", "--model", "x"]), &flags).unwrap_err(),
            UsageError::UnknownFlag {
                flag: "--model".into(),
                command: Some(CommandId::Check)
            }
        );
        assert_eq!(
            parse_with(catalogue, words(&["aw", "--nope"]), &flags).unwrap_err(),
            UsageError::UnknownFlag {
                flag: "--nope".into(),
                command: None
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
