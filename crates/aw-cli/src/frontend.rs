//! The terminal frontend every command runs with.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;

use aw_command::{
    Ask, AwError, CheckFrontend, CheckReport, Console, Frontend, InspectFrontend, Inspection, LsFrontend, ManifestList,
    Notice, ProcessEnv, Question, RunFrontend, Status, StatusKind, UpdateFrontend,
};

use crate::console::ChatConsole;
use crate::live::Live;
use crate::render::Painter;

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
}

impl<O: Write, E: Write> Terminal<O, E> {
    /// Shows an error in the standard shape on stderr.
    pub(crate) fn error(&mut self, error: &AwError) {
        self.end_live();
        let text = self.err_painter.report(&error.report(&self.env), self.verbose);
        let _ = self.stderr.write_all(text.as_bytes());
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
        let _ = self.stderr.write_all(self.err_painter.status(&status).as_bytes());
    }

    fn print(&mut self, text: &str) {
        self.out(text);
    }

    fn notice(&mut self, notice: Notice) {
        self.end_live();
        match notice {
            Notice::Error(error) => self.error(&error),
            Notice::Warning(text) => {
                let _ = self.stderr.write_all(self.err_painter.warning(&text).as_bytes());
            }
            Notice::Log { level, source, message } => {
                let _ = self
                    .stderr
                    .write_all(self.err_painter.log(level, &source, &message).as_bytes());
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

impl<O: Write, E: Write> RunFrontend for Terminal<O, E> {
    fn console(&mut self, history: &Path) -> Arc<dyn Console> {
        self.end_live();
        Arc::new(ChatConsole::new(
            self.out_painter.style(),
            self.err_painter.style(),
            history,
        ))
    }
}

impl<O: Write, E: Write> UpdateFrontend for Terminal<O, E> {}

impl<O: Write, E: Write> CheckFrontend for Terminal<O, E> {
    fn report(&mut self, report: &CheckReport) {
        let _ = self.stdout.write_all(self.out_painter.check(report).as_bytes());
    }
}
