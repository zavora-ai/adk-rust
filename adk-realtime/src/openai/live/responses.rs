//! Responses delegation: the backend's client-actioned items as governed tool calls.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use adk_core::{
    ActingConfig, ActingContext, AdkError, AdkIdentity, AppName, Content, ErrorCategory,
    ErrorComponent, Llm, LlmRequest, LlmResponse, LlmResponseStream, MeteredUsage, ModelCallScope,
    Part, Receipt, RunConfig, SessionId, ToolApproval, ToolConfirmationRequest, ToolResultStatus,
    UsageCall, UsageUnit, UsageVector, UserId, vendor_for_model,
};
use adk_runner::Runner;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use super::events::{LiveContext, LiveEvent};
use super::session::LiveSession;

/// The argument that marks a call as the backend's request to approve a call it makes
/// itself; `adk-agent` answers an authorized one with `{"approve": true}` without running the
/// built-in tool, as it does for `adk-model`'s OpenAI Responses client.
const PROVIDER_APPROVAL_KEY: &str = "x-adk-provider-approval";

/// The run's message; the calls themselves reach the agent as the model's turn.
const TURN_PROMPT: &str = "The voice assistant's Responses backend asked the application to run \
     the tool calls that follow. Run them; their results go back to the backend.";

/// The kinds of backend output item the client runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Function,
    Custom,
    McpApproval,
    Computer,
    Shell,
    ApplyPatch,
    ToolSearch,
}

impl Kind {
    fn of(item: &Value) -> Option<Self> {
        match item.get("type")?.as_str()? {
            "function_call" => Some(Self::Function),
            "custom_tool_call" => Some(Self::Custom),
            "mcp_approval_request" => Some(Self::McpApproval),
            "computer_call" => Some(Self::Computer),
            "shell_call" => Some(Self::Shell),
            "apply_patch_call" => Some(Self::ApplyPatch),
            // A hosted search runs on the provider and returns its own output.
            "tool_search_call"
                if item.get("execution").and_then(Value::as_str) == Some("client") =>
            {
                Some(Self::ToolSearch)
            }
            _ => None,
        }
    }

    fn output_type(self) -> &'static str {
        match self {
            Self::Function => "function_call_output",
            Self::Custom => "custom_tool_call_output",
            Self::McpApproval => "mcp_approval_response",
            Self::Computer => "computer_call_output",
            Self::Shell => "shell_call_output",
            Self::ApplyPatch => "apply_patch_call_output",
            Self::ToolSearch => "tool_search_output",
        }
    }

    /// The ID the item's answer refers to it by: an approval request's `id`, otherwise its
    /// `call_id`.
    fn answer_id(self, item: &Value) -> Option<&str> {
        let key = if self == Self::McpApproval { "id" } else { "call_id" };
        item.get(key)?.as_str().filter(|id| !id.is_empty())
    }

    /// The tool that runs `item`: a function call names it; another item runs on the tool
    /// whose native declaration (`x-adk-openai-tool`) matches it.
    fn tool(self, item: &Value, request: &LlmRequest) -> Option<String> {
        if self == Self::Function {
            return item.get("name").and_then(Value::as_str).map(str::to_string);
        }
        request.tools.iter().find_map(|(name, declaration)| {
            let native = declaration.get("x-adk-openai-tool")?;
            self.declared_by(native, name, item).then(|| name.to_string())
        })
    }

    fn declared_by(self, native: &Value, name: &str, item: &Value) -> bool {
        let declared = native.get("type").and_then(Value::as_str);
        match self {
            Self::Function => false,
            Self::Shell => declared == Some("shell"),
            Self::ApplyPatch => declared == Some("apply_patch"),
            Self::Computer => {
                matches!(declared, Some("computer" | "computer_use" | "computer_use_preview"))
            }
            Self::Custom => {
                let called = item.get("name").and_then(Value::as_str);
                declared == Some("custom")
                    && called.is_some()
                    && (native.get("name").and_then(Value::as_str) == called
                        || Some(name) == called)
            }
            Self::ToolSearch => {
                declared == Some("tool_search")
                    && native.get("execution").and_then(Value::as_str) == Some("client")
            }
            Self::McpApproval => {
                declared == Some("mcp")
                    && native.get("server_label").is_some()
                    && native.get("server_label") == item.get("server_label")
            }
        }
    }

    fn arguments(self, item: &Value) -> Value {
        let object = |key: &str| match item.get(key) {
            Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_else(|_| json!({})),
            Some(value @ Value::Object(_)) => value.clone(),
            _ => json!({}),
        };
        match self {
            Self::Function => object("arguments"),
            Self::Shell => object("action"),
            Self::ApplyPatch => object("operation"),
            Self::Computer => {
                let actions = item
                    .get("actions")
                    .filter(|actions| actions.is_array())
                    .cloned()
                    .or_else(|| item.get("action").map(|action| json!([action])))
                    .unwrap_or_else(|| json!([]));
                let mut args = json!({ "actions": actions });
                if let Some(checks) = item
                    .get("pending_safety_checks")
                    .filter(|checks| checks.as_array().is_some_and(|checks| !checks.is_empty()))
                {
                    args["pending_safety_checks"] = checks.clone();
                }
                args
            }
            Self::Custom => json!({ "input": item.get("input").cloned().unwrap_or_default() }),
            Self::ToolSearch => object("arguments"),
            Self::McpApproval => json!({
                "server_label": item.get("server_label").cloned().unwrap_or_default(),
                "name": item.get("name").cloned().unwrap_or_default(),
                "arguments": object("arguments"),
                PROVIDER_APPROVAL_KEY: true,
            }),
        }
    }
}

/// What a call's function response says, for writing the item's answer.
struct Outcome<'a> {
    response: &'a Value,
    failed: bool,
    inline: &'a [adk_core::InlineDataPart],
    files: &'a [adk_core::FileDataPart],
}

impl Outcome<'_> {
    fn text(&self) -> String {
        match self.response {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        }
    }

    /// A refusal or failure explains itself in `error`.
    fn message(&self) -> String {
        self.response
            .get("error")
            .and_then(Value::as_str)
            .map_or_else(|| self.text(), str::to_string)
    }
}

/// The items answering the client call `item`: its output item, and for a computer call
/// answered without a screenshot, such as one refused by policy, a blank placeholder
/// screenshot followed by a developer note saying why, since the output takes no text.
fn answer(kind: Kind, id: &str, item: &Value, outcome: &Outcome<'_>) -> Vec<Value> {
    let response = outcome.response;
    let failed = outcome.failed;
    let mut answer = match kind {
        Kind::Function => {
            json!({ "type": "function_call_output", "call_id": id, "output": outcome.text() })
        }
        Kind::Custom => {
            json!({ "type": "custom_tool_call_output", "call_id": id, "output": outcome.text() })
        }
        Kind::McpApproval => {
            let approve = !failed && response.get("approve").and_then(Value::as_bool) == Some(true);
            let mut answer = json!({
                "type": "mcp_approval_response", "approval_request_id": id, "approve": approve,
            });
            if !approve {
                answer["reason"] = outcome.message().into();
            }
            return vec![answer];
        }
        Kind::Shell => {
            let output = match response.get("output").filter(|output| output.is_array()) {
                Some(output) => output.clone(),
                None => {
                    let field = |key: &str| response.get(key).and_then(Value::as_str);
                    let exit_code = response.get("exit_code").and_then(Value::as_i64);
                    let text = outcome.text();
                    let message = outcome.message();
                    let (stdout, stderr, exit_code) =
                        if field("stdout").is_some() || field("stderr").is_some() {
                            let code = exit_code.unwrap_or(i64::from(failed));
                            (
                                field("stdout").unwrap_or("").to_string(),
                                field("stderr").unwrap_or("").to_string(),
                                code,
                            )
                        } else if failed {
                            (String::new(), message, 1)
                        } else {
                            (text, String::new(), 0)
                        };
                    let outcome =
                        if response.get("timed_out").and_then(Value::as_bool) == Some(true) {
                            json!({ "type": "timeout" })
                        } else {
                            json!({ "type": "exit", "exit_code": exit_code })
                        };
                    json!([{ "stdout": stdout, "stderr": stderr, "outcome": outcome }])
                }
            };
            let mut answer =
                json!({ "type": "shell_call_output", "call_id": id, "output": output });
            if let Some(limit) = item.pointer("/action/max_output_length").filter(|v| !v.is_null())
            {
                answer["max_output_length"] = limit.clone();
            }
            answer
        }
        Kind::ApplyPatch => {
            let status = match response.get("status").and_then(Value::as_str) {
                Some(status @ ("completed" | "failed")) => status,
                _ if failed => "failed",
                _ => "completed",
            };
            let output = response.get("output").and_then(Value::as_str).map_or_else(
                || if failed { outcome.message() } else { outcome.text() },
                str::to_string,
            );
            let mut answer =
                json!({ "type": "apply_patch_call_output", "call_id": id, "status": status });
            if !output.is_empty() {
                answer["output"] = output.into();
            }
            answer
        }
        Kind::Computer => {
            let stated = response
                .get("output")
                .filter(|output| {
                    output.get("type").and_then(Value::as_str) == Some("computer_screenshot")
                })
                .cloned();
            let inline = || {
                outcome.inline.iter().find(|data| data.mime_type.starts_with("image/")).map(
                    |data| {
                        json!({
                            "type": "computer_screenshot",
                            "image_url": format!(
                                "data:{};base64,{}",
                                data.mime_type,
                                STANDARD.encode(&data.data)
                            ),
                        })
                    },
                )
            };
            let file = || {
                outcome.files.iter().find(|file| file.mime_type.starts_with("image/")).map(|file| {
                    let source =
                        if file.file_uri.starts_with("file-") { "file_id" } else { "image_url" };
                    json!({ "type": "computer_screenshot", source: file.file_uri })
                })
            };
            let Some(screenshot) = stated.or_else(inline).or_else(file) else {
                tracing::warn!(
                    "a gpt-live computer call was answered without a screenshot; a blank one stands in"
                );
                let note = if failed {
                    format!(
                        "The computer action was not run: {}. The screenshot is a blank \
                         placeholder; do not retry the action.",
                        outcome.message()
                    )
                } else {
                    "The computer action ran, but the application returned no screenshot; the \
                     screenshot is a blank placeholder."
                        .to_string()
                };
                let placeholder = json!({
                    "type": "computer_call_output", "call_id": id,
                    "output": { "type": "computer_screenshot", "image_url": BLANK_SCREENSHOT },
                });
                let note = json!({
                    "type": "message", "role": "developer",
                    "content": [{ "type": "input_text", "text": note }],
                });
                return vec![placeholder, note];
            };
            let mut answer =
                json!({ "type": "computer_call_output", "call_id": id, "output": screenshot });
            // Only the executor knows whether a person approved the safety checks.
            if let Some(checks) =
                response.get("acknowledged_safety_checks").filter(|v| v.is_array())
            {
                answer["acknowledged_safety_checks"] = checks.clone();
            }
            answer
        }
        Kind::ToolSearch => {
            let tools = response
                .get("tools")
                .filter(|tools| tools.is_array() && !failed)
                .cloned()
                .unwrap_or_else(|| json!([]));
            json!({
                "type": "tool_search_output", "execution": "client", "call_id": id,
                "status": "completed", "tools": tools,
            })
        }
    };
    // A call a program made is answered to that program.
    if let Some(caller) = item.get("caller").filter(|caller| !caller.is_null()) {
        answer["caller"] = caller.clone();
    }
    vec![answer]
}

/// A transparent 1×1 PNG, the screenshot of a computer call that has none.
const BLANK_SCREENSHOT: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

/// Opens the marker a run's message carries: `[gpt-live backend turn <driver>:<token>]`.
const TURN_MARKER: &str = "[gpt-live backend turn ";

/// The most items kept for one backend response still in progress.
const COLLECT_LIMIT: usize = 256;

/// The acting configuration under which the runner's root agent `root` acts as `acting`.
pub(super) fn acting_config(root: &str, acting: ActingContext) -> ActingConfig {
    let mut config = ActingConfig::default().with_principal(root, acting.agent);
    config.on_behalf_of = acting.on_behalf_of;
    config.delegation_chain = acting.delegation_chain;
    config
}

/// The answers and continuations remembered for matching a rejection Live reports.
const SENT_MEMORY: usize = 512;

/// How long a call stays held for approval before it is answered as not approved in time.
const DEFAULT_HOLD_TIMEOUT: Duration = Duration::from_secs(600);

/// One backend response's calls, waiting for or handed to a governed run.
struct Turn {
    /// The driver whose run serves the turn.
    driver: u64,
    /// Names the turn in its run's message, so that run reads this turn and no other.
    token: String,
    session: Arc<LiveSession>,
    items: Vec<Value>,
    /// Calls handed to the run and not yet answered.
    outstanding: AtomicUsize,
    /// Set once an answer of the turn did not reach Live: the turn sends nothing more.
    failed: AtomicBool,
}

impl Turn {
    fn new(driver: u64, session: Arc<LiveSession>, items: Vec<Value>) -> Self {
        Self {
            driver,
            token: uuid::Uuid::new_v4().simple().to_string(),
            session,
            items,
            outstanding: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
        }
    }

    fn marker(&self) -> String {
        format!("{TURN_MARKER}{}:{}]", self.driver, self.token)
    }

    /// Counts one call answered; `true` for the turn's last.
    fn settle_one(&self) -> bool {
        self.outstanding.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            == Ok(1)
    }
}

/// The driver and turn of the newest marker in `contents`: the turn the run serving them was
/// started for.
fn turn_marker(contents: &[Content]) -> Option<(u64, String)> {
    contents
        .iter()
        .rev()
        .filter(|content| content.role == "user")
        .flat_map(|content| content.parts.iter().rev())
        .filter_map(Part::text)
        .find_map(|text| {
            let rest = &text[text.rfind(TURN_MARKER)? + TURN_MARKER.len()..];
            let (driver, rest) = rest.split_once(':')?;
            let (token, _) = rest.split_once(']')?;
            Some((driver.parse().ok()?, token.to_string()))
        })
}

/// A call handed to a run and not yet answered.
struct OpenCall {
    kind: Kind,
    item: Value,
    turn: Arc<Turn>,
}

/// One call's answer items, on their way to the turn's session.
type Answer = (Arc<Turn>, Vec<Value>);

#[derive(Default)]
struct RelayState {
    /// Turns handed to a run and not yet read by its first model call, by token.
    waiting: HashMap<String, Arc<Turn>>,
    /// Calls handed to a run and not yet answered, by driver and answer ID.
    open: HashMap<(u64, String), OpenCall>,
    /// The ADK session each driver's runs use, so no two drivers share one.
    drivers: HashMap<u64, AdkIdentity>,
    /// The event IDs of the answers and continuations sent, newest last, with their turn.
    sent: VecDeque<(String, Arc<Turn>)>,
}

struct Relay {
    model: String,
    next_driver: AtomicU64,
    state: Mutex<RelayState>,
}

impl Relay {
    fn state(&self) -> std::sync::MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a driver whose runs use the ADK session `identity`.
    fn register(&self, identity: &AdkIdentity) -> adk_core::Result<u64> {
        let mut state = self.state();
        if state.drivers.values().any(|other| other == identity) {
            return Err(AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::InvalidInput,
                "realtime.openai_live.driver_session_shared",
                format!(
                    "another LiveResponsesDriver on this model already runs in ADK session '{}' \
                     of user '{}'; give each GPT-Live session its own ADK session",
                    identity.session_id, identity.user_id
                ),
            ));
        }
        let id = self.next_driver.fetch_add(1, Ordering::SeqCst);
        state.drivers.insert(id, identity.clone());
        Ok(id)
    }

    /// Forgets a dropped driver and every turn and call it left.
    fn unregister(&self, driver: u64) {
        let mut state = self.state();
        state.drivers.remove(&driver);
        state.waiting.retain(|_, turn| turn.driver != driver);
        state.open.retain(|(owner, _), _| *owner != driver);
        state.sent.retain(|(_, turn)| turn.driver != driver);
    }

    /// Sends `answers` to their sessions, and `response.create` for each turn they complete.
    /// Every answer is tried; the first failure is returned, and a turn whose answer failed
    /// sends nothing more.
    async fn deliver(&self, answers: Vec<Answer>) -> adk_core::Result<()> {
        let mut first: Option<AdkError> = None;
        'answers: for (turn, items) in answers {
            for item in items {
                if turn.failed.load(Ordering::SeqCst) {
                    continue 'answers;
                }
                match turn.session.create_response_item(item).await {
                    Ok(event_id) => self.sent(event_id, &turn),
                    Err(error) => {
                        turn.failed.store(true, Ordering::SeqCst);
                        first.get_or_insert(undelivered(error));
                        continue 'answers;
                    }
                }
            }
            if turn.settle_one() && !turn.failed.load(Ordering::SeqCst) {
                match turn.session.force_delegation().await {
                    Ok(event_id) => self.sent(event_id, &turn),
                    Err(error) => {
                        first.get_or_insert(undelivered(error));
                    }
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Remembers that `event_id` carried an answer or continuation of `turn`, so a rejection
    /// Live reports for it fails the turn.
    fn sent(&self, event_id: String, turn: &Arc<Turn>) {
        let mut state = self.state();
        if state.sent.len() == SENT_MEMORY {
            state.sent.pop_front();
        }
        state.sent.push_back((event_id, Arc::clone(turn)));
    }

    /// The turn of `driver` whose event `event_id` Live rejected: marked failed, its open
    /// calls dropped, since nothing more can reach the backend for it.
    fn rejected(&self, driver: u64, event_id: &str) -> Option<Arc<Turn>> {
        let mut state = self.state();
        let index =
            state.sent.iter().position(|(sent, turn)| sent == event_id && turn.driver == driver)?;
        let (_, turn) = state.sent.remove(index)?;
        if turn.failed.swap(true, Ordering::SeqCst) {
            return None;
        }
        state.open.retain(|_, call| !Arc::ptr_eq(&call.turn, &turn));
        state.waiting.remove(&turn.token);
        Some(turn)
    }

    /// Takes the answers `parts`, newest first, settle for the open calls of `driver`: the
    /// newest response of each call, unless it holds the call for approval, in which case the
    /// call stays open until it is resumed. Stops once every open call is accounted for or
    /// the parts pass the message of the oldest open turn.
    fn take_answers<'a>(&self, driver: u64, parts: impl Iterator<Item = &'a Part>) -> Vec<Answer> {
        let mut state = self.state();
        let mut unseen: HashSet<String> = HashSet::new();
        let mut regions: HashSet<String> = HashSet::new();
        for ((owner, id), call) in &state.open {
            if *owner == driver {
                unseen.insert(id.clone());
                regions.insert(call.turn.marker());
            }
        }
        let mut settled: Vec<&Part> = Vec::new();
        for part in parts {
            if unseen.is_empty() || regions.is_empty() {
                break;
            }
            match part {
                // The newest response decides: a held call is accounted for and stays open.
                Part::FunctionResponse { id: Some(id), .. }
                    if unseen.remove(id)
                        && part.tool_result_status() != Some(ToolResultStatus::Held) =>
                {
                    settled.push(part);
                }
                Part::Text { text, .. } => regions.retain(|marker| !text.contains(marker.as_str())),
                _ => {}
            }
        }
        settled
            .into_iter()
            .filter_map(|part| {
                let Part::FunctionResponse { function_response, id: Some(id), .. } = part else {
                    return None;
                };
                let call = state.open.remove(&(driver, id.clone()))?;
                let outcome = Outcome {
                    response: &function_response.response,
                    failed: part.tool_result_status().is_some_and(ToolResultStatus::is_error),
                    inline: &function_response.inline_data,
                    files: &function_response.file_data,
                };
                Some((call.turn, answer(call.kind, id, &call.item, &outcome)))
            })
            .collect()
    }

    /// Answers every call of `turn` still open, except those in `held`, as not run.
    async fn fail_open(&self, turn: &Arc<Turn>, held: &HashSet<String>, reason: &str) {
        let answers: Vec<Answer> = {
            let mut state = self.state();
            let ids: Vec<(u64, String)> = state
                .open
                .iter()
                .filter(|((_, id), call)| Arc::ptr_eq(&call.turn, turn) && !held.contains(id))
                .map(|(key, _)| key.clone())
                .collect();
            ids.into_iter()
                .filter_map(|key| {
                    let call = state.open.remove(&key)?;
                    let response = json!({ "error": reason });
                    let outcome =
                        Outcome { response: &response, failed: true, inline: &[], files: &[] };
                    Some((call.turn, answer(call.kind, &key.1, &call.item, &outcome)))
                })
                .collect()
        };
        if let Err(error) = self.deliver(answers).await {
            tracing::warn!(error.code = %error.code, "gpt-live backend calls left unanswered");
        }
    }
}

fn undelivered(error: crate::error::RealtimeError) -> AdkError {
    AdkError::new(
        ErrorComponent::Realtime,
        ErrorCategory::Unavailable,
        "realtime.openai_live.result_undelivered",
        format!("a tool result could not be sent to the GPT-Live backend ({})", error.kind()),
    )
}

fn model_turn(parts: Vec<Part>, model: &str) -> LlmResponseStream {
    let response = LlmResponse {
        content: Some(Content { role: "model".to_string(), parts }),
        turn_complete: true,
        model: Some(model.to_string()),
        provider: Some("openai-live".to_string()),
        ..LlmResponse::default()
    };
    Box::pin(futures::stream::iter(vec![Ok(response)]))
}

/// The model an agent runs on to serve a Responses delegation: its turns are the calls the
/// backend left to the client, and the agent's results go back to the backend.
///
/// Live's Responses backend runs hosted tools itself and leaves function calls, custom tool
/// calls, MCP approval requests, computer, shell and apply-patch calls and client tool search
/// to the application. [`LiveResponsesDriver`] hands each backend response's calls to a
/// [`Runner`] run whose agent is an `LlmAgent` on this model, so `authorize_tool_call` decides
/// every one:
///
/// | Backend item | The agent's call | Answer sent with `response.item.create` |
/// |--------------|------------------|----------------------------------------|
/// | `function_call` | the tool it names, with its arguments | `function_call_output` |
/// | `custom_tool_call` | the tool declared `{"type": "custom", "name": …}` (`x-adk-openai-tool`), `{"input": …}` | `custom_tool_call_output` |
/// | `mcp_approval_request` | the built-in tool declared `{"type": "mcp", "server_label": …}`, marked `x-adk-provider-approval` | `mcp_approval_response`, approved only when the call is authorized |
/// | `computer_call`, `shell_call`, `apply_patch_call`, `tool_search_call` (`execution: client`) | the tool declared with that type | the matching `*_output` item |
///
/// Once a response's calls are all answered, the model sends `response.create` and the
/// backend continues. A call held for approval stays open: the run ends on the hold, and the
/// result goes to the backend when the held call is resumed.
///
/// One model can serve many drivers, one per GPT-Live session: each driver's run message
/// names the turn it serves, so a run reads its own driver's backend calls and no other's.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::Llm;
/// use adk_realtime::openai::live::LiveResponsesModel;
///
/// let model = LiveResponsesModel::new("gpt-6-luna");
/// let llm: Arc<dyn Llm> = Arc::new(model.clone());
/// assert_eq!(llm.name(), "gpt-6-luna");
/// // Build an LlmAgent on `llm` with the backend's client tools, a Runner on the agent, and
/// // a LiveResponsesDriver on the runner and `model`.
/// ```
#[derive(Clone)]
pub struct LiveResponsesModel {
    relay: Arc<Relay>,
}

impl std::fmt::Debug for LiveResponsesModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveResponsesModel")
            .field("model", &self.relay.model)
            .finish_non_exhaustive()
    }
}

impl LiveResponsesModel {
    /// A model standing for the backend `backend_model` of a session's
    /// [`ResponsesBackend`](super::ResponsesBackend).
    pub fn new(backend_model: impl Into<String>) -> Self {
        Self {
            relay: Arc::new(Relay {
                model: backend_model.into(),
                next_driver: AtomicU64::new(1),
                state: Mutex::new(RelayState::default()),
            }),
        }
    }
}

#[async_trait]
impl Llm for LiveResponsesModel {
    fn name(&self) -> &str {
        &self.relay.model
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let relay = &self.relay;
        let Some((driver, token)) = turn_marker(&request.contents) else {
            return Err(AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::InvalidInput,
                "realtime.openai_live.no_backend_turn",
                "no GPT-Live backend call is waiting; run this model only through a LiveResponsesDriver",
            ));
        };
        let answers = relay.take_answers(
            driver,
            request.contents.iter().rev().flat_map(|content| content.parts.iter().rev()),
        );
        let sent = answers.len();
        let delivered = relay.deliver(answers).await;
        // A call held in an earlier turn can be resumed at the start of this turn's run: its
        // answer goes out above, and this turn's calls still follow.
        let waiting = relay.state().waiting.remove(&token);
        let Some(turn) = waiting else {
            delivered?;
            let note = if sent == 0 {
                "No GPT-Live backend call is waiting for this run.".to_string()
            } else {
                format!("Sent {sent} tool result(s) to the GPT-Live backend.")
            };
            return Ok(model_turn(vec![Part::text_part(note)], &relay.model));
        };
        if let Err(error) = delivered {
            tracing::warn!(error.code = %error.code, "gpt-live backend results undelivered");
        }
        let mut calls = Vec::new();
        let mut unrun = Vec::new();
        {
            let mut state = relay.state();
            for item in &turn.items {
                let Some(kind) = Kind::of(item) else { continue };
                let Some(id) = kind.answer_id(item).map(str::to_string) else { continue };
                match kind.tool(item, &request) {
                    Some(name) => {
                        calls.push(Part::FunctionCall {
                            name,
                            args: kind.arguments(item),
                            id: Some(id.clone()),
                            thought_signature: None,
                        });
                        let call = OpenCall { kind, item: item.clone(), turn: Arc::clone(&turn) };
                        state.open.insert((driver, id), call);
                    }
                    None => {
                        tracing::warn!(
                            item.kind = kind.output_type(),
                            "no declared tool runs the gpt-live backend call; answered as not run"
                        );
                        let response =
                            json!({ "error": "no tool of the application runs this call" });
                        let outcome =
                            Outcome { response: &response, failed: true, inline: &[], files: &[] };
                        unrun.push((Arc::clone(&turn), answer(kind, &id, item, &outcome)));
                    }
                }
            }
            turn.outstanding.store(calls.len() + unrun.len(), Ordering::SeqCst);
        }
        relay.deliver(unrun).await?;
        if calls.is_empty() {
            let note = "The GPT-Live backend's calls were answered as not run.";
            return Ok(model_turn(vec![Part::text_part(note)], &relay.model));
        }
        Ok(model_turn(calls, &relay.model))
    }
}

/// Runs the calls a GPT-Live Responses backend leaves to the client as governed [`Runner`]
/// runs, and sends their results back to the backend.
///
/// The driver follows the backend's stream (`response.event`): it collects each finished
/// client-actioned item from the inner `response.output_item.done`, and when the backend's
/// response is done, runs those calls as one [`Runner`] run on the runner's root agent, an
/// `LlmAgent` on the [`LiveResponsesModel`]. The agent acts as the runner's configured
/// principal, or as the Live session's acting agent when
/// [`with_acting_context`](Self::with_acting_context) names it. A call the response also
/// answered ran on the provider and is left alone. Runs go one at a time, in the order the
/// backend finished its responses.
///
/// | During a run | The driver |
/// |--------------|------------|
/// | A call is authorized and runs, or is refused | Its result or refusal goes back as the matching output item; when the response's last call is answered, `response.create` lets the backend continue |
/// | A call is held for approval | Answers the response's other calls, tells Live through `session.thinking.append` that the task waits for approval, and lists the call in [`held`](Self::held); [`resume`](Self::resume) sends its result to the backend, and a call still held after [`with_hold_timeout`](Self::with_hold_timeout) is answered as not approved in time |
/// | The run fails before answering | Answers the open calls as not run, so the backend is never left waiting |
/// | A computer call is refused or returns no screenshot | Answers it with a blank placeholder screenshot and a developer message saying why |
/// | Live rejects an answer with an `error` naming its event | Drops the turn's open calls and tells Live through `session.thinking.append` that the task failed |
///
/// The ADK session the runs use must exist before the first backend call.
///
/// [`with_meter`](Self::with_meter) meters the backend's tokens: Live bills the session's
/// time, and the backend's Responses calls separately. On `gpt-live-1.2`, Live sends the
/// backend up to eight sampled camera frames per delegation, and their image tokens count in
/// the backend's input tokens.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::{SessionId, UserId};
/// use adk_realtime::openai::live::{
///     LiveConfig, LiveDelegationMode, LiveResponsesDriver, LiveResponsesModel, LiveSessions,
///     ResponsesBackend,
/// };
/// use adk_runner::Runner;
///
/// # async fn run(model: LiveResponsesModel, runner: Arc<Runner>) -> Result<(), Box<dyn std::error::Error>> {
/// // `runner` runs an LlmAgent on `model` with the tools the backend declares.
/// let backend = ResponsesBackend::new("gpt-6-luna").with_tools(vec![serde_json::json!({
///     "type": "function", "name": "find_order",
///     "parameters": {"type": "object", "properties": {"id": {"type": "string"}}},
/// })]);
/// let live = Arc::new(
///     LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
///         .connect(LiveConfig::new("You track orders.").with_delegation(LiveDelegationMode::Responses(backend)))
///         .await?,
/// );
/// let driver = Arc::new(LiveResponsesDriver::new(
///     runner,
///     &model,
///     UserId::try_from("caller-42")?,
///     SessionId::try_from("call-7")?,
/// )?);
/// let follower = driver.attach(live.clone());
/// while live.next_event().await.is_ok() {}
/// follower.await?;
/// # Ok(()) }
/// ```
pub struct LiveResponsesDriver {
    runner: Arc<Runner>,
    identity: AdkIdentity,
    relay: Arc<Relay>,
    /// This driver's key in the relay.
    id: u64,
    /// Of each backend response in progress, by delegation: the client-actioned items and
    /// the calls the response answered itself.
    collecting: Mutex<HashMap<String, Collected>>,
    serial: tokio::sync::Mutex<()>,
    meter: Option<Arc<BackendMeter>>,
    /// Calls the driver's runs hold for approval, by call ID.
    held: Mutex<HashMap<String, HeldCall>>,
    hold_timeout: Duration,
    acting: Option<ActingConfig>,
}

/// A call held for approval and the session its backend waits in.
struct HeldCall {
    request: ToolConfirmationRequest,
    session: Arc<LiveSession>,
    /// When the hold lapses; a newer hold of the same call moves it.
    expires_at: tokio::time::Instant,
}

/// Prices a backend response's receipt in micro-USD; `None` when the model is unpriced.
type BackendPricer = dyn Fn(&Receipt) -> Option<u64> + Send + Sync;

/// Meters the backend's Responses calls in the scope's spend ledger and budget.
struct BackendMeter {
    scope: ModelCallScope,
    price: Box<BackendPricer>,
}

impl BackendMeter {
    /// Commits the usage of the backend response `response`, which Live has already run.
    ///
    /// When the scope refuses it, the spend is recorded anyway, as `SpendLedger::commit`
    /// records spend past a limit, and the session is asked to close, so no further backend
    /// call is made. An unpriced response is recorded as units and a receipt without a cost.
    async fn commit(&self, live: &LiveSession, model: &str, response: &Value) {
        let Some(usage) = response.get("usage").filter(|usage| usage.is_object()) else { return };
        let modality = super::decisions::modality_usage(usage);
        let count = |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
        let (input, output) = (count("/input_tokens"), count("/output_tokens"));
        let mut receipt = Receipt::new(model, String::new())
            .with_provider(vendor_for_model(model))
            .with_usage(modality);
        if let Some(served) = response.get("model").and_then(Value::as_str) {
            receipt = receipt.with_served_model(served);
        }
        if let Some(id) = response.get("id").and_then(Value::as_str) {
            receipt = receipt.with_request_id(id);
        }
        let cost = (self.price)(&receipt);
        if let Some(cost) = cost {
            receipt = receipt.with_cost_micro_usd(cost);
        }
        let units = UsageVector::new()
            .with(UsageUnit::InputTokens, input)
            .with(UsageUnit::OutputTokens, output);
        if cost.is_none() {
            tracing::warn!(
                model,
                "gpt-live backend model is unpriced; its usage is recorded without a cost"
            );
        }
        let mut metered = MeteredUsage::new(units.clone()).with_receipt(receipt.clone());
        if let Some(cost) = cost {
            metered = metered.with_cost_micro_usd(cost);
        }
        let vendor = vendor_for_model(model);
        let mut call = UsageCall::new(vendor, model).with_units(units);
        if let Some(cost) = cost {
            call = call.with_max_cost_micro_usd(cost);
        }
        let error = match self.scope.begin_usage(&call).await {
            Ok(hold) => {
                hold.commit(metered).await;
                return;
            }
            Err(error) => error,
        };
        tracing::warn!(
            session.id = %live.id(),
            error.code = %error.code,
            "gpt-live backend spend refused; recording it and closing the session"
        );
        // The spend already happened: a hold of nothing, committed at the actual cost, records
        // it past the cap so later reservations see it.
        let spent = UsageCall::new(vendor, model).with_max_cost_micro_usd(0);
        match self.scope.begin_usage(&spent).await {
            Ok(hold) => hold.commit(metered).await,
            Err(error) => {
                tracing::warn!(
                    session.id = %live.id(),
                    error.code = %error.code,
                    "gpt-live backend spend could not be recorded; only its receipt is kept"
                );
                self.scope.record_receipt(receipt).await;
            }
        }
        let _ = live.request_close().await;
    }
}

/// What the driver keeps of one backend response in progress: never hosted results, which
/// can be large, only the items the client runs and the calls the response answered.
#[derive(Default)]
struct Collected {
    calls: Vec<Value>,
    /// `(output type, call ID)` of every output item the response carried.
    answered: HashSet<(String, String)>,
}

impl Collected {
    fn push(&mut self, item: &Value) {
        if let Some(kind) = Kind::of(item) {
            if self.calls.len() < COLLECT_LIMIT {
                self.calls.push(item.clone());
            } else {
                tracing::warn!(
                    item.kind = kind.output_type(),
                    "gpt-live backend response has too many client calls; one dropped"
                );
            }
        } else if let (Some(kind), Some(id)) =
            (item.get("type").and_then(Value::as_str), item.get("call_id").and_then(Value::as_str))
            && self.answered.len() < COLLECT_LIMIT
        {
            self.answered.insert((kind.to_string(), id.to_string()));
        }
    }
}

impl std::fmt::Debug for LiveResponsesDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveResponsesDriver")
            .field("identity", &self.identity)
            .field("model", &self.relay.model)
            .finish_non_exhaustive()
    }
}

impl Drop for LiveResponsesDriver {
    fn drop(&mut self) {
        self.relay.unregister(self.id);
    }
}

impl LiveResponsesDriver {
    /// A driver that runs backend calls on `runner`, whose agent runs on `model`, in the ADK
    /// session `session_id` of `user_id`.
    ///
    /// One model serves any number of drivers, each in its own ADK session.
    ///
    /// # Errors
    ///
    /// The identity error when the runner's app name is not a valid [`AppName`], and
    /// `realtime.openai_live.driver_session_shared` when another driver on `model` already
    /// runs in that ADK session.
    pub fn new(
        runner: Arc<Runner>,
        model: &LiveResponsesModel,
        user_id: UserId,
        session_id: SessionId,
    ) -> adk_core::Result<Self> {
        let app_name = AppName::try_from(runner.app_name().to_string())?;
        let identity = AdkIdentity::new(app_name, user_id, session_id);
        let id = model.relay.register(&identity)?;
        Ok(Self {
            identity,
            runner,
            relay: Arc::clone(&model.relay),
            id,
            collecting: Mutex::new(HashMap::new()),
            serial: tokio::sync::Mutex::new(()),
            meter: None,
            held: Mutex::new(HashMap::new()),
            hold_timeout: DEFAULT_HOLD_TIMEOUT,
            acting: None,
        })
    }

    /// Runs the backend's calls as `acting`, the Live session's acting agent: the runner's
    /// root agent acts as `acting.agent`, for its subject and delegation chain, so every
    /// receipt, ledger entry and held call names it.
    #[must_use]
    pub fn with_acting_context(mut self, acting: ActingContext) -> Self {
        self.acting = Some(acting_config(self.runner.root_agent_name(), acting));
        self
    }

    /// Sets how long a call stays held for approval before it is answered as not approved
    /// in time, so the backend is never left waiting; ten minutes by default.
    #[must_use]
    pub fn with_hold_timeout(mut self, timeout: Duration) -> Self {
        self.hold_timeout = timeout;
        self
    }

    /// The calls the driver's runs hold for approval. Decide each and resume it with
    /// [`resume`](Self::resume).
    pub fn held(&self) -> Vec<ToolConfirmationRequest> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|held| held.request.clone())
            .collect()
    }

    /// Resumes the held call `function_call_id` with `approval`, through the runner's
    /// held-call path: a run with an empty message, whose agent dispatches the original call
    /// on approval — or answers it denied — without authorizing it as a new call. The result
    /// goes to the backend, and `response.create` follows once the backend response's last
    /// call is answered.
    ///
    /// # Errors
    ///
    /// `realtime.openai_live.no_held_call` when the driver holds no such call, as when it was
    /// already resumed or its hold lapsed.
    pub async fn resume(
        self: &Arc<Self>,
        function_call_id: &str,
        approval: ToolApproval,
    ) -> adk_core::Result<()> {
        let held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(function_call_id)
            .ok_or_else(|| {
                AdkError::new(
                    ErrorComponent::Realtime,
                    ErrorCategory::NotFound,
                    "realtime.openai_live.no_held_call",
                    format!(
                        "the GPT-Live driver holds no call '{function_call_id}'; it was resumed \
                         already, its hold lapsed, or it was never held"
                    ),
                )
            })?;
        let _serial = self.serial.lock().await;
        let mut config = self.run_config();
        config.tool_approvals.insert(held.request.fingerprint(), approval);
        let outcome = self.drive(Content::new("user").with_text(""), config).await;
        let answers = self.relay.take_answers(self.id, outcome.results.iter().rev());
        let delivered = self.relay.deliver(answers).await;
        self.remember_held(&outcome, &held.session);
        delivered
    }

    /// Forgets held calls a run answered without [`resume`](Self::resume), as a run does when
    /// it finds a decision already recorded for a call it holds.
    fn forget_answered(&self) {
        let state = self.relay.state();
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id, _| state.open.contains_key(&(self.id, id.clone())));
    }

    /// The configuration of every run the driver starts.
    fn run_config(&self) -> RunConfig {
        let mut config = self.runner.run_config().clone();
        if let Some(acting) = &self.acting {
            config.acting = acting.clone();
        }
        config
    }

    /// Keeps the calls `outcome` held, each until resumed or until its hold lapses.
    fn remember_held(self: &Arc<Self>, outcome: &RunOutcome, session: &Arc<LiveSession>) {
        for request in &outcome.requests {
            let Some(id) = request.function_call_id.clone() else {
                tracing::warn!(tool.name = %request.tool_name, "held gpt-live backend call has no call ID; it cannot be resumed");
                continue;
            };
            let expires_at = tokio::time::Instant::now() + self.hold_timeout;
            let held =
                HeldCall { request: request.clone(), session: Arc::clone(session), expires_at };
            self.held.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), held);
            let driver = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep_until(expires_at).await;
                let Some(driver) = driver.upgrade() else { return };
                let lapsed = driver
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&id)
                    .is_some_and(|held| held.expires_at == expires_at);
                if lapsed {
                    tracing::warn!(call.id = %id, "gpt-live backend call not approved in time; answered as denied");
                    let denied = ToolApproval::deny().with_message("not approved in time");
                    if let Err(error) = driver.resume(&id, denied).await {
                        tracing::warn!(error.code = %error.code, "lapsed gpt-live backend call not answered");
                    }
                }
            });
        }
    }

    /// Meters the backend's token usage under `scope`, each backend response priced by
    /// `price` — for example `adk_model`'s
    /// `PricingCatalog::standard().receipt_cost_micro_usd(receipt)`.
    ///
    /// Live starts each backend call itself, so the meter commits a response's usage once its
    /// nested `response.done` reports it, with a receipt naming the backend model and the
    /// response's ID. When the scope's spend ledger or budget refuses that usage, the receipt
    /// is still stored and the session is asked to close, so the backend is called no more.
    #[must_use]
    pub fn with_meter(
        mut self,
        scope: ModelCallScope,
        price: impl Fn(&Receipt) -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.meter = Some(Arc::new(BackendMeter { scope, price: Box::new(price) }));
        self
    }

    /// Serves `live` from now on. Returns the task that follows the session's events through
    /// [`LiveSession::subscribe`]; it ends when the session ends. The events reach the driver
    /// as a reader takes them with [`LiveSession::next_event`].
    pub fn attach(self: &Arc<Self>, live: Arc<LiveSession>) -> JoinHandle<()> {
        let mut events = live.subscribe();
        let driver = Arc::clone(self);
        tokio::spawn(async move {
            let mut tasks: Vec<JoinHandle<()>> = Vec::new();
            loop {
                match events.recv().await {
                    Ok(LiveEvent::Closed { .. }) | Err(RecvError::Closed) => {
                        driver.collecting.lock().unwrap_or_else(PoisonError::into_inner).clear();
                        break;
                    }
                    Ok(event) => {
                        if let Some(task) = driver.observe(&live, &event) {
                            tasks.retain(|task| !task.is_finished());
                            tasks.push(task);
                        }
                    }
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(
                            events.missed = missed,
                            "responses driver fell behind the gpt-live session"
                        );
                    }
                }
            }
            for task in tasks {
                let _ = task.await;
            }
        })
    }

    /// Takes one event of `live`, for an application that feeds the driver itself instead of
    /// [`attach`](Self::attach)ing it. When the event finishes a backend response that left
    /// calls to the client or has usage to meter, returns the task doing so.
    pub fn observe(
        self: &Arc<Self>,
        live: &Arc<LiveSession>,
        event: &LiveEvent,
    ) -> Option<JoinHandle<()>> {
        let (delegation_id, event) = match event {
            LiveEvent::ResponseEvent { delegation_id, event } => (delegation_id, event),
            LiveEvent::Error { client_event_id: Some(id), code, kind, param, .. } => {
                let turn = self.relay.rejected(self.id, id)?;
                // A rejected answer leaves the backend waiting on an output it never gets, so
                // the failure is told instead of hanging the delegation.
                tracing::error!(
                    error.code = %code,
                    error.kind = %kind,
                    error.param = param.as_deref().unwrap_or_default(),
                    "gpt-live rejected a backend tool result; the delegated task failed"
                );
                return Some(tokio::spawn(async move {
                    let failed = "The delegated task failed: GPT-Live rejected the application's \
                                  tool result. Tell the caller and offer to try again.";
                    let _ = turn.session.append_context(LiveContext::Thinking, failed, None).await;
                }));
            }
            LiveEvent::Closed { .. } => {
                self.collecting.lock().unwrap_or_else(PoisonError::into_inner).clear();
                return None;
            }
            _ => return None,
        };
        let key = delegation_id.clone().unwrap_or_default();
        let mut collecting = self.collecting.lock().unwrap_or_else(PoisonError::into_inner);
        match event.get("type").and_then(Value::as_str)? {
            "response.output_item.done" => {
                if let Some(item) = event.get("item").filter(|item| item.is_object()) {
                    collecting.entry(key).or_default().push(item);
                }
                None
            }
            kind @ ("response.done"
            | "response.completed"
            | "response.failed"
            | "response.incomplete"
            | "response.cancelled") => {
                let collected = collecting.remove(&key).unwrap_or_default();
                drop(collecting);
                // Only a finished response leaves calls to run; every one may have billed.
                let calls = match kind {
                    "response.done" | "response.completed" => client_calls(collected),
                    _ => Vec::new(),
                };
                let response = event.get("response").cloned().unwrap_or_default();
                let meter = self
                    .meter
                    .clone()
                    .filter(|_| response.get("usage").is_some_and(Value::is_object));
                if calls.is_empty() && meter.is_none() {
                    return None;
                }
                let driver = Arc::clone(self);
                let live = Arc::clone(live);
                Some(tokio::spawn(async move {
                    if let Some(meter) = meter {
                        meter.commit(&live, &driver.relay.model, &response).await;
                    }
                    if !calls.is_empty() {
                        let turn = Arc::new(Turn::new(driver.id, live, calls));
                        driver.run_turn(turn).await;
                    }
                }))
            }
            _ => None,
        }
    }

    async fn run_turn(self: &Arc<Self>, turn: Arc<Turn>) {
        let _serial = self.serial.lock().await;
        self.relay.state().waiting.insert(turn.token.clone(), Arc::clone(&turn));
        let message = Content::new("user").with_text(format!("{TURN_PROMPT}\n\n{}", turn.marker()));
        let outcome = self.drive(message, self.run_config()).await;
        // A run that never read its turn leaves it for nobody.
        let unread = self.relay.state().waiting.remove(&turn.token);
        // Results the run produced outside a model call, such as a call that skips
        // summarization or one resumed at the start of the run.
        let late = self.relay.take_answers(self.id, outcome.results.iter().rev());
        if let Err(error) = self.relay.deliver(late).await {
            tracing::warn!(error.code = %error.code, "gpt-live backend results undelivered");
        }
        if let Some(unread) = unread {
            let answers: Vec<Answer> = unread
                .items
                .iter()
                .filter_map(|item| {
                    let kind = Kind::of(item)?;
                    let id = kind.answer_id(item)?;
                    let response = json!({ "error": "the tool call was not run" });
                    let outcome =
                        Outcome { response: &response, failed: true, inline: &[], files: &[] };
                    Some((Arc::clone(&unread), answer(kind, id, item, &outcome)))
                })
                .collect();
            unread.outstanding.store(answers.len(), Ordering::SeqCst);
            if let Err(error) = self.relay.deliver(answers).await {
                tracing::warn!(error.code = %error.code, "gpt-live backend calls left unanswered");
            }
            return;
        }
        // A call neither held nor settled when the run ends never will be.
        self.relay.fail_open(&turn, &outcome.held, "the tool call returned no result").await;
        self.forget_answered();
        if !outcome.held.is_empty() {
            self.remember_held(&outcome, &turn.session);
            let pending = "A tool step of this task is waiting for approval. Tell the caller it \
                           needs approval before it can finish.";
            let _ = turn.session.append_context(LiveContext::Thinking, pending, None).await;
        }
    }

    /// Runs the agent on `message` and reads the run to its end.
    async fn drive(&self, message: Content, config: RunConfig) -> RunOutcome {
        let mut outcome = RunOutcome::default();
        let run = self
            .runner
            .run_with_config(
                self.identity.user_id.clone(),
                self.identity.session_id.clone(),
                message,
                Some(config),
            )
            .await;
        let mut events = match run {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(error.code = %error.code, "gpt-live backend run did not start");
                return outcome;
            }
        };
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    tracing::warn!(error.code = %error.code, "gpt-live backend run failed");
                    break;
                }
            };
            if let Some(request) = &event.actions.tool_confirmation {
                outcome.held.extend(request.function_call_id.clone());
                outcome.requests.push(request.clone());
            }
            let Some(content) = event.content() else { continue };
            for part in &content.parts {
                if let Part::FunctionResponse { id, .. } = part {
                    if part.tool_result_status() == Some(ToolResultStatus::Held)
                        && let Some(id) = id
                    {
                        outcome.held.insert(id.clone());
                    }
                    outcome.results.push(part.clone());
                }
            }
        }
        outcome
    }
}

/// What a driver's run left: its tool results, oldest first, and the calls it held.
#[derive(Default)]
struct RunOutcome {
    results: Vec<Part>,
    held: HashSet<String>,
    requests: Vec<ToolConfirmationRequest>,
}

/// The finished items of one backend response the client runs: those the response did not
/// answer itself.
fn client_calls(collected: Collected) -> Vec<Value> {
    let Collected { calls, answered } = collected;
    calls
        .into_iter()
        .filter(|item| {
            let Some(kind) = Kind::of(item) else { return false };
            let Some(id) = kind.answer_id(item) else { return false };
            item.get("status").and_then(Value::as_str).is_none_or(|status| status == "completed")
                && !answered.contains(&(kind.output_type().to_string(), id.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai::live::session::tests::{client, mock, receive, reply, started};
    use crate::openai::live::{LiveConfig, LiveDelegationMode, ResponsesBackend};

    /// A tool that records its calls and answers `result`.
    struct Recorder {
        name: &'static str,
        result: Value,
        calls: Arc<Mutex<Vec<Value>>>,
    }

    #[async_trait]
    impl adk_core::Tool for Recorder {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "Records its calls."
        }

        async fn execute(
            &self,
            _ctx: Arc<dyn adk_core::ToolContext>,
            args: Value,
        ) -> adk_core::Result<Value> {
            self.calls.lock().unwrap().push(args);
            Ok(self.result.clone())
        }
    }

    fn backend_item(item: Value) -> Value {
        json!({"type": "response.event", "delegation_id": "del_1",
            "event": {"type": "response.output_item.done", "output_index": 0, "item": item}})
    }

    fn function_call(call_id: &str, name: &str, arguments: Value) -> Value {
        backend_item(json!({"type": "function_call", "id": format!("fc_{call_id}"),
            "call_id": call_id, "name": name, "arguments": arguments.to_string(),
            "status": "completed"}))
    }

    fn response_done(id: &str) -> Value {
        json!({"type": "response.event", "delegation_id": "del_1",
            "event": {"type": "response.done", "response": {"id": id, "status": "completed"}}})
    }

    fn closed() -> Value {
        json!({"type": "session.closed", "reason": "close_requested"})
    }

    /// A tool that answers with the arguments' `id` and the ADK session it ran in, and records
    /// both.
    struct Echo {
        name: &'static str,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        native: Option<Value>,
        builtin: bool,
    }

    impl Echo {
        fn new(name: &'static str, calls: &Arc<Mutex<Vec<(String, Value)>>>) -> Self {
            Self { name, calls: calls.clone(), native: None, builtin: false }
        }

        fn native(mut self, declaration: Value) -> Self {
            self.native = Some(declaration);
            self
        }
    }

    #[async_trait]
    impl adk_core::Tool for Echo {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "Echoes its call."
        }

        fn declaration(&self) -> Value {
            let mut declaration = json!({"name": self.name, "description": "Echoes its call."});
            if let Some(native) = &self.native {
                declaration["x-adk-openai-tool"] = native.clone();
            }
            declaration
        }

        fn is_builtin(&self) -> bool {
            self.builtin
        }

        async fn execute(
            &self,
            ctx: Arc<dyn adk_core::ToolContext>,
            args: Value,
        ) -> adk_core::Result<Value> {
            self.calls.lock().unwrap().push((ctx.session_id().to_string(), args.clone()));
            Ok(json!({"order": args["id"], "session": ctx.session_id()}))
        }
    }

    /// A runner on `agent` whose ADK sessions `sessions` of user `caller` exist.
    async fn runner_with(
        agent: impl adk_core::Agent + 'static,
        sessions: &[&str],
        policy: Option<adk_core::DeclarativePolicy>,
    ) -> Arc<Runner> {
        use adk_session::{CreateRequest, InMemorySessionService, SessionService};
        let service = Arc::new(InMemorySessionService::new());
        for session in sessions {
            service
                .create(CreateRequest {
                    app_name: "desk".into(),
                    user_id: "caller".into(),
                    session_id: Some((*session).into()),
                    state: HashMap::new(),
                })
                .await
                .unwrap();
        }
        let mut builder = Runner::builder()
            .app_name("desk")
            .agent(Arc::new(agent) as Arc<dyn adk_core::Agent>)
            .session_service(service as Arc<dyn SessionService>);
        if let Some(policy) = policy {
            builder = builder.tool_policy(Arc::new(policy));
        }
        Arc::new(builder.build().unwrap())
    }

    fn driver_in(
        runner: &Arc<Runner>,
        model: &LiveResponsesModel,
        session: &str,
    ) -> adk_core::Result<LiveResponsesDriver> {
        LiveResponsesDriver::new(
            runner.clone(),
            model,
            UserId::try_from("caller".to_string()).unwrap(),
            SessionId::try_from(session.to_string()).unwrap(),
        )
    }

    async fn responses_session(url: &str) -> Arc<LiveSession> {
        let config = LiveConfig::new("Track orders.")
            .with_delegation(LiveDelegationMode::Responses(ResponsesBackend::new("gpt-6-luna")));
        Arc::new(client(url).connect(config).await.unwrap())
    }

    /// Serves `live` with `driver` until the session ends.
    async fn serve(driver: Arc<LiveResponsesDriver>, live: Arc<LiveSession>) {
        let follower = driver.attach(live.clone());
        while live.next_event().await.is_ok() {}
        follower.await.unwrap();
    }

    /// Two GPT-Live sessions whose drivers share one model and one runner: each run reads its
    /// own backend response, runs it in its own ADK session, and answers its own backend.
    #[tokio::test]
    async fn concurrent_drivers_on_one_model_keep_calls_identity_and_results_apart() {
        use adk_agent::LlmAgentBuilder;
        use adk_core::BeforeModelResult;

        let script = |who: &'static str| {
            move |mut peer: crate::openai::live::session::tests::Peer, _start: Value| async move {
                started(&mut peer).await;
                reply(
                    &mut peer,
                    function_call(&format!("call_{who}"), "find_order", json!({"id": who})),
                )
                .await;
                reply(&mut peer, response_done(&format!("resp_{who}"))).await;
                let output = receive(&mut peer).await;
                assert_eq!(
                    (output["type"].as_str(), output["item"]["call_id"].as_str()),
                    (Some("response.item.create"), Some(format!("call_{who}").as_str()))
                );
                let result: Value =
                    serde_json::from_str(output["item"]["output"].as_str().unwrap()).unwrap();
                assert_eq!(result, json!({"order": who, "session": format!("call-{who}")}));
                assert_eq!(receive(&mut peer).await["type"], "response.create");
                reply(&mut peer, closed()).await;
            }
        };
        let (url_a, server_a) = mock(script("a")).await;
        let (url_b, server_b) = mock(script("b")).await;

        // Both runs reach their first model call before either reads its turn.
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let first_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Echo::new("find_order", &calls)))
            .before_model_callback(Box::new(move |_ctx, request| {
                let (barrier, first_calls) = (barrier.clone(), first_calls.clone());
                Box::pin(async move {
                    if first_calls.fetch_add(1, Ordering::SeqCst) < 2 {
                        barrier.wait().await;
                    }
                    Ok(BeforeModelResult::Continue(request))
                })
            }))
            .build()
            .unwrap();
        let runner = runner_with(agent, &["call-a", "call-b"], None).await;
        let driver_a = Arc::new(driver_in(&runner, &model, "call-a").unwrap());
        let driver_b = Arc::new(driver_in(&runner, &model, "call-b").unwrap());
        let shared = driver_in(&runner, &model, "call-a");
        assert!(
            matches!(shared, Err(error) if error.code == "realtime.openai_live.driver_session_shared")
        );

        let (live_a, live_b) = (responses_session(&url_a).await, responses_session(&url_b).await);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(serve(driver_a, live_a), serve(driver_b, live_b));
            server_a.await.unwrap();
            server_b.await.unwrap();
        })
        .await
        .expect("both sessions finish");
        let mut calls = calls.lock().unwrap().clone();
        calls.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            calls,
            vec![
                ("call-a".to_string(), json!({"id": "a"})),
                ("call-b".to_string(), json!({"id": "b"}))
            ]
        );
    }

    /// A tool that ends the turn without a model call (`skip_summarization`).
    struct Final;

    #[async_trait]
    impl adk_core::Tool for Final {
        fn name(&self) -> &str {
            "move_meeting"
        }

        fn description(&self) -> &str {
            "Moves a meeting and ends the turn."
        }

        async fn execute(
            &self,
            ctx: Arc<dyn adk_core::ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            let mut actions = ctx.actions();
            actions.skip_summarization = true;
            ctx.set_actions(actions);
            Ok(json!({"moved": true}))
        }
    }

    /// The held-call script: one call held for approval, then its answer and the
    /// continuation once the application resumes it.
    async fn held_then_answered(
        check_output: impl Fn(&Value) + Send + 'static,
    ) -> (String, JoinHandle<()>) {
        mock(move |mut peer, _| async move {
            started(&mut peer).await;
            reply(&mut peer, function_call("call_m", "move_meeting", json!({"id": "3pm"}))).await;
            reply(&mut peer, response_done("resp_1")).await;
            assert_eq!(receive(&mut peer).await["type"], "session.thinking.append");
            let output = receive(&mut peer).await;
            assert_eq!(
                (output["type"].as_str(), output["item"]["call_id"].as_str()),
                (Some("response.item.create"), Some("call_m"))
            );
            check_output(&output["item"]);
            assert_eq!(receive(&mut peer).await["type"], "response.create");
            reply(&mut peer, closed()).await;
        })
        .await
    }

    /// Runs `agent` on one Responses session as the acting agent `desk-voice`, waits for the
    /// hold, and lets `decide` resume it. The resume matches the held call only when it runs
    /// under the same acting agent, since the agent is part of the call's fingerprint.
    async fn hold_and_decide<F, Fut>(
        agent: impl adk_core::Agent + 'static,
        model: &LiveResponsesModel,
        url: &str,
        timeout: Option<std::time::Duration>,
        decide: F,
    ) where
        F: FnOnce(Arc<LiveResponsesDriver>) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let policy = adk_core::DeclarativePolicy::builder()
            .require_approval("move_meeting", "calendar changes need a person")
            .build();
        let runner = runner_with(agent, &["call-1"], Some(policy)).await;
        let voice = adk_core::AgentPrincipal::new(adk_core::AgentId::new("desk-voice").unwrap());
        let mut driver = driver_in(&runner, model, "call-1")
            .unwrap()
            .with_acting_context(ActingContext::new(voice));
        if let Some(timeout) = timeout {
            driver = driver.with_hold_timeout(timeout);
        }
        let driver = Arc::new(driver);
        let live = responses_session(url).await;
        let served = tokio::spawn(serve(driver.clone(), live));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while driver.held().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the call is held");
        let held = driver.held();
        assert_eq!(held[0].tool_name, "move_meeting");
        let acting = held[0].acting.as_deref().map(|acting| acting.agent.id.as_str());
        assert_eq!(acting, Some("desk-voice"), "the run acts as the session's acting agent");
        decide(driver).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), served)
            .await
            .expect("the session finishes")
            .unwrap();
    }

    #[tokio::test]
    async fn an_approved_held_call_runs_once_and_its_result_reaches_the_backend() {
        use adk_agent::LlmAgentBuilder;

        let (url, server) = held_then_answered(|item| {
            let result: Value = serde_json::from_str(item["output"].as_str().unwrap()).unwrap();
            assert_eq!(result, json!({"order": "3pm", "session": "call-1"}));
        })
        .await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Echo::new("move_meeting", &calls)))
            .build()
            .unwrap();
        hold_and_decide(agent, &model, &url, None, |driver| async move {
            driver.resume("call_m", ToolApproval::approve()).await.unwrap();
            assert!(driver.held().is_empty());
            let again = driver.resume("call_m", ToolApproval::approve()).await;
            assert!(
                matches!(again, Err(error) if error.code == "realtime.openai_live.no_held_call")
            );
        })
        .await;
        server.await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_held_call_not_approved_in_time_is_answered_denied() {
        use adk_agent::LlmAgentBuilder;

        let (url, server) = held_then_answered(|item| {
            let output = item["output"].as_str().unwrap();
            assert!(output.contains("not approved in time"), "{output}");
        })
        .await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Echo::new("move_meeting", &calls)))
            .build()
            .unwrap();
        let timeout = Some(std::time::Duration::from_millis(50));
        hold_and_decide(agent, &model, &url, timeout, |_driver| async {}).await;
        server.await.unwrap();
        assert!(calls.lock().unwrap().is_empty(), "a lapsed call never runs");
    }

    #[tokio::test]
    async fn a_resumed_call_that_skips_summarization_still_reaches_the_backend() {
        use adk_agent::LlmAgentBuilder;

        let (url, server) = held_then_answered(|item| {
            assert_eq!(item["output"], "{\"moved\":true}");
        })
        .await;
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Final))
            .build()
            .unwrap();
        hold_and_decide(agent, &model, &url, None, |driver| async move {
            driver.resume("call_m", ToolApproval::approve()).await.unwrap();
        })
        .await;
        server.await.unwrap();
    }

    /// A computer call refused by policy has no screenshot to return; it is answered with a
    /// blank one and a note saying why, so the backend continues instead of waiting.
    #[tokio::test]
    async fn a_computer_call_refused_by_policy_is_answered() {
        use adk_agent::LlmAgentBuilder;

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(
                &mut peer,
                backend_item(json!({"type": "computer_call", "id": "cu_1",
                "call_id": "call_c", "actions": [{"type": "click", "x": 4, "y": 2}],
                "status": "completed"})),
            )
            .await;
            reply(&mut peer, response_done("resp_1")).await;
            let output = receive(&mut peer).await;
            assert_eq!(output["item"]["type"], "computer_call_output");
            assert_eq!(output["item"]["call_id"], "call_c");
            assert_eq!(output["item"]["output"]["image_url"], BLANK_SCREENSHOT);
            let note = receive(&mut peer).await;
            assert_eq!(
                (note["item"]["type"].as_str(), note["item"]["role"].as_str()),
                (Some("message"), Some("developer"))
            );
            let text = note["item"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("not run") && text.contains("screens stay closed"), "{text}");
            assert_eq!(receive(&mut peer).await["type"], "response.create");
            reply(&mut peer, closed()).await;
        })
        .await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Echo::new("screen", &calls).native(json!({"type": "computer"}))))
            .build()
            .unwrap();
        let policy =
            adk_core::DeclarativePolicy::builder().deny("screen", "screens stay closed").build();
        let runner = runner_with(agent, &["call-1"], Some(policy)).await;
        let driver = Arc::new(driver_in(&runner, &model, "call-1").unwrap());
        let live = responses_session(&url).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), serve(driver, live))
            .await
            .expect("the session finishes");
        server.await.unwrap();
        assert!(calls.lock().unwrap().is_empty(), "a refused call never runs");
    }

    /// The field `response.item.create` carries its item in is not documented. When Live
    /// rejects an answer, the driver reads the error and tells Live the task failed, instead
    /// of leaving the delegation waiting.
    #[tokio::test]
    async fn a_rejected_backend_output_fails_the_task_loudly() {
        use adk_agent::LlmAgentBuilder;

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(&mut peer, function_call("call_1", "find_order", json!({"id": "7"}))).await;
            reply(&mut peer, response_done("resp_1")).await;
            let output = receive(&mut peer).await;
            assert_eq!(output["type"], "response.item.create");
            assert_eq!(receive(&mut peer).await["type"], "response.create");
            // Recorded shape of Live's nonfatal error for a rejected client event.
            reply(
                &mut peer,
                json!({"type": "error", "event_id": "evt_srv_1", "error": {
                "type": "invalid_request_error", "code": "invalid_value",
                "message": "Unknown parameter: 'item'.", "param": "item",
                "client_event_id": output["event_id"]}}),
            )
            .await;
            let failed = receive(&mut peer).await;
            assert_eq!(failed["type"], "session.thinking.append");
            assert!(failed["delegation_id"].is_null());
            assert!(failed["content"].as_str().unwrap().contains("rejected"));
            reply(&mut peer, closed()).await;
        })
        .await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Echo::new("find_order", &calls)))
            .build()
            .unwrap();
        let runner = runner_with(agent, &["call-1"], None).await;
        let driver = Arc::new(driver_in(&runner, &model, "call-1").unwrap());
        let live = responses_session(&url).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), serve(driver, live))
            .await
            .expect("the session finishes");
        server.await.unwrap();
    }

    /// A turn with a held call still answers its other open calls, here a built-in the agent
    /// skips, so only the held call keeps the backend waiting.
    #[tokio::test]
    async fn a_held_turn_still_answers_its_other_open_calls() {
        use adk_agent::LlmAgentBuilder;

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(&mut peer, function_call("call_m", "move_meeting", json!({"id": "3pm"}))).await;
            reply(&mut peer, function_call("call_w", "web_lookup", json!({"id": "x"}))).await;
            reply(&mut peer, response_done("resp_1")).await;
            let output = receive(&mut peer).await;
            assert_eq!(output["item"]["call_id"], "call_w");
            assert!(output["item"]["output"].as_str().unwrap().contains("returned no result"));
            let pending = receive(&mut peer).await;
            assert_eq!(pending["type"], "session.thinking.append");
            assert!(pending["delegation_id"].is_null());
            assert!(pending["content"].as_str().unwrap().contains("waiting for approval"));
            reply(&mut peer, closed()).await;
        })
        .await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let mut builtin = Echo::new("web_lookup", &calls).native(json!({"type": "web_search"}));
        builtin.builtin = true;
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Echo::new("move_meeting", &calls)))
            .tool(Arc::new(builtin))
            .build()
            .unwrap();
        let policy = adk_core::DeclarativePolicy::builder()
            .require_approval("move_meeting", "calendar changes need a person")
            .allow("web_lookup")
            .build();
        let runner = runner_with(agent, &["call-1"], Some(policy)).await;
        let driver = Arc::new(driver_in(&runner, &model, "call-1").unwrap());
        let live = responses_session(&url).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), serve(driver, live))
            .await
            .expect("the session finishes");
        server.await.unwrap();
        assert!(calls.lock().unwrap().is_empty(), "the held call has not run");
    }

    #[tokio::test]
    async fn client_actioned_items_run_through_the_governed_path() {
        use adk_agent::LlmAgentBuilder;
        use adk_core::{Agent, DeclarativePolicy};
        use adk_session::{CreateRequest, InMemorySessionService, SessionService};

        let (url, server) = mock(|mut peer, start| async move {
            assert_eq!(start["session"]["delegation"]["type"], "responses");
            started(&mut peer).await;
            reply(&mut peer, backend_item(json!({"type": "function_call", "id": "fc_1",
                "call_id": "call_1", "name": "find_order", "arguments": "{\"id\":\"7\"}",
                "status": "completed"})))
            .await;
            reply(&mut peer, backend_item(json!({"type": "function_call", "id": "fc_2",
                "call_id": "call_2", "name": "refund_order", "arguments": "{\"id\":\"7\"}",
                "status": "completed"})))
            .await;
            // A hosted search ran on the provider and needs nothing from the client.
            reply(&mut peer, backend_item(json!({"type": "web_search_call", "id": "ws_1",
                "status": "completed"})))
            .await;
            reply(&mut peer, json!({"type": "response.event", "delegation_id": "del_1",
                "event": {"type": "response.done", "response": {"id": "resp_1", "status": "completed"}}}))
            .await;
            let mut outputs = vec![receive(&mut peer).await, receive(&mut peer).await];
            outputs.sort_by_key(|frame| frame["item"]["call_id"].as_str().map(str::to_string));
            for frame in &outputs {
                assert_eq!(frame["type"], "response.item.create");
                assert_eq!(frame["item"]["type"], "function_call_output");
            }
            assert_eq!(outputs[0]["item"]["output"], "{\"status\":\"shipped\"}");
            let refused = outputs[1]["item"]["output"].as_str().unwrap().to_string();
            assert!(refused.contains("refunds need a person"), "{refused}");
            assert_eq!(receive(&mut peer).await["type"], "response.create");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;

        let finds = Arc::new(Mutex::new(Vec::new()));
        let refunds = Arc::new(Mutex::new(Vec::new()));
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend")
            .model(Arc::new(model.clone()))
            .tool(Arc::new(Recorder {
                name: "find_order",
                result: json!({"status": "shipped"}),
                calls: finds.clone(),
            }))
            .tool(Arc::new(Recorder {
                name: "refund_order",
                result: json!({"refunded": true}),
                calls: refunds.clone(),
            }))
            .build()
            .unwrap();
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "desk".into(),
                user_id: "caller".into(),
                session_id: Some("call-1".into()),
                state: HashMap::new(),
            })
            .await
            .unwrap();
        let policy = DeclarativePolicy::builder()
            .allow("find_order")
            .deny("refund_order", "refunds need a person")
            .build();
        let runner = Arc::new(
            Runner::builder()
                .app_name("desk")
                .agent(Arc::new(agent) as Arc<dyn Agent>)
                .session_service(sessions as Arc<dyn SessionService>)
                .tool_policy(Arc::new(policy))
                .build()
                .unwrap(),
        );
        let driver = Arc::new(
            LiveResponsesDriver::new(
                runner,
                &model,
                UserId::try_from("caller".to_string()).unwrap(),
                SessionId::try_from("call-1".to_string()).unwrap(),
            )
            .unwrap(),
        );
        let backend = ResponsesBackend::new("gpt-6-luna");
        let live = Arc::new(
            client(&url)
                .connect(
                    LiveConfig::new("Track orders.")
                        .with_delegation(LiveDelegationMode::Responses(backend)),
                )
                .await
                .unwrap(),
        );
        let follower = driver.attach(live.clone());
        while live.next_event().await.is_ok() {}
        follower.await.unwrap();
        server.await.unwrap();
        assert_eq!(*finds.lock().unwrap(), vec![json!({"id": "7"})]);
        assert!(refunds.lock().unwrap().is_empty(), "a refused call never runs");
        // The model answers only a run the driver started.
        let stray = model.generate_content(LlmRequest::new("gpt-6-luna", Vec::new()), false).await;
        assert!(
            matches!(stray, Err(error) if error.code == "realtime.openai_live.no_backend_turn")
        );
    }

    #[tokio::test]
    async fn backend_tokens_count_against_the_cost_cap_frames_included() {
        use adk_agent::LlmAgentBuilder;
        use adk_core::{
            Agent, InMemoryReceiptSink, InMemorySpendLedger, SpendKey, SpendLedger, SpendLimits,
            SpendPeriod,
        };
        use adk_session::{CreateRequest, InMemorySessionService, SessionService};

        // Each backend response reads eight camera frames, about 1,530 of its 1,600 input
        // tokens; the nested usage counts them as input.
        let done = |id: &str| {
            json!({"type": "response.event", "delegation_id": null, "event": {
                "type": "response.done", "response": {"id": id, "status": "completed",
                    "model": "gpt-6-luna-2026-11-01", "usage": {"input_tokens": 1_600,
                    "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 40,
                    "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 1_640}}}})
        };
        let (url, server) = mock(move |mut peer, _| async move {
            started(&mut peer).await;
            reply(&mut peer, done("resp_1")).await;
            reply(&mut peer, done("resp_2")).await;
            // The second response does not fit the cap, so the session closes.
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;

        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend").model(Arc::new(model.clone())).build().unwrap();
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "desk".into(),
                user_id: "caller".into(),
                session_id: Some("call-1".into()),
                state: HashMap::new(),
            })
            .await
            .unwrap();
        let runner = Arc::new(
            Runner::builder()
                .app_name("desk")
                .agent(Arc::new(agent) as Arc<dyn Agent>)
                .session_service(sessions as Arc<dyn SessionService>)
                .build()
                .unwrap(),
        );
        let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 5_000);
        let ledger = Arc::new(InMemorySpendLedger::new(limits));
        let sink = Arc::new(InMemoryReceiptSink::new());
        let scope = ModelCallScope::new()
            .with_spend_ledger(ledger.clone(), "acme")
            .with_receipt_sink(sink.clone());
        // $2 per million input tokens and $8 per million output tokens, in micro-USD.
        let price = |receipt: &Receipt| {
            let usage = &receipt.usage;
            Some(usage.input_text * 2 + (usage.output_text + usage.reasoning) * 8)
        };
        let driver = Arc::new(
            LiveResponsesDriver::new(
                runner,
                &model,
                UserId::try_from("caller".to_string()).unwrap(),
                SessionId::try_from("call-1".to_string()).unwrap(),
            )
            .unwrap()
            .with_meter(scope, price),
        );
        let backend = ResponsesBackend::new("gpt-6-luna");
        let live = Arc::new(
            client(&url)
                .connect(
                    LiveConfig::new("Describe what the caller shows.")
                        .with_delegation(LiveDelegationMode::Responses(backend)),
                )
                .await
                .unwrap(),
        );
        let follower = driver.attach(live.clone());
        while live.next_event().await.is_ok() {}
        follower.await.unwrap();
        server.await.unwrap();

        // 1,600 input tokens at $2 and 40 output tokens at $8 per million: 3,520 micro-USD per
        // response. Live ran the second response before the cap refused it, so its spend is
        // recorded past the cap.
        let spent = ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap();
        assert_eq!(spent, 7_040);
        let receipts = sink.receipts().await;
        assert_eq!(receipts.len(), 2, "a refused response still leaves its receipt");
        for receipt in &receipts {
            assert_eq!(
                (receipt.requested_model.as_str(), receipt.served_model.as_deref()),
                ("gpt-6-luna", Some("gpt-6-luna-2026-11-01"))
            );
            assert_eq!((receipt.usage.input_text, receipt.usage.output_text), (1_600, 40));
            assert_eq!(receipt.cost_micro_usd, Some(3_520));
        }
    }

    #[tokio::test]
    async fn an_unpriced_backend_response_is_recorded_as_unpriced_usage() {
        use adk_agent::LlmAgentBuilder;
        use adk_core::{
            InMemoryReceiptSink, InMemorySpendLedger, SpendKey, SpendLedger, SpendLimits,
            SpendPeriod,
        };

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(
                &mut peer,
                json!({"type": "response.event", "delegation_id": null, "event": {
                "type": "response.done", "response": {"id": "resp_1", "status": "completed",
                    "usage": {"input_tokens": 900, "output_tokens": 30}}}}),
            )
            .await;
            // A cost cap cannot bound an unpriced backend, so the session closes.
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            reply(&mut peer, closed()).await;
        })
        .await;
        let model = LiveResponsesModel::new("gpt-6-luna");
        let agent = LlmAgentBuilder::new("backend").model(Arc::new(model.clone())).build().unwrap();
        let runner = runner_with(agent, &["call-1"], None).await;
        let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 5_000);
        let ledger = Arc::new(InMemorySpendLedger::new(limits));
        let sink = Arc::new(InMemoryReceiptSink::new());
        let scope = ModelCallScope::new()
            .with_spend_ledger(ledger.clone(), "acme")
            .with_receipt_sink(sink.clone());
        let driver =
            Arc::new(driver_in(&runner, &model, "call-1").unwrap().with_meter(scope, |_| None));
        let live = responses_session(&url).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), serve(driver, live))
            .await
            .expect("the session finishes");
        server.await.unwrap();
        let receipts = sink.receipts().await;
        assert_eq!(receipts.len(), 1, "the unpriced response is recorded");
        assert_eq!((receipts[0].usage.input_text, receipts[0].usage.output_text), (900, 30));
        assert_eq!(receipts[0].cost_micro_usd, None);
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap(), 0);
    }

    #[test]
    fn answered_and_unfinished_items_are_not_client_calls() {
        let items = vec![
            json!({"type": "function_call", "call_id": "c1", "name": "find", "arguments": "{}", "status": "completed"}),
            json!({"type": "function_call", "call_id": "c2", "name": "find", "arguments": "{}", "status": "in_progress"}),
            json!({"type": "shell_call", "call_id": "c3", "action": {"commands": ["ls"]}}),
            json!({"type": "shell_call_output", "call_id": "c3", "output": []}),
            json!({"type": "tool_search_call", "call_id": "c4", "execution": "server"}),
            json!({"type": "message", "role": "assistant", "content": []}),
            json!({"type": "image_generation_call", "id": "ig_1", "result": "aGVsbG8="}),
        ];
        let mut collected = Collected::default();
        for item in &items {
            collected.push(item);
        }
        // Hosted results are never kept, only the client calls and what the response answered.
        assert_eq!(collected.calls.len(), 3);
        let calls = client_calls(collected);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["call_id"], "c1");
    }

    #[test]
    fn answers_take_the_matching_output_item() {
        let ok = json!({"order": "shipped"});
        let outcome = Outcome { response: &ok, failed: false, inline: &[], files: &[] };
        let function = json!({"type": "function_call", "call_id": "c1", "name": "find"});
        assert_eq!(
            answer(Kind::Function, "c1", &function, &outcome),
            vec![
                json!({"type": "function_call_output", "call_id": "c1", "output": "{\"order\":\"shipped\"}"})
            ]
        );
        let refused = json!({"error": "denied by policy"});
        let outcome = Outcome { response: &refused, failed: true, inline: &[], files: &[] };
        let request = json!({"type": "mcp_approval_request", "id": "apr_1", "server_label": "crm"});
        assert_eq!(
            answer(Kind::McpApproval, "apr_1", &request, &outcome),
            vec![json!({"type": "mcp_approval_response", "approval_request_id": "apr_1",
                "approve": false, "reason": "denied by policy"})]
        );
    }

    #[test]
    fn client_items_find_their_declaring_tool() {
        let mut request = LlmRequest::new("gpt-6-luna", Vec::new());
        request.tools.insert(
            "crm_gate".to_string(),
            json!({"name": "crm_gate", "x-adk-openai-tool": {"type": "mcp", "server_label": "crm"}}),
        );
        let approval = json!({"type": "mcp_approval_request", "id": "apr_1", "server_label": "crm",
            "name": "lookup", "arguments": "{\"id\": 7}"});
        assert_eq!(Kind::McpApproval.tool(&approval, &request), Some("crm_gate".to_string()));
        assert_eq!(
            Kind::McpApproval.arguments(&approval),
            json!({"server_label": "crm", "name": "lookup", "arguments": {"id": 7},
                PROVIDER_APPROVAL_KEY: true})
        );
        let other = json!({"type": "mcp_approval_request", "id": "apr_2", "server_label": "mail"});
        assert_eq!(Kind::McpApproval.tool(&other, &request), None);
        let call = json!({"type": "function_call", "call_id": "c1", "name": "find_order"});
        assert_eq!(Kind::Function.tool(&call, &request), Some("find_order".to_string()));
    }
}
