//! Responses delegation: the backend's client-actioned items as governed tool calls.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use adk_core::{
    AdkError, AdkIdentity, AppName, Content, ErrorCategory, ErrorComponent, Llm, LlmRequest,
    LlmResponse, LlmResponseStream, MeteredUsage, ModelCallScope, Part, Receipt, SessionId,
    ToolResultStatus, UsageCall, UsageUnit, UsageVector, UserId, vendor_for_model,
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

/// The answer item for the client call `item`, or `None` when it has none to give, as for a
/// computer call answered without a screenshot.
fn answer(kind: Kind, id: &str, item: &Value, outcome: &Outcome<'_>) -> Option<Value> {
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
            return Some(answer);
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
                    "a gpt-live computer call was answered without a screenshot; it stays unanswered"
                );
                return None;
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
    Some(answer)
}

/// One backend response's calls, waiting for or handed to a governed run.
struct Turn {
    session: Arc<LiveSession>,
    items: Vec<Value>,
    /// Calls handed to the run and not yet answered.
    outstanding: AtomicUsize,
}

#[derive(Default)]
struct RelayState {
    /// The turn the next run reads on its first model call.
    next: Option<Arc<Turn>>,
    /// Calls handed to a run and not yet answered, by answer ID.
    open: HashMap<String, (Kind, Value, Arc<Turn>)>,
}

struct Relay {
    model: String,
    state: Mutex<RelayState>,
}

impl Relay {
    fn state(&self) -> std::sync::MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `answers` to their sessions, and `response.create` for each turn they complete.
    async fn deliver(&self, answers: Vec<(Arc<Turn>, Option<Value>)>) -> adk_core::Result<()> {
        for (turn, answer) in answers {
            if let Some(answer) = answer {
                turn.session.create_response_item(answer).await.map_err(undelivered)?;
            }
            if turn.outstanding.fetch_sub(1, Ordering::SeqCst) == 1 {
                turn.session.force_delegation().await.map_err(undelivered)?;
            }
        }
        Ok(())
    }

    /// Takes the answers `parts` settle for open calls — of `turn` only, when given — keeping
    /// the latest per call; a call held for approval is answered once it is resumed.
    fn take_answers<'a>(
        &self,
        parts: impl Iterator<Item = &'a Part>,
        turn: Option<&Arc<Turn>>,
    ) -> Vec<(Arc<Turn>, Option<Value>)> {
        let mut state = self.state();
        let mut settled: Vec<(String, &Part)> = Vec::new();
        for part in parts {
            if let Part::FunctionResponse { id: Some(id), .. } = part
                && let Some((_, _, owner)) = state.open.get(id)
                && turn.is_none_or(|turn| Arc::ptr_eq(owner, turn))
                && part.tool_result_status() != Some(ToolResultStatus::Held)
            {
                settled.retain(|(seen, _)| seen != id);
                settled.push((id.clone(), part));
            }
        }
        settled
            .into_iter()
            .filter_map(|(id, part)| {
                let Part::FunctionResponse { function_response, .. } = part else { return None };
                let (kind, item, turn) = state.open.remove(&id)?;
                let outcome = Outcome {
                    response: &function_response.response,
                    failed: part.tool_result_status().is_some_and(ToolResultStatus::is_error),
                    inline: &function_response.inline_data,
                    files: &function_response.file_data,
                };
                Some((turn, answer(kind, &id, &item, &outcome)))
            })
            .collect()
    }

    /// Answers every call of `turn` still open as not run.
    async fn fail_open(&self, turn: &Arc<Turn>, reason: &str) {
        let answers: Vec<_> = {
            let mut state = self.state();
            let ids: Vec<String> = state
                .open
                .iter()
                .filter(|(_, (_, _, owner))| Arc::ptr_eq(owner, turn))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| {
                    let (kind, item, turn) = state.open.remove(&id)?;
                    let response = json!({ "error": reason });
                    let outcome =
                        Outcome { response: &response, failed: true, inline: &[], files: &[] };
                    Some((turn, answer(kind, &id, &item, &outcome)))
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
        let answers =
            relay.take_answers(request.contents.iter().flat_map(|content| &content.parts), None);
        if !answers.is_empty() {
            let sent = answers.len();
            relay.deliver(answers).await?;
            let note = format!("Sent {sent} tool result(s) to the GPT-Live backend.");
            return Ok(model_turn(vec![Part::text_part(note)], &relay.model));
        }

        let Some(turn) = relay.state().next.take() else {
            return Err(AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::InvalidInput,
                "realtime.openai_live.no_backend_turn",
                "no GPT-Live backend call is waiting; run this model only through a LiveResponsesDriver",
            ));
        };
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
                        state.open.insert(id, (kind, item.clone(), Arc::clone(&turn)));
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
/// response is done, runs those calls as one [`Runner`] run on the runner's root agent and
/// configured principal, an `LlmAgent` on the [`LiveResponsesModel`]. A call the response also
/// answered ran on the provider and is left alone. Runs go one at a time, in the order the
/// backend finished its responses.
///
/// | During a run | The driver |
/// |--------------|------------|
/// | A call is authorized and runs, or is refused | Its result or refusal goes back as the matching output item; when the response's last call is answered, `response.create` lets the backend continue |
/// | A call is held for approval | Tells Live through `session.thinking.append` that the task waits for approval; the result goes to the backend when the held call is resumed |
/// | The run fails before answering | Answers the open calls as not run, so the backend is never left waiting |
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
    /// Items of each backend response in progress, by delegation.
    collecting: Mutex<HashMap<String, Vec<Value>>>,
    serial: tokio::sync::Mutex<()>,
    meter: Option<Arc<BackendMeter>>,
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
    /// When the scope refuses it, the receipt is still stored and the session asked to close,
    /// so no further backend call is made.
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
        let mut call = UsageCall::new(vendor_for_model(model), model).with_units(units.clone());
        if let Some(cost) = cost {
            call = call.with_max_cost_micro_usd(cost);
        }
        match self.scope.begin_usage(&call).await {
            Ok(hold) => {
                let mut metered = MeteredUsage::new(units).with_receipt(receipt);
                if let Some(cost) = cost {
                    metered = metered.with_cost_micro_usd(cost);
                }
                hold.commit(metered).await;
            }
            Err(error) => {
                tracing::warn!(
                    session.id = %live.id(),
                    error.code = %error.code,
                    "gpt-live backend spend refused; closing the session"
                );
                self.scope.record_receipt(receipt).await;
                let _ = live.request_close().await;
            }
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

impl LiveResponsesDriver {
    /// A driver that runs backend calls on `runner`, whose agent runs on `model`, in the ADK
    /// session `session_id` of `user_id`.
    ///
    /// # Errors
    ///
    /// The identity error when the runner's app name is not a valid [`AppName`].
    pub fn new(
        runner: Arc<Runner>,
        model: &LiveResponsesModel,
        user_id: UserId,
        session_id: SessionId,
    ) -> adk_core::Result<Self> {
        let app_name = AppName::try_from(runner.app_name().to_string())?;
        Ok(Self {
            identity: AdkIdentity::new(app_name, user_id, session_id),
            runner,
            relay: Arc::clone(&model.relay),
            collecting: Mutex::new(HashMap::new()),
            serial: tokio::sync::Mutex::new(()),
            meter: None,
        })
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
                    Ok(LiveEvent::Closed { .. }) | Err(RecvError::Closed) => break,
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
        let LiveEvent::ResponseEvent { delegation_id, event } = event else { return None };
        let key = delegation_id.clone().unwrap_or_default();
        let mut collecting = self.collecting.lock().unwrap_or_else(PoisonError::into_inner);
        match event.get("type").and_then(Value::as_str)? {
            "response.output_item.done" => {
                if let Some(item) = event.get("item").filter(|item| item.is_object()) {
                    collecting.entry(key).or_default().push(item.clone());
                }
                None
            }
            kind @ ("response.done"
            | "response.completed"
            | "response.failed"
            | "response.incomplete"
            | "response.cancelled") => {
                let items = collecting.remove(&key).unwrap_or_default();
                drop(collecting);
                // Only a finished response leaves calls to run; every one may have billed.
                let calls = match kind {
                    "response.done" | "response.completed" => client_calls(items),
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
                        let outstanding = AtomicUsize::new(0);
                        let turn = Arc::new(Turn { session: live, items: calls, outstanding });
                        driver.run_turn(turn).await;
                    }
                }))
            }
            _ => None,
        }
    }

    async fn run_turn(&self, turn: Arc<Turn>) {
        let _serial = self.serial.lock().await;
        self.relay.state().next = Some(Arc::clone(&turn));
        let message = Content::new("user").with_text(TURN_PROMPT);
        let run = self
            .runner
            .run(self.identity.user_id.clone(), self.identity.session_id.clone(), message)
            .await;
        let mut held = false;
        // The run's tool results, for calls the agent did not take back to the model, as when
        // a tool skips summarization.
        let mut results: Vec<Part> = Vec::new();
        match run {
            Ok(mut events) => {
                while let Some(event) = events.next().await {
                    match event {
                        Ok(event) => {
                            held |= event.actions.tool_confirmation.is_some();
                            if let Some(content) = event.content() {
                                results.extend(
                                    content
                                        .parts
                                        .iter()
                                        .filter(|part| {
                                            matches!(part, Part::FunctionResponse { .. })
                                        })
                                        .cloned(),
                                );
                            }
                        }
                        Err(error) => {
                            tracing::warn!(error.code = %error.code, "gpt-live backend run failed");
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(error.code = %error.code, "gpt-live backend run did not start");
            }
        }
        // A run that never read its turn leaves it for nobody.
        let unread = {
            let mut state = self.relay.state();
            match &state.next {
                Some(next) if Arc::ptr_eq(next, &turn) => state.next.take(),
                _ => None,
            }
        };
        if let Some(unread) = unread {
            let answers: Vec<_> = unread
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
        let late = self.relay.take_answers(results.iter(), Some(&turn));
        if let Err(error) = self.relay.deliver(late).await {
            tracing::warn!(error.code = %error.code, "gpt-live backend results undelivered");
        }
        if held {
            let pending = "A tool step of this task is waiting for approval. Tell the caller it \
                           needs approval before it can finish.";
            let _ = turn.session.append_context(LiveContext::Thinking, pending, None).await;
        } else {
            // A run that ended without settling a call never will.
            self.relay.fail_open(&turn, "the tool call returned no result").await;
        }
    }
}

/// The finished items of one backend response the client runs: those the response did not
/// answer itself.
fn client_calls(items: Vec<Value>) -> Vec<Value> {
    let answered: HashSet<(String, String)> = items
        .iter()
        .filter_map(|item| {
            Some((
                item.get("type")?.as_str()?.to_string(),
                item.get("call_id")?.as_str()?.to_string(),
            ))
        })
        .collect();
    items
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

        // 1,600 input tokens at $2 and 40 output tokens at $8 per million: 3,520 micro-USD.
        let spent = ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap();
        assert_eq!(spent, 3_520);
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

    #[test]
    fn answered_and_unfinished_items_are_not_client_calls() {
        let items = vec![
            json!({"type": "function_call", "call_id": "c1", "name": "find", "arguments": "{}", "status": "completed"}),
            json!({"type": "function_call", "call_id": "c2", "name": "find", "arguments": "{}", "status": "in_progress"}),
            json!({"type": "shell_call", "call_id": "c3", "action": {"commands": ["ls"]}}),
            json!({"type": "shell_call_output", "call_id": "c3", "output": []}),
            json!({"type": "tool_search_call", "call_id": "c4", "execution": "server"}),
            json!({"type": "message", "role": "assistant", "content": []}),
        ];
        let calls = client_calls(items);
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
            Some(
                json!({"type": "function_call_output", "call_id": "c1", "output": "{\"order\":\"shipped\"}"})
            )
        );
        let refused = json!({"error": "denied by policy"});
        let outcome = Outcome { response: &refused, failed: true, inline: &[], files: &[] };
        let request = json!({"type": "mcp_approval_request", "id": "apr_1", "server_label": "crm"});
        assert_eq!(
            answer(Kind::McpApproval, "apr_1", &request, &outcome),
            Some(json!({"type": "mcp_approval_response", "approval_request_id": "apr_1",
                "approve": false, "reason": "denied by policy"}))
        );
        let computer = json!({"type": "computer_call", "call_id": "c9", "actions": []});
        assert_eq!(answer(Kind::Computer, "c9", &computer, &outcome), None);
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
