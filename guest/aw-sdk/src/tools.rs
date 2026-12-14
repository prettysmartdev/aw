//! Tools hooks: tools the model can call.

use crate::bindings::aw::hooks::tools as host;
use crate::{Next, Result, ToolCall, ToolResult, ToolSpec};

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

/// Runs `call` on the tools stack.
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
    Ok(host::call(call.into()).await?.into())
}

impl<H: Tools + ?Sized> Next<H> {
    /// The tools of the hooks below this one.
    pub async fn list(&self) -> Result<Vec<ToolSpec>> {
        list().await
    }

    /// Offers `call` to the hooks below this one. The call this hook was
    /// given passes ungated; any other call, or the same call with changed
    /// arguments, goes through the gates as a call made by this hook.
    pub async fn call(&self, tool_call: ToolCall) -> Result<ToolResult> {
        call(tool_call).await
    }
}

#[doc(hidden)]
pub mod export {
    use std::fmt::Display;

    use super::Tools;
    use crate::bindings::types as wit;
    use crate::{Init, Next, Result, ToolCall, ToolResult};

    pub async fn list<H: Tools + Init + 'static>() -> Result<Vec<wit::ToolSpec>> {
        let tools = crate::init::instance::<H>()?.list(&Next::new()).await?;
        Ok(tools.into_iter().map(Into::into).collect())
    }

    pub async fn call<H: Tools + Init + 'static>(call: wit::ToolCall) -> Result<wit::ToolResult> {
        Ok(crate::init::instance::<H>()?
            .call(call.into(), &Next::new())
            .await?
            .into())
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

    use futures::executor::block_on;
    use schemars::JsonSchema;
    use serde::Deserialize;

    use super::Tools;
    use crate::{Next, ToolCall, ToolResult};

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
        async fn greet(&self, args: Name) -> Result<String, Infallible> {
            Ok(format!("{}, {}!", self.greeting, args.name))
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
    fn methods_are_tools() {
        assert_eq!(run("greet", r#"{"name":"Ada"}"#), ToolResult::ok("1", "Hello, Ada!"));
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
