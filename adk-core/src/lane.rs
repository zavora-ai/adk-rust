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
//! | The lane is taken while the run's task is paused | Released until the task is resumed, then taken again |
//! | The lane is taken | A [`LaneState::Acquired`] event is emitted; the tool's timeout starts after it |
//! | The call's attempts and retries | Held |
//! | The call ends | Released |
//!
//! A freeze ends a queued wait, and the call is refused as at its start.
//!
//! Lanes are named per application: [`take_resource_lane`] takes `lane` of `scope` (the app
//! name), so two apps in one process never queue behind each other's `desktop`. A call made
//! inside a call that holds a lane — a delegated agent's tool, for example — takes that lane
//! from its holder, one nested call at a time, rather than waiting for the holder to finish.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{Event, Result, RunConfig};

tokio::task_local! {
    /// The lanes the call this task runs inside holds, each with the permit its nested calls
    /// take in turn.
    static HELD_LANES: HeldLanes;
}

/// Lanes held by the enclosing calls, by scoped name.
#[derive(Clone, Default)]
struct HeldLanes(Arc<HashMap<String, Arc<tokio::sync::Semaphore>>>);

/// The scoped name of `lane` of `scope` in a [`ResourceLanes`].
fn scoped(scope: &str, lane: &str) -> String {
    format!("{scope}/{lane}")
}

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
    /// The scoped lane name and its nested lane, set by [`take_resource_lane`], so
    /// [`LanePermit::hold_while`] can hand the lane to calls made inside the call.
    nested: Option<(String, Arc<tokio::sync::Semaphore>)>,
}

impl LanePermit {
    /// A permit for `lane` that releases it when `held` is dropped.
    pub fn new(lane: impl Into<String>, held: impl std::any::Any + Send + Sync) -> Self {
        Self { lane: lane.into(), _held: Box::new(held), nested: None }
    }

    /// The lane this permit holds.
    pub fn lane(&self) -> &str {
        &self.lane
    }

    /// Runs `call` as the holder of this permit's lane: a call made inside it that names the
    /// same lane takes it from this holder, one nested call at a time, instead of waiting for
    /// the lane this call holds. `LlmAgent` and `CodeActAgent` run each tool call this way.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{LaneRegistry, RunConfig, take_resource_lane};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> adk_core::Result<()> {
    /// let lanes = LaneRegistry::new();
    /// let config = RunConfig::default();
    /// let report = |_| async {};
    /// let outer = take_resource_lane(&lanes, &config, "app", "desktop", report).await?;
    /// // A delegated call inside the outer call takes the lane without waiting for it.
    /// let nested = outer
    ///     .hold_while(take_resource_lane(&lanes, &config, "app", "desktop", report))
    ///     .await?;
    /// assert_eq!(nested.lane(), "desktop");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn hold_while<F: std::future::Future>(&self, call: F) -> F::Output {
        let Some((name, nested)) = &self.nested else { return call.await };
        let mut held = HELD_LANES.try_with(|held| (*held.0).clone()).unwrap_or_default();
        held.insert(name.clone(), nested.clone());
        HELD_LANES.scope(HeldLanes(Arc::new(held)), call).await
    }
}

/// Runs `call`, which a task of its own runs, with the lanes the current call holds, so a call
/// it makes still takes them from their holder. A tool that runs a delegated agent on a
/// spawned task wraps the task's future with it.
///
/// # Example
///
/// ```rust
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let task = tokio::spawn(adk_core::carry_held_lanes(async { 1 + 1 }));
/// assert_eq!(task.await.unwrap(), 2);
/// # }
/// ```
pub fn carry_held_lanes<F: std::future::Future>(
    call: F,
) -> impl std::future::Future<Output = F::Output> {
    let held = HELD_LANES.try_with(Clone::clone).unwrap_or_default();
    HELD_LANES.scope(held, call)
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

/// Takes `lane` of `scope` (the app name) for one call, reporting [`LaneState::Queued`] when it
/// must wait and [`LaneState::Acquired`] once it holds the lane; `LlmAgent` and `CodeActAgent`
/// share it.
///
/// `lanes` is asked for `"{scope}/{lane}"`, so apps sharing a registry never share a lane. A
/// call made inside a call that holds the lane ([`LanePermit::hold_while`]) takes it from that
/// holder, one nested call at a time. While the run's task is paused
/// ([`GovernanceControl::pause_task`](crate::GovernanceControl::pause_task)), the lane is
/// released and taken again once the task is resumed, so a paused task's call never starts
/// and never holds the lane.
///
/// # Errors
///
/// Returns the run's governance error when a freeze ends a wait, and the registry's error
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
/// let permit = take_resource_lane(&lanes, &RunConfig::default(), "app", "desktop", report).await?;
/// assert_eq!(permit.lane(), "desktop");
/// assert_eq!(*reported.lock().unwrap(), [LaneState::Acquired]);
/// # Ok(())
/// # }
/// ```
pub async fn take_resource_lane<F, Fut>(
    lanes: &dyn ResourceLanes,
    config: &RunConfig,
    scope: &str,
    lane: &str,
    report: F,
) -> Result<LanePermit>
where
    F: Fn(LaneState) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let name = scoped(scope, lane);
    let holder = HELD_LANES.try_with(|held| held.0.get(&name).cloned()).ok().flatten();
    let mut queued = false;
    loop {
        let held: Box<dyn std::any::Any + Send + Sync> = match &holder {
            Some(nested) => match nested.clone().try_acquire_owned() {
                Ok(permit) => Box::new(permit),
                Err(_) => {
                    if !queued {
                        tracing::info!(resource.lane = %lane, "nested lane busy; the call queues");
                        report(LaneState::Queued).await;
                        queued = true;
                    }
                    tokio::select! {
                        biased;
                        refusal = config.governance_refused() => return Err(refusal),
                        permit = nested.clone().acquire_owned() => Box::new(permit.map_err(|_| {
                            crate::AdkError::tool(format!("resource lane '{lane}' was closed while waiting"))
                        })?),
                    }
                }
            },
            None => match lanes.try_acquire(&name) {
                Some(permit) => Box::new(permit),
                None => {
                    if !queued {
                        tracing::info!(resource.lane = %lane, "resource lane busy; the call queues");
                        report(LaneState::Queued).await;
                        queued = true;
                    }
                    tokio::select! {
                        biased;
                        refusal = config.governance_refused() => return Err(refusal),
                        permit = lanes.acquire(&name) => Box::new(permit?),
                    }
                }
            },
        };
        // A task paused while the call queued holds its call here, with the lane released.
        if let Some(task) = config.task().filter(|task| config.is_task_paused(task)) {
            drop(held);
            tracing::info!(
                resource.lane = %lane,
                governance.task = %task,
                "task paused; the call releases its lane until the task is resumed"
            );
            tokio::select! {
                biased;
                refusal = config.governance_refused() => return Err(refusal),
                () = config.task_resumed(task) => continue,
            }
        }
        report(LaneState::Acquired).await;
        return Ok(LanePermit {
            lane: lane.to_string(),
            _held: held,
            nested: Some((name, Arc::new(tokio::sync::Semaphore::new(1)))),
        });
    }
}

/// Holds a call that passed authorization while the run's task is paused, until the task is
/// resumed or a freeze ends the wait (spec 3.8 §7.11): the call's boundary is after its
/// approval wait too, so a call a person approved while the task was paused does not start.
/// [`take_resource_lane`] holds a call that names a lane the same way; `LlmAgent` and
/// `CodeActAgent` call this for a tool without one.
///
/// # Errors
///
/// Returns the run's governance error when a freeze ends the wait.
///
/// # Example
///
/// ```rust
/// use adk_core::{RunConfig, wait_while_task_paused};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> adk_core::Result<()> {
/// // A run whose task is not paused goes on at once.
/// wait_while_task_paused(&RunConfig::builder().task("invoice-42").build(), "pay").await?;
/// # Ok(())
/// # }
/// ```
pub async fn wait_while_task_paused(config: &RunConfig, tool_name: &str) -> Result<()> {
    let Some(task) = config.task().filter(|task| config.is_task_paused(task)) else {
        return Ok(());
    };
    tracing::info!(
        tool.name = %tool_name,
        governance.task = %task,
        "task paused after the call was authorized; it waits until the task is resumed"
    );
    tokio::select! {
        biased;
        refusal = config.governance_refused() => Err(refusal),
        () = config.task_resumed(task) => Ok(()),
    }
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
        let _held = lanes.try_acquire("app/desktop").unwrap();
        let control = crate::GovernanceControl::new();
        let config = RunConfig::builder().governance(control.clone()).build();
        let reported = std::sync::Mutex::new(Vec::new());
        let report = |state| {
            reported.lock().unwrap().push(state);
            async {}
        };
        let (taken, ()) =
            tokio::join!(take_resource_lane(&lanes, &config, "app", "desktop", report), async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                control.freeze("incident");
            });
        assert_eq!(taken.unwrap_err().code, crate::GOVERNANCE_FROZEN_CODE);
        assert_eq!(*reported.lock().unwrap(), [LaneState::Queued]);
    }

    /// E-CORE-6: lanes are named per app, so two apps never queue behind each other.
    #[tokio::test]
    async fn two_apps_never_share_a_lane() {
        let lanes = LaneRegistry::new();
        let config = RunConfig::default();
        let report = |_| async {};
        let _a = take_resource_lane(&lanes, &config, "app-a", "desktop", report).await.unwrap();
        let b = tokio::time::timeout(
            Duration::from_millis(100),
            take_resource_lane(&lanes, &config, "app-b", "desktop", report),
        )
        .await;
        assert!(b.is_ok_and(|taken| taken.is_ok()), "app B takes its own desktop at once");
    }

    /// E-CORE-6: a call made inside the holder of a lane takes it from the holder, one nested
    /// call at a time, instead of deadlocking on the lane its own caller holds.
    #[tokio::test]
    async fn a_nested_call_takes_the_lane_from_its_holder_one_at_a_time() {
        let lanes = LaneRegistry::new();
        let config = RunConfig::default();
        let report = |_| async {};
        let outer = take_resource_lane(&lanes, &config, "app", "desktop", report).await.unwrap();
        outer
            .hold_while(async {
                let first = tokio::time::timeout(
                    Duration::from_millis(100),
                    take_resource_lane(&lanes, &config, "app", "desktop", report),
                )
                .await
                .expect("the nested call never waits for its holder")
                .unwrap();
                let second = tokio::time::timeout(
                    Duration::from_millis(50),
                    take_resource_lane(&lanes, &config, "app", "desktop", report),
                )
                .await;
                assert!(second.is_err(), "nested calls take the lane one at a time");
                drop(first);
                // A spawned task that carries the held lanes takes it from the holder too.
                let carried = tokio::spawn(carry_held_lanes({
                    let lanes = LaneRegistry::new();
                    async move {
                        take_resource_lane(
                            &lanes,
                            &RunConfig::default(),
                            "app",
                            "desktop",
                            |_| async {},
                        )
                        .await
                        .map(|permit| permit.lane().to_string())
                    }
                }));
                assert_eq!(carried.await.unwrap().unwrap(), "desktop");
            })
            .await;
        assert!(
            lanes.try_acquire("app/desktop").is_none(),
            "the outer call still holds the lane in the registry"
        );
        drop(outer);
        assert!(lanes.try_acquire("app/desktop").is_some());
    }

    /// E-CORE-5: a task paused while its call queued for the lane holds the call with the lane
    /// released; the call takes the lane again once the task is resumed.
    #[tokio::test]
    async fn a_task_paused_while_its_call_queues_releases_the_lane_until_resumed() {
        let lanes = Arc::new(LaneRegistry::new());
        let control = crate::GovernanceControl::new();
        let config = RunConfig::builder().governance(control.clone()).task("invoice-42").build();
        let held = lanes.try_acquire("app/desktop").unwrap();
        let waiter = {
            let (lanes, config) = (lanes.clone(), config.clone());
            tokio::spawn(async move {
                take_resource_lane(lanes.as_ref(), &config, "app", "desktop", |_| async {}).await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        control.pause_task("invoice-42", "a person steps in");
        drop(held);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished(), "the paused task's call does not start");
        assert!(lanes.try_acquire("app/desktop").is_some(), "and does not hold the lane");
        control.resume_task("invoice-42");
        let permit = waiter.await.unwrap().unwrap();
        assert_eq!(permit.lane(), "desktop");
    }

    /// E-CORE-5: a call authorized while its task was paused, as after an approval wait, waits
    /// for the task to be resumed before it starts; a freeze ends the wait with its refusal.
    #[tokio::test]
    async fn an_authorized_call_of_a_paused_task_waits_until_resumed() {
        let control = crate::GovernanceControl::new();
        let config = RunConfig::builder().governance(control.clone()).task("invoice-42").build();
        control.pause_task("invoice-42", "a person steps in");
        let waiter = {
            let config = config.clone();
            tokio::spawn(async move { wait_while_task_paused(&config, "pay").await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished(), "the call does not start while the task is paused");
        control.resume_task("invoice-42");
        waiter.await.unwrap().unwrap();

        control.pause_task("invoice-42", "again");
        let frozen = {
            let config = config.clone();
            tokio::spawn(async move { wait_while_task_paused(&config, "pay").await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        control.freeze("incident");
        assert_eq!(frozen.await.unwrap().unwrap_err().code, crate::GOVERNANCE_FROZEN_CODE);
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
