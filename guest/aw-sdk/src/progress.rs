//! Per-call progress. The call owns the receiver, so even a handle saved
//! by a hook cannot send anything once that call has returned.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Poll, Waker};

use futures::channel::oneshot;

use crate::{Deadline, OutputStream, ToolProgress};

/// A cheap handle to a running call's live progress. Get it from
/// [`ToolCall::progress`](crate::ToolCall::progress). The default handle
/// ignores every update.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Progress {
    queue: Weak<Mutex<Queue>>,
}

#[derive(Default)]
pub(crate) struct Queue {
    items: VecDeque<(ToolProgress, Option<oneshot::Sender<()>>)>,
    reader: Option<Waker>,
}

impl Progress {
    pub(crate) fn channel() -> (Self, Arc<Mutex<Queue>>) {
        let queue = Arc::new(Mutex::new(Queue::default()));
        (
            Self {
                queue: Arc::downgrade(&queue),
            },
            queue,
        )
    }

    /// Reports output as it arrives, tagged by pipe.
    pub fn output(&self, stream: OutputStream, text: impl Into<String>) {
        self.send(|| ToolProgress::new().with_output(stream, text));
    }

    /// Reports a one-line description of the current work.
    pub fn status(&self, text: impl Into<String>) {
        self.send(|| ToolProgress::new().with_status(text));
    }

    /// Reports the fraction complete. Values are clamped to 0..=1. NaN is ignored.
    pub fn done(&self, done: f64) {
        if !done.is_nan() {
            self.send(|| ToolProgress::new().with_done(done));
        }
    }

    /// Reports how long the call may still run.
    pub fn deadline(&self, deadline: Deadline) {
        self.send(|| ToolProgress::new().with_deadline(deadline));
    }

    // Middleware can wait for each item to be read. It never needs to
    // coalesce downstream items, even if many are ready in the same poll.
    pub(crate) async fn forward(&self, item: ToolProgress) {
        let (taken, wait) = oneshot::channel();
        self.enqueue(|| item, Some(taken));
        let _ = wait.await;
    }

    fn send(&self, make: impl FnOnce() -> ToolProgress) {
        self.enqueue(make, None);
    }

    fn enqueue(&self, make: impl FnOnce() -> ToolProgress, taken: Option<oneshot::Sender<()>>) {
        let Some(queue) = self.queue.upgrade() else { return };
        let item = make();
        let wake = {
            let mut queue = queue.lock().unwrap_or_else(|error| error.into_inner());
            // A synchronous tool may produce a burst without yielding. Keep
            // its first reports separate and coalesce overflow into the tail.
            if taken.is_none()
                && queue.items.len() >= 16
                && let Some((last, None)) = queue.items.back_mut()
            {
                last.merge(item);
            } else {
                queue.items.push_back((item, taken));
            }
            queue.reader.take()
        };
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl Queue {
    pub(crate) async fn next(queue: &Mutex<Self>) -> ToolProgress {
        poll_fn(|cx| {
            let mut queue = queue.lock().unwrap_or_else(|error| error.into_inner());
            if let Some((item, taken)) = queue.items.pop_front() {
                drop(queue);
                if let Some(taken) = taken {
                    let _ = taken.send(());
                }
                Poll::Ready(item)
            } else {
                queue.reader = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }

    pub(crate) fn finish(queue: &Mutex<Self>) -> impl Iterator<Item = ToolProgress> {
        let mut queue = queue.lock().unwrap_or_else(|error| error.into_inner());
        std::mem::take(&mut queue.items).into_iter().map(|(item, _)| item)
    }
}

pub(crate) fn fraction(value: f64) -> Option<f64> {
    (!value.is_nan()).then(|| value.clamp(0.0, 1.0))
}

impl ToolProgress {
    /// Concatenate output in order, keeping at most 16 KiB of UTF-8.
    pub(crate) fn merge(&mut self, newer: Self) {
        if newer.status.is_some() {
            self.status = newer.status;
        }
        self.done = newer.done.or(self.done);
        self.deadline = newer.deadline.or(self.deadline);
        if !newer.ext.is_empty() {
            self.ext = newer.ext;
        }
        for chunk in newer.output {
            if chunk.text.is_empty() {
                continue;
            }
            if let Some(last) = self.output.last_mut()
                && last.stream == chunk.stream
            {
                last.text.push_str(&chunk.text);
            } else {
                self.output.push(chunk);
            }
        }
        let mut remaining = 16 * 1024;
        for (index, chunk) in self.output.iter_mut().enumerate().rev() {
            if chunk.text.len() >= remaining {
                let cut = chunk.text.ceil_char_boundary(chunk.text.len() - remaining);
                chunk.text.drain(..cut);
                self.output.drain(..index);
                break;
            }
            remaining -= chunk.text.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToolCall, ToolOutput};

    #[test]
    fn no_reader_means_no_work() {
        let (progress, queue) = Progress::channel();
        drop(queue);
        for progress in [progress, ToolCall::new("c", "tool", "{}").progress()] {
            progress.send(|| panic!("should not construct an item"));
            progress.status("ignored");
            progress.output(OutputStream::Stderr, "ignored");
            progress.deadline(Deadline::new(10, 20));
            progress.done(0.5);
        }
    }

    #[test]
    fn done_is_clamped_and_nan_is_not_sent() {
        let (progress, queue) = Progress::channel();
        for done in [-1.0, 0.25, f64::NAN, 2.0, f64::INFINITY] {
            progress.done(done);
        }
        let values: Vec<_> = Queue::finish(&queue).map(|item| item.done).collect();
        assert_eq!(values, [Some(0.0), Some(0.25), Some(1.0), Some(1.0)]);
    }

    #[test]
    fn merging_keeps_the_utf8_tail_and_pipe_order() {
        let mut item = ToolProgress::new();
        item.output
            .push(ToolOutput::new(OutputStream::Stdout, "é".repeat(8192)));
        let mut more = ToolProgress::new();
        more.output.push(ToolOutput::new(OutputStream::Stderr, "end"));
        item.merge(more);
        assert_eq!(
            item.output,
            [
                ToolOutput::new(OutputStream::Stdout, "é".repeat(8190)),
                ToolOutput::new(OutputStream::Stderr, "end"),
            ]
        );
    }

    #[test]
    fn live_handles_are_local_and_do_not_change_the_serialized_call() {
        let mut call = ToolCall::new("c", "tool", "{}");
        let original = call.clone();
        let (progress, queue) = Progress::channel();
        call.progress = progress;
        call.progress().status("private");
        assert_eq!(call, original);
        assert_eq!(
            serde_json::to_string(&call).unwrap(),
            serde_json::to_string(&original).unwrap()
        );
        assert_eq!(Queue::finish(&queue).count(), 1);
    }
}
