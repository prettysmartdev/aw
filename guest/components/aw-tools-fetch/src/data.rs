//! `data:` URLs, decoded without I/O.

use base64::Engine;

/// The media type and bytes of a `data:` URL's text after `data:`.
pub fn decode(rest: &str) -> Result<(String, Vec<u8>), String> {
    let (meta, payload) = rest.split_once(',').ok_or("a data: URL needs a `,` before its data")?;
    let (media, base64) = match meta.strip_suffix(";base64") {
        Some(media) => (media, true),
        None => (meta, false),
    };
    let media = if media.is_empty() {
        "text/plain;charset=US-ASCII".to_string()
    } else {
        media.to_string()
    };
    let bytes = percent_decode(payload)?;
    let bytes = if base64 {
        let text: String = String::from_utf8_lossy(&bytes)
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let engine = base64::engine::GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            base64::engine::GeneralPurposeConfig::new()
                .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
        );
        engine
            .decode(text)
            .map_err(|error| format!("the data: URL's base64 is invalid: {error}"))?
    } else {
        bytes
    };
    Ok((media, bytes))
}

/// `text` with `%XX` escapes decoded.
pub fn percent_decode(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or_else(|| {
                    format!(
                        "`{}` is not a valid %-escape",
                        text.get(index..index + 3).unwrap_or(&text[index..])
                    )
                })?;
            out.push(hex);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes() {
        assert_eq!(
            decode(",hi%20there").unwrap(),
            ("text/plain;charset=US-ASCII".into(), b"hi there".to_vec())
        );
        assert_eq!(
            decode("text/html;base64,PGI+aGk8L2I+").unwrap(),
            ("text/html".into(), b"<b>hi</b>".to_vec())
        );
        assert_eq!(decode(";base64,aGk").unwrap().1, b"hi".to_vec());
        assert!(decode("text/plain").is_err());
        assert!(decode(";base64,***").is_err());
        assert!(decode(",%zz").is_err());
    }
}
