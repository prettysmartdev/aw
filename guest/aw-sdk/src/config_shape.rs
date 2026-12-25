//! Compile-time descriptions for config, shared with the host only as JSON.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The type of a config value, used by [`derive@crate::Config`] to build
/// the component's metadata without running the component.
///
/// Derive this on nested structs with `#[serde(deny_unknown_fields)]`, or
/// with `#[config(open)]` to deliberately accept an opaque value. Maps
/// with `String` keys are free-form; their values still have a checked type.
/// Unit enums use their serde names. Use `Secret<String>` for secret
/// strings, including inside maps and lists. `#[config(secret)]` also
/// works on a `String` or `Option<String>` field.
///
/// A `serde_json::Value` is opaque and accepts no secret references by
/// default. Mark its field `#[config(secrets)]` to allow references inside
/// each `Value`, including values within lists and maps. Use
/// `#[config(any)]` to describe an otherwise unsupported type as opaque,
/// and `#[config(any, secrets)]` if that opaque value needs references.
///
/// ```
/// #[derive(serde::Deserialize, aw::ConfigShape)]
/// #[serde(deny_unknown_fields)]
/// struct Price {
///     /// Dollars per million input tokens.
///     input: f64,
/// }
/// ```
///
/// A nested struct must say whether it takes unknown keys:
///
/// ```compile_fail
/// #[derive(aw::ConfigShape)]
/// struct Unmarked {
///     /// Dollars per million input tokens.
///     input: f64,
/// }
/// ```
///
/// A secret config value is a string:
///
/// ```compile_fail
/// #[derive(aw::Config)]
/// #[serde(deny_unknown_fields)]
/// struct Wrong {
///     /// The token.
///     token: aw::Secret<u64>,
/// }
/// ```
///
/// `secrets` needs a `serde_json::Value` position (or `#[config(any)]`):
///
/// ```compile_fail
/// #[derive(aw::Config)]
/// #[serde(deny_unknown_fields)]
/// struct Wrong {
///     /// Names.
///     #[config(secrets)]
///     names: Vec<String>,
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no config type",
    label = "derive `aw::ConfigShape` on it, or mark the field `#[config(any)]` or `#[config(one_of = […])]`"
)]
pub trait ConfigShape {
    #[doc(hidden)]
    const SHAPE: ConfigTy;
}

macro_rules! scalar {
    ($shape:ident: $($ty:ty),+ $(,)?) => {$(
        impl ConfigShape for $ty { const SHAPE: ConfigTy = ConfigTy::$shape; }
    )+};
}
scalar!(String: String);
scalar!(Bool: bool);
scalar!(Int: i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);
scalar!(Float: f32, f64);
scalar!(Secret: crate::Secret<String>);

impl ConfigShape for serde_json::Value {
    const SHAPE: ConfigTy = ConfigTy::Any { secrets: false };
}
impl<T: ConfigShape> ConfigShape for Option<T> {
    const SHAPE: ConfigTy = T::SHAPE;
}
impl<T: ConfigShape> ConfigShape for Box<T> {
    const SHAPE: ConfigTy = T::SHAPE;
}
impl<T: ConfigShape> ConfigShape for Vec<T> {
    const SHAPE: ConfigTy = ConfigTy::List(&T::SHAPE);
}
impl<T: ConfigShape> ConfigShape for BTreeSet<T> {
    const SHAPE: ConfigTy = ConfigTy::List(&T::SHAPE);
}
impl<T: ConfigShape, S> ConfigShape for HashSet<T, S> {
    const SHAPE: ConfigTy = ConfigTy::List(&T::SHAPE);
}
impl<T: ConfigShape> ConfigShape for BTreeMap<String, T> {
    const SHAPE: ConfigTy = ConfigTy::Map(&T::SHAPE);
}
impl<T: ConfigShape, S> ConfigShape for HashMap<String, T, S> {
    const SHAPE: ConfigTy = ConfigTy::Map(&T::SHAPE);
}

/// Internal const tree used by the derives. Text fragments are JSON-escaped
/// by the macro, so the const serializer only copies bytes.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum ConfigTy {
    String,
    Bool,
    Int,
    Float,
    Secret,
    Any {
        secrets: bool,
    },
    /// Each value is already a quoted JSON string.
    Enum(&'static [&'static str]),
    List(&'static ConfigTy),
    Map(&'static ConfigTy),
    Table(&'static [Entry]),
}

#[doc(hidden)]
pub struct Entry {
    /// Everything up to (but not including) the type.
    pub before: &'static str,
    pub ty: &'static ConfigTy,
    /// Defaults, required, hidden, and the closing brace.
    pub after: &'static str,
}

struct Writer<'a> {
    bytes: &'a mut [u8],
    at: usize,
}
impl Writer<'_> {
    const fn text(&mut self, text: &str) {
        let mut i = 0;
        while i < text.len() {
            if !self.bytes.is_empty() {
                self.bytes[self.at] = text.as_bytes()[i];
            }
            self.at += 1;
            i += 1;
        }
    }

    const fn entries(&mut self, entries: &[Entry]) {
        let mut i = 0;
        while i < entries.len() {
            if i != 0 {
                self.text(",");
            }
            self.text(entries[i].before);
            self.ty(entries[i].ty);
            self.text(entries[i].after);
            i += 1;
        }
    }

    const fn ty(&mut self, ty: &ConfigTy) {
        match ty {
            ConfigTy::String => self.text("\"string\""),
            ConfigTy::Bool => self.text("\"bool\""),
            ConfigTy::Int => self.text("\"int\""),
            ConfigTy::Float => self.text("\"float\""),
            ConfigTy::Secret => self.text("\"secret\""),
            ConfigTy::Any { secrets: false } => self.text("\"any\""),
            ConfigTy::Any { secrets: true } => self.text("{\"any\":{\"secrets\":true}}"),
            ConfigTy::Enum(values) => {
                self.text("{\"enum\":[");
                let mut i = 0;
                while i < values.len() {
                    if i != 0 {
                        self.text(",");
                    }
                    self.text(values[i]);
                    i += 1;
                }
                self.text("]}");
            }
            ConfigTy::List(item) | ConfigTy::Map(item) => {
                self.text(match ty {
                    ConfigTy::List(_) => "{\"list\":",
                    _ => "{\"map\":",
                });
                self.ty(item);
                self.text("}");
            }
            ConfigTy::Table(entries) => {
                self.text("{\"table\":[");
                self.entries(entries);
                self.text("]}");
            }
        }
    }

    const fn section(&mut self, entries: &[Entry]) {
        self.text("{\"aw\":2,\"config\":[");
        self.entries(entries);
        self.text("]}");
    }
}

#[doc(hidden)]
pub const fn config_len(entries: &[Entry]) -> usize {
    let mut writer = Writer { bytes: &mut [], at: 0 };
    writer.section(entries);
    writer.at
}

#[doc(hidden)]
pub const fn config_section<const N: usize>(entries: &[Entry]) -> [u8; N] {
    let mut bytes = [0; N];
    let mut writer = Writer {
        bytes: &mut bytes,
        at: 0,
    };
    writer.section(entries);
    bytes
}

/// The same serializer used for the static custom section, for native tests.
#[doc(hidden)]
pub fn config_json<T: ConfigShape>() -> String {
    let ConfigTy::Table(entries) = T::SHAPE else {
        return String::new();
    };
    let mut bytes = vec![0; config_len(entries)];
    Writer {
        bytes: &mut bytes,
        at: 0,
    }
    .section(entries);
    // The macro supplies UTF-8 JSON fragments and the writer copies them intact.
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
#[allow(dead_code)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Deserialize, crate::ConfigShape)]
    #[serde(deny_unknown_fields, rename_all = "kebab-case")]
    struct Price {
        /// Input cost.
        input: f64,
        /// Cache cost.
        cache_read: Option<f64>,
        /// Attempts.
        #[serde(default = "attempts")]
        #[config(default = 3)]
        attempts: u32,
        /// On.
        #[serde(default)]
        enabled: bool,
    }
    fn attempts() -> u32 {
        3
    }

    #[derive(Deserialize, Serialize, crate::ConfigShape)]
    #[serde(rename_all = "kebab-case")]
    enum Field {
        CacheRead,
        #[serde(rename = "output")]
        OutputTokens,
    }

    #[derive(Deserialize, crate::Config)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Config {
        /// Prices.
        #[serde(default)]
        prices: BTreeMap<String, Price>,
        /// Headers.
        #[serde(default)]
        headers: HashMap<String, BTreeMap<String, crate::Secret<String>>>,
        /// Fields.
        fields: Vec<Field>,
        /// Names.
        #[serde(default)]
        names: BTreeSet<String>,
        /// Numbers.
        #[serde(default)]
        numbers: HashSet<u32>,
        /// Token.
        #[config(secret)]
        api_key: Option<String>,
        /// Required token.
        #[config(secret)]
        token: String,
        /// Opaque.
        opaque: serde_json::Value,
        /// Servers.
        #[serde(default)]
        #[config(secrets)]
        servers: BTreeMap<String, Vec<serde_json::Value>>,
        /// Optional.
        nested: Option<Box<Price>>,
        /// Escaped "quote", slash \, snowman ☃.
        #[serde(rename = "renamed")]
        #[config(default = ["a", "b"])]
        words: Option<Vec<String>>,
        /// Legacy override.
        #[config(json)]
        legacy: Option<Price>,
        /// Override with secrets.
        #[config(any, secrets)]
        external: Option<Price>,
        /// Open.
        open: Option<Open>,
    }

    #[derive(Deserialize, crate::ConfigShape)]
    #[config(open)]
    struct Open {
        /// A known field; extra keys are deliberately allowed.
        name: Option<String>,
    }

    #[test]
    fn exact_nested_metadata_and_const_bytes() {
        let json = config_json::<Config>();
        let price = concat!(
            r#"{"table":[{"key":"input","doc":"Input cost.","type":"float","required":true},"#,
            r#"{"key":"cache-read","doc":"Cache cost.","type":"float"},"#,
            r#"{"key":"attempts","doc":"Attempts.","type":"int","default":3},"#,
            r#"{"key":"enabled","doc":"On.","type":"bool","default":false}]}"#,
        );
        let expected = concat!(
            r#"{"aw":2,"config":[{"key":"prices","doc":"Prices.","type":{"map":PRICE},"default":{}},"#,
            r#"{"key":"headers","doc":"Headers.","type":{"map":{"map":"secret"}},"default":{}},"#,
            r#"{"key":"fields","doc":"Fields.","type":{"list":{"enum":["cache-read","output"]}},"required":true},"#,
            r#"{"key":"names","doc":"Names.","type":{"list":"string"},"default":[]},"#,
            r#"{"key":"numbers","doc":"Numbers.","type":{"list":"int"},"default":[]},"#,
            r#"{"key":"apiKey","doc":"Token.","type":"secret"},"#,
            r#"{"key":"token","doc":"Required token.","type":"secret","required":true},"#,
            r#"{"key":"opaque","doc":"Opaque.","type":"any","required":true},"#,
            r#"{"key":"servers","doc":"Servers.","type":{"map":{"list":{"any":{"secrets":true}}}},"default":{}},"#,
            r#"{"key":"nested","doc":"Optional.","type":PRICE},"#,
            r#"{"key":"renamed","doc":"Escaped \"quote\", slash \\, snowman ☃.","type":{"list":"string"},"default":["a","b"]},"#,
            r#"{"key":"legacy","doc":"Legacy override.","type":"any"},"#,
            r#"{"key":"external","doc":"Override with secrets.","type":{"any":{"secrets":true}}},"#,
            r#"{"key":"open","doc":"Open.","type":"any"}]}"#,
        ).replace("PRICE", price);
        assert_eq!(json, expected);
        const ENTRIES: &[Entry] = match Config::SHAPE {
            ConfigTy::Table(entries) => entries,
            _ => &[],
        };
        const BYTES: [u8; config_len(ENTRIES)] = config_section(ENTRIES);
        assert_eq!(json.as_bytes(), BYTES);
        // Also check that the byte stream is valid JSON, including escapes.
        serde_json::from_str::<serde_json::Value>(&json).unwrap();
    }

    #[test]
    fn a_default_from_a_function_gets_a_test() {
        // The test the derive writes for `attempts` of `Price`.
        __aw_config_default_Price_attempts();
    }

    #[test]
    #[should_panic(expected = "config key `attempts`: serde's default is Ok(Number(3))")]
    fn a_default_that_differs_from_its_function_fails_that_test() {
        crate::__private::check_config_default("attempts", &attempts(), "4");
    }

    #[derive(crate::Config)]
    struct Empty;

    #[test]
    fn unit_config_is_explicitly_empty() {
        assert_eq!(config_json::<Empty>(), r#"{"aw":2,"config":[]}"#);
    }
}
