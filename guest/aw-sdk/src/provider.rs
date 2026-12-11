//! Helpers for model hooks that call an HTTP provider: streaming a
//! response's server-sent events as model events, and encoding images.
//!
//! The `aw-provider-anthropic` and `aw-provider-openai` crates build their
//! clients on these.

use crate::http::{EventStream, HttpError};
use crate::sse::Event;
use crate::{Error, Events, ModelEvent};

/// Turns one provider's server-sent events into model events.
pub trait Mapper: 'static {
    /// The model events `event` produces, in order.
    fn map(&mut self, event: &Event) -> Vec<ModelEvent>;

    /// Whether the response is complete.
    fn is_finished(&self) -> bool;

    /// The events for a body that ended before the response was complete.
    fn cut_off(&mut self) -> Vec<ModelEvent>;
}

/// The events of `stream`, mapped by `mapper` as they arrive. Stops after
/// the first error, or when `mapper` says the response is complete.
pub fn stream(mut stream: EventStream, mut mapper: impl Mapper) -> Events {
    let (mut sender, events) = Events::channel();
    crate::spawn(async move {
        while !mapper.is_finished() {
            let mapped = match stream.next().await {
                Ok(Some(event)) => mapper.map(&event),
                Ok(None) => mapper.cut_off(),
                Err(error) => vec![ModelEvent::Error(cut_off(error))],
            };
            let ended = mapped.iter().any(|event| matches!(event, ModelEvent::Error(_)));
            for event in mapped {
                if sender.send(event).await.is_err() {
                    return;
                }
            }
            if ended {
                return;
            }
        }
    });
    events
}

/// The error for a response body that failed while streaming.
fn cut_off(error: HttpError) -> Error {
    match Error::from(error) {
        Error::Backend(message) => Error::Unavailable(message),
        other => other,
    }
}

/// `bytes` in standard base64, padded.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"hello"), "aGVsbG8=");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }
}
