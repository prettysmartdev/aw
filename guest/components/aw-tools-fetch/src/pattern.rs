//! `allow` and `deny` patterns: a host, such as `docs.rs` or
//! `*.github.com`, or a URL with `*` wildcards, such as
//! `https://docs.rs/*`.

use crate::url::Url;

/// Whether `url` matches `pattern`.
pub fn matches(pattern: &str, url: &Url) -> bool {
    let pattern = pattern.trim();
    if pattern.contains("://") || pattern.starts_with("data:") || pattern.starts_with("file:") {
        return glob(&pattern.to_ascii_lowercase(), &url.to_string().to_ascii_lowercase());
    }
    host(&pattern.to_ascii_lowercase(), &url.host)
}

/// A host pattern: `*` for any host, `*.example.com` for any subdomain of
/// `example.com`, or a host name.
fn host(pattern: &str, host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    match pattern.strip_prefix("*.") {
        Some(domain) => host.ends_with(&format!(".{domain}")),
        None => pattern == "*" || pattern == host,
    }
}

/// `*` matches any run of characters, including none.
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, rest) = match parts.split_first() {
        Some(split) => split,
        None => return text.is_empty(),
    };
    let Some(mut remaining) = text.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        return remaining.is_empty();
    };
    for part in middle {
        match remaining.find(part) {
            Some(index) => remaining = &remaining[index + part.len()..],
            None => return false,
        }
    }
    remaining.ends_with(last) && remaining.len() >= last.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn hosts() {
        assert!(matches("docs.rs", &url("https://docs.rs/serde")));
        assert!(!matches("docs.rs", &url("https://x.docs.rs/")));
        assert!(matches("*.github.com", &url("https://api.github.com/")));
        assert!(!matches("*.github.com", &url("https://github.com/")));
        assert!(!matches("*.github.com", &url("https://evilgithub.com/")));
        assert!(matches("*", &url("https://a.b/")));
        assert!(!matches("*", &url("data:,x")));
    }

    #[test]
    fn urls() {
        assert!(matches("https://docs.rs/*", &url("https://docs.rs/serde/latest")));
        assert!(!matches("https://docs.rs/*", &url("http://docs.rs/serde")));
        assert!(!matches("https://docs.rs/*", &url("https://docs.rs.evil.com/")));
        assert!(matches("https://*.github.com/*", &url("https://raw.github.com/x")));
        assert!(matches("https://example.com/a*b", &url("https://example.com/axxb")));
        assert!(!matches("https://example.com/a*b", &url("https://example.com/axxbc")));
    }
}
