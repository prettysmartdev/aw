//! OCI references: where a component is published, as `oci://…` or the
//! `aw:<name>@<version>` shorthand for aw's own components.

use std::fmt;

use crate::digest::Digest;
use crate::env::ProcessEnv;

/// The registry aw's own components are published to.
pub const AW_REGISTRY: &str = "ghcr.io";

/// The namespace in [`AW_REGISTRY`] that `aw:<name>@<version>` refers to.
pub const AW_NAMESPACE: &str = "prettysmartdev";

/// A component in an OCI registry: `registry/repository:tag` or
/// `registry/repository@sha256:…`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OciReference {
    /// The registry's `host` or `host:port`, lowercase.
    pub registry: String,
    /// The repository path, such as `prettysmartdev/aw-tools-fs`.
    pub repository: String,
    /// The tag or manifest digest.
    pub reference: Reference,
}

/// What an [`OciReference`] names in its repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Reference {
    /// A tag, which can move.
    Tag(String),
    /// A manifest digest, which cannot.
    Digest(Digest),
}

/// A source that is not a valid OCI reference, with what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidReference(pub String);

impl OciReference {
    /// Parses `oci://<registry>/<repository>:<tag>`,
    /// `oci://<registry>/<repository>@sha256:<hex>` or `aw:<name>@<version>`.
    pub fn parse(source: &str) -> Result<Self, InvalidReference> {
        if let Some(rest) = source.strip_prefix("aw:") {
            let (name, version) = rest.split_once('@').ok_or_else(|| {
                InvalidReference(format!(
                    "`{source}` needs a version, as in `aw:{rest}@{}`",
                    crate::defaults::release_series()
                ))
            })?;
            return Self::aw(name, version);
        }
        let rest = source.strip_prefix("oci://").ok_or_else(|| {
            InvalidReference(format!(
                "`{source}` is not a component reference: use `aw:<name>@<version>` or `oci://<registry>/<repository>:<tag>`"
            ))
        })?;
        let (registry, path) = rest
            .split_once('/')
            .ok_or_else(|| InvalidReference(format!("`{source}` needs a repository after the registry")))?;
        let (repository, reference) = if let Some((repository, digest)) = path.split_once('@') {
            let digest = digest
                .parse()
                .map_err(|_| InvalidReference(format!("`{digest}` in `{source}` is not a sha256 digest")))?;
            (repository, Reference::Digest(digest))
        } else {
            let (repository, tag) = path
                .rsplit_once(':')
                .ok_or_else(|| InvalidReference(format!("`{source}` needs a tag or digest, as in `{source}:0.1.0`")))?;
            (repository, Reference::Tag(tag.to_string()))
        };
        Self::new(registry, repository, reference)
            .map_err(|message| InvalidReference(format!("{message} in `{source}`")))
    }

    /// Whether `text` is written as a registry reference, `aw:…` or
    /// `oci://…`, rather than as a file path.
    pub fn is_written_as_reference(text: &str) -> bool {
        text.starts_with("aw:") || text.starts_with("oci://")
    }

    /// aw's own component `name` at `version`:
    /// `ghcr.io/prettysmartdev/aw-<name>:<version>`.
    pub fn aw(name: &str, version: &str) -> Result<Self, InvalidReference> {
        Self::new(
            AW_REGISTRY,
            &format!("{AW_NAMESPACE}/aw-{name}"),
            Reference::Tag(version.to_string()),
        )
        .map_err(|message| InvalidReference(format!("{message} in `aw:{name}@{version}`")))
    }

    fn new(registry: &str, repository: &str, reference: Reference) -> Result<Self, String> {
        if !valid_registry(registry) {
            return Err(format!("`{registry}` is not a registry host"));
        }
        if !valid_repository(repository) {
            return Err(format!(
                "`{repository}` is not a repository: use lowercase letters, digits, `.`, `_`, `-` and `/`"
            ));
        }
        if let Reference::Tag(tag) = &reference
            && !valid_tag(tag)
        {
            return Err(format!("`{tag}` is not a tag"));
        }
        Ok(Self {
            registry: registry.to_ascii_lowercase(),
            repository: repository.to_string(),
            reference,
        })
    }

    /// Whether the registry is on this machine, where aw talks plain HTTP to
    /// it, as to a test or development registry.
    pub fn is_loopback(&self) -> bool {
        let host = self
            .registry
            .rsplit_once(':')
            .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
            .map_or(self.registry.as_str(), |(host, _)| host);
        matches!(host, "localhost" | "127.0.0.1" | "[::1]")
    }
}

impl fmt::Display for OciReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.registry, self.repository)?;
        match &self.reference {
            Reference::Tag(tag) => write!(f, ":{tag}"),
            Reference::Digest(digest) => write!(f, "@{digest:?}"),
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reference::Tag(tag) => f.write_str(tag),
            Reference::Digest(digest) => write!(f, "{digest:?}"),
        }
    }
}

/// The variable holding registry credentials: `<registry>=<token>` or
/// `<registry>=<user>:<token>`, several separated by commas.
pub const REGISTRY_AUTH_VAR: &str = crate::vars::AW_REGISTRY_AUTH;

/// Credentials for the registries named in [`REGISTRY_AUTH_VAR`]. Each is
/// sent only to its own registry and the token service it names.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RegistryAuth {
    credentials: Vec<(String, Credential)>,
}

/// A user name and token for one registry.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    /// The user name; registries that only check the token ignore it.
    pub username: String,
    /// The token or password.
    pub secret: String,
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.credentials.iter().map(|(registry, _)| registry))
            .finish()
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Credential({}, [redacted])", self.username)
    }
}

impl RegistryAuth {
    /// Reads [`REGISTRY_AUTH_VAR`]; none when it is not set.
    pub fn from_env(env: &ProcessEnv) -> Result<Self, InvalidReference> {
        let Some(value) = env.var(REGISTRY_AUTH_VAR) else {
            return Ok(Self::default());
        };
        let credentials = value
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                let (registry, secret) = entry
                    .split_once('=')
                    .filter(|(registry, secret)| valid_registry(registry) && !secret.is_empty())
                    .ok_or_else(|| {
                        InvalidReference(format!(
                            "{REGISTRY_AUTH_VAR} must look like `ghcr.io=<token>`, with entries separated by commas"
                        ))
                    })?;
                let (username, secret) = secret.split_once(':').unwrap_or(("aw", secret));
                Ok((
                    registry.to_ascii_lowercase(),
                    Credential {
                        username: username.to_string(),
                        secret: secret.to_string(),
                    },
                ))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { credentials })
    }

    /// The credential for `registry`, if any.
    pub fn get(&self, registry: &str) -> Option<&Credential> {
        self.credentials
            .iter()
            .find(|(name, _)| name == registry)
            .map(|(_, credential)| credential)
    }
}

/// `host` or `host:port`, with an IPv6 address in brackets.
fn valid_registry(registry: &str) -> bool {
    let (host, port) = match registry.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(':') && !port.contains(']') => (host, Some(port)),
        _ => (registry, None),
    };
    let host_ok = if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        !inner.is_empty() && inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
    } else {
        !host.is_empty()
            && host
                .split('.')
                .all(|label| !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    };
    host_ok && port.is_none_or(|port| port.parse::<u16>().is_ok())
}

/// Path components of lowercase letters and digits, joined by `.`, `_`,
/// `__` or `-` runs, as the OCI distribution spec allows.
fn valid_repository(repository: &str) -> bool {
    repository.split('/').all(|part| {
        let alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        let starts_and_ends = part.chars().next().is_some_and(alnum) && part.chars().last().is_some_and(alnum);
        starts_and_ends && part.chars().all(|c| alnum(c) || matches!(c, '.' | '_' | '-'))
    })
}

/// 1 to 128 letters, digits, `_`, `.` and `-`, not starting with `.` or `-`.
fn valid_tag(tag: &str) -> bool {
    tag.len() <= 128
        && tag
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn parse(source: &str) -> OciReference {
        OciReference::parse(source).unwrap_or_else(|InvalidReference(message)| panic!("{message}"))
    }

    #[test]
    fn the_shorthand_names_aw_components_on_ghcr() {
        let reference = parse("aw:model-anthropic@0.2");
        assert_eq!(reference.registry, "ghcr.io");
        assert_eq!(reference.repository, "prettysmartdev/aw-model-anthropic");
        assert_eq!(reference.reference, Reference::Tag("0.2".into()));
        assert_eq!(reference.to_string(), "ghcr.io/prettysmartdev/aw-model-anthropic:0.2");
        assert!(!reference.is_loopback());
    }

    #[test]
    fn oci_references_take_a_tag_or_a_digest() {
        let tagged = parse("oci://localhost:5000/team/hooks/gate:1.2.0-rc.1");
        assert_eq!(tagged.registry, "localhost:5000");
        assert_eq!(tagged.repository, "team/hooks/gate");
        assert_eq!(tagged.reference, Reference::Tag("1.2.0-rc.1".into()));
        assert!(tagged.is_loopback());

        let pinned = parse(&format!("oci://Registry.Example.com/a/b@sha256:{HEX}"));
        assert_eq!(pinned.registry, "registry.example.com");
        assert_eq!(pinned.reference, Reference::Digest(HEX.parse().unwrap()));
        assert_eq!(pinned.to_string(), format!("registry.example.com/a/b@sha256:{HEX}"));
        assert!(parse("oci://[::1]:5000/a:1").is_loopback());
        assert!(parse("oci://127.0.0.1/a:1").is_loopback());
    }

    #[test]
    fn credentials_are_scoped_to_their_registry_and_redacted() {
        let env = ProcessEnv::new("/").with_var(REGISTRY_AUTH_VAR, "ghcr.io=ghp_x, localhost:5000=me:pass");
        let auth = RegistryAuth::from_env(&env).unwrap();
        let ghcr = auth.get("ghcr.io").unwrap();
        assert_eq!((ghcr.username.as_str(), ghcr.secret.as_str()), ("aw", "ghp_x"));
        assert_eq!(auth.get("localhost:5000").unwrap().username, "me");
        assert!(auth.get("example.com").is_none());
        assert!(!format!("{auth:?}{ghcr:?}").contains("ghp_x"));
        assert_eq!(
            RegistryAuth::from_env(&ProcessEnv::new("/")).unwrap(),
            RegistryAuth::default()
        );
        for bad in ["ghp_x", "ghcr.io=", "bad host=x"] {
            let env = ProcessEnv::new("/").with_var(REGISTRY_AUTH_VAR, bad);
            assert!(RegistryAuth::from_env(&env).is_err(), "{bad}");
        }
    }

    #[test]
    fn malformed_references_say_what_is_wrong() {
        for (source, phrase) in [
            ("hooks/gate.wasm", "is not a component reference"),
            ("aw:tools-fs", "needs a version"),
            ("aw:Tools@0.1", "is not a repository"),
            ("aw:tools-fs@-1", "is not a tag"),
            ("oci://ghcr.io", "needs a repository"),
            ("oci://ghcr.io/a/b", "needs a tag or digest"),
            ("oci://ghcr.io/a/b@sha256:abc", "is not a sha256 digest"),
            ("oci://ghcr.io/A/b:1", "is not a repository"),
            ("oci://ghcr.io/a//b:1", "is not a repository"),
            ("oci://bad host/a:1", "is not a registry host"),
            ("oci://host:99999/a:1", "is not a registry host"),
        ] {
            let Err(InvalidReference(message)) = OciReference::parse(source) else {
                panic!("{source} parsed");
            };
            assert!(message.contains(phrase), "{source}: {message}");
        }
    }
}
