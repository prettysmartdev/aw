//! Output hooks: showing the session to the user.

use crate::bindings::aw::hooks::output as host;
use crate::bindings::types as wit;
use crate::{Event, Events, Next, Result};

/// Shows the session: completions as they stream, and what happens in it.
///
/// Output only observes. The driver assembles each completion's message
/// with [`driver::render`](crate::driver::render), which sends the same
/// events here, and tells the output stack about the session with
/// [`notify`].
///
/// ```
/// use aw::prelude::*;
///
/// /// Writes each completion's text, and a line per tool call.
/// #[derive(serde::Deserialize)]
/// struct Plain;
///
/// #[aw::hook]
/// impl Output for Plain {
///     async fn render(&self, mut events: Events) -> aw::Result<()> {
///         while let Some(event) = events.next().await {
///             if let ModelEvent::TextDelta(text) = event {
///                 aw::terminal::write(&text).await?;
///             }
///         }
///         Ok(())
///     }
///
///     async fn notify(&self, event: Event) -> aw::Result<()> {
///         if let Event::Tool(ToolActivity::Started(call)) = event {
///             let shown = aw::display::CallView::new(&call).headline(&aw::display::Limits::LINE);
///             aw::terminal::write_status(&format!("running {shown}\n")).await?;
///         }
///         Ok(())
///     }
/// }
/// ```
pub trait Output {
    /// Shows a completion as it streams. A stream that ends without a
    /// [`ModelEvent::Stop`](crate::ModelEvent::Stop) or
    /// [`ModelEvent::Error`](crate::ModelEvent::Error) was cut short: by the
    /// user, when [`terminal::interrupted`](crate::terminal::interrupted)
    /// completes, and otherwise by the model. By default, passes the events
    /// down.
    async fn render(&self, events: Events, next: &Next<Self>) -> Result<()> {
        next.render(events).await
    }

    /// Shows something that happened in the session: its start and end, a
    /// turn's start and end, tool activity, a failure that ended the turn.
    /// By default, passes it down.
    async fn notify(&self, event: Event, next: &Next<Self>) -> Result<()> {
        next.notify(event).await
    }
}

/// Shows `events` with the output stack. A driver usually calls
/// [`driver::render`](crate::driver::render) instead, which also assembles
/// the message.
pub async fn render(events: Events) -> Result<()> {
    host::render(events.into_reader(crate::bindings::wit_stream::new::<wit::ModelEvent>)).await
}

/// Tells the output stack about `event`.
pub async fn notify(event: Event) -> Result<()> {
    host::notify(event.into()).await
}

impl<H: Output + ?Sized> Next<H> {
    /// Lets the next output hook show `events`.
    pub async fn render(&self, events: Events) -> Result<()> {
        render(events).await
    }

    /// Passes `event` to the next output hook.
    pub async fn notify(&self, event: Event) -> Result<()> {
        notify(event).await
    }
}

#[doc(hidden)]
pub mod export {
    use wit_bindgen::StreamReader;

    use super::Output;
    use crate::bindings::types as wit;
    use crate::{Events, Init, Next, Result};

    pub async fn render<H: Output + Init + 'static>(events: StreamReader<wit::ModelEvent>) -> Result<()> {
        crate::init::instance::<H>()?
            .render(Events::from_reader(events), &Next::new())
            .await
    }

    pub async fn notify<H: Output + Init + 'static>(event: wit::Event) -> Result<()> {
        crate::init::instance::<H>()?.notify(event.into(), &Next::new()).await
    }
}
