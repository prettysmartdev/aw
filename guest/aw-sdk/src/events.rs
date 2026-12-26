//! [`Events`]: the stream of a completion, as a model returns it and an output
//! hook renders it.

use std::collections::VecDeque;
use std::pin::pin;
use std::time::Duration;

use futures::channel::mpsc;
use futures::future::{Either, select};
use futures::stream::LocalBoxStream;
use futures::{SinkExt, Stream, StreamExt};
use wit_bindgen::{StreamReader, StreamResult, StreamWriter};

use crate::Error;
use crate::bindings::types as wit;
use crate::types::ModelEvent;

/// How many events a channel holds before [`EventSender::send`] waits.
const CHANNEL_BUFFER: usize = 16;

/// How often the maker of events on demand checks that the reader is still
/// there while the next event is not ready.
const READER_CHECK: Duration = Duration::from_millis(100);

/// The events of one completion, in order.
///
/// A model hook returns them; a driver assembles them with
/// [`driver::render`](crate::driver::render), and an output hook reads them
/// with [`Events::next`].
/// Dropping `Events` tells the producer to stop, which ends the provider's
/// response.
///
/// ```
/// use aw::{Events, ModelEvent, StopReason};
///
/// # futures::executor::block_on(async {
/// let mut events = Events::new([ModelEvent::TextDelta("hi".into()), ModelEvent::Stop(StopReason::EndTurn)]);
/// assert_eq!(events.next().await, Some(ModelEvent::TextDelta("hi".into())));
/// # });
/// ```
pub struct Events {
    buffered: VecDeque<ModelEvent>,
    source: Source,
}

enum Source {
    Stream(StreamReader<wit::ModelEvent>),
    Channel(mpsc::Receiver<ModelEvent>),
    OnDemand(LocalBoxStream<'static, ModelEvent>),
    Done,
}

/// Sends events into the [`Events`] made with [`Events::channel`].
pub struct EventSender(mpsc::Sender<ModelEvent>);

/// The reader of a stream of events has gone: stop producing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

impl Events {
    /// A fixed list of events.
    pub fn new(events: impl IntoIterator<Item = ModelEvent>) -> Self {
        Self {
            buffered: events.into_iter().collect(),
            source: Source::Done,
        }
    }

    /// A completion that failed before it started.
    pub fn failed(error: Error) -> Self {
        Self::new([ModelEvent::Error(error)])
    }

    /// Events produced by a task: send them through the [`EventSender`],
    /// usually from a task started with [`crate::spawn`].
    ///
    /// ```no_run
    /// use aw::{Events, ModelEvent, StopReason};
    ///
    /// let (mut sender, events) = Events::channel();
    /// aw::spawn(async move {
    ///     for word in ["one ", "two"] {
    ///         if sender.send(ModelEvent::TextDelta(word.into())).await.is_err() {
    ///             return; // the reader stopped listening
    ///         }
    ///     }
    ///     let _ = sender.send(ModelEvent::Stop(StopReason::EndTurn)).await;
    /// });
    /// # drop(events);
    /// ```
    pub fn channel() -> (EventSender, Events) {
        let (sender, receiver) = mpsc::channel(CHANNEL_BUFFER);
        let events = Self {
            buffered: VecDeque::new(),
            source: Source::Channel(receiver),
        };
        (EventSender(sender), events)
    }

    /// Events made on demand: `events` is polled for the next one only once
    /// the reader has taken the one before, and is dropped, with the work it
    /// has under way, soon after the reader stops listening, also while no
    /// event is ready. For middleware that acts between two events and must
    /// not go on for a reader that has gone; [`Events::channel`] is simpler
    /// where that does not matter.
    ///
    /// ```
    /// use aw::{Events, ModelEvent, StopReason};
    /// use futures::StreamExt;
    ///
    /// # futures::executor::block_on(async {
    /// let words = futures::stream::iter(["one ", "two"]).map(|word| ModelEvent::TextDelta(word.into()));
    /// let stop = futures::stream::once(async { ModelEvent::Stop(StopReason::EndTurn) });
    /// let events = Events::on_demand(words.chain(stop));
    /// assert_eq!(events.text().await.unwrap(), "one two");
    /// # });
    /// ```
    pub fn on_demand(events: impl Stream<Item = ModelEvent> + 'static) -> Self {
        Self {
            buffered: VecDeque::new(),
            source: Source::OnDemand(events.boxed_local()),
        }
    }

    /// The next event, or `None` when the completion has ended.
    pub async fn next(&mut self) -> Option<ModelEvent> {
        if let Some(event) = self.buffered.pop_front() {
            return Some(event);
        }
        let event = match &mut self.source {
            Source::Stream(reader) => reader.next().await.map(Into::into),
            Source::Channel(receiver) => receiver.next().await,
            Source::OnDemand(events) => events.next().await,
            Source::Done => None,
        };
        if event.is_none() {
            self.source = Source::Done;
        }
        event
    }

    /// The completion's text, once it has ended, for a hook that asks a
    /// model something and needs only the answer. Fails with the
    /// completion's error, and with [`Error::Unavailable`] when the events
    /// end without a [`ModelEvent::Stop`]: the answer was cut short.
    ///
    /// ```
    /// use aw::{Events, ModelEvent, StopReason};
    ///
    /// # futures::executor::block_on(async {
    /// let events = Events::new([
    ///     ModelEvent::TextDelta("Hello, ".into()),
    ///     ModelEvent::TextDelta("world.".into()),
    ///     ModelEvent::Stop(StopReason::EndTurn),
    /// ]);
    /// assert_eq!(events.text().await.unwrap(), "Hello, world.");
    /// # });
    /// ```
    pub async fn text(mut self) -> Result<String, Error> {
        let mut text = String::new();
        let mut stopped = false;
        while let Some(event) = self.next().await {
            match event {
                ModelEvent::TextDelta(delta) => text.push_str(&delta),
                ModelEvent::Stop(_) => stopped = true,
                ModelEvent::Error(error) => return Err(error),
                _ => {}
            }
        }
        if !stopped {
            return Err(Error::Unavailable("the model's answer ended early".to_string()));
        }
        Ok(text)
    }

    /// The next event, without taking it.
    pub async fn peek(&mut self) -> Option<&ModelEvent> {
        if self.buffered.is_empty() {
            let event = self.next().await?;
            self.buffered.push_back(event);
        }
        self.buffered.front()
    }

    pub(crate) fn from_reader(reader: StreamReader<wit::ModelEvent>) -> Self {
        Self {
            buffered: VecDeque::new(),
            source: Source::Stream(reader),
        }
    }

    /// The events as a WIT stream made by `new_stream`, which must use the
    /// stream type of the function they are passed to or returned from.
    pub(crate) fn into_reader(
        self,
        new_stream: fn() -> (StreamWriter<wit::ModelEvent>, StreamReader<wit::ModelEvent>),
    ) -> StreamReader<wit::ModelEvent> {
        let Events { buffered, source } = self;
        if buffered.is_empty()
            && let Source::Stream(reader) = source
        {
            return reader;
        }
        let (mut writer, reader) = new_stream();
        crate::spawn(async move {
            let on_demand = matches!(source, Source::OnDemand(_));
            let mut rest = Events { buffered, source };
            loop {
                let event = if on_demand {
                    while_read(&mut writer, rest.next()).await.flatten()
                } else {
                    rest.next().await
                };
                let Some(event) = event else { return };
                if writer.write_one(event.into()).await.is_some() {
                    return;
                }
            }
        });
        reader
    }
}

/// What `work` resolves to, or `None` once the reader of `writer` has gone.
/// A write of nothing says whether it has.
async fn while_read<T>(writer: &mut StreamWriter<wit::ModelEvent>, work: impl Future<Output = T>) -> Option<T> {
    let mut work = pin!(work);
    loop {
        let wait = pin!(crate::sleep(READER_CHECK));
        if let Either::Left((done, _)) = select(work.as_mut(), wait).await {
            return Some(done);
        }
        let mut check = pin!(writer.write(Vec::new()));
        match select(work.as_mut(), check.as_mut()).await {
            Either::Left((done, _)) => {
                let gone = matches!(check.as_mut().cancel().0, StreamResult::Dropped);
                return (!gone).then_some(done);
            }
            Either::Right(((StreamResult::Dropped, _), _)) => return None,
            Either::Right(_) => {}
        }
    }
}

impl EventSender {
    /// Sends `event`, waiting while the reader is behind. Fails once the
    /// reader has gone.
    pub async fn send(&mut self, event: ModelEvent) -> Result<(), Closed> {
        self.0.send(event).await.map_err(|_| Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{StopReason, ToolCall};

    #[test]
    fn peek_keeps_the_event() {
        futures::executor::block_on(async {
            let mut events = Events::new([ModelEvent::TextDelta("a".into()), ModelEvent::Stop(StopReason::EndTurn)]);
            assert_eq!(events.peek().await, Some(&ModelEvent::TextDelta("a".into())));
            assert_eq!(events.next().await, Some(ModelEvent::TextDelta("a".into())));
            assert_eq!(events.next().await, Some(ModelEvent::Stop(StopReason::EndTurn)));
            assert_eq!(events.next().await, None);
        });
    }

    #[test]
    fn text_is_the_answer_of_a_model_that_stopped() {
        futures::executor::block_on(async {
            let events = Events::new([
                ModelEvent::TextDelta("a".into()),
                ModelEvent::ToolCall(ToolCall::new("1", "read_file", "{}")),
                ModelEvent::TextDelta("b".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ]);
            assert_eq!(events.text().await, Ok("ab".to_string()));
        });
    }

    #[test]
    fn text_fails_when_the_events_end_without_a_stop() {
        futures::executor::block_on(async {
            let call = ModelEvent::ToolCall(ToolCall::new("1", "read_file", "{}"));
            for events in [
                vec![],
                vec![ModelEvent::TextDelta("a".into())],
                vec![ModelEvent::TextDelta("a".into()), call],
            ] {
                assert_eq!(
                    Events::new(events).text().await,
                    Err(Error::Unavailable("the model's answer ended early".into()))
                );
            }
        });
    }

    #[test]
    fn text_fails_with_the_completions_own_error() {
        futures::executor::block_on(async {
            let error = Error::Backend("bad request".into());
            let events = Events::new([ModelEvent::TextDelta("a".into()), ModelEvent::Error(error.clone())]);
            assert_eq!(events.text().await, Err(error));
        });
    }

    #[test]
    fn channels_end_when_the_sender_goes() {
        futures::executor::block_on(async {
            let (mut sender, mut events) = Events::channel();
            sender.send(ModelEvent::TextDelta("a".into())).await.unwrap();
            drop(sender);
            assert_eq!(events.next().await, Some(ModelEvent::TextDelta("a".into())));
            assert_eq!(events.next().await, None);
        });
    }

    #[test]
    fn events_on_demand_are_made_one_at_a_time_and_dropped_with_the_reader() {
        futures::executor::block_on(async {
            let made = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = std::rc::Rc::clone(&made);
            let mut events = Events::on_demand(futures::stream::iter(0..3).map(move |n| {
                count.set(n + 1);
                ModelEvent::TextDelta(n.to_string())
            }));
            assert_eq!(made.get(), 0);
            assert_eq!(events.peek().await, Some(&ModelEvent::TextDelta("0".into())));
            assert_eq!(events.next().await, Some(ModelEvent::TextDelta("0".into())));
            assert_eq!(made.get(), 1);
            drop(events);
            assert_eq!(std::rc::Rc::strong_count(&made), 1);
        });
    }

    #[test]
    fn senders_learn_that_the_reader_went() {
        futures::executor::block_on(async {
            let (mut sender, events) = Events::channel();
            drop(events);
            assert_eq!(sender.send(ModelEvent::TextDelta("a".into())).await, Err(Closed));
        });
    }
}
