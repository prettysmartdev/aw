//! Outgoing HTTP from hooks: the address policy and a connector that
//! connects to the addresses it checked.
//!
//! A grant names a host, but the host resolves the name: only it can see
//! that `docs.example.com` points at `127.0.0.1` or at the cloud metadata
//! service. So the host resolves each request's host once, refuses
//! addresses that are not public unless the grant names the host exactly,
//! and connects to an address it checked, never resolving again, so a
//! second answer (DNS rebinding) cannot swap the address after the check.
//!
//! The connection itself follows `wasmtime_wasi_http::default_send_request`
//! (Apache-2.0 WITH LLVM-exception, the Bytecode Alliance), with the TCP
//! connect replaced.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use http::uri::Scheme;
use http_body_util::BodyExt;
use tokio::net::TcpStream;
use wasmtime_wasi_http::io::TokioIo;
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody};

/// Resolves host names. The engine uses the system resolver; tests use a
/// stub.
pub(crate) trait Resolve: Send + Sync {
    /// The addresses of `host` at `port`.
    fn resolve(&self, host: &str, port: u16) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>;
}

/// The system resolver.
pub(crate) struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, host: &str, port: u16) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> {
        let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
        Box::pin(async move { Ok(tokio::net::lookup_host((host.as_str(), port)).await?.collect()) })
    }
}

/// Why `ip` is not a public address, if it is not.
pub(crate) fn non_public(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(ip) => non_public_v4(ip),
        IpAddr::V6(ip) => non_public_v6(ip),
    }
}

fn non_public_v4(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, ..] = ip.octets();
    if ip.is_loopback() {
        Some("a loopback address")
    } else if a == 0 {
        Some("an unspecified address")
    } else if ip.is_private() {
        Some("a private address")
    } else if a == 100 && (64..128).contains(&b) {
        Some("a shared (carrier-grade NAT) address")
    } else if ip.is_link_local() {
        Some("a link-local address, where cloud metadata services live")
    } else if ip.is_multicast() {
        Some("a multicast address")
    } else if ip.is_broadcast() {
        Some("the broadcast address")
    } else if a == 192 && b == 0 && ip.octets()[2] == 0 {
        Some("a protocol-assignment (192.0.0.0/24) address")
    } else if a == 198 && (18..20).contains(&b) {
        Some("a benchmarking (198.18.0.0/15) address")
    } else if a >= 240 {
        Some("a reserved address")
    } else {
        None
    }
}

fn non_public_v6(ip: Ipv6Addr) -> Option<&'static str> {
    let segments = ip.segments();
    if ip.is_loopback() {
        return Some("a loopback address");
    }
    if ip.is_unspecified() {
        return Some("an unspecified address");
    }
    let embedded = |high: u16, low: u16| Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
    // IPv4-mapped (::ffff:a.b.c.d) and IPv4-compatible (::a.b.c.d).
    if segments[..5] == [0; 5] && matches!(segments[5], 0 | 0xffff) {
        return non_public_v4(embedded(segments[6], segments[7]));
    }
    // NAT64 (64:ff9b::/96) of an address that is not public.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return non_public_v4(embedded(segments[6], segments[7]));
    }
    // Local-use NAT64 (64:ff9b:1::/48): the network chooses what it maps to.
    if segments[..3] == [0x64, 0xff9b, 1] {
        return Some("a local-use NAT64 address");
    }
    // IPv4-translated (::ffff:0:a.b.c.d).
    if segments[..4] == [0; 4] && segments[4] == 0xffff && segments[5] == 0 {
        return non_public_v4(embedded(segments[6], segments[7]));
    }
    // Teredo (2001::/32) tunnels to an IPv4 host the address hides.
    if segments[0] == 0x2001 && segments[1] == 0 {
        return Some("a Teredo tunnel address");
    }
    // 6to4 (2002::/16) of an address that is not public.
    if segments[0] == 0x2002 {
        return non_public_v4(embedded(segments[1], segments[2]));
    }
    if segments[0] & 0xfe00 == 0xfc00 {
        Some("a private (unique local) address")
    } else if segments[0] & 0xffc0 == 0xfe80 {
        Some("a link-local address")
    } else if segments[0] & 0xffc0 == 0xfec0 {
        Some("a site-local address")
    } else if segments[0] & 0xff00 == 0xff00 {
        Some("a multicast address")
    } else {
        None
    }
}

/// A resolved address refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refused {
    /// The address.
    pub address: IpAddr,
    /// Why, as in "a private address".
    pub reason: &'static str,
}

/// The addresses of `host:port` to connect to: every one public, unless
/// `named` (the grant names the host exactly), when any address is.
pub(crate) async fn checked(
    resolver: &dyn Resolve,
    host: &str,
    port: u16,
    named: bool,
) -> Result<Result<Vec<SocketAddr>, Refused>, Error> {
    let addresses = resolver.resolve(host, port).await.map_err(|error| Error::DnsError {
        rcode: Some(error.to_string()),
        info_code: None,
    })?;
    if addresses.is_empty() {
        return Err(Error::DestinationNotFound);
    }
    if !named {
        for address in &addresses {
            if let Some(reason) = non_public(address.ip()) {
                return Ok(Err(Refused {
                    address: address.ip(),
                    reason,
                }));
            }
        }
    }
    Ok(Ok(addresses))
}

type Sent = (
    http::Response<WasiBody>,
    Box<dyn Future<Output = Result<(), Error>> + Send>,
);

/// Sends `request` over a connection to one of `addresses`, with TLS for
/// `https` verified against the request's host name.
pub(crate) async fn send(
    mut request: http::Request<WasiBody>,
    options: Option<RequestOptions>,
    host: String,
    addresses: Vec<SocketAddr>,
) -> Result<Sent, Error> {
    let use_tls = request.uri().scheme() == Some(&Scheme::HTTPS);
    let timeout = |pick: fn(&RequestOptions) -> Option<Duration>| {
        options.as_ref().and_then(pick).unwrap_or(Duration::from_secs(600))
    };
    let connect_timeout = timeout(|options| options.connect_timeout);
    let first_byte_timeout = timeout(|options| options.first_byte_timeout);
    let between_bytes_timeout = timeout(|options| options.between_bytes_timeout).max(Duration::new(0, 1));

    let connect = async {
        let mut last = None;
        let mut stream = None;
        for address in &addresses {
            match TcpStream::connect(address).await {
                Ok(connected) => {
                    stream = Some(connected);
                    break;
                }
                Err(error) => last = Some(error),
            }
        }
        let stream = match (stream, last) {
            (Some(stream), _) => stream,
            (None, Some(error)) => return Err(Error::Connect(error)),
            (None, None) => return Err(Error::DestinationNotFound),
        };
        let io: Box<dyn Stream> = if use_tls {
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.into(),
            };
            let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config(roots)));
            let name = server_name(&host)?;
            Box::new(connector.connect(name, stream).await.map_err(Error::Tls)?)
        } else {
            Box::new(stream)
        };
        hyper::client::conn::http1::Builder::new()
            .handshake(TokioIo::new(io))
            .await
            .map_err(Error::from)
    };
    let (mut sender, conn) = tokio::time::timeout(connect_timeout, connect)
        .await
        .map_err(|_| Error::ConnectionTimeout)??;

    // The request line carries only the path; the authority stays in the
    // Host header hyper writes from the URI it was given.
    let path = request
        .uri()
        .path_and_query()
        .map(|path| path.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    if !request.headers().contains_key(http::header::HOST)
        && let Some(authority) = request.uri().authority()
        && let Ok(value) = http::HeaderValue::from_str(authority.as_str())
    {
        request.headers_mut().insert(http::header::HOST, value);
    }
    *request.uri_mut() = http::Uri::builder()
        .path_and_query(path)
        .build()
        .map_err(|_| Error::HttpRequestUriInvalid)?;

    let mut conn = Some(conn);
    let response = {
        let send = tokio::time::timeout(first_byte_timeout, sender.send_request(request));
        tokio::pin!(send);
        std::future::poll_fn(|cx| {
            if let Poll::Ready(result) = send.as_mut().poll(cx) {
                return Poll::Ready(
                    result
                        .map_err(|_| Error::ConnectionReadTimeout)
                        .and_then(|result| result.map_err(Error::from)),
                );
            }
            let Some(fut) = conn.as_mut() else {
                return Poll::Pending;
            };
            let result = ready!(Pin::new(fut).poll(cx));
            conn = None;
            match result {
                Ok(()) => send.as_mut().poll(cx).map(|result| {
                    result
                        .map_err(|_| Error::ConnectionReadTimeout)
                        .and_then(|result| result.map_err(Error::from))
                }),
                Err(error) => Poll::Ready(Err(Error::from(error))),
            }
        })
        .await?
    };
    let mut interval = tokio::time::interval(between_bytes_timeout);
    interval.reset();
    let response = response.map(|incoming| {
        Incoming {
            incoming,
            timeout: interval,
        }
        .boxed_unsync()
    });
    Ok((
        response,
        Box::new(async move {
            let Some(conn) = conn.take() else {
                return Ok(());
            };
            conn.await.map_err(|error| {
                if error.is_timeout() {
                    Error::HttpResponseTimeout
                } else {
                    Error::from(error)
                }
            })
        }),
    ))
}

trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Sync + Unpin + 'static {}
impl<T> Stream for T where T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Sync + Unpin + 'static {}

/// The TLS settings of every connection the host makes, for a hook or to a
/// registry: servers are verified against `roots`.
pub(crate) fn tls_config(roots: rustls::RootCertStore) -> rustls::ClientConfig {
    // rustls 0.23.49 deprecates `builder()` and the ring provider
    // (no post-quantum key exchange). Moving to aws-lc-rs is a
    // separate decision; until then keep the implicit ring provider.
    #[allow(deprecated)]
    rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// The TLS name of `host`: an address, brackets removed, or a DNS name.
fn server_name(host: &str) -> Result<rustls::pki_types::ServerName<'static>, Error> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(rustls::pki_types::ServerName::from(ip));
    }
    Ok(rustls::pki_types::ServerName::try_from(bare.to_string())?)
}

/// A response body that fails when no bytes arrive for too long.
struct Incoming {
    incoming: hyper::body::Incoming,
    timeout: tokio::time::Interval,
}

impl http_body::Body for Incoming {
    type Data = bytes::Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.incoming).poll_frame(cx) {
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(if error.is_timeout() {
                Error::HttpResponseTimeout
            } else {
                Error::from(error)
            }))),
            Poll::Ready(Some(Ok(frame))) => {
                self.timeout.reset();
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Pending => {
                ready!(self.timeout.poll_tick(cx));
                Poll::Ready(Some(Err(Error::ConnectionReadTimeout)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.incoming.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.incoming.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn addresses_that_are_not_public_are_named() {
        for (address, reason) in [
            ("127.0.0.1", "a loopback address"),
            ("127.255.0.9", "a loopback address"),
            ("0.0.0.0", "an unspecified address"),
            ("10.0.0.5", "a private address"),
            ("172.16.0.1", "a private address"),
            ("172.31.255.255", "a private address"),
            ("192.168.1.1", "a private address"),
            ("100.64.0.1", "a shared (carrier-grade NAT) address"),
            ("100.127.255.254", "a shared (carrier-grade NAT) address"),
            (
                "169.254.169.254",
                "a link-local address, where cloud metadata services live",
            ),
            ("224.0.0.1", "a multicast address"),
            ("255.255.255.255", "the broadcast address"),
            ("::1", "a loopback address"),
            ("::", "an unspecified address"),
            ("fc00::1", "a private (unique local) address"),
            ("fd12:3456::1", "a private (unique local) address"),
            ("fe80::1", "a link-local address"),
            ("ff02::1", "a multicast address"),
            ("::ffff:127.0.0.1", "a loopback address"),
            (
                "::ffff:169.254.169.254",
                "a link-local address, where cloud metadata services live",
            ),
            ("::10.0.0.1", "a private address"),
            ("64:ff9b::10.0.0.1", "a private address"),
            (
                "64:ff9b::a9fe:a9fe",
                "a link-local address, where cloud metadata services live",
            ),
            ("2002:0a00:0001::1", "a private address"),
            ("192.0.0.8", "a protocol-assignment (192.0.0.0/24) address"),
            ("198.18.0.1", "a benchmarking (198.18.0.0/15) address"),
            ("198.19.255.255", "a benchmarking (198.18.0.0/15) address"),
            ("240.0.0.1", "a reserved address"),
            ("64:ff9b:1::10.0.0.1", "a local-use NAT64 address"),
            ("::ffff:0:10.0.0.1", "a private address"),
            ("2001::1", "a Teredo tunnel address"),
            ("fec0::1", "a site-local address"),
        ] {
            let ip: IpAddr = address.parse().unwrap();
            assert_eq!(non_public(ip), Some(reason), "{address}");
        }
        for address in [
            "93.184.215.14",
            "8.8.8.8",
            "100.128.0.1",
            "172.32.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
        ] {
            let ip: IpAddr = address.parse().unwrap();
            assert_eq!(non_public(ip), None, "{address}");
        }
    }

    /// Answers with each list in turn, as a rebinding name server would.
    struct Rebinding(Mutex<Vec<Vec<SocketAddr>>>);

    impl Resolve for Rebinding {
        fn resolve(&self, _: &str, _: u16) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> {
            let next = self.0.lock().map(|mut answers| answers.remove(0)).unwrap_or_default();
            Box::pin(async move { Ok(next) })
        }
    }

    fn at(address: &str) -> SocketAddr {
        SocketAddr::new(address.parse().unwrap(), 443)
    }

    #[tokio::test]
    async fn names_resolve_once_and_the_checked_addresses_are_used() {
        let resolver = Rebinding(Mutex::new(vec![vec![at("93.184.215.14")], vec![at("127.0.0.1")]]));
        let first = checked(&resolver, "rebind.example", 443, false).await.unwrap();
        assert_eq!(first, Ok(vec![at("93.184.215.14")]));
        // The second answer is only ever seen by a second request, which
        // checks it again.
        let second = checked(&resolver, "rebind.example", 443, false).await.unwrap();
        assert_eq!(
            second,
            Err(Refused {
                address: "127.0.0.1".parse().unwrap(),
                reason: "a loopback address"
            })
        );
    }

    #[tokio::test]
    async fn one_private_answer_refuses_the_name_unless_it_is_granted_by_name() {
        let answers = || Rebinding(Mutex::new(vec![vec![at("93.184.215.14"), at("10.0.0.5")]]));
        assert!(checked(&answers(), "mixed.example", 443, false).await.unwrap().is_err());
        assert_eq!(
            checked(&answers(), "mixed.example", 443, true).await.unwrap(),
            Ok(vec![at("93.184.215.14"), at("10.0.0.5")])
        );
    }
}
