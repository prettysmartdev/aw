//! aw layer 4: the `aw` binary.

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(aw_cli::main())
}
