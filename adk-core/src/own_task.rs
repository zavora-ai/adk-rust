//! Work that finishes whether or not its caller is polled.

use std::future::Future;

use tracing::Instrument as _;

/// Runs `work` on its own task and waits for its output, so a database operation in `work` ends
/// even while nobody polls the caller.
///
/// A stream that merges several futures, such as a `ParallelAgent`'s or a plan's, stops polling
/// them all at each event it yields, and the runner saves that event before it asks for the next
/// one. A transaction left open there keeps its locks: on SQLite the save waits for the write
/// lock and fails with `database is locked` once the busy timeout passes. A single statement
/// left there keeps its connection, or its place in line for one: with more agents than the pool
/// has connections, the save fails with `pool timed out while waiting for an open connection`.
///
/// `work` also finishes when the returned future is dropped, so a cancelled run leaves its write
/// complete. It runs in the caller's tracing span and without the caller's task-local values.
///
/// # Panics
///
/// Panics with the payload of `work` when `work` panics, and outside a Tokio runtime.
pub async fn run_on_own_task<F>(work: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match tokio::spawn(work.in_current_span()).await {
        Ok(output) => output,
        Err(error) => match error.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            // Only a runtime that shuts down cancels the task, and it drops this future next.
            Err(_) => std::future::pending().await,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::*;

    #[tokio::test]
    async fn work_finishes_while_its_caller_is_not_polled_or_dropped() {
        for dropped in [false, true] {
            let (finish, finished) = oneshot::channel();
            let mut caller = Box::pin(run_on_own_task(async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                finish.send(7).unwrap();
                8
            }));
            assert!(futures::poll!(&mut caller).is_pending());
            let caller = (!dropped).then_some(caller);
            assert_eq!(finished.await, Ok(7));
            if let Some(caller) = caller {
                assert_eq!(caller.await, 8);
            }
        }
    }

    #[test]
    fn work_a_shutdown_stops_is_never_reported_as_done() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (started, begun) = std::sync::mpsc::channel();
        let (done, reported) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            run_on_own_task(async move {
                started.send(()).unwrap();
                std::future::pending::<()>().await;
            })
            .await;
            done.send(()).unwrap();
        });
        begun.recv().unwrap();
        drop(runtime);
        assert!(reported.recv().is_err());
    }

    #[tokio::test]
    #[should_panic(expected = "the work failed")]
    async fn a_panic_reaches_the_caller() {
        run_on_own_task(async { panic!("the work failed") }).await
    }
}
