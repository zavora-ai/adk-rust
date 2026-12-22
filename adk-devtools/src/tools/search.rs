//! Running a workspace search off the async runtime.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adk_core::Result;

use crate::error::DevToolError;

/// Runs `search` on the blocking pool, so a large tree does not hold up the runtime's thread.
///
/// The flag it receives turns true once the caller no longer waits, since a blocking task
/// cannot be cancelled: `search` checks it at every entry.
pub(crate) async fn off_runtime<T: Send + 'static>(
    search: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> Result<T> {
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let stop = Stop(Arc::default());
    let flag = stop.0.clone();
    tokio::task::spawn_blocking(move || search(&flag)).await.map_err(|error| {
        DevToolError::Other(format!("the search did not complete: {error}")).into()
    })
}
