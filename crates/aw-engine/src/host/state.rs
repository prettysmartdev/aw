//! `aw:host/state`: the session's key-value store, persisted under the
//! session directory so it outlives any one component.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::bindings::state::{self, Error};
use crate::sandbox::HookCtx;

/// The largest value one key may hold.
const MAX_VALUE_BYTES: usize = 16 << 20;
/// The longest key.
const MAX_KEY_LEN: usize = 128;

/// One session's state: in memory for reads, written through to
/// `<session>/state/<key>` on every change.
pub(crate) struct StateStore {
    dir: PathBuf,
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl StateStore {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Vec<u8>>> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, Error> {
        check_key(key)?;
        Ok(self.entries().get(key).cloned())
    }

    fn set(&self, key: &str, value: Vec<u8>) -> Result<(), Error> {
        check_key(key)?;
        if value.len() > MAX_VALUE_BYTES {
            return Err(Error::TooLarge);
        }
        aw_data::write_atomic(&self.dir.join(key), &value).map_err(|e| Error::Storage(e.to_string()))?;
        self.entries().insert(key.to_string(), value);
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), Error> {
        check_key(key)?;
        if self.entries().remove(key).is_some() {
            std::fs::remove_file(self.dir.join(key)).map_err(|e| Error::Storage(e.to_string()))?;
        }
        Ok(())
    }

    fn keys(&self, prefix: &str) -> Vec<String> {
        self.entries()
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect()
    }
}

fn check_key(key: &str) -> Result<(), Error> {
    let valid = !key.is_empty()
        && key.len() <= MAX_KEY_LEN
        && !key.starts_with('.')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidKey(key.to_string()))
    }
}

impl state::Host for HookCtx {
    fn get(&mut self, key: String) -> Result<Option<Vec<u8>>, Error> {
        self.services.state.get(&key)
    }

    fn set(&mut self, key: String, value: Vec<u8>) -> Result<(), Error> {
        self.services.state.set(&key, value)
    }

    fn delete(&mut self, key: String) -> Result<(), Error> {
        self.services.state.delete(&key)
    }

    fn keys(&mut self, prefix: String) -> Result<Vec<String>, Error> {
        Ok(self.services.state.keys(&prefix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_persist_under_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().join("state"));
        store.set("conversation", b"hello".to_vec()).unwrap();
        store.set("usage.total", b"3".to_vec()).unwrap();
        assert_eq!(store.get("conversation").unwrap(), Some(b"hello".to_vec()));
        assert_eq!(std::fs::read(dir.path().join("state/conversation")).unwrap(), b"hello");
        assert_eq!(store.keys("usage"), vec!["usage.total".to_string()]);
        store.delete("conversation").unwrap();
        store.delete("conversation").unwrap();
        assert_eq!(store.get("conversation").unwrap(), None);
        assert!(!dir.path().join("state/conversation").exists());
    }

    #[test]
    fn keys_cannot_escape_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().join("state"));
        for key in ["", "../x", "a/b", ".hidden", &"k".repeat(129)] {
            assert!(matches!(store.set(key, Vec::new()), Err(Error::InvalidKey(_))), "{key}");
        }
    }

    #[test]
    fn values_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf());
        assert!(matches!(
            store.set("big", vec![0; MAX_VALUE_BYTES + 1]),
            Err(Error::TooLarge)
        ));
    }
}
