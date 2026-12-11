//! Bindings generated from the WIT packages in `wit/`. Nothing here is public
//! API: hooks use the types and functions the rest of the SDK builds on them.

wit_bindgen::generate!({
    world: "aw:sdk/imports",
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
        "wit",
    ],
    with: {
        "aw:hooks/types@0.1.0/hook-error": crate::Error,
        "aw:host/terminal@0.1.0/error": crate::terminal::TerminalError,
    },
    generate_all,
    additional_derives: [PartialEq, serde::Serialize, serde::Deserialize],
});

/// The `aw:hooks/types` interface as the export bindings see it, with the
/// error type the import bindings map to [`crate::Error`].
pub mod types {
    pub use super::aw::hooks::types::*;
    pub use crate::Error as HookError;
}

/// The export bindings of each `aw:hooks` interface, sharing the types above,
/// each with a public macro that `aw::__export!` calls.
pub mod exports {
    pub mod driver {
        wit_bindgen::generate!({
            world: "aw:sdk/driver",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_driver",
            default_bindings_module: "::aw::__private::exports::driver",
        });
    }

    pub mod input {
        wit_bindgen::generate!({
            world: "aw:sdk/input",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_input",
            default_bindings_module: "::aw::__private::exports::input",
        });
    }

    pub mod context {
        wit_bindgen::generate!({
            world: "aw:sdk/context",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_context",
            default_bindings_module: "::aw::__private::exports::context",
        });
    }

    pub mod model {
        wit_bindgen::generate!({
            world: "aw:sdk/model",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_model",
            default_bindings_module: "::aw::__private::exports::model",
        });
    }

    pub mod tools {
        wit_bindgen::generate!({
            world: "aw:sdk/tools",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_tools",
            default_bindings_module: "::aw::__private::exports::tools",
        });
    }

    pub mod gate {
        wit_bindgen::generate!({
            world: "aw:sdk/gate",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_gate",
            default_bindings_module: "::aw::__private::exports::gate",
        });
    }

    pub mod prompt {
        wit_bindgen::generate!({
            world: "aw:sdk/prompt",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_prompt",
            default_bindings_module: "::aw::__private::exports::prompt",
        });
    }

    pub mod output {
        wit_bindgen::generate!({
            world: "aw:sdk/output",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_output",
            default_bindings_module: "::aw::__private::exports::output",
        });
    }

    pub mod lifecycle {
        wit_bindgen::generate!({
            world: "aw:sdk/lifecycle",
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
                "wit",
            ],
            with: { "aw:hooks/types@0.1.0": crate::bindings::types },
            pub_export_macro: true,
            export_macro_name: "export_lifecycle",
            default_bindings_module: "::aw::__private::exports::lifecycle",
        });
    }
}
