//! A late tool result passes the tool guardrails of the agent that made the call wherever
//! that agent runs: alone, as a team member, inside a workflow, or on a blackboard. An agent
//! that hides the caller and does not screen refuses the result.

#![cfg(feature = "guardrails")]

use adk_agent::guardrails::{Severity, ToolGuardrail, ToolGuardrailSet, ToolResultGuardrailResult};
use adk_agent::{
    BlackboardPolicy, BlackboardSchedule, BlackboardSpec, LlmAgentBuilder, LoopAgent,
    ParallelAgent, RelationshipKind, SequentialAgent, TeamMemberSpec, TeamRelationship, TeamSpec,
};
use adk_core::{
    Agent, Content, EventStream, FinishReason, InvocationContext, LATE_RESULT_NOT_SCREENED_CODE,
    Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, PendingToolResult, Result, Tool,
    ToolContext,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

const SECRET: &str = "078-05-1120";

/// Answers each request with the next scripted reply and keeps the requests.
struct ScriptedModel {
    requests: Mutex<Vec<LlmRequest>>,
    replies: Mutex<VecDeque<Content>>,
}

impl ScriptedModel {
    fn new(replies: Vec<Content>) -> Arc<Self> {
        Arc::new(Self { requests: Mutex::default(), replies: Mutex::new(replies.into()) })
    }

    fn calls_render_then_answers() -> Arc<Self> {
        Self::new(vec![
            Content {
                role: "model".to_string(),
                parts: vec![Part::FunctionCall {
                    name: "render".to_string(),
                    args: json!({ "scene": "intro" }),
                    id: Some("call-render".to_string()),
                    thought_signature: None,
                }],
            },
            Content::new("model").with_text("Rendering started."),
        ])
    }

    fn sent(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|r| serde_json::to_string(&r.contents).unwrap()).collect()
    }
}

#[async_trait]
impl Llm for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> Result<LlmResponseStream> {
        self.requests.lock().unwrap().push(request);
        let reply = self.replies.lock().unwrap().pop_front();
        let response = LlmResponse {
            content: Some(reply.unwrap_or_else(|| Content::new("model").with_text("done"))),
            finish_reason: Some(FinishReason::Stop),
            turn_complete: true,
            ..LlmResponse::default()
        };
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

/// A long-running tool whose call answers pending.
struct Render;

#[async_trait]
impl Tool for Render {
    fn name(&self) -> &str {
        "render"
    }
    fn description(&self) -> &str {
        "Renders a video"
    }
    fn is_long_running(&self) -> bool {
        true
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Ok(PendingToolResult::running_answer("task-9"))
    }
}

struct WithholdPersonalData;

#[async_trait]
impl ToolGuardrail for WithholdPersonalData {
    fn name(&self) -> &str {
        "withhold_personal_data"
    }
    async fn validate_result(
        &self,
        _tool: &str,
        _args: &Value,
        result: &Value,
    ) -> ToolResultGuardrailResult {
        if result.get("ssn").is_some() {
            ToolResultGuardrailResult::withhold("contains personal data", Severity::High)
        } else {
            ToolResultGuardrailResult::Allow
        }
    }
}

/// The agent that makes the long-running call, with the guardrail.
fn studio(model: &Arc<ScriptedModel>) -> Arc<dyn Agent> {
    Arc::new(
        LlmAgentBuilder::new("studio")
            .description("renders videos")
            .model(model.clone())
            .tool(Arc::new(Render))
            .tool_guardrails(ToolGuardrailSet::new().with(WithholdPersonalData))
            .build()
            .unwrap(),
    )
}

fn helper() -> Arc<dyn Agent> {
    Arc::new(
        LlmAgentBuilder::new("helper")
            .description("helps")
            .model(ScriptedModel::new(Vec::new()))
            .build()
            .unwrap(),
    )
}

/// Runs `root` until its call answers pending.
async fn started(root: Arc<dyn Agent>) -> (Runner, Arc<InMemorySessionService>) {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "app".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("app")
        .agent(root)
        .session_service(sessions.clone())
        .build()
        .unwrap();
    let events = runner
        .run_str("user", "session", Content::new("user").with_text("Render the intro."))
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    (runner, sessions)
}

async fn deliver(runner: &Runner) -> Result<()> {
    let late = json!({ "url": "https://example.com/intro.mp4", "ssn": SECRET });
    let events = runner
        .deliver_tool_result("user".try_into()?, "session".try_into()?, "call-render", late)
        .await?
        .collect::<Vec<_>>()
        .await;
    events.into_iter().try_for_each(|event| event.map(drop))
}

async fn saved(sessions: &InMemorySessionService) -> String {
    let session = sessions
        .get(GetRequest {
            app_name: "app".to_string(),
            user_id: "user".to_string(),
            session_id: "session".to_string(),
            num_recent_events: None,
            after: None,
        })
        .await
        .unwrap();
    serde_json::to_string(&session.events().all()).unwrap()
}

/// Delivers a result the guardrail withholds to `root`, then checks neither a model nor the
/// session received it.
async fn assert_screened(shape: &str, root: Arc<dyn Agent>, model: &ScriptedModel) {
    let (runner, sessions) = started(root).await;
    deliver(&runner).await.unwrap_or_else(|error| panic!("{shape}: {error}"));
    let sent = model.sent();
    let last = sent.last().unwrap();
    assert!(last.contains("render"), "{shape}: the answer reached the model: {last}");
    assert!(!sent.iter().any(|request| request.contains(SECRET)), "{shape}: reached the model");
    assert!(!saved(&sessions).await.contains(SECRET), "{shape}: reached the session");
}

#[tokio::test]
async fn an_agent_alone_screens_its_late_result() {
    let model = ScriptedModel::calls_render_then_answers();
    assert_screened("alone", studio(&model), &model).await;
}

#[tokio::test]
async fn a_team_member_screens_its_late_result() {
    let model = ScriptedModel::calls_render_then_answers();
    let team = TeamSpec {
        name: "team".into(),
        description: "makes videos".into(),
        coordinator: "studio".into(),
        members: vec![TeamMemberSpec::new("studio"), TeamMemberSpec::new("helper")],
        relationships: vec![TeamRelationship::new("studio", "helper", RelationshipKind::Handoff)],
        policy: Default::default(),
    }
    .compile(vec![studio(&model), helper()])
    .unwrap();
    assert_screened("team member", Arc::new(team), &model).await;
}

#[tokio::test]
async fn a_blackboard_speaker_screens_its_late_result() {
    let model = ScriptedModel::calls_render_then_answers();
    let board = BlackboardSpec {
        name: "board".into(),
        description: String::new(),
        members: vec!["studio".into()],
        schedule: BlackboardSchedule::RoundRobin,
        transitions: Vec::new(),
        policy: BlackboardPolicy { max_rounds: 1, ..BlackboardPolicy::default() },
    }
    .compile(vec![studio(&model)])
    .unwrap();
    assert_screened("blackboard", Arc::new(board), &model).await;
}

#[tokio::test]
async fn a_workflow_sub_agent_screens_its_late_result() {
    type Wrap = fn(Arc<dyn Agent>) -> Arc<dyn Agent>;
    let shapes: [(&str, Wrap); 3] = [
        ("sequential", |agent| Arc::new(SequentialAgent::new("flow", vec![agent]))),
        ("parallel", |agent| Arc::new(ParallelAgent::new("flow", vec![agent]))),
        ("loop", |agent| Arc::new(LoopAgent::new("flow", vec![agent]).with_max_iterations(1))),
    ];
    for (shape, wrap) in shapes {
        let model = ScriptedModel::calls_render_then_answers();
        assert_screened(shape, wrap(studio(&model)), &model).await;
    }
}

/// Runs `inner` under its name and says nothing about late results.
struct Opaque {
    inner: Arc<dyn Agent>,
}

#[async_trait]
impl Agent for Opaque {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        self.inner.run(ctx).await
    }
}

#[tokio::test]
async fn an_agent_that_does_not_screen_refuses_the_late_result() {
    let model = ScriptedModel::calls_render_then_answers();
    let (runner, sessions) = started(Arc::new(Opaque { inner: studio(&model) })).await;
    let before = saved(&sessions).await;

    let error = deliver(&runner).await.expect_err("nothing screens the result");

    assert_eq!(error.code, LATE_RESULT_NOT_SCREENED_CODE);
    assert!(error.message.contains("screen_late_tool_result"), "{}", error.message);
    assert_eq!(model.sent().len(), 2, "no model call follows a refused result");
    assert_eq!(saved(&sessions).await, before, "nothing is saved, so the call stays pending");
}
