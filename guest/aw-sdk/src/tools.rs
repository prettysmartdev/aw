//! Tools hooks: tools the model can call.

use crate::bindings::aw::hooks::tools as host;
use crate::{CallOutcome, Next, Result, ToolCall, ToolSpec};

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

    /// Runs `call` if it is this hook's, else passes it down.
    async fn call(&self, call: ToolCall, next: &Next<Self>) -> Result<CallOutcome>;
}

/// Every tool the tools stack offers.
pub async fn list() -> Result<Vec<ToolSpec>> {
    host::list().await
}

/// Runs `call` on the tools stack.
pub async fn call(call: ToolCall) -> Result<CallOutcome> {
    host::call(call).await
}

impl<H: Tools + ?Sized> Next<H> {
    /// The tools of the hooks below this one.
    pub async fn list(&self) -> Result<Vec<ToolSpec>> {
        list().await
    }

    /// Offers `call` to the hooks below this one.
    pub async fn call(&self, tool_call: ToolCall) -> Result<CallOutcome> {
        call(tool_call).await
    }
}

#[doc(hidden)]
pub mod export {
    use std::fmt::Display;

    use super::Tools;
    use crate::{CallOutcome, Init, Next, Result, ToolCall, ToolResult, ToolSpec};

    pub async fn list<H: Tools + Init + 'static>() -> Result<Vec<ToolSpec>> {
        crate::init::instance::<H>()?.list(&Next::new()).await
    }

    pub async fn call<H: Tools + Init + 'static>(call: ToolCall) -> Result<CallOutcome> {
        crate::init::instance::<H>()?.call(call, &Next::new()).await
    }

    /// The result for a call whose arguments do not fit the tool.
    pub fn invalid_args(call: &ToolCall, error: &crate::Error) -> CallOutcome {
        CallOutcome::Handled(ToolResult::error(
            &call.id,
            format!("invalid arguments for {}: {error}", call.name),
        ))
    }

    /// The result of a tool method, as the model sees it.
    pub fn outcome<T: Display, E: Display>(call: &ToolCall, result: Result<T, E>) -> CallOutcome {
        CallOutcome::Handled(match result {
            Ok(content) => ToolResult::ok(&call.id, content.to_string()),
            Err(error) => ToolResult::error(&call.id, error.to_string()),
        })
    }
}

// SAFETY: `#[crate::tools]` expands here, inside the SDK, to the export glue
// wit-bindgen generates; in a hook crate the same glue comes from this
// crate's macros and the lint does not reach it. Its invariants are
// wit-bindgen's and the component model's; the tests add none. Rejected
// alternative: testing the macro only from another crate, which would leave
// `Tools` without unit tests beside it.
#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use std::convert::Infallible;

    use futures::executor::block_on;
    use schemars::JsonSchema;
    use serde::Deserialize;

    use super::Tools;
    use crate::{CallOutcome, Next, ToolCall, ToolResult};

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

    fn run(name: &str, arguments: &str) -> CallOutcome {
        let greeter = Greeter {
            greeting: "Hello".into(),
        };
        let call = ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments: arguments.into(),
        };
        block_on(greeter.call(call, &Next::new())).expect("the call is handled")
    }

    #[test]
    fn methods_are_tools() {
        assert_eq!(
            run("greet", r#"{"name":"Ada"}"#),
            CallOutcome::Handled(ToolResult::ok("1", "Hello, Ada!"))
        );
        assert_eq!(
            run("fail", "{}"),
            CallOutcome::Handled(ToolResult::error("1", "no luck"))
        );
        match run("greet", r#"{"nom":"Ada"}"#) {
            CallOutcome::Handled(result) => {
                assert!(result.is_error);
                assert!(
                    result.content.starts_with("invalid arguments for greet: "),
                    "{}",
                    result.content
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
