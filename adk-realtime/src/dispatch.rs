//! The tool calls a runner has under way, and how one of them is executed.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::{
    AdkError, ErrorCategory, ErrorComponent, LanePermit, ResourceLanes, RunConfig, Tool,
};
use futures::FutureExt;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::admission::{Admission, Place};
use crate::follow_up::FollowUp;

/// A runner's calls, shared with the tasks that run them.
#[derive(Debug)]
pub(crate) struct Dispatches {
    /// Decides when the single response owed after tool results may be requested.
    pub(crate) follow_up: parking_lot::Mutex<FollowUp>,
    admission: Admission,
    /// Calls whose result, and the response it owes, are not both sent.
    unsettled: AtomicUsize,
    /// Signalled when a call settles.
    settled: Notify,
    /// Since when the end of the session has waited for a call to settle. Kept here because an
    /// application may drop that wait for another branch of a `select!` and repeat it.
    waiting_since: parking_lot::Mutex<Option<Instant>>,
    /// Changes when the calls under way are given up.
    given_up: watch::Sender<()>,
}

impl Dispatches {
    pub(crate) fn new(max_concurrent: usize, follow_up: FollowUp) -> Arc<Self> {
        Arc::new(Self {
            follow_up: parking_lot::Mutex::new(follow_up),
            admission: Admission::new(max_concurrent),
            unsettled: AtomicUsize::new(0),
            settled: Notify::new(),
            waiting_since: Default::default(),
            given_up: watch::Sender::new(()),
        })
    }

    /// Counts a call as under way and takes its place in line. Called where the call is read,
    /// so calls keep the model's order and a `ResponseDone` read next knows about this one.
    pub(crate) fn start(self: &Arc<Self>, call_id: &str, overlaps: bool) -> Dispatched {
        self.unsettled.fetch_add(1, Ordering::AcqRel);
        self.follow_up.lock().tool_started();
        let place = Some(self.admission.enter(call_id, overlaps));
        Dispatched { dispatches: Arc::clone(self), place, given_up: self.given_up.subscribe() }
    }

    /// A new session took over, in which nothing is owed yet.
    pub(crate) fn session_replaced(&self) {
        self.follow_up.lock().session_replaced();
        *self.waiting_since.lock() = None;
    }

    /// Records that the result of `call_id` is about to be sent.
    pub(crate) fn sending<'a>(&'a self, call_id: &'a str) -> Sending<'a> {
        self.follow_up.lock().sending_result(call_id);
        Sending { dispatches: self, call_id, delivered: false }
    }

    /// Turns away every call that has not started.
    pub(crate) fn turn_away_waiting(&self) {
        self.admission.turn_away_waiting();
    }

    /// Waits until one more call has settled. Returns `false` when none is left, or when none
    /// settled within `limit`; those that are left are then given up.
    #[cfg(feature = "integration")]
    pub(crate) async fn settled(&self, limit: Duration) -> bool {
        let left = self.unsettled.load(Ordering::Acquire);
        if left == 0 {
            return false;
        }
        let waited = self.waiting_since.lock().get_or_insert_with(Instant::now).elapsed();
        let settled =
            tokio::time::timeout(limit.saturating_sub(waited), self.settled.notified()).await;
        *self.waiting_since.lock() = None;
        if settled.is_err() {
            tracing::warn!(
                tool.calls = left,
                "tool calls did not finish after the session ended; they are dropped"
            );
            self.given_up.send_replace(());
        }
        settled.is_ok()
    }
}

/// One call under way. It stops counting when it is dropped, so a call that panics, or whose
/// run is dropped, holds nothing back.
#[derive(Debug)]
pub(crate) struct Dispatched {
    dispatches: Arc<Dispatches>,
    place: Option<Place>,
    given_up: watch::Receiver<()>,
}

impl Dispatched {
    /// Completes when the calls under way are given up, this one among them.
    pub(crate) fn given_up(&self) -> impl Future<Output = ()> + use<> {
        let mut given_up = self.given_up.clone();
        async move {
            // The sender lives as long as this call does.
            let _ = given_up.changed().await;
        }
    }

    /// Waits until the call may run. `false` when it was turned away instead.
    pub(crate) async fn admitted(&self) -> bool {
        match &self.place {
            Some(place) => place.admitted().await,
            None => false,
        }
    }

    /// The tool is done: the next call may run, and the owed response no longer waits for it.
    pub(crate) fn finish(&mut self) {
        if self.place.take().is_some() {
            self.dispatches.follow_up.lock().tool_finished();
        }
    }
}

impl Drop for Dispatched {
    fn drop(&mut self) {
        self.finish();
        self.dispatches.unsettled.fetch_sub(1, Ordering::AcqRel);
        self.dispatches.settled.notify_one();
    }
}

/// A result on its way to the provider. One whose send fails or is dropped counts as not
/// delivered.
pub(crate) struct Sending<'a> {
    dispatches: &'a Dispatches,
    call_id: &'a str,
    delivered: bool,
}

impl Sending<'_> {
    /// The send returned.
    pub(crate) fn finish(mut self, delivered: bool) {
        self.delivered = delivered;
    }
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        self.dispatches.follow_up.lock().result_sent(self.call_id, self.delivered);
    }
}

/// Takes the resource lane `tool` names, if it names one.
///
/// Taken once the call is authorized, so a wait for approval never holds the lane, and before
/// its timeout starts, so time in the queue is not counted against the call.
///
/// # Errors
///
/// Returns the governance error when a kill switch freezes the wait.
pub(crate) async fn take_lane(
    tool: &dyn Tool,
    lanes: Arc<dyn ResourceLanes>,
    config: &RunConfig,
    app_name: &str,
) -> adk_core::Result<Option<LanePermit>> {
    let Some(lane) = tool.resource_lane() else { return Ok(None) };
    adk_core::take_resource_lane(lanes.as_ref(), config, app_name, lane, |_| async {})
        .await
        .map(Some)
}

/// Runs a tool's `execution`, on its `lane`, for at most `timeout`.
///
/// # Errors
///
/// Returns `tool.timeout` or `tool.panicked` when the call ended without an answer, in which
/// case its effect is unknown.
pub(crate) async fn execute<T>(
    name: &str,
    timeout: Duration,
    lane: Option<&LanePermit>,
    execution: impl Future<Output = T>,
) -> std::result::Result<T, AdkError> {
    let on_lane = async {
        match lane {
            Some(permit) => permit.hold_while(execution).await,
            None => execution.await,
        }
    };
    let ended =
        |category, code, message| AdkError::new(ErrorComponent::Tool, category, code, message);
    match tokio::time::timeout(timeout, AssertUnwindSafe(on_lane).catch_unwind()).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(_panic)) => {
            tracing::error!(tool.name = %name, "realtime tool panicked");
            Err(ended(ErrorCategory::Internal, "tool.panicked", format!("Tool '{name}' panicked")))
        }
        Err(_) => Err(ended(
            ErrorCategory::Timeout,
            "tool.timeout",
            format!("Tool '{name}' timed out after {timeout:?}"),
        )),
    }
}
