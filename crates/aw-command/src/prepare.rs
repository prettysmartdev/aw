//! Loading a manifest's components, with progress shown through a frontend.

use std::time::{Duration, Instant};

use aw_data::{Lockfile, ResolvedManifest};
use aw_engine::{ComponentStore, FetchObserver, LockPolicy, Prepared, Runtime};

use crate::error::AwError;
use crate::frontend::{Frontend, Status, StatusKind, seconds};

/// Loads every component of `manifest`, checking and updating `lock` as
/// `policy` says, and reports compilation.
pub(crate) fn prepare(
    runtime: &Runtime,
    manifest: &ResolvedManifest,
    lock: &mut Lockfile,
    policy: LockPolicy,
    frontend: &mut dyn Frontend,
) -> Result<Prepared, AwError> {
    let started = Instant::now();
    let store = ComponentStore::new(runtime, manifest.paths().compiled_dir());
    let prepared = store.prepare(manifest, lock, policy, &mut Progress(frontend))?;
    if prepared.compiled() > 0 {
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: None,
            text: format!("Ready  {} compiled", prepared.compiled()),
            detail: Some(seconds(started.elapsed())),
        });
    }
    Ok(prepared)
}

struct Progress<'a>(&'a mut dyn Frontend);

impl FetchObserver for Progress<'_> {
    fn compiling(&mut self, hook: &str) {
        self.0.status(Status {
            kind: StatusKind::Progress,
            subject: Some(hook.to_string()),
            text: "compiling".to_string(),
            detail: None,
        });
    }

    fn compiled(&mut self, hook: &str, elapsed: Duration) {
        self.0.status(Status {
            kind: StatusKind::Progress,
            subject: Some(hook.to_string()),
            text: "compiled".to_string(),
            detail: Some(seconds(elapsed)),
        });
    }
}
