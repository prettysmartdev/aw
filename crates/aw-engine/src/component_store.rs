//! Loading components: fetching from registries, digest checks against the
//! manifest, the release and the lock, WASI 0.3 and contract checks, and the
//! compile cache.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aw_data::manifest::SourceRef;
use aw_data::{
    ComponentMetadata, Digest, HookKind, HookOrigin, Lockfile, OciReference, RegistryAuth, ResolvedHook,
    ResolvedManifest, RolePaths,
};
use wasmtime::component::Component;
use wasmtime::component::types::ComponentItem;

use crate::error::{EngineError, FetchError, FetchFailure, HookRef, PinnedBy};
use crate::inspect::ComponentInfo;
use crate::oci::{self, Attempt, BlobCache, OciClient, Report};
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

/// Told about slow work while components are prepared. Each call names its
/// subject: a registry source as written, such as `aw:tools-fs@0.2`, or the
/// hook a local component is for.
pub trait FetchObserver {
    /// Fetching `subject` from its registry started.
    fn fetching(&mut self, subject: &str);
    /// `received` bytes of `subject`'s `size` have arrived.
    fn received(&mut self, subject: &str, received: u64, size: Option<u64>);
    /// An attempt to fetch `subject` failed, and attempt `attempt` of
    /// `attempts` starts.
    fn retrying(&mut self, subject: &str, attempt: u32, attempts: u32);
    /// Fetching `subject` finished: `downloaded` bytes came over the network,
    /// or none when the registry named bytes already cached.
    fn fetched(&mut self, subject: &str, downloaded: Option<u64>, elapsed: Duration);
    /// Compilation of `subject` started.
    fn compiling(&mut self, subject: &str);
    /// Compilation of `subject` finished.
    fn compiled(&mut self, subject: &str, elapsed: Duration);
}

/// Ignores every notification.
impl FetchObserver for () {
    fn fetching(&mut self, _subject: &str) {}
    fn received(&mut self, _subject: &str, _received: u64, _size: Option<u64>) {}
    fn retrying(&mut self, _subject: &str, _attempt: u32, _attempts: u32) {}
    fn fetched(&mut self, _subject: &str, _downloaded: Option<u64>, _elapsed: Duration) {}
    fn compiling(&mut self, _subject: &str) {}
    fn compiled(&mut self, _subject: &str, _elapsed: Duration) {}
}

/// Loads, fetches, checks and compiles components. Fetched components are
/// cached by digest and compiled code by digest and engine, under the aw
/// home's cache, so every manifest shares them.
pub struct ComponentStore {
    runtime: Runtime,
    compiled_dir: PathBuf,
    blobs: BlobCache,
    auth: RegistryAuth,
}

/// A component fetched from a registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedComponent {
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Their digest, checked against them.
    pub digest: Digest,
    /// Where they are cached.
    pub path: PathBuf,
    /// Whether they came over the network rather than from the cache.
    pub downloaded: bool,
}

/// What [`ComponentStore::prune`] or [`ComponentStore::clean`] removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removed {
    /// Files removed.
    pub files: usize,
    /// Their size in bytes.
    pub bytes: u64,
}

/// The components of a manifest, ready to link.
pub struct Prepared {
    components: BTreeMap<String, Component>,
    metadata: BTreeMap<String, ComponentMetadata>,
    digests: BTreeMap<String, Digest>,
    commands: std::collections::BTreeSet<String>,
    lock_changed: bool,
    fetched: usize,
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

    /// The digest of hook `name`'s component.
    pub fn digest(&self, name: &str) -> Option<&Digest> {
        self.digests.get(name)
    }

    /// Whether hook `name`'s component exports `aw:hooks/commands`.
    pub fn exports_commands(&self, name: &str) -> bool {
        self.commands.contains(name)
    }

    /// Whether the lock file gained, lost or changed a pin.
    pub fn lock_changed(&self) -> bool {
        self.lock_changed
    }

    /// How many components were downloaded rather than found in the cache.
    pub fn fetched(&self) -> usize {
        self.fetched
    }

    /// How many components were compiled rather than loaded from the cache.
    pub fn compiled(&self) -> usize {
        self.compiled
    }
}

impl ComponentStore {
    /// A store keeping fetched and compiled components in `paths`' cache.
    pub fn new(runtime: &Runtime, paths: &RolePaths) -> Self {
        Self {
            runtime: runtime.clone(),
            compiled_dir: paths.compiled_dir(),
            blobs: BlobCache::new(paths.blobs_dir()),
            auth: RegistryAuth::default(),
        }
    }

    /// Removes compiled code this engine cannot load, which other versions
    /// of aw compiled, and downloads that never finished. Fetched components
    /// stay: they are still usable.
    pub fn prune(&self) -> Result<Removed, EngineError> {
        let usable = format!("-{}.cwasm", self.runtime.engine_hash());
        self.remove(|name| (name.ends_with(".cwasm") && !name.ends_with(&usable)) || name.ends_with(".partial"))
    }

    /// Removes every compiled component and every fetched one; the next run
    /// fetches and compiles what it needs again.
    pub fn clean(&self) -> Result<Removed, EngineError> {
        self.remove(|_| true)
    }

    /// Removes the files of the compiled and fetched caches whose names
    /// `removed` picks.
    fn remove(&self, removed: impl Fn(&str) -> bool) -> Result<Removed, EngineError> {
        let mut outcome = Removed::default();
        for dir in [self.compiled_dir.as_path(), self.blobs.dir()] {
            let entries = match std::fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(EngineError::Read {
                        path: dir.to_path_buf(),
                        source,
                    });
                }
            };
            for entry in entries {
                let entry = entry.map_err(|source| EngineError::Read {
                    path: dir.to_path_buf(),
                    source,
                })?;
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if !entry.file_type().is_ok_and(|kind| kind.is_file()) || !removed(&name) {
                    continue;
                }
                let bytes = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                std::fs::remove_file(&path).map_err(|source| EngineError::Write { path, source })?;
                outcome.files += 1;
                outcome.bytes += bytes;
            }
        }
        Ok(outcome)
    }

    /// Sends `auth`'s credentials to their registries.
    pub fn registry_auth(mut self, auth: RegistryAuth) -> Self {
        self.auth = auth;
        self
    }

    /// Loads every hook of `manifest`, fetching registry components first,
    /// checking digests against the manifest, the release and `lock`, and
    /// updating `lock` as `policy` says. Only manifest entries are locked:
    /// default hooks are pinned by the release.
    ///
    /// Each hook joins the stacks of every kind its component exports,
    /// narrowed by the manifest's `kind`; the kinds are bound into
    /// `manifest` (see [`ResolvedManifest::bind_kinds`]).
    pub async fn prepare(
        &self,
        manifest: &mut ResolvedManifest,
        lock: &mut Lockfile,
        policy: LockPolicy,
        observer: &mut dyn FetchObserver,
    ) -> Result<Prepared, EngineError> {
        let before = lock.clone();
        manifest
            .check_plugins(lock, policy == LockPolicy::Verify)
            .map_err(|error| EngineError::Manifest(Box::new(error)))?;
        let mut kinds = BTreeMap::new();
        let (mut fetched, downloads) = self.fetch_all(manifest, lock, policy, observer).await?;
        let mut by_digest: BTreeMap<Digest, Component> = BTreeMap::new();
        let mut prepared = Prepared {
            components: BTreeMap::new(),
            metadata: BTreeMap::new(),
            digests: BTreeMap::new(),
            commands: std::collections::BTreeSet::new(),
            lock_changed: false,
            fetched: downloads,
            compiled: 0,
        };
        for hook in manifest.hooks() {
            // The digest is always that of these very bytes: a fetched
            // component's was computed from them when they were read.
            let (bytes, digest, path) = match &hook.source {
                SourceRef::Path { resolved, .. } => {
                    let bytes = read(hook, resolved)?;
                    let digest = Digest::of(&bytes);
                    (Arc::new(bytes), digest, resolved.clone())
                }
                SourceRef::Oci { .. } => {
                    let component = fetched
                        .remove(&hook.name)
                        .ok_or_else(|| EngineError::ComponentNotFound {
                            hook: HookRef::of(hook),
                            path: self.blobs.dir().to_path_buf(),
                        })?;
                    (Arc::new(component.bytes), component.digest, component.path)
                }
            };
            check_pins(hook, &digest, lock, policy)?;
            if matches!(hook.origin, HookOrigin::Manifest(_)) {
                lock.set(&hook.name, hook.source.written(), digest);
            }
            let component = match by_digest.get(&digest) {
                Some(component) => component.clone(),
                None => {
                    if !is_component(&bytes) {
                        return Err(EngineError::NotAComponent {
                            hook: HookRef::of(hook),
                            path,
                        });
                    }
                    let (component, compiled) = self.load(hook, &bytes, &digest, observer).await?;
                    prepared.compiled += usize::from(compiled);
                    by_digest.insert(digest, component.clone());
                    component
                }
            };
            let (hook_kinds, commands) = self.check_contract(hook, &component)?;
            kinds.insert(hook.name.clone(), hook_kinds);
            if commands {
                prepared.commands.insert(hook.name.clone());
            }
            let metadata = ComponentInfo::metadata_of(&bytes).map_err(|source| EngineError::InvalidMetadata {
                hook: HookRef::of(hook),
                source,
            })?;
            prepared.metadata.insert(hook.name.clone(), metadata);
            prepared.digests.insert(hook.name.clone(), digest);
            prepared.components.insert(hook.name.clone(), component);
        }
        lock.retain(
            manifest
                .hooks()
                .iter()
                .filter(|hook| matches!(hook.origin, HookOrigin::Manifest(_)))
                .map(|hook| hook.name.as_str()),
        );
        prepared.lock_changed = *lock != before;
        manifest
            .bind_kinds(&kinds)
            .map_err(|error| EngineError::Manifest(Box::new(error)))?;
        Ok(prepared)
    }

    /// Fetches the component `reference` names now, as `aw add` does before
    /// any hook uses it. `written` is the source as the user wrote it.
    pub async fn fetch(
        &self,
        reference: &OciReference,
        written: &str,
        observer: &mut dyn FetchObserver,
    ) -> Result<FetchedComponent, EngineError> {
        let observer = RefCell::new(observer);
        self.fetch_one(reference, None, written, None, &observer).await
    }

    /// Fetches every registry component `manifest` uses, at once. Returns
    /// them by hook name, with how many were downloaded.
    async fn fetch_all(
        &self,
        manifest: &ResolvedManifest,
        lock: &Lockfile,
        policy: LockPolicy,
        observer: &mut dyn FetchObserver,
    ) -> Result<(BTreeMap<String, FetchedComponent>, usize), EngineError> {
        // Hooks sharing a source and pin share one fetch.
        let mut wanted: Vec<(&OciReference, Option<Digest>, Vec<&ResolvedHook>)> = Vec::new();
        for hook in manifest.hooks() {
            let SourceRef::Oci { reference, .. } = &hook.source else {
                continue;
            };
            let pinned = pinned(hook, lock, policy)?;
            match wanted
                .iter_mut()
                .find(|(other, other_pin, _)| *other == reference && *other_pin == pinned)
            {
                Some((_, _, hooks)) => hooks.push(hook),
                None => wanted.push((reference, pinned, vec![hook])),
            }
        }
        let observer = RefCell::new(observer);
        let fetches = wanted.iter().map(|(reference, pinned, hooks)| {
            let first = hooks.first().copied();
            let subject = first.map_or("", |hook| hook.source.written());
            self.fetch_one(reference, *pinned, subject, first, &observer)
        });
        let results = futures::future::join_all(fetches).await;
        let mut fetched = BTreeMap::new();
        let mut downloads = 0;
        for ((_, _, hooks), result) in wanted.iter().zip(results) {
            let component = result?;
            downloads += usize::from(component.downloaded);
            for hook in hooks {
                fetched.insert(hook.name.clone(), component.clone());
            }
        }
        Ok((fetched, downloads))
    }

    /// One fetch: from the cache when `pinned` bytes are there, else from
    /// the registry, reported to `observer` under `subject`.
    async fn fetch_one(
        &self,
        reference: &OciReference,
        pinned: Option<Digest>,
        subject: &str,
        hook: Option<&ResolvedHook>,
        observer: &RefCell<&mut dyn FetchObserver>,
    ) -> Result<FetchedComponent, EngineError> {
        if let Some(digest) = pinned
            && let Some(bytes) = self.blobs.get(&digest)
        {
            return Ok(FetchedComponent {
                bytes,
                digest,
                path: self.blobs.path(&digest),
                downloaded: false,
            });
        }
        let failed = |attempt: Attempt| match attempt {
            Attempt::Retry(failure) | Attempt::Fatal(failure) => EngineError::Fetch(Box::new(FetchError {
                hook: hook.map(HookRef::of),
                source_ref: subject.to_string(),
                registry: reference.registry.clone(),
                failure,
            })),
            Attempt::Write { path, source } => EngineError::Write { path, source },
        };
        let client = OciClient::new(self.auth.clone(), self.blobs.clone()).map_err(|error| {
            failed(Attempt::Fatal(FetchFailure::Unreachable {
                cause: error.to_string(),
            }))
        })?;
        observer.borrow_mut().fetching(subject);
        let started = Instant::now();
        let reporter = Reporter { observer, subject };
        let fetched = client.fetch(reference, pinned, &reporter).await.map_err(failed)?;
        let downloaded = fetched.downloaded.then_some(fetched.bytes.len() as u64);
        observer.borrow_mut().fetched(subject, downloaded, started.elapsed());
        Ok(FetchedComponent {
            path: self.blobs.path(&fetched.digest),
            bytes: fetched.bytes,
            digest: fetched.digest,
            downloaded: fetched.downloaded,
        })
    }

    /// The component from the cache, or compiled and cached. Returns whether
    /// it was compiled. Compiling runs off the task, so aw can be ended
    /// while it lasts; a component given up on is not cached.
    async fn load(
        &self,
        hook: &ResolvedHook,
        bytes: &Arc<Vec<u8>>,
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
        // Only a file the user alone could have written is loaded: not a
        // link, not another account's, not group- or world-writable. Any
        // other is compiled again and replaced.
        if aw_data::is_private_file(&cached) {
            // SAFETY: deserializing runs the file's native code outside the
            // sandbox, unchecked: a crafted file runs anything as the user,
            // and failing to deserialize protects against nothing. The
            // invariant is that only the user can write the compiled cache,
            // so whoever could plant a file could already run code as the
            // user. aw keeps the directory owner-only (0700 on Unix), refuses
            // one that is a link or another account's, loads only files the
            // user owns that nobody else can write, and never takes the
            // cache's location from a manifest (only a flag or the
            // environment move it); a cache on a shared or synced location
            // still breaks the invariant. The file name carries the digest
            // and the engine hash, so aw only loads code it compiled from
            // these bytes with this configuration. Rejected alternative:
            // compiling every component on every start, which costs seconds
            // per run.
            #[allow(unsafe_code)]
            if let Ok(component) = unsafe { Component::deserialize_file(engine, &cached) } {
                return Ok((component, false));
            }
        }
        let subject = subject(hook);
        observer.compiling(subject);
        let started = Instant::now();
        let (compiler, source) = (engine.clone(), Arc::clone(bytes));
        let compiled = tokio::task::spawn_blocking(move || {
            let component = Component::new(&compiler, source.as_slice())?;
            let serialized = component.serialize()?;
            Ok((component, serialized))
        });
        let (component, serialized) =
            compiled
                .await
                .unwrap_or_else(|stopped| Err(stopped.into()))
                .map_err(|source| EngineError::InvalidComponent {
                    hook: HookRef::of(hook),
                    source,
                })?;
        // Private whatever the umask, or the next start would not load it.
        aw_data::write_atomic_private(&cached, &serialized).map_err(|source| EngineError::Write {
            path: cached.clone(),
            source,
        })?;
        observer.compiled(subject, started.elapsed());
        Ok((component, true))
    }

    /// Checks that the component targets WASI 0.3, imports only what aw
    /// provides and exports a hook interface or `aw:hooks/commands`, every
    /// kind `kind` names among them. Returns the kinds the hook joins and
    /// whether it offers commands.
    fn check_contract(&self, hook: &ResolvedHook, component: &Component) -> Result<(Vec<HookKind>, bool), EngineError> {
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
            if let Some(reason) = wit::removed_import(name) {
                return Err(EngineError::RemovedImport {
                    hook: HookRef::of(hook),
                    import: name.to_string(),
                    reason,
                });
            }
            if !wit::is_provided_import(name) {
                return Err(EngineError::UnsupportedImport {
                    hook: HookRef::of(hook),
                    import: name.to_string(),
                });
            }
        }
        let exported: Vec<HookKind> = HookKind::ALL
            .into_iter()
            .filter(|kind| {
                let interface = wit::interface(*kind);
                ty.exports(engine).any(|(name, item)| {
                    wit::is_compatible(name, &interface) && matches!(item.ty, ComponentItem::ComponentInstance(_))
                })
            })
            .collect();
        if let Some(kind) = hook.declared_kinds.iter().find(|kind| !exported.contains(kind)) {
            return Err(EngineError::MissingExport {
                hook: HookRef::of(hook),
                kind: *kind,
                interface: wit::interface(*kind),
            });
        }
        let commands_interface = wit::commands_interface();
        let commands = ty.exports(engine).any(|(name, item)| {
            wit::is_compatible(name, &commands_interface) && matches!(item.ty, ComponentItem::ComponentInstance(_))
        });
        if exported.is_empty() && !commands {
            return Err(EngineError::NoHookExport {
                hook: HookRef::of(hook),
                version: wit::HOOKS_VERSION,
            });
        }
        let kinds = match hook.declared_kinds.as_slice() {
            [] => exported,
            declared => declared.to_vec(),
        };
        Ok((kinds, commands))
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

/// The `aw:metadata` of each hook of `manifest` that can be read without
/// fetching or compiling anything: local component files, registry
/// components already in the cache under their pin, and aw's published
/// components, whose settings and setup the release lists. A hook whose
/// metadata cannot be read so has none here; loading it reports why.
pub fn cached_metadata(manifest: &ResolvedManifest, lock: &Lockfile) -> BTreeMap<String, ComponentMetadata> {
    let blobs = BlobCache::new(manifest.paths().blobs_dir());
    let mut found = BTreeMap::new();
    for hook in manifest.hooks() {
        let bytes = match &hook.source {
            SourceRef::Path { resolved, .. } => std::fs::read(resolved).ok(),
            SourceRef::Oci { .. } => pinned(hook, lock, LockPolicy::Verify)
                .ok()
                .flatten()
                .and_then(|digest| blobs.get(&digest)),
        };
        let metadata = bytes
            .and_then(|bytes| ComponentInfo::metadata_of(&bytes).ok())
            .or_else(|| aw_data::Components::Published.published_metadata(&hook.source));
        if let Some(metadata) = metadata {
            found.insert(hook.name.clone(), metadata);
        }
    }
    found
}

/// The digest a registry component must have before it is fetched: the
/// manifest's or release's `sha256`, else, when verifying, the lock's pin.
/// A default hook from a registry must be pinned by the release.
fn pinned(hook: &ResolvedHook, lock: &Lockfile, policy: LockPolicy) -> Result<Option<Digest>, EngineError> {
    match (hook.sha256, &hook.origin) {
        (Some(digest), _) => Ok(Some(digest)),
        (None, HookOrigin::Default | HookOrigin::Plugin { .. }) => Err(EngineError::UnpinnedDefault {
            hook: HookRef::of(hook),
        }),
        (None, HookOrigin::Manifest(_)) => Ok(match policy {
            LockPolicy::Verify => lock.pin(&hook.name, hook.source.written()).copied(),
            LockPolicy::Repin => None,
        }),
    }
}

/// What progress about `hook`'s component is reported under: its source
/// when it comes from a registry, else the hook's name.
fn subject(hook: &ResolvedHook) -> &str {
    match &hook.source {
        SourceRef::Oci { written, .. } => written,
        SourceRef::Path { .. } => &hook.name,
    }
}

/// Passes one fetch's progress on to the observer.
struct Reporter<'a, 'o> {
    observer: &'a RefCell<&'o mut dyn FetchObserver>,
    subject: &'a str,
}

impl Report for Reporter<'_, '_> {
    fn received(&self, received: u64, size: Option<u64>) {
        self.observer.borrow_mut().received(self.subject, received, size);
    }

    fn retrying(&self, attempt: u32) {
        self.observer
            .borrow_mut()
            .retrying(self.subject, attempt, oci::ATTEMPTS);
    }
}

/// Checks `digest` against the manifest's or release's `sha256` and, when
/// verifying, against the lock.
fn check_pins(hook: &ResolvedHook, digest: &Digest, lock: &Lockfile, policy: LockPolicy) -> Result<(), EngineError> {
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
            // aw's own components by the release; a plugin's own hook by
            // the digest of its file when the plugin was read, which the
            // lock's tree digest covers.
            HookOrigin::Plugin { .. } => match hook.source {
                SourceRef::Oci { .. } => PinnedBy::Release,
                SourceRef::Path { .. } => PinnedBy::Lock,
            },
        };
        return Err(mismatch(expected, pinned_by));
    }
    if policy == LockPolicy::Verify
        && matches!(hook.origin, HookOrigin::Manifest(_))
        && let Some(expected) = lock.pin(&hook.name, hook.source.written())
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
