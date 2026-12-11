//! The content-addressed store of fetched components, shared by every
//! manifest: `cache/blobs/sha256/<digest>`.

use std::io;
use std::path::{Path, PathBuf};

use aw_data::Digest;

/// Fetched components by digest, with downloads in progress beside them.
#[derive(Debug, Clone)]
pub(crate) struct BlobCache {
    dir: PathBuf,
}

impl BlobCache {
    /// The cache in `dir`.
    pub(crate) fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Where the component with `digest` is kept.
    pub(crate) fn path(&self, digest: &Digest) -> PathBuf {
        self.dir.join(digest.to_string())
    }

    /// Where its download in progress is kept, so an interrupted download
    /// resumes.
    pub(crate) fn partial(&self, digest: &Digest) -> PathBuf {
        self.dir.join(format!("{digest}.partial"))
    }

    /// The bytes of the component with `digest`, when they are cached and
    /// still match it. A file that no longer matches is removed so it is
    /// fetched again.
    pub(crate) fn get(&self, digest: &Digest) -> Option<Vec<u8>> {
        let path = self.path(digest);
        let bytes = std::fs::read(&path).ok()?;
        if Digest::of(&bytes) == *digest {
            return Some(bytes);
        }
        let _ = std::fs::remove_file(&path);
        None
    }

    /// Moves a finished, verified download into place.
    pub(crate) fn commit(&self, digest: &Digest) -> io::Result<PathBuf> {
        let path = self.path(digest);
        std::fs::rename(self.partial(digest), &path)?;
        Ok(path)
    }

    /// The directory, for errors.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_bytes_must_match_their_digest() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(dir.path());
        let digest = Digest::of(b"component");
        assert_eq!(cache.get(&digest), None);
        std::fs::write(cache.partial(&digest), b"component").unwrap();
        cache.commit(&digest).unwrap();
        assert_eq!(cache.get(&digest).as_deref(), Some(&b"component"[..]));
        std::fs::write(cache.path(&digest), b"tampered").unwrap();
        assert_eq!(cache.get(&digest), None);
        assert!(!cache.path(&digest).exists(), "a tampered file is removed");
    }
}
