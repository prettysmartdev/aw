//! A small absolute-URL type: enough to check, match and follow the URLs
//! the tools fetch, without a full WHATWG parser.
//!
//! A parsed [`Url`] is canonical, so that one resource has one spelling:
//! `allow` and `deny` are matched against that spelling and the request is
//! sent with it, never with the text the model wrote. The scheme and host
//! are lowercased, a trailing dot of the host and the scheme's default port
//! are dropped, and in the path `.` and `..` segments are resolved, empty
//! segments (`//`) are collapsed and `%XX` escapes of unreserved characters
//! (letters, digits, `-`, `.`, `_`, `~`) are decoded; the other escapes
//! stay, their hex digits uppercased. The path of a `file:` URL is decoded
//! whole and then normalised: it is the path that is read.

use std::fmt;

/// An absolute URL in its canonical spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `https`, `http`, `file` or `data`, lowercased.
    pub scheme: String,
    /// The host, lowercased; empty for `file:` and `data:`. An IPv6
    /// address keeps its brackets.
    pub host: String,
    /// The port as written, when it is not the scheme's default.
    pub port: Option<u16>,
    /// The canonical path and the query, starting with `/`, for `http` and
    /// `https`; the decoded, normalised path for `file`; everything after
    /// `data:` for `data`.
    pub rest: String,
}

impl Url {
    /// Parses an absolute URL. The fragment is dropped.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.chars().any(|c| c.is_control() || c == ' ') {
            return Err(format!(
                "`{text}` is not a URL: it contains spaces or control characters"
            ));
        }
        let (scheme, after) = text
            .split_once(':')
            .filter(|(scheme, _)| valid_scheme(scheme))
            .ok_or_else(|| format!("`{text}` is not an absolute URL, such as https://example.com/"))?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme == "data" {
            return Ok(Self {
                scheme,
                host: String::new(),
                port: None,
                rest: after.to_string(),
            });
        }
        let after = after.split('#').next().unwrap_or_default();
        let Some(after) = after.strip_prefix("//") else {
            return Err(format!("`{text}` needs `//` after `{scheme}:`"));
        };
        let (authority, rest) = match after.find(['/', '?']) {
            Some(index) => (&after[..index], &after[index..]),
            None => (after, ""),
        };
        let rest = if rest.starts_with('/') {
            rest.to_string()
        } else {
            format!("/{rest}")
        };
        if scheme == "file" {
            if !authority.is_empty() && authority != "localhost" {
                return Err(format!("`{text}` names a host; a file: URL is file:///path"));
            }
            // The path that is read is the decoded one, so that is the one
            // to check: a query means nothing for a file.
            let path = rest.split('?').next().unwrap_or_default();
            let path = String::from_utf8(crate::data::percent_decode(path)?)
                .ok()
                .filter(|path| !path.chars().any(char::is_control))
                .ok_or_else(|| format!("`{text}` is not a valid path"))?;
            return Ok(Self {
                scheme,
                host: String::new(),
                port: None,
                rest: resolve(&path),
            });
        }
        if authority.contains('@') {
            return Err(format!(
                "`{text}` has a user name or password; put credentials in headers"
            ));
        }
        let (host, port) = split_port(authority).ok_or_else(|| format!("`{text}` has an invalid port"))?;
        let host = host.to_ascii_lowercase();
        // `example.com.` is the same host as `example.com`.
        let host = host.strip_suffix('.').unwrap_or(&host).to_string();
        let port = port.filter(|port| *port != default_port(&scheme));
        let valid_host = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':' | '_'));
        if !valid_host {
            return Err(format!(
                "`{text}` has an invalid host; internationalised names must be written in their xn-- form"
            ));
        }
        Ok(Self {
            scheme,
            host,
            port,
            rest: canonical(&rest),
        })
    }

    /// The port, written or the scheme's default.
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or(default_port(&self.scheme))
    }

    /// `host:port`, as grants name it.
    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port_or_default())
    }

    /// The path without the query. A `file:` URL's path is decoded, so a
    /// `?` in it is part of a file name.
    pub fn path(&self) -> &str {
        if self.scheme == "file" {
            return &self.rest;
        }
        self.rest.split('?').next().unwrap_or_default()
    }

    /// Resolves `location`, as a redirect gives it, against this URL.
    pub fn join(&self, location: &str) -> Result<Self, String> {
        let location = location.trim();
        if location.split_once(':').is_some_and(|(scheme, _)| valid_scheme(scheme)) {
            return Self::parse(location);
        }
        if let Some(rest) = location.strip_prefix("//") {
            return Self::parse(&format!("{}://{rest}", self.scheme));
        }
        let origin = self.origin();
        if location.starts_with('/') {
            return Self::parse(&format!("{origin}{location}"));
        }
        if location.starts_with('?') {
            return Self::parse(&format!("{origin}{}{location}", self.path()));
        }
        let path = self.path();
        let dir = &path[..path.rfind('/').map_or(0, |index| index + 1)];
        Self::parse(&format!("{origin}{dir}{location}"))
    }

    fn origin(&self) -> String {
        match self.port {
            Some(port) => format!("{}://{}:{port}", self.scheme, self.host),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.scheme == "data" {
            let shown: String = self.rest.chars().take(40).collect();
            let more = if shown.len() < self.rest.len() { "…" } else { "" };
            return write!(f, "data:{shown}{more}");
        }
        write!(f, "{}{}", self.origin(), self.rest)
    }
}

fn valid_scheme(scheme: &str) -> bool {
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `host` and the port, if one is written; `None` if the port is invalid.
fn split_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if authority.starts_with('[') {
        let end = authority.find(']')?;
        let (host, after) = authority.split_at(end + 1);
        return match after.strip_prefix(':') {
            Some(port) => Some((host, Some(port.parse().ok()?))),
            None if after.is_empty() => Some((host, None)),
            None => None,
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host, Some(port.parse().ok()?))),
        None => Some((authority, None)),
    }
}

fn default_port(scheme: &str) -> u16 {
    if scheme == "http" { 80 } else { 443 }
}

/// The canonical form of a path and query: the path's unreserved escapes
/// decoded, then its segments resolved; the query as written.
fn canonical(rest: &str) -> String {
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    // Decode first: `%2e%2e` is a `..` segment to every server.
    let mut out = resolve(&decode_unreserved(path));
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out
}

/// `path` with the `%XX` escapes of unreserved characters decoded and the
/// hex digits of the others uppercased. An escape that is not valid stays
/// as written.
fn decode_unreserved(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let escape = rest
            .get(at + 1..at + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') => {
                out.push(char::from(byte));
                rest = &rest[at + 3..];
            }
            Some(byte) => {
                out.push_str(&format!("%{byte:02X}"));
                rest = &rest[at + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `path` with `.` and `..` segments resolved and empty segments dropped,
/// starting with `/`. A `..` at the root stays at the root. The path keeps
/// a trailing `/`, and gets one when it ends in `.` or `..`.
fn resolve(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            segment => parts.push(segment),
        }
    }
    let mut out = String::with_capacity(path.len() + 1);
    for part in &parts {
        out.push('/');
        out.push_str(part);
    }
    let directory = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    if out.is_empty() || directory {
        out.push('/');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let url = Url::parse("HTTPS://Docs.RS/serde?x=1#top").unwrap();
        assert_eq!(
            (url.scheme.as_str(), url.host.as_str(), url.port, url.rest.as_str()),
            ("https", "docs.rs", None, "/serde?x=1")
        );
        assert_eq!(url.authority(), "docs.rs:443");
        assert_eq!(Url::parse("http://127.0.0.1:8080").unwrap().rest, "/");
        assert_eq!(Url::parse("http://[::1]:80/x").unwrap().authority(), "[::1]:80");
        assert_eq!(Url::parse("file:///tmp/a.txt").unwrap().rest, "/tmp/a.txt");
        assert_eq!(Url::parse("data:text/plain,hi").unwrap().rest, "text/plain,hi");
        for bad in [
            "docs.rs",
            "https://user:pw@x.com/",
            "https://x.com:99999/",
            "https://exämple.com/",
            "https://a b/",
            "file://host/x",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn one_resource_has_one_spelling() {
        let canon = |text: &str| Url::parse(text).unwrap().to_string();
        for spelling in [
            "https://h/private/x",
            "HTTPS://H/private/x",
            "https://h:443/private/x",
            "https://h./private/x",
            "https://h.:443/private/x",
            "https://h//private/x",
            "https://h/private//x",
            "https://h/./private/x",
            "https://h/public/../private/x",
            "https://h/public/%2e%2e/private/x",
            "https://h/public/.%2E/private/x",
            "https://h/../../private/x",
            "https://h/%70rivate/x",
            "https://h/%70%72%69%76%61%74%65/%78",
            "https://h/private/x#fragment",
        ] {
            assert_eq!(canon(spelling), "https://h/private/x", "{spelling}");
        }
        assert_eq!(canon("http://h:80/a"), "http://h/a");
        assert_eq!(canon("http://h:443/a"), "http://h:443/a");
        assert_eq!(canon("https://h:80/a"), "https://h:80/a");
        assert_eq!(Url::parse("https://h:443/").unwrap().port, None);
        assert_eq!(Url::parse("https://h:443/").unwrap().authority(), "h:443");
        // A trailing slash, a query and reserved escapes keep their meaning.
        assert_eq!(canon("https://h/a/b/"), "https://h/a/b/");
        assert_eq!(canon("https://h/a/b/.."), "https://h/a/");
        assert_eq!(canon("https://h/a/."), "https://h/a/");
        assert_eq!(canon("https://h"), "https://h/");
        assert_eq!(canon("https://h?q=a/../b//c%70"), "https://h/?q=a/../b//c%70");
        assert_eq!(canon("https://h/a%2fb%3f%20c/%zz/%4"), "https://h/a%2Fb%3F%20c/%zz/%4");
        assert_eq!(canon("https://h/%7Euser/a-b_c.d"), "https://h/~user/a-b_c.d");
        assert!(Url::parse("https://./x").is_err());
    }

    #[test]
    fn file_paths_are_decoded_and_normalised() {
        let path = |text: &str| Url::parse(text).unwrap().rest;
        for spelling in [
            "file:///work/.env",
            "file:///work/%2Eenv",
            "file:///work/%2e%65nv",
            "file:///work/x/../.env",
            "file:///work/x/%2e%2e/.env",
            "file:///work//./.env",
            "file://localhost/work/.env",
            "file:///work/.env?ignored",
            "file:///work%2F.env",
        ] {
            assert_eq!(path(spelling), "/work/.env", "{spelling}");
        }
        assert_eq!(path("file:///work/my%20notes%3F.txt"), "/work/my notes?.txt");
        let url = Url::parse("file:///work/my%20notes%3F.txt").unwrap();
        assert_eq!(url.path(), "/work/my notes?.txt");
        assert_eq!(url.to_string(), "file:///work/my notes?.txt");
        for bad in [
            "file:///work/%00",
            "file:///work/a%0Ab",
            "file:///work/%ff",
            "file:///work/%4",
        ] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn joins() {
        let base = Url::parse("https://a.com/docs/x/page?q=1").unwrap();
        let join = |location: &str| base.join(location).unwrap().to_string();
        assert_eq!(join("https://b.com/"), "https://b.com/");
        assert_eq!(join("//c.com/y"), "https://c.com/y");
        assert_eq!(join("/root"), "https://a.com/root");
        assert_eq!(join("other"), "https://a.com/docs/x/other");
        assert_eq!(join("../up?z"), "https://a.com/docs/up?z");
        assert_eq!(join("?p=2"), "https://a.com/docs/x/page?p=2");
        assert_eq!(join("../../../../top"), "https://a.com/top");
        assert_eq!(join("/a/../b//c"), "https://a.com/b/c");
        assert_eq!(join("https://b.com:443/%61"), "https://b.com/a");
    }
}
