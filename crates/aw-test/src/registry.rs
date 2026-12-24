//! A fake OCI distribution registry on loopback: components published as
//! Wasm OCI artifacts, `Range` requests, a bearer-token challenge, and
//! faults injected one request at a time.

// The fake fails the test that misuses it.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use aw_data::Digest;

use crate::loopback::{Request, read_request, serve};

/// A fault the registry injects into the next request it matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Answer the next request whose path contains `path` with `status`.
    Status {
        /// Part of the request path, such as `/blobs/` or `/manifests/`.
        path: String,
        /// The HTTP status.
        status: u16,
    },
    /// Send the headers and the first `bytes` bytes of the next blob, then
    /// close the connection.
    CutBlob {
        /// How many bytes to send.
        bytes: usize,
    },
    /// Send the next blob with its last byte changed.
    TamperBlob,
    /// Answer the next request whose path contains `path` with a
    /// `307 Temporary Redirect` to `location`.
    Redirect {
        /// Part of the request path, such as `/blobs/`.
        path: String,
        /// Where to send the client.
        location: String,
    },
}

/// What the registry requires before it serves anything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Access {
    /// Anything goes.
    Open,
    /// A bearer token from `/token`, which any client gets: how ghcr.io
    /// serves public packages.
    AnonymousToken,
    /// A bearer token from `/token`, given only for this user and secret.
    Private { username: String, secret: String },
}

#[derive(Default)]
struct State {
    manifests: BTreeMap<(String, String), Vec<u8>>,
    blobs: BTreeMap<Digest, Vec<u8>>,
    faults: VecDeque<Fault>,
    requests: Vec<Request>,
    unreachable: bool,
}

/// A loopback OCI registry.
pub struct FakeRegistry {
    address: String,
    access: Arc<Mutex<Access>>,
    realm: Arc<Mutex<Option<String>>>,
    state: Arc<Mutex<State>>,
}

/// The token the fake's token service hands out.
const TOKEN: &str = "fake-registry-token";

impl Default for FakeRegistry {
    fn default() -> Self {
        Self::start()
    }
}

impl FakeRegistry {
    /// Starts an empty registry that serves anyone.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let access = Arc::new(Mutex::new(Access::Open));
        let realm = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(State::default()));
        let handler = Handler {
            address: address.clone(),
            access: access.clone(),
            realm: realm.clone(),
            state: state.clone(),
        };
        serve(listener, move |stream| handler.handle(stream));
        Self {
            address,
            access,
            realm,
            state,
        }
    }

    /// Names `realm` as the token service in its challenges, instead of its
    /// own `/token`.
    pub fn with_realm(self, realm: &str) -> Self {
        *self.realm.lock().unwrap() = Some(realm.to_string());
        self
    }

    /// Requires a bearer token that the token service gives anyone.
    pub fn with_anonymous_token(self) -> Self {
        *self.access.lock().unwrap() = Access::AnonymousToken;
        self
    }

    /// Requires a bearer token that the token service gives only to
    /// `username` with `secret`.
    pub fn with_private_token(self, username: &str, secret: &str) -> Self {
        *self.access.lock().unwrap() = Access::Private {
            username: username.to_string(),
            secret: secret.to_string(),
        };
        self
    }

    /// `host:port`.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// `oci://<address>/<repository>:<tag>`.
    pub fn source(&self, repository: &str, tag: &str) -> String {
        format!("oci://{}/{repository}:{tag}", self.address)
    }

    /// Publishes `component` as a Wasm OCI artifact at `repository:tag`,
    /// replacing what the tag named. Returns the component's digest.
    pub fn publish(&self, repository: &str, tag: &str, component: &[u8]) -> Digest {
        self.publish_layer(repository, tag, component, "application/wasm")
    }

    /// Publishes an artifact whose one layer has `media_type`.
    pub fn publish_layer(&self, repository: &str, tag: &str, layer: &[u8], media_type: &str) -> Digest {
        let config = br#"{"architecture":"wasm","os":"wasip3"}"#.to_vec();
        let (config_digest, layer_digest) = (Digest::of(&config), Digest::of(layer));
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"mediaType": "application/vnd.wasm.config.v0+json", "digest": format!("{config_digest:?}"), "size": config.len()},
            "layers": [{"mediaType": media_type, "digest": format!("{layer_digest:?}"), "size": layer.len()}],
        });
        let manifest = serde_json::to_vec(&manifest).unwrap();
        let manifest_digest = Digest::of(&manifest);
        let mut state = self.state.lock().unwrap();
        state.blobs.insert(config_digest, config);
        state.blobs.insert(layer_digest, layer.to_vec());
        for reference in [tag.to_string(), format!("{manifest_digest:?}")] {
            state
                .manifests
                .insert((repository.to_string(), reference), manifest.clone());
        }
        layer_digest
    }

    /// The digest of the manifest `repository:tag` names.
    pub fn manifest_digest(&self, repository: &str, tag: &str) -> Digest {
        let state = self.state.lock().unwrap();
        Digest::of(&state.manifests[&(repository.to_string(), tag.to_string())])
    }

    /// Removes the blob with `digest`, as a registry does when a package
    /// version is deleted.
    pub fn delete_blob(&self, digest: &Digest) {
        self.state.lock().unwrap().blobs.remove(digest);
    }

    /// Injects `fault` into the next request it matches.
    pub fn fault(&self, fault: Fault) {
        self.state.lock().unwrap().faults.push_back(fault);
    }

    /// Closes every connection from now on without an answer, as a network
    /// that blocks the registry does. Requests are still recorded.
    pub fn block(&self) {
        self.state.lock().unwrap().unreachable = true;
    }

    /// Every request served so far, token requests included.
    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }

    /// The paths of every request so far, `?` queries dropped, for asserting
    /// what aw asked for.
    pub fn paths(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .map(|request| request.path.split('?').next().unwrap_or_default().to_string())
            .collect()
    }
}

struct Handler {
    address: String,
    access: Arc<Mutex<Access>>,
    realm: Arc<Mutex<Option<String>>>,
    state: Arc<Mutex<State>>,
}

impl Handler {
    fn handle(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let Some(request) = read_request(&mut reader) else {
            return;
        };
        {
            let mut state = self.state.lock().unwrap();
            state.requests.push(request.clone());
            if state.unreachable {
                return;
            }
        }
        let mut stream = stream;
        let _ = self.answer(&request, &mut stream);
    }

    fn answer(&self, request: &Request, stream: &mut TcpStream) -> std::io::Result<()> {
        let path = request.path.split('?').next().unwrap_or_default().to_string();
        let fault = {
            let mut state = self.state.lock().unwrap();
            let index = state.faults.iter().position(|fault| match fault {
                Fault::Status { path: part, .. } | Fault::Redirect { path: part, .. } => path.contains(part.as_str()),
                Fault::CutBlob { .. } | Fault::TamperBlob => path.contains("/blobs/"),
            });
            index.and_then(|index| state.faults.remove(index))
        };
        if let Some(Fault::Status { status, .. }) = fault {
            return respond(stream, status, &[], b"{}");
        }
        if let Some(Fault::Redirect { location, .. }) = &fault {
            return respond(stream, 307, &[("location", location)], b"");
        }
        if path == "/token" {
            return self.token(request, stream);
        }
        if !self.authorised(request) {
            let realm = self
                .realm
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| format!("http://{}/token", self.address));
            let challenge = format!(
                "Bearer realm=\"{realm}\",service=\"fake-registry\",scope=\"repository:{}:pull\"",
                repository(&path)
            );
            return respond(stream, 401, &[("www-authenticate", &challenge)], b"{}");
        }
        let Some(rest) = path.strip_prefix("/v2/") else {
            return respond(stream, 404, &[], b"{}");
        };
        if let Some((repository, reference)) = rest.split_once("/manifests/") {
            let manifest = self
                .state
                .lock()
                .unwrap()
                .manifests
                .get(&(repository.to_string(), reference.to_string()))
                .cloned();
            return match manifest {
                Some(manifest) => respond(
                    stream,
                    200,
                    &[("content-type", "application/vnd.oci.image.manifest.v1+json")],
                    &manifest,
                ),
                None => respond(stream, 404, &[], br#"{"errors":[{"code":"MANIFEST_UNKNOWN"}]}"#),
            };
        }
        if let Some((_, digest)) = rest.split_once("/blobs/") {
            let blob = digest
                .parse()
                .ok()
                .and_then(|digest: Digest| self.state.lock().unwrap().blobs.get(&digest).cloned());
            let Some(mut blob) = blob else {
                return respond(stream, 404, &[], br#"{"errors":[{"code":"BLOB_UNKNOWN"}]}"#);
            };
            if fault == Some(Fault::TamperBlob)
                && let Some(last) = blob.last_mut()
            {
                *last ^= 0xff;
            }
            let start = request
                .header("range")
                .and_then(|range| range.strip_prefix("bytes="))
                .and_then(|range| range.strip_suffix('-'))
                .and_then(|start| start.parse::<usize>().ok());
            let (status, body, extra) = match start {
                Some(start) if start < blob.len() => (
                    206,
                    &blob[start..],
                    Some(format!("bytes {start}-{}/{}", blob.len() - 1, blob.len())),
                ),
                Some(_) => return respond(stream, 416, &[], b""),
                None => (200, &blob[..], None),
            };
            let range_header = extra.as_deref().map(|range| ("content-range", range));
            let headers: Vec<_> = range_header.into_iter().collect();
            return match fault {
                Some(Fault::CutBlob { bytes }) => cut(stream, status, &headers, body, bytes),
                _ => respond(stream, status, &headers, body),
            };
        }
        respond(stream, 404, &[], b"{}")
    }

    fn authorised(&self, request: &Request) -> bool {
        match *self.access.lock().unwrap() {
            Access::Open => true,
            Access::AnonymousToken | Access::Private { .. } => {
                request.header("authorization") == Some(&format!("Bearer {TOKEN}"))
            }
        }
    }

    fn token(&self, request: &Request, stream: &mut TcpStream) -> std::io::Result<()> {
        let allowed = match &*self.access.lock().unwrap() {
            Access::Open | Access::AnonymousToken => true,
            Access::Private { username, secret } => {
                request.header("authorization") == Some(&format!("Basic {}", base64(&format!("{username}:{secret}"))))
            }
        };
        if allowed {
            respond(stream, 200, &[], format!(r#"{{"token":"{TOKEN}"}}"#).as_bytes())
        } else {
            respond(stream, 401, &[], br#"{"errors":[{"code":"UNAUTHORIZED"}]}"#)
        }
    }
}

/// The repository of a `/v2/<repository>/{manifests,blobs}/…` path.
fn repository(path: &str) -> &str {
    let rest = path.strip_prefix("/v2/").unwrap_or(path);
    rest.split_once("/manifests/")
        .or_else(|| rest.split_once("/blobs/"))
        .map_or(rest, |(repository, _)| repository)
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, &str)], body: &[u8]) -> std::io::Result<()> {
    head(stream, status, headers, body.len())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Sends the head promising all of `body` and the first `bytes` of it, then
/// closes the connection.
fn cut(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(&str, &str)],
    body: &[u8],
    bytes: usize,
) -> std::io::Result<()> {
    head(stream, status, headers, body.len())?;
    stream.write_all(&body[..bytes.min(body.len())])?;
    stream.flush()?;
    stream.shutdown(std::net::Shutdown::Both)
}

fn head(stream: &mut TcpStream, status: u16, headers: &[(&str, &str)], length: usize) -> std::io::Result<()> {
    let extra: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    write!(
        stream,
        "HTTP/1.1 {status} Fake\r\ncontent-length: {length}\r\n{extra}connection: close\r\n\r\n"
    )
}

/// Standard base64, for checking a Basic authorization header.
fn base64(text: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = text.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64("aw:secret"), "YXc6c2VjcmV0");
        assert_eq!(base64("a"), "YQ==");
        assert_eq!(base64("ab"), "YWI=");
    }
}
