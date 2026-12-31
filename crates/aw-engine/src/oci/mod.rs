//! Fetching components from OCI registries into the content-addressed
//! cache, with retries and resumable downloads.

mod cache;
mod registry;

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use aw_data::{Digest, OciReference, RegistryAuth};
use tokio::io::AsyncWriteExt;

pub(crate) use cache::BlobCache;
use registry::{ClientError, Registry};

use crate::error::FetchFailure;

/// How many times a request is tried before its failure is reported.
pub(crate) const ATTEMPTS: u32 = 3;

/// The largest component aw downloads, whatever size the registry gives.
const MAX_COMPONENT_BYTES: u64 = 256 << 20;

/// The most bytes to accept for a component of `size`, as the registry's
/// manifest gives it: that size, never more than [`MAX_COMPONENT_BYTES`].
/// A component declared larger is refused before any of it is fetched.
fn download_limit(size: Option<u64>) -> Result<u64, Attempt> {
    match size {
        Some(size) if size > MAX_COMPONENT_BYTES => Err(Attempt::Fatal(FetchFailure::TooLarge {
            size,
            max: MAX_COMPONENT_BYTES,
        })),
        size => Ok(size.map_or(MAX_COMPONENT_BYTES, |size| size.min(MAX_COMPONENT_BYTES))),
    }
}

/// Why one attempt failed, and whether another may succeed.
#[derive(Debug)]
pub(crate) enum Attempt {
    /// A network failure, a rate limit or a server error: worth retrying.
    Retry(FetchFailure),
    /// An answer that will not change.
    Fatal(FetchFailure),
    /// The cache could not be written.
    Write {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        source: io::Error,
    },
}

impl Attempt {
    fn write(path: &std::path::Path) -> impl FnOnce(io::Error) -> Self {
        let path = path.to_path_buf();
        move |source| Attempt::Write { path, source }
    }
}

/// What a fetch tells the person waiting for it.
pub(crate) trait Report {
    /// Bytes are arriving: `received` of `size`.
    fn received(&self, received: u64, size: Option<u64>);
    /// The last attempt failed and attempt `attempt` starts.
    fn retrying(&self, attempt: u32);
}

/// A component's bytes, and whether they came over the network.
#[derive(Debug)]
pub(crate) struct Fetched {
    pub(crate) bytes: Vec<u8>,
    pub(crate) digest: Digest,
    pub(crate) downloaded: bool,
}

/// Fetches components into a [`BlobCache`], verifying every byte against
/// its digest.
pub(crate) struct OciClient {
    registry: Registry,
    cache: BlobCache,
}

impl OciClient {
    /// A client sending `auth`'s credentials to their registries and
    /// keeping components in `cache`.
    pub(crate) fn new(auth: RegistryAuth, cache: BlobCache) -> Result<Self, ClientError> {
        Ok(Self {
            registry: Registry::new(auth)?,
            cache,
        })
    }

    /// The component `reference` names. With a `pinned` digest, the cached
    /// copy is used when there is one and the registry is asked for exactly
    /// those bytes otherwise; without one, the registry says which bytes
    /// the reference names now.
    pub(crate) async fn fetch(
        &self,
        reference: &OciReference,
        pinned: Option<Digest>,
        report: &dyn Report,
    ) -> Result<Fetched, Attempt> {
        let (digest, size) = match pinned {
            Some(digest) => (digest, None),
            None => {
                let layer = retry(report, || self.registry.resolve(reference)).await?;
                download_limit(Some(layer.size))?;
                (layer.digest, Some(layer.size))
            }
        };
        if let Some(bytes) = self.cache.get(&digest) {
            return Ok(Fetched {
                bytes,
                digest,
                downloaded: false,
            });
        }
        std::fs::create_dir_all(self.cache.dir()).map_err(Attempt::write(self.cache.dir()))?;
        // One download of a blob at a time, in this process and in every
        // other that shares the cache: held until the blob is in place or
        // this fetch gives up, so nothing else writes the partial file.
        let partial = self.cache.partial(&digest);
        let mut tries = 0;
        let _downloading = loop {
            let cache = self.cache.clone();
            let taken = tokio::task::spawn_blocking(move || cache.download(&digest))
                .await
                .map_err(|error| Attempt::write(&partial)(io::Error::other(error)))?
                .map_err(Attempt::write(&partial))?;
            if let Some(held) = taken {
                break held;
            }
            // Another download finished it while this one waited.
            if let Some(bytes) = self.cache.get(&digest) {
                return Ok(Fetched {
                    bytes,
                    digest,
                    downloaded: false,
                });
            }
            // A blob that did not match its digest is removed by now, and
            // is downloaded; one that cannot be read stays in the way.
            tries += 1;
            if tries == ATTEMPTS {
                let blob = self.cache.path(&digest);
                return Err(Attempt::write(&blob)(io::Error::other(
                    "the cached component is there but cannot be read",
                )));
            }
        };
        retry(report, || self.download(reference, &digest, size, report)).await?;
        let bytes = std::fs::read(&partial).map_err(Attempt::write(&partial))?;
        let actual = Digest::of(&bytes);
        if actual != digest {
            let _ = std::fs::remove_file(&partial);
            return Err(Attempt::Fatal(FetchFailure::Tampered {
                expected: digest,
                actual,
            }));
        }
        self.cache.commit(&digest).map_err(Attempt::write(&partial))?;
        Ok(Fetched {
            bytes,
            digest,
            downloaded: true,
        })
    }

    /// Downloads blob `digest` into its partial file, continuing from where
    /// an earlier attempt or run stopped.
    async fn download(
        &self,
        reference: &OciReference,
        digest: &Digest,
        size: Option<u64>,
        report: &dyn Report,
    ) -> Result<(), Attempt> {
        // The caller holds the partial file's lock ([`BlobCache::download`]),
        // so its length is this download's to read and to add to.
        let partial = self.cache.partial(digest);
        let limit = download_limit(size)?;
        let mut offset = std::fs::metadata(&partial).map_or(0, |metadata| metadata.len());
        if offset > limit {
            offset = 0;
        }
        if offset > 0 && Some(offset) == size {
            return Ok(());
        }
        let mut blob = match self.registry.blob(reference, digest, offset).await {
            // Nothing follows the bytes already here: they are the whole
            // component, which an earlier run did not put in place, or not
            // that component at all.
            Err(Attempt::Fatal(FetchFailure::Status { status }))
                if offset > 0 && status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE.as_u16() =>
            {
                let bytes = std::fs::read(&partial).map_err(Attempt::write(&partial))?;
                if Digest::of(&bytes) == *digest {
                    return Ok(());
                }
                self.registry.blob(reference, digest, 0).await?
            }
            answer => answer?,
        };
        let total = size.or(blob.size);
        let mut options = tokio::fs::OpenOptions::new();
        if blob.resumed {
            options.append(true);
        } else {
            options.write(true).create(true).truncate(true);
            offset = 0;
        }
        let mut file = options.open(&partial).await.map_err(Attempt::write(&partial))?;
        let mut received = offset;
        report.received(received, total);
        while let Some(chunk) = blob.response.chunk().await.map_err(registry::unreachable)? {
            received += chunk.len() as u64;
            if received > limit {
                drop(file);
                let _ = std::fs::remove_file(&partial);
                return Err(Attempt::Fatal(FetchFailure::Oversized { size: limit }));
            }
            file.write_all(&chunk).await.map_err(Attempt::write(&partial))?;
            report.received(received, total);
        }
        file.flush().await.map_err(Attempt::write(&partial))
    }
}

/// Runs `attempt` until it succeeds, fails for good, or has been tried
/// [`ATTEMPTS`] times, waiting longer before each retry.
async fn retry<T, F: Future<Output = Result<T, Attempt>>>(
    report: &dyn Report,
    mut attempt: impl FnMut() -> F,
) -> Result<T, Attempt> {
    let mut tried = 1;
    loop {
        match attempt().await {
            Err(Attempt::Retry(_)) if tried < ATTEMPTS => {
                tokio::time::sleep(backoff(tried)).await;
                tried += 1;
                report.retrying(tried);
            }
            result => return result,
        }
    }
}

/// The wait after attempt `tried` failed: 0.25s, then 1s.
fn backoff(tried: u32) -> Duration {
    Duration::from_millis(250 * 4u64.pow(tried.saturating_sub(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_wait_longer_each_time() {
        assert_eq!(backoff(1), Duration::from_millis(250));
        assert_eq!(backoff(2), Duration::from_millis(1000));
    }

    #[test]
    fn downloads_never_exceed_the_cap() {
        assert_eq!(download_limit(None).unwrap(), MAX_COMPONENT_BYTES);
        assert_eq!(download_limit(Some(1000)).unwrap(), 1000);
        assert_eq!(download_limit(Some(MAX_COMPONENT_BYTES)).unwrap(), MAX_COMPONENT_BYTES);
        match download_limit(Some(MAX_COMPONENT_BYTES + 1)) {
            Err(Attempt::Fatal(FetchFailure::TooLarge { size, max })) => {
                assert_eq!((size, max), (MAX_COMPONENT_BYTES + 1, MAX_COMPONENT_BYTES));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
