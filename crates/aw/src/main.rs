//! aw layer 4: the `aw` binary. It owns the process: it captures the
//! environment, starts the async runtime, turns Ctrl-C (and, on Unix,
//! `SIGHUP`, which reloads the manifest, and `SIGTERM`, which ends a stdio
//! session cleanly) into [`Interrupts`] and hands the
//! arguments to the terminal frontend. A panic first puts back the
//! terminal state aw changed (progress, title) and reports the error to it
//! (OSC 7501).
//! Diagnostics go to each session's log, which the engine writes; the
//! binary installs no logger of its own.

use std::process::ExitCode;

use aw_cli::{Interrupts, ProcessEnv, SessionEnd};

fn main() -> ExitCode {
    // A panic must not leave the terminal showing progress, aw's title or
    // a status that says it works.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        aw_cli::reset_terminal(SessionEnd::Failed);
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
    #[cfg(unix)]
    watch_signals(&runtime, &interrupts);
    #[cfg(not(unix))]
    runtime.spawn(watch_ctrl_c(interrupts.clone()));
    let code = runtime.block_on(aw_cli::run(std::env::args_os().collect(), env, interrupts));
    // A line editor or key read may still wait on the terminal.
    runtime.shutdown_background();
    ExitCode::from(code)
}

/// Feeds every Ctrl-C to `interrupts`, until the signal cannot be watched.
#[cfg(not(unix))]
async fn watch_ctrl_c(interrupts: Interrupts) {
    while tokio::signal::ctrl_c().await.is_ok() {
        interrupts.press();
    }
}

/// Feeds every Ctrl-C (`SIGINT`) and `SIGTERM` to `interrupts`, and every
/// `SIGHUP`, which reloads a running agent's manifest at its next turn. On
/// `SIGTERM` a stdio session (`aw -s`) ends cleanly, as at the end of its
/// input; any other run ends as on Ctrl-C, with the terminal put back.
///
/// The signals are watched once this returns, before the command starts, so
/// one that comes early never ends aw without that.
#[cfg(unix)]
fn watch_signals(runtime: &tokio::runtime::Runtime, interrupts: &Interrupts) {
    use tokio::signal::unix::{SignalKind, signal};
    type Tell = fn(&Interrupts);
    let _in_runtime = runtime.enter();
    let watched: [(SignalKind, Tell); 3] = [
        (SignalKind::interrupt(), Interrupts::press),
        (SignalKind::terminate(), Interrupts::terminate),
        (SignalKind::hangup(), Interrupts::hang_up),
    ];
    for (kind, tell) in watched {
        // One that cannot be watched keeps its default effect.
        let Ok(mut signals) = signal(kind) else { continue };
        let interrupts = interrupts.clone();
        runtime.spawn(async move {
            while signals.recv().await.is_some() {
                tell(&interrupts);
            }
        });
    }
}
