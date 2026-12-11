//! Loading a manifest's components, with progress shown through a frontend.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aw_data::{Lockfile, ProcessEnv, RegistryAuth, ResolvedManifest};
use aw_engine::{ComponentStore, FetchObserver, LockPolicy, Prepared, Runtime};

use crate::error::AwError;
use crate::frontend::{Frontend, Status, StatusKind, seconds};

/// Loads every component of `manifest`, fetching registry components with
/// the credentials in `env`, checking and updating `lock` as `policy` says,
/// binds the kinds each hook joins, and reports fetching and compilation.
pub(crate) async fn prepare(
    runtime: &Runtime,
    manifest: &mut ResolvedManifest,
    env: &ProcessEnv,
    lock: &mut Lockfile,
    policy: LockPolicy,
    frontend: &mut dyn Frontend,
) -> Result<Prepared, AwError> {
    let started = Instant::now();
    let store = ComponentStore::new(runtime, manifest.paths()).registry_auth(registry_auth(env)?);
    let prepared = store
        .prepare(manifest, lock, policy, &mut Progress::new(frontend))
        .await?;
    let done: Vec<String> = [(prepared.fetched(), "fetched"), (prepared.compiled(), "compiled")]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, verb)| format!("{count} {verb}"))
        .collect();
    if !done.is_empty() {
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: None,
            text: format!("Ready  {}", done.join(", ")),
            detail: Some(seconds(started.elapsed())),
        });
    }
    Ok(prepared)
}

/// The registry credentials in `env`.
pub(crate) fn registry_auth(env: &ProcessEnv) -> Result<RegistryAuth, AwError> {
    RegistryAuth::from_env(env).map_err(|error| AwError::InvalidRegistryAuth { message: error.0 })
}

/// Turns fetch and compile notifications into status lines.
pub(crate) struct Progress<'a> {
    frontend: &'a mut dyn Frontend,
    /// When each fetch in flight started, for its rate.
    started: HashMap<String, Instant>,
}

impl<'a> Progress<'a> {
    pub(crate) fn new(frontend: &'a mut dyn Frontend) -> Self {
        Self {
            frontend,
            started: HashMap::new(),
        }
    }

    fn fetching(&mut self, subject: &str, detail: Option<String>) {
        self.frontend.status(Status {
            kind: StatusKind::Working,
            subject: Some(subject.to_string()),
            text: "fetching".to_string(),
            detail,
        });
    }
}

impl FetchObserver for Progress<'_> {
    fn fetching(&mut self, subject: &str) {
        self.started.insert(subject.to_string(), Instant::now());
        self.fetching(subject, None);
    }

    fn received(&mut self, subject: &str, received: u64, size: Option<u64>) {
        let elapsed = self.started.get(subject).map(Instant::elapsed);
        self.frontend.status(Status {
            kind: StatusKind::Transfer { received, size },
            subject: Some(subject.to_string()),
            text: transferred(received, size),
            detail: elapsed.and_then(|elapsed| rate(received, elapsed)),
        });
    }

    fn retrying(&mut self, subject: &str, attempt: u32, attempts: u32) {
        self.fetching(subject, Some(format!("retrying ({attempt}/{attempts})")));
    }

    fn fetched(&mut self, subject: &str, downloaded: Option<u64>, elapsed: Duration) {
        self.started.remove(subject);
        let (text, detail) = match downloaded {
            Some(bytes) => ("fetched", format!("{}  {}", size(bytes), seconds(elapsed))),
            None => ("up to date", seconds(elapsed)),
        };
        self.frontend.status(Status {
            kind: StatusKind::Progress,
            subject: Some(subject.to_string()),
            text: text.to_string(),
            detail: Some(detail),
        });
    }

    fn compiling(&mut self, subject: &str) {
        self.frontend.status(Status {
            kind: StatusKind::Working,
            subject: Some(subject.to_string()),
            text: "compiling".to_string(),
            detail: None,
        });
    }

    fn compiled(&mut self, subject: &str, elapsed: Duration) {
        self.frontend.status(Status {
            kind: StatusKind::Progress,
            subject: Some(subject.to_string()),
            text: "compiled".to_string(),
            detail: Some(seconds(elapsed)),
        });
    }
}

const KB: u64 = 1_000;
const MB: u64 = 1_000_000;

/// A size as a user reads it: `812 B`, `340 kB`, `2.4 MB`.
pub(crate) fn size(bytes: u64) -> String {
    match bytes {
        0..KB => format!("{bytes} B"),
        KB..MB => format!("{} kB", bytes / KB),
        _ => format!("{} MB", tenths(bytes, MB)),
    }
}

/// Progress through a download: `2.1/2.4 MB`, or `2.1 MB` when the size is
/// not known.
fn transferred(received: u64, total: Option<u64>) -> String {
    match total {
        Some(total) if total >= MB => format!("{}/{} MB", tenths(received, MB), tenths(total, MB)),
        Some(total) if total >= KB => format!("{}/{} kB", received / KB, total / KB),
        Some(total) => format!("{received}/{total} B"),
        None => size(received),
    }
}

/// A download rate, once there is enough time to measure one: `6.3 MB/s`.
fn rate(received: u64, elapsed: Duration) -> Option<String> {
    let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    if millis < 100 {
        return None;
    }
    Some(format!("{}/s", size(received.saturating_mul(1_000) / millis)))
}

/// `bytes` in `unit`s with one decimal.
fn tenths(bytes: u64, unit: u64) -> String {
    let tenths = bytes.saturating_mul(10) / unit;
    format!("{}.{}", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(812), "812 B");
        assert_eq!(size(340_500), "340 kB");
        assert_eq!(size(2_412_000), "2.4 MB");
        assert_eq!(transferred(2_100_000, Some(2_400_000)), "2.1/2.4 MB");
        assert_eq!(transferred(120_000, Some(340_000)), "120/340 kB");
        assert_eq!(transferred(2_100_000, None), "2.1 MB");
    }

    #[test]
    fn rates() {
        assert_eq!(rate(6_300_000, Duration::from_secs(1)).as_deref(), Some("6.3 MB/s"));
        assert_eq!(rate(6_300_000, Duration::from_millis(10)), None);
    }
}
