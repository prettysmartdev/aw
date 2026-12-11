//! Typed config from the hook's manifest entry, read through `wasi:config`.
//!
//! The host passes each top-level key of `config = { … }` as one string:
//! strings as they are, everything else as JSON. [`config`] decodes them into
//! any `serde` type, and [`Secret`] keeps host-resolved secrets out of logs.

use std::fmt;

use serde::de::value::{Error as DeError, MapDeserializer};
use serde::de::{self, DeserializeOwned, Deserializer, IntoDeserializer, Visitor};
use serde::{Deserialize, forward_to_deserialize_any};

use crate::{Error, Result};

/// Reads the hook's config into `T`.
///
/// Missing keys use `T`'s serde defaults; a missing required key or a value
/// of the wrong type is an [`Error::InvalidInput`] naming it.
///
/// ```no_run
/// #[derive(serde::Deserialize)]
/// struct Config {
///     model: String,
///     api_key: aw::Secret<String>,
///     #[serde(default)]
///     max_tokens: Option<u32>,
/// }
///
/// let config: Config = aw::config()?;
/// # Ok::<(), aw::Error>(())
/// ```
pub fn config<T: DeserializeOwned>() -> Result<T> {
    let entries = crate::bindings::wasi::config::store::get_all()
        .map_err(|error| Error::Backend(format!("could not read the hook's config: {error:?}")))?;
    decode(entries)
}

/// Decodes config entries as the host passes them.
pub(crate) fn decode<T: DeserializeOwned>(entries: Vec<(String, String)>) -> Result<T> {
    T::deserialize(Entries(entries)).map_err(|error| Error::InvalidInput(format!("config: {error}")))
}

/// A value that must not be shown: an API key or a token.
///
/// It deserializes like `T`, but its `Debug` output is `Secret(<redacted>)`
/// and it does not implement `Display` or `Serialize`, so it cannot end up in a
/// log or an error by accident. Use [`Secret::expose`] where the value is
/// needed.
///
/// ```
/// let key = aw::Secret::new("sk-123".to_string());
/// assert_eq!(format!("{key:?}"), "Secret(<redacted>)");
/// assert_eq!(key.expose(), "sk-123");
/// ```
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    /// Wraps `value`.
    pub fn new(value: T) -> Self {
        Self(value)
    }

    /// The secret value.
    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Every config entry, as a map.
struct Entries(Vec<(String, String)>);

impl<'de> Deserializer<'de> for Entries {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        let entries = self.0.into_iter().map(|(key, value)| (key, Value(value)));
        visitor.visit_map(MapDeserializer::new(entries))
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

/// One entry's value: a plain string, or JSON for anything that is not a
/// string. Which it is depends on the type it is decoded into.
struct Value(String);

impl Value {
    fn json(&self) -> Result<serde_json::Value, DeError> {
        serde_json::from_str(&self.0).map_err(|_| de::Error::custom(format!("`{}` is not a valid value here", self.0)))
    }
}

impl<'de> IntoDeserializer<'de, DeError> for Value {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

macro_rules! from_json {
    ($($method:ident)*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
                self.json()?.$method(visitor).map_err(de::Error::custom)
            }
        )*
    };
}

impl<'de> Deserializer<'de> for Value {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match serde_json::from_str::<serde_json::Value>(&self.0) {
            Ok(json) => json.deserialize_any(visitor).map_err(de::Error::custom),
            Err(_) => visitor.visit_string(self.0),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_string(self.0)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_string(self.0)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_string(self.0)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_string(self.0)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        match self.json() {
            Ok(serde_json::Value::Object(object)) => serde_json::Value::Object(object)
                .deserialize_enum(name, variants, visitor)
                .map_err(de::Error::custom),
            _ => self.0.into_deserializer().deserialize_enum(name, variants, visitor),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        visitor.visit_unit()
    }

    from_json! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64 deserialize_i128
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64 deserialize_u128
        deserialize_f32 deserialize_f64 deserialize_bytes deserialize_byte_buf deserialize_unit
        deserialize_seq deserialize_map
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(self, _name: &'static str, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        self.deserialize_map(visitor)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn entries(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "lowercase")]
    enum Mode {
        Fast,
        Careful,
    }

    #[derive(Debug, Deserialize)]
    struct Config {
        model: String,
        version: String,
        max_tokens: u32,
        stream: bool,
        temperature: Option<f64>,
        #[serde(default)]
        stop: Vec<String>,
        headers: BTreeMap<String, String>,
        mode: Mode,
        api_key: Secret<String>,
        #[serde(default = "default_retries")]
        retries: u8,
    }

    fn default_retries() -> u8 {
        3
    }

    #[test]
    fn values_decode_by_the_type_they_go_into() {
        let config: Config = decode(entries(&[
            ("model", "claude"),
            ("version", "2023"),
            ("max_tokens", "1024"),
            ("stream", "true"),
            ("temperature", "0.5"),
            ("headers", r#"{"x-a":"b"}"#),
            ("mode", "careful"),
            ("api_key", "sk-1"),
            ("unknown", "ignored"),
        ]))
        .unwrap();
        assert_eq!(config.model, "claude");
        assert_eq!(
            config.version, "2023",
            "a string that looks like a number stays a string"
        );
        assert_eq!(config.max_tokens, 1024);
        assert!(config.stream);
        assert_eq!(config.temperature, Some(0.5));
        assert!(config.stop.is_empty());
        assert_eq!(config.headers["x-a"], "b");
        assert_eq!(config.mode, Mode::Careful);
        assert_eq!(config.api_key.expose(), "sk-1");
        assert_eq!(config.retries, 3);
        assert!(!format!("{config:?}").contains("sk-1"), "secrets stay out of Debug");
        let _ = Mode::Fast;
    }

    #[test]
    fn errors_name_the_key() {
        let missing = decode::<Config>(entries(&[("model", "m")])).unwrap_err();
        assert!(
            matches!(&missing, Error::InvalidInput(message) if message.contains("missing field")),
            "{missing}"
        );
        let wrong = decode::<BTreeMap<String, u32>>(entries(&[("max_tokens", "many")])).unwrap_err();
        assert!(
            wrong.to_string().contains("`many` is not a valid value here"),
            "{wrong}"
        );
    }

    #[test]
    fn hooks_without_config_are_unit_structs() {
        #[derive(Deserialize)]
        struct Plain;
        assert!(decode::<Plain>(entries(&[("anything", "1")])).is_ok());
    }
}
