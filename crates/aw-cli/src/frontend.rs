//! The terminal frontend every command runs with.

use std::io::{IsTerminal, Write};
use std::sync::Arc;

use aw_command::{
    AddFrontend, ApprovalRequest, Ask, AwError, CheckFrontend, CheckReport, Console, ConsoleSettings, Frontend,
    InitFrontend, InspectFrontend, Inspection, Key, LsFrontend, ManifestList, Notice, ProcessEnv, Question,
    ReloadApproval, RunFrontend, SessionList, Status, StatusKind, TerminalError, TerminalSignal, TrustFrontend,
    UpdateFrontend,
};
use futures::future::LocalBoxFuture;

use crate::console::ChatConsole;
use crate::live::Live;
use crate::render::Painter;
use crate::statusline::StatusBlock;

/// Writes results to stdout and everything else to stderr, each styled for
/// its own stream.
pub(crate) struct Terminal<O, E> {
    pub(crate) stdout: O,
    pub(crate) stderr: E,
    pub(crate) out_painter: Painter,
    pub(crate) err_painter: Painter,
    pub(crate) env: ProcessEnv,
    pub(crate) verbose: bool,
    /// The live block of work in progress, when stderr is a terminal.
    pub(crate) live: Option<Live>,
    /// The status lines of the session that is running, which what is
    /// written to stderr must stay above.
    pub(crate) block: Option<Arc<StatusBlock>>,
    /// The console of the session that is running, which reads the answer
    /// to a reload's approval.
    pub(crate) console: Option<Arc<dyn Console>>,
    /// Stdio mode: aw's own diagnostics go to stderr as JSON lines.
    pub(crate) jsonl: bool,
}

impl<O: Write, E: Write> Terminal<O, E> {
    /// Shows an error in the standard shape on stderr.
    pub(crate) fn error(&mut self, error: &AwError) {
        self.end_live();
        if self.jsonl {
            let line = aw_command::error_line(error, &self.env);
            return self.err(&line);
        }
        let text = self.err_painter.report(&error.report(&self.env), self.verbose);
        self.err(&text);
    }

    /// Writes `text` to stderr, above the session's status lines when it
    /// has any.
    fn err(&mut self, text: &str) {
        match &self.block {
            Some(block) => {
                let _ = block.write(aw_command::TerminalStream::Status, text);
            }
            None => {
                let _ = self.stderr.write_all(text.as_bytes());
            }
        }
    }
}

impl<O, E> Terminal<O, E> {
    fn end_live(&mut self) {
        if let Some(live) = self.live.take() {
            live.finish();
        }
    }
}

impl<O: Write, E: Write> Frontend for Terminal<O, E> {
    fn status(&mut self, status: Status) {
        if self.jsonl {
            if let Some(line) = aw_command::status_line(&status) {
                self.err(&line);
            }
            return;
        }
        if self.err_painter.style().terminal {
            match status.kind {
                StatusKind::Working | StatusKind::Transfer { .. } => {
                    let painter = self.err_painter;
                    return self.live.get_or_insert_with(|| Live::start(painter)).set(status);
                }
                StatusKind::Progress if self.live.is_some() => {
                    if let Some(live) = &self.live {
                        live.remove(status.subject.as_deref());
                    }
                    return;
                }
                _ => self.end_live(),
            }
        } else if matches!(status.kind, StatusKind::Transfer { .. }) {
            return;
        }
        let text = self.err_painter.status(&status);
        self.err(&text);
    }

    fn print(&mut self, text: &str) {
        self.out(text);
    }

    fn notice(&mut self, notice: Notice) {
        self.end_live();
        if self.jsonl {
            let line = aw_command::notice_line(&notice, &self.env);
            return self.err(&line);
        }
        match notice {
            Notice::Error(error) => self.error(&error),
            Notice::Warning(text) => {
                let text = self.err_painter.warning(&text);
                self.err(&text);
            }
            Notice::Log { level, source, message } => {
                let text = self.err_painter.log(level, &source, &message);
                self.err(&text);
            }
        }
    }
}

impl<O: Write, E: Write> Terminal<O, E> {
    fn out(&mut self, text: &str) {
        self.end_live();
        let _ = self.stdout.write_all(text.as_bytes());
        let _ = self.stdout.flush();
    }
}

impl<O: Write, E: Write> Ask for Terminal<O, E> {
    fn interactive(&self) -> bool {
        self.err_painter.style().terminal && std::io::stdin().is_terminal()
    }

    fn ask<'a>(&'a mut self, question: &'a Question) -> LocalBoxFuture<'a, Result<usize, AwError>> {
        self.end_live();
        Box::pin(crate::ask::ask(self.err_painter, question, &mut self.stderr))
    }
}

impl<O: Write, E: Write> LsFrontend for Terminal<O, E> {
    fn manifests(&mut self, list: &ManifestList) {
        let text = self.out_painter.manifests(list);
        self.out(&text);
    }

    fn sessions(&mut self, list: &SessionList) {
        let text = self.out_painter.sessions(list);
        self.out(&text);
    }
}

impl<O: Write, E: Write> InspectFrontend for Terminal<O, E> {
    fn inspection(&mut self, report: &Inspection) {
        let text = self.out_painter.inspection(report);
        self.out(&text);
    }
}

impl<O: Write, E: Write> Terminal<O, E> {
    /// Reads the answer to an approval whose question is on screen, the
    /// cursor after it. `y` shows the request's confirmation on the
    /// question's line and Enter then gives yes, so one key typed for the
    /// chat cannot approve by itself. While the confirmation shows, another
    /// `y` changes nothing and any other key returns to the question, where
    /// nothing has been answered yet. At the question, any other key is no.
    async fn read_approval(&mut self, console: &dyn Console, request: &ApprovalRequest) -> Result<bool, TerminalError> {
        loop {
            if !matches!(console.read_key().await?, Key::Char('y' | 'Y')) {
                return Ok(false);
            }
            let confirm = self.err_painter.approval_confirm(request);
            self.err(&confirm);
            // Whatever ends the confirmation, the question takes its line
            // back: for the answer, or to be asked again.
            let key = loop {
                match console.read_key().await {
                    Ok(Key::Char('y' | 'Y')) => {}
                    other => break other,
                }
            };
            self.approval_question(request);
            if matches!(key?, Key::Enter) {
                return Ok(true);
            }
        }
    }

    /// Puts the question back on its line in place of the confirmation:
    /// over it on a terminal, on a line of its own elsewhere.
    fn approval_question(&mut self, request: &ApprovalRequest) {
        let back = if self.err_painter.style().terminal {
            "\r\x1b[2K"
        } else {
            "\n"
        };
        let question = self.err_painter.approval_question(request);
        self.err(&format!("{back}{question}"));
    }
}

impl<O: Write, E: Write> ReloadApproval for Terminal<O, E> {
    fn approve<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, Result<bool, TerminalError>> {
        Box::pin(async move {
            self.end_live();
            let Some(console) = self.console.clone() else {
                return Ok(false);
            };
            // Whatever was typed before the prompt is shown is not its
            // answer: it leaves the terminal's buffer first, into the chat's
            // input row when there is one.
            if let Some(block) = &self.block
                && crate::console::take_typed_ahead(block).map_err(|error| TerminalError::Io(error.to_string()))?
            {
                return Err(TerminalError::Interrupted);
            }
            // A hook may be drawing a tool call's line: it waits, and the
            // prompt starts on a clean line.
            if let Some(block) = &self.block {
                block.hold(true);
            }
            let mut text = self.err_painter.approval(request);
            if self.err_painter.style().terminal {
                text.insert_str(0, "\r\x1b[2K");
            }
            self.err(&text);
            let answer = self.read_approval(console.as_ref(), request).await;
            self.err(if matches!(answer, Ok(true)) { "yes\n" } else { "no\n" });
            if let Some(block) = &self.block {
                block.hold(false);
            }
            answer
        })
    }
}

/// A question whose answer is typed after it on the same line. Unless the
/// answer ended that line, dropping this does, also when the wait for the
/// answer is given up.
struct AnswerLine<'a, O: Write, E: Write> {
    terminal: &'a mut Terminal<O, E>,
    ended: bool,
}

impl<O: Write, E: Write> Drop for AnswerLine<'_, O, E> {
    fn drop(&mut self) {
        if !self.ended {
            self.terminal.err("\n");
        }
    }
}

impl<O: Write, E: Write> TrustFrontend for Terminal<O, E> {
    fn trust<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, Option<bool>> {
        Box::pin(async move {
            if !self.interactive() {
                return None;
            }
            self.end_live();
            // What was typed before the question is shown is not its answer,
            // and the answer is a whole line, so one key cannot give it.
            crate::statusline::discard_typed_ahead();
            let text = self.err_painter.approval(request);
            self.err(&text);
            let mut answer = AnswerLine {
                terminal: self,
                ended: false,
            };
            // Read off the task, so aw can be ended while it waits.
            let line = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map(|_| line)
            })
            .await;
            let line = match line {
                Ok(Ok(line)) => line,
                _ => return Some(false),
            };
            answer.ended = line.ends_with('\n');
            Some(matches!(line.trim(), "y" | "Y" | "yes" | "Yes" | "YES"))
        })
    }
}

impl<O: Write, E: Write> RunFrontend for Terminal<O, E> {
    fn console(&mut self, settings: ConsoleSettings) -> Arc<dyn Console> {
        self.end_live();
        if settings.stdio {
            self.stdio_mode();
            let console: Arc<dyn Console> = Arc::new(crate::stdio::StdioConsole::new());
            self.console = Some(Arc::clone(&console));
            return console;
        }
        let block = StatusBlock::new(self.err_painter.style(), self.out_painter.style().terminal);
        self.block = Some(Arc::clone(&block));
        let console: Arc<dyn Console> = Arc::new(ChatConsole::new(
            self.out_painter.style(),
            self.err_painter.style(),
            settings,
            block,
        ));
        self.console = Some(Arc::clone(&console));
        console
    }

    fn input_terminal(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn stdio_mode(&mut self) {
        self.end_live();
        self.jsonl = true;
    }

    fn terminal_state(&mut self, signal: &TerminalSignal) {
        let sequence = crate::osc::sequence(signal);
        match &self.block {
            Some(block) => block.report(&sequence),
            None => {
                let _ = self.stderr.write_all(sequence.as_bytes());
                let _ = self.stderr.flush();
            }
        }
    }
}

impl<O: Write, E: Write> InitFrontend for Terminal<O, E> {}

impl<O: Write, E: Write> AddFrontend for Terminal<O, E> {}

impl<O: Write, E: Write> UpdateFrontend for Terminal<O, E> {}

impl<O: Write, E: Write> CheckFrontend for Terminal<O, E> {
    fn report(&mut self, report: &CheckReport) {
        let text = self.out_painter.check(report);
        self.out(&text);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io;
    use std::sync::Mutex;

    use aw_command::{ApprovalLine, ConsoleInfo, LineStart, OutputStyle, StatusLine, StreamInfo, TerminalStream};
    use futures::future::BoxFuture;

    use super::*;

    /// A console whose keys are scripted. A key read past the script is an
    /// error, so a test fails instead of waiting.
    struct Keys(Mutex<VecDeque<Result<Key, TerminalError>>>);

    impl Keys {
        fn new(keys: impl IntoIterator<Item = Result<Key, TerminalError>>) -> Arc<Self> {
            Arc::new(Self(Mutex::new(keys.into_iter().collect())))
        }

        fn left(&self) -> usize {
            self.0.lock().map(|keys| keys.len()).unwrap_or_default()
        }
    }

    impl Console for Keys {
        fn info(&self) -> ConsoleInfo {
            let stream = StreamInfo {
                terminal: true,
                color: false,
                columns: Some(80),
            };
            ConsoleInfo {
                output: stream,
                status: stream,
                unicode: true,
                input_terminal: true,
            }
        }

        fn read_line(&self, _: String, _: LineStart) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            Box::pin(async { Ok(None) })
        }

        fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
            let key = self.0.lock().ok().and_then(|mut keys| keys.pop_front());
            Box::pin(
                async move { key.unwrap_or_else(|| Err(TerminalError::Io("the script ran out of keys".to_string()))) },
            )
        }

        fn read_input(&self) -> BoxFuture<'static, io::Result<String>> {
            Box::pin(async { Ok(String::new()) })
        }

        fn write(&self, _: TerminalStream, _: &str) -> Result<(), TerminalError> {
            Ok(())
        }

        fn status(&self, _: Status) {}

        fn status_lines(&self, _: Vec<StatusLine>) {}
    }

    const TERMINAL: OutputStyle = OutputStyle {
        color: false,
        terminal: true,
        unicode: true,
    };
    const COLOR: OutputStyle = OutputStyle {
        color: true,
        terminal: true,
        unicode: true,
    };
    const ASCII: OutputStyle = OutputStyle {
        color: false,
        terminal: true,
        unicode: false,
    };
    const PLAIN: OutputStyle = OutputStyle {
        color: false,
        terminal: false,
        unicode: false,
    };

    const CONFIRM: &str = "yes: press Enter to apply, any other key to go back";

    fn request() -> ApprovalRequest {
        ApprovalRequest {
            title: "The manifest changed. These changes widen what the agent can do:".to_string(),
            changes: vec![ApprovalLine {
                text: "fs: http evil.example:443 (new)".to_string(),
                widening: true,
            }],
            diff: String::new(),
            question: "Apply?".to_string(),
            confirm: CONFIRM.to_string(),
        }
    }

    /// Asks `request()` of a terminal styled `style` whose keys are `keys`:
    /// the answer, what stderr got, and how many keys were not read.
    fn approve(
        style: OutputStyle,
        keys: Vec<Result<Key, TerminalError>>,
    ) -> (Result<bool, TerminalError>, String, usize) {
        let console = Keys::new(keys);
        let mut terminal = Terminal {
            stdout: Vec::new(),
            stderr: Vec::new(),
            out_painter: Painter::new(style),
            err_painter: Painter::new(style),
            env: ProcessEnv::default(),
            verbose: false,
            live: None,
            block: None,
            console: Some(Arc::clone(&console) as Arc<dyn Console>),
            jsonl: false,
        };
        let answer = futures::executor::block_on(terminal.approve(&request()));
        (
            answer,
            String::from_utf8_lossy(&terminal.stderr).into_owned(),
            console.left(),
        )
    }

    const Y: Result<Key, TerminalError> = Ok(Key::Char('y'));
    const N: Result<Key, TerminalError> = Ok(Key::Char('n'));
    const ENTER: Result<Key, TerminalError> = Ok(Key::Enter);

    /// The question's line as a terminal without colour shows it.
    const QUESTION: &str = "? Apply?  [y/N]  ";
    /// Back to the start of the line, which is erased.
    const BACK: &str = "\r\x1b[2K";

    #[test]
    fn y_then_enter_applies_and_shows_the_confirmation() {
        let (answer, shown, left) = approve(TERMINAL, vec![Y, ENTER]);
        assert_eq!(answer, Ok(true));
        assert_eq!(left, 0);
        let (_, asked) = shown.split_once("\n\n").unwrap();
        assert_eq!(asked, format!("{QUESTION}{CONFIRM}{BACK}{QUESTION}yes\n"));
    }

    #[test]
    fn capital_y_counts_as_y() {
        let (answer, shown, _) = approve(TERMINAL, vec![Ok(Key::Char('Y')), ENTER]);
        assert_eq!(answer, Ok(true));
        assert!(shown.contains(CONFIRM), "{shown:?}");
    }

    #[test]
    fn a_second_y_changes_nothing_and_enter_still_applies() {
        let (answer, shown, left) = approve(TERMINAL, vec![Y, Y, Ok(Key::Char('Y')), ENTER]);
        assert_eq!(answer, Ok(true));
        assert_eq!(left, 0);
        assert_eq!(
            shown.matches(CONFIRM).count(),
            1,
            "the confirmation is shown once: {shown:?}"
        );
        assert!(shown.ends_with(&format!("{BACK}{QUESTION}yes\n")), "{shown:?}");
    }

    #[test]
    fn another_key_after_y_returns_to_the_question_where_n_declines() {
        let (answer, shown, left) = approve(TERMINAL, vec![Y, N, N]);
        assert_eq!(answer, Ok(false));
        assert_eq!(left, 0, "the key that goes back does not answer");
        let (_, asked) = shown.split_once("\n\n").unwrap();
        assert_eq!(asked, format!("{QUESTION}{CONFIRM}{BACK}{QUESTION}no\n"));
    }

    #[test]
    fn the_question_can_be_confirmed_after_going_back() {
        let (answer, shown, left) = approve(TERMINAL, vec![Y, Ok(Key::Escape), Y, ENTER]);
        assert_eq!(answer, Ok(true));
        assert_eq!(left, 0);
        assert_eq!(shown.matches(CONFIRM).count(), 2, "{shown:?}");
    }

    #[test]
    fn enter_alone_declines() {
        let (answer, shown, left) = approve(TERMINAL, vec![ENTER, Y, ENTER]);
        assert_eq!(answer, Ok(false));
        assert_eq!(left, 2, "one key answers no");
        assert!(!shown.contains(CONFIRM), "{shown:?}");
        assert!(shown.ends_with(&format!("{QUESTION}no\n")), "{shown:?}");
    }

    #[test]
    fn any_other_key_at_the_question_declines() {
        for key in [Key::Char('n'), Key::Char('a'), Key::Escape, Key::Tab, Key::Up] {
            let (answer, shown, _) = approve(TERMINAL, vec![Ok(key.clone())]);
            assert_eq!(answer, Ok(false), "{key:?}");
            assert!(shown.ends_with(&format!("{QUESTION}no\n")), "{key:?}: {shown:?}");
        }
    }

    #[test]
    fn ctrl_c_interrupts_at_the_question_and_after_y() {
        let (answer, shown, _) = approve(TERMINAL, vec![Err(TerminalError::Interrupted)]);
        assert_eq!(answer, Err(TerminalError::Interrupted));
        assert!(shown.ends_with(&format!("{QUESTION}no\n")), "{shown:?}");

        let (answer, shown, left) = approve(TERMINAL, vec![Y, Err(TerminalError::Interrupted), ENTER]);
        assert_eq!(answer, Err(TerminalError::Interrupted));
        assert_eq!(left, 1, "nothing is read after the interrupt");
        assert!(
            shown.ends_with(&format!("{QUESTION}{CONFIRM}{BACK}{QUESTION}no\n")),
            "the confirmation does not stay: {shown:?}"
        );
    }

    #[test]
    fn the_confirmation_is_bold_with_colour() {
        let (answer, shown, _) = approve(COLOR, vec![Y, ENTER]);
        assert_eq!(answer, Ok(true));
        let question = "\x1b[1;33m?\x1b[0m Apply?  \x1b[2m[y/N]\x1b[0m  ";
        assert!(
            shown.ends_with(&format!("{question}\x1b[1m{CONFIRM}\x1b[0m{BACK}{question}yes\n")),
            "{shown:?}"
        );
    }

    #[test]
    fn the_confirmation_is_the_same_text_without_unicode() {
        let (answer, shown, _) = approve(ASCII, vec![Y, N, Y, ENTER]);
        assert_eq!(answer, Ok(true));
        assert!(shown.is_ascii() || shown.replace(BACK, "").is_ascii(), "{shown:?}");
        assert!(
            shown.ends_with(&format!(
                "{QUESTION}{CONFIRM}{BACK}{QUESTION}{CONFIRM}{BACK}{QUESTION}yes\n"
            )),
            "{shown:?}"
        );
    }

    #[test]
    fn without_cursor_movement_the_question_returns_on_a_new_line() {
        let (answer, shown, _) = approve(PLAIN, vec![Y, N, Y, ENTER]);
        assert_eq!(answer, Ok(true));
        assert!(!shown.contains('\x1b'), "{shown:?}");
        assert!(
            shown.ends_with(&format!("{QUESTION}{CONFIRM}\n{QUESTION}{CONFIRM}\n{QUESTION}yes\n")),
            "{shown:?}"
        );
    }
}
