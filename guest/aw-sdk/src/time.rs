//! Waiting without blocking the component.

use std::time::Duration;

/// Waits for `duration` while other tasks of the component run.
///
/// ```no_run
/// # async fn demo() {
/// aw::sleep(std::time::Duration::from_millis(100)).await;
/// # }
/// ```
pub async fn sleep(duration: Duration) {
    let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    crate::bindings::wasi::clocks::monotonic_clock::wait_for(nanos).await;
}
