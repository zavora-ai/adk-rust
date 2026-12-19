//! Exclusive resource lanes: one tool call at a time on a resource every session shares.
//!
//! A tool that drives something only one caller can use at once — a desktop, a browser
//! profile, a serial device — names it in [`Tool::resource_lane`](crate::Tool::resource_lane).
//! After the governed path authorizes a call of such a tool, the agent takes the lane from
//! the run's [`ResourceLanes`] ([`InvocationContext::resource_lanes`](crate::InvocationContext::resource_lanes))
//! and holds it until the call ends (spec 3.8 §7.11):
//!
//! | Step | Lane |
//! |------|------|
//! | The governed path, approval waits included | Not held |
//! | The lane is busy | The call queues, first come first served; a [`LaneState::Queued`] event is emitted |
//! | The lane is taken | A [`LaneState::Acquired`] event is emitted; the tool's timeout starts after it |
//! | The call's attempts and retries | Held |
//! | The call ends | Released |
//!
//! A freeze ends a queued wait, and the call is refused as at its start.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{Event, Result, RunConfig};

/// [`Event::provider_metadata`] key of a lane event ([`Event::tool_lane`]).
pub const TOOL_LANE_KEY: &str = "adk.tool_lane";

/// Where a call stands on its resource lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LaneState {
    /// Another call holds the lane; this one waits for it.
    Queued,
    /// The call holds the lane and runs.
    Acquired,
}

/// A call's state on its lane, as a lane event carries it ([`Event::tool_lane_event`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct LaneEvent {
    /// The lane.
    pub lane: String,
    /// Where the call stands on it.
    pub state: LaneState,
    /// The tool called.
    pub tool_name: String,
    /// The call's function call ID.
    pub call_id: String,
}

impl Event {
    /// A partial event reporting that the call `call_id` of `tool_name` is `state` on `lane`.
    ///
    /// Like tool progress, it is never persisted and never a final response.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{Event, LaneState};
    ///
    /// let event = Event::tool_lane("inv-1", "desk", "call-1", "click", "desktop", LaneState::Queued);
    /// let lane = event.tool_lane_event().unwrap();
    /// assert_eq!((lane.lane.as_str(), lane.state), ("desktop", LaneState::Queued));
    /// assert!(event.llm_response.partial);
    /// ```
    pub fn tool_lane(
        invocation_id: impl Into<String>,
        author: impl Into<String>,
        call_id: impl Into<String>,
        tool_name: impl Into<String>,
        lane: impl Into<String>,
        state: LaneState,
    ) -> Self {
        let mut event = Event::new(invocation_id);
        event.author = author.into();
        event.llm_response.partial = true;
        let record = LaneEvent {
            lane: lane.into(),
            state,
            tool_name: tool_name.into(),
            call_id: call_id.into(),
        };
        if let Ok(json) = serde_json::to_string(&record) {
            event.provider_metadata.insert(TOOL_LANE_KEY.to_string(), json);
        }
        event
    }

    /// The lane state this event reports, when it is a lane event ([`Event::tool_lane`]).
    pub fn tool_lane_event(&self) -> Option<LaneEvent> {
        serde_json::from_str(self.provider_metadata.get(TOOL_LANE_KEY)?).ok()
    }
}

/// Held while a call runs on its lane; dropping it releases the lane.
pub struct LanePermit {
    lane: String,
    _held: Box<dyn std::any::Any + Send + Sync>,
}

impl LanePermit {
    /// A permit for `lane` that releases it when `held` is dropped.
    pub fn new(lane: impl Into<String>, held: impl std::any::Any + Send + Sync) -> Self {
        Self { lane: lane.into(), _held: Box::new(held) }
    }

    /// The lane this permit holds.
    pub fn lane(&self) -> &str {
        &self.lane
    }
}

impl std::fmt::Debug for LanePermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanePermit").field("lane", &self.lane).finish_non_exhaustive()
    }
}

/// Serialises tool calls that share a resource lane.
///
/// [`LaneRegistry`] keeps lanes in process memory. An implementation that spans processes
/// grants each lane to one holder at a time and releases it when the permit drops.
#[async_trait]
pub trait ResourceLanes: Send + Sync + std::fmt::Debug {
    /// Takes `lane` when it is free, without waiting.
    fn try_acquire(&self, lane: &str) -> Option<LanePermit>;

    /// Waits for `lane`, first come first served, and takes it.
    ///
    /// # Errors
    ///
    /// An implementation's error when the lane cannot be granted.
    async fn acquire(&self, lane: &str) -> Result<LanePermit>;
}

/// The in-process [`ResourceLanes`]: one first-come-first-served permit per lane name.
///
/// [`LaneRegistry::shared`] is the registry of the whole process, which every
/// [`InvocationContext`](crate::InvocationContext) returns unless its runner was given
/// another, so two runners in one process serialise the same lane.
///
/// # Example
///
/// ```rust
/// use adk_core::{LaneRegistry, ResourceLanes};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let lanes = LaneRegistry::new();
/// let first = lanes.try_acquire("desktop").expect("the lane is free");
/// assert!(lanes.try_acquire("desktop").is_none(), "one holder at a time");
/// assert!(lanes.try_acquire("printer").is_some(), "other lanes are independent");
/// drop(first);
/// assert!(lanes.acquire("desktop").await.is_ok());
/// # }
/// ```
#[derive(Debug, Default)]
pub struct LaneRegistry {
    lanes: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
}

impl LaneRegistry {
    /// An empty registry, independent of [`shared`](Self::shared).
    pub fn new() -> Self {
        Self::default()
    }

    /// The registry of the whole process.
    pub fn shared() -> Arc<LaneRegistry> {
        static SHARED: OnceLock<Arc<LaneRegistry>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(LaneRegistry::new())).clone()
    }

    fn lane(&self, lane: &str) -> Arc<tokio::sync::Semaphore> {
        self.lanes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(lane.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1)))
            .clone()
    }
}

#[async_trait]
impl ResourceLanes for LaneRegistry {
    fn try_acquire(&self, lane: &str) -> Option<LanePermit> {
        let permit = self.lane(lane).try_acquire_owned().ok()?;
        Some(LanePermit::new(lane, permit))
    }

    async fn acquire(&self, lane: &str) -> Result<LanePermit> {
        // The semaphore is never closed, so the wait ends only with the permit.
        let permit = self.lane(lane).acquire_owned().await.map_err(|_| {
            crate::AdkError::tool(format!("resource lane '{lane}' was closed while waiting"))
        })?;
        Ok(LanePermit::new(lane, permit))
    }
}

/// Takes `lane` for one call, reporting [`LaneState::Queued`] when it must wait and
/// [`LaneState::Acquired`] once it holds the lane; `LlmAgent` and `CodeActAgent` share it.
///
/// # Errors
///
/// Returns the run's governance error when a freeze ends the wait, and the registry's error
/// when the lane cannot be granted.
///
/// # Example
///
/// ```rust
/// use adk_core::{LaneRegistry, LaneState, ResourceLanes, RunConfig, take_resource_lane};
/// use std::sync::Mutex;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> adk_core::Result<()> {
/// let lanes = LaneRegistry::new();
/// let reported = Mutex::new(Vec::new());
/// let report = |state| {
///     reported.lock().unwrap().push(state);
///     async {}
/// };
/// let permit = take_resource_lane(&lanes, &RunConfig::default(), "desktop", report).await?;
/// assert_eq!(permit.lane(), "desktop");
/// assert_eq!(*reported.lock().unwrap(), [LaneState::Acquired]);
/// # Ok(())
/// # }
/// ```
pub async fn take_resource_lane<F, Fut>(
    lanes: &dyn ResourceLanes,
    config: &RunConfig,
    lane: &str,
    report: F,
) -> Result<LanePermit>
where
    F: Fn(LaneState) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let permit = match lanes.try_acquire(lane) {
        Some(permit) => permit,
        None => {
            tracing::info!(resource.lane = %lane, "resource lane busy; the call queues");
            report(LaneState::Queued).await;
            tokio::select! {
                biased;
                refusal = config.governance_refused() => return Err(refusal),
                permit = lanes.acquire(lane) => permit?,
            }
        }
    };
    report(LaneState::Acquired).await;
    Ok(permit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_busy_lane_queues_first_come_first_served() {
        let lanes = Arc::new(LaneRegistry::new());
        let held = lanes.try_acquire("desktop").unwrap();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut waiters = Vec::new();
        for caller in 0..3 {
            let (lanes, order) = (lanes.clone(), order.clone());
            waiters.push(tokio::spawn(async move {
                let _permit = lanes.acquire("desktop").await.unwrap();
                order.lock().unwrap().push(caller);
            }));
            // Each waiter joins the queue before the next is spawned.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(held);
        for waiter in waiters {
            waiter.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), [0, 1, 2]);
    }

    #[tokio::test]
    async fn a_freeze_ends_a_queued_wait() {
        let lanes = LaneRegistry::new();
        let _held = lanes.try_acquire("desktop").unwrap();
        let control = crate::GovernanceControl::new();
        let config = RunConfig::builder().governance(control.clone()).build();
        let reported = std::sync::Mutex::new(Vec::new());
        let report = |state| {
            reported.lock().unwrap().push(state);
            async {}
        };
        let (taken, ()) =
            tokio::join!(take_resource_lane(&lanes, &config, "desktop", report), async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                control.freeze("incident");
            });
        assert_eq!(taken.unwrap_err().code, crate::GOVERNANCE_FROZEN_CODE);
        assert_eq!(*reported.lock().unwrap(), [LaneState::Queued]);
    }

    #[test]
    fn a_lane_event_round_trips_through_the_event() {
        let event = Event::tool_lane("inv", "agent", "c1", "click", "desktop", LaneState::Acquired);
        assert_eq!(
            event.tool_lane_event(),
            Some(LaneEvent {
                lane: "desktop".into(),
                state: LaneState::Acquired,
                tool_name: "click".into(),
                call_id: "c1".into(),
            })
        );
        assert_eq!(Event::new("inv").tool_lane_event(), None);
    }
}
