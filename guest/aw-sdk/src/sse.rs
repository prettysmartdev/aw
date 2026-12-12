//! Server-sent events: the streaming format of most model APIs.
//!
//! [`Parser`] turns bytes, in chunks of any size, into [`Event`]s, following
//! the [HTML specification](https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation).

/// One server-sent event.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Event {
    /// The `event:` field; `message` when the event has none.
    pub event: String,
    /// The `data:` lines, joined with newlines.
    pub data: String,
}

impl Event {
    /// An event of type `event` carrying `data`, as a test feeds a stream
    /// mapper.
    ///
    /// ```
    /// let event = aw::sse::Event::new("ping", "{}");
    /// assert_eq!(event.event, "ping");
    /// ```
    pub fn new(event: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            event: event.into(),
            data: data.into(),
        }
    }
}

/// Parses a stream of server-sent events.
///
/// ```
/// let mut parser = aw::sse::Parser::default();
/// let mut events = parser.feed(b"event: ping\ndata: {\"a\"");
/// assert!(events.is_empty(), "the event is not complete yet");
/// events = parser.feed(b":1}\n\n");
/// assert_eq!(events[0].event, "ping");
/// assert_eq!(events[0].data, "{\"a\":1}");
/// ```
#[derive(Debug, Default)]
pub struct Parser {
    line: Vec<u8>,
    event: Option<String>,
    data: Option<String>,
    after_cr: bool,
}

impl Parser {
    /// Adds `bytes` and returns the events they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        for &byte in bytes {
            match byte {
                b'\n' if self.after_cr => self.after_cr = false,
                b'\n' | b'\r' => {
                    self.after_cr = byte == b'\r';
                    let line = std::mem::take(&mut self.line);
                    if let Some(event) = self.line_ended(&String::from_utf8_lossy(&line)) {
                        events.push(event);
                    }
                }
                _ => {
                    self.after_cr = false;
                    self.line.push(byte);
                }
            }
        }
        events
    }

    fn line_ended(&mut self, line: &str) -> Option<Event> {
        if line.is_empty() {
            let data = self.data.take();
            let event = self.event.take();
            return data.map(|data| Event {
                event: event.unwrap_or_else(|| "message".to_string()),
                data,
            });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_string()),
            },
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_in_chunks(text: &str, size: usize) -> Vec<Event> {
        let mut parser = Parser::default();
        text.as_bytes()
            .chunks(size)
            .flat_map(|chunk| parser.feed(chunk))
            .collect()
    }

    #[test]
    fn events_survive_any_chunking() {
        let text = "event: a\ndata: one\n\n: comment\ndata: two\ndata: lines\r\n\r\nevent: b\rdata:x\r\r";
        let expected = vec![
            Event {
                event: "a".into(),
                data: "one".into(),
            },
            Event {
                event: "message".into(),
                data: "two\nlines".into(),
            },
            Event {
                event: "b".into(),
                data: "x".into(),
            },
        ];
        for size in 1..text.len() {
            assert_eq!(parse_in_chunks(text, size), expected, "chunks of {size}");
        }
    }

    #[test]
    fn events_without_data_are_dropped() {
        assert!(parse_in_chunks("event: ping\n\n", 4).is_empty());
    }
}
