//! Slash commands: what a hook offers the user to type, such as `/compact`,
//! and how an input hook runs what the user typed.
//!
//! A hook offers commands with [`macro@crate::commands`] on an impl block of
//! its type; each method is one command. The session keeps one registry of
//! every command: aw's own `/set`, the commands that change settings, such
//! as `/model`, and every hook's. An input hook hands each line that starts
//! with `/` to [`run`] and acts on the [`Outcome`].
//!
//! ```
//! use aw::commands::Outcome;
//!
//! #[derive(serde::Deserialize)]
//! struct Notes;
//!
//! #[aw::commands]
//! impl Notes {
//!     /// Says how many notes there are.
//!     async fn notes(&self, _args: &str) -> aw::Result<Outcome> {
//!         Ok(Outcome::done("no notes yet"))
//!     }
//! }
//! ```

use crate::bindings::aw::host::commands as host;
use crate::{Message, Question, Result};

/// A command a hook offers, as its `list` returns it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandSpec {
    /// The name the user types, without `/`: lowercase letters, digits,
    /// `-` and `_`, starting with a letter.
    pub name: String,
    /// One line saying what it does.
    pub summary: String,
    /// Its arguments, for help, such as `<model>`.
    pub args_hint: Option<String>,
    /// Extensions.
    pub ext: crate::Ext,
}

impl CommandSpec {
    /// A command named `name` that does what `summary` says.
    pub fn new(name: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            summary: summary.into(),
            args_hint: None,
            ext: Vec::new(),
        }
    }

    /// The command with its arguments shown in help as `hint`.
    pub fn args_hint(mut self, hint: impl Into<String>) -> Self {
        self.args_hint = Some(hint.into());
        self
    }
}

/// A question to ask before a command can run: the input hook asks it and
/// runs `/<command> <answer>`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandChoice {
    /// What to ask.
    pub question: Question,
    /// The command to run with the answer's key, without `/`.
    pub command: String,
}

impl CommandChoice {
    /// Asks `question`, then runs `/<command> <answer>`.
    pub fn new(question: Question, command: impl Into<String>) -> Self {
        Self {
            question,
            command: command.into(),
        }
    }
}

/// What a command did, for the input hook to act on.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    /// It is done; show the text, if any, and read the next line.
    Done(Option<String>),
    /// Send this message to the agent as the user's turn.
    Submit(Message),
    /// Ask the user, then run the command with the answer.
    Choose(CommandChoice),
    /// End the session.
    Exit,
}

impl Outcome {
    /// Done, showing `text`.
    pub fn done(text: impl Into<String>) -> Self {
        Outcome::Done(Some(text.into()))
    }

    /// Done, showing nothing.
    pub fn quiet() -> Self {
        Outcome::Done(None)
    }

    /// Sends `text` to the agent as the user's message.
    pub fn submit(text: impl Into<String>) -> Self {
        Outcome::Submit(Message::user(text))
    }

    /// Asks `question`, then runs `/<command> <answer>`.
    pub fn choose(question: Question, command: impl Into<String>) -> Self {
        Outcome::Choose(CommandChoice::new(question, command))
    }
}

/// A command the session has, as [`list`] returns it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandInfo {
    /// The name to type, without `/`; `<hook>:<name>` when hooks share it.
    pub name: String,
    /// One line saying what it does.
    pub summary: String,
    /// Its arguments, for help.
    pub args_hint: Option<String>,
    /// `aw`, or the hook it comes from.
    pub source: String,
}

/// Why [`run`] could not run a line.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CommandError {
    /// The line names no command; this is the name.
    Unknown(String),
    /// The command failed. aw has shown the user why; this says it too.
    Failed(String),
    /// The hook may not run commands: it lacks `terminal = true`.
    Denied(String),
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandError::Unknown(name) => write!(f, "there is no command /{name}"),
            CommandError::Failed(message) | CommandError::Denied(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CommandError {}

/// Offers slash commands. [`macro@crate::commands`] implements it from an
/// impl block; implement it by hand for commands known only at run time.
pub trait Commands {
    /// The commands the hook offers now.
    async fn list(&self) -> Result<Vec<CommandSpec>>;

    /// Runs the command `name` with `args`, the rest of the line, trimmed.
    async fn invoke(&self, name: &str, args: &str) -> Result<Outcome>;
}

/// Every command the session has now, sorted by name, for help.
pub async fn list() -> Vec<CommandInfo> {
    host::list()
        .await
        .into_iter()
        .map(|command| CommandInfo {
            name: command.name,
            summary: command.summary,
            args_hint: command.args_hint,
            source: command.source,
        })
        .collect()
}

/// Runs `line` as a command when it is one: `Ok(None)` for a line that is
/// not, which the input hook sends as a message. Needs `terminal = true`.
///
/// ```no_run
/// # async fn demo(line: String) -> Result<(), aw::terminal::TerminalError> {
/// use aw::commands::Outcome;
///
/// match aw::commands::run(&line).await {
///     Ok(None) => { /* a message */ }
///     Ok(Some(Outcome::Done(Some(text)))) => aw::terminal::write(&format!("{text}\n")).await?,
///     Ok(Some(_)) => { /* done, submit, choose or exit */ }
///     Err(error) => aw::terminal::write_status(&format!("{error}\n")).await?,
/// }
/// # Ok(())
/// # }
/// ```
pub async fn run(line: &str) -> std::result::Result<Option<Outcome>, CommandError> {
    match host::run(line.to_string()).await {
        Ok(outcome) => Ok(outcome.map(Into::into)),
        Err(host::Error::Unknown(name)) => Err(CommandError::Unknown(name)),
        Err(host::Error::Failed(message)) => Err(CommandError::Failed(message)),
        Err(host::Error::Denied(message)) => Err(CommandError::Denied(message)),
    }
}

#[doc(hidden)]
pub mod export {
    use super::Commands;
    use crate::bindings::types as wit;
    use crate::{Init, Result};

    pub async fn list<H: Commands + Init + 'static>() -> Result<Vec<wit::CommandSpec>> {
        Ok(crate::init::instance::<H>()?
            .list()
            .await?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub async fn invoke<H: Commands + Init + 'static>(name: String, args: String) -> Result<wit::Outcome> {
        Ok(crate::init::instance::<H>()?.invoke(&name, args.trim()).await?.into())
    }

    /// A command the hook does not have.
    pub fn unknown(name: &str) -> crate::Error {
        crate::Error::InvalidInput(format!("there is no command /{name}"))
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::{CommandSpec, Commands, Outcome};
    use crate::Error;

    #[derive(serde::Deserialize)]
    struct Compact;

    #[crate::commands]
    impl Compact {
        /// Compacts the conversation now.
        ///
        /// Keeps the last turns.
        async fn compact(&self, args: &str) -> crate::Result<Outcome> {
            Ok(Outcome::done(format!("kept {args}")))
        }

        #[command(name = "dream-on", summary = "Dreams.", args = "<topic>")]
        fn dream(&self) -> crate::Result<Outcome> {
            Ok(Outcome::done("dreamt"))
        }

        /// Matches.
        fn r#match(&self) -> crate::Result<Outcome> {
            Ok(Outcome::done("matched"))
        }
    }

    #[test]
    fn methods_are_commands() {
        assert_eq!(
            block_on(Compact.list()).unwrap(),
            [
                CommandSpec::new("compact", "Compacts the conversation now."),
                CommandSpec::new("dream-on", "Dreams.").args_hint("<topic>"),
                CommandSpec::new("match", "Matches."),
            ]
        );
        for (name, args, text) in [
            ("compact", "two", "kept two"),
            ("dream-on", "", "dreamt"),
            ("match", "", "matched"),
        ] {
            assert_eq!(block_on(Compact.invoke(name, args)), Ok(Outcome::done(text)));
        }
        assert_eq!(
            block_on(Compact.invoke("dream", "")),
            Err(Error::InvalidInput("there is no command /dream".into()))
        );
    }
}
