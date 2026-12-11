//! aw layer 2: what aw does, independent of how it is shown.
//!
//! [`CommandCatalogue`] lists every command and flag. A frontend parses the
//! command line into an [`Invocation`], turns it into a [`Command`] with
//! [`Command::from_invocation`] and runs it with its own frontend:
//!
//! ```no_run
//! # async fn demo(frontend: &mut dyn aw_command::RunFrontend) -> Result<(), aw_command::AwError> {
//! use aw_command::{RunCommand, ManifestTarget};
//!
//! let env = aw_data::ProcessEnv::capture().map_err(aw_command::AwError::CurrentDir)?;
//! let outcome = RunCommand::builder(env)
//!     .target(ManifestTarget::default())
//!     .build()?
//!     .run_with_frontend(frontend)
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! Every failure is an [`AwError`] with a stable code, an [`ExitClass`] and
//! a fix, laid out for display by [`AwError::report`].

mod add;
mod cache;
mod catalogue;
mod chat;
mod check;
mod component;
mod docs;
mod error;
mod explain;
mod frontend;
mod help;
mod init;
mod inspect;
mod ls;
mod new;
mod prepare;
mod run;
mod style;
mod target;
mod test;
mod update;

pub use add::{AddCommand, AddCommandBuilder, Added};
pub use aw_data::{HookKind, LogLevel, ProcessEnv};
pub use aw_engine::{Key, StatusColor, StatusLine, StatusSpan, StreamInfo, TerminalError, TerminalStream};
pub use cache::{CacheAction, CacheCommand, CacheOutcome};
pub use catalogue::{
    ArgId, ArgSpec, CACHE_ACTIONS, COLOR_CHOICES, CommandCatalogue, CommandId, CommandSpec, FlagId, FlagKind, FlagSpec,
    FlagValue, Invocation, MOST_USED, NEW_KINDS,
};
pub use chat::{ChatTerminal, Console, ConsoleInfo, DOUBLE_PRESS, Interrupts, SLASH_COMMANDS};
pub use check::{CheckCommand, CheckCommandBuilder, CheckFrontend, CheckReport, CheckedHook};
pub use docs::{commands_markdown, errors_markdown};
pub use error::{AwError, ExitClass, Report, ReportLocation};
pub use explain::{ERRORS, ErrorDoc, ExplainCommand, error_doc};
pub use frontend::{Answer, Ask, Frontend, Notice, Question, Status, StatusKind};
pub use init::{DEFAULT_MANIFEST, InitCommand, InitCommandBuilder, Initialised, PROVIDERS, Provider};
pub use inspect::{InspectCommand, InspectFrontend, InspectedHook, InspectedTool, Inspection};
pub use ls::{ListedManifest, LsCommand, LsFrontend, ManifestList};
pub use new::{Created, NewCommand, NewCommandBuilder, SCAFFOLD_KINDS};
pub use run::{RunCommand, RunCommandBuilder, RunFrontend, RunOutcome};
pub use style::{ColorChoice, OutputStyle};
pub use target::ManifestTarget;
pub use test::{TestCommand, TestCommandBuilder, TestOutcome};
pub use update::{UpdateCommand, UpdateCommandBuilder, UpdateFrontend, UpdateOutcome};

/// Options every command takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GlobalOptions {
    /// `--color`.
    pub color: ColorChoice,
    /// How many times `-v` was given.
    pub verbose: u8,
}

impl GlobalOptions {
    /// Reads the global options of `invocation`.
    pub fn from_invocation(invocation: &Invocation) -> Result<Self, AwError> {
        Ok(Self {
            color: invocation
                .text(FlagId::Color)
                .map(str::parse)
                .transpose()?
                .unwrap_or_default(),
            verbose: invocation.count(FlagId::Verbose),
        })
    }
}

/// A command, ready to run with its frontend.
#[derive(Debug)]
pub enum Command {
    /// Printing help: the text to print.
    Help(String),
    /// `aw run`.
    Run(RunCommand),
    /// Bare `aw` with no manifest anywhere: setup, then `aw run`.
    FirstRun(FirstRunCommand),
    /// `aw init`.
    Init(InitCommand),
    /// `aw add`.
    Add(AddCommand),
    /// `aw check`.
    Check(CheckCommand),
    /// `aw ls`.
    Ls(LsCommand),
    /// `aw new`.
    New(NewCommand),
    /// `aw test`.
    Test(TestCommand),
    /// `aw inspect`.
    Inspect(InspectCommand),
    /// `aw update`.
    Update(UpdateCommand),
    /// `aw cache`.
    Cache(CacheCommand),
    /// `aw explain`.
    Explain(ExplainCommand),
}

/// Setup on first run, then the agent it set up.
#[derive(Debug)]
pub struct FirstRunCommand {
    init: InitCommand,
    run: RunCommandBuilder,
}

impl FirstRunCommand {
    /// Asks the setup questions, saves the manifest and runs it.
    pub async fn run_with_frontend<F: Ask + RunFrontend>(self, frontend: &mut F) -> Result<RunOutcome, AwError> {
        let initialised = self.init.run_with_frontend(frontend)?;
        let target = ManifestTarget {
            path: Some(initialised.path),
            ..ManifestTarget::default()
        };
        self.run.target(target).build()?.run_with_frontend(frontend).await
    }
}

impl Command {
    /// Builds the command `invocation` names in `env`. Ctrl-C presses the
    /// frontend feeds `interrupts` stop chat turns and runs.
    pub fn from_invocation(
        invocation: &Invocation,
        env: &ProcessEnv,
        interrupts: &Interrupts,
    ) -> Result<Self, AwError> {
        let catalogue = CommandCatalogue::get();
        if invocation.switch(FlagId::Help) {
            return Ok(Command::Help(if invocation.named {
                catalogue.command_help(invocation.command)
            } else {
                catalogue.help()
            }));
        }
        if let Some(spec) = catalogue.command(invocation.command)
            && let Some(missing) = spec
                .args
                .iter()
                .find(|arg| arg.required && invocation.arg(arg.id).is_none())
        {
            return Err(AwError::usage(format!("aw {} needs <{}>", spec.name, missing.name)));
        }
        let target = ManifestTarget::from_invocation(invocation, env);
        let json = invocation.switch(FlagId::Json);
        let arg = |id| invocation.arg(id).unwrap_or_default();
        let kind = invocation
            .text(FlagId::Kind)
            .map(|kind| {
                kind.parse::<HookKind>()
                    .map_err(|_| AwError::usage(format!("unknown hook kind `{kind}`")))
            })
            .transpose()?;
        let env = env.clone();
        Ok(match invocation.command {
            CommandId::Run => {
                let run = RunCommand::builder(env.clone())
                    .target(target.clone())
                    .prompt(invocation.text(FlagId::Prompt).map(str::to_string))
                    .interrupts(interrupts.clone());
                match run.clone().build() {
                    Err(AwError::Locate(aw_data::LocateError::NoManifest { .. })) if !invocation.named => {
                        Command::FirstRun(FirstRunCommand {
                            init: InitCommand::builder(env).first_run(true).build()?,
                            run,
                        })
                    }
                    built => Command::Run(built?),
                }
            }
            CommandId::Init => Command::Init(
                InitCommand::builder(env)
                    .name(invocation.text(FlagId::Global).map(str::to_string))
                    .build()?,
            ),
            CommandId::Add => Command::Add(
                AddCommand::builder(env, arg(ArgId::Source))
                    .target(ManifestTarget {
                        name: invocation.text(FlagId::To).map(str::to_string),
                        ..target
                    })
                    .kind(kind)
                    .name(invocation.text(FlagId::Name).map(str::to_string))
                    .grant_requested(invocation.switch(FlagId::Yes))
                    .build()?,
            ),
            CommandId::Check => Command::Check(CheckCommand::builder(env).target(target).json(json).build()?),
            CommandId::Ls => Command::Ls(LsCommand::new(env, json)),
            CommandId::New => {
                let kind = kind.ok_or_else(|| {
                    AwError::usage(format!("aw new needs --kind <KIND>, one of {}", NEW_KINDS.join(", ")))
                })?;
                Command::New(
                    NewCommand::builder(env, arg(ArgId::CrateName), kind)
                        .middleware(invocation.switch(FlagId::Middleware))
                        .build()?,
                )
            }
            CommandId::Test => Command::Test(
                TestCommand::builder(env.clone())
                    .dir(invocation.arg(ArgId::CrateDir))
                    .target(target)
                    .record(invocation.switch(FlagId::Record))
                    .build()?,
            ),
            CommandId::Inspect => Command::Inspect(InspectCommand::new(env, arg(ArgId::Component), json)),
            CommandId::Update => Command::Update(UpdateCommand::builder(env).target(target).build()?),
            CommandId::Cache => {
                let action = match arg(ArgId::CacheAction) {
                    "clean" => CacheAction::Clean,
                    _ => CacheAction::Prune,
                };
                Command::Cache(CacheCommand::new(env, action, &target.overrides)?)
            }
            CommandId::Explain => Command::Explain(ExplainCommand::new(arg(ArgId::Code))),
        })
    }
}

/// `value` as pretty JSON, with a final newline.
pub(crate) fn json(value: &impl serde::Serialize) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text
}
