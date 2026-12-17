//! Names from the WIT contracts the engine links against.

use aw_data::HookKind;

/// The `aw:hooks` package version this host implements. `aw:host` is at
/// `0.1.1`, named in [`is_provided_import`] and the bindings.
///
/// Versions are semver-compatible when they share their first non-zero
/// number (`0.2.0` and `0.2.1`): Wasmtime links a component's import of
/// either to the host's definition, and finds its exports under either.
/// Functions a later compatible version adds are absent from older
/// components; the graph answers for them.
///
/// `aw:hooks@0.1` is not compatible with `0.2`: `tools.call` returns
/// progress and a result future since `0.2.0`, and `tool-activity` has a
/// `progress` case. Components built against `0.1` are still loaded
/// ([`is_compatible`], [`is_provided_import`]) and linked through an
/// adapter: see [`Contract`].
pub(crate) const HOOKS_VERSION: &str = "0.2.0";

/// The released `aw:hooks` version the host adapts: `wit/released/v0.1.0`.
const ADAPTED_VERSION: &str = "0.1.0";

/// Which `aw:hooks` contract a component was built against. A component
/// names one version of the package in all its imports and exports.
///
/// The host links each hook under the names of its own contract and calls
/// its exports by them, so hooks of both contracts stack in one graph. Only
/// two functions differ, and the graph adapts them (`wit.md` rule 2):
///
/// - `tools.call` returns only the result in `0.1`: a `0.1` tools hook is
///   answered for with an empty progress stream, and a `0.1` caller gets
///   the result once the call's future settles;
/// - `output.notify` takes an `event` whose `tool` activity has no
///   `progress` case in `0.1`: the host never sends a `0.1` output hook
///   progress.
///
/// The adapter changes which functions answer under which names, never
/// which interfaces a component may import: a component of either contract
/// gets exactly the imports [`is_provided_import`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Contract {
    /// [`HOOKS_VERSION`], or a version compatible with it.
    Current,
    /// `aw:hooks@0.1`.
    Adapted,
}

impl Contract {
    /// The contract of a component that imports and exports `names`.
    pub(crate) fn of<'n>(names: impl IntoIterator<Item = &'n str>) -> Self {
        let adapted = names.into_iter().any(|name| {
            name.strip_prefix("aw:hooks/")
                .and_then(|rest| rest.split_once('@'))
                .is_some_and(|(_, version)| version.starts_with("0.1."))
        });
        if adapted { Self::Adapted } else { Self::Current }
    }

    /// The `aw:hooks` version a component of this contract names. Wasmtime
    /// matches it to any compatible version the component was built with.
    pub(crate) fn version(self) -> &'static str {
        match self {
            Self::Current => HOOKS_VERSION,
            Self::Adapted => ADAPTED_VERSION,
        }
    }

    /// The interface a hook of `kind` exports, and that its callers import,
    /// under this contract.
    pub(crate) fn interface(self, kind: HookKind) -> String {
        format!("aw:hooks/{kind}@{}", self.version())
    }

    /// `aw:hooks/types` under this contract.
    pub(crate) fn types(self) -> String {
        format!("aw:hooks/types@{}", self.version())
    }

    /// `interface`, an `aw:hooks` interface at any version, as a component
    /// of this contract names it.
    pub(crate) fn named(self, interface: &str) -> String {
        match interface.split_once('@') {
            Some((path, _)) if path.starts_with("aw:hooks/") => format!("{path}@{}", self.version()),
            _ => interface.to_string(),
        }
    }
}

/// The prefixes of every `aw:hooks` version this host loads components of:
/// those compatible with [`HOOKS_VERSION`], and the `0.1` releases it
/// adapts.
const COMPATIBLE: [&str; 2] = ["0.2.", "0.1."];

/// Whether `version` is an `aw:hooks` version this host loads components of.
fn is_hooks_version(version: &str) -> bool {
    COMPATIBLE.iter().any(|prefix| version.starts_with(prefix))
}

/// The interface a hook of `kind` exports, and that its callers import.
pub(crate) fn interface(kind: HookKind) -> String {
    format!("aw:hooks/{kind}@{HOOKS_VERSION}")
}

/// The interface a hook exports to offer slash commands.
pub(crate) fn commands_interface() -> String {
    format!("aw:hooks/commands@{HOOKS_VERSION}")
}

/// Whether `name`, a component's import or export, is `interface` (as
/// [`interface`] names it) at a version this host is compatible with.
pub(crate) fn is_compatible(name: &str, interface: &str) -> bool {
    match (name.split_once('@'), interface.split_once('@')) {
        (Some((path, version)), Some((wanted, _))) => path == wanted && is_hooks_version(version),
        _ => false,
    }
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
            "turn@0.1.",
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
        return (is_hook || interface == "types") && is_hooks_version(version);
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
        assert_eq!(interface(HookKind::Model), "aw:hooks/model@0.2.0");
    }

    #[test]
    fn a_components_contract_is_the_hooks_version_it_names() {
        assert_eq!(
            Contract::of(["wasi:cli/environment@0.3.0", "aw:hooks/tools@0.2.0"]),
            Contract::Current
        );
        assert_eq!(
            Contract::of(["aw:host/terminal@0.1.0", "aw:hooks/types@0.2.1"]),
            Contract::Current
        );
        assert_eq!(
            Contract::of(["aw:hooks/types@0.1.0", "aw:hooks/output@0.1.0"]),
            Contract::Adapted
        );
        assert_eq!(Contract::of(["aw:hooks/input@0.1.1"]), Contract::Adapted);
        assert_eq!(Contract::of(["aw:host/state@0.1.0"]), Contract::Current);
        assert_eq!(Contract::of([]), Contract::Current);
    }

    #[test]
    fn a_contract_names_interfaces_at_its_own_version() {
        assert_eq!(Contract::Current.interface(HookKind::Tools), interface(HookKind::Tools));
        assert_eq!(Contract::Adapted.interface(HookKind::Tools), "aw:hooks/tools@0.1.0");
        assert_eq!(Contract::Adapted.types(), "aw:hooks/types@0.1.0");
        assert_eq!(
            Contract::Adapted.named("aw:hooks/commands@0.2.0"),
            "aw:hooks/commands@0.1.0"
        );
        assert_eq!(
            Contract::Current.named("aw:hooks/output@0.1.0"),
            "aw:hooks/output@0.2.0"
        );
        assert_eq!(Contract::Adapted.named("aw:host/state@0.1.1"), "aw:host/state@0.1.1");
        assert_eq!(Contract::Adapted.named("aw:hooks/output"), "aw:hooks/output");
    }

    #[test]
    fn earlier_compatible_versions_match() {
        let input = interface(HookKind::Input);
        assert!(is_compatible("aw:hooks/input@0.1.0", &input));
        assert!(is_compatible("aw:hooks/input@0.1.1", &input));
        assert!(is_compatible("aw:hooks/input@0.1.7", &input));
        assert!(is_compatible("aw:hooks/input@0.2.0", &input));
        assert!(is_compatible("aw:hooks/input@0.2.3", &input));
        assert!(!is_compatible("aw:hooks/input@0.3.0", &input));
        assert!(!is_compatible("aw:hooks/input", &input));
        assert!(!is_compatible("aw:hooks/output@0.1.0", &input));
        assert!(!is_compatible("aw:hooks/input@0.1.0", "aw:hooks/input"));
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
            "aw:host/turn@0.1.1",
            "aw:hooks/types@0.1.0",
            "aw:hooks/model@0.1.0",
            "aw:host/terminal@0.1.1",
            "aw:hooks/input@0.1.1",
            "aw:hooks/types@0.2.0",
            "aw:hooks/tools@0.2.0",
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
            "aw:hooks/driver@0.2.0",
            "aw:hooks/tools@0.3.0",
            "aw:host/terminal@0.2.0",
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
