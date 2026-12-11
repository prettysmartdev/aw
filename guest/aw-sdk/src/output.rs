//! Output hooks: showing the session to the user.

use crate::bindings::aw::hooks::output as host;
use crate::{Events, ModelEvent, Next, Rendered, Result, ToolActivity};

/// Shows the session: completions as they stream, and tool calls.
///
/// ```
/// use aw::prelude::*;
///
/// /// Collects the text without showing anything.
/// #[derive(serde::Deserialize)]
/// struct Silent;
///
/// #[aw::hook]
/// impl Output for Silent {
///     async fn render(&self, mut events: Events) -> aw::Result<Rendered> {
///         let mut text = String::new();
///         while let Some(event) = events.next().await {
///             if let ModelEvent::TextDelta(delta) = event {
///                 text.push_str(&delta);
///             }
///         }
///         Ok(Rendered { message: Message { role: Role::Assistant, parts: vec![Part::Text(text)] }, calls: Vec::new() })
///     }
/// }
/// ```
pub trait Output {
    /// Renders a completion as it streams and returns the message it
    /// assembled, with the tool calls in it.
    async fn render(&self, events: Events, next: &Next<Self>) -> Result<Rendered>;

    /// Shows what happened to a tool call. By default, passes it down.
    async fn show_tool(&self, activity: ToolActivity, next: &Next<Self>) -> Result<()> {
        next.show_tool(activity).await
    }
}

/// Renders `events` with the output stack.
pub async fn render(events: Events) -> Result<Rendered> {
    host::render(events.into_reader(crate::bindings::wit_stream::new::<ModelEvent>)).await
}

/// Shows tool activity with the output stack.
pub async fn show_tool(activity: ToolActivity) -> Result<()> {
    host::show_tool(activity).await
}

impl<H: Output + ?Sized> Next<H> {
    /// Lets the next output hook render `events`.
    pub async fn render(&self, events: Events) -> Result<Rendered> {
        render(events).await
    }

    /// Lets the next output hook show `activity`.
    pub async fn show_tool(&self, activity: ToolActivity) -> Result<()> {
        show_tool(activity).await
    }
}

#[doc(hidden)]
pub mod export {
    use wit_bindgen::StreamReader;

    use super::Output;
    use crate::{Events, Init, ModelEvent, Next, Rendered, Result, ToolActivity};

    pub async fn render<H: Output + Init + 'static>(events: StreamReader<ModelEvent>) -> Result<Rendered> {
        crate::init::instance::<H>()?
            .render(Events::from_reader(events), &Next::new())
            .await
    }

    pub async fn show_tool<H: Output + Init + 'static>(activity: ToolActivity) -> Result<()> {
        crate::init::instance::<H>()?.show_tool(activity, &Next::new()).await
    }
}
