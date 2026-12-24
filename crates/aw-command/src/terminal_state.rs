//! What aw tells the terminal it runs in about the session: working,
//! waiting for the user, finished, idle, error and done, as OSC 9;4
//! progress, a window title and an OSC 7501 program status
//! (`aspec/uxui/cli.md`, Terminal state).
//!
//! The engine reports the session's [`Activity`]; this module decides the
//! state it means, whether the terminal is told at all, and what it is
//! told. The frontend only turns a [`TerminalSignal`] into bytes.

use aw_data::{OscMode, ProcessEnv, ProgramStatusMode, TerminalSettings, TitleTemplate, vars};
use std::cell::RefCell;
use std::rc::Rc;

use aw_engine::{Activity, AskReason};

use crate::error::AwError;
use crate::run::RunFrontend;

/// What the session is doing, as the terminal is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalState {
    /// A turn runs.
    Working,
    /// A question, an approval or a picker waits for the user, for this
    /// reason.
    Waiting(AskReason),
    /// aw waits for the next message, with nothing queued, and no turn has
    /// run yet or Ctrl-C stopped the last one. A turn that starts straight
    /// from the queue goes from working to working.
    Idle,
    /// The last turn finished; until the next one starts.
    Finished,
    /// The last turn failed; until the next one starts.
    Error,
    /// The session ended.
    Done(SessionEnd),
}

impl TerminalState {
    /// The state as progress and the title show it: they do not tell a
    /// finished turn from an idle chat, one question from another, or how
    /// the session ended.
    fn shown(self) -> Shown {
        match self {
            Self::Working => Shown::Working,
            Self::Waiting(_) => Shown::Waiting,
            Self::Idle | Self::Finished => Shown::Idle,
            Self::Error => Shown::Error,
            Self::Done(_) => Shown::Done,
        }
    }

    /// The state as OSC 7501 reports it.
    fn program_status(self) -> ProgramStatus {
        match self {
            Self::Working => ProgramStatus::Working,
            Self::Waiting(reason) => ProgramStatus::Blocked(reason),
            Self::Idle => ProgramStatus::Idle,
            Self::Finished => ProgramStatus::Done,
            Self::Error => ProgramStatus::Error,
            Self::Done(end) => end.program_status(),
        }
    }
}

/// How a session, or aw itself, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// As the user asked, Ctrl-C twice included.
    Clean,
    /// With an error, or a panic.
    Failed,
}

impl SessionEnd {
    /// How a command that returned `result` ended.
    pub fn of<T>(result: &Result<T, AwError>) -> Self {
        match result {
            Ok(_) | Err(AwError::Interrupted) => Self::Clean,
            Err(_) => Self::Failed,
        }
    }

    /// The last status the terminal is told.
    pub fn program_status(self) -> ProgramStatus {
        match self {
            Self::Clean => ProgramStatus::Clear,
            Self::Failed => ProgramStatus::Error,
        }
    }
}

/// What progress and the title show of a [`TerminalState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Working,
    Waiting,
    Idle,
    Error,
    Done,
}

impl Shown {
    /// The `{state}` of the title; empty when idle.
    fn label(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Waiting => "needs you",
            Self::Error => "error",
            Self::Idle | Self::Done => "",
        }
    }

    fn progress(self) -> Progress {
        match self {
            Self::Working => Progress::Busy,
            Self::Waiting => Progress::Paused,
            Self::Error => Progress::Error,
            Self::Idle | Self::Done => Progress::Clear,
        }
    }
}

/// Follows the session's activity, and says when its state changes.
#[derive(Debug, Clone, Default)]
pub struct StateMachine {
    state: Option<TerminalState>,
    /// The state a question interrupted, to go back to when it is answered.
    before: Option<TerminalState>,
    /// Whether Ctrl-C stopped the running turn.
    stopped: bool,
}

impl StateMachine {
    /// The state now, if any was reported.
    pub fn state(&self) -> Option<TerminalState> {
        self.state
    }

    /// The state `activity` leads to, when it changes.
    pub fn on(&mut self, activity: Activity) -> Option<TerminalState> {
        let next = match activity {
            Activity::TurnStarted => {
                self.stopped = false;
                TerminalState::Working
            }
            Activity::TurnFailed => TerminalState::Error,
            Activity::TurnEnded | Activity::Reading => match self.state {
                // A finished or failed turn shows until the next one
                // starts.
                Some(TerminalState::Finished | TerminalState::Error) => return None,
                // The chat reads again only once the turn is over, whether
                // or not its end was reported.
                Some(TerminalState::Working) if !self.stopped => TerminalState::Finished,
                _ => TerminalState::Idle,
            },
            Activity::Asking(reason) => return self.asking(reason),
            Activity::Answered => return self.answered(),
            _ => return None,
        };
        self.before = None;
        self.set(next)
    }

    /// Ctrl-C stopped the running turn: once it is over the chat is idle,
    /// not finished.
    pub fn stopped(&mut self) {
        self.stopped = true;
    }

    /// The user is asked something for `reason`; the state it leads to.
    pub fn asking(&mut self, reason: AskReason) -> Option<TerminalState> {
        if !matches!(self.state, Some(TerminalState::Waiting(_))) {
            self.before = self.state;
        }
        self.set(TerminalState::Waiting(reason))
    }

    /// The user answered; back to what the question interrupted.
    pub fn answered(&mut self) -> Option<TerminalState> {
        if !matches!(self.state, Some(TerminalState::Waiting(_))) {
            return None;
        }
        let back = self.before.take().unwrap_or(TerminalState::Idle);
        self.set(back)
    }

    /// The session ended, as `end` says.
    pub fn done(&mut self, end: SessionEnd) -> Option<TerminalState> {
        self.before = None;
        self.set(TerminalState::Done(end))
    }

    fn set(&mut self, state: TerminalState) -> Option<TerminalState> {
        (self.state.replace(state) != Some(state)).then_some(state)
    }
}

/// The program status, as OSC 7501 reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatus {
    /// `state=working`.
    Working,
    /// `state=blocked`, on a permission or a question.
    Blocked(AskReason),
    /// `state=idle`.
    Idle,
    /// `state=done`: work is finished, and the user has yet to look.
    Done,
    /// `state=error`.
    Error,
    /// `state=clear`: aw has no status any more.
    Clear,
}

/// The OSC 9;4 progress state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// No progress shown (`9;4;0`).
    Clear,
    /// Busy, of unknown length (`9;4;3`).
    Busy,
    /// Paused: waiting for the user (`9;4;4`).
    Paused,
    /// Failed (`9;4;2`).
    Error,
}

/// A change to the window title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleChange {
    /// Save the title the terminal shows (`CSI 22;0t`).
    Push,
    /// Show this title (OSC 2): plain text, no control characters.
    Set(String),
    /// Restore the saved title (`CSI 23;0t`).
    Pop,
}

/// What to tell the terminal for one change of state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSignal {
    /// The state it reports.
    pub state: TerminalState,
    /// The progress to show, when the terminal shows it.
    pub progress: Option<Progress>,
    /// Title changes, in order.
    pub title: Vec<TitleChange>,
    /// The program status to report, when it changed and the terminal is
    /// told it.
    pub program: Option<ProgramStatus>,
}

/// What a terminal recognised from its environment supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalSupport {
    /// OSC 9;4 progress.
    pub progress: bool,
    /// Saving and restoring the title (`CSI 22;0t`, `CSI 23;0t`), which aw
    /// needs before it sets one.
    pub title_stack: bool,
}

impl TerminalSupport {
    /// What the terminal `env` describes supports, from its variables
    /// alone: aw sends no query. `None` for a terminal it does not know.
    pub fn detect(env: &ProcessEnv) -> Option<Self> {
        let full = Self {
            progress: true,
            title_stack: true,
        };
        let term = env.var(vars::TERM).unwrap_or_default();
        if env.var(vars::WT_SESSION).is_some_and(|v| !v.is_empty()) {
            return Some(full);
        }
        if matches!(term, "xterm-kitty" | "xterm-ghostty") || env.var(vars::KITTY_WINDOW_ID).is_some() {
            return Some(full);
        }
        match env.var(vars::TERM_PROGRAM).unwrap_or_default() {
            "ghostty" | "WezTerm" => return Some(full),
            "vscode" => {
                return Some(Self {
                    progress: true,
                    title_stack: false,
                });
            }
            "iTerm.app" => {
                let features = env.var(vars::TERM_FEATURES).unwrap_or_default();
                return Some(Self {
                    progress: features.contains('P'),
                    title_stack: true,
                });
            }
            _ => {}
        }
        if env
            .var(vars::VTE_VERSION)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .is_some_and(|version| version >= 5000)
        {
            return Some(full);
        }
        None
    }
}

/// Says what to tell the terminal of the session's states, as
/// `[aw.terminal]`, `AW_PROGRAM_STATUS` and the terminal allow.
#[derive(Debug, Clone)]
pub struct TerminalReporter {
    support: TerminalSupport,
    title: Option<TitleTemplate>,
    manifest: String,
    /// What progress and the title show now, if they were told anything.
    shown: Option<Shown>,
    pushed: bool,
    /// Whether the terminal is told the program status.
    program: bool,
    /// The program status last told, if any was.
    told: Option<ProgramStatus>,
}

impl TerminalReporter {
    /// The reporter for a session, or none when the terminal is not told:
    /// `osc = "off"`, no chat, stderr not a terminal or `TERM=dumb`; or
    /// when there is nothing to tell it: no program status, as
    /// `program_status` (what `AW_PROGRAM_STATUS` says) or else the
    /// settings turn it off, and no progress or title, as for `auto` in a
    /// terminal aw does not recognise.
    pub fn decide(
        settings: &TerminalSettings,
        program_status: Option<ProgramStatusMode>,
        env: &ProcessEnv,
        chat: bool,
        stderr_terminal: bool,
        manifest: &str,
    ) -> Option<Self> {
        if !chat || !stderr_terminal || env.var(vars::TERM) == Some("dumb") {
            return None;
        }
        let support = match settings.osc {
            OscMode::Off => return None,
            OscMode::Auto => TerminalSupport::detect(env).unwrap_or_default(),
            OscMode::On => TerminalSupport::detect(env).unwrap_or(TerminalSupport {
                progress: true,
                title_stack: false,
            }),
        };
        // Not only to terminals aw recognises: one that does not know the
        // sequence ignores it.
        let program = program_status.unwrap_or(settings.program_status) == ProgramStatusMode::On;
        if !support.progress && !support.title_stack && !program {
            return None;
        }
        Some(Self {
            support,
            title: (support.title_stack && !settings.title.is_empty()).then(|| settings.title.clone()),
            manifest: manifest.to_string(),
            shown: None,
            pushed: false,
            program,
            told: None,
        })
    }

    /// What to tell the terminal now that the session is in `state`, if
    /// that differs from what it was told last.
    pub fn report(&mut self, state: TerminalState) -> Option<TerminalSignal> {
        let program = self.program_change(state);
        let shown = state.shown();
        let mut progress = None;
        let mut title = Vec::new();
        if self.shown.replace(shown) != Some(shown) {
            progress = self.support.progress.then(|| shown.progress());
            title = self.title_changes(shown);
        }
        (progress.is_some() || !title.is_empty() || program.is_some()).then_some(TerminalSignal {
            state,
            progress,
            title,
            program,
        })
    }

    fn program_change(&mut self, state: TerminalState) -> Option<ProgramStatus> {
        if !self.program {
            return None;
        }
        // A session that ends before it reported anything leaves nothing
        // to take back.
        if matches!(state, TerminalState::Done(_)) && self.told.is_none() {
            return None;
        }
        let status = state.program_status();
        (self.told.replace(status) != Some(status)).then_some(status)
    }

    fn title_changes(&mut self, shown: Shown) -> Vec<TitleChange> {
        let mut changes = Vec::new();
        if let Some(template) = &self.title {
            if shown == Shown::Done {
                if std::mem::take(&mut self.pushed) {
                    changes.push(TitleChange::Pop);
                }
            } else {
                if !std::mem::replace(&mut self.pushed, true) {
                    changes.push(TitleChange::Push);
                }
                changes.push(TitleChange::Set(template.render(shown.label(), &self.manifest)));
            }
        }
        changes
    }
}

/// The states of a running session, shared by what reports them: the
/// session's events, and the reload approvals aw itself asks.
pub(crate) type SharedStates = Rc<RefCell<TerminalStates>>;

/// A session's [`StateMachine`] and, if the terminal is told, its
/// [`TerminalReporter`], with what that was decided from, so a reload can
/// decide again.
#[derive(Debug, Default)]
pub(crate) struct TerminalStates {
    machine: StateMachine,
    reporter: Option<TerminalReporter>,
    settings: TerminalSettings,
    /// What `AW_PROGRAM_STATUS` says, if it is set.
    program_status: Option<ProgramStatusMode>,
    env: ProcessEnv,
    chat: bool,
    stderr_terminal: bool,
}

impl TerminalStates {
    /// The states of a session run with `settings` in `env`, where
    /// `AW_PROGRAM_STATUS` says `program_status`.
    pub(crate) fn new(
        settings: &TerminalSettings,
        program_status: Option<ProgramStatusMode>,
        env: &ProcessEnv,
        chat: bool,
        stderr_terminal: bool,
        manifest: &str,
    ) -> SharedStates {
        Rc::new(RefCell::new(Self {
            machine: StateMachine::default(),
            reporter: TerminalReporter::decide(settings, program_status, env, chat, stderr_terminal, manifest),
            settings: settings.clone(),
            program_status,
            env: env.clone(),
            chat,
            stderr_terminal,
        }))
    }

    /// Reports `activity`, of a turn the user stopped with Ctrl-C if
    /// `stopped`.
    pub(crate) fn on(&mut self, activity: Activity, stopped: bool, frontend: &mut dyn RunFrontend) {
        if stopped {
            self.machine.stopped();
        }
        let state = self.machine.on(activity);
        self.report(state, frontend);
    }

    /// aw itself asks the user something.
    pub(crate) fn asking(&mut self, frontend: &mut dyn RunFrontend) {
        let state = self.machine.asking(AskReason::Question);
        self.report(state, frontend);
    }

    /// The user answered what aw asked.
    pub(crate) fn answered(&mut self, frontend: &mut dyn RunFrontend) {
        let state = self.machine.answered();
        self.report(state, frontend);
    }

    /// The session ended, as `end` says.
    pub(crate) fn done(&mut self, end: SessionEnd, frontend: &mut dyn RunFrontend) {
        let state = self.machine.done(end);
        self.report(state, frontend);
    }

    /// The manifest was reloaded with `settings`: when they changed, the
    /// terminal is reset and told again as they say, from the state it was
    /// in. A program status that goes on being told stays as it is.
    pub(crate) fn reconfigure(&mut self, settings: &TerminalSettings, manifest: &str, frontend: &mut dyn RunFrontend) {
        if *settings == self.settings {
            return;
        }
        self.settings = settings.clone();
        let mut next = TerminalReporter::decide(
            settings,
            self.program_status,
            &self.env,
            self.chat,
            self.stderr_terminal,
            manifest,
        );
        if let Some(before) = &mut self.reporter {
            if let Some(next) = next.as_mut().filter(|next| next.program) {
                next.told = before.told.take();
            }
            send(before.report(TerminalState::Done(SessionEnd::Clean)), frontend);
        }
        self.reporter = next;
        self.report(self.machine.state(), frontend);
    }

    /// Tells the terminal of `state`, if there is one to tell.
    fn report(&mut self, state: Option<TerminalState>, frontend: &mut dyn RunFrontend) {
        let signal = self
            .reporter
            .as_mut()
            .zip(state)
            .and_then(|(reporter, state)| reporter.report(state));
        send(signal, frontend);
    }
}

fn send(signal: Option<TerminalSignal>, frontend: &mut dyn RunFrontend) {
    if let Some(signal) = signal {
        frontend.terminal_state(&signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Activity::*;

    fn states(activities: &[Activity]) -> Vec<TerminalState> {
        let mut machine = StateMachine::default();
        activities.iter().filter_map(|a| machine.on(*a)).collect()
    }

    #[test]
    fn a_turn_works_then_is_finished_until_the_next() {
        use TerminalState::*;
        assert_eq!(
            states(&[Reading, TurnStarted, TurnEnded, Reading, Reading]),
            [Idle, Working, Finished]
        );
    }

    #[test]
    fn a_turn_that_reads_again_without_an_end_is_over() {
        use TerminalState::*;
        assert_eq!(states(&[TurnStarted, Reading]), [Working, Finished]);
        assert_eq!(states(&[TurnStarted, TurnStarted]), [Working]);
    }

    #[test]
    fn a_question_waits_for_its_reason_and_goes_back() {
        use AskReason::*;
        use TerminalState::*;
        for reason in [Permission, Question] {
            assert_eq!(
                states(&[Reading, TurnStarted, Asking(reason), Answered, TurnEnded]),
                [Idle, Working, Waiting(reason), Working, Finished]
            );
            // Asked between turns, such as a picker or a reload.
            assert_eq!(
                states(&[TurnStarted, TurnEnded, Asking(reason), Answered, Reading]),
                [Working, Finished, Waiting(reason), Finished]
            );
            assert_eq!(
                states(&[Reading, Asking(reason), Answered]),
                [Idle, Waiting(reason), Idle]
            );
        }
        assert_eq!(
            states(&[TurnStarted, Asking(Permission), Asking(Question), Answered]),
            [Working, Waiting(Permission), Waiting(Question), Working]
        );
        let mut machine = StateMachine::default();
        assert_eq!(machine.answered(), None, "an answer without a question changes nothing");
    }

    #[test]
    fn a_stopped_turn_is_idle_and_the_next_one_can_finish() {
        let mut machine = StateMachine::default();
        machine.on(TurnStarted);
        machine.stopped();
        assert_eq!(machine.on(TurnEnded), Some(TerminalState::Idle));
        assert_eq!(machine.on(Reading), None);
        machine.on(TurnStarted);
        assert_eq!(machine.on(TurnEnded), Some(TerminalState::Finished));
        // A press once the turn has finished stops nothing.
        machine.stopped();
        assert_eq!(machine.on(Reading), None);
    }

    #[test]
    fn an_error_holds_until_the_next_turn() {
        use TerminalState::*;
        assert_eq!(
            states(&[TurnStarted, TurnFailed, TurnEnded, Reading, TurnStarted]),
            [Working, Error, Working]
        );
    }

    #[test]
    fn done_comes_once() {
        let mut machine = StateMachine::default();
        machine.on(TurnStarted);
        let done = TerminalState::Done(SessionEnd::Clean);
        assert_eq!(machine.done(SessionEnd::Clean), Some(done));
        assert_eq!(machine.done(SessionEnd::Clean), None);
    }

    fn env(vars: &[(&str, &str)]) -> ProcessEnv {
        vars.iter()
            .fold(ProcessEnv::default(), |env, (name, value)| env.with_var(*name, *value))
    }

    #[test]
    fn terminals_are_recognised_from_their_variables() {
        let full = TerminalSupport {
            progress: true,
            title_stack: true,
        };
        for vars in [
            &[("WT_SESSION", "1")][..],
            &[("TERM", "xterm-kitty")],
            &[("KITTY_WINDOW_ID", "1")],
            &[("TERM", "xterm-ghostty")],
            &[("TERM_PROGRAM", "ghostty")],
            &[("TERM_PROGRAM", "WezTerm")],
            &[("VTE_VERSION", "7600")],
            &[
                ("TERM_PROGRAM", "iTerm.app"),
                ("TERM_FEATURES", "T3LrMSc7UUw9Ts3BFGsSyHNoSxF0P"),
            ],
        ] {
            assert_eq!(TerminalSupport::detect(&env(vars)), Some(full), "{vars:?}");
        }
        assert_eq!(
            TerminalSupport::detect(&env(&[("TERM_PROGRAM", "vscode")])),
            Some(TerminalSupport {
                progress: true,
                title_stack: false
            })
        );
        assert_eq!(
            TerminalSupport::detect(&env(&[("TERM_PROGRAM", "iTerm.app")])),
            Some(TerminalSupport {
                progress: false,
                title_stack: true
            })
        );
        assert_eq!(TerminalSupport::detect(&env(&[("VTE_VERSION", "4800")])), None);
        assert_eq!(TerminalSupport::detect(&env(&[("TERM", "xterm-256color")])), None);
    }

    #[test]
    fn ctrl_c_is_a_clean_end_and_an_error_is_not() {
        assert_eq!(SessionEnd::of(&Ok(())), SessionEnd::Clean);
        assert_eq!(SessionEnd::of::<()>(&Err(AwError::Interrupted)), SessionEnd::Clean);
        let error = AwError::FirstRunNeedsTerminal;
        assert_eq!(SessionEnd::of::<()>(&Err(error)), SessionEnd::Failed);
    }

    /// Settings without OSC 7501, to look at progress and the title alone.
    fn settings(osc: OscMode) -> TerminalSettings {
        TerminalSettings {
            osc,
            program_status: ProgramStatusMode::Off,
            ..TerminalSettings::default()
        }
    }

    /// The reporter of a chat on a terminal.
    fn reporter(settings: &TerminalSettings, vars: &[(&str, &str)]) -> Option<TerminalReporter> {
        TerminalReporter::decide(settings, None, &env(vars), true, true, "proj")
    }

    #[test]
    fn the_terminal_is_told_only_in_a_chat_on_a_terminal() {
        let wt = env(&[("WT_SESSION", "1")]);
        let decide =
            |osc, env: &ProcessEnv, chat, tty| TerminalReporter::decide(&settings(osc), None, env, chat, tty, "m");
        assert!(decide(OscMode::Auto, &wt, true, true).is_some());
        assert!(decide(OscMode::Auto, &wt, false, true).is_none(), "no chat");
        assert!(decide(OscMode::Auto, &wt, true, false).is_none(), "stderr piped");
        assert!(decide(OscMode::Off, &wt, true, true).is_none());
        let unknown = env(&[("TERM", "xterm")]);
        assert!(decide(OscMode::Auto, &unknown, true, true).is_none());
        let forced = decide(OscMode::On, &unknown, true, true).unwrap();
        assert!(forced.title.is_none(), "no title without a known title stack");
        let dumb = env(&[("TERM", "dumb"), ("WT_SESSION", "1")]);
        assert!(decide(OscMode::On, &dumb, true, true).is_none());
        let no_color = env(&[("WT_SESSION", "1"), ("NO_COLOR", "1")]);
        assert!(
            decide(OscMode::Auto, &no_color, true, true).is_some(),
            "NO_COLOR is not about OSC"
        );
    }

    #[test]
    fn signals_push_the_title_once_and_pop_it_when_done() {
        use TerminalState::*;
        let mut reporter = reporter(&settings(OscMode::Auto), &[("WT_SESSION", "1")]).unwrap();
        let idle = reporter.report(Idle).unwrap();
        assert_eq!(idle.progress, Some(Progress::Clear));
        assert_eq!(idle.title, [TitleChange::Push, TitleChange::Set("aw".into())]);
        assert_eq!(idle.program, None, "OSC 7501 is off");
        let working = reporter.report(Working).unwrap();
        assert_eq!(working.progress, Some(Progress::Busy));
        assert_eq!(working.title, [TitleChange::Set("aw · working".into())]);
        let waiting = reporter.report(Waiting(AskReason::Permission)).unwrap();
        assert_eq!(waiting.progress, Some(Progress::Paused));
        assert_eq!(waiting.title, [TitleChange::Set("aw · needs you".into())]);
        assert_eq!(
            reporter.report(Waiting(AskReason::Question)),
            None,
            "progress and the title do not say why"
        );
        assert_eq!(reporter.report(Error).unwrap().progress, Some(Progress::Error));
        // A finished turn looks as an idle chat does.
        let finished = reporter.report(Finished).unwrap();
        assert_eq!(finished.progress, idle.progress);
        assert_eq!(finished.title, [TitleChange::Set("aw".into())]);
        assert_eq!(reporter.report(Idle), None);
        for end in [SessionEnd::Clean, SessionEnd::Failed] {
            let done = reporter.clone().report(Done(end)).unwrap();
            assert_eq!(done.progress, Some(Progress::Clear));
            assert_eq!(done.title, [TitleChange::Pop]);
        }
    }

    #[test]
    fn an_empty_title_sets_none() {
        let settings = TerminalSettings {
            title: "".parse().unwrap(),
            ..settings(OscMode::Auto)
        };
        let mut reporter = reporter(&settings, &[("WT_SESSION", "1")]).unwrap();
        assert!(reporter.report(TerminalState::Working).unwrap().title.is_empty());
        let done = TerminalState::Done(SessionEnd::Clean);
        assert!(reporter.report(done).unwrap().title.is_empty());
    }

    #[test]
    fn an_unrecognised_terminal_is_told_the_program_status_alone() {
        use TerminalState::*;
        let mut reporter = reporter(&TerminalSettings::default(), &[("TERM", "xterm")]).unwrap();
        let mut told = Vec::new();
        for state in [
            Idle,
            Idle,
            Working,
            Waiting(AskReason::Permission),
            Working,
            Waiting(AskReason::Question),
            Working,
            Finished,
            Finished,
            Working,
            Error,
            Done(SessionEnd::Clean),
            Done(SessionEnd::Clean),
        ] {
            if let Some(signal) = reporter.report(state) {
                assert_eq!((signal.progress, signal.title.len()), (None, 0), "{state:?}");
                told.extend(signal.program);
            }
        }
        use ProgramStatus as P;
        assert_eq!(
            told,
            [
                P::Idle,
                P::Working,
                P::Blocked(AskReason::Permission),
                P::Working,
                P::Blocked(AskReason::Question),
                P::Working,
                P::Done,
                P::Working,
                P::Error,
                P::Clear
            ]
        );
    }

    #[test]
    fn the_last_program_status_says_how_the_session_ended_if_any_was_told() {
        let new = || reporter(&TerminalSettings::default(), &[("TERM", "xterm")]).unwrap();
        for (end, last) in [
            (SessionEnd::Clean, ProgramStatus::Clear),
            (SessionEnd::Failed, ProgramStatus::Error),
        ] {
            let mut reporter = new();
            reporter.report(TerminalState::Working);
            assert_eq!(reporter.report(TerminalState::Done(end)).unwrap().program, Some(last));
            assert_eq!(new().report(TerminalState::Done(end)), None, "nothing to take back");
        }
    }

    #[test]
    fn three_switches_turn_the_program_status_off_in_order() {
        use ProgramStatusMode::{Off, On};
        // `osc`, `AW_PROGRAM_STATUS`, `program_status`, and whether the
        // terminal is told.
        for (osc, var, setting, told) in [
            (OscMode::Auto, None, On, true),
            (OscMode::Auto, None, Off, false),
            (OscMode::Auto, Some(On), Off, true),
            (OscMode::Auto, Some(Off), On, false),
            (OscMode::On, None, On, true),
            (OscMode::On, Some(Off), On, false),
            (OscMode::Off, None, On, false),
            (OscMode::Off, Some(On), On, false),
        ] {
            let settings = TerminalSettings {
                program_status: setting,
                ..settings(osc)
            };
            // Recognised or not, with progress and a title or without.
            for vars in [&[("WT_SESSION", "1")][..], &[("TERM", "xterm")]] {
                let reporter = TerminalReporter::decide(&settings, var, &env(vars), true, true, "m");
                let signal = reporter.and_then(|mut reporter| reporter.report(TerminalState::Working));
                assert_eq!(
                    signal.is_some_and(|signal| signal.program.is_some()),
                    told,
                    "{osc:?} {var:?} {setting:?} {vars:?}"
                );
            }
        }
        // And only in a chat, on a terminal that is not `dumb`.
        let decide = |vars, chat, tty| {
            TerminalReporter::decide(&TerminalSettings::default(), Some(On), &env(vars), chat, tty, "m")
        };
        assert!(decide(&[("TERM", "xterm")], false, true).is_none());
        assert!(decide(&[("TERM", "xterm")], true, false).is_none());
        assert!(decide(&[("TERM", "dumb")], true, true).is_none());
    }

    /// A frontend that keeps the signals it is given.
    #[derive(Default)]
    struct Signals(Vec<TerminalSignal>);

    impl Signals {
        fn programs(&mut self) -> Vec<Option<ProgramStatus>> {
            self.0.drain(..).map(|signal| signal.program).collect()
        }
    }

    impl crate::Frontend for Signals {
        fn status(&mut self, _: crate::Status) {}
        fn notice(&mut self, _: crate::Notice) {}
        fn print(&mut self, _: &str) {}
    }
    impl crate::ReloadApproval for Signals {}
    impl crate::TrustFrontend for Signals {}
    impl RunFrontend for Signals {
        fn console(&mut self, _: crate::ConsoleSettings) -> std::sync::Arc<dyn crate::Console> {
            panic!("no console is asked for")
        }

        fn terminal_state(&mut self, signal: &TerminalSignal) {
            self.0.push(signal.clone());
        }
    }

    #[test]
    fn a_reload_turns_the_program_status_off_and_on_and_keeps_the_state() {
        let on = TerminalSettings::default();
        let off = settings(OscMode::Auto);
        let titled = TerminalSettings {
            title: "other".parse().unwrap(),
            ..on.clone()
        };
        let states = TerminalStates::new(&on, None, &env(&[("TERM", "xterm")]), true, true, "m");
        let mut states = states.borrow_mut();
        let mut frontend = Signals::default();
        states.on(TurnStarted, false, &mut frontend);
        states.on(TurnEnded, false, &mut frontend);
        assert_eq!(
            frontend.programs(),
            [Some(ProgramStatus::Working), Some(ProgramStatus::Done)]
        );
        states.reconfigure(&titled, "m", &mut frontend);
        assert_eq!(frontend.programs(), [], "nothing about it changed");
        states.reconfigure(&off, "m", &mut frontend);
        assert_eq!(frontend.programs(), [Some(ProgramStatus::Clear)]);
        states.on(Reading, false, &mut frontend);
        assert_eq!(frontend.programs(), []);
        states.reconfigure(&on, "m", &mut frontend);
        assert_eq!(
            frontend.programs(),
            [Some(ProgramStatus::Done)],
            "the turn is still the last that finished"
        );
        states.done(SessionEnd::Clean, &mut frontend);
        assert_eq!(frontend.programs(), [Some(ProgramStatus::Clear)]);
    }
}
