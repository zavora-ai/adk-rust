//! OpenAI's computer tool puts each action of a `computer_call` on the governed path, in order,
//! and stops the batch at the first action that does not run (spec 3.8 §7.11, scenario S8).
//!
//! The batch tests run a real `LlmAgent` under a `Runner` with a scripted model that hands the
//! tool a call as `adk-model` does; the S8 tests run the recorded `computer_call` through the
//! OpenAI Responses client against a mock endpoint and read the `computer_call_output` it sends.
#![cfg(feature = "openai-computer")]

use adk_agent::LlmAgentBuilder;
use adk_computer_use::{
    COMPUTER_BATCH_HALT_TEXT, ElementResolver, OPENAI_SAFETY_CHECKS_TOOL, OpenAIComputerTool,
};
use adk_core::egress::ToolEgress;
use adk_core::{
    ActuationOutput, AdkError, ApprovalScope, ApprovalStore, ComputerAction, ComputerActionKind,
    ComputerActuator, Content, DeclarativePolicy, Event, InMemoryApprovalStore, Llm, LlmRequest,
    LlmResponse, LlmResponseStream, MouseButton, Part, PolicyDecision, Result, RunConfig,
    ScreenPoint, ScreenTarget, Screenshot, SessionId, Tool, ToolApproval, ToolConfirmationDecision,
    ToolConfirmationHandler, ToolConfirmationRequest, ToolPolicy, ToolPolicyRequest, UserId,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// A 1×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0xf8, 0x5f,
    0x0f, 0x00, 0x02, 0x87, 0x01, 0x80, 0xeb, 0x47, 0xba, 0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Records every action it is asked to perform; typing `fail` fails.
#[derive(Default)]
struct RecordingActuator {
    actions: Mutex<Vec<ComputerAction>>,
    /// Whether it performs the 3.1 kinds and clicks accessibility elements.
    targets: bool,
}

impl RecordingActuator {
    fn with_targets() -> Self {
        Self { targets: true, ..Self::default() }
    }

    fn actions(&self) -> Vec<ComputerAction> {
        self.actions.lock().unwrap().clone()
    }

    fn kinds(&self) -> Vec<ComputerActionKind> {
        self.actions().iter().map(ComputerAction::kind).collect()
    }
}

#[async_trait]
impl ComputerActuator for RecordingActuator {
    fn display_size(&self) -> Option<(u32, u32)> {
        Some((1440, 900))
    }

    fn supports(&self, kind: ComputerActionKind) -> bool {
        if self.targets {
            return kind != ComputerActionKind::Zoom;
        }
        // As the trait's default: none of the kinds added in 3.1.
        !matches!(
            kind,
            ComputerActionKind::Zoom
                | ComputerActionKind::DragPath
                | ComputerActionKind::ScrollBy
                | ComputerActionKind::ExtraButton
                | ComputerActionKind::MoveWith
                | ComputerActionKind::ClickTarget
        )
    }

    fn supports_target(&self, target: &ScreenTarget) -> bool {
        self.targets || matches!(target, ScreenTarget::Point(_))
    }

    async fn perform(&self, action: ComputerAction) -> Result<ActuationOutput> {
        if action == (ComputerAction::Type { text: "fail".into() }) {
            return Err(AdkError::tool("the keyboard is not connected"));
        }
        let kind = action.kind();
        self.actions.lock().unwrap().push(action);
        Ok(match kind {
            ComputerActionKind::Screenshot => {
                ActuationOutput::Image(Screenshot::png(PNG.to_vec()).unwrap())
            }
            _ => ActuationOutput::Done,
        })
    }
}

/// Replays scripted responses and records every request.
struct ScriptedModel {
    responses: Mutex<VecDeque<LlmResponse>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl ScriptedModel {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self { responses: Mutex::new(responses.into()), requests: Mutex::new(Vec::new()) })
    }

    /// The answer to the computer call `id` in the latest request: the result and its images.
    fn answer(&self, id: &str) -> (Value, usize) {
        let requests = self.requests.lock().unwrap();
        requests
            .last()
            .unwrap()
            .contents
            .iter()
            .flat_map(|content| &content.parts)
            .find_map(|part| match part {
                Part::FunctionResponse { function_response, id: Some(call), .. } if call == id => {
                    Some((function_response.response.clone(), function_response.inline_data.len()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no answer to {id}"))
    }
}

fn done() -> LlmResponse {
    LlmResponse {
        content: Some(Content::new("model").with_text("done")),
        turn_complete: true,
        ..Default::default()
    }
}

#[async_trait]
impl Llm for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn generate_content(&self, req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        self.requests.lock().unwrap().push(req);
        let response = self.responses.lock().unwrap().pop_front().unwrap_or_else(done);
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

/// One model turn with the computer call `id`, as `adk-model` exposes a `computer_call`.
fn computer_call(id: &str, args: Value) -> LlmResponse {
    LlmResponse {
        content: Some(Content {
            role: "model".to_string(),
            parts: vec![Part::FunctionCall {
                name: "computer".to_string(),
                args,
                id: Some(id.to_string()),
                thought_signature: None,
            }],
        }),
        turn_complete: true,
        ..Default::default()
    }
}

/// Click the To field, type, press Enter, click Send, type a note.
fn form_actions() -> Value {
    json!([
        {"type": "click", "button": "left", "x": 405, "y": 157},
        {"type": "type", "text": "ada@example.com"},
        {"type": "keypress", "keys": ["CTRL", "ENTER"]},
        {"type": "click", "button": "left", "x": 1040, "y": 740},
        {"type": "type", "text": "sent"},
    ])
}

async fn run_agent(
    tool: OpenAIComputerTool,
    model: Arc<ScriptedModel>,
    config: RunConfig,
) -> Runner {
    let agent = LlmAgentBuilder::new("operator").model(model).tool(Arc::new(tool)).build().unwrap();
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .run_config(config)
        .build()
        .unwrap();
    run(&runner).await;
    runner
}

async fn run(runner: &Runner) -> Vec<Result<Event>> {
    let stream = runner
        .run(
            UserId::new("user").unwrap(),
            SessionId::new("session").unwrap(),
            Content::new("user").with_text("send the form"),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), stream.collect::<Vec<_>>())
        .await
        .expect("the run must finish")
}

fn statuses(answer: &Value) -> Vec<String> {
    answer["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["status"].as_str().unwrap().to_string())
        .collect()
}

#[derive(Debug)]
struct Approve;

#[async_trait]
impl ToolConfirmationHandler for Approve {
    async fn decide(&self, _request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        Ok(ToolConfirmationDecision::Approve)
    }
}

/// A person who declines the call `declined` (a tool name, or a call ID suffix) and approves
/// every other.
#[derive(Debug)]
struct Declines(&'static str);

#[async_trait]
impl ToolConfirmationHandler for Declines {
    async fn decide(&self, request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        let call = request.function_call_id.as_deref().unwrap_or_default();
        Ok(if request.tool_name == self.0 || call.ends_with(self.0) {
            ToolConfirmationDecision::Deny
        } else {
            ToolConfirmationDecision::Approve
        })
    }
}

#[tokio::test]
async fn the_tool_declares_openais_computer_tool() {
    let tool = OpenAIComputerTool::new(Arc::new(RecordingActuator::default()));
    assert_eq!(
        tool.declaration(),
        json!({
            "name": "computer",
            "description": tool.description(),
            "x-adk-openai-tool": {"type": "computer"},
        })
    );
    assert!(!tool.is_builtin(), "the agent must run the calls exposed to it");
    assert_eq!(
        tool.egress(&json!({"actions": [{"type": "screenshot"}, {"type": "wait"}]})),
        ToolEgress::None
    );
    assert_eq!(tool.egress(&json!({"actions": form_actions()})), ToolEgress::Undeclared);
}

#[tokio::test]
async fn an_allowed_batch_runs_in_order_and_answers_with_the_screen() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        json!({"actions": [
            {"type": "click", "button": "right", "x": 10, "y": 20, "keys": ["SHIFT"]},
            {"type": "double_click", "x": 30, "y": 40, "keys": null},
            {"type": "drag", "path": [{"x": 1, "y": 2}, {"x": 3, "y": 4}]},
            {"type": "move", "x": 5, "y": 6},
            {"type": "keypress", "keys": ["CTRL", "S"]},
            {"type": "type", "text": "hi"},
            {"type": "screenshot"},
        ]}),
    )]);
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), RunConfig::default()).await;

    assert_eq!(
        actuator.actions(),
        vec![
            ComputerAction::Click {
                button: MouseButton::Right,
                count: 1,
                at: Some(ScreenPoint::new(10, 20)),
                modifiers: vec!["shift".into()],
            },
            ComputerAction::Click {
                button: MouseButton::Left,
                count: 2,
                at: Some(ScreenPoint::new(30, 40)),
                modifiers: vec![],
            },
            ComputerAction::Drag {
                from: ScreenPoint::new(1, 2),
                to: ScreenPoint::new(3, 4),
                modifiers: vec![],
            },
            ComputerAction::MoveTo { at: ScreenPoint::new(5, 6) },
            ComputerAction::Key { keys: "ctrl+s".into(), repeat: 1 },
            ComputerAction::Type { text: "hi".into() },
            // The batch ends with a screenshot, which answers the call.
            ComputerAction::Screenshot,
        ]
    );
    let (answer, images) = model.answer("call_1");
    assert_eq!(answer["status"], "completed");
    assert_eq!(statuses(&answer), vec!["performed"; 7]);
    assert_eq!(images, 1, "the screen travels as inline image data");
    assert!(answer.get("acknowledged_safety_checks").is_none());
}

#[tokio::test]
async fn a_refused_action_halts_the_rest_of_the_batch() {
    let actuator = Arc::new(RecordingActuator::default());
    let model =
        ScriptedModel::new(vec![computer_call("call_1", json!({"actions": form_actions()}))]);
    let policy = DeclarativePolicy::builder()
        .deny("computer.key", "shortcuts need a supervisor")
        .allow("computer")
        .allow("computer.*")
        .build();
    let config = RunConfig::builder().tool_policy(Arc::new(policy)).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;

    // The click and the typing ran; nothing after the refused shortcut did, and the call is
    // still answered with the screen.
    assert_eq!(
        actuator.kinds(),
        vec![ComputerActionKind::Click, ComputerActionKind::Type, ComputerActionKind::Screenshot]
    );
    let (answer, images) = model.answer("call_1");
    assert_eq!(answer["status"], "halted");
    assert_eq!(statuses(&answer), vec!["performed", "performed", "refused", "not_run", "not_run"]);
    assert_eq!(answer["actions"][3]["reason"], COMPUTER_BATCH_HALT_TEXT);
    assert!(
        answer["actions"][2]["reason"].as_str().unwrap().contains("shortcuts need a supervisor")
    );
    assert_eq!(images, 1);
}

#[tokio::test]
async fn a_held_action_stops_the_batch_and_runs_once_approved() {
    let actuator = Arc::new(RecordingActuator::default());
    let typing = json!({"actions": [{"type": "type", "text": "hunter2"}, {"type": "keypress", "keys": ["ENTER"]}]});
    let model = ScriptedModel::new(vec![
        computer_call(
            "call_1",
            json!({"actions": [{"type": "click", "button": "left", "x": 10, "y": 20},
                {"type": "type", "text": "hunter2"}, {"type": "keypress", "keys": ["ENTER"]}]}),
        ),
        done(),
        computer_call("call_2", typing),
    ]);
    let store = Arc::new(InMemoryApprovalStore::new());
    let policy = DeclarativePolicy::builder()
        .require_approval("computer.type", "typing needs a person")
        .allow("computer")
        .allow("computer.*")
        .build();
    let config =
        RunConfig::builder().tool_policy(Arc::new(policy)).approval_store(store.clone()).build();
    let runner = run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;

    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Click, ComputerActionKind::Screenshot]);
    let (answer, _) = model.answer("call_1");
    assert_eq!(statuses(&answer), vec!["performed", "held", "not_run"]);

    // The approver sees the held action and approves it; the model asks for it again.
    let scope = ApprovalScope::new("desk", "user", "session");
    let pending = store.pending(&scope).await.unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].request.tool_name, "computer.type");
    assert_eq!(pending[0].request.args, json!({"type": "type", "text": "hunter2"}));
    store.decide(&scope, &pending[0].fingerprint, ToolApproval::approve()).await.unwrap();
    run(&runner).await;

    assert_eq!(
        actuator.kinds()[2..].to_vec(),
        vec![ComputerActionKind::Type, ComputerActionKind::Key, ComputerActionKind::Screenshot]
    );
    assert_eq!(statuses(&model.answer("call_2").0), vec!["performed", "performed"]);
}

#[tokio::test]
async fn a_failed_action_stops_the_batch() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        json!({"actions": [
            {"type": "click", "button": "left", "x": 10, "y": 20},
            {"type": "type", "text": "fail"},
            {"type": "type", "text": "never typed"},
            // Off the display: refused before it is governed or performed.
            {"type": "click", "button": "left", "x": 5000, "y": 20},
        ]}),
    )]);
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), RunConfig::default()).await;

    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Click, ComputerActionKind::Screenshot]);
    let (answer, images) = model.answer("call_1");
    assert_eq!(statuses(&answer), vec!["performed", "failed", "not_run", "not_run"]);
    assert!(answer["actions"][1]["reason"].as_str().unwrap().contains("not connected"));
    assert_eq!(images, 1);
}

#[tokio::test]
async fn an_action_the_actuator_cannot_perform_fails_before_it_is_governed() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        json!({"actions": [
            {"type": "scroll", "x": 10, "y": 20, "scroll_x": 0, "scroll_y": 300},
            {"type": "click", "button": "back", "x": 10, "y": 20},
        ]}),
    )]);
    let policy = Arc::new(RecordingPolicy::default());
    let config = RunConfig::builder().tool_policy(policy.clone()).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;

    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let (answer, _) = model.answer("call_1");
    assert_eq!(statuses(&answer), vec!["failed", "not_run"]);
    assert!(answer["actions"][0]["reason"].as_str().unwrap().contains("ScrollBy"));
    assert_eq!(policy.names(), vec!["computer"]);
}

#[tokio::test]
async fn safety_checks_are_acknowledged_only_when_a_person_approves() {
    let checks = json!([{"id": "sc_1", "code": "malicious_instructions", "message": "Odd page."}]);
    let args =
        json!({"actions": [{"type": "type", "text": "hi"}], "pending_safety_checks": checks});

    // Approved: the checks are acknowledged and the batch runs.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", args.clone())]);
    let config = RunConfig::builder().tool_confirmation_handler(Arc::new(Approve)).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Type, ComputerActionKind::Screenshot]);
    assert_eq!(model.answer("call_1").0["acknowledged_safety_checks"], checks);

    // Declined: nothing runs and nothing is acknowledged.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", args.clone())]);
    let config = RunConfig::builder()
        .tool_confirmation_handler(Arc::new(Declines(OPENAI_SAFETY_CHECKS_TOOL)))
        .build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let (answer, images) = model.answer("call_1");
    assert!(answer.get("acknowledged_safety_checks").is_none(), "{answer}");
    assert_eq!(answer["safety_checks"]["status"], "refused");
    assert_eq!(statuses(&answer), vec!["not_run"]);
    assert_eq!(images, 1);

    // No one to ask, and a policy that allows everything: a policy cannot acknowledge them.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", args)]);
    let policy = DeclarativePolicy::builder().allow("*").build();
    let config = RunConfig::builder().tool_policy(Arc::new(policy)).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let (answer, _) = model.answer("call_1");
    assert!(answer.get("acknowledged_safety_checks").is_none(), "{answer}");
    assert_eq!(answer["safety_checks"]["status"], "held");
}

#[tokio::test]
async fn a_frozen_run_performs_no_action() {
    let actuator = Arc::new(RecordingActuator::default());
    let model =
        ScriptedModel::new(vec![computer_call("call_1", json!({"actions": form_actions()}))]);
    let agent = LlmAgentBuilder::new("operator")
        .model(model)
        .tool(Arc::new(OpenAIComputerTool::new(actuator.clone())))
        .build()
        .unwrap();
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .build()
        .unwrap();
    runner.governance().freeze("incident 42");
    let events = run(&runner).await;
    assert!(actuator.kinds().is_empty());
    assert!(events.iter().any(Result::is_err), "the frozen run ends with an error: {events:?}");
}

// ---------------------------------------------------------------------------
// Scenario S8: the recorded computer_call through the OpenAI Responses client
// ---------------------------------------------------------------------------

/// Records the name of every call the policy sees; allows the computer call and asks a person
/// about each action in it.
#[derive(Debug, Default)]
struct RecordingPolicy {
    names: Mutex<Vec<String>>,
}

impl RecordingPolicy {
    fn names(&self) -> Vec<String> {
        self.names.lock().unwrap().clone()
    }
}

#[async_trait]
impl ToolPolicy for RecordingPolicy {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        self.names.lock().unwrap().push(request.tool_name.clone());
        if request.tool_name.starts_with("computer.") {
            PolicyDecision::RequireApproval { reason: "a person watches the desktop".into() }
        } else {
            PolicyDecision::Allow
        }
    }
}

/// The fixture's accessibility tree: the smallest element holding the point.
struct Tree(Vec<(String, [i64; 4])>);

#[async_trait]
impl ElementResolver for Tree {
    async fn element_at(&self, at: ScreenPoint) -> Result<Option<String>> {
        Ok(self
            .0
            .iter()
            .filter(|(_, [x0, y0, x1, y1])| {
                (*x0..*x1).contains(&at.x) && (*y0..*y1).contains(&at.y)
            })
            .min_by_key(|(_, [x0, y0, x1, y1])| (x1 - x0) * (y1 - y0))
            .map(|(reference, _)| reference.clone()))
    }
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/openai/s8-contact-form.json")).unwrap()
}

fn tree(fixture: &Value) -> Arc<Tree> {
    let elements = fixture["accessibility_tree"].as_array().unwrap();
    assert_eq!(elements.len(), 12);
    Arc::new(Tree(
        elements
            .iter()
            .map(|element| {
                (
                    element["ref"].as_str().unwrap().to_string(),
                    serde_json::from_value(element["bounds"].clone()).unwrap(),
                )
            })
            .collect(),
    ))
}

/// Replies with each response in turn, streamed or not as the request asks.
struct Turns {
    responses: Vec<Value>,
    next: AtomicUsize,
}

impl Respond for Turns {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let index = self.next.fetch_add(1, Ordering::SeqCst).min(self.responses.len() - 1);
        let response = &self.responses[index];
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        if body["stream"] == true {
            let event =
                json!({"type": "response.completed", "sequence_number": 1, "response": response});
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {event}\n\n"), "text/event-stream")
        } else {
            ResponseTemplate::new(200).set_body_json(response)
        }
    }
}

fn final_answer() -> Value {
    json!({
        "id": "resp_s8_2", "object": "response", "created_at": 0, "model": "gpt-6.2-sol",
        "status": "completed",
        "output": [{
            "type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "Done.", "annotations": []}]
        }],
        "usage": {
            "input_tokens": 10, "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 5, "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 15
        }
    })
}

/// Runs the recorded call under `config`; returns the actions performed, the calls the policy
/// saw, and the `computer_call_output` items of the request that answers it.
async fn scenario_s8(config: RunConfig) -> (Vec<ComputerAction>, Vec<String>, Vec<Value>) {
    let fixture = fixture();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(Turns {
            responses: vec![fixture["response"].clone(), final_answer()],
            next: AtomicUsize::new(0),
        })
        .mount(&server)
        .await;
    let model = adk_model::openai::OpenAIResponsesClient::new(
        adk_model::openai::OpenAIResponsesConfig::new("test-key", "gpt-6.2-sol")
            .with_base_url(server.uri()),
    )
    .unwrap();
    let actuator = Arc::new(RecordingActuator::with_targets());
    let tool = OpenAIComputerTool::new(actuator.clone()).with_element_resolver(tree(&fixture));
    let policy = Arc::new(RecordingPolicy::default());
    let mut config = config;
    config.tool_policy = Some(policy.clone());

    let agent = LlmAgentBuilder::new("operator")
        .model(Arc::new(model))
        .tool(Arc::new(tool))
        .build()
        .unwrap();
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .run_config(config)
        .build()
        .unwrap();
    let events = run(&runner).await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2, "the call is answered in a second request");
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let outputs = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "computer_call_output")
        .cloned()
        .collect();
    (actuator.actions(), policy.names(), outputs)
}

fn element(reference: &str) -> ComputerAction {
    ComputerAction::ClickTarget {
        target: ScreenTarget::Element { reference: reference.into() },
        button: MouseButton::Left,
        count: 1,
    }
}

fn screenshot_output(acknowledged: Option<Value>) -> Value {
    let mut output = json!({
        "type": "computer_call_output",
        "call_id": "call_s8",
        "output": {
            "type": "computer_screenshot",
            "image_url": format!(
                "data:image/png;base64,{}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, PNG)
            ),
        },
    });
    if let Some(acknowledged) = acknowledged {
        output["acknowledged_safety_checks"] = acknowledged;
    }
    output
}

#[tokio::test]
async fn s8_each_action_is_governed_in_order_and_clicks_resolve_by_reference() {
    let (actions, governed, outputs) =
        scenario_s8(RunConfig::builder().tool_confirmation_handler(Arc::new(Approve)).build())
            .await;

    assert_eq!(
        governed,
        vec![
            "computer",
            OPENAI_SAFETY_CHECKS_TOOL,
            "computer.left_click",
            "computer.type",
            "computer.left_click",
            "computer.key",
            "computer.left_click",
        ]
    );
    // Clicks land on the To field, Send and Discard by reference, never on a pixel.
    assert_eq!(
        actions,
        vec![
            element("e4"),
            ComputerAction::Type { text: "ada@example.com".into() },
            element("e11"),
            ComputerAction::Key { keys: "ctrl+w".into(), repeat: 1 },
            element("e12"),
            ComputerAction::Screenshot,
        ]
    );
    let checks = fixture()["response"]["output"][0]["pending_safety_checks"].clone();
    assert_eq!(outputs, vec![screenshot_output(Some(checks))]);
}

#[tokio::test]
async fn s8_refusing_the_third_action_performs_none_after_it() {
    // A person approves the safety checks and declines the third action, the Send click.
    let (actions, governed, outputs) = scenario_s8(
        RunConfig::builder().tool_confirmation_handler(Arc::new(Declines("call_s8/2"))).build(),
    )
    .await;
    // The policy saw the call, the safety checks and the first three actions, and no more.
    assert_eq!(governed.len(), 5, "{governed:?}");

    assert_eq!(
        actions,
        vec![
            element("e4"),
            ComputerAction::Type { text: "ada@example.com".into() },
            ComputerAction::Screenshot,
        ]
    );
    let checks = fixture()["response"]["output"][0]["pending_safety_checks"].clone();
    assert_eq!(outputs, vec![screenshot_output(Some(checks))]);
}

#[tokio::test]
async fn s8_declined_safety_checks_are_not_acknowledged() {
    let (actions, _, outputs) = scenario_s8(
        RunConfig::builder()
            .tool_confirmation_handler(Arc::new(Declines(OPENAI_SAFETY_CHECKS_TOOL)))
            .build(),
    )
    .await;
    assert_eq!(actions, vec![ComputerAction::Screenshot]);
    assert_eq!(outputs, vec![screenshot_output(None)]);
}
