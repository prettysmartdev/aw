//! Outgoing HTTP requests over `wasi:http`.
//!
//! A hook may reach only the hosts its manifest entry grants in
//! `permissions.http`, over `https` unless `permissions.schemes` grants
//! `http`, and never an address that is not public unless the grant names
//! the host exactly; any other request fails with [`HttpError::Denied`].
//!
//! ```no_run
//! # async fn demo() -> Result<(), aw::http::HttpError> {
//! let response = aw::http::Request::post("https://api.example.com/v1/items")
//!     .header("content-type", "application/json")
//!     .body(br#"{"name":"x"}"#.to_vec())
//!     .send()
//!     .await?;
//! if response.status() == 200 {
//!     let text = response.into_body().text().await?;
//!     aw::log!(debug, "created: {text}");
//! }
//! # Ok(())
//! # }
//! ```

use std::fmt;

use wit_bindgen::{FutureReader, FutureWriter, StreamReader, StreamResult};

use crate::bindings::wasi::http::client;
use crate::bindings::wasi::http::types::{
    ErrorCode, Fields, Method, Request as WasiRequest, Response as WasiResponse, Scheme,
};
use crate::bindings::{wit_future, wit_stream};
use crate::sse;

/// How many bytes one read of a body asks for.
const CHUNK: usize = 16 * 1024;

/// An HTTP request, built and then sent with [`Request::send`].
///
/// Its `Debug` output names the headers and never prints their values, the
/// URL's query or the body: a request carries secrets the host resolved
/// into the hook's config, which must not reach a log or an error.
#[derive(Clone)]
pub struct Request {
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// What `Debug` prints in place of a value that may be a secret.
struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = match self.url.split_once('?') {
            Some((before, _)) => format!("{before}?<redacted>"),
            None => self.url.clone(),
        };
        let headers: Vec<(&str, Redacted)> = self.headers.iter().map(|(name, _)| (name.as_str(), Redacted)).collect();
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &url)
            .field("headers", &headers)
            .field("body", &format_args!("<{} bytes>", self.body.len()))
            .finish()
    }
}

/// An HTTP response: its status and headers, and a body to read.
pub struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Body,
}

/// A response body, read as it arrives.
pub struct Body {
    stream: StreamReader<u8>,
    trailers: Option<FutureReader<Result<Option<Fields>, ErrorCode>>>,
    _handled: FutureWriter<Result<(), ErrorCode>>,
}

/// Why a request failed.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// The URL is not an absolute `http` or `https` URL.
    InvalidUrl(String),
    /// The hook is not granted access to this host and port.
    Denied {
        /// The destination, as `host:port`.
        authority: String,
    },
    /// The host could not be reached.
    Unreachable(String),
    /// The host did not answer in time.
    Timeout,
    /// The request or response failed in another way.
    Failed(String),
}

impl Request {
    /// A `GET` request.
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::Get, url)
    }

    /// A `POST` request.
    pub fn post(url: impl Into<String>) -> Self {
        Self::new(Method::Post, url)
    }

    /// A request with the method `method`, such as `HEAD` or `PUT`, in any
    /// letter case.
    pub fn with_method(method: &str, url: impl Into<String>) -> Self {
        let method = match method.to_ascii_uppercase().as_str() {
            "GET" => Method::Get,
            "HEAD" => Method::Head,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "DELETE" => Method::Delete,
            "CONNECT" => Method::Connect,
            "OPTIONS" => Method::Options,
            "TRACE" => Method::Trace,
            "PATCH" => Method::Patch,
            other => Method::Other(other.to_string()),
        };
        Self::new(method, url)
    }

    fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Adds a header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sets the body.
    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    /// Sends the request and waits for the response's status and headers.
    pub async fn send(self) -> Result<Response, HttpError> {
        let target = Target::parse(&self.url)?;
        let mut entries = self
            .headers
            .into_iter()
            .map(|(name, value)| (name, value.into_bytes()))
            .collect::<Vec<_>>();
        if !self.body.is_empty() {
            entries.push(("content-length".to_string(), self.body.len().to_string().into_bytes()));
        }
        let headers =
            Fields::from_list(&entries).map_err(|error| HttpError::Failed(format!("invalid header: {error:?}")))?;
        let (mut body_writer, body) = wit_stream::new::<u8>();
        let (trailers_writer, trailers) = wit_future::new::<Result<Option<Fields>, ErrorCode>>(|| Ok(None));
        let (request, _sent) = WasiRequest::new(headers, Some(body), trailers, None);
        let invalid = |what: &str| HttpError::InvalidUrl(format!("{what} of {}", self.url));
        request.set_method(&self.method).map_err(|()| invalid("the method"))?;
        request
            .set_scheme(Some(&target.scheme))
            .map_err(|()| invalid("the scheme"))?;
        request
            .set_authority(Some(&target.authority))
            .map_err(|()| invalid("the host"))?;
        request
            .set_path_with_query(Some(&target.path))
            .map_err(|()| invalid("the path"))?;
        let contents = self.body;
        crate::spawn(async move {
            body_writer.write_all(contents).await;
            drop(body_writer);
            drop(trailers_writer);
        });
        let response = client::send(request)
            .await
            .map_err(|code| HttpError::from_code(code, &target.authority))?;
        Ok(Response::new(response))
    }
}

impl Response {
    fn new(response: WasiResponse) -> Self {
        let status = response.get_status_code();
        let headers = response
            .get_headers()
            .copy_all()
            .into_iter()
            .map(|(name, value)| (name, String::from_utf8_lossy(&value).into_owned()))
            .collect();
        let (handled_writer, handled) = wit_future::new::<Result<(), ErrorCode>>(|| Ok(()));
        let (stream, trailers) = WasiResponse::consume_body(response, handled);
        Self {
            status,
            headers,
            body: Body {
                stream,
                trailers: Some(trailers),
                _handled: handled_writer,
            },
        }
    }

    /// The status code.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The first value of header `name`, compared case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Every header, in the order received, names lowercase.
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// The body.
    pub fn into_body(self) -> Body {
        self.body
    }
}

impl Body {
    /// The next part of the body, or `None` at its end.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, HttpError> {
        loop {
            let (result, bytes) = self.stream.read(Vec::with_capacity(CHUNK)).await;
            match result {
                StreamResult::Complete(_) if !bytes.is_empty() => return Ok(Some(bytes)),
                StreamResult::Complete(_) => {}
                StreamResult::Dropped | StreamResult::Cancelled => break,
            }
        }
        if let Some(trailers) = self.trailers.take() {
            trailers.await.map_err(|code| HttpError::Failed(describe(&code)))?;
        }
        Ok(None)
    }

    /// The whole body.
    pub async fn bytes(mut self) -> Result<Vec<u8>, HttpError> {
        let mut all = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            all.extend(chunk);
        }
        Ok(all)
    }

    /// The whole body as text, with invalid UTF-8 replaced.
    pub async fn text(self) -> Result<String, HttpError> {
        Ok(String::from_utf8_lossy(&self.bytes().await?).into_owned())
    }

    /// The body as server-sent events.
    pub fn events(self) -> EventStream {
        EventStream {
            body: self,
            parser: sse::Parser::default(),
            ready: Vec::new(),
        }
    }
}

/// A response body read as server-sent events.
pub struct EventStream {
    body: Body,
    parser: sse::Parser,
    ready: Vec<sse::Event>,
}

impl EventStream {
    /// The next event, or `None` at the end of the body.
    pub async fn next(&mut self) -> Result<Option<sse::Event>, HttpError> {
        while self.ready.is_empty() {
            let Some(chunk) = self.body.chunk().await? else {
                return Ok(None);
            };
            self.ready = self.parser.feed(&chunk);
            self.ready.reverse();
        }
        Ok(self.ready.pop())
    }
}

impl HttpError {
    fn from_code(code: ErrorCode, authority: &str) -> Self {
        match code {
            ErrorCode::HttpRequestDenied => HttpError::Denied {
                authority: authority.to_string(),
            },
            ErrorCode::ConnectionTimeout
            | ErrorCode::ConnectionReadTimeout
            | ErrorCode::ConnectionWriteTimeout
            | ErrorCode::HttpResponseTimeout
            | ErrorCode::DnsTimeout => HttpError::Timeout,
            ErrorCode::DnsError(_)
            | ErrorCode::DestinationNotFound
            | ErrorCode::DestinationUnavailable
            | ErrorCode::DestinationIpUnroutable
            | ErrorCode::ConnectionRefused
            | ErrorCode::ConnectionTerminated
            | ErrorCode::ConnectionLimitReached => HttpError::Unreachable(describe(&code)),
            other => HttpError::Failed(describe(&other)),
        }
    }
}

/// A short description of `code`.
fn describe(code: &ErrorCode) -> String {
    match code {
        ErrorCode::DnsError(_) | ErrorCode::DestinationNotFound => "the host name could not be resolved".to_string(),
        ErrorCode::ConnectionRefused => "the connection was refused".to_string(),
        ErrorCode::ConnectionTerminated => "the connection was closed".to_string(),
        ErrorCode::TlsCertificateError => "the TLS certificate was not valid".to_string(),
        ErrorCode::HttpResponseIncomplete => "the response ended early".to_string(),
        ErrorCode::HttpProtocolError => "the server did not answer with valid HTTP".to_string(),
        ErrorCode::InternalError(Some(message)) => message.clone(),
        other => format!("{other:?}"),
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::InvalidUrl(what) => write!(f, "invalid URL: {what}"),
            HttpError::Denied { authority } => write!(f, "network access to {authority} was not granted"),
            HttpError::Unreachable(reason) => write!(f, "could not connect: {reason}"),
            HttpError::Timeout => f.write_str("the request timed out"),
            HttpError::Failed(reason) => write!(f, "the request failed: {reason}"),
        }
    }
}

impl std::error::Error for HttpError {}

impl From<HttpError> for crate::Error {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Denied { .. } => crate::Error::Denied(error.to_string()),
            HttpError::Unreachable(_) | HttpError::Timeout => crate::Error::Unavailable(error.to_string()),
            HttpError::InvalidUrl(_) | HttpError::Failed(_) => crate::Error::Backend(error.to_string()),
        }
    }
}

/// Where a URL points: scheme, `host[:port]` and path with query.
#[derive(Debug)]
struct Target {
    scheme: Scheme,
    authority: String,
    path: String,
}

impl Target {
    fn parse(url: &str) -> Result<Self, HttpError> {
        let invalid = || HttpError::InvalidUrl(url.to_string());
        let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => return Err(invalid()),
        };
        let (authority, path) = match rest.find(['/', '?']) {
            Some(index) => rest.split_at(index),
            None => (rest, "/"),
        };
        if authority.is_empty() {
            return Err(invalid());
        }
        let path = if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_string()
        };
        Ok(Self {
            scheme,
            authority: authority.to_string(),
            path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_into_their_parts() {
        let target = Target::parse("https://api.example.com/v1/messages?beta=1").unwrap();
        assert!(matches!(target.scheme, Scheme::Https));
        assert_eq!(target.authority, "api.example.com");
        assert_eq!(target.path, "/v1/messages?beta=1");
        let target = Target::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!(
            (target.authority.as_str(), target.path.as_str()),
            ("127.0.0.1:8080", "/")
        );
        assert_eq!(Target::parse("http://h?x").unwrap().path, "/?x");
        for bad in ["api.example.com/v1", "ftp://h/", "https:///path"] {
            assert!(matches!(Target::parse(bad), Err(HttpError::InvalidUrl(_))), "{bad}");
        }
    }

    #[test]
    fn debug_output_never_prints_header_values_the_query_or_the_body() {
        let request = Request::post("https://api.example.com/v1?key=sk-query")
            .header("Authorization", "Bearer sk-header")
            .header("x-plain", "value-1")
            .body(b"sk-body".to_vec());
        for shown in [format!("{request:?}"), format!("{request:#?}")] {
            for secret in ["sk-query", "sk-header", "value-1", "sk-body"] {
                assert!(!shown.contains(secret), "{shown}");
            }
            for kept in [
                "https://api.example.com/v1?<redacted>",
                "Authorization",
                "x-plain",
                "<7 bytes>",
            ] {
                assert!(shown.contains(kept), "{shown}");
            }
        }
    }

    #[test]
    fn errors_map_to_hook_errors() {
        let denied = HttpError::Denied {
            authority: "api.example.com:443".into(),
        };
        assert_eq!(
            crate::Error::from(denied),
            crate::Error::Denied("network access to api.example.com:443 was not granted".into())
        );
        assert!(crate::Error::from(HttpError::Timeout).is_retryable());
        assert!(!crate::Error::from(HttpError::Failed("x".into())).is_retryable());
    }
}
