//! [`State`]: typed values in the hook's own `aw:host/state` store.
//!
//! State outlives any one component: a hook that is replaced, or restarted
//! after a trap, finds its values again. Values are stored as JSON, the
//! format a hook written in another language reads.

use std::borrow::Cow;
use std::marker::PhantomData;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::bindings::aw::host::state as host;
use crate::{Error, Result};

/// A typed value stored under one key of the hook's state, as JSON.
///
/// The host keeps each hook's keys apart, so no other hook can read or
/// change them, and two hooks may use the same key. Keys are 1 to 128
/// characters from `A-Z a-z 0-9 . _ -` and do not start with `.`.
///
/// ```no_run
/// use std::collections::BTreeSet;
///
/// const ALLOWED: aw::State<BTreeSet<String>> = aw::State::new("allowed");
///
/// ALLOWED.update(|tools| { tools.insert("read_file".to_string()); })?;
/// assert!(ALLOWED.get()?.unwrap_or_default().contains("read_file"));
/// # Ok::<(), aw::Error>(())
/// ```
pub struct State<T> {
    key: Cow<'static, str>,
    value: PhantomData<fn() -> T>,
}

impl<T> State<T> {
    /// The value stored under `key`.
    pub const fn new(key: &'static str) -> Self {
        Self {
            key: Cow::Borrowed(key),
            value: PhantomData,
        }
    }

    /// The value stored under a key built at run time.
    pub fn with_key(key: String) -> Self {
        Self {
            key: Cow::Owned(key),
            value: PhantomData,
        }
    }

    /// The key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Removes the value. Removing a missing value succeeds.
    pub fn delete(&self) -> Result<()> {
        host::delete(&self.key).map_err(|error| storage_error(&self.key, error))
    }
}

impl<T: Serialize + DeserializeOwned> State<T> {
    /// The stored value, or `None` if nothing is stored.
    pub fn get(&self) -> Result<Option<T>> {
        let Some(bytes) = host::get(&self.key).map_err(|error| storage_error(&self.key, error))? else {
            return Ok(None);
        };
        let value = serde_json::from_slice(&bytes)
            .map_err(|error| Error::Backend(format!("state `{}` could not be read: {error}", self.key)))?;
        Ok(Some(value))
    }

    /// Stores `value`, replacing what was there.
    pub fn set(&self, value: &T) -> Result<()> {
        let bytes = serde_json::to_vec(value)
            .map_err(|error| Error::Backend(format!("state `{}` could not be written: {error}", self.key)))?;
        host::set(&self.key, &bytes).map_err(|error| storage_error(&self.key, error))
    }

    /// Changes the stored value (or the default, if nothing is stored) with
    /// `change`, and stores the result.
    pub fn update(&self, change: impl FnOnce(&mut T)) -> Result<()>
    where
        T: Default,
    {
        let mut value = self.get()?.unwrap_or_default();
        change(&mut value);
        self.set(&value)
    }
}

fn storage_error(key: &str, error: host::Error) -> Error {
    let reason = match error {
        host::Error::InvalidKey(key) => format!("`{key}` is not a valid state key"),
        host::Error::TooLarge => "the value is too large".to_string(),
        host::Error::Storage(message) => message,
    };
    Error::Backend(format!("state `{key}`: {reason}"))
}
