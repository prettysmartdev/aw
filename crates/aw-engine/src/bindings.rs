//! Host-side bindings generated from the WIT packages in `wit/`.

wasmtime::component::bindgen!({
    inline: "
        package aw:engine;

        world host {
            import aw:hooks/types@0.1.0;
            import aw:host/state@0.1.0;
            import aw:host/log@0.1.0;
            import aw:host/terminal@0.1.0;
        }
    ",
    path: ["../../wit/deps/config.wit", "../../wit/aw-host", "../../wit/aw-hooks"],
    additional_derives: [serde::Serialize, serde::Deserialize, PartialEq],
});

pub use aw::hooks::types;
pub(crate) use aw::host::{log, state, terminal};
