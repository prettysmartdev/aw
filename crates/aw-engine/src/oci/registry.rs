//! The OCI distribution protocol, as much of it as pulling one component
//! needs: a manifest, a blob, and the bearer-token challenge in front of
//! both.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use aw_data::{Credential, Digest, OciReference, Reference, RegistryAuth};
use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_RANGE, RANGE, WWW_AUTHENTICATE};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;

use super::Attempt;
use crate::error::FetchFailure;
use crate::net::tls_config;

/// The manifest formats a component artifact may use.
const MANIFEST_TYPES: &str =
    "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

/// The layer types of a Wasm OCI artifact: the CNCF layout's, and the one
/// older tools wrote.
const LAYER_TYPES: [&str; 2] = ["application/wasm", "application/vnd.wasm.content.layer.v1+wasm"];

/// The largest manifest aw reads.
const MAX_MANIFEST_BYTES: usize = 1 << 20;

/// How long to wait for a connection, and for the next bytes of a response.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The component layer a manifest names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layer {
    /// The digest of the component's bytes.
    pub(crate) digest: Digest,
    /// Its size in bytes.
    pub(crate) size: u64,
}

/// A blob response, ready to stream.
pub(crate) struct Blob {
    pub(crate) response: Response,
    /// Whether the body continues the bytes already downloaded, rather than
    /// starting over.
    pub(crate) resumed: bool,
    /// The blob's whole size, when the response says.
    pub(crate) size: Option<u64>,
}

/// How a repository is authorised: a bearer token from its token service,
/// or the credential itself.
#[derive(Clone)]
enum Authorization {
    Bearer(String),
    Basic,
}

/// Pulls from registries over HTTPS, or plain HTTP on loopback.
pub(crate) struct Registry {
    client: Client,
    auth: RegistryAuth,
    /// What each `registry/repository` is authorised with so far.
    authorizations: Mutex<HashMap<String, Authorization>>,
}

impl Registry {
    /// A client sending `auth`'s credentials to their registries only.
    pub(crate) fn new(auth: RegistryAuth) -> Result<Self, ClientError> {
        let mut tls = tls_config(roots()?);
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        let client = Client::builder()
            .tls_backend_preconfigured(tls)
            .user_agent(concat!("aw/", env!("CARGO_PKG_VERSION")))
            .redirect(redirect_policy())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            auth,
            authorizations: Mutex::new(HashMap::new()),
        })
    }

    /// The component layer of `reference`'s manifest.
    pub(crate) async fn resolve(&self, reference: &OciReference) -> Result<Layer, Attempt> {
        let url = endpoint(reference, &format!("manifests/{}", reference.reference))?;
        let mut response = self.get(reference, url, Some(MANIFEST_TYPES), 0).await?;
        let pinned = matches!(reference.reference, Reference::Digest(_));
        check_status(&response, pinned, self.authenticates(reference))?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_MANIFEST_BYTES {
                return Err(not_a_component("its manifest is larger than 1 MiB"));
            }
        }
        if let Reference::Digest(expected) = &reference.reference {
            let actual = Digest::of(&body);
            if actual != *expected {
                return Err(Attempt::Fatal(FetchFailure::Tampered {
                    expected: *expected,
                    actual,
                }));
            }
        }
        component_layer(&body)
    }

    /// Starts downloading blob `digest` of `reference`'s repository from
    /// byte `offset`.
    pub(crate) async fn blob(&self, reference: &OciReference, digest: &Digest, offset: u64) -> Result<Blob, Attempt> {
        let url = endpoint(reference, &format!("blobs/{digest:?}"))?;
        let response = self.get(reference, url, None, offset).await?;
        check_status(&response, true, self.authenticates(reference))?;
        let resumed = response.status() == StatusCode::PARTIAL_CONTENT;
        let header = |name| response.headers().get(name).and_then(|value| value.to_str().ok());
        let size = if resumed {
            header(CONTENT_RANGE).and_then(|range| range.rsplit_once('/')?.1.parse().ok())
        } else {
            header(CONTENT_LENGTH).and_then(|length| length.parse().ok())
        };
        Ok(Blob {
            response,
            resumed,
            size,
        })
    }

    /// Whether aw has a credential for `reference`'s registry.
    fn authenticates(&self, reference: &OciReference) -> bool {
        self.auth.get(&reference.registry).is_some()
    }

    /// GETs `url`, answering an authentication challenge once.
    async fn get(
        &self,
        reference: &OciReference,
        url: Url,
        accept: Option<&str>,
        offset: u64,
    ) -> Result<Response, Attempt> {
        let scope = format!("{}/{}", reference.registry, reference.repository);
        let credential = self.auth.get(&reference.registry);
        let mut challenged = false;
        loop {
            let mut request = self.client.get(url.clone());
            if let Some(accept) = accept {
                request = request.header(ACCEPT, accept);
            }
            if offset > 0 {
                request = request.header(RANGE, format!("bytes={offset}-"));
            }
            let authorization = self
                .authorizations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&scope)
                .cloned();
            request = match (authorization, credential) {
                (Some(Authorization::Bearer(token)), _) => request.bearer_auth(token),
                (Some(Authorization::Basic), Some(credential)) => {
                    request.basic_auth(&credential.username, Some(&credential.secret))
                }
                _ => request,
            };
            let response = request.send().await.map_err(unreachable)?;
            if response.status() != StatusCode::UNAUTHORIZED || challenged {
                return Ok(response);
            }
            challenged = true;
            let challenge = response
                .headers()
                .get(WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok())
                .and_then(Challenge::parse);
            let authorization = match challenge {
                Some(Challenge::Bearer { realm, service, scope }) => {
                    let scope = scope.unwrap_or_else(|| format!("repository:{}:pull", reference.repository));
                    let token = self
                        .token(credential, &realm, service.as_deref(), &scope, reference.is_loopback())
                        .await?;
                    Authorization::Bearer(token)
                }
                Some(Challenge::Basic) if credential.is_some() => Authorization::Basic,
                _ => return Ok(response),
            };
            self.authorizations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(scope.clone(), authorization);
        }
    }

    /// A pull token from the token service at `realm`, which the registry
    /// named in its challenge.
    async fn token(
        &self,
        credential: Option<&Credential>,
        realm: &str,
        service: Option<&str>,
        scope: &str,
        local: bool,
    ) -> Result<String, Attempt> {
        let denied = || {
            Attempt::Fatal(FetchFailure::Denied {
                authenticated: credential.is_some(),
            })
        };
        let mut url = Url::parse(realm).map_err(|_| denied())?;
        if !secure(&url, local) {
            return Err(denied());
        }
        url.query_pairs_mut().append_pair("scope", scope);
        if let Some(service) = service {
            url.query_pairs_mut().append_pair("service", service);
        }
        let mut request = self.client.get(url);
        if let Some(credential) = credential {
            request = request.basic_auth(&credential.username, Some(&credential.secret));
        }
        let response = request.send().await.map_err(unreachable)?;
        match response.status() {
            status if status.is_success() => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(denied()),
            status => return Err(status_failure(status)),
        }
        #[derive(Deserialize)]
        struct Token {
            token: Option<String>,
            access_token: Option<String>,
        }
        // A token is small; a service that streams without end is not one.
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            if body.len() + chunk.len() > MAX_TOKEN_BYTES {
                return Err(denied());
            }
            body.extend_from_slice(&chunk);
        }
        let body: Token = serde_json::from_slice(&body).map_err(|_| denied())?;
        body.token.or(body.access_token).ok_or_else(denied)
    }
}

/// Why there is no client to pull with.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ClientError {
    /// The system has root certificates and none can be used.
    #[error("none of the system's root certificates is valid")]
    Roots,
    /// The HTTP client could not be built.
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

/// The roots a registry is verified against: Mozilla's, built in, and the
/// system's, so a registry behind a company's own authority works. System
/// roots that cannot be read or parsed are skipped, unless all are invalid.
fn roots() -> Result<rustls::RootCertStore, ClientError> {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    let native = rustls_native_certs::load_native_certs();
    let (valid, invalid) = roots.add_parsable_certificates(native.certs);
    if valid == 0 && invalid > 0 {
        return Err(ClientError::Roots);
    }
    Ok(roots)
}

/// How many redirects one request follows, as reqwest's default policy does.
const MAX_REDIRECTS: usize = 10;

/// The most bytes read of a token service's answer.
const MAX_TOKEN_BYTES: usize = 1 << 20;

/// Whether aw may send a request, and credentials, to `url`: over HTTPS,
/// or over plain HTTP to the loopback interface, and that only when the
/// registry asked for is itself on loopback (`local`). A registry on the
/// network may not send aw, or a credential, to a service on this machine.
fn secure(url: &Url, local: bool) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => local && loopback(url),
        _ => false,
    }
}

/// Whether `url` names the loopback interface.
fn loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let ip = host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost") || ip.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    })
}

/// Follows redirects to secure URLs only (see [`secure`]): a registry or
/// the blob store it sends aw to cannot move a download to plain HTTP on
/// the network.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if secure(attempt.url(), attempt.previous().first().is_some_and(loopback)) {
            attempt.follow()
        } else {
            let refused = format!("refused a redirect to {}, which is not HTTPS", attempt.url());
            attempt.error(refused)
        }
    })
}

/// `https://<registry>/v2/<repository>/<path>`, or `http://` on loopback.
fn endpoint(reference: &OciReference, path: &str) -> Result<Url, Attempt> {
    let scheme = if reference.is_loopback() { "http" } else { "https" };
    Url::parse(&format!(
        "{scheme}://{}/v2/{}/{path}",
        reference.registry, reference.repository
    ))
    .map_err(|error| {
        Attempt::Fatal(FetchFailure::Unreachable {
            cause: error.to_string(),
        })
    })
}

/// Maps an unsuccessful status to an attempt failure. A missing manifest or
/// blob is `pinned` when it was asked for by digest.
fn check_status(response: &Response, pinned: bool, authenticated: bool) -> Result<(), Attempt> {
    match response.status() {
        status if status.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Attempt::Fatal(FetchFailure::Denied { authenticated })),
        StatusCode::NOT_FOUND => Err(Attempt::Fatal(FetchFailure::NotFound { pinned })),
        status => Err(status_failure(status)),
    }
}

/// Rate limits and server errors are retried; other statuses are final.
fn status_failure(status: StatusCode) -> Attempt {
    let failure = FetchFailure::Status {
        status: status.as_u16(),
    };
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Attempt::Retry(failure)
    } else {
        Attempt::Fatal(failure)
    }
}

/// A network failure, which may pass; a refused redirect will not.
pub(crate) fn unreachable(error: reqwest::Error) -> Attempt {
    let mut cause = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(inner) = source {
        cause.push_str(": ");
        cause.push_str(&inner.to_string());
        source = inner.source();
    }
    let failure = FetchFailure::Unreachable { cause };
    if error.is_redirect() {
        Attempt::Fatal(failure)
    } else {
        Attempt::Retry(failure)
    }
}

fn not_a_component(detail: &str) -> Attempt {
    Attempt::Fatal(FetchFailure::NotAComponent {
        detail: detail.to_string(),
    })
}

/// The one Wasm layer of a manifest.
fn component_layer(body: &[u8]) -> Result<Layer, Attempt> {
    #[derive(Deserialize)]
    struct Manifest {
        layers: Option<Vec<Descriptor>>,
    }
    #[derive(Deserialize)]
    struct Descriptor {
        #[serde(rename = "mediaType")]
        media_type: String,
        digest: String,
        size: u64,
    }
    let manifest: Manifest =
        serde_json::from_slice(body).map_err(|_| not_a_component("its manifest is not an OCI image manifest"))?;
    let Some(layers) = manifest.layers else {
        return Err(not_a_component("it is an image index, not a single component"));
    };
    let [layer] = layers.as_slice() else {
        return Err(not_a_component(&format!(
            "it has {} layers, and a component artifact has one",
            layers.len()
        )));
    };
    if !LAYER_TYPES.contains(&layer.media_type.as_str()) {
        return Err(not_a_component(&format!(
            "its layer is `{}`, not `application/wasm`",
            layer.media_type
        )));
    }
    let digest = layer
        .digest
        .parse()
        .map_err(|_| not_a_component("its layer digest is not a sha256 digest"))?;
    Ok(Layer {
        digest,
        size: layer.size,
    })
}

/// A `WWW-Authenticate` challenge.
#[derive(Debug, PartialEq, Eq)]
enum Challenge {
    /// Get a token from `realm`.
    Bearer {
        realm: String,
        service: Option<String>,
        scope: Option<String>,
    },
    /// Send the credential itself.
    Basic,
}

impl Challenge {
    /// Parses `Bearer realm="…",service="…",scope="…"` or `Basic realm="…"`.
    fn parse(header: &str) -> Option<Self> {
        let (scheme, params) = header.trim().split_once(' ').unwrap_or((header.trim(), ""));
        if scheme.eq_ignore_ascii_case("basic") {
            return Some(Challenge::Basic);
        }
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let params = parse_params(params);
        let param = |name: &str| {
            params
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        Some(Challenge::Bearer {
            realm: param("realm")?,
            service: param("service"),
            scope: param("scope"),
        })
    }
}

/// `key="value"` pairs separated by commas; commas inside quotes belong to
/// the value.
fn parse_params(text: &str) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let mut rest = text.trim();
    while let Some((key, after)) = rest.split_once('=') {
        let key = key.trim().trim_start_matches(',').trim().to_string();
        let after = after.trim_start();
        let (value, remainder) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.split_once('"') {
                Some((value, remainder)) => (value, remainder),
                None => (quoted, ""),
            },
            None => after.split_once(',').unwrap_or((after, "")),
        };
        params.push((key, value.to_string()));
        rest = remainder.trim_start().trim_start_matches(',');
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_goes_to_loopback_only() {
        let remote = |url: &str| secure(&Url::parse(url).unwrap(), false);
        let secure = |url: &str| secure(&Url::parse(url).unwrap(), true);
        for allowed in [
            "https://ghcr.io/token",
            "https://203.0.113.9/token",
            "http://localhost:5000/token",
            "http://LOCALHOST/token",
            "http://127.0.0.1:5000/token",
            "http://127.1.2.3/token",
            "http://[::1]:5000/token",
        ] {
            assert!(secure(allowed), "{allowed}");
        }
        for refused in [
            "http://ghcr.io/token",
            "http://localhost.example.com/token",
            "http://10.0.0.1/token",
            "http://[::2]/token",
            "ftp://localhost/token",
            "file:///etc/passwd",
        ] {
            assert!(!secure(refused), "{refused}");
        }
        // A registry on the network cannot name a service on this machine.
        assert!(remote("https://ghcr.io/token"));
        for refused in [
            "http://localhost:5000/token",
            "http://127.0.0.1:5000/token",
            "http://[::1]/x",
        ] {
            assert!(!remote(refused), "{refused}");
        }
    }

    #[test]
    fn challenges_parse() {
        assert_eq!(
            Challenge::parse(
                r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:a/b:pull,push""#
            ),
            Some(Challenge::Bearer {
                realm: "https://ghcr.io/token".into(),
                service: Some("ghcr.io".into()),
                scope: Some("repository:a/b:pull,push".into()),
            })
        );
        assert_eq!(
            Challenge::parse(r#"bearer realm=https://x/token"#),
            Some(Challenge::Bearer {
                realm: "https://x/token".into(),
                service: None,
                scope: None,
            })
        );
        assert_eq!(Challenge::parse(r#"Basic realm="registry""#), Some(Challenge::Basic));
        assert_eq!(Challenge::parse("Negotiate"), None);
        assert_eq!(Challenge::parse("Bearer service=\"x\""), None);
    }

    fn manifest(layers: &str) -> Vec<u8> {
        format!(r#"{{"schemaVersion":2,"config":{{"mediaType":"application/vnd.wasm.config.v0+json","digest":"sha256:{0}","size":2}},"layers":[{layers}]}}"#, "0".repeat(64)).into_bytes()
    }

    #[test]
    fn a_component_artifact_has_one_wasm_layer() {
        let digest = Digest::of(b"x");
        let layer = format!(r#"{{"mediaType":"application/wasm","digest":"sha256:{digest}","size":1}}"#);
        assert_eq!(component_layer(&manifest(&layer)).unwrap(), Layer { digest, size: 1 });
        for (body, phrase) in [
            (manifest(""), "0 layers"),
            (manifest(&format!("{layer},{layer}")), "2 layers"),
            (
                manifest(&layer.replace("application/wasm", "application/vnd.oci.image.layer.v1.tar")),
                "its layer is",
            ),
            (br#"{"manifests":[]}"#.to_vec(), "image index"),
            (b"nonsense".to_vec(), "not an OCI image manifest"),
        ] {
            let Err(Attempt::Fatal(FetchFailure::NotAComponent { detail })) = component_layer(&body) else {
                panic!("{phrase}");
            };
            assert!(detail.contains(phrase), "{detail}");
        }
    }
}
