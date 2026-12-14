//! Reading what a component is without compiling or running it.

use std::io;
use std::path::{Path, PathBuf};

use aw_data::{ComponentMetadata, Digest, HookKind, METADATA_SECTION, MetadataError};
use wasmparser::{ComponentExternalKind, Parser, Payload};

use crate::wit;

/// A component as aw sees it: which hooks it exports, what it imports and
/// what it asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentInfo {
    /// The file.
    pub path: PathBuf,
    /// The digest of its bytes.
    pub digest: Digest,
    /// Its size in bytes.
    pub size: u64,
    /// The hook interfaces it exports, in kind order.
    pub hooks: Vec<ExportedHook>,
    /// Whether it exports `aw:hooks/commands`, offering slash commands.
    pub commands: bool,
    /// Every interface it imports, in order.
    pub imports: Vec<String>,
    /// Its `aw:metadata`.
    pub metadata: ComponentMetadata,
}

/// One hook interface a component exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportedHook {
    /// The kind.
    pub kind: HookKind,
    /// Whether it also imports the kind, so it calls the next hook of its
    /// stack.
    pub middleware: bool,
}

/// A component could not be inspected.
#[derive(Debug, thiserror::Error)]
pub enum InspectError {
    /// The file does not exist.
    #[error("component {} does not exist", path.display())]
    NotFound {
        /// The file.
        path: PathBuf,
    },
    /// The file could not be read.
    #[error("could not read component {}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The file is not a WebAssembly component.
    #[error("{} is not a WebAssembly component", path.display())]
    NotAComponent {
        /// The file.
        path: PathBuf,
    },
    /// The component targets WASI 0.2.
    #[error("{} targets WASI 0.2 (it imports `{import}`); aw runs WASI 0.3 components only", path.display())]
    Wasi02 {
        /// The file.
        path: PathBuf,
        /// The WASI 0.2 import.
        import: String,
    },
    /// The component's binary is malformed.
    #[error("component {} is not valid", path.display())]
    Invalid {
        /// The file.
        path: PathBuf,
        /// The parser's description.
        #[source]
        source: wasmparser::BinaryReaderError,
    },
    /// Its `aw:metadata` is malformed.
    #[error("component {}: {source}", path.display())]
    Metadata {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        source: MetadataError,
    },
}

impl ComponentInfo {
    /// Reads the component at `path`.
    pub fn read(path: &Path) -> Result<Self, InspectError> {
        let bytes = std::fs::read(path).map_err(|source| match source.kind() {
            io::ErrorKind::NotFound => InspectError::NotFound {
                path: path.to_path_buf(),
            },
            _ => InspectError::Read {
                path: path.to_path_buf(),
                source,
            },
        })?;
        Self::parse(path, &bytes)
    }

    /// Reads a component from its bytes; `path` names it in errors.
    pub fn parse(path: &Path, bytes: &[u8]) -> Result<Self, InspectError> {
        let path = path.to_path_buf();
        if !crate::component_store::is_component(bytes) {
            return Err(InspectError::NotAComponent { path });
        }
        let invalid = |source| InspectError::Invalid {
            path: path.clone(),
            source,
        };
        let contents = Contents::parse(bytes).map_err(invalid)?;
        if let Some(import) = contents.imports.iter().find(|import| wit::is_wasi_02(import)) {
            return Err(InspectError::Wasi02 {
                path,
                import: import.clone(),
            });
        }
        let metadata = ComponentMetadata::parse(contents.metadata.iter().map(Vec::as_slice)).map_err(|source| {
            InspectError::Metadata {
                path: path.clone(),
                source,
            }
        })?;
        let hooks = HookKind::ALL
            .into_iter()
            .filter(|kind| contents.exports(&wit::interface(*kind)))
            .map(|kind| ExportedHook {
                kind,
                middleware: contents.imports(&wit::interface(kind)),
            })
            .collect();
        Ok(Self {
            commands: contents.exports(&wit::commands_interface()),
            path,
            digest: Digest::of(bytes),
            size: bytes.len() as u64,
            hooks,
            imports: contents.imports,
            metadata,
        })
    }

    /// The metadata in `bytes`. Malformed binaries have none; loading them
    /// fails elsewhere.
    pub(crate) fn metadata_of(bytes: &[u8]) -> Result<ComponentMetadata, MetadataError> {
        match Contents::parse(bytes) {
            Ok(contents) => ComponentMetadata::parse(contents.metadata.iter().map(Vec::as_slice)),
            Err(_) => Ok(ComponentMetadata::default()),
        }
    }

    /// The `aw:hooks` package version the component's hook interfaces are
    /// from, as this host implements it.
    pub fn hooks_version() -> &'static str {
        wit::HOOKS_VERSION
    }
}

/// The parts of a component binary aw reads.
#[derive(Default)]
struct Contents {
    imports: Vec<String>,
    exports: Vec<String>,
    metadata: Vec<Vec<u8>>,
}

impl Contents {
    /// Whether the component exports `interface`, at a compatible version.
    fn exports(&self, interface: &str) -> bool {
        self.exports.iter().any(|name| wit::is_compatible(name, interface))
    }

    /// Whether the component imports `interface`, at a compatible version.
    fn imports(&self, interface: &str) -> bool {
        self.imports.iter().any(|name| wit::is_compatible(name, interface))
    }

    /// Reads the outer component's instance imports and exports, and the
    /// `aw:metadata` sections of every nested module.
    fn parse(bytes: &[u8]) -> Result<Self, wasmparser::BinaryReaderError> {
        let mut contents = Self::default();
        let mut depth = 0usize;
        for payload in Parser::new(0).parse_all(bytes) {
            match payload? {
                Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => depth += 1,
                Payload::End(_) => depth = depth.saturating_sub(1),
                Payload::ComponentImportSection(reader) if depth == 0 => {
                    for import in reader {
                        contents.imports.push(import?.name.full_name().into_owned());
                    }
                }
                Payload::ComponentExportSection(reader) if depth == 0 => {
                    for export in reader {
                        let export = export?;
                        if export.kind == ComponentExternalKind::Instance {
                            contents.exports.push(export.name.full_name().into_owned());
                        }
                    }
                }
                Payload::CustomSection(section) if section.name() == METADATA_SECTION => {
                    contents.metadata.push(section.data().to_vec());
                }
                _ => {}
            }
        }
        Ok(contents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_components_are_refused() {
        let error = ComponentInfo::parse(Path::new("x.wasm"), b"\0asm\x01\x00\x00\x00").unwrap_err();
        assert!(matches!(error, InspectError::NotAComponent { .. }));
    }

    #[test]
    fn components_list_hooks_imports_and_metadata() {
        let wat = r#"
            (component
                (import "aw:hooks/types@0.1.0" (instance))
                (import "aw:hooks/model@0.1.0" (instance))
                (core module $m
                    (@custom "aw:metadata" "{\"permissions\":{\"http\":[\"api.example.com:443\"]}}")
                )
                (instance $model)
                (export "aw:hooks/model@0.1.0" (instance $model))
            )
        "#;
        let bytes = wat::parse_str(wat).unwrap();
        let info = ComponentInfo::parse(Path::new("m.wasm"), &bytes).unwrap();
        assert_eq!(
            info.hooks,
            [ExportedHook {
                kind: HookKind::Model,
                middleware: true
            }]
        );
        assert_eq!(info.imports, ["aw:hooks/types@0.1.0", "aw:hooks/model@0.1.0"]);
        assert_eq!(info.metadata.permissions[0].to_string(), "http api.example.com:443");
    }

    #[test]
    fn wasi_02_components_are_refused() {
        let bytes = wat::parse_str(r#"(component (import "wasi:io/streams@0.2.0" (instance)))"#).unwrap();
        let error = ComponentInfo::parse(Path::new("old.wasm"), &bytes).unwrap_err();
        assert!(matches!(error, InspectError::Wasi02 { import, .. } if import == "wasi:io/streams@0.2.0"));
    }
}
