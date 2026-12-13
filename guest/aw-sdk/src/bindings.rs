//! Bindings generated from the WIT packages in `wit/`. Nothing here is public
//! API: hooks use the types and functions the rest of the SDK builds on them,
//! which convert to and from these at the boundary.

wit_bindgen::generate!({
    world: "aw:worlds/hook",
    path: [
        "../../wit/deps/clocks.wit",
        "../../wit/deps/random.wit",
        "../../wit/deps/filesystem.wit",
        "../../wit/deps/sockets.wit",
        "../../wit/deps/cli.wit",
        "../../wit/deps/http.wit",
        "../../wit/deps/config.wit",
        "../../wit/aw-hooks",
        "../../wit/aw-host",
        "../../wit/aw-worlds",
    ],
    with: {
        "aw:hooks/types@0.1.0/hook-error": crate::Error,
        "aw:host/terminal@0.1.0/error": crate::terminal::TerminalError,
    },
    generate_all,
});

/// The `aw:hooks/types` interface as the export bindings see it, with the
/// error type the import bindings map to [`crate::Error`].
pub mod types {
    pub use super::aw::hooks::types::*;
    pub use crate::Error as HookError;
}

/// The export bindings of one `aw:worlds` world, sharing the import bindings
/// above, with a public macro that `aw::__export!` calls.
macro_rules! exports {
    ($module:ident, $world:tt, $macro:tt, $path:tt) => {
        pub mod $module {
            wit_bindgen::generate!({
                world: $world,
                path: [
                    "../../wit/deps/clocks.wit",
                    "../../wit/deps/random.wit",
                    "../../wit/deps/filesystem.wit",
                    "../../wit/deps/sockets.wit",
                    "../../wit/deps/cli.wit",
                    "../../wit/deps/http.wit",
                    "../../wit/deps/config.wit",
                    "../../wit/aw-hooks",
                    "../../wit/aw-host",
                    "../../wit/aw-worlds",
                ],
                with: {
                    "wasi:cli/environment@0.3.0": crate::bindings::wasi::cli::environment,
                    "wasi:cli/exit@0.3.0": crate::bindings::wasi::cli::exit,
                    "wasi:cli/types@0.3.0": crate::bindings::wasi::cli::types,
                    "wasi:cli/stdin@0.3.0": crate::bindings::wasi::cli::stdin,
                    "wasi:cli/stdout@0.3.0": crate::bindings::wasi::cli::stdout,
                    "wasi:cli/stderr@0.3.0": crate::bindings::wasi::cli::stderr,
                    "wasi:cli/terminal-input@0.3.0": crate::bindings::wasi::cli::terminal_input,
                    "wasi:cli/terminal-output@0.3.0": crate::bindings::wasi::cli::terminal_output,
                    "wasi:cli/terminal-stdin@0.3.0": crate::bindings::wasi::cli::terminal_stdin,
                    "wasi:cli/terminal-stdout@0.3.0": crate::bindings::wasi::cli::terminal_stdout,
                    "wasi:cli/terminal-stderr@0.3.0": crate::bindings::wasi::cli::terminal_stderr,
                    "wasi:clocks/types@0.3.0": crate::bindings::wasi::clocks::types,
                    "wasi:clocks/monotonic-clock@0.3.0": crate::bindings::wasi::clocks::monotonic_clock,
                    "wasi:clocks/system-clock@0.3.0": crate::bindings::wasi::clocks::system_clock,
                    "wasi:filesystem/types@0.3.0": crate::bindings::wasi::filesystem::types,
                    "wasi:filesystem/preopens@0.3.0": crate::bindings::wasi::filesystem::preopens,
                    "wasi:sockets/types@0.3.0": crate::bindings::wasi::sockets::types,
                    "wasi:sockets/ip-name-lookup@0.3.0": crate::bindings::wasi::sockets::ip_name_lookup,
                    "wasi:random/random@0.3.0": crate::bindings::wasi::random::random,
                    "wasi:random/insecure@0.3.0": crate::bindings::wasi::random::insecure,
                    "wasi:random/insecure-seed@0.3.0": crate::bindings::wasi::random::insecure_seed,
                    "wasi:http/types@0.3.0": crate::bindings::wasi::http::types,
                    "wasi:http/client@0.3.0": crate::bindings::wasi::http::client,
                    "wasi:config/store@0.2.0-rc.1": crate::bindings::wasi::config::store,
                    "aw:host/state@0.1.0": crate::bindings::aw::host::state,
                    "aw:host/conversation@0.1.0": crate::bindings::aw::host::conversation,
                    "aw:host/log@0.1.0": crate::bindings::aw::host::log,
                    "aw:host/terminal@0.1.0": crate::bindings::aw::host::terminal,
                    "aw:host/process@0.1.0": crate::bindings::aw::host::process,
                    "aw:host/status@0.1.0": crate::bindings::aw::host::status,
                    "aw:host/commands@0.1.0": crate::bindings::aw::host::commands,
                    "aw:host/manifest@0.1.0": crate::bindings::aw::host::manifest,
                    "aw:host/stdio@0.1.0": crate::bindings::aw::host::stdio,
                    "aw:host/grants@0.1.0": crate::bindings::aw::host::grants,
                    "aw:hooks/types@0.1.0": crate::bindings::types,
                    "aw:hooks/input@0.1.0": crate::bindings::aw::hooks::input,
                    "aw:hooks/context@0.1.0": crate::bindings::aw::hooks::context,
                    "aw:hooks/model@0.1.0": crate::bindings::aw::hooks::model,
                    "aw:hooks/tools@0.1.0": crate::bindings::aw::hooks::tools,
                    "aw:hooks/gate@0.1.0": crate::bindings::aw::hooks::gate,
                    "aw:hooks/prompt@0.1.0": crate::bindings::aw::hooks::prompt,
                    "aw:hooks/output@0.1.0": crate::bindings::aw::hooks::output,
                },
                pub_export_macro: true,
                export_macro_name: $macro,
                default_bindings_module: $path,
            });
        }
    };
}

/// The export bindings of each hook kind's world.
pub mod exports {
    exports!(
        driver,
        "aw:worlds/driver",
        "export_driver",
        "::aw::__private::exports::driver"
    );
    exports!(
        input,
        "aw:worlds/input",
        "export_input",
        "::aw::__private::exports::input"
    );
    exports!(
        context,
        "aw:worlds/context",
        "export_context",
        "::aw::__private::exports::context"
    );
    exports!(
        model,
        "aw:worlds/model",
        "export_model",
        "::aw::__private::exports::model"
    );
    exports!(
        tools,
        "aw:worlds/tools",
        "export_tools",
        "::aw::__private::exports::tools"
    );
    exports!(gate, "aw:worlds/gate", "export_gate", "::aw::__private::exports::gate");
    exports!(
        prompt,
        "aw:worlds/prompt",
        "export_prompt",
        "::aw::__private::exports::prompt"
    );
    exports!(
        output,
        "aw:worlds/output",
        "export_output",
        "::aw::__private::exports::output"
    );
    exports!(
        commands,
        "aw:worlds/commands",
        "export_commands",
        "::aw::__private::exports::commands"
    );
}
