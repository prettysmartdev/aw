//! Streams and futures between hooks.
//!
//! Each hook has its own store, and a stream or future belongs to one store,
//! so one passed between hooks is piped through a channel: a consumer in the
//! sending store feeds a producer in the receiving one. A stream's channel is
//! bounded, and its bound carries backpressure across: a hook that writes
//! faster than the other reads waits, and the host never holds more than
//! [`BUFFER`] items for it.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures::channel::mpsc;
use futures::stream::{self, BoxStream};
use futures::{Sink, StreamExt};
use tokio::sync::oneshot;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureConsumer, FutureReader, Lift, Lower, Source, StreamConsumer, StreamProducer,
    StreamReader, StreamResult,
};

use crate::bindings::types::{HookError, ModelEvent, ToolProgress};
use crate::calls::{Cancelled, Forwarded};
use crate::held::{Held, Holding};
use crate::sandbox::HookCtx;
use crate::weight::{mebibytes, weight};

/// Items in flight between two hooks' stores.
const BUFFER: usize = 16;

/// The most output, in bytes, one progress item carries between hooks.
pub(crate) const MAX_PROGRESS_OUTPUT: usize = 16 * 1024;

/// The most the events of one stream weigh when the host keeps them all:
/// a completion read whole ([`LiveHook::complete`](crate::LiveHook)), or a
/// rendered stream that stack ends record.
pub(crate) const MAX_COLLECTED: usize = 64 << 20;

/// What marks where a progress item was cut.
const CUT: &str = "…";

/// Items on their way into a store, to be turned into a stream there with
/// [`into_stream`].
pub(crate) struct Bridged<T>(BoxStream<'static, T>);

impl<T: Send + 'static> Bridged<T> {
    /// Items that are all known up front.
    pub(crate) fn from_items(items: Vec<T>) -> Self {
        Self(stream::iter(items).boxed())
    }

    /// The same items, each shown to `inspect` as it passes.
    pub(crate) fn inspect(self, inspect: impl FnMut(&T) + Send + 'static) -> Self {
        Self(self.0.inspect(inspect).boxed())
    }

    /// The same items, with `ended` called when a reader reaches their end;
    /// never when the stream is dropped before it.
    pub(crate) fn on_end(self, ended: impl FnOnce() + Send + 'static) -> Self {
        let mut ended = Some(ended);
        let end = stream::poll_fn(move |_| {
            if let Some(ended) = ended.take() {
                ended();
            }
            Poll::Ready(None)
        });
        Self(self.0.chain(end).boxed())
    }

    /// Waits for every item.
    #[cfg(test)]
    pub(crate) async fn collect(self) -> Vec<T> {
        self.0.collect().await
    }

    /// Reads the stream to its end, keeping nothing.
    pub(crate) async fn drain(mut self) {
        while self.0.next().await.is_some() {}
    }

    /// Waits for the next item; `None` once the stream ended.
    pub(crate) async fn next(&mut self) -> Option<T> {
        self.0.next().await
    }

    /// What `receiver` yields, until `stop` resolves: the stream then ends
    /// once it has given what was sent before, even if the sender is kept.
    /// `held` is dropped with the stream, so its owner learns that nobody
    /// reads any more.
    pub(crate) fn relayed(mut receiver: mpsc::Receiver<T>, mut stop: Cancelled, held: impl Send + 'static) -> Self {
        let mut stopped = false;
        let items = stream::poll_fn(move |cx| {
            let _held = &held;
            if stopped {
                return Poll::Ready(None);
            }
            match receiver.poll_next_unpin(cx) {
                Poll::Pending if stop.poll_fired(cx) => {
                    // What was sent before the stop is in the channel by
                    // now; anything later is not wanted.
                    stopped = true;
                    match receiver.poll_next_unpin(cx) {
                        Poll::Ready(Some(item)) => {
                            stopped = false;
                            Poll::Ready(Some(item))
                        }
                        _ => Poll::Ready(None),
                    }
                }
                polled => polled,
            }
        });
        Self(items.boxed())
    }
}

/// The stream was more than the host keeps of one.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TooMuch;

impl TooMuch {
    /// What the hook that sent the stream, or whoever reads it, is told.
    pub(crate) fn error(self) -> HookError {
        HookError::Failed(format!(
            "the stream's events weigh more than {} MiB, the most aw keeps of one stream",
            mebibytes(MAX_COLLECTED)
        ))
    }
}

impl<T: Send + serde::Serialize + 'static> Bridged<T> {
    /// Waits for every item, as long as they weigh at most `max` together.
    /// Past that the rest of the stream is not read: it is dropped, and
    /// the items read so far are returned as the error.
    pub(crate) async fn collect_within(mut self, max: usize) -> Result<Vec<T>, (Vec<T>, TooMuch)> {
        let mut items = Vec::new();
        let mut room = max;
        while let Some(item) = self.0.next().await {
            match room.checked_sub(weight(&item)) {
                Some(left) => room = left,
                None => return Err((items, TooMuch)),
            }
            items.push(item);
        }
        Ok(items)
    }
}

/// The two ends of the channel a stream is relayed through.
pub(crate) fn channel<T>() -> (mpsc::Sender<T>, mpsc::Receiver<T>) {
    mpsc::channel(BUFFER)
}

/// Pipes `reader`, a stream of model events in `accessor`'s store, into a
/// channel.
///
/// What waits in the channel was lifted out of the hook that writes the
/// stream, so it is counted against that hook ([`Held::relay`]): an event
/// over its bound, or one more than the hook may have waiting, does not
/// cross. The reader gets an `error` event saying so in its place, the
/// stream ends there, and the writer finds it dropped.
pub(crate) fn bridge(
    accessor: &Accessor<HookCtx>,
    reader: StreamReader<ModelEvent>,
) -> wasmtime::Result<Bridged<ModelEvent>> {
    let (sender, receiver) = mpsc::channel(BUFFER);
    accessor.with(|mut store| {
        let held = Arc::clone(&store.data_mut().held);
        reader.pipe(
            store,
            EventConsumer {
                sender: Some(sender),
                held,
            },
        )
    })?;
    // An event stops counting when it leaves the channel: it is then
    // lowered into the reading hook, or kept under a bound of its own.
    Ok(Bridged(receiver.map(|(event, _holding)| event).boxed()))
}

/// A stream in `accessor`'s store that yields what was bridged. `during` is
/// dropped when the stream is drained or dropped: what a call that returns
/// the stream holds until the stream is over.
pub(crate) fn into_stream<T, H>(
    accessor: &Accessor<HookCtx>,
    bridged: Bridged<T>,
    during: H,
) -> wasmtime::Result<StreamReader<T>>
where
    T: Lift + Lower + Send + Sync + 'static,
    H: Send + Sync + Unpin + 'static,
{
    accessor.with(|store| {
        StreamReader::new(
            store,
            ItemProducer {
                items: bridged.0,
                during: Some(during),
            },
        )
    })
}

/// Pipes `reader`, a future in `accessor`'s store, out of it: the receiver
/// gets the value the hook settles the future with, or an error when the
/// hook drops the future unsettled.
pub(crate) fn settle<T>(
    accessor: &Accessor<HookCtx>,
    reader: FutureReader<T>,
    in_flight: Forwarded,
) -> wasmtime::Result<oneshot::Receiver<T>>
where
    T: Lift + Send + Sync + 'static,
{
    let (sender, receiver) = oneshot::channel();
    accessor.with(|store| reader.pipe(store, Settle(Some((sender, in_flight)))))?;
    Ok(receiver)
}

/// A future in `accessor`'s store that settles with what `value` resolves
/// to. `value` is polled only while the hook reads the future, and dropped
/// when the hook drops it.
pub(crate) fn into_future<T>(
    accessor: &Accessor<HookCtx>,
    value: impl Future<Output = T> + Send + 'static,
) -> wasmtime::Result<FutureReader<T>>
where
    T: Lift + Lower + Send + Sync + 'static,
{
    accessor.with(|store| FutureReader::new(store, async move { wasmtime::error::Ok(value.await) }))
}

/// Pipes `reader`, the progress stream of a tool call in `accessor`'s
/// store, into `sender`, each item cut to its bounds ([`cap`]).
///
/// Until `stop` resolves the hook is never told its stream was dropped: a
/// reader that stopped reading only means nobody shows the progress, so the
/// items are taken and discarded. Once `stop` resolves (the call was
/// cancelled, or is over) every write is answered `dropped`, also a
/// zero-length one, which a hook keeps pending to learn exactly that.
pub(crate) fn relay_progress(
    accessor: &Accessor<HookCtx>,
    reader: StreamReader<ToolProgress>,
    sender: mpsc::Sender<ToolProgress>,
    stop: Cancelled,
) -> wasmtime::Result<()> {
    accessor.with(|store| {
        reader.pipe(
            store,
            ProgressConsumer {
                sender: Some(sender),
                stop,
            },
        )
    })
}

/// `progress` within the bounds of one item: output over
/// [`MAX_PROGRESS_OUTPUT`] bytes is cut, keeping the tail and marking the
/// cut with `…`; a status over the same size is cut too, keeping its head,
/// and so is `ext`, by dropping each entry that no longer fits. The host
/// judges nothing else about an item.
pub(crate) fn cap(mut progress: ToolProgress) -> ToolProgress {
    // Empty chunks cost space in the relay even though they cost no text
    // bytes. Release excess capacity before the item can sit in the queue.
    progress.output.retain(|output| !output.text.is_empty());
    let total = progress
        .output
        .iter()
        .fold(0usize, |n, output| n.saturating_add(output.text.len()));
    if total > MAX_PROGRESS_OUTPUT {
        let mut room = MAX_PROGRESS_OUTPUT - CUT.len();
        let mut kept = Vec::new();
        for mut output in progress.output.into_iter().rev() {
            if output.text.len() <= room {
                room -= output.text.len();
                kept.push(output);
                continue;
            }
            // The cut falls in this chunk: keep its end, from a character
            // boundary, and drop everything before it.
            let mut start = output.text.len() - room;
            while !output.text.is_char_boundary(start) {
                start += 1;
            }
            output.text = format!("{CUT}{}", &output.text[start..]);
            kept.push(output);
            break;
        }
        kept.reverse();
        progress.output = kept;
    }
    progress.output.shrink_to_fit();
    if let Some(status) = &mut progress.status
        && status.len() > MAX_PROGRESS_OUTPUT
    {
        let mut end = MAX_PROGRESS_OUTPUT - CUT.len();
        while !status.is_char_boundary(end) {
            end -= 1;
        }
        status.truncate(end);
        status.push_str(CUT);
        status.shrink_to_fit();
    }
    let mut room = MAX_PROGRESS_OUTPUT;
    progress.ext.retain(|(key, value)| {
        let size = key.len().saturating_add(value.len()).max(1);
        let fits = size <= room;
        if fits {
            room -= size;
        }
        fits
    });
    progress.ext.shrink_to_fit();
    progress
}

/// Sends the value a hook settles a future with out of its store.
struct Settle<T>(Option<(oneshot::Sender<T>, Forwarded)>);

impl<T, D> FutureConsumer<D> for Settle<T>
where
    T: Lift + Send + Sync + 'static,
{
    type Item = T;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<D>,
        mut source: Source<'_, T>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<()>> {
        let mut item = None;
        source.read(store, &mut item)?;
        if let (Some(item), Some((sender, forwarded))) = (item, self.0.take()) {
            drop(forwarded);
            let _ = sender.send(item);
        }
        Poll::Ready(Ok(()))
    }
}

/// Feeds a tool call's progress into its channel; see [`relay_progress`].
struct ProgressConsumer {
    /// `None` once the other end stopped reading: items are discarded.
    sender: Option<mpsc::Sender<ToolProgress>>,
    stop: Cancelled,
}

impl<D> StreamConsumer<D> for ProgressConsumer {
    type Item = ToolProgress;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<D>,
        mut source: Source<'_, ToolProgress>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if self.stop.poll_fired(cx) {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        if source.remaining(&mut store)? == 0 {
            // A zero-length write asks whether the call is still wanted. It
            // is: the answer comes when that changes, and `stop` wakes us.
            return if finish {
                Poll::Ready(Ok(StreamResult::Cancelled))
            } else {
                Poll::Pending
            };
        }
        if let Some(sender) = &mut self.sender {
            match Pin::new(sender).poll_ready(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(_)) => self.sender = None,
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            }
        }
        let mut item = None;
        source.read(store, &mut item)?;
        if let (Some(item), Some(sender)) = (item, &mut self.sender)
            && Pin::new(sender).start_send(cap(item)).is_err()
        {
            self.sender = None;
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// Feeds a hook's model events into their channel; see [`bridge`].
struct EventConsumer {
    /// `None` once the stream is over for the reader: it stopped reading,
    /// or an event did not cross.
    sender: Option<mpsc::Sender<(ModelEvent, Option<Holding>)>>,
    held: Arc<Held>,
}

impl<D> StreamConsumer<D> for EventConsumer {
    type Item = ModelEvent;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<D>,
        mut source: Source<'_, ModelEvent>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let Some(sender) = &mut self.sender else {
            return Poll::Ready(Ok(StreamResult::Dropped));
        };
        match Pin::new(sender).poll_ready(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
        }
        let mut item = None;
        source.read(store, &mut item)?;
        let Some(item) = item else {
            return Poll::Ready(Ok(StreamResult::Completed));
        };
        let (item, over) = match self.held.relay(&item) {
            Ok(holding) => ((item, Some(holding)), false),
            Err(error) => ((ModelEvent::Error(error), None), true),
        };
        let sent = self
            .sender
            .as_mut()
            .is_some_and(|sender| Pin::new(sender).start_send(item).is_ok());
        if over || !sent {
            // Dropping the sender ends the reader's stream after what was
            // sent; the writer is told at its next write.
            self.sender = None;
        }
        if sent {
            Poll::Ready(Ok(StreamResult::Completed))
        } else {
            Poll::Ready(Ok(StreamResult::Dropped))
        }
    }
}

struct ItemProducer<T, H> {
    items: BoxStream<'static, T>,
    /// Held until the stream is drained or dropped: a model call ends
    /// then, not when it returns its stream.
    during: Option<H>,
}

impl<T, H, D> StreamProducer<D> for ItemProducer<T, H>
where
    T: Lower + Send + Sync + 'static,
    H: Send + Sync + Unpin + 'static,
{
    type Item = T;
    type Buffer = Option<T>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, T, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match self.items.poll_next_unpin(cx) {
            Poll::Ready(Some(item)) => {
                destination.set_buffer(Some(item));
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(None) => {
                self.during = None;
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;

    use super::*;
    use crate::bindings::types::{OutputStream, ToolOutput};
    use crate::calls::stop;

    fn output(stream: OutputStream, text: impl Into<String>) -> ToolOutput {
        ToolOutput {
            stream,
            text: text.into(),
        }
    }

    fn progress(output: Vec<ToolOutput>) -> ToolProgress {
        ToolProgress {
            output,
            status: None,
            done: None,
            deadline: None,
            ext: Vec::new(),
        }
    }

    fn size(progress: &ToolProgress) -> usize {
        progress.output.iter().map(|output| output.text.len()).sum()
    }

    #[test]
    fn an_item_within_the_bound_crosses_unchanged() {
        let mut item = progress(vec![
            output(OutputStream::Stdout, "a".repeat(MAX_PROGRESS_OUTPUT - 5)),
            output(OutputStream::Stderr, "12345"),
        ]);
        item.status = Some("12/40 tests".to_string());
        item.done = Some(0.3);
        item.ext = vec![("k".to_string(), "v".to_string())];
        assert_eq!(cap(item.clone()), item);
        assert_eq!(cap(progress(Vec::new())), progress(Vec::new()));
    }

    #[test]
    fn output_over_the_bound_keeps_its_tail_marked_with_an_ellipsis() {
        let text: String = (0..40_000).map(|n| char::from(b'a' + (n % 26) as u8)).collect();
        let cut = cap(progress(vec![output(OutputStream::Stdout, text.clone())]));
        assert_eq!(size(&cut), MAX_PROGRESS_OUTPUT);
        let kept = cut.output[0].text.strip_prefix('…').expect("the cut is marked");
        assert!(text.ends_with(kept), "the tail is what is kept");
        assert_eq!(cut.output[0].stream, OutputStream::Stdout);
    }

    #[test]
    fn the_cut_drops_whole_chunks_from_the_start_and_keeps_each_pipe() {
        let cut = cap(progress(vec![
            output(OutputStream::Stdout, "x".repeat(20_000)),
            output(OutputStream::Stderr, "warning\n"),
            output(OutputStream::Stdout, "y".repeat(10_000)),
            output(OutputStream::Stderr, "z".repeat(10_000)),
        ]));
        assert!(size(&cut) <= MAX_PROGRESS_OUTPUT);
        let streams: Vec<_> = cut.output.iter().map(|output| output.stream).collect();
        assert_eq!(streams, [OutputStream::Stdout, OutputStream::Stderr]);
        assert!(cut.output[0].text.starts_with('…'));
        assert!(cut.output[0].text.ends_with('y'));
        assert_eq!(cut.output[1].text, "z".repeat(10_000));
    }

    #[test]
    fn a_cut_between_chunks_is_still_marked() {
        let room = MAX_PROGRESS_OUTPUT - CUT.len();
        let cut = cap(progress(vec![
            output(OutputStream::Stderr, "dropped"),
            output(OutputStream::Stdout, "k".repeat(room)),
        ]));
        assert_eq!(cut.output[0], output(OutputStream::Stderr, "…"));
        assert_eq!(cut.output[1].text.len(), room);
        assert_eq!(size(&cut), MAX_PROGRESS_OUTPUT);
    }

    #[test]
    fn the_cut_never_splits_a_character() {
        for lead in 0..4 {
            let text = format!("{}{}", "a".repeat(lead), "é".repeat(20_000));
            let cut = cap(progress(vec![output(OutputStream::Stdout, text)]));
            assert!(size(&cut) <= MAX_PROGRESS_OUTPUT);
            let kept = cut.output[0].text.strip_prefix('…').expect("marked");
            assert!(kept.chars().all(|c| c == 'é'), "lead {lead}");
            assert!(kept.len() >= MAX_PROGRESS_OUTPUT - CUT.len() - 1);
        }
    }

    #[test]
    fn empty_entries_and_discarded_allocations_cannot_fill_the_relay() {
        let mut item = progress(vec![output(OutputStream::Stdout, ""); 4 * MAX_PROGRESS_OUTPUT]);
        item.output.push(output(OutputStream::Stderr, "end"));
        item.ext = vec![Default::default(); 4 * MAX_PROGRESS_OUTPUT];
        item.status = Some("x".repeat(4 * MAX_PROGRESS_OUTPUT));
        let item = cap(item);
        assert_eq!(item.output, [output(OutputStream::Stderr, "end")]);
        assert!(item.output.capacity() <= MAX_PROGRESS_OUTPUT);
        assert!(item.ext.capacity() <= MAX_PROGRESS_OUTPUT);
        assert!(item.status.unwrap().capacity() <= MAX_PROGRESS_OUTPUT);
    }

    #[test]
    fn a_huge_status_and_ext_are_cut_too() {
        let mut item = progress(Vec::new());
        item.status = Some("é".repeat(MAX_PROGRESS_OUTPUT));
        item.ext = vec![
            ("small".to_string(), "kept".to_string()),
            ("huge".to_string(), "x".repeat(MAX_PROGRESS_OUTPUT)),
            ("later".to_string(), "kept".to_string()),
        ];
        let cut = cap(item);
        let status = cut.status.expect("still there");
        assert!(status.len() <= MAX_PROGRESS_OUTPUT);
        assert!(status.starts_with('é') && status.ends_with('…'));
        let keys: Vec<_> = cut.ext.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["small", "later"]);
    }

    #[tokio::test]
    async fn a_relayed_stream_ends_at_the_stop_after_what_was_sent_before() {
        let (mut sender, receiver) = channel::<u32>();
        let (stop, stopped) = stop();
        let mut relayed = Bridged::relayed(receiver, stopped, ());
        sender.try_send(1).unwrap();
        assert_eq!(relayed.next().await, Some(1));
        assert!(relayed.next().now_or_never().is_none(), "open while the call runs");
        sender.try_send(2).unwrap();
        sender.try_send(3).unwrap();
        drop(stop);
        // The sender is still held, as by a hook that never ends its
        // stream: the stop ends it all the same.
        assert_eq!(relayed.next().await, Some(2));
        assert_eq!(relayed.next().await, Some(3));
        assert_eq!(relayed.next().await, None);
        assert_eq!(relayed.next().await, None);
        assert!(sender.try_send(4).is_ok() || sender.is_closed());
    }

    #[tokio::test]
    async fn a_relayed_stream_ends_when_its_sender_is_dropped() {
        let (mut sender, receiver) = channel::<u32>();
        let (_stop, stopped) = stop();
        let relayed = Bridged::relayed(receiver, stopped, ());
        sender.try_send(7).unwrap();
        drop(sender);
        assert_eq!(relayed.collect().await, [7]);
    }

    #[tokio::test]
    async fn a_stream_is_kept_whole_only_within_a_bound() {
        let events = |count: usize| {
            Bridged::from_items(
                (0..count)
                    .map(|n| ModelEvent::TextDelta(n.to_string().repeat(100)))
                    .collect(),
            )
        };
        let one = weight(&ModelEvent::TextDelta("0".repeat(100)));
        assert_eq!(events(5).collect_within(5 * one).await.map(|kept| kept.len()), Ok(5));
        let (kept, too_much) = events(5).collect_within(5 * one - 1).await.unwrap_err();
        assert_eq!(kept.len(), 4, "what was read before the bound is returned");
        assert_eq!(
            too_much.error(),
            HookError::Failed(
                "the stream's events weigh more than 64 MiB, the most aw keeps of one stream".to_string()
            )
        );
    }

    #[tokio::test]
    async fn a_drained_stream_is_read_to_its_end_and_nothing_is_kept() {
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&seen);
        let events = Bridged::from_items(vec![ModelEvent::TextDelta("x".to_string()); 1000])
            .inspect(move |_| _ = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
        events.drain().await;
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1000);
    }

    #[tokio::test]
    async fn the_relay_holds_only_a_bounded_number_of_items() {
        let (mut sender, _receiver) = channel::<u32>();
        let mut accepted = 0;
        while sender.try_send(accepted).is_ok() {
            accepted += 1;
            assert!(accepted <= 1024, "the channel is unbounded");
        }
        assert!(accepted as usize <= BUFFER + 1, "{accepted}");
    }

    #[tokio::test]
    async fn dropping_a_relayed_stream_drops_what_it_held() {
        let (_sender, receiver) = channel::<u32>();
        let (_stop, stopped) = stop();
        let held = std::sync::Arc::new(());
        let relayed = Bridged::relayed(receiver, stopped, std::sync::Arc::clone(&held));
        assert_eq!(std::sync::Arc::strong_count(&held), 2);
        drop(relayed);
        assert_eq!(std::sync::Arc::strong_count(&held), 1);
    }
}
