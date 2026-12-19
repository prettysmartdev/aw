//! `allow` and `deny` patterns: a host, such as `docs.rs` or
//! `*.github.com`, or a URL with `*` wildcards, such as
//! `https://docs.rs/*`.
//!
//! A URL pattern is matched against the URL's canonical spelling (see
//! [`crate::url`]), ignoring case: the scheme's default port and a trailing
//! dot of the host are dropped from the pattern as they are from the URL.
//! Write the path as a server would see it, without `.` or `..` segments,
//! `//` or escapes of plain characters. A `file:` pattern is matched
//! against the decoded path: `file:///work/*.env`.

use crate::url::Url;

/// Whether `url` matches `pattern`.
pub fn matches(pattern: &str, url: &Url) -> bool {
    let pattern = pattern.trim();
    if pattern.contains("://") || pattern.starts_with("data:") || pattern.starts_with("file:") {
        return glob(
            &canonical(&pattern.to_ascii_lowercase()),
            &url.to_string().to_ascii_lowercase(),
        );
    }
    host(&pattern.to_ascii_lowercase(), &url.host)
}

/// A lowercased URL pattern with its authority spelled as a canonical URL
/// spells it: without the scheme's default port and without a trailing dot
/// after the host. A `*` in the authority is kept as written.
fn canonical(pattern: &str) -> String {
    let Some((scheme, after)) = pattern.split_once("://") else {
        return pattern.to_string();
    };
    let default = match scheme {
        "https" => ":443",
        "http" => ":80",
        _ => return pattern.to_string(),
    };
    let (authority, rest) = match after.find(['/', '?']) {
        Some(index) => after.split_at(index),
        None => (after, ""),
    };
    let authority = authority.strip_suffix(default).unwrap_or(authority);
    let (host, port) = match authority.rsplit_once(':') {
        // Not the last colon of a bracketed IPv6 address.
        Some((host, port)) if !port.contains(']') => (host, Some(port)),
        _ => (authority, None),
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    match port {
        Some(port) => format!("{scheme}://{host}:{port}{rest}"),
        None => format!("{scheme}://{host}{rest}"),
    }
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

    #[test]
    fn a_rule_cannot_be_passed_by_another_spelling() {
        let deny = "https://h/private/*";
        for spelling in [
            "https://h/private/x",
            "https://h:443/private/x",
            "https://H./private/x",
            "https://h//private/x",
            "https://h/./private/x",
            "https://h/%70rivate/x",
            "https://h/public/../private/x",
            "https://h/public/%2e%2e/private/x",
        ] {
            assert!(matches(deny, &url(spelling)), "{spelling}");
            assert!(!matches("https://h/public/*", &url(spelling)), "{spelling}");
        }
        assert!(!matches(deny, &url("https://h:8443/private/x")));
        assert!(!matches(deny, &url("http://h/private/x")));
        assert!(matches("https://h/public/*", &url("https://h/public/a/../b")));
    }

    #[test]
    fn a_pattern_may_spell_the_default_port_or_a_trailing_dot() {
        for pattern in [
            "https://h:443/private/*",
            "https://h./private/*",
            "https://h.:443/private/*",
            "HTTPS://H/private/*",
        ] {
            assert!(matches(pattern, &url("https://h/private/x")), "{pattern}");
            assert!(matches(pattern, &url("https://h:443/private/x")), "{pattern}");
        }
        assert!(matches("http://h:80/*", &url("http://h/x")));
        assert!(matches("https://h:8443/*", &url("https://h:8443/x")));
        assert!(!matches("https://h:8443/*", &url("https://h/x")));
        assert!(matches("https://*.h.example:443/*", &url("https://a.h.example/x")));
        assert!(matches("https://[::1]:443/*", &url("https://[::1]/x")));
        assert!(matches("https://[::1]/*", &url("https://[::1]:443/x")));
    }

    #[test]
    fn file_rules_see_the_decoded_path() {
        let deny = "file:///work/.env";
        for spelling in [
            "file:///work/.env",
            "file:///work/%2Eenv",
            "file:///work/x/../.env",
            "file:///work//.env",
            "file://localhost/work/.env?x",
        ] {
            assert!(matches(deny, &url(spelling)), "{spelling}");
        }
        assert!(matches("file:///work/*", &url("file:///work/a/b")));
        assert!(!matches("file:///work/*", &url("file:///work/../etc/passwd")));
    }
}
