//! aw layer 3: the terminal frontend.
//!
//! Parses the command line with a clap definition projected from the
//! [`CommandCatalogue`](aw_command::CommandCatalogue), runs the command it
//! names and renders progress, results and errors for a terminal or, when a
//! stream is not one, as plain text. The binary owns the process: its
//! runtime, signals and environment; it calls [`run`].

mod ask;
mod console;
mod frontend;
mod keys;
mod live;
mod osc;
mod parse;
mod render;
mod statusline;
mod stdio;
mod turninput;

use std::ffi::OsString;
use std::io::IsTerminal;
use std::pin::pin;

use futures::future::{self, Either};

use aw_command::{AwError, Command, GlobalOptions, OutputStyle};
pub use aw_command::{Interrupts, ProcessEnv, SessionEnd};

use crate::frontend::Terminal;
use crate::parse::parse;
use crate::render::Painter;

/// Shows that the working directory could not be read, before anything
/// else could start, and returns the exit code.
pub fn current_dir_failed(error: std::io::Error) -> u8 {
    fail(&ProcessEnv::default(), AwError::CurrentDir(error))
}

/// Shows that the process could not set up what aw needs to run, such as
/// its async runtime, and returns the exit code.
pub fn startup_failed(env: &ProcessEnv, error: std::io::Error) -> u8 {
    fail(env, AwError::Startup(error))
}

/// Shows `error` before a command could start and returns its exit code.
fn fail(env: &ProcessEnv, error: AwError) -> u8 {
    let style = OutputStyle::for_errors(env, std::io::stderr().is_terminal());
    terminal(env, style, style, false).error(&error);
    error.exit_class().code()
}

/// Runs aw with `args` (including the program name) in `env`, stopping early
/// with exit code 130 when `interrupts` says so. Returns the exit code.
pub async fn run(args: Vec<OsString>, env: ProcessEnv, interrupts: Interrupts) -> u8 {
    let (out_terminal, err_terminal) = (std::io::stdout().is_terminal(), std::io::stderr().is_terminal());
    let parsed = parse(args, &env);
    let options = parsed
        .as_ref()
        .map_or_else(|_| GlobalOptions::default(), GlobalOptions::lenient);
    let out_style = OutputStyle::resolve(options.color, &env, out_terminal);
    let err_style = OutputStyle::resolve(options.color, &env, err_terminal);
    let mut terminal = terminal(&env, out_style, err_style, options.verbose > 0);
    let command = parsed.and_then(|invocation| {
        GlobalOptions::from_invocation(&invocation)?;
        Command::from_invocation(&invocation, &env, &interrupts)
    });
    let result = match command {
        Ok(command) => interruptible(command.run_with_frontend(&mut terminal), interrupts.forced()).await,
        Err(error) => Err(error),
    };
    // Whatever ended the command, the terminal is left as aw found it.
    reset_terminal(SessionEnd::of(&result));
    match result {
        Ok(()) => 0,
        Err(error) => {
            terminal.error(&error);
            error.exit_class().code()
        }
    }
}

/// Leaves the raw mode the input line of a turn entered, if it is open,
/// clears the progress, restores the window title aw set, if it set any, and
/// reports the last program status, if it reported one: aw ends as `end`
/// says. The binary also calls it from its panic hook.
pub fn reset_terminal(end: SessionEnd) {
    turninput::restore();
    osc::reset(end);
}

fn terminal(
    env: &ProcessEnv,
    out_style: OutputStyle,
    err_style: OutputStyle,
    verbose: bool,
) -> Terminal<std::io::Stdout, std::io::Stderr> {
    Terminal {
        stdout: std::io::stdout(),
        stderr: std::io::stderr(),
        out_painter: Painter::new(out_style),
        err_painter: Painter::new(err_style),
        env: env.clone(),
        verbose,
        live: None,
        block: None,
        console: None,
        jsonl: false,
    }
}

/// Runs `work` until it finishes or `interrupt` completes.
async fn interruptible(
    work: impl Future<Output = Result<(), AwError>>,
    interrupt: impl Future<Output = ()>,
) -> Result<(), AwError> {
    match future::select(pin!(work), pin!(interrupt)).await {
        Either::Left((result, _)) => result,
        Either::Right(((), _)) => Err(AwError::Interrupted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interrupt_stops_the_command() {
        let result = futures::executor::block_on(interruptible(std::future::pending(), async {}));
        assert!(matches!(result, Err(AwError::Interrupted)));
        let result = futures::executor::block_on(interruptible(async { Ok(()) }, std::future::pending()));
        assert!(result.is_ok());
    }
}
