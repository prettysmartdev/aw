//! The session's event queue: what hooks and the host tell the frontend.
//!
//! Events are sent from host functions, which cannot wait, and read by the
//! session's loop, which stops reading while its frontend asks the user
//! something. A hook that logs or is denied in a loop must not grow the
//! queue without limit, so the queue is bounded and drops what does not
//! fit:
//!
//! - log records, denials, hook failures and rejections are dropped once
//!   [`CAPACITY`] events wait. Log records are in the log file all the
//!   same.
//! - activity is what the frontend's state follows (a turn started, a
//!   question is open), so it is kept while fewer than [`ACTIVITY_CAPACITY`]
//!   events wait, and dropped past that.
//!
//! The reader is told how many were dropped, once, when it has read what
//! was kept: one warning record from the host.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use aw_data::LogLevel;
use tokio::sync::Notify;

use crate::host::LogRecord;
use crate::host::log::HOST;
use crate::session::SessionEvent;

/// How many events wait for the frontend before new ones are dropped.
pub(crate) const CAPACITY: usize = 1024;

/// How many events wait before activity is dropped too.
pub(crate) const ACTIVITY_CAPACITY: usize = 4 * CAPACITY;

struct Queue {
    waiting: VecDeque<SessionEvent>,
    /// Events dropped since the reader was last told.
    dropped: u64,
}

struct Shared {
    queue: Mutex<Queue>,
    arrived: Notify,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A new queue: where events are sent, and where they are read.
pub(crate) fn channel() -> (EventSender, EventReceiver) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            waiting: VecDeque::new(),
            dropped: 0,
        }),
        arrived: Notify::new(),
    });
    (EventSender(Arc::clone(&shared)), EventReceiver(shared))
}

/// Sends events to the session's frontend. Never waits and never grows
/// the queue past its bound.
#[derive(Clone)]
pub(crate) struct EventSender(Arc<Shared>);

impl EventSender {
    /// Queues `event`, or drops it when too many wait already. Whether
    /// it was queued.
    pub(crate) fn send(&self, event: SessionEvent) -> bool {
        let capacity = match event {
            SessionEvent::Activity(_) => ACTIVITY_CAPACITY,
            _ => CAPACITY,
        };
        {
            let mut queue = self.0.queue();
            if queue.waiting.len() >= capacity {
                queue.dropped = queue.dropped.saturating_add(1);
                return false;
            }
            queue.waiting.push_back(event);
        }
        self.0.arrived.notify_one();
        true
    }
}

/// Reads the session's events, in the order they were sent.
pub(crate) struct EventReceiver(Arc<Shared>);

/// No event waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Empty;

impl EventReceiver {
    /// The next event if one waits. After the last one, a warning that
    /// says how many were dropped, if any were.
    pub(crate) fn try_recv(&mut self) -> Result<SessionEvent, Empty> {
        self.take()
    }

    fn take(&self) -> Result<SessionEvent, Empty> {
        let mut queue = self.0.queue();
        if let Some(event) = queue.waiting.pop_front() {
            return Ok(event);
        }
        match std::mem::take(&mut queue.dropped) {
            0 => Err(Empty),
            dropped => Ok(SessionEvent::Log(dropped_record(dropped))),
        }
    }

    /// The next event, waiting for one.
    pub(crate) async fn recv(&mut self) -> SessionEvent {
        loop {
            if let Ok(event) = self.take() {
                return event;
            }
            // A send with no reader waiting leaves a permit, so an event
            // sent since the queue was looked at still ends this wait.
            self.0.arrived.notified().await;
        }
    }
}

/// What the frontend is told in place of `dropped` events.
fn dropped_record(dropped: u64) -> LogRecord {
    let mut record = LogRecord::new(
        LogLevel::Warn,
        HOST,
        format!(
            "{dropped} {} not shown: hooks reported faster than aw could show; log records are in the log file",
            if dropped == 1 { "message was" } else { "messages were" }
        ),
    );
    record.fields.insert("dropped".to_string(), dropped.into());
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Activity;

    fn log(message: &str) -> SessionEvent {
        SessionEvent::Log(LogRecord::new(LogLevel::Warn, "hook", message))
    }

    fn message(event: Result<SessionEvent, Empty>) -> Option<String> {
        match event {
            Ok(SessionEvent::Log(record)) => Some(record.message),
            Ok(other) => Some(format!("{other:?}")),
            Err(Empty) => None,
        }
    }

    #[test]
    fn events_arrive_in_order() {
        let (sender, mut receiver) = channel();
        sender.send(log("one"));
        sender.send(SessionEvent::Activity(Activity::TurnStarted));
        sender.send(log("two"));
        assert_eq!(message(receiver.try_recv()).as_deref(), Some("one"));
        assert!(matches!(
            receiver.try_recv(),
            Ok(SessionEvent::Activity(Activity::TurnStarted))
        ));
        assert_eq!(message(receiver.try_recv()).as_deref(), Some("two"));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn a_flood_is_dropped_and_counted_once() {
        let (sender, mut receiver) = channel();
        for index in 0..CAPACITY + 500 {
            sender.send(log(&index.to_string()));
        }
        // Activity still fits: the frontend's state follows it.
        sender.send(SessionEvent::Activity(Activity::TurnEnded));
        let mut kept = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            kept.push(event);
        }
        // What fitted, the activity, then one marker.
        assert_eq!(kept.len(), CAPACITY + 2);
        assert_eq!(message(kept.first().cloned().ok_or(Empty)).as_deref(), Some("0"));
        assert!(matches!(kept[CAPACITY], SessionEvent::Activity(Activity::TurnEnded)));
        let SessionEvent::Log(marker) = &kept[CAPACITY + 1] else {
            panic!("the last event is the marker");
        };
        assert_eq!(marker.hook, HOST);
        assert_eq!(marker.level, LogLevel::Warn);
        assert_eq!(
            marker.message,
            "500 messages were not shown: hooks reported faster than aw could show; log records are in the log file"
        );
        // Told once; the queue takes events again.
        assert!(receiver.try_recv().is_err());
        sender.send(log("after"));
        assert_eq!(message(receiver.try_recv()).as_deref(), Some("after"));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn activity_is_bounded_too() {
        let (sender, mut receiver) = channel();
        for _ in 0..ACTIVITY_CAPACITY + 1 {
            sender.send(SessionEvent::Activity(Activity::TurnStarted));
        }
        let mut read = 0;
        let mut last = Err(Empty);
        while let Ok(event) = receiver.try_recv() {
            read += 1;
            last = Ok(event);
        }
        assert_eq!(read, ACTIVITY_CAPACITY + 1, "every kept event and one marker");
        assert_eq!(
            message(last).as_deref(),
            Some("1 message was not shown: hooks reported faster than aw could show; log records are in the log file")
        );
    }

    #[tokio::test]
    async fn a_waiting_read_gets_the_next_event() {
        let (sender, mut receiver) = channel();
        let read = tokio::spawn(async move { receiver.recv().await });
        tokio::task::yield_now().await;
        sender.send(log("late"));
        assert_eq!(message(Ok(read.await.unwrap())).as_deref(), Some("late"));
    }
}
