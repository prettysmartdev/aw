//! Prompt hooks: asking the user a question.

use crate::bindings::aw::hooks::prompt as host;
use crate::{Next, Question, Result};

/// Asks the user a question, for gates and other hooks.
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers every question with its default, for unattended runs.
/// #[derive(serde::Deserialize)]
/// struct Unattended;
///
/// #[aw::hook]
/// impl Prompt for Unattended {
///     async fn ask(&self, question: Question) -> aw::Result<String> {
///         question.default_key.ok_or(aw::Error::Unsupported)
///     }
/// }
/// ```
pub trait Prompt {
    /// Shows `question` and returns the key of the chosen answer.
    async fn ask(&self, question: Question, next: &Next<Self>) -> Result<String>;
}

/// Asks the user `question` through the prompt stack and returns the key of
/// the answer.
///
/// ```no_run
/// # async fn demo() -> aw::Result<()> {
/// let question = aw::Question::new("Continue?").choice("y", "yes").choice("n", "no").default_choice("n");
/// if aw::prompt::ask(question).await? == "y" {
///     // …
/// }
/// # Ok(())
/// # }
/// ```
pub async fn ask(question: Question) -> Result<String> {
    host::ask(question.into()).await
}

impl<H: Prompt + ?Sized> Next<H> {
    /// Lets the next prompt hook ask.
    pub async fn ask(&self, question: Question) -> Result<String> {
        ask(question).await
    }
}

#[doc(hidden)]
pub mod export {
    use super::Prompt;
    use crate::bindings::types as wit;
    use crate::{Init, Next, Result};

    pub async fn ask<H: Prompt + Init + 'static>(question: wit::Question) -> Result<String> {
        crate::init::instance::<H>()?.ask(question.into(), &Next::new()).await
    }
}
