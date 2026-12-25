//! Hook config as passed through `wasi:config`: one string per top-level key,
//! with secret references, `{ env = "NAME" }` and
//! `{ env = "NAME", format = "Bearer {}" }`, resolved by the host.
//!
//! A reference is recognised by its shape alone, at any depth: a table whose
//! keys are exactly `env`, or `env` and `format`, both strings. Every other
//! table is data; whether a table that nearly reads like a reference is an
//! error is for the component's declaration to say
//! ([`crate::check_config`]). `security.md` rule 4.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value as Json;

use crate::config_keys::{ConfigProblem, MalformedReason};
use crate::env::ProcessEnv;
use crate::manifest::{HookConfig, ManifestError, validate_env_name};
use crate::source::{Location, SourceFile};

/// What resolving does with a secret reference to an environment variable
/// that is not set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnsetVariables {
    /// It is an error ([`ManifestError::MissingSecret`]): the config is for
    /// a session, which needs every value.
    #[default]
    Required,
    /// It is kept as unset and listed ([`ResolvedConfig::unset`]), for a
    /// command that starts no hook. The reference is still checked like any
    /// other. No session can be built from such a config.
    Reported,
}

/// A hook's config, for `wasi:config`.
///
/// String values pass through as they are; numbers, booleans, arrays and
/// tables are encoded as JSON. Values that contain a secret never appear in
/// `Debug` output.
///
/// A config resolved with [`UnsetVariables::Reported`] may hold a key with
/// no value, because a variable it reads is not set. [`values`](Self::values),
/// the one way to all the values, then fails, so what a component gets is
/// always complete.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedConfig {
    entries: BTreeMap<String, Entry>,
}

#[derive(Clone, PartialEq, Eq)]
struct Entry {
    value: Value,
    /// What the manifest wrote, for checking it against the component's
    /// declaration. It holds no secret value.
    shape: Shape,
    secret: bool,
    /// The references it holds, by full path, sorted.
    refs: Vec<ConfigRef>,
}

/// What a key resolved to.
#[derive(Clone, PartialEq, Eq)]
enum Value {
    /// The string the component gets.
    Set(String),
    /// Nothing: at least one reference in it names an unset variable.
    Unset {
        /// The value as JSON with each unset reference as it is written:
        /// only for telling two unset values apart, never for a component.
        written: String,
        /// The unset references, in the order they are written.
        unset: Vec<UnsetVariable>,
    },
}

impl Value {
    fn unset(&self) -> &[UnsetVariable] {
        match self {
            Value::Set(_) => &[],
            Value::Unset { unset, .. } => unset,
        }
    }
}

/// A secret reference whose variable is not set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsetVariable {
    /// Where the reference is in the config, and the variable it reads.
    pub reference: ConfigRef,
    /// Where it is written, else the `config` field.
    pub location: Location,
}

impl UnsetVariable {
    /// The error a command that needs the value stops with, for `hook`.
    pub fn missing(&self, hook: &str) -> ManifestError {
        ManifestError::MissingSecret {
            hook: hook.to_string(),
            var: self.reference.var.clone(),
            path: self.reference.path.clone(),
            location: Box::new(self.location.clone()),
        }
    }
}

impl ResolvedConfig {
    /// Resolves `config` for `hook`, reading secrets from `env` and
    /// treating unset variables as `unset` says.
    ///
    /// For each reference, in path order: the variable's name and the
    /// `format` are checked before the variable is read, then the variable
    /// is read and put into `format`. The component gets only the final
    /// string.
    pub fn resolve(
        config: &HookConfig,
        hook: &str,
        env: &ProcessEnv,
        unset: UnsetVariables,
    ) -> Result<Self, ManifestError> {
        let mut entries = BTreeMap::new();
        for (key, value) in &config.table {
            let at = ConfigPath::key(key);
            let mut resolver = Resolver {
                config,
                hook,
                env,
                treat: unset,
                refs: Vec::new(),
                unset: Vec::new(),
            };
            let shape = Shape::of(value);
            let json = resolver.value(value, &at)?;
            let text = match json {
                Json::String(text) => text,
                other => other.to_string(),
            };
            let value = if resolver.unset.is_empty() {
                Value::Set(text)
            } else {
                Value::Unset {
                    written: text,
                    unset: resolver.unset,
                }
            };
            let mut refs = resolver.refs;
            refs.sort();
            entries.insert(
                key.clone(),
                Entry {
                    value,
                    shape,
                    secret: !refs.is_empty(),
                    refs,
                },
            );
        }
        Ok(Self { entries })
    }

    /// The value of `key`; none when the config does not have it, and when
    /// it reads a variable that is not set. [`contains`](Self::contains)
    /// tells the two apart.
    pub fn get(&self, key: &str) -> Option<&str> {
        match &self.entries.get(key)?.value {
            Value::Set(value) => Some(value),
            Value::Unset { .. } => None,
        }
    }

    /// Whether the config has `key`, with or without a value.
    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Whether `key` is the same here and in `other`: not there, the same
    /// value, or unset and written the same.
    pub fn same_value(&self, other: &Self, key: &str) -> bool {
        match (self.entries.get(key), other.entries.get(key)) {
            (None, None) => true,
            (Some(a), Some(b)) => match (&a.value, &b.value) {
                (Value::Set(a), Value::Set(b)) => a == b,
                (Value::Unset { written: a, .. }, Value::Unset { written: b, .. }) => a == b,
                _ => false,
            },
            _ => false,
        }
    }

    /// The references to variables that are not set, in key order; always
    /// empty for a config resolved with [`UnsetVariables::Required`].
    pub fn unset(&self) -> impl Iterator<Item = &UnsetVariable> {
        self.entries.values().flat_map(|entry| entry.value.unset())
    }

    /// Whether `key`'s value holds a secret.
    pub fn is_secret(&self, key: &str) -> bool {
        self.entries.get(key).is_some_and(|entry| entry.secret)
    }

    /// Sets `key` to a literal `value`, as a setting does; a literal is
    /// never a secret. Its shape is recorded from the JSON, so it is
    /// checked like a written value.
    pub fn set(&mut self, key: &str, value: Json) {
        self.entries.insert(
            key.to_string(),
            Entry {
                value: Value::Set(crate::settings::encode(&value)),
                shape: Shape::of_json(&value),
                secret: false,
                refs: Vec::new(),
            },
        );
    }

    /// Every reference, with its full path, sorted by path then variable.
    pub fn references(&self) -> impl Iterator<Item = &ConfigRef> {
        self.entries.values().flat_map(|entry| entry.refs.iter())
    }

    /// Every key, in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Every key and value, in key order, as a component gets them, or the
    /// first reference to a variable that is not set.
    pub fn values(&self) -> Result<Vec<(String, String)>, &UnsetVariable> {
        self.entries
            .iter()
            .filter_map(|(key, entry)| match &entry.value {
                Value::Set(value) => Some(Ok((key.clone(), value.clone()))),
                Value::Unset { unset, .. } => unset.first().map(Err),
            })
            .collect()
    }

    /// Every key and the shape of the value written for it, in key order.
    pub fn shapes(&self) -> impl Iterator<Item = (&str, &Shape)> {
        self.entries.iter().map(|(key, entry)| (key.as_str(), &entry.shape))
    }
}

impl fmt::Debug for ResolvedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.entries.iter().map(|(key, entry)| {
                let shown = match &entry.value {
                    Value::Unset { .. } => "<unset>",
                    Value::Set(_) if entry.secret || entry.shape.holds_format() => "<secret>",
                    Value::Set(value) => value.as_str(),
                };
                (key, shown)
            }))
            .finish()
    }
}

/// Resolves one top-level value, collecting its references.
struct Resolver<'a> {
    config: &'a HookConfig,
    hook: &'a str,
    env: &'a ProcessEnv,
    treat: UnsetVariables,
    refs: Vec<ConfigRef>,
    unset: Vec<UnsetVariable>,
}

impl Resolver<'_> {
    fn value(&mut self, value: &toml::Value, at: &ConfigPath) -> Result<Json, ManifestError> {
        Ok(match value {
            toml::Value::String(text) => Json::String(text.clone()),
            toml::Value::Integer(number) => Json::from(*number),
            toml::Value::Float(number) => Json::from(*number),
            toml::Value::Boolean(flag) => Json::Bool(*flag),
            toml::Value::Datetime(datetime) => Json::String(datetime.to_string()),
            toml::Value::Array(items) => Json::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| self.value(item, &at.item(index)))
                    .collect::<Result<_, _>>()?,
            ),
            toml::Value::Table(table) => {
                if let Some((var, format)) = reference(table) {
                    return self.secret(var, format, at);
                }
                // An attempted formatted reference cannot turn its format
                // into another environment read while waiting for the schema.
                if table
                    .iter()
                    .any(|(key, value)| key.eq_ignore_ascii_case("env") && value.is_str())
                    && table.get("format").is_some_and(|value| !value.is_str())
                {
                    return Err(ManifestError::InvalidConfig {
                        hook: self.hook.to_string(),
                        path: at.clone(),
                        problem: Box::new(ConfigProblem::MalformedSecret {
                            reason: MalformedReason::FormatNotAString,
                        }),
                        location: Some(Box::new(
                            self.config
                                .locations
                                .value_or(&at.child("format"), &self.config.location),
                        )),
                    });
                }
                Json::Object(
                    table
                        .iter()
                        .map(|(key, item)| Ok((key.clone(), self.value(item, &at.child(key))?)))
                        .collect::<Result<_, ManifestError>>()?,
                )
            }
        })
    }

    /// The final string of the reference at `at`: the name and the format
    /// are checked before the variable is read. A reference that is kept as
    /// unset stays the table it is written as.
    fn secret(&mut self, var: &str, format: Option<&str>, at: &ConfigPath) -> Result<Json, ManifestError> {
        let locations = &self.config.locations;
        if validate_env_name(var).is_err() {
            return Err(ManifestError::InvalidConfig {
                hook: self.hook.to_string(),
                path: at.clone(),
                problem: Box::new(ConfigProblem::MalformedSecret {
                    reason: MalformedReason::InvalidName(var.to_string()),
                }),
                location: Some(Box::new(locations.value_or(&at.child("env"), &self.config.location))),
            });
        }
        let parsed =
            format
                .map(SecretFormat::parse)
                .transpose()
                .map_err(|problem| ManifestError::InvalidSecretFormat {
                    hook: self.hook.to_string(),
                    path: at.clone(),
                    problem,
                    location: Some(Box::new(locations.value_or(&at.child("format"), &self.config.location))),
                })?;
        let reference = ConfigRef {
            path: at.clone(),
            var: var.to_string(),
        };
        self.refs.push(reference.clone());
        let Some(value) = self.env.var(var) else {
            let unset = UnsetVariable {
                reference,
                location: locations.value_or(at, &self.config.location),
            };
            return match self.treat {
                UnsetVariables::Required => Err(unset.missing(self.hook)),
                UnsetVariables::Reported => {
                    self.unset.push(unset);
                    Ok(serde_json::json!({ "env": var, "format": format }))
                }
            };
        };
        Ok(Json::String(match parsed {
            Some(format) => format.apply(value),
            None => value.to_string(),
        }))
    }
}

/// The variable and format a reference reads, if `table` is one: its keys
/// are exactly `env`, or `env` and `format`, both strings.
fn reference(table: &toml::Table) -> Option<(&str, Option<&str>)> {
    let var = table.get("env")?.as_str()?;
    match (table.len(), table.get("format")) {
        (1, None) => Some((var, None)),
        (2, Some(toml::Value::String(format))) => Some((var, Some(format))),
        _ => None,
    }
}

/// Redacts reference templates before a manifest diff is shown or logged.
/// Spans preserve unrelated text, comments and the spelling of references.
pub(crate) fn redact_formats(text: &str) -> std::borrow::Cow<'_, str> {
    use std::ops::Range;
    use toml_edit::{Item, Value};

    fn item(node: &Item, spans: &mut Vec<Range<usize>>) {
        match node {
            Item::Table(table) => item_table(table, spans),
            Item::Value(inner) => value(inner, spans),
            Item::ArrayOfTables(tables) => {
                for table in tables {
                    // Reuse the table traversal without changing the source spans.
                    item_table(table, spans);
                }
            }
            Item::None => {}
        }
    }
    fn item_table(table: &toml_edit::Table, spans: &mut Vec<Range<usize>>) {
        let reference = table.iter().any(|(key, _)| key.eq_ignore_ascii_case("env"));
        for (key, child) in table.iter() {
            if reference && key == "format" {
                spans.extend(child.span());
            } else {
                item(child, spans);
            }
        }
    }
    fn value(inner: &Value, spans: &mut Vec<Range<usize>>) {
        match inner {
            Value::InlineTable(table) => {
                let reference = table.iter().any(|(key, _)| key.eq_ignore_ascii_case("env"));
                for (key, child) in table.iter() {
                    if reference && key == "format" {
                        spans.extend(child.span());
                    } else {
                        value(child, spans);
                    }
                }
            }
            Value::Array(items) => {
                for child in items {
                    value(child, spans);
                }
            }
            _ => {}
        }
    }

    let Ok(doc) = toml_edit::Document::parse(text) else {
        return text.into();
    };
    let mut spans = Vec::new();
    item(doc.as_item(), &mut spans);
    if spans.is_empty() {
        return text.into();
    }
    spans.sort_by_key(|span| span.start);
    let mut out = text.to_string();
    for span in spans.into_iter().rev() {
        if out.get(span.clone()).is_some() {
            out.replace_range(span, "\"<redacted>\"");
        }
    }
    out.into()
}

/// A value as the manifest wrote it, for checking it against the
/// component's declaration. A reference is kept unresolved; no secret value
/// is ever in a `Shape`.
#[derive(Clone, PartialEq, Eq)]
pub enum Shape {
    /// JSON null, never a string or a typed scalar.
    Null,
    /// A literal string; a TOML datetime as its text.
    String(String),
    /// A whole number.
    Int,
    /// A number with a fraction.
    Float,
    /// `true` or `false`.
    Bool,
    /// A list.
    List(Vec<Shape>),
    /// A table that is not a reference.
    Table(BTreeMap<String, Shape>),
    /// A secret reference, unresolved.
    Secret {
        /// The variable it reads.
        var: String,
        /// Its `format`, if any.
        format: Option<String>,
    },
}

impl fmt::Debug for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("Null"),
            Self::String(value) => f.debug_tuple("String").field(value).finish(),
            Self::Int => f.write_str("Int"),
            Self::Float => f.write_str("Float"),
            Self::Bool => f.write_str("Bool"),
            Self::List(items) => f.debug_tuple("List").field(items).finish(),
            Self::Table(table) if table.contains_key("format") => f.write_str("Table(<redacted>)"),
            Self::Table(table) => f.debug_tuple("Table").field(table).finish(),
            Self::Secret { var, .. } => f.debug_struct("Secret").field("var", var).finish_non_exhaustive(),
        }
    }
}

impl Shape {
    fn holds_format(&self) -> bool {
        match self {
            Self::Secret { format, .. } => format.is_some(),
            Self::Table(table) => table.contains_key("format") || table.values().any(Self::holds_format),
            Self::List(items) => items.iter().any(Self::holds_format),
            _ => false,
        }
    }

    /// The shape of a TOML value as the manifest wrote it.
    pub fn of(value: &toml::Value) -> Self {
        match value {
            toml::Value::String(text) => Shape::String(text.clone()),
            toml::Value::Datetime(datetime) => Shape::String(datetime.to_string()),
            toml::Value::Integer(_) => Shape::Int,
            toml::Value::Float(_) => Shape::Float,
            toml::Value::Boolean(_) => Shape::Bool,
            toml::Value::Array(items) => Shape::List(items.iter().map(Shape::of).collect()),
            toml::Value::Table(table) => match reference(table) {
                Some((var, format)) => Shape::Secret {
                    var: var.to_string(),
                    format: format.map(str::to_string),
                },
                None => Shape::Table(
                    table
                        .iter()
                        .map(|(key, value)| (key.clone(), Shape::of(value)))
                        .collect(),
                ),
            },
        }
    }

    /// The shape of a literal JSON value, such as a setting's: never a
    /// reference. JSON null keeps its own shape.
    pub fn of_json(value: &Json) -> Self {
        match value {
            Json::Null => Shape::Null,
            Json::Bool(_) => Shape::Bool,
            Json::Number(number) if number.is_i64() || number.is_u64() => Shape::Int,
            Json::Number(_) => Shape::Float,
            Json::String(text) => Shape::String(text.clone()),
            Json::Array(items) => Shape::List(items.iter().map(Shape::of_json).collect()),
            Json::Object(table) => Shape::Table(
                table
                    .iter()
                    .map(|(key, value)| (key.clone(), Shape::of_json(value)))
                    .collect(),
            ),
        }
    }

    /// What it is, as an error names it: `a string`, `a list`.
    pub fn described(&self) -> &'static str {
        match self {
            Shape::Null => "null",
            Shape::String(_) => "a string",
            Shape::Int => "a whole number",
            Shape::Float => "a number with a fraction",
            Shape::Bool => "true or false",
            Shape::List(_) => "a list",
            Shape::Table(_) => "a table",
            Shape::Secret { .. } => "a secret reference",
        }
    }
}

/// One step of a [`ConfigPath`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathSegment {
    /// A table key.
    Key(String),
    /// A list index, from 0.
    Index(usize),
}

/// Where a value is in a hook's config, such as
/// `headers."api.github.com".Authorization`. Never empty: the first step is
/// a top-level key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigPath(Vec<PathSegment>);

impl ConfigPath {
    /// The top-level key `top`.
    pub fn key(top: &str) -> Self {
        Self(vec![PathSegment::Key(top.to_string())])
    }

    /// The key `key` of the table at this path.
    pub fn child(&self, key: &str) -> Self {
        let mut segments = self.0.clone();
        segments.push(PathSegment::Key(key.to_string()));
        Self(segments)
    }

    /// The item `index` of the list at this path.
    pub fn item(&self, index: usize) -> Self {
        let mut segments = self.0.clone();
        segments.push(PathSegment::Index(index));
        Self(segments)
    }

    /// The top-level key.
    pub fn top(&self) -> &str {
        match self.0.first() {
            Some(PathSegment::Key(key)) => key,
            _ => "",
        }
    }

    /// How many steps it has; 1 for a top-level key.
    pub fn depth(&self) -> usize {
        self.0.len()
    }

    /// Its steps.
    pub fn segments(&self) -> &[PathSegment] {
        &self.0
    }

    /// The path of the table or list it is in; none for a top-level key.
    pub fn parent(&self) -> Option<Self> {
        (self.0.len() > 1).then(|| Self(self.0[..self.0.len() - 1].to_vec()))
    }

    /// Its last step, rendered: a key as a path writes it, an index as
    /// `[i]`.
    pub fn last(&self) -> String {
        match self.0.last() {
            Some(PathSegment::Key(key)) => render_key(key),
            Some(PathSegment::Index(index)) => format!("[{index}]"),
            None => String::new(),
        }
    }

    /// Whether its last step is a list index.
    pub fn is_item(&self) -> bool {
        matches!(self.0.last(), Some(PathSegment::Index(_)))
    }
}

impl fmt::Display for ConfigPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.0.iter().enumerate() {
            match segment {
                PathSegment::Key(key) if index == 0 => f.write_str(&render_key(key))?,
                PathSegment::Key(key) => write!(f, ".{}", render_key(key))?,
                PathSegment::Index(item) => write!(f, "[{item}]")?,
            }
        }
        Ok(())
    }
}

/// A key as a path writes it: bare when it is ASCII letters, digits, `-`
/// and `_`, else as a TOML basic string.
pub(crate) fn render_key(key: &str) -> String {
    let bare = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if bare {
        return key.to_string();
    }
    let mut out = String::with_capacity(key.len() + 2);
    out.push('"');
    for c in key.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < '\u{20}' || c == '\u{7f}' => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One secret reference of a hook's config: where it is and the variable
/// it reads. Ordered by path, then variable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigRef {
    /// Where the reference is.
    pub path: ConfigPath,
    /// The variable it reads.
    pub var: String,
}

/// A secret's `format`, checked: the text around the one `{}` the value
/// goes in, braces unescaped.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretFormat {
    prefix: String,
    suffix: String,
}

impl fmt::Debug for SecretFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretFormat(<redacted>)")
    }
}

impl SecretFormat {
    /// The longest `format`, in bytes.
    pub const MAX_BYTES: usize = 256;

    /// How to write a valid `format`, for errors.
    pub const FIX: &'static str = "write format with exactly one {} where the value goes, such as format = \"Bearer {}\"; write a literal brace as {{ or }}";

    /// Checks `text`: at most [`Self::MAX_BYTES`] bytes, no control
    /// characters, exactly one `{}`, and `{{` and `}}` for literal braces.
    pub fn parse(text: &str) -> Result<Self, FormatProblem> {
        if text.len() > Self::MAX_BYTES {
            return Err(FormatProblem::TooLong { max: Self::MAX_BYTES });
        }
        if text.chars().any(char::is_control) {
            return Err(FormatProblem::ControlCharacter);
        }
        let mut parts = [String::new(), String::new()];
        let mut placeholders = 0usize;
        let mut chars = text.chars().enumerate().peekable();
        while let Some((index, c)) = chars.next() {
            let out = &mut parts[placeholders.min(1)];
            match c {
                '{' if chars.peek().is_some_and(|(_, next)| *next == '{') => {
                    chars.next();
                    out.push('{');
                }
                '}' if chars.peek().is_some_and(|(_, next)| *next == '}') => {
                    chars.next();
                    out.push('}');
                }
                '{' if chars.peek().is_some_and(|(_, next)| *next == '}') => {
                    chars.next();
                    placeholders += 1;
                }
                '{' | '}' => return Err(FormatProblem::StrayBrace { at: index + 1 }),
                c => out.push(c),
            }
        }
        match placeholders {
            0 => Err(FormatProblem::NoPlaceholder),
            1 => {
                let [prefix, suffix] = parts;
                Ok(Self { prefix, suffix })
            }
            _ => Err(FormatProblem::SeveralPlaceholders),
        }
    }

    /// `value` in its place.
    pub fn apply(&self, value: &str) -> String {
        format!("{}{value}{}", self.prefix, self.suffix)
    }
}

/// What is wrong with a secret's `format`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatProblem {
    /// It is not a string; reported as a malformed reference instead.
    NotAString,
    /// It is longer than `max` bytes.
    TooLong {
        /// The most bytes it may have.
        max: usize,
    },
    /// It holds a control character, such as a line break.
    ControlCharacter,
    /// A `{` or `}` that is neither `{}`, `{{` nor `}}`.
    StrayBrace {
        /// Its one-based character index.
        at: usize,
    },
    /// It has no `{}`.
    NoPlaceholder,
    /// It has more than one `{}`.
    SeveralPlaceholders,
}

impl FormatProblem {
    /// Why, as the error's sentence ends: `it has no {}`.
    pub fn reason(&self) -> String {
        match self {
            FormatProblem::NotAString => "it is not a string".to_string(),
            FormatProblem::TooLong { max } => format!("it is longer than {max} bytes"),
            FormatProblem::ControlCharacter => "it holds a control character, such as a line break".to_string(),
            FormatProblem::StrayBrace { at } => format!("it has a stray brace at character {at}"),
            FormatProblem::NoPlaceholder => "it has no {}".to_string(),
            FormatProblem::SeveralPlaceholders => "it has more than one {}".to_string(),
        }
    }
}

/// Where each nested key and value of a hook's `config` is written, by
/// path, for errors that point at the offending part. Empty for a config
/// that is not in a manifest file, such as a plugin's or a default's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigLocations(BTreeMap<ConfigPath, Spot>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Spot {
    key: Option<Location>,
    value: Option<Location>,
}

impl ConfigLocations {
    /// Indexes `config`, the item of a hook's `config` as `toml_edit` parsed
    /// `file`.
    pub(crate) fn index(file: &SourceFile, config: &toml_edit::Item) -> Self {
        let mut out = Self::default();
        out.item(file, config, None);
        out
    }

    /// Whether nothing is indexed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Where the key at `path` is written: its own key, else the nearest
    /// ancestor's.
    pub fn key(&self, path: &ConfigPath) -> Option<Location> {
        self.find(path, |spot| spot.key.as_ref().or(spot.value.as_ref()))
    }

    /// Where the value at `path` is written, else the nearest ancestor's.
    pub fn value(&self, path: &ConfigPath) -> Option<Location> {
        self.find(path, |spot| spot.value.as_ref().or(spot.key.as_ref()))
    }

    /// Where the value at `path` is written, else `fallback`.
    pub fn value_or(&self, path: &ConfigPath, fallback: &Location) -> Location {
        self.value(path).unwrap_or_else(|| fallback.clone())
    }

    fn find(&self, path: &ConfigPath, pick: impl Fn(&Spot) -> Option<&Location>) -> Option<Location> {
        let mut at = Some(path.clone());
        while let Some(path) = at {
            if let Some(location) = self.0.get(&path).and_then(&pick) {
                return Some(location.clone());
            }
            at = path.parent();
        }
        None
    }

    fn record(
        &mut self,
        path: ConfigPath,
        file: &SourceFile,
        key: Option<std::ops::Range<usize>>,
        value: Option<std::ops::Range<usize>>,
    ) {
        let spot = Spot {
            key: key.map(|span| file.location(span)),
            value: value.map(|span| file.location(span)),
        };
        self.0.insert(path, spot);
    }

    fn at(base: Option<&ConfigPath>, key: &str) -> ConfigPath {
        base.map_or_else(|| ConfigPath::key(key), |base| base.child(key))
    }

    fn item(&mut self, file: &SourceFile, item: &toml_edit::Item, base: Option<&ConfigPath>) {
        match item {
            toml_edit::Item::Table(table) => {
                for (name, _) in table.iter() {
                    if let Some((key, child)) = table.get_key_value(name) {
                        let path = Self::at(base, name);
                        self.record(path.clone(), file, key.span(), child.span());
                        self.item(file, child, Some(&path));
                    }
                }
            }
            toml_edit::Item::ArrayOfTables(tables) => {
                if let Some(base) = base {
                    for (index, table) in tables.iter().enumerate() {
                        let path = base.item(index);
                        self.record(path.clone(), file, None, table.span());
                        for (name, _) in table.iter() {
                            if let Some((key, child)) = table.get_key_value(name) {
                                let child_path = path.child(name);
                                self.record(child_path.clone(), file, key.span(), child.span());
                                self.item(file, child, Some(&child_path));
                            }
                        }
                    }
                }
            }
            toml_edit::Item::Value(value) => self.value_item(file, value, base),
            toml_edit::Item::None => {}
        }
    }

    fn value_item(&mut self, file: &SourceFile, value: &toml_edit::Value, base: Option<&ConfigPath>) {
        match value {
            toml_edit::Value::InlineTable(table) => {
                for (name, _) in table.iter() {
                    if let Some((key, child)) = table.get_key_value(name) {
                        let path = Self::at(base, name);
                        self.record(path.clone(), file, key.span(), child.span());
                        self.item(file, child, Some(&path));
                    }
                }
            }
            toml_edit::Value::Array(items) => {
                if let Some(base) = base {
                    for (index, item) in items.iter().enumerate() {
                        let path = base.item(index);
                        self.record(path.clone(), file, None, item.span());
                        self.value_item(file, item, Some(&path));
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> HookConfig {
        HookConfig {
            table: toml::from_str(text).unwrap(),
            location: crate::SourceFile::new("aw.toml", text).location(0..1),
            locations: ConfigLocations::default(),
        }
    }

    fn resolve(text: &str, env: &ProcessEnv) -> Result<ResolvedConfig, ManifestError> {
        ResolvedConfig::resolve(&config(text), "h", env, UnsetVariables::Required)
    }

    fn reported(text: &str, env: &ProcessEnv) -> Result<ResolvedConfig, ManifestError> {
        ResolvedConfig::resolve(&config(text), "h", env, UnsetVariables::Reported)
    }

    #[test]
    fn strings_pass_through_and_the_rest_is_json() {
        let resolved = resolve(
            "model = \"m\"\nmax = 3\nstream = true\nlist = [1, 2]\nnested = { a = { b = \"c\" } }",
            &ProcessEnv::new("/"),
        )
        .unwrap();
        assert_eq!(resolved.get("model"), Some("m"));
        assert_eq!(resolved.get("max"), Some("3"));
        assert_eq!(resolved.get("stream"), Some("true"));
        assert_eq!(resolved.get("list"), Some("[1,2]"));
        assert_eq!(resolved.get("nested"), Some(r#"{"a":{"b":"c"}}"#));
    }

    #[test]
    fn secrets_resolve_anywhere_and_stay_out_of_debug() {
        let env = ProcessEnv::new("/").with_var("KEY", "s3cret");
        let resolved = resolve(
            "api_key = { env = \"KEY\" }\nheaders = { auth = { env = \"KEY\" } }\nplain = \"p\"",
            &env,
        )
        .unwrap();
        assert_eq!(resolved.get("api_key"), Some("s3cret"));
        assert_eq!(resolved.get("headers"), Some(r#"{"auth":"s3cret"}"#));
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(debug.contains("\"plain\": \"p\""), "{debug}");
    }

    #[test]
    fn a_formatted_secret_is_the_final_string_and_stays_out_of_debug() {
        let env = ProcessEnv::new("/").with_var("GH_TOKEN", "ghp_s3cret");
        let resolved = resolve(
            "headers = { \"api.github.com\" = { Authorization = { env = \"GH_TOKEN\", format = \"Bearer {}\" } } }",
            &env,
        )
        .unwrap();
        assert_eq!(
            resolved.get("headers"),
            Some(r#"{"api.github.com":{"Authorization":"Bearer ghp_s3cret"}}"#)
        );
        assert!(resolved.is_secret("headers"));
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("ghp_s3cret") && !debug.contains("Bearer"), "{debug}");
        let refs: Vec<String> = resolved
            .references()
            .map(|reference| format!("{} ${}", reference.path, reference.var))
            .collect();
        assert_eq!(refs, [r#"headers."api.github.com".Authorization $GH_TOKEN"#]);
        let shapes: Vec<_> = resolved.shapes().collect();
        let Shape::Table(hosts) = shapes[0].1 else {
            panic!("{shapes:?}")
        };
        assert_eq!(
            hosts["api.github.com"],
            Shape::Table(BTreeMap::from([(
                "Authorization".to_string(),
                Shape::Secret {
                    var: "GH_TOKEN".into(),
                    format: Some("Bearer {}".into())
                }
            )]))
        );
        assert!(!format!("{shapes:?}").contains("ghp_s3cret"));
        assert!(!format!("{shapes:?}").contains("Bearer"));
        assert!(!format!("{:?}", SecretFormat::parse("Bearer {}").unwrap()).contains("Bearer"));
    }

    #[test]
    fn a_format_cannot_read_another_variable() {
        for text in [
            r#"token = { env = "FIRST_UNSET", format = { env = "SECOND_UNSET" } }"#,
            r#"token = { env = "FIRST_UNSET", format = { env = "SECOND_UNSET" }, extra = 1 }"#,
            r#"token = { Env = "FIRST_UNSET", format = { env = "SECOND_UNSET" } }"#,
        ] {
            let error = resolve(text, &ProcessEnv::new("/")).unwrap_err();
            assert!(matches!(error, ManifestError::InvalidConfig { ref problem, .. }
                if matches!(**problem, ConfigProblem::MalformedSecret { reason: MalformedReason::FormatNotAString })));
            assert!(!error.to_string().contains("SECOND_UNSET"));
        }
    }

    #[test]
    fn template_redaction_covers_tables_lists_escaped_keys_and_multiline_values() {
        for text in [
            "[token]\nenv = 'KEY'\nformat = '''private-template-marker\n{}'''\n",
            "[[tokens]]\nenv = 'KEY'\nformat = 'private-template-marker {}'\n",
            r#"tokens = [{ "\u0065nv" = "KEY", "\u0066ormat" = "private-template-marker {}" }]"#,
        ] {
            let redacted = redact_formats(text);
            assert!(!redacted.contains("private-template-marker"));
            assert!(redacted.contains("KEY") && redacted.contains("<redacted>"));
            assert!(toml::from_str::<toml::Table>(&redacted).is_ok());
        }
    }

    #[test]
    fn references_have_full_paths_with_indices_in_order() {
        let env = ProcessEnv::new("/").with_var("A", "a").with_var("B", "b");
        let resolved = resolve(
            "z = { env = \"A\" }\nlist = [\"x\", { env = \"B\" }, { inner = { env = \"A\" } }]",
            &env,
        )
        .unwrap();
        let refs: Vec<String> = resolved
            .references()
            .map(|reference| format!("{}={}", reference.path, reference.var))
            .collect();
        assert_eq!(refs, ["list[1]=B", "list[2].inner=A", "z=A"]);
    }

    #[test]
    fn missing_secret_names_the_variable_and_the_path() {
        let error = ResolvedConfig::resolve(
            &config("headers = { x = { env = \"MISSING_KEY\" } }"),
            "model",
            &ProcessEnv::new("/"),
            UnsetVariables::Required,
        )
        .unwrap_err();
        match error {
            ManifestError::MissingSecret { hook, var, path, .. } => {
                assert_eq!((hook.as_str(), var.as_str()), ("model", "MISSING_KEY"));
                assert_eq!(path.to_string(), "headers.x");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn reported_lists_every_unset_reference_at_any_depth() {
        let env = ProcessEnv::new("/").with_var("SET", "s3cret").with_var("EMPTY", "");
        let text = concat!(
            "api_key = { env = \"KEY\" }\n",
            "empty = { env = \"EMPTY\" }\n",
            "headers = { \"a.b\" = { Authorization = { env = \"TOKEN\", format = \"Bearer {}\" } }, set = { env = \"SET\" } }\n",
            "list = [\"x\", { env = \"SET\" }, { inner = { env = \"KEY\" } }]\n",
            "model = \"m\"\n",
            "ok = { env = \"SET\" }\n",
        );
        let resolved = reported(text, &env).unwrap();
        let unset: Vec<String> = resolved
            .unset()
            .map(|unset| format!("{}={}", unset.reference.path, unset.reference.var))
            .collect();
        assert_eq!(
            unset,
            [
                "api_key=KEY",
                "empty=EMPTY",
                "headers.\"a.b\".Authorization=TOKEN",
                "list[2].inner=KEY",
            ]
        );
        // Set or not, every reference is listed as one.
        assert_eq!(resolved.references().count(), 7);
        // An unset key is there, but it has no value, not an empty one.
        for key in ["api_key", "empty", "headers", "list"] {
            assert!(resolved.contains(key) && resolved.is_secret(key), "{key}");
            assert_eq!(resolved.get(key), None, "{key}");
        }
        assert_eq!(resolved.get("ok"), Some("s3cret"));
        assert_eq!(resolved.get("model"), Some("m"));
        assert!(!resolved.contains("other"));
        // What a component gets cannot be read at all.
        assert_eq!(resolved.values().unwrap_err().reference.var, "KEY");
        let debug = format!("{resolved:?}");
        assert!(debug.contains("\"api_key\": \"<unset>\""), "{debug}");
        assert!(!debug.contains("s3cret") && !debug.contains("Bearer"), "{debug}");
    }

    #[test]
    fn reported_resolves_like_required_when_every_variable_is_set() {
        let env = ProcessEnv::new("/").with_var("A", "a");
        let text = "z = { env = \"A\", format = \"Bearer {}\" }\nlist = [\"x\", { env = \"A\" }]\nn = 1";
        let resolved = reported(text, &env).unwrap();
        assert_eq!(resolved, resolve(text, &env).unwrap());
        assert_eq!(resolved.unset().count(), 0);
        assert_eq!(
            resolved.values().unwrap(),
            [("list", r#"["x","a"]"#), ("n", "1"), ("z", "Bearer a")]
                .map(|(key, value)| (key.to_string(), value.to_string()))
        );
    }

    #[test]
    fn reported_still_refuses_malformed_references() {
        let env = ProcessEnv::new("/");
        // Each comes after an unset reference, which does not hide it.
        for (text, format) in [
            ("a = { env = \"UNSET\" }\nt = { env = \"NOT A NAME\" }", false),
            ("a = { env = \"UNSET\" }\nt = { env = \"UNSET\", format = 1 }", false),
            (
                "a = { env = \"UNSET\" }\nt = { env = \"UNSET\", format = \"Bearer\" }",
                true,
            ),
            (
                "a = [{ env = \"UNSET\" }, { env = \"UNSET\", format = \"{} {}\" }]",
                true,
            ),
        ] {
            let error = reported(text, &env).unwrap_err();
            match error {
                ManifestError::InvalidConfig { .. } => assert!(!format, "{text}"),
                ManifestError::InvalidSecretFormat { .. } => assert!(format, "{text}"),
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn unset_values_are_the_same_only_when_written_the_same() {
        let env = ProcessEnv::new("/").with_var("SET", "s");
        let same = |a: &str, b: &str| reported(a, &env).unwrap().same_value(&reported(b, &env).unwrap(), "t");
        let base = "t = { rules = 1, key = { env = \"UNSET\" } }";
        assert!(same(base, base));
        assert!(!same(base, "t = { rules = 2, key = { env = \"UNSET\" } }"));
        assert!(!same(base, "t = { rules = 1, key = { env = \"OTHER\" } }"));
        assert!(!same(
            base,
            "t = { rules = 1, key = { env = \"UNSET\", format = \"Bearer {}\" } }"
        ));
        assert!(!same(base, "t = { rules = 1, key = { env = \"SET\" } }"));
        assert!(!same(base, "other = 1"));
        assert!(same("t = 1", "t = 1") && !same("t = 1", "t = 2") && same("a = 1", "a = 2"));
    }

    #[test]
    fn a_bad_format_is_refused_before_the_variable_is_read() {
        // The variable is unset: a format error still comes first.
        let error = resolve(
            "t = { env = \"UNSET\", format = \"Bearer {} {}\" }",
            &ProcessEnv::new("/"),
        )
        .unwrap_err();
        match &error {
            ManifestError::InvalidSecretFormat { path, problem, .. } => {
                assert_eq!(path.to_string(), "t");
                assert_eq!(*problem, FormatProblem::SeveralPlaceholders);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            error.to_string(),
            "hook `h`'s config `t` has an invalid format: it has more than one {}"
        );
    }

    #[test]
    fn an_invalid_variable_name_is_a_malformed_reference() {
        let error = resolve("t = { env = \"NOT A NAME\" }", &ProcessEnv::new("/")).unwrap_err();
        match error {
            ManifestError::InvalidConfig { path, problem, .. } => {
                assert_eq!(path.to_string(), "t");
                assert_eq!(
                    *problem,
                    ConfigProblem::MalformedSecret {
                        reason: MalformedReason::InvalidName("NOT A NAME".into())
                    }
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn only_env_or_env_and_format_strings_are_references() {
        let env = ProcessEnv::new("/").with_var("X", "x");
        let shape = |text: &str| {
            let resolved = resolve(text, &env).unwrap();
            resolved.shapes().next().unwrap().1.clone()
        };
        assert_eq!(
            shape("t = { env = \"X\" }"),
            Shape::Secret {
                var: "X".into(),
                format: None
            }
        );
        assert_eq!(
            shape("t = { env = \"X\", format = \"{}\" }"),
            Shape::Secret {
                var: "X".into(),
                format: Some("{}".into())
            }
        );
        // Other near-misses are data here; the schema decides they are errors.
        for near in [
            "t = { env = \"X\", prefix = \"Bearer \" }",
            "t = { env = \"X\", format = \"{}\", other = 1 }",
            "t = { env = 1 }",
            "t = { Env = \"X\" }",
            "t = { format = \"{}\" }",
        ] {
            let resolved = resolve(near, &env).unwrap();
            assert!(matches!(resolved.shapes().next().unwrap().1, Shape::Table(_)), "{near}");
            assert_eq!(resolved.references().count(), 0, "{near}");
            assert!(!resolved.is_secret("t"), "{near}");
        }
        assert!(matches!(
            resolve("t = { env = \"X\", format = 1 }", &env),
            Err(ManifestError::InvalidConfig { .. })
        ));
        // `format = "{}"` is the same as no format.
        assert_eq!(
            resolve("t = { env = \"X\", format = \"{}\" }", &env).unwrap().get("t"),
            Some("x")
        );
    }

    #[test]
    fn format_grammar() {
        let ok = |text: &str, value: &str| SecretFormat::parse(text).unwrap().apply(value);
        assert_eq!(ok("Bearer {}", "t"), "Bearer t");
        assert_eq!(ok("{}", "t"), "t");
        assert_eq!(ok("{{{}}}", "t"), "{t}");
        assert_eq!(ok("a {{literal}} {} b", "t"), "a {literal} t b");
        assert_eq!(ok("é{}ü", "t"), "étü");
        let bad = |text: &str| SecretFormat::parse(text).unwrap_err();
        assert_eq!(bad("Bearer"), FormatProblem::NoPlaceholder);
        assert_eq!(bad("{{}}"), FormatProblem::NoPlaceholder);
        assert_eq!(bad("{} {}"), FormatProblem::SeveralPlaceholders);
        assert_eq!(bad("ab{name}"), FormatProblem::StrayBrace { at: 3 });
        assert_eq!(bad("{} }"), FormatProblem::StrayBrace { at: 4 });
        assert_eq!(bad("{"), FormatProblem::StrayBrace { at: 1 });
        assert_eq!(bad("Bearer {}\r\nX-Evil: 1"), FormatProblem::ControlCharacter);
        assert_eq!(bad("Bearer {}\n"), FormatProblem::ControlCharacter);
        assert_eq!(bad("Bearer\t{}"), FormatProblem::ControlCharacter);
        assert_eq!(bad("\u{85}{}"), FormatProblem::ControlCharacter);
        let at_limit = format!("{}{{}}", "a".repeat(254));
        assert_eq!(at_limit.len(), 256);
        assert!(SecretFormat::parse(&at_limit).is_ok());
        let over = format!("{}{{}}", "a".repeat(255));
        assert_eq!(bad(&over), FormatProblem::TooLong { max: 256 });
        assert_eq!(bad(&over).reason(), "it is longer than 256 bytes");
    }

    #[test]
    fn paths_render_as_toml_keys() {
        let headers = ConfigPath::key("headers")
            .child("api.github.com")
            .child("Authorization");
        assert_eq!(headers.to_string(), r#"headers."api.github.com".Authorization"#);
        assert_eq!(headers.depth(), 3);
        assert_eq!(headers.top(), "headers");
        assert_eq!(ConfigPath::key("api_key").to_string(), "api_key");
        assert_eq!(
            ConfigPath::key("prices")
                .child("claude-opus-5-5")
                .child("input")
                .to_string(),
            "prices.claude-opus-5-5.input"
        );
        assert_eq!(ConfigPath::key("fields").item(2).to_string(), "fields[2]");
        let mixed = ConfigPath::key("x").child("a b").item(0).child("y");
        assert_eq!(mixed.to_string(), r#"x."a b"[0].y"#);
        assert_eq!(mixed.parent().unwrap().to_string(), r#"x."a b"[0]"#);
        assert_eq!(ConfigPath::key("x").parent(), None);
        assert_eq!(
            ConfigPath::key("q").child("a\"b\\c\n\t\u{1}\u{7f}").to_string(),
            r#"q."a\"b\\c\n\t\u0001\u007F""#
        );
        assert_eq!(ConfigPath::key("q").child("").to_string(), r#"q."""#);
        assert_eq!(ConfigPath::key("q").child("é").to_string(), "q.\"é\"");
    }

    #[test]
    fn settings_values_have_shapes_and_no_secrets() {
        let mut resolved = ResolvedConfig::default();
        resolved.set("fields", serde_json::json!(["tokens", 1, 1.5, true, {"a": null}]));
        assert_eq!(resolved.get("fields"), Some(r#"["tokens",1,1.5,true,{"a":null}]"#));
        let (_, shape) = resolved.shapes().next().unwrap();
        assert_eq!(
            *shape,
            Shape::List(vec![
                Shape::String("tokens".into()),
                Shape::Int,
                Shape::Float,
                Shape::Bool,
                Shape::Table(BTreeMap::from([("a".to_string(), Shape::Null)])),
            ])
        );
        // A setting's `{"env": "X"}` is a literal table, never a reference.
        resolved.set("t", serde_json::json!({"env": "X"}));
        assert_eq!(resolved.references().count(), 0);
        assert!(!resolved.is_secret("t"));
    }

    #[test]
    fn nested_locations_are_indexed() {
        let text = "[[hook]]\nname = \"fetch\"\nconfig.allow = [\"a\", \"b\"]\nconfig.headers.\"api.github.com\".Authorization = { env = \"GH\", prefix = \"Bearer \" }\n";
        let file = SourceFile::new("aw.toml", text);
        let doc = toml_edit::Document::parse(text).unwrap();
        let item = doc
            .as_item()
            .get("hook")
            .and_then(|hooks| hooks.get(0))
            .and_then(|hook| hook.get("config"))
            .unwrap();
        let locations = ConfigLocations::index(&file, item);
        let line_col = |location: Option<Location>| location.map(|location| (location.line, location.column));
        let auth = ConfigPath::key("headers")
            .child("api.github.com")
            .child("Authorization");
        assert_eq!(line_col(locations.key(&auth.child("prefix"))), Some((4, 63)));
        assert_eq!(line_col(locations.value(&auth)), Some((4, 49)));
        assert_eq!(
            line_col(locations.value(&ConfigPath::key("allow").item(1))),
            Some((3, 22))
        );
        // An unknown path falls back to its nearest ancestor.
        assert_eq!(
            line_col(locations.value(&ConfigPath::key("allow").item(1).child("x"))),
            Some((3, 22))
        );
        assert_eq!(locations.value(&ConfigPath::key("nope")), None);
    }
}
