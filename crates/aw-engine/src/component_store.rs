//! Loading components: digest checks against the manifest and the lock,
//! WASI 0.3 and contract checks, and the compile cache.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aw_data::manifest::SourceRef;
use aw_data::{ComponentMetadata, Digest, HookOrigin, Lockfile, ResolvedHook, ResolvedManifest};
use wasmtime::component::Component;
use wasmtime::component::types::ComponentItem;

use crate::error::{EngineError, HookRef, PinnedBy};
use crate::inspect::ComponentInfo;
use crate::runtime::Runtime;
use crate::wit;

/// How [`ComponentStore::prepare`] treats digests in the lock file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockPolicy {
    /// Pinned digests must match; components not yet pinned are pinned.
    Verify,
    /// Every component is pinned to its current digest (`aw update`).
    Repin,
}

/// Told about slow work while components are prepared.
pub trait FetchObserver {
    /// Compilation of the component of hook `hook` started.
    fn compiling(&mut self, hook: &str);
    /// Compilation of the component of hook `hook` finished.
    fn compiled(&mut self, hook: &str, elapsed: Duration);
}

/// Ignores every notification.
impl FetchObserver for () {
    fn compiling(&mut self, _hook: &str) {}
    fn compiled(&mut self, _hook: &str, _elapsed: Duration) {}
}

/// Loads, checks and compiles components, caching compiled code under the
/// aw home's cache so every manifest shares it.
pub struct ComponentStore {
    runtime: Runtime,
    compiled_dir: PathBuf,
}

/// The components of a manifest, ready to link.
pub struct Prepared {
    components: BTreeMap<String, Component>,
    metadata: BTreeMap<String, ComponentMetadata>,
    lock_changed: bool,
    compiled: usize,
}

impl Prepared {
    /// The component of hook `name`.
    pub(crate) fn component(&self, name: &str) -> Option<&Component> {
        self.components.get(name)
    }

    /// The `aw:metadata` of hook `name`'s component.
    pub fn metadata(&self, name: &str) -> Option<&ComponentMetadata> {
        self.metadata.get(name)
    }

    /// Whether the lock file gained, lost or changed a pin.
    pub fn lock_changed(&self) -> bool {
        self.lock_changed
    }

    /// How many components were compiled rather than loaded from the cache.
    pub fn compiled(&self) -> usize {
        self.compiled
    }
}

impl ComponentStore {
    /// A store caching compiled code in `compiled_dir`.
    pub fn new(runtime: &Runtime, compiled_dir: impl Into<PathBuf>) -> Self {
        Self {
            runtime: runtime.clone(),
            compiled_dir: compiled_dir.into(),
        }
    }

    /// Loads every hook of `manifest`, checking digests against `lock` and
    /// updating it as `policy` says.
    pub fn prepare(
        &self,
        manifest: &ResolvedManifest,
        lock: &mut Lockfile,
        policy: LockPolicy,
        observer: &mut dyn FetchObserver,
    ) -> Result<Prepared, EngineError> {
        let before = lock.clone();
        let mut by_digest: BTreeMap<Digest, Component> = BTreeMap::new();
        let mut prepared = Prepared {
            components: BTreeMap::new(),
            metadata: BTreeMap::new(),
            lock_changed: false,
            compiled: 0,
        };
        for hook in manifest.hooks() {
            let SourceRef::Path { written, resolved } = &hook.source;
            let bytes = read(hook, resolved)?;
            let digest = Digest::of(&bytes);
            check_pins(hook, written, &digest, lock, policy)?;
            lock.set(&hook.name, written, digest);
            let component = match by_digest.get(&digest) {
                Some(component) => component.clone(),
                None => {
                    if !is_component(&bytes) {
                        return Err(EngineError::NotAComponent {
                            hook: HookRef::of(hook),
                            path: resolved.clone(),
                        });
                    }
                    let (component, compiled) = self.load(hook, &bytes, &digest, observer)?;
                    prepared.compiled += usize::from(compiled);
                    by_digest.insert(digest, component.clone());
                    component
                }
            };
            self.check_contract(hook, &component)?;
            let metadata = ComponentInfo::metadata_of(&bytes).map_err(|source| EngineError::InvalidMetadata {
                hook: HookRef::of(hook),
                source,
            })?;
            prepared.metadata.insert(hook.name.clone(), metadata);
            prepared.components.insert(hook.name.clone(), component);
        }
        lock.retain(manifest.hooks().iter().map(|hook| hook.name.as_str()));
        prepared.lock_changed = *lock != before;
        Ok(prepared)
    }

    /// The component from the cache, or compiled and cached. Returns whether
    /// it was compiled.
    fn load(
        &self,
        hook: &ResolvedHook,
        bytes: &[u8],
        digest: &Digest,
        observer: &mut dyn FetchObserver,
    ) -> Result<(Component, bool), EngineError> {
        let engine = self.runtime.engine();
        let cached = self
            .compiled_dir
            .join(format!("{digest}-{}.cwasm", self.runtime.engine_hash()));
        aw_data::create_private_dir(&self.compiled_dir).map_err(|source| EngineError::Write {
            path: self.compiled_dir.clone(),
            source,
        })?;
        if cached.is_file() {
            // SAFETY: deserializing runs the file's native code outside the
            // sandbox, unchecked: a crafted file runs anything as the user,
            // and failing to deserialize protects against nothing. The
            // invariant is that only the user can write the compiled cache,
            // so whoever could plant a file could already run code as the
            // user. aw keeps the directory owner-only (0700 on Unix); a cache
            // on a shared or synced location, or one another account can
            // write, breaks the invariant. The file name carries the digest
            // and the engine hash, so aw only loads code it compiled from
            // these bytes with this configuration. Rejected alternative:
            // compiling every component on every start, which costs seconds
            // per run.
            #[allow(unsafe_code)]
            if let Ok(component) = unsafe { Component::deserialize_file(engine, &cached) } {
                return Ok((component, false));
            }
        }
        observer.compiling(&hook.name);
        let started = Instant::now();
        let component = Component::new(engine, bytes).map_err(|source| EngineError::InvalidComponent {
            hook: HookRef::of(hook),
            source,
        })?;
        let serialized = component.serialize().map_err(|source| EngineError::InvalidComponent {
            hook: HookRef::of(hook),
            source,
        })?;
        aw_data::write_atomic(&cached, &serialized).map_err(|source| EngineError::Write {
            path: cached.clone(),
            source,
        })?;
        observer.compiled(&hook.name, started.elapsed());
        Ok((component, true))
    }

    /// Checks that the component targets WASI 0.3, imports only what aw
    /// provides and exports its kind's interface.
    fn check_contract(&self, hook: &ResolvedHook, component: &Component) -> Result<(), EngineError> {
        let engine = self.runtime.engine();
        let ty = component.component_type();
        for (name, _) in ty.imports(engine) {
            if wit::is_wasi_02(name) {
                return Err(EngineError::Wasi02 {
                    hook: HookRef::of(hook),
                    import: name.to_string(),
                });
            }
        }
        for (name, _) in ty.imports(engine) {
            if !wit::is_provided_import(name) {
                return Err(EngineError::UnsupportedImport {
                    hook: HookRef::of(hook),
                    import: name.to_string(),
                });
            }
        }
        let interface = wit::interface(hook.kind);
        let exported = ty
            .exports(engine)
            .any(|(name, item)| name == interface && matches!(item.ty, ComponentItem::ComponentInstance(_)));
        if !exported {
            return Err(EngineError::MissingExport {
                hook: HookRef::of(hook),
                kind: hook.kind,
                interface,
            });
        }
        Ok(())
    }
}

fn read(hook: &ResolvedHook, path: &Path) -> Result<Vec<u8>, EngineError> {
    std::fs::read(path).map_err(|source| match source.kind() {
        io::ErrorKind::NotFound => EngineError::ComponentNotFound {
            hook: HookRef::of(hook),
            path: path.to_path_buf(),
        },
        _ => EngineError::ComponentRead {
            hook: HookRef::of(hook),
            path: path.to_path_buf(),
            source,
        },
    })
}

/// Checks `digest` against the manifest's or release's `sha256` and, when
/// verifying, against the lock.
fn check_pins(
    hook: &ResolvedHook,
    source: &str,
    digest: &Digest,
    lock: &Lockfile,
    policy: LockPolicy,
) -> Result<(), EngineError> {
    let mismatch = |expected: &Digest, pinned_by| EngineError::DigestMismatch {
        hook: HookRef::of(hook),
        expected: *expected,
        actual: *digest,
        pinned_by,
    };
    if let Some(expected) = &hook.sha256
        && expected != digest
    {
        let pinned_by = match hook.origin {
            HookOrigin::Manifest(_) => PinnedBy::Manifest,
            HookOrigin::Default => PinnedBy::Release,
        };
        return Err(mismatch(expected, pinned_by));
    }
    if policy == LockPolicy::Verify
        && let Some(expected) = lock.pin(&hook.name, source)
        && expected != digest
    {
        return Err(mismatch(expected, PinnedBy::Lock));
    }
    Ok(())
}

/// Whether `bytes` start with the component binary header rather than a core
/// module's or something else entirely.
pub(crate) fn is_component(bytes: &[u8]) -> bool {
    const MAGIC: &[u8] = b"\0asm";
    const COMPONENT_VERSION: &[u8] = &[0x0d, 0x00, 0x01, 0x00];
    bytes.len() >= 8 && &bytes[..4] == MAGIC && &bytes[4..8] == COMPONENT_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_header() {
        assert!(is_component(b"\0asm\x0d\x00\x01\x00rest"));
        assert!(!is_component(b"\0asm\x01\x00\x00\x00"));
        assert!(!is_component(b"not wasm"));
        assert!(!is_component(b""));
    }
}
