//! aw layer 3: the terminal frontend.
//!
//! Parses the command line with a clap definition projected from the
//! [`CommandCatalogue`](aw_command::CommandCatalogue), runs the command it
//! names and renders progress, results and errors for a terminal or, when a
//! stream is not one, as plain text.

mod ask;
mod console;
mod frontend;
mod live;
mod parse;
mod render;
mod statusline;

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::pin::pin;

use futures::future::{self, Either};

use aw_command::{AwError, ColorChoice, Command, Frontend, GlobalOptions, Interrupts, OutputStyle, ProcessEnv};

use crate::frontend::Terminal;
use crate::parse::{Parsed, parse};
use crate::render::Painter;

/// Runs aw with the process's arguments and environment. Ctrl-C stops a chat
/// turn, or aw with exit code 130 (see [`Interrupts`]). Returns the exit
/// code.
pub fn main() -> u8 {
    let args = std::env::args_os().collect();
    let env = match ProcessEnv::capture() {
        Ok(env) => env,
        Err(error) => return fail(&ProcessEnv::default(), AwError::CurrentDir(error)),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => return fail(&env, AwError::Startup(error)),
    };
    let interrupts = Interrupts::default();
    runtime.spawn(watch_ctrl_c(interrupts.clone()));
    let code = runtime.block_on(run(args, env, interrupts));
    // A line editor or key read may still wait on the terminal.
    runtime.shutdown_background();
    code
}

/// Feeds every Ctrl-C to `interrupts`, until the signal cannot be watched.
async fn watch_ctrl_c(interrupts: Interrupts) {
    while tokio::signal::ctrl_c().await.is_ok() {
        interrupts.press();
    }
}

/// Shows `error` before a command could start and returns its exit code.
fn fail(env: &ProcessEnv, error: AwError) -> u8 {
    let style = OutputStyle::resolve(ColorChoice::Auto, env, std::io::stderr().is_terminal());
    terminal(env, style, style, false).error(&error);
    error.exit_class().code()
}

/// Runs aw with `args` (including the program name) in `env`, stopping early
/// with exit code 130 when `interrupts` says so.
async fn run(args: Vec<OsString>, env: ProcessEnv, interrupts: Interrupts) -> u8 {
    let stdout = std::io::stdout();
    let (out_terminal, err_terminal) = (stdout.is_terminal(), std::io::stderr().is_terminal());
    let invocation = match parse(args) {
        Parsed::Invocation(invocation) => invocation,
        Parsed::Print(text) => {
            let _ = stdout.lock().write_all(text.as_bytes());
            return 0;
        }
        Parsed::Error(message) => return fail(&env, AwError::usage(message)),
    };
    let (options, parsed) = match GlobalOptions::from_invocation(&invocation) {
        Ok(options) => (options, Ok(())),
        Err(error) => (GlobalOptions::default(), Err(error)),
    };
    let out_style = OutputStyle::resolve(options.color, &env, out_terminal);
    let err_style = OutputStyle::resolve(options.color, &env, err_terminal);
    let mut terminal = terminal(&env, out_style, err_style, options.verbose > 0);
    let result = match parsed.and_then(|()| Command::from_invocation(&invocation, &env, &interrupts)) {
        Ok(command) => {
            let work = async {
                match command {
                    Command::Help(text) => {
                        terminal.print(&text);
                        Ok(())
                    }
                    Command::Run(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::FirstRun(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::Init(command) => command.run_with_frontend(&mut terminal).map(drop),
                    Command::Add(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::Check(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::Ls(command) => command.run_with_frontend(&mut terminal).map(drop),
                    Command::New(command) => command.run_with_frontend(&mut terminal).map(drop),
                    Command::Test(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::Inspect(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::Update(command) => command.run_with_frontend(&mut terminal).await.map(drop),
                    Command::Cache(command) => command.run_with_frontend(&mut terminal).map(drop),
                    Command::Explain(command) => command.run_with_frontend(&mut terminal).map(drop),
                }
            };
            interruptible(work, interrupts.forced()).await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            terminal.error(&error);
            error.exit_class().code()
        }
    }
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
