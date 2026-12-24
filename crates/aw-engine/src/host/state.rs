//! `aw:host/state`: each hook's own key-value store, persisted under the
//! session directory so it outlives any one component.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use aw_data::session;

use crate::bindings::state::{self, Error};
use crate::error::EngineError;
use crate::sandbox::HookCtx;

/// The largest value one key may hold.
const MAX_VALUE_BYTES: usize = 16 << 20;
/// The most one hook's values may hold together, and the most keys it may
/// have: a hook needs no grant to store state, so without these it could
/// fill the host's memory and the disk.
const MAX_HOOK_BYTES: usize = 64 << 20;
const MAX_HOOK_KEYS: usize = 4096;
/// The longest key.
const MAX_KEY_LEN: usize = 128;

/// One session's state, scoped by hook: in memory for reads, written through
/// to `<session>/hooks/<hook>/<key>` on every change.
pub(crate) struct StateStore {
    session_dir: PathBuf,
    hooks: Mutex<BTreeMap<String, BTreeMap<String, Vec<u8>>>>,
}

impl StateStore {
    /// The state of the session in `session_dir`, with what its hooks
    /// stored when it ran before.
    pub(crate) fn new(session_dir: PathBuf) -> Result<Self, EngineError> {
        let hooks = session::read_hook_state(&session_dir)?;
        Ok(Self {
            session_dir,
            hooks: Mutex::new(hooks),
        })
    }

    fn hooks(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, BTreeMap<String, Vec<u8>>>> {
        self.hooks.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn file(&self, hook: &str, key: &str) -> PathBuf {
        session::state_file(&session::hook_state_dir(&self.session_dir, hook), key)
    }

    fn get(&self, hook: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
        check_key(key)?;
        Ok(self.hooks().get(hook).and_then(|values| values.get(key)).cloned())
    }

    fn set(&self, hook: &str, key: &str, value: Vec<u8>) -> Result<(), Error> {
        check_key(key)?;
        if value.len() > MAX_VALUE_BYTES {
            return Err(Error::TooLarge);
        }
        let mut hooks = self.hooks();
        let held = hooks.get(hook);
        let replaced = held.and_then(|values| values.get(key)).map(Vec::len);
        let keys = held.map_or(0, BTreeMap::len) + usize::from(replaced.is_none());
        if keys > MAX_HOOK_KEYS {
            return Err(Error::Storage(format!(
                "this hook already has {MAX_HOOK_KEYS} keys, the most a hook may have; delete some"
            )));
        }
        let bytes = held.map_or(0, |values| values.values().map(Vec::len).sum::<usize>()) - replaced.unwrap_or(0);
        if bytes + value.len() > MAX_HOOK_BYTES {
            return Err(Error::Storage(format!(
                "this hook's state would pass {} MiB, the most a hook may store; delete some",
                MAX_HOOK_BYTES >> 20
            )));
        }
        aw_data::write_atomic_private(&self.file(hook, key), &value).map_err(|e| Error::Storage(e.to_string()))?;
        hooks
            .entry(hook.to_string())
            .or_default()
            .insert(key.to_string(), value);
        Ok(())
    }

    fn delete(&self, hook: &str, key: &str) -> Result<(), Error> {
        check_key(key)?;
        let mut hooks = self.hooks();
        if hooks.get_mut(hook).and_then(|values| values.remove(key)).is_some() {
            std::fs::remove_file(self.file(hook, key)).map_err(|e| Error::Storage(e.to_string()))?;
        }
        Ok(())
    }

    fn keys(&self, hook: &str, prefix: &str) -> Vec<String> {
        self.hooks()
            .get(hook)
            .into_iter()
            .flat_map(BTreeMap::keys)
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
        self.services.state.get(&self.hook.name, &key)
    }

    fn set(&mut self, key: String, value: Vec<u8>) -> Result<(), Error> {
        self.services.state.set(&self.hook.name, &key, value)
    }

    fn delete(&mut self, key: String) -> Result<(), Error> {
        self.services.state.delete(&self.hook.name, &key)
    }

    fn keys(&mut self, prefix: String) -> Result<Vec<String>, Error> {
        Ok(self.services.state.keys(&self.hook.name, &prefix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_persist_under_the_hook() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf()).unwrap();
        store.set("gate", "seen", b"hello".to_vec()).unwrap();
        store.set("gate", "usage.total", b"3".to_vec()).unwrap();
        assert_eq!(store.get("gate", "seen").unwrap(), Some(b"hello".to_vec()));
        assert_eq!(std::fs::read(dir.path().join("hooks/gate/seen")).unwrap(), b"hello");
        assert_eq!(store.keys("gate", "usage"), vec!["usage.total".to_string()]);
        // A session opened again finds them.
        let store = StateStore::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(store.get("gate", "usage.total").unwrap(), Some(b"3".to_vec()));
        store.delete("gate", "seen").unwrap();
        store.delete("gate", "seen").unwrap();
        assert_eq!(store.get("gate", "seen").unwrap(), None);
        assert!(!dir.path().join("hooks/gate/seen").exists());
    }

    #[test]
    fn hooks_see_only_their_own_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf()).unwrap();
        store.set("gate", "always", b"[\"shell\"]".to_vec()).unwrap();
        store.set("plugin:tools", "always", b"[]".to_vec()).unwrap();
        assert_eq!(store.get("tools", "always").unwrap(), None);
        assert_eq!(store.keys("tools", ""), Vec::<String>::new());
        store.delete("tools", "always").unwrap();
        assert_eq!(store.get("gate", "always").unwrap(), Some(b"[\"shell\"]".to_vec()));
        assert_eq!(store.get("plugin:tools", "always").unwrap(), Some(b"[]".to_vec()));
        assert!(dir.path().join("hooks/plugin%3Atools/always").exists());
    }

    #[test]
    fn a_hook_stores_only_so_much() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf()).unwrap();
        let chunk = vec![0; MAX_VALUE_BYTES];
        for key in ["a", "b", "c", "d"] {
            store.set("h", key, chunk.clone()).unwrap();
        }
        // Full: one more byte is refused, replacing a value is not, and
        // another hook has its own allowance.
        let Err(Error::Storage(message)) = store.set("h", "e", vec![0]) else {
            panic!("stored past the quota");
        };
        assert!(message.contains("64 MiB"), "{message}");
        store.set("h", "a", chunk.clone()).unwrap();
        store.set("other", "e", vec![0]).unwrap();
        store.delete("h", "a").unwrap();
        store.set("h", "e", vec![0]).unwrap();

        let store = StateStore::new(dir.path().join("keys")).unwrap();
        for index in 0..MAX_HOOK_KEYS {
            store.set("h", &format!("k{index}"), Vec::new()).unwrap();
        }
        let Err(Error::Storage(message)) = store.set("h", "one-more", Vec::new()) else {
            panic!("stored past the key limit");
        };
        assert!(message.contains("4096 keys"), "{message}");
        store.set("h", "k0", vec![1]).unwrap();
    }

    #[test]
    fn keys_cannot_escape_the_hook() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf()).unwrap();
        for key in ["", "../x", "a/b", ".hidden", &"k".repeat(129)] {
            assert!(
                matches!(store.set("h", key, Vec::new()), Err(Error::InvalidKey(_))),
                "{key}"
            );
        }
    }

    #[test]
    fn values_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf()).unwrap();
        assert!(matches!(
            store.set("h", "big", vec![0; MAX_VALUE_BYTES + 1]),
            Err(Error::TooLarge)
        ));
    }
}
