//! A driver's view of one tool call. Only the final result belongs in the
//! conversation. Progress goes directly to the output stack.

use std::time::{Duration, Instant};

use futures::future::{Fuse, FusedFuture};
use futures::{FutureExt, Stream, StreamExt, pin_mut, select_biased};

use crate::{Error, Event, Result, ToolActivity, ToolCall, ToolProgress, ToolRefusal, ToolResult, ToolRun, ToolUpdate};

const INTERVAL: Duration = Duration::from_millis(100);

/// What the driver should record for a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolOutcome {
    /// The tool ran. Its result may itself be an error.
    Ran(ToolResult),
    /// The gates or the host refused the call for this reason.
    Refused(String),
    /// The user interrupted the call. The driver supplies the error result
    /// and sends [`ToolActivity::Finished`] with it before ending the turn.
    Interrupted {
        /// How long the tool ran before cancellation.
        duration_ms: u64,
    },
}

/// Runs a call through the gates and tools stack. Sends `started`, live
/// progress and `finished` (or `refused`) to the output stack. On interrupt
/// both readers are dropped promptly. The driver then reports the final
/// activity with its own interrupted result.
///
/// As in the default driver, a hook failure becomes an error result the
/// model can see. A failure to notify the output stack is returned as `Err`.
pub async fn run_tool(call: ToolCall) -> Result<ToolOutcome> {
    let epoch = Instant::now();
    run(
        call.clone(),
        crate::tools::start(call),
        crate::terminal::interrupted(),
        crate::output::notify,
        || epoch.elapsed(),
        crate::sleep,
    )
    .await
}

async fn run<S, F, N, T>(
    call: ToolCall,
    start: impl Future<Output = (S, F)>,
    interrupted: impl Future<Output = ()>,
    mut notify: impl FnMut(Event) -> N,
    now: impl Fn() -> Duration,
    sleep: impl Fn(Duration) -> T,
) -> Result<ToolOutcome>
where
    S: Stream<Item = ToolProgress> + Unpin,
    F: Future<Output = Result<ToolResult>>,
    N: Future<Output = Result<()>>,
    T: Future<Output = ()>,
{
    notify(Event::Tool(ToolActivity::Started(call.clone()))).await?;
    let started = now();
    let mut pending = None;
    let mut last_sent = None;
    // Scope both readers to the race. Neither a stalled stream nor a
    // pending final flush may keep the call alive after an interrupt.
    let result = {
        let interrupted = interrupted.fuse();
        let start = start.fuse();
        pin_mut!(interrupted, start);
        let readers = select_biased! {
            readers = start => Some(readers),
            () = interrupted => None,
        };
        if let Some((stream, result)) = readers {
            let mut stream = stream.fuse();
            let result = result.fuse();
            let timer = Fuse::terminated();
            pin_mut!(result, timer);
            let outcome = loop {
                select_biased! {
                    result = result => break Some(result),
                    () = interrupted => break None,
                    () = timer => {
                        if let Some(item) = pending.take() {
                            last_sent = Some(now());
                            // A slow output hook must not delay cancellation.
                            let sending = notify(update(&call, item)).fuse();
                            pin_mut!(sending);
                            select_biased! {
                                result = result => {
                                    sending.await?;
                                    break Some(result);
                                }
                                () = interrupted => break None,
                                sent = sending => sent?,
                            }
                        }
                    }
                    item = stream.select_next_some() => {
                        pending.get_or_insert_with(ToolProgress::new).merge(item);
                        if timer.is_terminated() {
                            let since = now().saturating_sub(last_sent.unwrap_or(started));
                            timer.set(sleep(INTERVAL.saturating_sub(since)).fuse());
                        }
                    }
                }
            };
            if outcome.is_some() {
                for item in crate::tools::buffered(&mut stream) {
                    pending.get_or_insert_with(ToolProgress::new).merge(item);
                }
            }
            outcome
        } else {
            None
        }
    };
    let duration_ms = u64::try_from(now().saturating_sub(started).as_millis()).unwrap_or(u64::MAX);
    if let Some(item) = pending {
        // A short call can flush immediately. For later windows, respect
        // the spacing even when the result arrives just after a tick.
        if let Some(last) = last_sent {
            let delay = INTERVAL.saturating_sub(now().saturating_sub(last));
            if !delay.is_zero() {
                sleep(delay).await;
            }
        }
        notify(update(&call, item)).await?;
    }
    let result = match result {
        None => return Ok(ToolOutcome::Interrupted { duration_ms }),
        Some(Err(Error::Denied(reason))) => {
            let refusal = ToolRefusal::new(call, &reason);
            notify(Event::Tool(ToolActivity::Refused(refusal))).await?;
            return Ok(ToolOutcome::Refused(reason));
        }
        Some(Err(error)) => ToolResult::error(&call.id, error.to_string()),
        Some(Ok(result)) => result,
    };
    let run = ToolRun::new(call, result.clone(), duration_ms);
    notify(Event::Tool(ToolActivity::Finished(run))).await?;
    Ok(ToolOutcome::Ran(result))
}

fn update(call: &ToolCall, progress: ToolProgress) -> Event {
    Event::Tool(ToolActivity::Progress(ToolUpdate::new(&call.id, progress)))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::future::{pending, poll_fn, ready};
    use std::pin::pin;
    use std::task::Poll;

    use futures::channel::{mpsc, oneshot};
    use futures::stream;

    use super::*;
    use crate::{Deadline, OutputStream, ToolOutput};

    fn call() -> ToolCall {
        ToolCall::new("c", "test", "{}")
    }

    fn item(text: &str, done: f64) -> ToolProgress {
        ToolProgress {
            output: vec![ToolOutput::new(OutputStream::Stdout, text)],
            status: Some(text.into()),
            done: Some(done),
            deadline: Some(Deadline::new(100 - text.len() as u64, 100)),
            ..ToolProgress::new()
        }
    }

    #[test]
    fn throttles_flushes_before_finished_and_drops_late_output() {
        let clock = Cell::new(0);
        let now = || Duration::from_millis(clock.get());
        let sleep = |delay| {
            let deadline = now() + delay;
            poll_fn(move |_| {
                if now() >= deadline {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
        };
        let events = RefCell::new(Vec::new());
        let (send, stream) = mpsc::unbounded();
        let (finish, result) = oneshot::channel();
        let mut run = pin!(run(
            call(),
            ready((stream, async { Ok(result.await.unwrap()) })),
            pending(),
            |event| {
                events.borrow_mut().push((clock.get(), event));
                ready(Ok(()))
            },
            now,
            sleep,
        ));
        send.unbounded_send(item("one", 0.1)).unwrap();
        assert!(run.as_mut().now_or_never().is_none());
        clock.set(99);
        send.unbounded_send(item("two!", 0.5)).unwrap();
        assert!(run.as_mut().now_or_never().is_none());
        assert_eq!(events.borrow().len(), 1);
        clock.set(100);
        assert!(run.as_mut().now_or_never().is_none());
        let mut merged = item("two!", 0.5);
        merged.output[0].text = "onetwo!".into();
        assert_eq!(events.borrow()[1], (100, update(&call(), merged)));

        clock.set(120);
        send.unbounded_send(item("three", 1.0)).unwrap();
        assert!(run.as_mut().now_or_never().is_none());
        let answer = ToolResult::ok("c", "answer");
        finish.send(answer.clone()).unwrap();
        assert!(run.as_mut().now_or_never().is_none());
        assert!(send.unbounded_send(item("late", 1.0)).is_err());
        assert!(send.is_closed());
        clock.set(200);
        assert_eq!(run.as_mut().now_or_never(), Some(Ok(ToolOutcome::Ran(answer.clone()))));
        let events = events.borrow();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0], (0, Event::Tool(ToolActivity::Started(call()))));
        assert_eq!(events[2], (200, update(&call(), item("three", 1.0))));
        assert_eq!(
            events[3],
            (
                200,
                Event::Tool(ToolActivity::Finished(ToolRun::new(call(), answer, 120)))
            )
        );
        assert!(send.unbounded_send(item("after", 1.0)).is_err());
    }

    #[test]
    fn interrupt_drops_both_readers_and_leaves_finished_to_the_driver() {
        let (send, stream) = mpsc::unbounded();
        let (finish, result) = oneshot::channel();
        let (interrupt, interrupted) = oneshot::channel();
        let mut events = Vec::new();
        {
            let mut run = pin!(run(
                call(),
                ready((stream, async { Ok(result.await.unwrap()) })),
                async { interrupted.await.unwrap() },
                |event| {
                    events.push(event);
                    ready(Ok(()))
                },
                || Duration::ZERO,
                |_| pending(),
            ));
            send.unbounded_send(item("last", 0.2)).unwrap();
            assert!(run.as_mut().now_or_never().is_none());
            interrupt.send(()).unwrap();
            assert_eq!(
                run.as_mut().now_or_never(),
                Some(Ok(ToolOutcome::Interrupted { duration_ms: 0 }))
            );
            assert!(send.is_closed() && finish.is_canceled());
        }
        assert_eq!(
            events,
            vec![
                Event::Tool(ToolActivity::Started(call())),
                update(&call(), item("last", 0.2))
            ]
        );
    }

    #[test]
    fn interrupt_cancels_even_during_a_slow_progress_notification() {
        let (send, stream) = mpsc::unbounded();
        let (finish, result) = oneshot::channel();
        let (interrupt, interrupted) = oneshot::channel();
        let mut run = pin!(run(
            call(),
            ready((stream, async { Ok(result.await.unwrap()) })),
            async { interrupted.await.unwrap() },
            |event| async move {
                if matches!(event, Event::Tool(ToolActivity::Progress(_))) {
                    pending::<()>().await;
                }
                Ok(())
            },
            || Duration::ZERO,
            |_| ready(()),
        ));
        send.unbounded_send(item("last", 0.2)).unwrap();
        assert!(run.as_mut().now_or_never().is_none());
        interrupt.send(()).unwrap();
        assert_eq!(
            run.as_mut().now_or_never(),
            Some(Ok(ToolOutcome::Interrupted { duration_ms: 0 }))
        );
        assert!(send.is_closed() && finish.is_canceled());
    }

    #[test]
    fn a_fast_call_flushes_already_buffered_items_without_waiting_for_eof() {
        let mut events = Vec::new();
        let stream = stream::iter([item("a", 0.1), item("b", 0.2)]).chain(stream::pending());
        let answer = ToolResult::ok("c", "answer");
        let outcome = run(
            call(),
            ready((stream, ready(Ok(answer.clone())))),
            ready(()),
            |event| {
                events.push(event);
                ready(Ok(()))
            },
            || Duration::ZERO,
            |_| pending(),
        )
        .now_or_never();
        assert_eq!(outcome, Some(Ok(ToolOutcome::Ran(answer))));
        let mut merged = item("b", 0.2);
        merged.output[0].text = "ab".into();
        assert_eq!(events[1], update(&call(), merged));
        assert!(matches!(events[2], Event::Tool(ToolActivity::Finished(_))));
    }

    #[test]
    fn result_wins_ties_even_if_progress_never_ends() {
        let answer = ToolResult::ok("c", "complete");
        for interrupted in [false, true] {
            let outcome = run(
                call(),
                ready((stream::pending(), ready(Ok(answer.clone())))),
                async {
                    if !interrupted {
                        pending::<()>().await
                    }
                },
                |_| ready(Ok(())),
                || Duration::ZERO,
                |_| pending(),
            )
            .now_or_never();
            assert_eq!(outcome, Some(Ok(ToolOutcome::Ran(answer.clone()))));
        }
    }

    #[test]
    fn denial_is_a_refusal_and_other_tool_failures_are_results() {
        for error in [Error::Denied("no".into()), Error::Backend("oops".into())] {
            let mut events = Vec::new();
            let outcome = run(
                call(),
                ready((stream::empty(), ready(Err(error.clone())))),
                pending(),
                |event| {
                    events.push(event);
                    ready(Ok(()))
                },
                || Duration::ZERO,
                |_| pending(),
            )
            .now_or_never();
            if matches!(error, Error::Denied(_)) {
                assert_eq!(outcome, Some(Ok(ToolOutcome::Refused("no".into()))));
                assert_eq!(
                    events[1],
                    Event::Tool(ToolActivity::Refused(ToolRefusal::new(call(), "no")))
                );
            } else {
                assert_eq!(outcome, Some(Ok(ToolOutcome::Ran(ToolResult::error("c", "oops")))));
                assert!(matches!(events[1], Event::Tool(ToolActivity::Finished(_))));
            }
        }
    }
}
