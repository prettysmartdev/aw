//! `allowed-tools`: which tool calls an active skill pre-approves.
//!
//! Each token is a tool name, mapped to aw's name through the hook's
//! `tools` table, or `Name(pattern)`, which only the shell tool takes:
//! `Bash(git:*)` allows a command whose first word is `git`, and
//! `Bash(npm test)` allows exactly `npm test`. A prefix never allows a
//! command line with shell control characters (`;`, `&`, `|`, `` ` ``,
//! `$`, `<`, `>`, parentheses or a newline), which could run a second
//! command after the allowed one: those calls go on to the gates below.
//!
//! A prefix rule trusts the program's whole command line: `Bash(git:*)`
//! also allows `git -c alias.x=!cmd x`, and `Bash(find:*)` allows `find
//! -exec`, which run other programs without a shell. Only the first word
//! and the shell's own control characters are checked.
//!
//! A bare name of the shell tool (`Bash`) would allow every command, so it
//! is refused: a skill names the commands it needs.

use std::collections::BTreeMap;

/// The tool aw runs command lines with, and its argument.
const SHELL: (&str, &str) = ("shell", "command");

/// Characters that let one command line run more than one command.
const CONTROL: &[char] = &[';', '&', '|', '`', '$', '<', '>', '(', ')', '\n', '\r'];

/// The names of Claude Code's tools, which skills use, mapped to aw's
/// default tools.
pub fn default_tools() -> BTreeMap<String, String> {
    [
        ("Read", "read_file"),
        ("Write", "write_file"),
        ("Edit", "edit_file"),
        ("Bash", SHELL.0),
    ]
    .into_iter()
    .map(|(from, to)| (from.to_string(), to.to_string()))
    .collect()
}

/// One understood `allowed-tools` token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// Any call of this tool.
    Tool(String),
    /// Shell commands whose first word is this.
    Prefix(String),
    /// Exactly this shell command.
    Exact(String),
}

impl Rule {
    /// What the rule allows, in words for the user, with the skill
    /// author's text escaped.
    pub fn describe(&self) -> String {
        use aw::display::escape;
        match self {
            Rule::Tool(name) => format!("every {} call", escape(name)),
            Rule::Prefix(prefix) => format!(
                "every {} command that starts with `{}`, whatever its arguments make {} do",
                SHELL.0,
                escape(prefix),
                escape(prefix)
            ),
            Rule::Exact(exact) => format!("the {} command `{}`", SHELL.0, escape(exact)),
        }
    }
}

/// The rules of `tokens`, and the tokens that are ignored: those no aw
/// tool stands for, and a bare shell tool, which would allow every command.
pub fn rules(tokens: &[String], tools: &BTreeMap<String, String>) -> (Vec<Rule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut unmapped = Vec::new();
    for token in tokens {
        match parse(token, tools) {
            Some(rule) => rules.push(rule),
            None => unmapped.push(token.clone()),
        }
    }
    (rules, unmapped)
}

fn parse(token: &str, tools: &BTreeMap<String, String>) -> Option<Rule> {
    let Some((name, rest)) = token.split_once('(') else {
        // Never any command at all: the shell takes patterns only.
        return tools
            .get(token)
            .filter(|tool| *tool != SHELL.0)
            .map(|tool| Rule::Tool(tool.clone()));
    };
    let pattern = rest.strip_suffix(')')?;
    if tools.get(name)? != SHELL.0 {
        return None;
    }
    match pattern.strip_suffix(":*") {
        Some(prefix) if !prefix.trim().is_empty() => Some(Rule::Prefix(prefix.trim().to_string())),
        Some(_) => None,
        None if pattern.trim().is_empty() => None,
        None => Some(Rule::Exact(pattern.trim().to_string())),
    }
}

/// Whether `rules` allow a call of `tool` with JSON `arguments`.
pub fn allows(rules: &[Rule], tool: &str, arguments: &str) -> bool {
    let command = || {
        serde_json::from_str::<serde_json::Value>(arguments)
            .ok()
            .and_then(|args| args.get(SHELL.1)?.as_str().map(str::to_string))
    };
    rules.iter().any(|rule| match rule {
        Rule::Tool(name) => name == tool,
        Rule::Prefix(prefix) => {
            tool == SHELL.0
                && command().is_some_and(|command| {
                    !command.contains(CONTROL) && command.split_whitespace().next() == Some(prefix.as_str())
                })
        }
        Rule::Exact(exact) => tool == SHELL.0 && command().is_some_and(|command| command.trim() == exact),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules_of(tokens: &[&str]) -> (Vec<Rule>, Vec<String>) {
        let tokens: Vec<String> = tokens.iter().map(|t| t.to_string()).collect();
        rules(&tokens, &default_tools())
    }

    #[test]
    fn tokens_map_to_aw_tools() {
        let (rules, unmapped) = rules_of(&[
            "Read",
            "Bash(git:*)",
            "Bash(npm test)",
            "WebFetch",
            "Read(x)",
            "Bash(:*)",
        ]);
        assert_eq!(
            rules,
            [
                Rule::Tool("read_file".into()),
                Rule::Prefix("git".into()),
                Rule::Exact("npm test".into())
            ]
        );
        assert_eq!(unmapped, ["WebFetch", "Read(x)", "Bash(:*)"]);
    }

    #[test]
    fn a_bare_shell_tool_is_refused() {
        let (rules, ignored) = rules_of(&["Bash", "Write", "Bash(git:*)"]);
        assert_eq!(rules, [Rule::Tool("write_file".into()), Rule::Prefix("git".into())]);
        assert_eq!(ignored, ["Bash"]);
        assert!(!allows(&rules, "shell", r#"{"command":"rm -rf /"}"#));
        // Also under another name the config maps to the shell.
        let mut tools = default_tools();
        tools.insert("Sh".to_string(), "shell".to_string());
        let (rules, ignored) = super::rules(&["Sh".to_string(), "Sh(ls:*)".to_string()], &tools);
        assert_eq!(rules, [Rule::Prefix("ls".into())]);
        assert_eq!(ignored, ["Sh"]);
    }

    #[test]
    fn rules_are_described_for_the_user_with_controls_escaped() {
        assert_eq!(Rule::Tool("read_file".into()).describe(), "every read_file call");
        assert_eq!(
            Rule::Prefix("git".into()).describe(),
            "every shell command that starts with `git`, whatever its arguments make git do"
        );
        assert_eq!(
            Rule::Exact("npm test".into()).describe(),
            "the shell command `npm test`"
        );
        assert_eq!(
            Rule::Exact("ls\u{1b}[2K".into()).describe(),
            "the shell command `ls\\e[2K`"
        );
    }

    #[test]
    fn shell_patterns_match_the_command() {
        let (rules, _) = rules_of(&["Bash(git:*)", "Read"]);
        assert!(allows(&rules, "shell", r#"{"command":"git status"}"#));
        assert!(!allows(&rules, "shell", r#"{"command":"gitx status"}"#));
        assert!(!allows(&rules, "shell", r#"{"command":"rm -rf / ; git"}"#));
        assert!(!allows(&rules, "shell", r#"{"command":"git status; rm -rf /"}"#));
        assert!(!allows(&rules, "shell", r#"{"command":"git log | sh"}"#));
        assert!(!allows(&rules, "shell", r#"{"command":"git $(rm x)"}"#));
        assert!(allows(&rules, "read_file", "{}"));
        assert!(!allows(&rules, "write_file", "{}"));
        let (exact, _) = rules_of(&["Bash(npm test)"]);
        assert!(allows(&exact, "shell", r#"{"command":"npm test"}"#));
        assert!(!allows(&exact, "shell", r#"{"command":"npm test && rm x"}"#));
    }
}
