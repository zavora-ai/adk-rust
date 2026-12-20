//! OpenAI's computer tool puts each action of a `computer_call` on the agent's own governed
//! path, in order, and stops the batch at the first action that does not run (spec 3.8 §7.11,
//! scenario S8).
//!
//! The batch tests run a real `LlmAgent` under a `Runner` with a scripted model that hands the
//! tools the calls `adk-model` expands a `computer_call` into; the S8 tests run the recorded
//! `computer_call` through the OpenAI Responses client against a mock endpoint and read the
//! `computer_call_output` it sends.
#![cfg(feature = "openai-computer")]

use adk_agent::LlmAgentBuilder;
use adk_computer_use::{
    COMPUTER_BATCH_HALT_TEXT, COMPUTER_LANE, ElementResolver, OPENAI_COMPUTER_TOOL,
    OPENAI_SCREEN_TOOL, OpenAIComputerTool,
};
use adk_core::egress::ToolEgress;
use adk_core::{
    ActuationOutput, AdkError, ApprovalScope, ApprovalStore, ComputerAction, ComputerActionKind,
    ComputerActuator, Content, DeclarativePolicy, Event, GovernanceControl, InMemoryApprovalStore,
    Llm, LlmRequest, LlmResponse, LlmResponseStream, MouseButton, Part, PolicyDecision, Result,
    RunConfig, ScreenPoint, ScreenTarget, Screenshot, SessionId, ToolApproval,
    ToolConfirmationDecision, ToolConfirmationHandler, ToolConfirmationRequest, ToolPolicy,
    ToolPolicyRequest, ToolResultStatus, UserId,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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

/// Records every action it is asked to perform; typing `fail` fails, and a click freezes the
/// run once `freezes` is set.
#[derive(Default)]
struct RecordingActuator {
    actions: Mutex<Vec<ComputerAction>>,
    /// Whether it performs the 3.1 kinds and clicks accessibility elements.
    targets: bool,
    freezes: OnceLock<GovernanceControl>,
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
        if kind == ComputerActionKind::Click
            && let Some(control) = self.freezes.get()
        {
            control.freeze("incident 42");
        }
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

/// A function response: the result, its status, and how many images it carries.
type Answer = (Value, Option<ToolResultStatus>, usize);

impl ScriptedModel {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self { responses: Mutex::new(responses.into()), requests: Mutex::new(Vec::new()) })
    }

    /// The function responses of the latest request, by call id; a later one wins.
    fn answers(&self) -> HashMap<String, Answer> {
        let requests = self.requests.lock().unwrap();
        let Some(last) = requests.last() else { return HashMap::new() };
        last.contents
            .iter()
            .flat_map(|content| &content.parts)
            .filter_map(|part| match part {
                Part::FunctionResponse { function_response, id, .. } => Some((
                    id.clone().unwrap_or_default(),
                    (
                        function_response.response.clone(),
                        part.tool_result_status(),
                        function_response.inline_data.len(),
                    ),
                )),
                _ => None,
            })
            .collect()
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

/// One model turn with the computer call `id`, as `adk-model` expands a `computer_call`: the
/// call to `computer`, one call per `(member, action)`, and the call that captures the screen.
fn computer_call(id: &str, checks: Option<Value>, actions: &[(&str, Value)]) -> LlmResponse {
    let call = |name: String, args: Value, id: String| Part::FunctionCall {
        name,
        args,
        id: Some(id),
        thought_signature: None,
    };
    let mut args = json!({ "actions": actions.iter().map(|(_, a)| a.clone()).collect::<Vec<_>>() });
    if let Some(checks) = checks {
        args["pending_safety_checks"] = checks;
    }
    let parts = std::iter::once(call(OPENAI_COMPUTER_TOOL.into(), args, id.into()))
        .chain(actions.iter().enumerate().map(|(index, (member, action))| {
            call(format!("computer.{member}"), action.clone(), format!("{id}/{index}"))
        }))
        .chain(std::iter::once(call(OPENAI_SCREEN_TOOL.into(), json!({}), format!("{id}/screen"))))
        .collect();
    LlmResponse {
        content: Some(Content { role: "model".to_string(), parts }),
        turn_complete: true,
        ..Default::default()
    }
}

/// Click the To field, type, press Enter, click Send, type a note.
fn form_actions() -> Vec<(&'static str, Value)> {
    vec![
        ("left_click", json!({"type": "click", "button": "left", "x": 405, "y": 157})),
        ("type", json!({"type": "type", "text": "ada@example.com"})),
        ("key", json!({"type": "keypress", "keys": ["CTRL", "ENTER"]})),
        ("left_click", json!({"type": "click", "button": "left", "x": 1040, "y": 740})),
        ("type", json!({"type": "type", "text": "sent"})),
    ]
}

async fn runner_for(
    tool: OpenAIComputerTool,
    model: Arc<ScriptedModel>,
    config: RunConfig,
) -> Runner {
    let agent =
        LlmAgentBuilder::new("operator").model(model).toolset(Arc::new(tool)).build().unwrap();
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
    Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .run_config(config)
        .build()
        .unwrap()
}

async fn run_agent(
    tool: OpenAIComputerTool,
    model: Arc<ScriptedModel>,
    config: RunConfig,
) -> (Runner, Vec<Result<Event>>) {
    let runner = runner_for(tool, model, config).await;
    let events = run(&runner).await;
    (runner, events)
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

/// Whether the call ran: a result with no status, or one marked succeeded.
fn ran(answer: &Answer) -> bool {
    answer.1.is_none_or(|status| status == ToolResultStatus::Succeeded)
}

fn halted(answer: &Answer) -> bool {
    answer.0 == json!(COMPUTER_BATCH_HALT_TEXT) && answer.1 == Some(ToolResultStatus::NotRun)
}

fn held_requests(events: &[Result<Event>]) -> Vec<ToolConfirmationRequest> {
    events
        .iter()
        .filter_map(|event| event.as_ref().ok())
        .filter_map(|event| event.actions.tool_confirmation.clone())
        .collect()
}

/// An automated handler: approves every call, and asks no person.
#[derive(Debug)]
struct Approve;

#[async_trait]
impl ToolConfirmationHandler for Approve {
    async fn decide(&self, _request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        Ok(ToolConfirmationDecision::Approve)
    }
}

/// A person at a console who approves every call.
#[derive(Debug)]
struct Person;

#[async_trait]
impl ToolConfirmationHandler for Person {
    async fn decide(&self, _request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        Ok(ToolConfirmationDecision::Approve)
    }

    fn asks_a_person(&self) -> bool {
        true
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

    fn asks_a_person(&self) -> bool {
        true
    }
}

/// Records the name of every call the policy sees; allows the computer call and the closing
/// capture, and asks a person about every other.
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
        if request.tool_name.starts_with("computer.") && request.tool_name != OPENAI_SCREEN_TOOL {
            PolicyDecision::RequireApproval { reason: "a person watches the desktop".into() }
        } else {
            PolicyDecision::Allow
        }
    }
}

#[test]
fn the_toolset_offers_the_computer_tool_a_member_per_action_and_the_screen() {
    let tools = OpenAIComputerTool::new(Arc::new(RecordingActuator::default())).tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        names,
        vec![
            "computer",
            "computer.screenshot",
            "computer.wait",
            "computer.type",
            "computer.key",
            "computer.left_click",
            "computer.right_click",
            "computer.middle_click",
            "computer.back_click",
            "computer.forward_click",
            "computer.double_click",
            "computer.left_click_drag",
            "computer.mouse_move",
            "computer.scroll",
            "computer.unsupported_action",
            "computer.capture_screen",
        ]
    );
    let tool = |name: &str| tools.iter().find(|tool| tool.name() == name).unwrap().clone();
    let computer = tool(OPENAI_COMPUTER_TOOL);
    assert_eq!(
        computer.declaration(),
        json!({
            "name": "computer",
            "description": computer.description(),
            "x-adk-openai-tool": {"type": "computer"},
        })
    );
    assert!(!computer.is_builtin(), "the agent must run the calls exposed to it");
    assert_eq!(
        tool("computer.left_click").declaration()["x-adk-openai-computer-member"],
        json!({"actions": ["click/left", "click"]})
    );
    assert_eq!(
        tool(OPENAI_SCREEN_TOOL).declaration()["x-adk-openai-computer-member"],
        json!({"screen": true})
    );
    // Every call of a computer call but the closing capture is one ordered batch.
    let batch = |name: &str| tool(name).batch_group().map(|group| group.name.to_string());
    assert_eq!(batch(OPENAI_COMPUTER_TOOL).as_deref(), Some("computer"));
    assert_eq!(batch("computer.type").as_deref(), Some("computer"));
    assert_eq!(batch(OPENAI_SCREEN_TOOL), None);
    let click = json!({"type": "click", "x": 1, "y": 2});
    assert_eq!(tool("computer.left_click").egress(&click), ToolEgress::Undeclared);
    assert_eq!(
        tool("computer.screenshot").egress(&json!({"type": "screenshot"})),
        ToolEgress::None
    );
}

#[test]
fn every_tool_that_touches_the_desktop_takes_the_desktop_lane() {
    let lanes = |tool: OpenAIComputerTool| -> Vec<(String, Option<String>)> {
        tool.tools()
            .iter()
            .map(|tool| (tool.name().to_string(), tool.resource_lane().map(str::to_string)))
            .collect()
    };
    let actuator = Arc::new(RecordingActuator::default());
    for (name, lane) in lanes(OpenAIComputerTool::new(actuator.clone())) {
        let free = ["computer", "computer.wait", "computer.unsupported_action"];
        let expected = (!free.contains(&name.as_str())).then(|| COMPUTER_LANE.to_string());
        assert_eq!(lane, expected, "{name}");
    }
    let vm = lanes(OpenAIComputerTool::new(actuator.clone()).with_resource_lane("vm-2"));
    assert_eq!(vm.last().unwrap().1.as_deref(), Some("vm-2"));
    let none = lanes(OpenAIComputerTool::new(actuator).without_resource_lane());
    assert!(none.iter().all(|(_, lane)| lane.is_none()));
}

#[tokio::test]
async fn an_allowed_batch_runs_in_order_and_answers_with_the_screen() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        None,
        &[
            (
                "right_click",
                json!({"type": "click", "button": "right", "x": 10, "y": 20, "keys": ["SHIFT"]}),
            ),
            ("double_click", json!({"type": "double_click", "x": 30, "y": 40, "keys": null})),
            (
                "left_click_drag",
                json!({"type": "drag", "path": [{"x": 1, "y": 2}, {"x": 3, "y": 4}]}),
            ),
            ("mouse_move", json!({"type": "move", "x": 5, "y": 6})),
            ("key", json!({"type": "keypress", "keys": ["CTRL", "S"]})),
            ("type", json!({"type": "type", "text": "hi"})),
            ("screenshot", json!({"type": "screenshot"})),
        ],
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
            ComputerAction::Screenshot,
            // The closing capture.
            ComputerAction::Screenshot,
        ]
    );
    let answers = model.answers();
    assert!((0..7).all(|index| ran(&answers[&format!("call_1/{index}")])), "{answers:?}");
    assert_eq!(answers["call_1"].0, json!("OK"), "no safety checks to acknowledge");
    assert_eq!(answers["call_1/screen"].2, 1, "the screen travels as inline image data");
}

#[tokio::test]
async fn a_refused_action_halts_the_rest_of_the_batch() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", None, &form_actions())]);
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
    let answers = model.answers();
    assert!(ran(&answers["call_1/0"]) && ran(&answers["call_1/1"]), "{answers:?}");
    assert_eq!(answers["call_1/2"].1, Some(ToolResultStatus::Refused));
    assert!(halted(&answers["call_1/3"]), "{:?}", answers["call_1/3"]);
    assert!(halted(&answers["call_1/4"]), "{:?}", answers["call_1/4"]);
    assert_eq!(answers["call_1/screen"].2, 1);
}

#[tokio::test]
async fn a_held_action_parks_the_run_and_runs_once_approved() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        None,
        &[
            ("left_click", json!({"type": "click", "button": "left", "x": 10, "y": 20})),
            ("type", json!({"type": "type", "text": "hunter2"})),
            ("key", json!({"type": "keypress", "keys": ["ENTER"]})),
        ],
    )]);
    let store = Arc::new(InMemoryApprovalStore::new());
    let policy = DeclarativePolicy::builder()
        .require_approval("computer.type", "typing needs a person")
        .allow("computer")
        .allow("computer.*")
        .build();
    let config =
        RunConfig::builder().tool_policy(Arc::new(policy)).approval_store(store.clone()).build();
    let (runner, first) =
        run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;

    // The run ends on the held typing, as for any held call; the click ran, the Enter after
    // the typing did not, and the screen was captured.
    let held = held_requests(&first);
    assert_eq!(held.len(), 1, "{first:?}");
    assert_eq!(held[0].tool_name, "computer.type");
    assert_eq!(held[0].args, json!({"type": "type", "text": "hunter2"}));
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Click, ComputerActionKind::Screenshot]);

    // The approver approves it; the next run resumes the held call before the model is asked.
    let scope = ApprovalScope::new("desk", "user", "session");
    store.decide(&scope, &held[0].fingerprint(), ToolApproval::approve()).await.unwrap();
    run(&runner).await;
    assert_eq!(
        actuator.actions()[2..].to_vec(),
        vec![ComputerAction::Type { text: "hunter2".into() }]
    );
    assert!(ran(&model.answers()["call_1/1"]), "{:?}", model.answers());
}

#[tokio::test]
async fn a_freeze_between_actions_stops_the_rest_of_the_batch() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", None, &form_actions())]);
    let runner =
        runner_for(OpenAIComputerTool::new(actuator.clone()), model.clone(), RunConfig::default())
            .await;
    // The operator freezes the run while the first click is on screen.
    actuator.freezes.set(runner.governance().clone()).unwrap_or_else(|_| unreachable!());
    run(&runner).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Click]);
}

#[tokio::test]
async fn a_failed_action_stops_the_batch() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        None,
        &[
            ("left_click", json!({"type": "click", "button": "left", "x": 10, "y": 20})),
            ("type", json!({"type": "type", "text": "fail"})),
            ("type", json!({"type": "type", "text": "never typed"})),
            ("left_click", json!({"type": "click", "button": "left", "x": 5000, "y": 20})),
        ],
    )]);
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), RunConfig::default()).await;

    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Click, ComputerActionKind::Screenshot]);
    let answers = model.answers();
    assert_eq!(answers["call_1/1"].1, Some(ToolResultStatus::Failed));
    assert!(halted(&answers["call_1/2"]) && halted(&answers["call_1/3"]), "{answers:?}");
    assert_eq!(answers["call_1/screen"].2, 1);
}

#[tokio::test]
async fn an_action_that_cannot_be_performed_is_returned_unmade_before_any_policy_sees_it() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call(
        "call_1",
        None,
        &[
            ("scroll", json!({"type": "scroll", "x": 10, "y": 20, "scroll_x": 0, "scroll_y": 300})),
            ("back_click", json!({"type": "click", "button": "back", "x": 10, "y": 20})),
        ],
    )]);
    let policy = Arc::new(RecordingPolicy::default());
    let config = RunConfig::builder().tool_policy(policy.clone()).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;

    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let answers = model.answers();
    assert_eq!(answers["call_1/0"].1, Some(ToolResultStatus::Unmade));
    assert!(answers["call_1/0"].0.to_string().contains("ScrollBy"), "{:?}", answers["call_1/0"]);
    assert!(halted(&answers["call_1/1"]), "{:?}", answers["call_1/1"]);
    assert_eq!(policy.names(), vec![OPENAI_COMPUTER_TOOL, OPENAI_SCREEN_TOOL]);
}

#[tokio::test]
async fn safety_checks_are_acknowledged_only_when_a_person_approves() {
    let checks = json!([{"id": "sc_1", "code": "malicious_instructions", "message": "Odd page."}]);
    let typing = [("type", json!({"type": "type", "text": "hi"}))];

    // A person approves: the checks are acknowledged and the batch runs.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks.clone()), &typing)]);
    let config = RunConfig::builder().tool_confirmation_handler(Arc::new(Person)).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Type, ComputerActionKind::Screenshot]);
    assert_eq!(model.answers()["call_1"].0["acknowledged_safety_checks"], checks);

    // A person declines: nothing runs and nothing is acknowledged.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks.clone()), &typing)]);
    let config = RunConfig::builder()
        .tool_confirmation_handler(Arc::new(Declines(OPENAI_COMPUTER_TOOL)))
        .build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let answers = model.answers();
    assert_eq!(answers["call_1"].1, Some(ToolResultStatus::Refused));
    assert!(answers["call_1"].0.get("acknowledged_safety_checks").is_none(), "{answers:?}");
    assert!(halted(&answers["call_1/0"]), "{answers:?}");
    assert_eq!(answers["call_1/screen"].2, 1);

    // E-CU-6: an automated handler approves the call, which is no person's decision on the
    // checks: they are not acknowledged and no action runs.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks.clone()), &typing)]);
    let config = RunConfig::builder().tool_confirmation_handler(Arc::new(Approve)).build();
    run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let answers = model.answers();
    assert_eq!(answers["call_1"].1, Some(ToolResultStatus::Failed));
    assert!(answers["call_1"].0.get("acknowledged_safety_checks").is_none(), "{answers:?}");
    assert!(halted(&answers["call_1/0"]), "{answers:?}");

    // No one to ask, and a policy that allows everything: a policy cannot acknowledge them, so
    // the call waits for a decision.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks), &typing)]);
    let policy = DeclarativePolicy::builder().allow("*").build();
    let config = RunConfig::builder().tool_policy(Arc::new(policy)).build();
    let (_, events) = run_agent(OpenAIComputerTool::new(actuator.clone()), model, config).await;
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let held = held_requests(&events);
    assert_eq!(held.len(), 1, "{events:?}");
    assert_eq!(held[0].tool_name, OPENAI_COMPUTER_TOOL);
}

/// E-CU-2: a safety-check decision that does not exist yet holds the computer call through the
/// agent's held-call path: the run parks, and the next run resumes the call with the person's
/// decision and acknowledges the checks.
#[tokio::test]
async fn a_held_safety_check_decision_parks_the_run_and_resumes_once_a_person_approves() {
    let checks = json!([{"id": "sc_1", "code": "malicious_instructions", "message": "Odd page."}]);
    let typing = [("type", json!({"type": "type", "text": "hi"}))];
    let store = Arc::new(InMemoryApprovalStore::new());
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks.clone()), &typing)]);
    let config = RunConfig::builder().approval_store(store.clone()).build();
    let (runner, first) =
        run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;

    // The run ends on the held computer call; the typing after it did not run.
    let held = held_requests(&first);
    assert_eq!(held.len(), 1, "{first:?}");
    assert_eq!(held[0].tool_name, OPENAI_COMPUTER_TOOL);
    assert_eq!(held[0].function_call_id.as_deref(), Some("call_1"));
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let scope = ApprovalScope::new("desk", "user", "session");
    let pending = store.pending(&scope).await.unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].request.tool_name, OPENAI_COMPUTER_TOOL);

    // A person decides in the store; the next run resumes the held call before the model is
    // asked, and its answer acknowledges the checks.
    store.decide(&scope, &held[0].fingerprint(), ToolApproval::approve()).await.unwrap();
    run(&runner).await;
    let answers = model.answers();
    assert!(ran(&answers["call_1"]), "{answers:?}");
    assert_eq!(answers["call_1"].0["acknowledged_safety_checks"], checks);
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot], "no halted action reruns");
}

#[tokio::test]
async fn safety_checks_are_not_acknowledged_by_a_standing_fingerprint_approval() {
    let checks = json!([{"id": "sc_1", "code": "malicious_instructions", "message": "Odd page."}]);
    let typing = [("type", json!({"type": "type", "text": "hi"}))];

    // The fingerprint of the held computer call.
    let store = Arc::new(InMemoryApprovalStore::new());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks.clone()), &typing)]);
    let config = RunConfig::builder().approval_store(store).build();
    let actuator = Arc::new(RecordingActuator::default());
    let (_, first) = run_agent(OpenAIComputerTool::new(actuator), model, config).await;
    let fingerprint = held_requests(&first)[0].fingerprint();

    // The same call approved as a `tool_approvals` entry runs, but acknowledges nothing.
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", Some(checks), &typing)]);
    let mut config = RunConfig::default();
    config.tool_approvals.insert(fingerprint, ToolApproval::approve());
    let (_, events) =
        run_agent(OpenAIComputerTool::new(actuator.clone()), model.clone(), config).await;
    assert!(held_requests(&events).is_empty(), "the standing approval decided the call");
    assert_eq!(actuator.kinds(), vec![ComputerActionKind::Screenshot]);
    let answers = model.answers();
    assert_eq!(answers["call_1"].1, Some(ToolResultStatus::Failed));
    assert!(answers["call_1"].0.get("acknowledged_safety_checks").is_none(), "{answers:?}");
    assert!(halted(&answers["call_1/0"]), "{answers:?}");
}

#[tokio::test]
async fn a_frozen_run_performs_no_action() {
    let actuator = Arc::new(RecordingActuator::default());
    let model = ScriptedModel::new(vec![computer_call("call_1", None, &form_actions())]);
    let runner =
        runner_for(OpenAIComputerTool::new(actuator.clone()), model, RunConfig::default()).await;
    runner.governance().freeze("incident 42");
    let events = run(&runner).await;
    assert!(actuator.kinds().is_empty());
    assert!(events.iter().any(Result::is_err), "the frozen run ends with an error: {events:?}");
}

// ---------------------------------------------------------------------------
// Scenario S8: the recorded computer_call through the OpenAI Responses client
// ---------------------------------------------------------------------------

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

/// Runs the recorded call under `config` and `policy`; returns the actions performed, the
/// tools of the first request, and the second request's input items.
async fn scenario_s8_with(
    config: RunConfig,
    policy: Arc<dyn ToolPolicy>,
) -> (Vec<ComputerAction>, Value, Vec<Value>) {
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
    let mut config = config;
    config.tool_policy = Some(policy);

    let agent = LlmAgentBuilder::new("operator")
        .model(Arc::new(model))
        .toolset(Arc::new(tool))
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
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    (actuator.actions(), first["tools"].clone(), second["input"].as_array().unwrap().clone())
}

/// [`scenario_s8_with`] under the recording policy; returns the actions performed, the calls
/// the policy saw, and the `computer_call_output` items of the request that answers the call.
async fn scenario_s8(config: RunConfig) -> (Vec<ComputerAction>, Vec<String>, Vec<Value>) {
    let policy = Arc::new(RecordingPolicy::default());
    let (actions, tools, input) = scenario_s8_with(config, policy.clone()).await;
    // The computer tool stands for its members on the wire.
    assert_eq!(tools, json!([{"type": "computer"}]));
    // The calls the actions became replay as the one computer call and its one answer.
    let types: Vec<&str> = input.iter().filter_map(|item| item["type"].as_str()).collect();
    assert!(
        !types.iter().any(|kind| kind.starts_with("function_call")),
        "no member call reaches the wire: {types:?}"
    );
    let outputs = input.into_iter().filter(|item| item["type"] == "computer_call_output").collect();
    (actions, policy.names(), outputs)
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
        scenario_s8(RunConfig::builder().tool_confirmation_handler(Arc::new(Person)).build()).await;

    assert_eq!(
        governed,
        vec![
            "computer",
            "computer.left_click",
            "computer.type",
            "computer.left_click",
            "computer.key",
            "computer.left_click",
            OPENAI_SCREEN_TOOL,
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
    // The policy saw the call, the first three actions and the capture.
    assert_eq!(governed.len(), 5, "{governed:?}");
    assert_eq!(governed.last().map(String::as_str), Some(OPENAI_SCREEN_TOOL));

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
            .tool_confirmation_handler(Arc::new(Declines(OPENAI_COMPUTER_TOOL)))
            .build(),
    )
    .await;
    assert_eq!(actions, vec![ComputerAction::Screenshot]);
    assert_eq!(outputs, vec![screenshot_output(None)]);
}

/// Refuses the computer call itself and allows every other.
#[derive(Debug)]
struct RefuseComputer;

#[async_trait]
impl ToolPolicy for RefuseComputer {
    async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision {
        if request.tool_name == OPENAI_COMPUTER_TOOL {
            PolicyDecision::Deny { reason: "the desktop is off limits".into() }
        } else {
            PolicyDecision::Allow
        }
    }
}

#[tokio::test]
async fn s8_a_refused_computer_call_is_still_answered_with_the_screen() {
    let (actions, _, input) =
        scenario_s8_with(RunConfig::default(), Arc::new(RefuseComputer)).await;
    // No action ran, and the session goes on: the refusal is answered with the screen.
    assert_eq!(actions, vec![ComputerAction::Screenshot]);
    let outputs: Vec<Value> =
        input.into_iter().filter(|item| item["type"] == "computer_call_output").collect();
    assert_eq!(outputs, vec![screenshot_output(None)]);
}
