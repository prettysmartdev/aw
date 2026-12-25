//! Tools hooks: tools the model can call.

use futures::{FutureExt, Stream, StreamExt, pin_mut, select_biased};

use crate::bindings::aw::hooks::tools as host;
use crate::{Next, Progress, Result, ToolCall, ToolProgress, ToolResult, ToolSpec};

/// Lists and runs tools.
///
/// Implement it with [`macro@crate::tools`], which turns each method of an
/// impl block into a tool. Tools stack: [`Tools::list`] adds this hook's tools
/// to the next hook's, and [`Tools::call`] passes calls it does not handle
/// down the stack.
///
/// ```
/// use std::convert::Infallible;
///
/// /// Tells the time of day.
/// #[derive(serde::Deserialize)]
/// struct Clock;
///
/// #[derive(serde::Deserialize, schemars::JsonSchema)]
/// struct Zone {
///     /// An IANA time zone, such as `Europe/Paris`.
///     zone: String,
/// }
///
/// #[aw::tools]
/// impl Clock {
///     /// The current time in a time zone.
///     async fn time(&self, args: Zone) -> Result<String, Infallible> {
///         Ok(format!("noon in {}", args.zone))
///     }
/// }
/// ```
pub trait Tools {
    /// The tools this hook and the hooks below it offer.
    async fn list(&self, next: &Next<Self>) -> Result<Vec<ToolSpec>>;

    /// Runs `call` if it is this hook's, else passes it down. The end of the
    /// stack refuses a call to a tool no hook has.
    async fn call(&self, call: ToolCall, next: &Next<Self>) -> Result<ToolResult>;
}

/// Every tool the tools stack offers.
pub async fn list() -> Result<Vec<ToolSpec>> {
    Ok(host::list().await?.into_iter().map(Into::into).collect())
}

/// Runs `call` on the tools stack, discarding progress. A driver can
/// use [`crate::driver::run_tool`] to send live updates to the output stack.
///
/// The host first asks the gates; the call runs only if they allow it,
/// possibly with rewritten arguments, and keeps its id. It fails with
/// [`Error::Denied`](crate::Error::Denied) and the reason when a gate denies
/// it, when it names a tool the stack does not list, when a gate rewrites it
/// into a call to another tool, or when the calling hook may not call tools.
/// A tool that runs and fails is still `Ok`, with an error result. A tools
/// hook that passes the call it was given down the stack, unchanged, with
/// [`Next::call`], is not gated again.
///
/// ```no_run
/// # async fn run(call: aw::ToolCall) -> aw::Result<()> {
/// match aw::tools::call(call).await {
///     Ok(result) => println!("{}", result.text()),
///     Err(aw::Error::Denied(reason)) => println!("refused: {reason}"),
///     Err(error) => return Err(error),
/// }
/// # Ok(())
/// # }
/// ```
pub async fn call(call: ToolCall) -> Result<ToolResult> {
    let (progress, result) = start(call).await;
    drop(progress);
    result.await
}

pub(crate) async fn start(
    call: ToolCall,
) -> (
    impl Stream<Item = ToolProgress> + Unpin,
    impl Future<Output = Result<ToolResult>>,
) {
    let (progress, result) = host::call(call.into()).await;
    (progress.into_stream().map(Into::into), async move {
        result.await.map(Into::into)
    })
}

impl<H: Tools + ?Sized> Next<H> {
    /// The tools of the hooks below this one.
    pub async fn list(&self) -> Result<Vec<ToolSpec>> {
        list().await
    }

    /// Offers `call` to the hooks below this one, forwarding their progress
    /// unchanged to the caller. The call this hook was given passes ungated.
    /// Any other call, or the same call with changed arguments, goes through
    /// the gates as a call made by this hook.
    pub async fn call(&self, tool_call: ToolCall) -> Result<ToolResult> {
        self.call_with(tool_call, Some).await
    }

    /// Passes the call down, transforming each progress item before it
    /// reaches the caller. Return `None` to suppress an item.
    pub async fn call_with(
        &self,
        call: ToolCall,
        filter: impl FnMut(ToolProgress) -> Option<ToolProgress>,
    ) -> Result<ToolResult> {
        let progress = call.progress();
        let (stream, result) = start(call).await;
        forward(progress, stream, result, filter).await
    }
}

/// A fast tool can settle while the last writes are already queued in
/// the bridge. Take only items ready now, never waiting for the stream to
/// close. Bound the drain even for a producer that never stops writing.
pub(crate) fn buffered(stream: &mut (impl Stream<Item = ToolProgress> + Unpin)) -> impl Iterator<Item = ToolProgress> {
    std::iter::from_fn(|| stream.next().now_or_never().flatten()).take(32)
}

async fn forward(
    progress: Progress,
    mut stream: impl Stream<Item = ToolProgress> + Unpin,
    result: impl Future<Output = Result<ToolResult>>,
    mut filter: impl FnMut(ToolProgress) -> Option<ToolProgress>,
) -> Result<ToolResult> {
    let result = result.fuse();
    pin_mut!(result);
    loop {
        select_biased! {
            result = result => {
                let remaining: Vec<_> = buffered(&mut stream).collect();
                drop(stream);
                for item in remaining.into_iter().filter_map(filter) {
                    progress.forward(item).await;
                }
                return result;
            },
            item = stream.next().fuse() => match item {
                None => return result.await,
                Some(item) => if let Some(item) = filter(item) {
                    progress.forward(item).await;
                },
            },
        }
    }
}

#[doc(hidden)]
pub mod export {
    use std::fmt::Display;
    use std::pin::pin;

    use futures::future::{Either, select};
    use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

    use super::Tools;
    use crate::bindings::exports::tools::{wit_future, wit_stream};
    use crate::bindings::types as wit;
    use crate::progress::{Progress, Queue};
    use crate::{Init, Next, Result, ToolCall, ToolResult};

    pub async fn list<H: Tools + Init + 'static>() -> Result<Vec<wit::ToolSpec>> {
        let tools = crate::init::instance::<H>()?.list(&Next::new()).await?;
        Ok(tools.into_iter().map(Into::into).collect())
    }

    pub type Call = (StreamReader<wit::ToolProgress>, FutureReader<Result<wit::ToolResult>>);

    pub fn call<H: Tools + Init + 'static>(call: wit::ToolCall) -> Call {
        let (writer, stream) = wit_stream::new();
        let (settle, result) = wit_future::new(|| Err(crate::Error::Backend("tool call cancelled".into())));
        crate::spawn(async move {
            if let Some(outcome) = run::<H>(call.into(), writer).await {
                // The progress writer is gone before the result can settle.
                let _ = settle.write(outcome.map(Into::into)).await;
            }
        });
        (stream, result)
    }

    async fn run<H: Tools + Init + 'static>(
        mut call: ToolCall,
        mut writer: StreamWriter<wit::ToolProgress>,
    ) -> Option<Result<ToolResult>> {
        let (progress, queue) = Progress::channel();
        call.progress = progress;
        let mut work = pin!(async move { crate::init::instance::<H>()?.call(call, &Next::new()).await });
        loop {
            // The host keeps an empty write pending until cancellation.
            // If only the caller's stream went away the route drains it
            // and continues waiting for the result.
            let item = pin!(Queue::next(&queue));
            let step = {
                let mut watch = pin!(writer.write(Vec::new()));
                let next = select(work.as_mut(), item);
                match select(watch.as_mut(), next).await {
                    Either::Left(((StreamResult::Dropped, _), _)) => return None,
                    Either::Left((_, next)) => next.await,
                    Either::Right((step, _)) => {
                        if matches!(watch.as_mut().cancel().0, StreamResult::Dropped) {
                            return None;
                        }
                        step
                    }
                }
            };
            match step {
                Either::Left((result, _)) => {
                    for item in Queue::finish(&queue) {
                        if writer.write_one(item.into()).await.is_some() {
                            return None;
                        }
                    }
                    return Some(result);
                }
                Either::Right((item, _)) => {
                    if writer.write_one(item.into()).await.is_some() {
                        return None;
                    }
                }
            }
        }
    }

    /// The result for a call whose arguments do not fit the tool.
    pub fn invalid_args(call: &ToolCall, error: &crate::Error) -> ToolResult {
        ToolResult::error(&call.id, format!("invalid arguments for {}: {error}", call.name))
    }

    /// The result of a tool method, as the model sees it.
    pub fn outcome<T: Display, E: Display>(call: &ToolCall, result: Result<T, E>) -> ToolResult {
        match result {
            Ok(content) => ToolResult::ok(&call.id, content.to_string()),
            Err(error) => ToolResult::error(&call.id, error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::pin::pin;

    use futures::executor::block_on;
    use futures::{FutureExt, channel::oneshot, stream};
    use schemars::JsonSchema;
    use serde::Deserialize;

    use super::{Tools, forward};
    use crate::progress::Queue;
    use crate::{Next, OutputStream, Progress, ToolCall, ToolOutput, ToolProgress, ToolResult};

    #[derive(Deserialize)]
    struct Greeter {
        greeting: String,
    }

    #[derive(Deserialize, JsonSchema)]
    struct Name {
        /// Who to greet.
        name: String,
    }

    #[crate::tools]
    impl Greeter {
        /// Greets someone.
        #[effect(pure)]
        async fn greet(&self, args: Name) -> Result<String, Infallible> {
            Ok(format!("{}, {}!", self.greeting, args.name))
        }

        #[effect(idempotent)]
        /// Reports a greeting as it runs.
        async fn report(&self, args: Name, progress: crate::Progress) -> Result<String, Infallible> {
            progress.status(&args.name);
            self.greet(args).await
        }

        /// Reports progress without arguments.
        #[effect(once)]
        fn ping(&self, progress: Progress) -> Result<String, Infallible> {
            progress.done(1.0);
            Ok("pong".into())
        }

        /// Matches.
        fn r#match(&self) -> Result<String, Infallible> {
            Ok("matched".into())
        }

        /// Fails on purpose.
        fn fail(&self) -> Result<String, String> {
            Err("no luck".into())
        }
    }

    fn run(name: &str, arguments: &str) -> ToolResult {
        let greeter = Greeter {
            greeting: "Hello".into(),
        };
        let call = ToolCall::new("1", name, arguments);
        block_on(greeter.call(call, &Next::new())).expect("the call is handled")
    }

    #[test]
    fn tool_methods_receive_the_calls_own_progress_handle() {
        let greeter = Greeter {
            greeting: "Hello".into(),
        };
        let (progress, queue) = Progress::channel();
        for (name, args) in [("report", r#"{"name":"Ada"}"#), ("ping", "{}")] {
            let mut call = ToolCall::new("c", name, args);
            call.progress = progress.clone();
            let result = block_on(greeter.call(call, &Next::new())).unwrap();
            assert!(!result.is_error);
        }
        let items: Vec<_> = Queue::finish(&queue).collect();
        assert_eq!(items[0].status.as_deref(), Some("Ada"));
        assert_eq!(items[1].done, Some(1.0));
    }

    // Drive the same forwarding loop as Next::call and Next::call_with
    // with native streams in place of the WIT import.
    fn middleware(filter: impl FnMut(ToolProgress) -> Option<ToolProgress>) -> Vec<ToolProgress> {
        let (progress, queue) = Progress::channel();
        let (finish, result) = oneshot::channel();
        let item = ToolProgress {
            output: vec![ToolOutput::new(OutputStream::Stderr, "secret")],
            ext: vec![("test.data".into(), "1".into())],
            ..ToolProgress::new()
        };
        let stream = stream::iter([item, ToolProgress::new()]);
        let mut call = pin!(forward(progress, stream, async { result.await.unwrap() }, filter));
        let mut sent = Vec::new();
        for _ in 0..=2 {
            assert!(call.as_mut().now_or_never().is_none());
            if let Some(item) = Queue::next(&queue).now_or_never() {
                sent.push(item);
            } else {
                break;
            }
        }
        let answer = ToolResult::ok("c", "result");
        finish.send(Ok(answer.clone())).unwrap();
        assert_eq!(call.as_mut().now_or_never(), Some(Ok(answer)));
        sent
    }

    #[test]
    fn next_call_forwards_every_item_unchanged() {
        let items = middleware(Some);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].output, [ToolOutput::new(OutputStream::Stderr, "secret")]);
        assert_eq!(items[0].ext, [("test.data".into(), "1".into())]);
        assert_eq!(items[1], ToolProgress::new());
    }

    #[test]
    fn call_with_can_rewrite_and_drop_items() {
        let items = middleware(|mut item| {
            item.output.first_mut()?.text = "[redacted]".into();
            Some(item)
        });
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].output, [ToolOutput::new(OutputStream::Stderr, "[redacted]")]);
    }

    #[test]
    fn methods_are_tools() {
        assert_eq!(run("greet", r#"{"name":"Ada"}"#), ToolResult::ok("1", "Hello, Ada!"));
        assert_eq!(run("match", "{}"), ToolResult::ok("1", "matched"));
        assert_eq!(run("fail", "{}"), ToolResult::error("1", "no luck"));
        let result = run("greet", r#"{"nom":"Ada"}"#);
        assert!(result.is_error);
        assert!(
            result.text().starts_with("invalid arguments for greet: "),
            "{}",
            result.text()
        );
    }
}
