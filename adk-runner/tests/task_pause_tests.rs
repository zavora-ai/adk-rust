//! Pause per task and resource lanes through a runner (spec 3.8 §7.11, scenario S7): pausing
//! one task holds its run at the next tool call while a second task's run proceeds, and
//! resuming it lets the held run go on instead of ending it; every run of a runner reaches the
//! runner's resource lanes.

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    Agent, Content, Event, EventStream, GovernedCall, InvocationContext, LaneRegistry,
    ResourceLanes, RunConfig, SessionId, ToolAuthorization, ToolGate, UserId, authorize_tool_call,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use serde_json::json;

/// Makes one governed tool call and says whether it was authorized to run.
struct Speaker;

#[async_trait]
impl Agent for Speaker {
    fn name(&self) -> &str {
        "speaker"
    }
    fn description(&self) -> &str {
        "makes one governed call"
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> adk_core::Result<EventStream> {
        Ok(Box::pin(futures::stream::once(async move {
            let gate = ToolGate::for_context(ctx.as_ref());
            let call = GovernedCall::new("speak", "call-1", json!({ "text": "hello" }));
            let outcome = authorize_tool_call(&gate, call).await?;
            let said = match outcome {
                ToolAuthorization::Execute { .. } => "ran",
                ToolAuthorization::Refuse { .. } | ToolAuthorization::Pending { .. } => "not run",
            };
            let mut event = Event::new(ctx.invocation_id());
            event.author = "speaker".to_string();
            event.llm_response.content = Some(Content::new("model").with_text(said));
            Ok(event)
        })))
    }
}

/// The text of the speaker's event, read from `events` as they arrive.
async fn spoken(events: &mut (impl Stream<Item = adk_core::Result<Event>> + Unpin)) -> String {
    while let Some(event) = events.next().await {
        let event = event.expect("the run must not fail");
        if event.author == "speaker"
            && let Some(text) = event.llm_response.content.as_ref().and_then(|content| {
                content.parts.iter().find_map(|part| part.text().map(str::to_string))
            })
        {
            return text;
        }
    }
    panic!("the speaker never spoke");
}

#[tokio::test]
async fn pausing_a_task_holds_its_run_while_another_task_proceeds() {
    let sessions = Arc::new(InMemorySessionService::new());
    for session in ["s1", "s2"] {
        sessions
            .create(CreateRequest {
                app_name: "desk".to_string(),
                user_id: "ana".to_string(),
                session_id: Some(session.to_string()),
                state: Default::default(),
            })
            .await
            .unwrap();
    }
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(Speaker) as Arc<dyn Agent>)
        .session_service(sessions as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let run = |session: &str, task: &str| {
        runner.run_with_config(
            UserId::new("ana").unwrap(),
            SessionId::new(session).unwrap(),
            Content::new("user").with_text("go"),
            Some(RunConfig::builder().task(task).build()),
        )
    };

    runner.governance().pause_task("tidy-downloads", "the user stepped in");
    let mut paused = run("s1", "tidy-downloads").await.unwrap();
    let mut other = run("s2", "send-invoice").await.unwrap();

    assert!(
        tokio::time::timeout(Duration::from_millis(300), spoken(&mut paused)).await.is_err(),
        "the paused task's call is held"
    );
    assert_eq!(spoken(&mut other).await, "ran", "the other task's call proceeds");

    runner.governance().resume_task("tidy-downloads");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), spoken(&mut paused)).await.unwrap(),
        "ran",
        "the held call goes on once the task resumes"
    );
    assert!(!runner.governance().is_frozen(), "a pause is not a freeze");
}

/// Says whether the `desktop` lane its run reaches is free.
struct LaneProbe;

#[async_trait]
impl Agent for LaneProbe {
    fn name(&self) -> &str {
        "probe"
    }
    fn description(&self) -> &str {
        "reports whether the desktop lane is free"
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> adk_core::Result<EventStream> {
        let free = ctx.resource_lanes().try_acquire("desktop").is_some();
        let mut event = Event::new(ctx.invocation_id());
        event.author = "speaker".to_string();
        event.llm_response.content =
            Some(Content::new("model").with_text(if free { "free" } else { "held" }));
        Ok(Box::pin(futures::stream::once(async move { Ok(event) })))
    }
}

#[tokio::test]
async fn every_run_reaches_the_runners_resource_lanes() {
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
    let lanes = Arc::new(LaneRegistry::new());
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(LaneProbe) as Arc<dyn Agent>)
        .session_service(sessions as Arc<dyn SessionService>)
        .resource_lanes(lanes.clone())
        .build()
        .unwrap();
    let probe = || async {
        let mut events = runner
            .run_with_config(
                UserId::new("ana").unwrap(),
                SessionId::new("s1").unwrap(),
                Content::new("user").with_text("probe"),
                None,
            )
            .await
            .unwrap();
        spoken(&mut events).await
    };

    assert_eq!(probe().await, "free");
    let held = lanes.try_acquire("desktop").unwrap();
    assert_eq!(probe().await, "held", "the run reaches the lanes the runner was built with");
    drop(held);
    assert_eq!(probe().await, "free");
}
