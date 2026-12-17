//! Host-side bindings generated from the WIT packages in `wit/`.

wasmtime::component::bindgen!({
    inline: "
        package aw:engine;

        world host {
            import aw:hooks/types@0.2.0;
            import aw:host/state@0.1.1;
            import aw:host/conversation@0.1.1;
            import aw:host/log@0.1.1;
            import aw:host/terminal@0.1.1;
            import aw:host/process@0.1.1;
            import aw:host/status@0.1.1;
            import aw:host/commands@0.1.1;
            import aw:host/manifest@0.1.1;
            import aw:host/stdio@0.1.1;
            import aw:host/turn@0.1.1;
        }
    ",
    path: ["../../wit/deps/config.wit", "../../wit/aw-hooks", "../../wit/aw-host"],
    imports: {
        "aw:host/process.spawn": store | trappable,
        "aw:host/process.[method]child.take-stdout": store | trappable,
        "aw:host/process.[method]child.take-stderr": store | trappable,
        "aw:host/process.[method]child.kill": trappable,
        "aw:host/process.[method]child.time-limit": trappable,
        "aw:host/process.[method]child.wait": store | trappable,
    },
    with: { "aw:host/process.child": crate::host::Child },
    additional_derives: [serde::Serialize, serde::Deserialize, PartialEq],
});

pub use aw::hooks::types;
pub(crate) use aw::host::{commands, conversation, log, manifest, process, state, status, stdio, terminal, turn};
