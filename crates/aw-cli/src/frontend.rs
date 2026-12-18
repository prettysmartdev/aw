//! The terminal frontend every command runs with.

use std::io::{IsTerminal, Write};
use std::sync::Arc;

use aw_command::{
    AddFrontend, ApprovalRequest, Ask, AwError, CheckFrontend, CheckReport, Console, ConsoleSettings, Frontend,
    InitFrontend, InspectFrontend, Inspection, Key, LsFrontend, ManifestList, Notice, ProcessEnv, Question,
    ReloadApproval, RunFrontend, Status, StatusKind, TerminalError, TerminalSignal, TrustFrontend, UpdateFrontend,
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

    fn ask(&mut self, question: &Question) -> Result<usize, AwError> {
        self.end_live();
        crate::ask::ask(self.err_painter, question, &mut self.stderr)
    }
}

impl<O: Write, E: Write> LsFrontend for Terminal<O, E> {
    fn manifests(&mut self, list: &ManifestList) {
        let text = self.out_painter.manifests(list);
        self.out(&text);
    }
}

impl<O: Write, E: Write> InspectFrontend for Terminal<O, E> {
    fn inspection(&mut self, report: &Inspection) {
        let text = self.out_painter.inspection(report);
        self.out(&text);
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
            // `y`, then Enter: one key typed for the chat cannot approve by
            // itself.
            let answer = match console.read_key().await {
                Ok(Key::Char('y' | 'Y')) => console.read_key().await.map(|key| matches!(key, Key::Enter)),
                other => other.map(|_| false),
            };
            self.err(if matches!(answer, Ok(true)) { "yes\n" } else { "no\n" });
            if let Some(block) = &self.block {
                block.hold(false);
            }
            answer
        })
    }
}

impl<O: Write, E: Write> TrustFrontend for Terminal<O, E> {
    fn trust(&mut self, request: &ApprovalRequest) -> Option<bool> {
        if !self.interactive() {
            return None;
        }
        self.end_live();
        // What was typed before the question is shown is not its answer,
        // and the answer is a whole line, so one key cannot give it.
        crate::statusline::discard_typed_ahead();
        let text = self.err_painter.approval(request);
        self.err(&text);
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        let yes = read.is_ok() && matches!(line.trim(), "y" | "Y" | "yes" | "Yes" | "YES");
        if read.is_err() || !line.ends_with('\n') {
            self.err("\n");
        }
        Some(yes)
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
