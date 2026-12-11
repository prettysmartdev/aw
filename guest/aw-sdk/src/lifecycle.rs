//! Lifecycle hooks: observing the session.

use crate::bindings::aw::hooks::lifecycle as host;
use crate::{LifecycleEvent, Next, Result};

/// Observes the session: its start, each turn's end, its end, and errors it
/// went on after.
///
/// ```
/// use aw::prelude::*;
///
/// /// Logs every turn's end.
/// #[derive(serde::Deserialize)]
/// struct Turns;
///
/// #[aw::hook]
/// impl Lifecycle for Turns {
///     async fn notify(&self, event: LifecycleEvent, next: &Next<Self>) -> aw::Result<()> {
///         if matches!(event, LifecycleEvent::TurnEnd) {
///             aw::log!(info, "turn ended");
///         }
///         next.notify(event).await
///     }
/// }
/// ```
pub trait Lifecycle {
    /// Called for each event.
    async fn notify(&self, event: LifecycleEvent, next: &Next<Self>) -> Result<()>;
}

/// Tells the lifecycle stack about `event`.
pub async fn notify(event: LifecycleEvent) -> Result<()> {
    host::notify(event).await
}

impl<H: Lifecycle + ?Sized> Next<H> {
    /// Passes `event` to the next lifecycle hook.
    pub async fn notify(&self, event: LifecycleEvent) -> Result<()> {
        notify(event).await
    }
}

#[doc(hidden)]
pub mod export {
    use super::Lifecycle;
    use crate::{Init, LifecycleEvent, Next, Result};

    pub async fn notify<H: Lifecycle + Init + 'static>(event: LifecycleEvent) -> Result<()> {
        crate::init::instance::<H>()?.notify(event, &Next::new()).await
    }
}
