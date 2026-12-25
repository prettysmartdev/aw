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
mod edits;
mod error;
mod explain;
mod fork;
mod frontend;
mod help;
mod init;
mod inspect;
mod jsonl;
mod ls;
mod models;
mod new;
mod prepare;
mod reload;
mod resume;
mod run;
mod settings;
mod structured;
mod style;
mod target;
mod terminal_state;
mod test;
mod trust;
mod update;
mod usage;

pub use add::{AddCommand, AddCommandBuilder, AddFrontend, Added};
pub use aw_data::{HookKind, LogLevel, ProcessEnv, is_hidden};
pub use aw_engine::{
    AskReason, Key, MAX_STDIO_LINE, NamedKey, StatusColor, StatusLine, StatusSpan, StdioError, StreamInfo,
    TerminalError, TerminalStream,
};
pub use cache::{CacheAction, CacheCommand, CacheCommandBuilder, CacheOutcome};
pub use catalogue::{
    ArgId, ArgSpec, CACHE_ACTIONS, COLOR_CHOICES, CommandCatalogue, CommandId, CommandSpec, EnvVarSpec, FlagId,
    FlagKind, FlagSpec, FlagValue, Invocation, MOST_USED,
};
pub use chat::{
    ChatTerminal, Console, ConsoleInfo, ConsoleSettings, DOUBLE_PRESS, HISTORY_SIZE, Interrupts, LineStart,
    ONBOARDING_SUGGESTION, SlashCommand, SlashCommands, Suggestion, TurnInput, TurnSink,
};
pub use check::{Approval, CheckCommand, CheckCommandBuilder, CheckFrontend, CheckReport, CheckedHook, UnsetVar};
pub use docs::{commands_markdown, errors_markdown};
pub use error::{AwError, ExitClass, Report, ReportLocation};
pub use explain::{ERRORS, ErrorDoc, ExplainCommand, ExplainCommandBuilder, error_doc};
pub use frontend::{Answer, Ask, Frontend, Notice, Question, Status, StatusKind};
pub use init::{DEFAULT_MANIFEST, InitCommand, InitCommandBuilder, InitFrontend, Initialised};
pub use inspect::{
    InspectCommand, InspectCommandBuilder, InspectFrontend, InspectedConfigKey, InspectedHook, InspectedSetting,
    InspectedTool, Inspection,
};
pub use jsonl::{error_line, notice_line, status_line};
pub use ls::{ListedManifest, ListedSession, LsCommand, LsCommandBuilder, LsFrontend, ManifestList, SessionList};
pub use new::{Created, NewCommand, NewCommandBuilder, SCAFFOLD_KINDS};
pub use reload::{ApprovalLine, ApprovalRequest, ReloadApproval};
pub use run::{RunCommand, RunCommandBuilder, RunFrontend, RunOutcome};
pub use settings::{ComponentFlag, component_flags};
pub use structured::{ComponentSource, Permission, SecretReference, SettingValue, SetupPreset};
pub use style::{ColorChoice, OutputStyle};
pub use target::ManifestTarget;
pub use terminal_state::{
    ProgramStatus, Progress, SessionEnd, StateMachine, TerminalReporter, TerminalSignal, TerminalState,
    TerminalSupport, TitleChange,
};
pub use test::{TestCommand, TestCommandBuilder, TestOutcome};
pub use trust::{TrustCommand, TrustCommandBuilder, TrustFrontend, TrustOutcome};
pub use update::{UpdateCommand, UpdateCommandBuilder, UpdateFrontend, UpdateOutcome};
pub use usage::UsageError;

/// Options every command takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GlobalOptions {
    /// `--color`.
    pub color: ColorChoice,
    /// How many times `-v` was given.
    pub verbose: u8,
}

impl GlobalOptions {
    /// The global options of `invocation`, each one that is invalid at its
    /// default, for showing the error that says so.
    pub fn lenient(invocation: &Invocation) -> Self {
        Self {
            color: invocation
                .text(FlagId::Color)
                .and_then(|color| color.parse().ok())
                .unwrap_or_default(),
            verbose: invocation.count(FlagId::Verbose),
        }
    }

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

/// Everything a frontend shows and asks for, whichever command runs: what
/// [`Command::run_with_frontend`] needs.
pub trait CommandFrontend:
    RunFrontend + InitFrontend + AddFrontend + CheckFrontend + LsFrontend + InspectFrontend + UpdateFrontend
{
}

impl<F> CommandFrontend for F where
    F: RunFrontend + InitFrontend + AddFrontend + CheckFrontend + LsFrontend + InspectFrontend + UpdateFrontend
{
}

/// Printing help or the version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpCommand {
    text: String,
}

impl HelpCommand {
    /// Help for `invocation`'s command when it was named, else for aw.
    pub fn help(invocation: &Invocation) -> Self {
        Self::help_with(invocation, &[])
    }

    /// Help for `invocation`'s command when it was named, else for aw,
    /// with the flags the selected manifest's hooks add to `aw run`.
    pub fn help_with(invocation: &Invocation, flags: &[ComponentFlag]) -> Self {
        let catalogue = CommandCatalogue::get();
        let mut text = if invocation.named {
            catalogue.command_help(invocation.command)
        } else {
            catalogue.help()
        };
        if invocation.command == CommandId::Run && !flags.is_empty() {
            text.push_str(&help::component_flag_table(flags));
        }
        Self { text }
    }

    /// aw's version.
    pub fn version() -> Self {
        Self {
            text: CommandCatalogue::get().version_text(),
        }
    }

    /// The text it prints.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Prints the text.
    pub fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<(), AwError> {
        frontend.print(&self.text);
        Ok(())
    }
}

/// A command, ready to run with its frontend.
#[derive(Debug)]
pub enum Command {
    /// Printing help or the version.
    Help(HelpCommand),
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
    /// `aw trust`.
    Trust(TrustCommand),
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
    /// Setup with `init`, then `run` on the manifest it saves. The chat that
    /// follows suggests its first message, [`ONBOARDING_SUGGESTION`], to
    /// show that the agent can change itself; later runs suggest nothing. A
    /// message `run` starts with is sent instead of anything being suggested.
    pub fn new(init: InitCommand, run: RunCommandBuilder) -> Self {
        Self {
            init,
            run: run.suggestion(Some(ONBOARDING_SUGGESTION.to_string())),
        }
    }

    /// Asks the setup questions, saves the manifest and runs it.
    pub async fn run_with_frontend<F: InitFrontend + RunFrontend>(
        self,
        frontend: &mut F,
    ) -> Result<RunOutcome, AwError> {
        let initialised = self.init.run_with_frontend(frontend).await?;
        self.run
            .set_up_at(initialised.path)
            .build()?
            .run_with_frontend(frontend)
            .await
    }
}

impl Command {
    /// Builds the command `invocation` names in `env`: checks its values
    /// against the catalogue, then builds the command, which checks the
    /// rest. Ctrl-C presses the frontend feeds `interrupts` stop chat turns
    /// and runs.
    pub fn from_invocation(
        invocation: &Invocation,
        env: &ProcessEnv,
        interrupts: &Interrupts,
    ) -> Result<Self, AwError> {
        if invocation.switch(FlagId::Help) {
            // The manifest's flags are extra help: a manifest that cannot be
            // read now shows its error when it runs.
            let flags = component_flags(invocation, env).unwrap_or_default();
            return Ok(Command::Help(HelpCommand::help_with(invocation, &flags)));
        }
        if invocation.switch(FlagId::Version) {
            return Ok(Command::Help(HelpCommand::version()));
        }
        usage::check(invocation)?;
        let target = ManifestTarget::from_invocation(invocation, env)?;
        let json = invocation.switch(FlagId::Json);
        let arg = |id| invocation.arg(id).unwrap_or_default();
        let kind = invocation.text(FlagId::Kind).map(str::parse::<HookKind>).transpose();
        // `--kind` was checked against the kinds above.
        let kind = kind.ok().flatten();
        let env = env.clone();
        Ok(match invocation.command {
            CommandId::Run => {
                let run = RunCommand::builder(env.clone())
                    .target(target.clone())
                    .prompt(invocation.text(FlagId::Prompt).map(str::to_string))
                    .message(invocation.text(FlagId::Message).map(str::to_string))
                    .stdio(invocation.switch(FlagId::Stdio))
                    .resume(invocation.text(FlagId::Resume).map(str::to_string))
                    .fork(invocation.switch(FlagId::Fork))
                    .flags(invocation.settings.clone())
                    .interrupts(interrupts.clone());
                match run.clone().build() {
                    // Stdio mode never asks: without a manifest it fails.
                    Err(AwError::Locate(aw_data::LocateError::NoManifest { .. }))
                        if !invocation.named && !invocation.switch(FlagId::Stdio) =>
                    {
                        Command::FirstRun(FirstRunCommand::new(
                            InitCommand::builder(env)
                                .first_run(true)
                                .overrides(target.overrides)
                                .build()?,
                            run,
                        ))
                    }
                    built => Command::Run(built?),
                }
            }
            CommandId::Init => Command::Init(
                InitCommand::builder(env)
                    .name(invocation.text(FlagId::Global).map(str::to_string))
                    .model(invocation.text(FlagId::Model).map(str::to_string))
                    .overrides(target.overrides)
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
            CommandId::Ls => Command::Ls(
                LsCommand::builder(env)
                    .target(target)
                    .sessions(invocation.switch(FlagId::Sessions))
                    .json(json)
                    .build()?,
            ),
            CommandId::New => {
                let kind = kind.ok_or(UsageError::MissingKind {
                    choices: &HookKind::NAMES,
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
            CommandId::Inspect => Command::Inspect(
                InspectCommand::builder(env, arg(ArgId::Component))
                    .target(target)
                    .json(json)
                    .build()?,
            ),
            CommandId::Update => Command::Update(UpdateCommand::builder(env).target(target).build()?),
            CommandId::Trust => Command::Trust(
                TrustCommand::builder(env)
                    .target(target)
                    .forget(invocation.switch(FlagId::Forget))
                    .yes(invocation.switch(FlagId::Yes))
                    .build()?,
            ),
            CommandId::Cache => Command::Cache(
                CacheCommand::builder(env, arg(ArgId::CacheAction).parse()?)
                    .target(target)
                    .build()?,
            ),
            CommandId::Explain => Command::Explain(ExplainCommand::builder(arg(ArgId::Code)).build()?),
        })
    }

    /// Runs the command with `frontend`, dropping what it returns: the one
    /// call a frontend makes once it has a command.
    pub async fn run_with_frontend<F: CommandFrontend>(self, frontend: &mut F) -> Result<(), AwError> {
        if let Some(status) = self.dev_status() {
            frontend.status(status);
        }
        match self {
            Command::Help(command) => command.run_with_frontend(frontend),
            Command::Run(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::FirstRun(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Init(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Add(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Check(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Ls(command) => command.run_with_frontend(frontend).map(drop),
            Command::New(command) => command.run_with_frontend(frontend).map(drop),
            Command::Test(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Inspect(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Update(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Trust(command) => command.run_with_frontend(frontend).await.map(drop),
            Command::Cache(command) => command.run_with_frontend(frontend).map(drop),
            Command::Explain(command) => command.run_with_frontend(frontend).map(drop),
        }
    }
}

impl Command {
    /// In a dev build, the line that names the manifest the command uses,
    /// `aw dev: <path>`, so a dev build is never mistaken for a release.
    /// None in a release build and for commands that use no manifest.
    pub fn dev_status(&self) -> Option<Status> {
        let (env, path) = match self {
            Command::Run(command) => command.manifest_in(),
            Command::FirstRun(command) => command.init.manifest_in(),
            Command::Init(command) => command.manifest_in(),
            Command::Add(command) => command.manifest_in(),
            Command::Check(command) => command.manifest_in(),
            Command::Update(command) => command.manifest_in(),
            Command::Trust(command) => command.manifest_in(),
            Command::Help(_)
            | Command::Ls(_)
            | Command::New(_)
            | Command::Test(_)
            | Command::Inspect(_)
            | Command::Cache(_)
            | Command::Explain(_) => return None,
        };
        env.dev_build().then(|| Status {
            kind: StatusKind::Info,
            subject: None,
            text: format!("aw dev: {}", path.display()),
            detail: None,
        })
    }
}

/// `value` as pretty JSON, with a final newline.
pub(crate) fn json(value: &impl serde::Serialize) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dev_build_names_its_manifest_and_sets_up_dev_toml() {
        let home = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new(home.path()).with_var("AW_HOME", home.path().to_string_lossy().into_owned());
        let release = Command::Init(InitCommand::builder(env.clone()).build().unwrap());
        assert_eq!(release.dev_status(), None);

        let dev = Command::Init(InitCommand::builder(env.with_dev_build(true)).build().unwrap());
        let status = dev.dev_status().unwrap();
        let path = home.path().join("manifests").join("dev.toml");
        assert_eq!(status.kind, StatusKind::Info);
        assert_eq!(status.text, format!("aw dev: {}", path.display()));

        let explain = Command::Explain(ExplainCommand::builder("AW0120").build().unwrap());
        assert_eq!(explain.dev_status(), None, "commands without a manifest say nothing");
    }

    /// A working directory with `aw.toml` (`fs`, the grants of its one
    /// hook), and `api` beside it.
    fn project(fs: &str) -> (tempfile::TempDir, ProcessEnv) {
        let dir = tempfile::tempdir().unwrap();
        for name in ["work", "api"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let work = dir.path().join("work");
        std::fs::write(
            work.join("aw.toml"),
            format!(
                "[aw]\nmanifest = 1\ndefaults = false\n[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"x.wasm\"\npermissions.fs = [{fs}]\n"
            ),
        )
        .unwrap();
        let env = ProcessEnv::new(work).with_var("AW_HOME", dir.path().join("home").to_string_lossy());
        (dir, env)
    }

    fn add_dir(invocation: Invocation, dirs: &[&str]) -> Invocation {
        let dirs = dirs.iter().map(ToString::to_string).collect();
        invocation.with_flag(FlagId::AddDir, FlagValue::Texts(dirs))
    }

    #[test]
    fn add_dir_needs_a_hook_that_takes_it() {
        let (_dir, env) = project(r#"{ host = "{cwd}", mode = "rw" }"#);
        let build = |invocation: Invocation| Command::from_invocation(&invocation, &env, &Interrupts::default());
        let text = |text: &str| FlagValue::Text(text.to_string());
        for run in [
            Invocation::bare(),
            Invocation::new(CommandId::Run),
            Invocation::bare().with_flag(FlagId::Prompt, text("hi")),
            Invocation::bare().with_flag(FlagId::Message, text("hi")),
            Invocation::bare().with_flag(FlagId::Stdio, FlagValue::On),
        ] {
            assert!(build(run.clone()).is_ok(), "without the flag it runs");
            let error = build(add_dir(run, &["../api"])).unwrap_err();
            assert_eq!(error.code(), "AW0162");
            assert_eq!(error.exit_class().code(), 2);
            assert_eq!(
                error.to_string(),
                format!("no hook of {} takes --add-dir", env.cwd().join("aw.toml").display())
            );
        }
        // Told before anything else: the directory itself is wrong.
        let error = build(add_dir(Invocation::bare(), &["../nope"])).unwrap_err();
        assert_eq!((error.code(), error.exit_class().code()), ("AW0404", 4));
        assert!(error.to_string().starts_with("--add-dir ../nope "), "{error}");
        assert!(error.location().is_none());
    }

    #[test]
    fn add_dir_gives_the_run_its_directories() {
        let (dir, env) = project(r#"{ host = "{cwd}", mode = "ro" }, { host = "{add-dir}", mode = "rw" }"#);
        let invocation = add_dir(Invocation::bare(), &["../api", ".", "../api"]);
        let command = Command::from_invocation(&invocation, &env, &Interrupts::default()).unwrap();
        let Command::Run(run) = command else {
            panic!("not a run")
        };
        let root = dir.path().canonicalize().unwrap();
        let fs: Vec<_> = run.manifest().hooks()[0]
            .grants
            .fs
            .iter()
            .map(|preopen| (preopen.host.clone(), preopen.mode.to_string()))
            .collect();
        assert_eq!(
            fs,
            [
                (root.join("work"), "ro".to_string()),
                (root.join("api"), "rw".to_string())
            ],
            "--add-dir . leaves a read-only {{cwd}} read-only"
        );
    }

    #[test]
    fn the_first_run_keeps_the_directories_for_the_manifest_it_sets_up() {
        let (_dir, env) = project("");
        std::fs::remove_file(env.cwd().join("aw.toml")).unwrap();
        let invocation = add_dir(Invocation::bare(), &["../api"]);
        let command = Command::from_invocation(&invocation, &env, &Interrupts::default()).unwrap();
        let Command::FirstRun(first) = command else {
            panic!("not a first run")
        };
        // What setup writes after a no to the question about files.
        let path = env.cwd().join("set-up.toml");
        std::fs::write(&path, "[aw]\nmanifest = 1\n").unwrap();
        let error = first.run.set_up_at(path).build().unwrap_err();
        assert_eq!(error.code(), "AW0162", "the flag is not forgotten");
        // A wrong directory is told before the questions.
        let invocation = add_dir(Invocation::bare(), &["../nope"]);
        let error = Command::from_invocation(&invocation, &env, &Interrupts::default()).unwrap_err();
        assert_eq!(error.code(), "AW0404");
    }

    #[test]
    fn only_the_run_after_first_time_setup_suggests_a_first_message() {
        let home = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new(home.path()).with_var("AW_HOME", home.path().to_string_lossy().into_owned());
        let init = InitCommand::builder(env.clone()).first_run(true).build().unwrap();
        let first = FirstRunCommand::new(init, RunCommand::builder(env.clone()));
        assert_eq!(first.run.suggested(), Some(ONBOARDING_SUGGESTION));
        assert_eq!(
            RunCommand::builder(env).suggested(),
            None,
            "a later run suggests nothing"
        );
    }
}
