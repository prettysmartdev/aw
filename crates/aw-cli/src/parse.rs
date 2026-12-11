//! The command line, parsed with a clap definition projected from the
//! catalogue.

use std::ffi::OsString;

use aw_command::{CommandCatalogue, FlagKind, FlagSpec, FlagValue, Invocation};
use clap::{Arg, ArgAction, ArgMatches};

/// What the command line asks for.
pub(crate) enum Parsed {
    /// Run a command.
    Invocation(Invocation),
    /// Print help or the version, already rendered.
    Print(String),
    /// The command line is invalid.
    Error(String),
}

/// Parses `args`, including the program name.
pub(crate) fn parse(args: Vec<OsString>) -> Parsed {
    let catalogue = CommandCatalogue::get();
    match command(catalogue).try_get_matches_from(args) {
        Ok(matches) => Parsed::Invocation(invocation(catalogue, &matches)),
        Err(error) => match error.kind() {
            clap::error::ErrorKind::DisplayHelp
            | clap::error::ErrorKind::DisplayVersion
            | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => Parsed::Print(error.to_string()),
            _ => Parsed::Error(message(&error)),
        },
    }
}

/// The parser's one-line description of an error, without clap's own prefix.
fn message(error: &clap::Error) -> String {
    let rendered = error.to_string();
    let first = rendered.lines().next().unwrap_or_default();
    first.strip_prefix("error: ").unwrap_or(first).to_string()
}

fn command(catalogue: &CommandCatalogue) -> clap::Command {
    let mut root = clap::Command::new(catalogue.name)
        .version(catalogue.version)
        .about(catalogue.about)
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
        let mut command = clap::Command::new(spec.name).about(spec.about).disable_help_flag(true);
        for positional in spec.args {
            let mut arg = Arg::new(positional.name)
                .value_name(positional.name)
                .help(positional.help)
                .required(false);
            if let Some(choices) = positional.choices {
                arg = arg.value_parser(clap::builder::PossibleValuesParser::new(choices.iter().copied()));
            }
            command = command.arg(arg);
        }
        for flag in spec.flags {
            command = command.arg(arg(flag));
        }
        root = root.subcommand(command);
    }
    root
}

fn arg(flag: &FlagSpec) -> Arg {
    let help = match flag.env {
        Some(env) => format!("{} [env: {env}]", flag.help),
        None => flag.help.to_string(),
    };
    let mut arg = Arg::new(flag.long).long(flag.long).help(help);
    if let Some(short) = flag.short {
        arg = arg.short(short);
    }
    match flag.kind {
        FlagKind::Value { name, choices, default } => {
            arg = arg.value_name(name).action(ArgAction::Set);
            if let Some(choices) = choices {
                arg = arg.value_parser(clap::builder::PossibleValuesParser::new(choices.iter().copied()));
            }
            if let Some(default) = default {
                arg = arg.default_value(default);
            }
            arg
        }
        FlagKind::Switch => arg.action(ArgAction::SetTrue),
        FlagKind::Count => arg.action(ArgAction::Count),
    }
}

fn invocation(catalogue: &CommandCatalogue, matches: &ArgMatches) -> Invocation {
    let (id, sub) = match matches.subcommand() {
        Some((name, sub)) => match catalogue.command_named(name) {
            Some(spec) => (spec.id, Some(sub)),
            None => (catalogue.default_command, None),
        },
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
            FlagKind::Value { .. } if explicit(matched, flag.long) => {
                matched.get_one::<String>(flag.long).cloned().map(FlagValue::Text)
            }
            FlagKind::Value { .. } => None,
            FlagKind::Switch => matched.get_flag(flag.long).then_some(FlagValue::On),
            FlagKind::Count => {
                Some(FlagValue::Count(matched.get_count(flag.long))).filter(|count| *count != FlagValue::Count(0))
            }
        };
        if let Some(value) = value {
            invocation = invocation.with_flag(flag.id, value);
        }
    }
    invocation
}

/// Whether the flag was given rather than defaulted.
fn explicit(matches: &ArgMatches, id: &str) -> bool {
    matches.value_source(id) == Some(clap::parser::ValueSource::CommandLine)
}

#[cfg(test)]
fn parse_ok(args: &[&str]) -> Invocation {
    match parse(args.iter().map(OsString::from).collect()) {
        Parsed::Invocation(invocation) => invocation,
        Parsed::Print(text) | Parsed::Error(text) => panic!("{text}"),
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
        assert!(matches!(
            parse(vec!["aw".into(), "check".into(), "-p".into(), "x".into()]),
            Parsed::Error(_)
        ));
    }

    #[test]
    fn errors_and_help() {
        assert!(
            matches!(parse(vec!["aw".into(), "--nope".into()]), Parsed::Error(message) if message.contains("--nope"))
        );
        assert!(matches!(
            parse(vec!["aw".into(), "--color".into(), "sometimes".into()]),
            Parsed::Error(_)
        ));
        assert_eq!(
            parse_ok(&["aw", "--help"]),
            Invocation::bare().with_flag(FlagId::Help, FlagValue::On)
        );
        assert_eq!(
            parse_ok(&["aw", "add", "-h"]),
            Invocation::new(CommandId::Add).with_flag(FlagId::Help, FlagValue::On)
        );
        assert!(matches!(
            parse(vec!["aw".into(), "cache".into(), "sweep".into()]),
            Parsed::Error(_)
        ));
        assert_eq!(
            parse_ok(&["aw", "new", "--kind", "gate", "--middleware", "no-rm"]),
            Invocation::new(CommandId::New)
                .with_arg(ArgId::CrateName, "no-rm")
                .with_flag(FlagId::Kind, FlagValue::Text("gate".into()))
                .with_flag(FlagId::Middleware, FlagValue::On)
        );
    }
}
