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

mod catalogue;
mod chat;
mod check;
mod error;
mod frontend;
mod prepare;
mod run;
mod style;
mod target;
mod update;

pub use aw_data::{LogLevel, ProcessEnv};
pub use aw_engine::{Key, StreamInfo, TerminalError, TerminalStream};
pub use catalogue::{
    ArgId, ArgSpec, COLOR_CHOICES, CommandCatalogue, CommandId, CommandSpec, FlagId, FlagKind, FlagSpec, FlagValue,
    Invocation,
};
pub use chat::{ChatTerminal, Console, ConsoleInfo, DOUBLE_PRESS, Interrupts, SLASH_COMMANDS};
pub use check::{CheckCommand, CheckCommandBuilder, CheckFrontend, CheckReport, CheckedHook};
pub use error::{AwError, ERROR_CODES, ExitClass, Report, ReportLocation};
pub use frontend::{Frontend, Notice, Status, StatusKind};
pub use run::{RunCommand, RunCommandBuilder, RunFrontend, RunOutcome};
pub use style::{ColorChoice, OutputStyle};
pub use target::ManifestTarget;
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
    /// `aw run`.
    Run(RunCommand),
    /// `aw check`.
    Check(CheckCommand),
    /// `aw update`.
    Update(UpdateCommand),
}

impl Command {
    /// Builds the command `invocation` names in `env`. Ctrl-C presses the
    /// frontend feeds `interrupts` stop chat turns and runs.
    pub fn from_invocation(
        invocation: &Invocation,
        env: &ProcessEnv,
        interrupts: &Interrupts,
    ) -> Result<Self, AwError> {
        let target = ManifestTarget::from_invocation(invocation, env);
        let env = env.clone();
        Ok(match invocation.command {
            CommandId::Run => Command::Run(
                RunCommand::builder(env)
                    .target(target)
                    .prompt(invocation.text(FlagId::Prompt).map(str::to_string))
                    .interrupts(interrupts.clone())
                    .build()?,
            ),
            CommandId::Check => Command::Check(CheckCommand::builder(env).target(target).build()?),
            CommandId::Update => Command::Update(UpdateCommand::builder(env).target(target).build()?),
        })
    }
}
