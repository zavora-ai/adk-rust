//! Checks that a store operation holds nobody up while its caller is not polled.
//!
//! A stream that runs work and yields events stops polling the work at each yield. An operation
//! that keeps a database transaction open across its own `.await`s then keeps the transaction's
//! locks until the stream is polled again. `run_on_own_task` prevents it.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

/// How long a paused operation is left before the other one starts, so that whatever it asked
/// its database for has been done.
const SETTLE: Duration = Duration::from_millis(20);
/// How long the other operation may take. Shorter than any busy or lock timeout a store sets.
const LIMIT: Duration = Duration::from_secs(5);
/// More suspension points than any one store operation has.
const MAX_PAUSES: usize = 200;

/// Polls `operation` until it suspended `pauses` times, or returns `None` when it completed.
async fn pause_at<F: Future>(operation: F, pauses: usize) -> Option<Pin<Box<F>>> {
    let mut paused = Box::pin(operation);
    let mut seen = 0;
    let finished = poll_fn(|cx| match paused.as_mut().poll(cx) {
        Poll::Ready(_) => Poll::Ready(true),
        Poll::Pending => {
            seen += 1;
            if seen == pauses { Poll::Ready(false) } else { Poll::Pending }
        }
    })
    .await;
    (!finished).then_some(paused)
}

/// Pauses `operation` at each of its suspension points in turn and checks that `other` finishes
/// while it stays paused.
///
/// `operation` is started once per suspension point, and stops being polled there; `other` then
/// runs, and the paused operation finishes after it. The check ends when `operation` completes
/// before the next suspension point. `other` is what the paused operation would hold up: any
/// write to the same file for SQLite, and the same operation on the same rows through another
/// handle for a database that locks rows.
///
/// # Panics
///
/// Panics when `other` does not finish within five seconds.
pub async fn holds_nobody_up<F, O>(
    name: &str,
    mut operation: impl FnMut() -> F,
    mut other: impl FnMut() -> O,
) where
    F: Future,
    O: Future,
{
    for pauses in 1..=MAX_PAUSES {
        let Some(paused) = pause_at(operation(), pauses).await else {
            return;
        };
        // `paused` is alive and nobody polls it.
        tokio::time::sleep(SETTLE).await;
        assert!(
            tokio::time::timeout(LIMIT, other()).await.is_ok(),
            "`{name}`, not polled after suspension {pauses}, holds up the other operation"
        );
        paused.await;
    }
    panic!("`{name}` was still suspended after {MAX_PAUSES} suspensions");
}

/// Drops `operation` at each of its suspension points in turn, as a cancelled run does, and
/// calls `check` with the number of the suspension point after each drop.
///
/// The drops end when `operation` completes before the next suspension point.
pub async fn dropped_at_each_pause<F: Future>(
    mut operation: impl FnMut() -> F,
    mut check: impl AsyncFnMut(usize),
) {
    for pauses in 1..=MAX_PAUSES {
        match pause_at(operation(), pauses).await {
            Some(paused) => drop(paused),
            None => return,
        }
        check(pauses).await;
    }
    panic!("the operation was still suspended after {MAX_PAUSES} suspensions");
}
