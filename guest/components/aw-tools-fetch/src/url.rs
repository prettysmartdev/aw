//! A small absolute-URL type: enough to check, match and follow the URLs
//! the tools fetch, without a full WHATWG parser.

use std::fmt;

/// An absolute URL, its scheme and host lowercased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `https`, `http`, `file` or `data`, lowercased.
    pub scheme: String,
    /// The host, lowercased; empty for `file:` and `data:`. An IPv6
    /// address keeps its brackets.
    pub host: String,
    /// The port as written, if any.
    pub port: Option<u16>,
    /// The path and query, starting with `/` for `http`, `https` and
    /// `file`; everything after `data:` for `data`.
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
            return Ok(Self {
                scheme,
                host: String::new(),
                port: None,
                rest,
            });
        }
        if authority.contains('@') {
            return Err(format!(
                "`{text}` has a user name or password; put credentials in headers"
            ));
        }
        let (host, port) = split_port(authority).ok_or_else(|| format!("`{text}` has an invalid port"))?;
        let host = host.to_ascii_lowercase();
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
            rest,
        })
    }

    /// The port, written or the scheme's default.
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or(if self.scheme == "http" { 80 } else { 443 })
    }

    /// `host:port`, as grants name it.
    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port_or_default())
    }

    /// The path without the query.
    pub fn path(&self) -> &str {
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
        Self::parse(&format!("{origin}{}", normalize(&format!("{dir}{location}"))))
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

/// `path` with `.` and `..` segments resolved.
fn normalize(path: &str) -> String {
    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let mut parts: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    for (index, segment) in segments.iter().enumerate() {
        match *segment {
            "." => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            _ => parts.push(segment),
        }
        let last = index + 1 == segments.len();
        if last && matches!(*segment, "." | "..") {
            parts.push("");
        }
    }
    let mut out = parts.join("/");
    if !out.starts_with('/') {
        out.insert(0, '/');
    }
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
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
    }
}
