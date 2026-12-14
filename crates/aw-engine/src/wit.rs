//! Names from the WIT contracts the engine links against.

use aw_data::HookKind;

/// The `aw:hooks` package version this host implements.
pub(crate) const HOOKS_VERSION: &str = "0.1.0";

/// The interface a hook of `kind` exports, and that its callers import.
pub(crate) fn interface(kind: HookKind) -> String {
    format!("aw:hooks/{kind}@{HOOKS_VERSION}")
}

/// The interface a hook exports to offer slash commands.
pub(crate) fn commands_interface() -> String {
    format!("aw:hooks/commands@{HOOKS_VERSION}")
}

/// Whether an import is one the host provides to every hook.
pub(crate) fn is_provided_import(name: &str) -> bool {
    const WASI_03: &[&str] = &["cli", "clocks", "filesystem", "http", "random", "sockets"];
    if let Some((package, version)) = name.strip_prefix("wasi:").and_then(split_package) {
        return WASI_03.contains(&package) && version.starts_with("0.3.") || name == "wasi:config/store@0.2.0-rc.1";
    }
    if let Some(rest) = name.strip_prefix("aw:host/") {
        return [
            "state@0.1.",
            "conversation@0.1.",
            "log@0.1.",
            "terminal@0.1.",
            "process@0.1.",
            "status@0.1.",
            "commands@0.1.",
            "manifest@0.1.",
            "stdio@0.1.",
        ]
        .iter()
        .any(|prefix| rest.starts_with(prefix));
    }
    if let Some(rest) = name.strip_prefix("aw:hooks/") {
        let Some((interface, version)) = rest.split_once('@') else {
            return false;
        };
        let is_hook = HookKind::ALL
            .iter()
            .any(|kind| *kind != HookKind::Driver && kind.as_str() == interface);
        return (is_hook || interface == "types") && version.starts_with("0.1.");
    }
    false
}

/// Why aw removed the `aw:host` interface `name` imports, if it did. A
/// component importing one fails with its own error rather than as an
/// unknown import, at any version: no adapter provides it.
pub(crate) fn removed_import(name: &str) -> Option<&'static str> {
    let rest = name.strip_prefix("aw:host/")?;
    let interface = rest.split_once('@').map_or(rest, |(interface, _)| interface);
    match interface {
        "grants" => Some("every grant is now enforced by aw, so hooks no longer read their grants"),
        _ => None,
    }
}

/// Whether `name` is a WASI 0.2 import.
pub(crate) fn is_wasi_02(name: &str) -> bool {
    const WASI_02: &[&str] = &["cli", "clocks", "filesystem", "http", "io", "random", "sockets"];
    name.strip_prefix("wasi:")
        .and_then(split_package)
        .is_some_and(|(package, version)| WASI_02.contains(&package) && version.starts_with("0.2."))
}

/// Splits `pkg/interface@version` into the package and the version.
fn split_package(rest: &str) -> Option<(&str, &str)> {
    let (path, version) = rest.split_once('@')?;
    let (package, _) = path.split_once('/')?;
    Some((package, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interfaces_are_versioned() {
        assert_eq!(interface(HookKind::Model), "aw:hooks/model@0.1.0");
    }

    #[test]
    fn provided_imports() {
        for name in [
            "wasi:cli/environment@0.3.0",
            "wasi:http/client@0.3.0",
            "wasi:config/store@0.2.0-rc.1",
            "aw:host/state@0.1.0",
            "aw:host/conversation@0.1.0",
            "aw:host/log@0.1.0",
            "aw:host/terminal@0.1.0",
            "aw:host/process@0.1.0",
            "aw:host/status@0.1.0",
            "aw:host/commands@0.1.0",
            "aw:host/manifest@0.1.0",
            "aw:host/stdio@0.1.0",
            "aw:hooks/types@0.1.0",
            "aw:hooks/model@0.1.0",
        ] {
            assert!(is_provided_import(name), "{name}");
        }
        for name in [
            "wasi:cli/environment@0.2.0",
            "wasi:io/streams@0.2.0",
            "wasi:keyvalue/store@0.2.0",
            "aw:host/process@1.0.0",
            "aw:host/grants@0.1.0",
            "aw:hooks/driver@0.1.0",
            "aw:hooks/commands@0.1.0",
            "aw:hooks/model@1.0.0",
            "example:thing/api",
        ] {
            assert!(!is_provided_import(name), "{name}");
        }
    }

    #[test]
    fn removed_imports() {
        for name in ["aw:host/grants@0.1.0", "aw:host/grants@0.2.0", "aw:host/grants"] {
            assert!(
                removed_import(name).is_some_and(|reason| reason.contains("enforced by aw")),
                "{name}"
            );
        }
        for name in [
            "aw:host/state@0.1.0",
            "aw:hooks/grants@0.1.0",
            "example:host/grants@0.1.0",
        ] {
            assert!(removed_import(name).is_none(), "{name}");
        }
    }

    #[test]
    fn wasi_02_imports() {
        assert!(is_wasi_02("wasi:io/streams@0.2.0"));
        assert!(is_wasi_02("wasi:cli/environment@0.2.6"));
        assert!(!is_wasi_02("wasi:cli/environment@0.3.0"));
        assert!(!is_wasi_02("wasi:config/store@0.2.0-rc.1"));
    }
}
