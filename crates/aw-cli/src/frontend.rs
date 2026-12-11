//! The terminal frontend every command runs with.

use std::io::Write;

use aw_command::{
    AwError, CheckFrontend, CheckReport, Frontend, Notice, ProcessEnv, RunFrontend, Status, UpdateFrontend,
};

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
}

impl<O: Write, E: Write> Terminal<O, E> {
    /// Shows an error in the standard shape on stderr.
    pub(crate) fn error(&mut self, error: &AwError) {
        let text = self.err_painter.report(&error.report(&self.env), self.verbose);
        let _ = self.stderr.write_all(text.as_bytes());
    }
}

impl<O: Write, E: Write> Frontend for Terminal<O, E> {
    fn status(&mut self, status: Status) {
        let _ = self.stderr.write_all(self.err_painter.status(&status).as_bytes());
    }

    fn notice(&mut self, notice: Notice) {
        match notice {
            Notice::Error(error) => self.error(&error),
            Notice::Log { level, source, message } => {
                let _ = self
                    .stderr
                    .write_all(self.err_painter.log(level, &source, &message).as_bytes());
            }
        }
    }
}

impl<O: Write, E: Write> RunFrontend for Terminal<O, E> {}

impl<O: Write, E: Write> UpdateFrontend for Terminal<O, E> {}

impl<O: Write, E: Write> CheckFrontend for Terminal<O, E> {
    fn report(&mut self, report: &CheckReport) {
        let _ = self.stdout.write_all(self.out_painter.check(report).as_bytes());
    }
}
