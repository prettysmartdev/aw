//! The content-addressed store of fetched components, shared by every
//! manifest: `cache/blobs/sha256/<digest>`.
//!
//! A download in progress is kept beside its blob as `<digest>.partial`,
//! under one name whoever downloads it, so a later run resumes it. Several
//! aw processes share the cache, and one process fetches for a reload
//! while it runs, so a download holds an exclusive lock on the partial
//! file from before it reads the file's length until the blob is in place
//! ([`BlobCache::download`]). Another download of the same blob waits for
//! the lock and then finds the finished blob, or resumes what the first
//! left. The lock is the operating system's, so it ends with the process
//! that held it.

use std::fs::File;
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

    /// Takes the download of the blob with `digest` for the caller: opens
    /// its partial file, creating it, and locks it, waiting while another
    /// download holds it. `None` when the blob is in place instead, which
    /// another download finished meanwhile; the caller reads it as any
    /// cached blob. Blocks; call it off the async runtime's threads.
    ///
    /// A lock is on the file, not on its name, and a download ends by
    /// renaming the partial file to the blob or by removing it. So once
    /// the lock is held, the file is checked to still be the one at the
    /// partial's name; if not, it is let go and the name opened again.
    pub(crate) fn download(&self, digest: &Digest) -> io::Result<Option<Downloading>> {
        let partial = self.partial(digest);
        loop {
            if self.path(digest).is_file() {
                return Ok(None);
            }
            // A link planted at this name would send the download into the
            // file it points to: drop anything that is not a regular file.
            if std::fs::symlink_metadata(&partial).is_ok_and(|metadata| !metadata.is_file()) {
                let _ = std::fs::remove_file(&partial);
            }
            let file = File::options().append(true).create(true).open(&partial)?;
            match file.lock() {
                Ok(()) => {}
                // A file system without locks: download as aw did before
                // it took one.
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    return Ok(Some(Downloading { _locked: file }));
                }
                Err(error) => return Err(error),
            }
            if is_at(&file, &partial) {
                return Ok(Some(Downloading { _locked: file }));
            }
        }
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

/// The download of one blob, held by the caller: the lock on its partial
/// file, released when this is dropped, or when the process ends.
#[derive(Debug)]
pub(crate) struct Downloading {
    _locked: File,
}

/// Whether the open `file` is the regular file at `path` now.
fn is_at(file: &File, path: &Path) -> bool {
    let (Ok(open), Ok(named)) = (file.metadata(), std::fs::symlink_metadata(path)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        named.is_file() && open.dev() == named.dev() && open.ino() == named.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = open;
        named.is_file()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// Starts a second download of `digest` on a thread; the channel gets
    /// what it was given once it holds the lock or finds the blob.
    fn second(cache: &BlobCache, digest: Digest) -> mpsc::Receiver<Option<Downloading>> {
        let (done, taken) = mpsc::channel();
        let cache = cache.clone();
        std::thread::spawn(move || {
            let _ = done.send(cache.download(&digest).unwrap());
        });
        taken
    }

    const WAITS: Duration = Duration::from_millis(300);
    const SOON: Duration = Duration::from_secs(30);

    #[test]
    fn a_second_download_waits_and_then_finds_the_finished_blob() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(dir.path());
        let digest = Digest::of(b"component");
        let first = cache.download(&digest).unwrap().expect("nothing is cached");
        let taken = second(&cache, digest);
        assert!(
            taken.recv_timeout(WAITS).is_err(),
            "the second download waits for the first"
        );

        std::fs::write(cache.partial(&digest), b"component").unwrap();
        cache.commit(&digest).unwrap();
        drop(first);
        let found = taken.recv_timeout(SOON).unwrap();
        assert!(found.is_none(), "the blob is there: nothing to download");
        assert!(!cache.partial(&digest).exists(), "no partial file is left behind");
        assert_eq!(cache.get(&digest).as_deref(), Some(&b"component"[..]));
    }

    #[test]
    fn a_second_download_resumes_what_the_first_left() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(dir.path());
        let digest = Digest::of(b"component");
        let first = cache.download(&digest).unwrap().unwrap();
        std::fs::write(cache.partial(&digest), b"comp").unwrap();
        let taken = second(&cache, digest);
        assert!(taken.recv_timeout(WAITS).is_err());
        // The first gives up, as a process that is interrupted does.
        drop(first);
        let resumed = taken.recv_timeout(SOON).unwrap();
        assert!(resumed.is_some(), "the second download holds the partial file now");
        assert_eq!(std::fs::read(cache.partial(&digest)).unwrap(), b"comp");
    }

    #[test]
    fn a_download_whose_partial_file_was_discarded_starts_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(dir.path());
        let digest = Digest::of(b"component");
        let first = cache.download(&digest).unwrap().unwrap();
        std::fs::write(cache.partial(&digest), b"tampered").unwrap();
        let taken = second(&cache, digest);
        assert!(taken.recv_timeout(WAITS).is_err());
        // The first found the bytes wrong and removed them.
        std::fs::remove_file(cache.partial(&digest)).unwrap();
        drop(first);
        let again = taken.recv_timeout(SOON).unwrap();
        assert!(again.is_some());
        assert_eq!(
            std::fs::read(cache.partial(&digest)).unwrap(),
            b"",
            "the lock is on the file at the name, not on the one removed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_partial_name_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(dir.path().join("blobs"));
        std::fs::create_dir_all(cache.dir()).unwrap();
        let digest = Digest::of(b"component");
        let target = dir.path().join("target");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, cache.partial(&digest)).unwrap();
        let held = cache.download(&digest).unwrap();
        assert!(held.is_some());
        assert!(std::fs::symlink_metadata(cache.partial(&digest)).unwrap().is_file());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }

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
