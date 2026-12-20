//! Exclusive resource lanes through runners (spec 3.8 §7.11, scenario S7): calls of tools that
//! name one lane run one at a time across sessions, a queued call reports `Queued` and then
//! `Acquired`, time queued is not counted against the tool's timeout, and a call waiting for a
//! person's approval holds no lane.
//!
//! Each session runs on its own runner and scripted model; the runners share one
//! `LaneRegistry`, as runners in one process share `LaneRegistry::shared` by default.

use adk_agent::LlmAgentBuilder;
use adk_core::{
    Content, Event, EventStream, LaneRegistry, LaneState, Llm, Part, PolicyDecision, ResourceLanes,
    Result, RunConfig, SessionId, Tool, ToolConfirmationDecision, ToolConfirmationHandler,
    ToolConfirmationRequest, ToolContext, ToolPolicy, ToolPolicyRequest, UserId,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// How many calls on the lane run at once, and the most that ever did.
#[derive(Default)]
struct Overlap {
    running: AtomicUsize,
    most: AtomicUsize,
}

/// A tool on the `desktop` lane. With a `gate`, a call signals `entered` and waits for the
/// gate before returning, and is exempt from the agent's tool timeout.
struct Desktop {
    name: &'static str,
    gate: Option<(Arc<Notify>, Arc<Notify>)>,
    overlap: Arc<Overlap>,
}

#[async_trait]
impl Tool for Desktop {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "acts on the desktop"
    }

    fn resource_lane(&self) -> Option<&str> {
        Some("desktop")
    }

    fn timeout_override(&self) -> Option<Option<Duration>> {
        self.gate.as_ref().map(|_| None)
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        let now = self.overlap.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.overlap.most.fetch_max(now, Ordering::SeqCst);
        if let Some((entered, gate)) = &self.gate {
            entered.notify_one();
            gate.notified().await;
        }
        self.overlap.running.fetch_sub(1, Ordering::SeqCst);
        Ok(json!({ "status": "done" }))
    }
}

/// A runner for `session` whose model calls `tool` once and then answers.
async fn runner(session: &str, tool: Arc<Desktop>, lanes: Arc<LaneRegistry>) -> Runner {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".to_string(),
            user_id: "ana".to_string(),
            session_id: Some(session.to_string()),
            state: Default::default(),
        })
        .await
        .unwrap();
    let model = ScriptedLlm::new(
        "scripted",
        [ScriptedResponse::function_call(tool.name, json!({})), ScriptedResponse::text("done")],
    );
    let agent = LlmAgentBuilder::new("desk")
        .model(Arc::new(model) as Arc<dyn Llm>)
        .tool(tool)
        .tool_timeout(Duration::from_millis(100))
        .build()
        .unwrap();
    Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .resource_lanes(lanes)
        .build()
        .unwrap()
}

async fn start(runner: &Runner, session: &str, config: Option<RunConfig>) -> EventStream {
    runner
        .run_with_config(
            UserId::new("ana").unwrap(),
            SessionId::new(session).unwrap(),
            Content::new("user").with_text("go"),
            config,
        )
        .await
        .unwrap()
}

/// Reads `stream` into `events` until it reports `state` on its lane.
async fn until_lane(stream: &mut EventStream, events: &mut Vec<Event>, state: LaneState) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = stream.next().await {
            let event = event.expect("the run must not fail");
            let reached = event.tool_lane_event().is_some_and(|lane| lane.state == state);
            events.push(event);
            if reached {
                return;
            }
        }
        panic!("the run ended before reporting {state:?}");
    })
    .await
    .expect("the run reports its lane state");
}

/// Reads the rest of `stream` into `events`.
async fn finish(mut stream: EventStream, mut events: Vec<Event>) -> Vec<Event> {
    while let Some(event) = stream.next().await {
        events.push(event.expect("the run must not fail"));
    }
    events
}

fn lane_states(events: &[Event]) -> Vec<LaneState> {
    events.iter().filter_map(Event::tool_lane_event).map(|lane| lane.state).collect()
}

/// What the tools answered, in order.
fn answers(events: &[Event]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .flat_map(|content| &content.parts)
        .filter_map(|part| match part {
            Part::FunctionResponse { function_response, .. } => {
                Some(function_response.response.clone())
            }
            _ => None,
        })
        .collect()
}

/// Two sessions that both need the desktop run one after the other, with a `Queued` event
/// between; the second waits longer than its tool timeout and still runs.
#[tokio::test]
async fn two_sessions_take_the_desktop_one_after_the_other() {
    let lanes = Arc::new(LaneRegistry::new());
    let overlap = Arc::new(Overlap::default());
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hold = Arc::new(Desktop {
        name: "hold",
        gate: Some((entered.clone(), release.clone())),
        overlap: overlap.clone(),
    });
    let click = Arc::new(Desktop { name: "click", gate: None, overlap: overlap.clone() });
    let first = runner("s1", hold, lanes.clone()).await;
    let second = runner("s2", click, lanes.clone()).await;

    let mut holding = start(&first, "s1", None).await;
    let mut first_events = Vec::new();
    until_lane(&mut holding, &mut first_events, LaneState::Acquired).await;
    let mut queued = start(&second, "s2", None).await;
    let mut second_events = Vec::new();
    until_lane(&mut queued, &mut second_events, LaneState::Queued).await;

    // Longer than the click's 100 ms timeout, which starts only once it holds the lane.
    tokio::time::sleep(Duration::from_millis(300)).await;
    release.notify_one();
    let (first_events, second_events) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(finish(holding, first_events), finish(queued, second_events))
    })
    .await
    .expect("both runs finish");

    assert_eq!(lane_states(&first_events), [LaneState::Acquired]);
    assert_eq!(lane_states(&second_events), [LaneState::Queued, LaneState::Acquired]);
    assert_eq!(answers(&second_events), [json!({ "status": "done" })], "the click ran");
    assert_eq!(answers(&first_events), [json!({ "status": "done" })]);
    assert_eq!(overlap.most.load(Ordering::SeqCst), 1, "the calls never overlapped");
}

/// Requires a person's approval for every call.
#[derive(Debug)]
struct AsksAPerson;

#[async_trait]
impl ToolPolicy for AsksAPerson {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        PolicyDecision::require_approval("a person approves desktop actions")
    }
}

/// Signals `asked`, then approves once `approve` is notified.
#[derive(Debug)]
struct ApprovesWhenTold {
    asked: Arc<Notify>,
    approve: Arc<Notify>,
}

#[async_trait]
impl ToolConfirmationHandler for ApprovesWhenTold {
    async fn decide(&self, _request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        self.asked.notify_one();
        self.approve.notified().await;
        Ok(ToolConfirmationDecision::Approve)
    }
}

/// A call waiting for a person's approval holds no lane: another session's call on the lane
/// runs to the end meanwhile, without queueing.
#[tokio::test]
async fn a_call_waiting_for_approval_holds_no_lane() {
    let lanes = Arc::new(LaneRegistry::new());
    let overlap = Arc::new(Overlap::default());
    let tool = || Arc::new(Desktop { name: "click", gate: None, overlap: overlap.clone() });
    let first = runner("s1", tool(), lanes.clone()).await;
    let second = runner("s2", tool(), lanes.clone()).await;
    let (asked, approve) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let config = RunConfig::builder()
        .tool_policy(Arc::new(AsksAPerson))
        .tool_confirmation_handler(Arc::new(ApprovesWhenTold {
            asked: asked.clone(),
            approve: approve.clone(),
        }))
        .build();

    let waiting = start(&first, "s1", Some(config)).await;
    let other = async {
        asked.notified().await;
        assert!(lanes.try_acquire("desk/desktop").is_some(), "the approval wait holds the lane");
        let events = finish(start(&second, "s2", None).await, Vec::new()).await;
        approve.notify_one();
        events
    };
    let (first_events, second_events) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(finish(waiting, Vec::new()), other)
    })
    .await
    .expect("the other session's call does not wait for the approval");

    assert_eq!(lane_states(&second_events), [LaneState::Acquired], "it never queued");
    assert_eq!(answers(&second_events), [json!({ "status": "done" })]);
    assert_eq!(lane_states(&first_events), [LaneState::Acquired]);
    assert_eq!(answers(&first_events), [json!({ "status": "done" })]);
}

/// A tool on the `desktop` lane that records whether the lanes its context reaches show the
/// lane held, as they do when they are its invocation's.
struct SeesItsLanes {
    held: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl Tool for SeesItsLanes {
    fn name(&self) -> &str {
        "look"
    }
    fn description(&self) -> &str {
        "looks at the desktop"
    }
    fn resource_lane(&self) -> Option<&str> {
        Some("desktop")
    }
    async fn execute(&self, ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        let held = ctx.resource_lanes().try_acquire("desk/desktop").is_none();
        self.held.store(held, Ordering::SeqCst);
        Ok(json!({ "status": "done" }))
    }
}

/// E-TOOL-4: a tool's context reaches its invocation's resource lanes, so an agent-as-tool
/// adapter's sub-agent queues on its caller's lanes.
#[tokio::test]
async fn a_tool_context_reaches_its_invocations_lanes() {
    let lanes = Arc::new(LaneRegistry::new());
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".to_string(),
            user_id: "ana".to_string(),
            session_id: Some("s1".to_string()),
            state: Default::default(),
        })
        .await
        .unwrap();
    let model = ScriptedLlm::new(
        "scripted",
        [ScriptedResponse::function_call("look", json!({})), ScriptedResponse::text("done")],
    );
    let agent = LlmAgentBuilder::new("desk")
        .model(Arc::new(model) as Arc<dyn Llm>)
        .tool(Arc::new(SeesItsLanes { held: held.clone() }))
        .build()
        .unwrap();
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .resource_lanes(lanes)
        .build()
        .unwrap();

    finish(start(&runner, "s1", None).await, Vec::new()).await;

    assert!(held.load(Ordering::SeqCst), "the context reaches the lanes the call holds");
}
