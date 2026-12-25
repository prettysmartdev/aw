//! The command line, parsed with a clap definition projected from the
//! catalogue. clap only splits the line: what is wrong with it is a
//! [`UsageError`] layer 2 words, and choices are checked there too.
//!
//! The hooks of the selected manifest add flags to `aw` and `aw run`, so a
//! line with flags the catalogue lacks is parsed twice: once without them,
//! to know the command and manifest, and once with the flags layer 2 says
//! that manifest adds.
//!
//! Bare `aw` is `aw run`, so run's flags may also come before the word `run`
//! and count the same there. Before any other command they are unknown flags,
//! as they are after it.

use std::ffi::OsString;

use aw_command::{
    AwError, CommandCatalogue, CommandId, ComponentFlag, FlagKind, FlagSpec, FlagValue, Invocation, ProcessEnv,
    UsageError, component_flags,
};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{Arg, ArgAction, ArgMatches};

/// Parses `args`, including the program name, in `env`.
pub(crate) fn parse(args: Vec<OsString>, env: &ProcessEnv) -> Result<Invocation, AwError> {
    parse_for(CommandCatalogue::get(), args, |first| component_flags(first, env))
}

/// Parses `args`, with the flags `hook_flags` says the manifest an
/// invocation selects adds.
///
/// Which manifest that is can depend on whether a flag aw lacks takes the
/// word after it, which only the manifest says. So each reading of the line is
/// tried until the manifest it selects reads the line the same way; when none
/// does, the first reading's outcome counts.
fn parse_for(
    catalogue: &CommandCatalogue,
    args: Vec<OsString>,
    hook_flags: impl Fn(&Invocation) -> Result<Vec<ComponentFlag>, AwError>,
) -> Result<Invocation, AwError> {
    let mut tried = Vec::new();
    let mut outcome = None;
    for reading in [Reading::Command, Reading::Value] {
        let known = without_unknown_flags(catalogue, &args, reading, None);
        if !known.dropped {
            return Ok(parse_with(catalogue, args, &[])?);
        }
        let names = known.values.clone();
        let named = names
            .into_iter()
            .map(|name| without_unknown_flags(catalogue, &args, reading, Some(name)));
        for known in std::iter::once(known).chain(named) {
            if tried.contains(&known.args) {
                continue;
            }
            tried.push(known.args.clone());
            let Ok(first) = parse_with(catalogue, known.args, &[]) else {
                continue;
            };
            match parse_selected(catalogue, &args, &first, &hook_flags) {
                Ok(parsed) if parsed.command == first.command && parsed.args == first.args => return Ok(parsed),
                parsed => {
                    outcome.get_or_insert(parsed);
                }
            }
        }
    }
    outcome.unwrap_or_else(|| Ok(parse_with(catalogue, args, &[])?))
}

/// Parses `args` with the flags of the manifest `first` selects.
fn parse_selected(
    catalogue: &CommandCatalogue,
    args: &[OsString],
    first: &Invocation,
    hook_flags: impl Fn(&Invocation) -> Result<Vec<ComponentFlag>, AwError>,
) -> Result<Invocation, AwError> {
    if first.command != catalogue.default_command {
        return Ok(parse_with(catalogue, args.to_vec(), &[])?);
    }
    match hook_flags(first) {
        Ok(flags) => Ok(parse_with(catalogue, args.to_vec(), &flags)?),
        // The manifest's flags could not be read: when the line needs them,
        // why is the error to show.
        Err(error) => parse_with(catalogue, args.to_vec(), &[]).map_err(|usage| match usage {
            UsageError::UnknownFlag { .. } | UsageError::MisplacedFlag { .. } => error,
            usage => usage.into(),
        }),
    }
}

/// What a command's name is after an unknown flag that comes before the
/// command. Which one is right depends on whether the flag takes a value,
/// which only the manifest says: `aw --fast run` or `aw --model run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// The command.
    Command,
    /// The flag's value.
    Value,
}

/// Parses `args` with `flags`, the flags the manifest's hooks add.
fn parse_with(
    catalogue: &CommandCatalogue,
    args: Vec<OsString>,
    flags: &[ComponentFlag],
) -> Result<Invocation, UsageError> {
    let named = command_named(catalogue, &args, flags);
    let matches = command(catalogue, flags, named)
        .try_get_matches_from(args)
        .map_err(|error| usage_error(&error, named))?;
    invocation(catalogue, &matches, flags)
}

/// The global flags and those of the command `id`.
fn flags_of(catalogue: &CommandCatalogue, id: CommandId) -> Vec<&FlagSpec> {
    catalogue
        .global_flags
        .iter()
        .chain(catalogue.command(id).map_or(&[][..], |spec| spec.flags))
        .collect()
}

/// A command line without the flags aw lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    /// The words kept.
    args: Vec<OsString>,
    /// Whether any flag was dropped.
    dropped: bool,
    /// Where the words dropped as the values of flags after `run` are in the
    /// whole line: one may be the manifest's name instead.
    values: Vec<usize>,
}

/// `args` without the long flags aw lacks where they are: up to the command
/// the flags are the default command's, after it its own. An unknown flag
/// written without `=` takes the next word as its value unless that word is a
/// flag, so `--model sonnet` is dropped whole; `reading` says what a command's
/// name there is, and the word at `manifest` is the manifest's name, not a value.
fn without_unknown_flags(
    catalogue: &CommandCatalogue,
    args: &[OsString],
    reading: Reading,
    manifest: Option<usize>,
) -> Known {
    let mut flags = flags_of(catalogue, catalogue.default_command);
    let mut named = None;
    let mut kept = Vec::with_capacity(args.len());
    let mut dropped = false;
    let mut values = Vec::new();
    let mut words = args.iter().enumerate().peekable();
    if let Some((_, program)) = words.next() {
        kept.push(program.clone());
    }
    while let Some((_, arg)) = words.next() {
        let Some(word) = arg.to_str() else {
            kept.push(arg.clone());
            continue;
        };
        if word == "--" {
            kept.push(arg.clone());
            kept.extend(words.map(|(_, word)| word.clone()));
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, has_value) = long.split_once('=').map_or((long, false), |(name, _)| (name, true));
            match flags.iter().find(|flag| flag.long == name) {
                Some(flag) => {
                    kept.push(arg.clone());
                    if takes_value(flag)
                        && !has_value
                        && let Some((_, value)) = words.next()
                    {
                        kept.push(value.clone());
                    }
                }
                None => {
                    dropped = true;
                    let is_value = |next: &str| {
                        !next.starts_with('-')
                            && (named.is_some() || reading == Reading::Value || catalogue.command_named(next).is_none())
                    };
                    if !has_value
                        && let Some((at, _)) =
                            words.next_if(|(at, next)| manifest != Some(*at) && next.to_str().is_some_and(is_value))
                        && named == Some(catalogue.default_command)
                    {
                        values.push(at);
                    }
                }
            }
            continue;
        }
        kept.push(arg.clone());
        if named.is_none()
            && let Some(spec) = catalogue.command_named(word)
        {
            named = Some(spec.id);
            flags = flags_of(catalogue, spec.id);
        }
        if short_takes_next(word, &flags)
            && let Some((_, value)) = words.next()
        {
            kept.push(value.clone());
        }
    }
    Known {
        args: kept,
        dropped,
        values,
    }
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
/// flag's value. The flags before it are the default command's, with the
/// `hooks`' flags. A word after an unknown flag is that flag's value unless it
/// names a command.
fn command_named(catalogue: &CommandCatalogue, args: &[OsString], hooks: &[ComponentFlag]) -> Option<CommandId> {
    let flags = flags_of(catalogue, catalogue.default_command);
    let mut words = args.iter().skip(1).map(|arg| arg.to_str().unwrap_or_default());
    let mut after_unknown = false;
    while let Some(word) = words.next() {
        if !word.starts_with('-') {
            match catalogue.command_named(word) {
                Some(spec) => return Some(spec.id),
                None if after_unknown => after_unknown = false,
                None => return None,
            }
            continue;
        }
        after_unknown = false;
        let takes_next = match word.strip_prefix("--") {
            Some(long) => {
                let known = flags
                    .iter()
                    .find(|flag| flag.long == long)
                    .map(|flag| takes_value(flag));
                let hooks = || hooks.iter().find(|flag| flag.long == long);
                let takes = known.or_else(|| hooks().map(|flag| flag.value_name.is_some()));
                after_unknown = takes.is_none() && !long.contains('=');
                takes.unwrap_or(false)
            }
            None => short_takes_next(word, &flags),
        };
        if takes_next {
            words.next();
        }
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
    // clap names an argument with its placeholder, as `--manifest <PATH>`,
    // or `--fast[=<fast>]` for a hook's switch.
    let flag = || {
        context(ContextKind::InvalidArg)
            .and_then(|arg| arg.split_whitespace().next().map(str::to_string))
            .map(|arg| arg.split_once("[=").map_or(arg.clone(), |(flag, _)| flag.to_string()))
            .unwrap_or_default()
    };
    match error.kind() {
        ErrorKind::InvalidSubcommand => UsageError::UnknownCommand {
            name: context(ContextKind::InvalidSubcommand).unwrap_or_default(),
        },
        ErrorKind::UnknownArgument => {
            let arg = flag();
            if arg.starts_with('-') {
                UsageError::unknown_flag(arg, command)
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

/// The clap definition of `catalogue`, with `flags`, the flags the manifest's
/// hooks add, for a line that names the command `named`. The default command's
/// flags are also the root's, unless the line names another command: before
/// that one they are unknown.
fn command(catalogue: &CommandCatalogue, flags: &[ComponentFlag], named: Option<CommandId>) -> clap::Command {
    let mut root = clap::Command::new(catalogue.name)
        .disable_version_flag(true)
        .disable_colored_help(true)
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .subcommand_required(false);
    for flag in catalogue.global_flags {
        root = root.arg(arg(flag));
    }
    if named.is_none_or(|id| id == catalogue.default_command)
        && let Some(default) = catalogue.command(catalogue.default_command)
    {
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
        // Not clap's global arguments: of one on both sides of the command's
        // name those keep the last, where it is repeated.
        for flag in catalogue.global_flags.iter().chain(spec.flags) {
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
    // A flag's value is on the side of the command's name it was written on.
    let sides: Vec<&ArgMatches> = std::iter::once(matches).chain(sub).collect();
    for flag in flags_of(catalogue, id) {
        if let Some(value) = flag_value(flag, &sides)? {
            invocation = invocation.with_flag(flag.id, value);
        }
    }
    if id == catalogue.default_command {
        for flag in flags {
            if let Some(side) = only_side(&flag.long, &sides)?
                && let Some(value) = side.get_one::<String>(&flag.long)
            {
                invocation = invocation.with_setting(flag.long.clone(), value.clone());
            }
        }
    }
    Ok(invocation)
}

/// The value of `flag` on `sides`, the matches before and after the command's
/// name, in that order.
fn flag_value(flag: &FlagSpec, sides: &[&ArgMatches]) -> Result<Option<FlagValue>, UsageError> {
    Ok(match flag.kind {
        FlagKind::Value { .. } => only_side(flag.long, sides)?
            .and_then(|side| side.get_one::<String>(flag.long))
            .cloned()
            .map(FlagValue::Text),
        FlagKind::Switch => only_side(flag.long, sides)?.map(|_| FlagValue::On),
        FlagKind::Values { .. } => {
            let values: Vec<String> = given(flag.long, sides)
                .filter_map(|side| side.get_many::<String>(flag.long))
                .flatten()
                .cloned()
                .collect();
            Some(values).filter(|values| !values.is_empty()).map(FlagValue::Texts)
        }
        FlagKind::Count => {
            let count =
                given(flag.long, sides).fold(0, |count: u8, side| count.saturating_add(side.get_count(flag.long)));
            Some(count).filter(|count| *count > 0).map(FlagValue::Count)
        }
    })
}

/// The one of `sides` the flag `long` is given on; on both, it is repeated.
fn only_side<'a>(long: &str, sides: &[&'a ArgMatches]) -> Result<Option<&'a ArgMatches>, UsageError> {
    let mut given = given(long, sides);
    let side = given.next();
    if given.next().is_some() {
        return Err(UsageError::Repeated {
            flag: format!("--{long}"),
        });
    }
    Ok(side)
}

/// Those of `sides` the flag `long` is given on.
fn given<'a>(long: &str, sides: &[&'a ArgMatches]) -> impl Iterator<Item = &'a ArgMatches> {
    sides.iter().copied().filter(move |side| {
        side.try_contains_id(long).unwrap_or(false) && side.value_source(long) == Some(ValueSource::CommandLine)
    })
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
        assert_eq!(command_named(catalogue, &args, &[]), None);
        assert_eq!(
            known(&args, Reading::Value),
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
                assert_eq!(command_named(catalogue, &args, &[]), None, "{flag} {value}");
                assert_eq!(known(&args, Reading::Value), (args.clone(), false));
                let args = words(&["aw", flag, value, "--model", "sonnet"]);
                assert_eq!(known(&args, Reading::Value), (words(&["aw", flag, value]), true));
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

    /// The words kept, and whether a flag was dropped.
    fn known(args: &[OsString], reading: Reading) -> (Vec<OsString>, bool) {
        let known = without_unknown_flags(CommandCatalogue::get(), args, reading, None);
        (known.args, known.dropped)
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
        let (kept, dropped) = known(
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
            Reading::Command,
        );
        assert!(dropped);
        assert_eq!(kept, words(&["aw", "run", "work", "-m", "a.toml"]));
        let (kept, dropped) = known(&words(&["aw", "--color", "never", "-p", "hi"]), Reading::Command);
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
    fn runs_flags_before_run_are_the_same_as_after_it() {
        for flags in [
            &["-p", "hi"][..],
            &["-phi"],
            &["--prompt=hi"],
            &["--message", "- hi"],
            &["-s"],
            &["-vp", "run"],
            &["--resume", "last", "--color", "never"],
            &["--add-dir", "../b", "--add-dir=../a"],
        ] {
            let before = [&["aw"], flags, &["run", "work"]].concat();
            let after = [&["aw", "run", "work"], flags].concat();
            assert_eq!(parse_ok(&before), parse_ok(&after), "{before:?}");
        }
    }

    #[test]
    fn runs_flags_before_another_command_are_unknown() {
        for (args, flag, id) in [
            (&["aw", "-p", "x", "check"][..], "-p", CommandId::Check),
            (&["aw", "--prompt", "run", "check"], "--prompt", CommandId::Check),
            (&["aw", "--message=x", "ls"], "--message", CommandId::Ls),
            (&["aw", "-s", "trust"], "-s", CommandId::Trust),
            (&["aw", "--resume", "last", "-s", "ls"], "--resume", CommandId::Ls),
            (
                &["aw", "-v", "--add-dir", "a", "init", "--model", "x"],
                "--add-dir",
                CommandId::Init,
            ),
        ] {
            assert_eq!(
                parse_err(args),
                UsageError::UnknownFlag {
                    flag: flag.into(),
                    command: Some(id)
                },
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_flag_on_both_sides_of_run_is_as_on_one_side() {
        let flags = [flag("model", Some("MODEL")), flag("fast", None)];
        let catalogue = CommandCatalogue::get();
        for (one, other, long) in [
            (&["-p", "a"][..], &["--prompt", "b"][..], "--prompt"),
            (&["--message", "a"], &["--message", "a"], "--message"),
            (&["-s"], &["--stdio"], "--stdio"),
            (&["--resume", "last"], &["--resume=last"], "--resume"),
            (&["--model", "a"], &["--model=b"], "--model"),
            (&["--fast"], &["--fast=false"], "--fast"),
        ] {
            for args in [
                [&["aw"], one, &["run", "work"], other].concat(),
                [&["aw", "run", "work"], one, other].concat(),
            ] {
                assert_eq!(
                    parse_with(catalogue, words(&args), &flags).unwrap_err(),
                    UsageError::Repeated { flag: long.into() },
                    "{args:?}"
                );
            }
        }
        assert_eq!(
            parse_ok(&[
                "aw",
                "--add-dir",
                "c",
                "--add-dir",
                "a",
                "run",
                "--add-dir=b",
                "--add-dir",
                "a"
            ]),
            Invocation::new(CommandId::Run).with_flag(
                FlagId::AddDir,
                FlagValue::Texts(["c", "a", "b", "a"].map(String::from).to_vec())
            )
        );
        assert_eq!(
            parse_ok(&["aw", "-p", "hi", "run", "--add-dir", "a"]),
            Invocation::new(CommandId::Run)
                .with_flag(FlagId::Prompt, FlagValue::Text("hi".into()))
                .with_flag(FlagId::AddDir, FlagValue::Texts(vec!["a".into()]))
        );
    }

    #[test]
    fn a_global_flag_on_both_sides_of_a_command_is_as_on_one_side() {
        for spec in CommandCatalogue::get().commands {
            for flag in CommandCatalogue::get().global_flags {
                let long = format!("--{}", flag.long);
                let given = match flag.kind {
                    FlagKind::Value { .. } => vec![long.as_str(), "a"],
                    _ => vec![long.as_str()],
                };
                let one = [&["aw", spec.name], &given[..], &given].concat();
                let both = [&["aw"], &given[..], &[spec.name], &given].concat();
                for args in [one, both] {
                    if flag.kind == FlagKind::Count {
                        assert_eq!(
                            parse_ok(&args),
                            Invocation::new(spec.id).with_flag(flag.id, FlagValue::Count(2)),
                            "{args:?}"
                        );
                    } else {
                        assert_eq!(
                            parse_err(&args),
                            UsageError::Repeated { flag: long.clone() },
                            "{args:?}"
                        );
                    }
                }
            }
        }
        assert_eq!(
            parse_ok(&["aw", "-vv", "run", "-v"]),
            Invocation::new(CommandId::Run).with_flag(FlagId::Verbose, FlagValue::Count(3))
        );
    }

    #[test]
    fn a_commands_own_flag_before_it_is_misplaced() {
        for (args, flag, command) in [
            (&["aw", "--json", "check"][..], "--json", CommandId::Check),
            (&["aw", "--to", "work", "add", "a.wasm"], "--to", CommandId::Add),
            (&["aw", "--to=work", "add", "a.wasm"], "--to", CommandId::Add),
            (&["aw", "-vy", "trust"], "-y", CommandId::Trust),
            // Not a hook's flag, though a manifest may add one of that name.
            (&["aw", "--model", "x", "init"], "--model", CommandId::Init),
        ] {
            let expected = UsageError::MisplacedFlag {
                flag: flag.into(),
                command,
            };
            assert_eq!(parse_err(args), expected, "{args:?}");
            let hooks = [self::flag("model", Some("MODEL"))];
            assert_eq!(
                parse_with_manifests(args, &hooks, &[]).unwrap_err(),
                expected,
                "{args:?}"
            );
        }
        assert_eq!(
            parse_err(&["aw", "--json", "update"]),
            UsageError::UnknownFlag {
                flag: "--json".into(),
                command: Some(CommandId::Update)
            }
        );
    }

    #[test]
    fn global_flags_work_before_every_command() {
        for spec in CommandCatalogue::get().commands {
            assert_eq!(
                parse_ok(&["aw", "-v", "-m", "a.toml", spec.name]),
                Invocation::new(spec.id)
                    .with_flag(FlagId::Manifest, FlagValue::Text("a.toml".into()))
                    .with_flag(FlagId::Verbose, FlagValue::Count(1))
            );
        }
    }

    /// Parses `args` where every manifest adds `--model` and `--fast`, except
    /// `run`, which there is none of.
    fn parse_with_hooks(args: &[&str]) -> Result<Invocation, String> {
        parse_for(CommandCatalogue::get(), words(args), |first| {
            assert_eq!(first.command, CommandId::Run);
            match first.args.get(&ArgId::ManifestName) {
                Some(name) if name == "run" => Err(UsageError::Malformed.into()),
                _ => Ok(vec![flag("model", Some("MODEL")), flag("fast", None)]),
            }
        })
        .map_err(|error| format!("{error}; {}", error.help().unwrap_or_default()))
    }

    #[test]
    fn hook_flags_before_run_are_the_same_as_after_it() {
        let run = Invocation::new(CommandId::Run);
        let work = run.clone().with_arg(ArgId::ManifestName, "work");
        for (args, expected) in [
            (
                &["aw", "--model", "x", "run", "work"][..],
                work.clone().with_setting("model", "x"),
            ),
            (&["aw", "--model=x", "run"], run.clone().with_setting("model", "x")),
            // A switch does not take the command as its value.
            (&["aw", "--fast", "run"], run.clone().with_setting("fast", "true")),
            (
                &["aw", "--fast", "run", "work"],
                work.clone().with_setting("fast", "true"),
            ),
            (
                &["aw", "--fast=false", "-p", "check", "run", "work", "--model", "x"],
                work.clone()
                    .with_setting("fast", "false")
                    .with_setting("model", "x")
                    .with_flag(FlagId::Prompt, FlagValue::Text("check".into())),
            ),
            // A flag with a value does, also a command's name.
            (
                &["aw", "--model", "run"],
                Invocation::bare().with_setting("model", "run"),
            ),
            (
                &["aw", "--model", "check"],
                Invocation::bare().with_setting("model", "check"),
            ),
            (
                &["aw", "--model", "run", "run"],
                run.clone().with_setting("model", "run"),
            ),
            (
                &["aw", "--model", "run", "run", "work"],
                work.clone().with_setting("model", "run"),
            ),
        ] {
            assert_eq!(parse_with_hooks(args), Ok(expected), "{args:?}");
        }
    }

    /// Parses `args` where the manifest selected without a name adds
    /// `default`, and `work` adds `work`; there is no other.
    fn parse_with_manifests(
        args: &[&str],
        default: &[ComponentFlag],
        work: &[ComponentFlag],
    ) -> Result<Invocation, UsageError> {
        parse_for(CommandCatalogue::get(), words(args), |first| {
            match first.args.get(&ArgId::ManifestName).map(String::as_str) {
                None => Ok(default.to_vec()),
                Some("work") => Ok(work.to_vec()),
                Some(_) => Err(UsageError::Malformed.into()),
            }
        })
        .map_err(|error| match error {
            AwError::Usage(error) => error,
            error => panic!("{error}"),
        })
    }

    #[test]
    fn a_hook_flag_before_the_manifests_name_is_read_from_that_manifest() {
        let fast = [flag("fast", None)];
        let model = [flag("model", Some("MODEL"))];
        let both = [flag("model", Some("MODEL")), flag("fast", None)];
        let run = Invocation::new(CommandId::Run);
        let work = run.clone().with_arg(ArgId::ManifestName, "work");
        let fast_work = work.clone().with_setting("fast", "true");
        for (args, default, manifest, expected) in [
            // A switch takes no value, so the word is the manifest's name.
            (
                &["aw", "run", "--fast", "work"][..],
                &[][..],
                &fast[..],
                fast_work.clone(),
            ),
            (&["aw", "run", "--fast", "work"], &fast, &fast, fast_work.clone()),
            (
                &["aw", "run", "--model", "x", "--fast", "work"],
                &model,
                &both,
                fast_work.clone().with_setting("model", "x"),
            ),
            (
                &["aw", "--fast", "run", "--model", "x", "work"],
                &[],
                &both,
                fast_work.clone().with_setting("model", "x"),
            ),
            // A flag with a value takes it, also a manifest's name.
            (
                &["aw", "run", "--model", "work"],
                &model,
                &model,
                run.clone().with_setting("model", "work"),
            ),
            (
                &["aw", "run", "--model", "work"],
                &model,
                &[],
                run.clone().with_setting("model", "work"),
            ),
            (
                &["aw", "run", "--model", "work", "work"],
                &[],
                &model,
                work.clone().with_setting("model", "work"),
            ),
        ] {
            assert_eq!(parse_with_manifests(args, default, manifest), Ok(expected), "{args:?}");
        }
        for args in [
            &["aw", "run", "--nope", "work"][..],
            &["aw", "run", "--fast", "work", "--nope"],
        ] {
            assert_eq!(
                parse_with_manifests(args, &fast, &fast),
                Err(UsageError::UnknownFlag {
                    flag: "--nope".into(),
                    command: Some(CommandId::Run)
                }),
                "{args:?}"
            );
        }
    }

    /// `--x work` where the manifest selected without a name says `--x` takes
    /// a value and `work`'s says it does not: both readings hold.
    #[test]
    fn a_word_both_manifests_claim_is_the_flags_value() {
        assert_eq!(
            parse_with_manifests(
                &["aw", "run", "--x", "work"],
                &[flag("x", Some("X"))],
                &[flag("x", None)]
            ),
            Ok(Invocation::new(CommandId::Run).with_setting("x", "work"))
        );
    }

    #[test]
    fn hook_flags_before_another_command_are_unknown() {
        for (args, flag, command) in [
            (&["aw", "--model", "x", "check"][..], "--model", "check"),
            (&["aw", "--fast", "check"], "--fast", "check"),
            (&["aw", "--model", "check", "check"], "--model", "check"),
            (&["aw", "--model=x", "check", "work"], "--model", "check"),
            (&["aw", "--nope", "x", "run"], "--nope", "run"),
        ] {
            assert_eq!(
                parse_with_hooks(args),
                Err(format!(
                    "unknown flag `{flag}`; run `aw {command} --help` to see what it takes"
                )),
                "{args:?}"
            );
        }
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
