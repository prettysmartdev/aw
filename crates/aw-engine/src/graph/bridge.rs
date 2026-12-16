//! Streams between hooks.
//!
//! Each hook has its own store, and a stream belongs to one store, so a stream
//! passed between hooks is piped through a bounded channel: a consumer in the
//! sending store feeds a producer in the receiving one. The channel's bound
//! carries backpressure across.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::channel::mpsc;
use futures::stream::{self, BoxStream};
use futures::{Sink, StreamExt};
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, Lift, Lower, Source, StreamConsumer, StreamProducer, StreamReader, StreamResult,
};

use crate::sandbox::HookCtx;

/// Items in flight between two hooks' stores.
const BUFFER: usize = 16;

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

    /// Waits for every item.
    pub(crate) async fn collect(self) -> Vec<T> {
        self.0.collect().await
    }
}

/// Pipes `reader`, a stream in `accessor`'s store, into a channel.
pub(crate) fn bridge<T>(accessor: &Accessor<HookCtx>, reader: StreamReader<T>) -> wasmtime::Result<Bridged<T>>
where
    T: Lift + Send + Sync + 'static,
{
    let (sender, receiver) = mpsc::channel(BUFFER);
    accessor.with(|store| reader.pipe(store, ChannelConsumer(sender)))?;
    Ok(Bridged(receiver.boxed()))
}

/// A stream in `accessor`'s store that yields what was bridged.
pub(crate) fn into_stream<T>(
    accessor: &Accessor<HookCtx>,
    bridged: Bridged<T>,
    call: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
) -> wasmtime::Result<StreamReader<T>>
where
    T: Lift + Lower + Send + Sync + 'static,
{
    accessor.with(|store| StreamReader::new(store, ItemProducer { items: bridged.0, call }))
}

struct ChannelConsumer<T>(mpsc::Sender<T>);

impl<T, D> StreamConsumer<D> for ChannelConsumer<T>
where
    T: Lift + Send + Sync + 'static,
{
    type Item = T;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        store: StoreContextMut<D>,
        mut source: Source<'_, T>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        match Pin::new(&mut self.0).poll_ready(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => return Poll::Pending,
        }
        let mut item = None;
        source.read(store, &mut item)?;
        if let Some(item) = item
            && Pin::new(&mut self.0).start_send(item).is_err()
        {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

struct ItemProducer<T> {
    items: BoxStream<'static, T>,
    /// A model call ends when the caller drains or drops its stream.
    call: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
}

impl<T, D> StreamProducer<D> for ItemProducer<T>
where
    T: Lower + Send + Sync + 'static,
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
                self.call = None;
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}
