//! Help text, rendered from the catalogue.

use crate::catalogue::{ArgSpec, CommandCatalogue, CommandId, FlagKind, FlagSpec, MOST_USED};

impl CommandCatalogue {
    /// `aw --help`: the most used commands, then the rest, then the flags
    /// every command takes.
    pub fn help(&self) -> String {
        let width = self
            .commands
            .iter()
            .map(|command| command.name.len())
            .max()
            .unwrap_or(0);
        let command_line = |command: &crate::CommandSpec| format!("  {:width$}  {}", command.name, command.about);
        let (most_used, rest) = self.commands.split_at(MOST_USED.min(self.commands.len()));
        let mut text = format!(
            "{}\n\nUsage: {} [COMMAND] [OPTIONS]\n\nCommands:\n",
            self.about, self.name
        );
        for command in most_used {
            text.push_str(&command_line(command));
            text.push('\n');
        }
        text.push('\n');
        for command in rest {
            text.push_str(&command_line(command));
            text.push('\n');
        }
        text.push_str("\nOptions:\n");
        text.push_str(&flag_table(self.global_flags.iter()));
        text.push_str(&format!(
            "\nBare `{0}` runs `{0} run`. See `{0} <COMMAND> --help` for a command's flags and examples.\n",
            self.name
        ));
        text
    }

    /// `aw <command> --help`: what it does, usage, arguments, flags and
    /// examples.
    pub fn command_help(&self, id: CommandId) -> String {
        let Some(command) = self.command(id) else {
            return self.help();
        };
        let args: Vec<String> = command.args.iter().map(usage).collect();
        let mut text = format!(
            "{}\n\nUsage: {} {}{} [OPTIONS]\n",
            command.about,
            self.name,
            command.name,
            args.iter().map(|arg| format!(" {arg}")).collect::<String>()
        );
        if !command.args.is_empty() {
            let width = args.iter().map(String::len).max().unwrap_or(0);
            text.push_str("\nArguments:\n");
            for (arg, spec) in args.iter().zip(command.args) {
                text.push_str(&format!("  {arg:width$}  {}\n", spec.help));
            }
        }
        text.push_str("\nOptions:\n");
        text.push_str(&flag_table(command.flags.iter().chain(self.global_flags)));
        text.push_str("\nExamples:\n");
        let width = command.examples.iter().map(|(line, _)| line.len()).max().unwrap_or(0);
        for (line, what) in command.examples {
            text.push_str(&format!("  {line:width$}  {what}\n"));
        }
        text
    }
}

/// The "From your manifest" section: the flags the selected manifest's
/// hooks add, each with the hook that declares it.
pub(crate) fn component_flag_table(flags: &[crate::ComponentFlag]) -> String {
    let rows: Vec<(String, String)> = flags
        .iter()
        .map(|flag| {
            let value = flag
                .value_name
                .as_ref()
                .map(|name| format!(" <{name}>"))
                .unwrap_or_default();
            let mut help = flag.help.clone();
            if !flag.choices.is_empty() {
                help.push_str(&format!(": {}", flag.choices.join(", ")));
            }
            help.push_str(&format!(" [hook: {}]", flag.hook));
            (format!("    --{}{value}", flag.long), help)
        })
        .collect();
    let width = rows.iter().map(|(flag, _)| flag.len()).max().unwrap_or(0);
    let mut text = "\nFrom your manifest:\n".to_string();
    for (flag, help) in rows {
        text.push_str(&format!("  {flag:width$}  {help}\n"));
    }
    text
}

/// A positional argument as usage shows it: `<NAME>` when required, else
/// `[NAME]`.
fn usage(arg: &ArgSpec) -> String {
    if arg.required {
        format!("<{}>", arg.name)
    } else {
        format!("[{}]", arg.name)
    }
}

fn flag_table<'a>(flags: impl Iterator<Item = &'a FlagSpec>) -> String {
    let rows: Vec<(String, String)> = flags
        .map(|flag| {
            let short = flag
                .short
                .map_or_else(|| "    ".to_string(), |short| format!("-{short}, "));
            let value = match flag.kind {
                FlagKind::Value { name, .. } | FlagKind::Values { name } => format!(" <{name}>"),
                FlagKind::Switch | FlagKind::Count => String::new(),
            };
            let mut help = flag.help.to_string();
            if let FlagKind::Value {
                choices: Some(choices), ..
            } = flag.kind
            {
                help.push_str(&format!(": {}", choices.join(", ")));
            }
            if let FlagKind::Value {
                default: Some(default), ..
            } = flag.kind
            {
                help.push_str(&format!(" [default: {default}]"));
            }
            if let Some(env) = flag.env {
                help.push_str(&format!(" [env: {env}]"));
            }
            (format!("{short}--{}{value}", flag.long), help)
        })
        .collect();
    let width = rows.iter().map(|(flag, _)| flag.len()).max().unwrap_or(0);
    rows.iter()
        .map(|(flag, help)| format!("  {flag:width$}  {help}\n"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_fits_one_screen_with_the_most_used_commands_first() {
        let help = CommandCatalogue::get().help();
        assert!(help.lines().count() <= 40, "{help}");
        let commands = help.split("Commands:\n").nth(1).unwrap_or_default();
        let first: Vec<&str> = commands
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        assert_eq!(first, ["run", "init", "add", "check", "ls"]);
        assert!(help.contains("-m, --manifest <PATH>"));
        assert!(help.contains("[env: AW_MANIFEST]"));
    }

    #[test]
    fn command_help_has_a_sentence_usage_flags_and_examples() {
        let help = CommandCatalogue::get().command_help(CommandId::Add);
        assert!(help.starts_with("Add a component to a manifest"));
        assert!(help.contains("Usage: aw add <SOURCE> [OPTIONS]"));
        assert!(help.contains("-y, --yes"));
        assert!(help.contains("--kind <KIND>"));
        assert!(help.contains("Examples:\n  aw add"));
        let help = CommandCatalogue::get().command_help(CommandId::Run);
        assert!(help.contains("Usage: aw run [NAME] [OPTIONS]"));
        assert!(help.contains("When to use colour: auto, always, never [default: auto]"));
    }
}
