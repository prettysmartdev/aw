//! A loopback web server with fixed pages, for the fetch tools.

// The fake fails the test that misuses it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::{BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use crate::loopback::{Request, read_request, serve};

/// One page: status, headers and body.
#[derive(Clone, Debug)]
pub struct Page {
    /// The status code.
    pub status: u16,
    /// Headers besides `content-length`.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Page {
    /// `200` with this content type and body.
    pub fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), content_type.into())],
            body: body.into(),
        }
    }

    /// A redirect with this status to `location`.
    pub fn redirect(status: u16, location: &str) -> Self {
        Self {
            status,
            headers: vec![("location".into(), location.into())],
            body: Vec::new(),
        }
    }
}

/// A web server on loopback answering each path with its page, and `404`
/// otherwise.
pub struct FakeWeb {
    address: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeWeb {
    /// Starts serving `pages`, by path with the query. `{port}` in a
    /// header value is the server's port.
    pub fn start(pages: impl IntoIterator<Item = (&'static str, Page)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let port = address
            .rsplit_once(':')
            .map(|(_, port)| port.to_string())
            .unwrap_or_default();
        // `{port}` in a header, such as a redirect's `location`, is the
        // server's port.
        let pages: Arc<BTreeMap<&'static str, Page>> = Arc::new(
            pages
                .into_iter()
                .map(|(path, mut page)| {
                    for (_, value) in &mut page.headers {
                        *value = value.replace("{port}", &port);
                    }
                    (path, page)
                })
                .collect(),
        );
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        serve(listener, move |stream| {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let Some(request) = read_request(&mut reader) else {
                return;
            };
            let page = pages.get(request.path.as_str()).cloned().unwrap_or(Page {
                status: 404,
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"not found".to_vec(),
            });
            seen.lock().unwrap().push(request);
            let mut head = format!(
                "HTTP/1.1 {} Fake\r\ncontent-length: {}\r\n",
                page.status,
                page.body.len()
            );
            for (name, value) in &page.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("connection: close\r\n\r\n");
            let mut stream = stream;
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&page.body);
            let _ = stream.flush();
        });
        Self { address, requests }
    }

    /// `127.0.0.1:<port>`.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The port.
    pub fn port(&self) -> &str {
        self.address.rsplit_once(':').map(|(_, port)| port).unwrap_or_default()
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    /// Every request so far.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}
