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
/// Outside a Tokio runtime `work` runs in the caller.
///
/// # Panics
///
/// Panics with the payload of `work` when `work` panics, and with a message when the runtime
/// stops before `work` ends. The last one reaches only a caller that the shutdown does not
/// drop, such as one that blocks a thread, and lets that shutdown end.
pub async fn run_on_own_task<F>(work: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return work.await;
    };
    match runtime.spawn(work.in_current_span()).await {
        Ok(output) => output,
        Err(error) => match error.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            Err(_) => panic!(
                "the Tokio runtime stopped before a database operation ended, so its outcome is \
                 unknown; wait for running work before you drop the runtime"
            ),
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
    fn work_outside_a_runtime_runs_in_its_caller() {
        assert_eq!(futures::executor::block_on(run_on_own_task(async { 7 })), 7);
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

    #[test]
    fn a_shutdown_does_not_wait_for_a_caller_that_blocks_a_thread() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        let (started, begun) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || {
            handle.block_on(run_on_own_task(async move {
                started.send(()).unwrap();
                std::future::pending::<()>().await;
            }));
        });
        begun.recv().unwrap();
        let (stopped, stop) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(runtime);
            stopped.send(()).unwrap();
        });
        stop.recv_timeout(Duration::from_secs(10)).expect("the shutdown waits for the caller");
    }

    #[tokio::test]
    #[should_panic(expected = "the work failed")]
    async fn a_panic_reaches_the_caller() {
        run_on_own_task(async { panic!("the work failed") }).await
    }
}
