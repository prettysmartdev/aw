//! aw layer 4: the `aw` binary. It owns the process: it captures the
//! environment, starts the async runtime, turns Ctrl-C (and, on Unix,
//! `SIGHUP`, which reloads the manifest) into [`Interrupts`] and hands the
//! arguments to the terminal frontend. A panic first puts back the
//! terminal state aw changed (progress, title).
//! Diagnostics go to each session's log, which the engine writes; the
//! binary installs no logger of its own.

use std::process::ExitCode;

use aw_cli::{Interrupts, ProcessEnv};

fn main() -> ExitCode {
    // A panic must not leave the terminal showing progress or aw's title.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        aw_cli::reset_terminal();
        report(info);
    }));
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
    #[cfg(unix)]
    runtime.spawn(watch_hang_up(interrupts.clone()));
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

/// Feeds every `SIGHUP` to `interrupts`, which reloads a running agent's
/// manifest at its next turn, until the signal cannot be watched.
#[cfg(unix)]
async fn watch_hang_up(interrupts: Interrupts) {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut hang_ups) = signal(SignalKind::hangup()) else {
        return;
    };
    while hang_ups.recv().await.is_some() {
        interrupts.hang_up();
    }
}
