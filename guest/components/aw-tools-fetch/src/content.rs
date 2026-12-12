//! Turning a response body into text the model can read.

use crate::url::Url;

/// How the body is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// HTML converted to Markdown, JSON pretty-printed, other text as it is.
    Markdown,
    /// The body as text, unconverted.
    Text,
    /// The body as text, unconverted, cut at `max_bytes` rather than
    /// refused when it is larger.
    Raw,
}

/// What kind of body a content type names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Html,
    Json,
    Text,
    Binary,
}

/// The kind of a body with content type `content_type` (parameters
/// ignored); a missing type is decided by the bytes.
pub fn kind(content_type: Option<&str>, body: &[u8]) -> Kind {
    let essence = content_type
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    let by_type = match essence.as_deref() {
        Some("text/html" | "application/xhtml+xml") => Some(Kind::Html),
        Some(essence) if essence == "application/json" || essence.ends_with("+json") => Some(Kind::Json),
        Some(essence)
            if essence.starts_with("text/")
                || essence.ends_with("+xml")
                || matches!(
                    essence,
                    "application/xml"
                        | "application/javascript"
                        | "application/ecmascript"
                        | "application/x-sh"
                        | "application/toml"
                        | "application/yaml"
                        | "application/x-yaml"
                        | "application/sql"
                        | "application/graphql"
                ) =>
        {
            Some(Kind::Text)
        }
        Some(essence) if essence.is_empty() || essence == "application/octet-stream" => None,
        Some(_) => Some(Kind::Binary),
        None => None,
    };
    match by_type {
        Some(Kind::Binary) => Kind::Binary,
        Some(kind) if std::str::from_utf8(body).is_ok() || kind == Kind::Html => kind,
        Some(_) => Kind::Binary,
        None if body.contains(&0) || std::str::from_utf8(body).is_err() => Kind::Binary,
        None => Kind::Text,
    }
}

/// The body as the model reads it, from a page at `base`.
pub fn render(kind: Kind, format: Format, body: &[u8], base: &Url) -> String {
    let text = String::from_utf8_lossy(body);
    if format != Format::Markdown {
        return text.into_owned();
    }
    match kind {
        Kind::Html => markdown(&text, base),
        Kind::Json => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
            .unwrap_or_else(|| text.into_owned()),
        Kind::Text | Kind::Binary => text.into_owned(),
    }
}

/// HTML as Markdown, without scripts, styles, navigation and footers, and
/// with links made absolute against `base`.
pub fn markdown(html: &str, base: &Url) -> String {
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "nav", "footer", "noscript", "template", "head"])
        .build();
    let text = converter.convert(html).unwrap_or_else(|_| html.to_string());
    absolute_links(&text, base)
}

/// `text` with the target of every Markdown link and image, `](target)`,
/// resolved against `base`.
fn absolute_links(text: &str, base: &Url) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("](") {
        let (before, after) = rest.split_at(index + 2);
        out.push_str(before);
        let end = after.find([')', ' ']).unwrap_or(after.len());
        let target = &after[..end];
        let absolute = !target.contains(':') || target.starts_with('/') || target.starts_with('?');
        if !target.is_empty() && !target.starts_with('#') && absolute {
            match base.join(target) {
                Ok(url) => out.push_str(&url.to_string()),
                Err(_) => out.push_str(target),
            }
        } else {
            out.push_str(target);
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// `text` cut to at most `max` bytes at a character boundary, with a note
/// of how much was cut.
pub fn truncate(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let cut = (0..=max).rev().find(|&index| text.is_char_boundary(index)).unwrap_or(0);
    format!(
        "{}\n\n[… {} more bytes cut; fetch a narrower URL or raise max_output_bytes …]",
        &text[..cut],
        text.len() - cut
    )
}

/// `bytes` as a size such as `48 KB`.
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://docs.rs/serde/latest/").unwrap()
    }

    #[test]
    fn kinds() {
        assert_eq!(kind(Some("text/html; charset=utf-8"), b"<p>"), Kind::Html);
        assert_eq!(kind(Some("application/problem+json"), b"{}"), Kind::Json);
        assert_eq!(kind(Some("text/plain"), b"hi"), Kind::Text);
        assert_eq!(kind(Some("text/plain"), &[0xff, 0xfe]), Kind::Binary);
        assert_eq!(kind(Some("image/png"), b"x"), Kind::Binary);
        assert_eq!(kind(None, b"plain"), Kind::Text);
        assert_eq!(kind(Some("application/octet-stream"), &[0, 1]), Kind::Binary);
    }

    #[test]
    fn html_becomes_markdown_with_absolute_links() {
        let html = "<html><head><title>t</title><style>p{}</style></head><body><nav>menu</nav>\
            <h1>Serde</h1><script>alert(1)</script><p>See <a href=\"../de/\">de</a> and \
            <a href=\"https://serde.rs/\">site</a> and <a href=\"#top\">top</a>.</p><footer>foot</footer></body></html>";
        let text = markdown(html, &base());
        assert!(text.contains("# Serde"), "{text}");
        assert!(text.contains("[de](https://docs.rs/serde/de/)"), "{text}");
        assert!(text.contains("[site](https://serde.rs/)"), "{text}");
        assert!(text.contains("[top](#top)"), "{text}");
        for gone in ["alert", "menu", "foot", "p{}"] {
            assert!(!text.contains(gone), "{gone} in {text}");
        }
    }

    #[test]
    fn json_is_pretty() {
        assert_eq!(
            render(Kind::Json, Format::Markdown, br#"{"a":1}"#, &base()),
            "{\n  \"a\": 1\n}"
        );
        assert_eq!(render(Kind::Json, Format::Text, br#"{"a":1}"#, &base()), r#"{"a":1}"#);
    }

    #[test]
    fn truncates_at_a_boundary() {
        assert_eq!(truncate("short".into(), 10), "short");
        let cut = truncate("ééé".into(), 3);
        assert!(cut.starts_with("é\n"), "{cut}");
        assert!(cut.contains("4 more bytes"), "{cut}");
    }
}
