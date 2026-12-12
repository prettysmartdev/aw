//! aw layer 4: the `aw` binary. It owns the process: it captures the
//! environment, starts the async runtime, turns Ctrl-C into
//! [`Interrupts`] and hands the arguments to the terminal frontend.
//! Diagnostics go to each session's log, which the engine writes; the
//! binary installs no logger of its own.

use std::process::ExitCode;

use aw_cli::{Interrupts, ProcessEnv};

fn main() -> ExitCode {
    let env = match ProcessEnv::capture() {
        Ok(env) => env,
        Err(error) => return ExitCode::from(aw_cli::current_dir_failed(error)),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => return ExitCode::from(aw_cli::startup_failed(&env, error)),
    };
    let interrupts = Interrupts::default();
    runtime.spawn(watch_ctrl_c(interrupts.clone()));
    let code = runtime.block_on(aw_cli::run(std::env::args_os().collect(), env, interrupts));
    // A line editor or key read may still wait on the terminal.
    runtime.shutdown_background();
    ExitCode::from(code)
}

/// Feeds every Ctrl-C to `interrupts`, until the signal cannot be watched.
async fn watch_ctrl_c(interrupts: Interrupts) {
    while tokio::signal::ctrl_c().await.is_ok() {
        interrupts.press();
    }
}
