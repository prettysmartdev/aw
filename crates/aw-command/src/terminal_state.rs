//! What aw tells the terminal it runs in about the session: working,
//! waiting for the user, idle, error and done, as OSC 9;4 progress and a
//! window title (`aspec/uxui/cli.md`, Terminal state).
//!
//! The engine reports the session's [`Activity`]; this module decides the
//! state it means, whether the terminal is told at all, and what it is
//! told. The frontend only turns a [`TerminalSignal`] into bytes.

use aw_data::{OscMode, ProcessEnv, TerminalSettings, TitleTemplate, vars};
use std::cell::RefCell;
use std::rc::Rc;

use aw_engine::Activity;

use crate::run::RunFrontend;

/// What the session is doing, as the terminal is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalState {
    /// A turn runs.
    Working,
    /// A question, an approval or a picker waits for the user.
    Waiting,
    /// aw waits for the next message, with nothing queued: a turn that
    /// starts straight from the queue goes from working to working.
    Idle,
    /// The last turn failed; until the next one starts.
    Error,
    /// The session ended.
    Done,
}

impl TerminalState {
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
}

impl StateMachine {
    /// The state now, if any was reported.
    pub fn state(&self) -> Option<TerminalState> {
        self.state
    }

    /// The state `activity` leads to, when it changes.
    pub fn on(&mut self, activity: Activity) -> Option<TerminalState> {
        let next = match activity {
            Activity::TurnStarted => TerminalState::Working,
            Activity::TurnFailed => TerminalState::Error,
            // A failed turn shows until the next one starts.
            Activity::TurnEnded | Activity::Reading if self.state == Some(TerminalState::Error) => return None,
            Activity::TurnEnded | Activity::Reading => TerminalState::Idle,
            Activity::Asking => return self.asking(),
            Activity::Answered => return self.answered(),
            _ => return None,
        };
        self.before = None;
        self.set(next)
    }

    /// The user is asked something; the state it leads to.
    pub fn asking(&mut self) -> Option<TerminalState> {
        if self.state != Some(TerminalState::Waiting) {
            self.before = self.state;
        }
        self.set(TerminalState::Waiting)
    }

    /// The user answered; back to what the question interrupted.
    pub fn answered(&mut self) -> Option<TerminalState> {
        if self.state != Some(TerminalState::Waiting) {
            return None;
        }
        let back = self.before.take().unwrap_or(TerminalState::Idle);
        self.set(back)
    }

    /// The session ended.
    pub fn done(&mut self) -> Option<TerminalState> {
        self.before = None;
        self.set(TerminalState::Done)
    }

    fn set(&mut self, state: TerminalState) -> Option<TerminalState> {
        (self.state.replace(state) != Some(state)).then_some(state)
    }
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

/// Reports the session's state to the terminal, as `[aw.terminal]` and
/// the terminal allow.
#[derive(Debug, Clone)]
pub struct TerminalReporter {
    support: TerminalSupport,
    title: Option<TitleTemplate>,
    manifest: String,
    machine: StateMachine,
    pushed: bool,
}

impl TerminalReporter {
    /// The reporter for a session, or none when the terminal is not told:
    /// `osc = "off"`, no chat, stderr not a terminal, `TERM=dumb`, or, for
    /// `auto`, a terminal aw does not recognise.
    pub fn decide(
        settings: &TerminalSettings,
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
            OscMode::Auto => TerminalSupport::detect(env)?,
            OscMode::On => TerminalSupport::detect(env).unwrap_or(TerminalSupport {
                progress: true,
                title_stack: false,
            }),
        };
        if !support.progress && !support.title_stack {
            return None;
        }
        Some(Self {
            support,
            title: (support.title_stack && !settings.title.is_empty()).then(|| settings.title.clone()),
            manifest: manifest.to_string(),
            machine: StateMachine::default(),
            pushed: false,
        })
    }

    /// What to tell the terminal of `activity`, when the state changes.
    pub fn on(&mut self, activity: Activity) -> Option<TerminalSignal> {
        let state = self.machine.on(activity)?;
        Some(self.signal(state))
    }

    /// aw itself asks the user something, such as approving a reload.
    pub fn asking(&mut self) -> Option<TerminalSignal> {
        let state = self.machine.asking()?;
        Some(self.signal(state))
    }

    /// The user answered what aw asked.
    pub fn answered(&mut self) -> Option<TerminalSignal> {
        let state = self.machine.answered()?;
        Some(self.signal(state))
    }

    /// The session ended: progress cleared and the title restored.
    pub fn done(&mut self) -> Option<TerminalSignal> {
        let state = self.machine.done()?;
        Some(self.signal(state))
    }

    /// Takes over in `state`, as a reporter that ran before this one left
    /// it.
    pub fn resume(&mut self, state: TerminalState) -> Option<TerminalSignal> {
        let state = self.machine.set(state)?;
        Some(self.signal(state))
    }

    fn signal(&mut self, state: TerminalState) -> TerminalSignal {
        let mut title = Vec::new();
        if let Some(template) = &self.title {
            if state == TerminalState::Done {
                if std::mem::take(&mut self.pushed) {
                    title.push(TitleChange::Pop);
                }
            } else {
                if !std::mem::replace(&mut self.pushed, true) {
                    title.push(TitleChange::Push);
                }
                title.push(TitleChange::Set(template.render(state.label(), &self.manifest)));
            }
        }
        TerminalSignal {
            state,
            progress: self.support.progress.then(|| state.progress()),
            title,
        }
    }
}

/// The reporter of a running session, shared by what reports its states:
/// the session's events, and the reload approvals aw itself asks.
pub(crate) type SharedStates = Rc<RefCell<TerminalStates>>;

/// A session's [`TerminalReporter`], if the terminal is told, with what it
/// was decided from, so a reload can decide again.
#[derive(Debug, Default)]
pub(crate) struct TerminalStates {
    reporter: Option<TerminalReporter>,
    settings: TerminalSettings,
    env: ProcessEnv,
    chat: bool,
    stderr_terminal: bool,
}

impl TerminalStates {
    /// The states of a session run with `settings` in `env`.
    pub(crate) fn new(
        settings: &TerminalSettings,
        env: &ProcessEnv,
        chat: bool,
        stderr_terminal: bool,
        manifest: &str,
    ) -> SharedStates {
        Rc::new(RefCell::new(Self {
            reporter: TerminalReporter::decide(settings, env, chat, stderr_terminal, manifest),
            settings: settings.clone(),
            env: env.clone(),
            chat,
            stderr_terminal,
        }))
    }

    /// Reports `activity`.
    pub(crate) fn on(&mut self, activity: Activity, frontend: &mut dyn RunFrontend) {
        let signal = self.reporter.as_mut().and_then(|reporter| reporter.on(activity));
        send(signal, frontend);
    }

    /// aw itself asks the user something.
    pub(crate) fn asking(&mut self, frontend: &mut dyn RunFrontend) {
        let signal = self.reporter.as_mut().and_then(TerminalReporter::asking);
        send(signal, frontend);
    }

    /// The user answered what aw asked.
    pub(crate) fn answered(&mut self, frontend: &mut dyn RunFrontend) {
        let signal = self.reporter.as_mut().and_then(TerminalReporter::answered);
        send(signal, frontend);
    }

    /// The session ended.
    pub(crate) fn done(&mut self, frontend: &mut dyn RunFrontend) {
        let signal = self.reporter.as_mut().and_then(TerminalReporter::done);
        send(signal, frontend);
    }

    /// The manifest was reloaded with `settings`: when they changed, the
    /// terminal is reset and told again as they say, from the state it was
    /// in.
    pub(crate) fn reconfigure(&mut self, settings: &TerminalSettings, manifest: &str, frontend: &mut dyn RunFrontend) {
        if *settings == self.settings {
            return;
        }
        self.settings = settings.clone();
        let state = self.reporter.as_ref().and_then(|reporter| reporter.machine.state());
        self.done(frontend);
        self.reporter = TerminalReporter::decide(settings, &self.env, self.chat, self.stderr_terminal, manifest);
        if let (Some(reporter), Some(state)) = (self.reporter.as_mut(), state)
            && state != TerminalState::Done
        {
            send(reporter.resume(state), frontend);
        }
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
    fn a_turn_works_then_idles() {
        use TerminalState::*;
        assert_eq!(
            states(&[Reading, TurnStarted, TurnEnded, Reading]),
            [Idle, Working, Idle]
        );
    }

    #[test]
    fn a_question_waits_and_goes_back() {
        use TerminalState::*;
        assert_eq!(
            states(&[Reading, TurnStarted, Asking, Answered, TurnEnded]),
            [Idle, Working, Waiting, Working, Idle]
        );
        let mut machine = StateMachine::default();
        assert_eq!(machine.answered(), None, "an answer without a question changes nothing");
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
        assert_eq!(machine.done(), Some(TerminalState::Done));
        assert_eq!(machine.done(), None);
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

    fn settings(osc: OscMode) -> TerminalSettings {
        TerminalSettings {
            osc,
            ..TerminalSettings::default()
        }
    }

    #[test]
    fn the_terminal_is_told_only_in_a_chat_on_a_terminal() {
        let wt = env(&[("WT_SESSION", "1")]);
        let decide = |osc, env: &ProcessEnv, chat, tty| TerminalReporter::decide(&settings(osc), env, chat, tty, "m");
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
        let mut reporter = TerminalReporter::decide(
            &settings(OscMode::Auto),
            &env(&[("WT_SESSION", "1")]),
            true,
            true,
            "proj",
        )
        .unwrap();
        let idle = reporter.on(Reading).unwrap();
        assert_eq!(idle.progress, Some(Progress::Clear));
        assert_eq!(idle.title, [TitleChange::Push, TitleChange::Set("aw".into())]);
        let working = reporter.on(TurnStarted).unwrap();
        assert_eq!(working.progress, Some(Progress::Busy));
        assert_eq!(working.title, [TitleChange::Set("aw · working".into())]);
        let waiting = reporter.asking().unwrap();
        assert_eq!(waiting.progress, Some(Progress::Paused));
        assert_eq!(waiting.title, [TitleChange::Set("aw · needs you".into())]);
        assert_eq!(reporter.answered().unwrap().state, TerminalState::Working);
        assert_eq!(reporter.on(TurnFailed).unwrap().progress, Some(Progress::Error));
        let done = reporter.done().unwrap();
        assert_eq!(done.progress, Some(Progress::Clear));
        assert_eq!(done.title, [TitleChange::Pop]);
        assert_eq!(reporter.done(), None);
    }

    #[test]
    fn an_empty_title_sets_none() {
        let settings = TerminalSettings {
            osc: OscMode::Auto,
            title: "".parse().unwrap(),
        };
        let mut reporter =
            TerminalReporter::decide(&settings, &env(&[("WT_SESSION", "1")]), true, true, "proj").unwrap();
        assert!(reporter.on(TurnStarted).unwrap().title.is_empty());
        assert!(reporter.done().unwrap().title.is_empty());
    }
}
