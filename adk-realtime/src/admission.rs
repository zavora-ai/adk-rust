//! Decides when a tool call that was dispatched may run.
//!
//! Two rules apply on every runner: only so many calls run at once, and the deliveries of one
//! call run one after another. A provider may deliver a call again while its tool is still
//! running. Beside each other, the second run would find no outcome in the action ledger and
//! answer the call as unknown; in turn, it is answered from the first one's record.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

/// Admits a session's tool calls.
#[derive(Debug)]
pub(crate) struct Admission {
    permits: Arc<Semaphore>,
    /// The calls that run or wait, by call ID.
    calls: parking_lot::Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

/// A call's place among those running, given up when dropped.
#[derive(Debug)]
pub(crate) struct Admitted {
    _permit: Option<OwnedSemaphorePermit>,
    _turn: OwnedMutexGuard<()>,
}

impl Admission {
    /// Admits up to `max_concurrent` calls at once.
    pub(crate) fn new(max_concurrent: usize) -> Self {
        Self { permits: Arc::new(Semaphore::new(max_concurrent)), calls: Default::default() }
    }

    /// Waits until no earlier delivery of `call_id` runs and a place is free.
    pub(crate) async fn admit(&self, call_id: &str) -> Admitted {
        let call = {
            let mut calls = self.calls.lock();
            // A delivery that runs or waits holds a reference of its own.
            calls.retain(|_, call| Arc::strong_count(call) > 1);
            Arc::clone(calls.entry(call_id.to_string()).or_default())
        };
        // The turn first, so a repeated call waits without taking a place.
        let turn = call.lock_owned().await;
        // Never closed, so acquiring fails only if it were.
        let permit = Arc::clone(&self.permits).acquire_owned().await.ok();
        Admitted { _permit: permit, _turn: turn }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    #[tokio::test]
    async fn a_repeated_call_waits_for_the_first_and_takes_no_place() {
        let admission = Admission::new(2);
        let first = admission.admit("a").await;
        let mut repeat = Box::pin(admission.admit("a"));
        assert!((&mut repeat).now_or_never().is_none());
        assert!(admission.admit("b").now_or_never().is_some(), "the second place is free");
        drop(first);
        assert!(repeat.now_or_never().is_some());
    }

    #[tokio::test]
    async fn calls_beyond_the_bound_wait() {
        let admission = Admission::new(1);
        let first = admission.admit("a").await;
        assert!(admission.admit("b").now_or_never().is_none());
        drop(first);
        assert!(admission.admit("b").now_or_never().is_some());
    }

    #[tokio::test]
    async fn finished_calls_are_forgotten() {
        let admission = Admission::new(1);
        for call_id in ["a", "b", "c"] {
            drop(admission.admit(call_id).await);
        }
        assert_eq!(admission.calls.lock().len(), 1);
    }
}
