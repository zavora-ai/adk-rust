//! Calls a Responses output item asks the client to run (OA-D15, spec 3.8 §7.6 step 5).
//!
//! The model asks the application to run a shell command, apply a patch, act on a computer,
//! call a custom tool, search its own tools, or approve a call to a remote MCP server. Each
//! such item becomes a [`Part::FunctionCall`] to the declared tool that runs it, after the item
//! itself, so the agent runs it through the governed tool path as any other call:
//!
//! | Item | Declared tool (`x-adk-openai-tool`) | Call arguments | Answer |
//! |------|-------------------------------------|----------------|--------|
//! | `shell_call` | `{"type": "shell"}` | the item's `action` | `shell_call_output` |
//! | `apply_patch_call` | `{"type": "apply_patch"}` | the item's `operation` | `apply_patch_call_output` |
//! | `computer_call` | `{"type": "computer"}` (or `computer_use_preview`) | `actions`, and `pending_safety_checks` when there are any | `computer_call_output` |
//! | `custom_tool_call` | `{"type": "custom", "name": name}` | `{"input": input}` | `custom_tool_call_output` |
//! | `tool_search_call` with `execution: "client"` | `{"type": "tool_search", "execution": "client"}` | the item's `arguments` | `tool_search_output` |
//! | `mcp_approval_request` | `{"type": "mcp", "server_label": label}` | `server_label`, `name`, `arguments` and [`PROVIDER_APPROVAL_KEY`] | `mcp_approval_response` |
//!
//! A call whose answer the same response carries ran on the provider, and a call without a
//! declared tool is left as the item alone. In a request's history the function call is left
//! out, since the item replays in its place, and the function response becomes the item's
//! answer ([`Replay`]).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use adk_core::{AdkError, Content, LlmRequest, LlmResponse, OpaqueItem, Part, ToolResultStatus};
use serde_json::{Value, json};

use crate::attachment;

/// The argument that marks a call as a provider's request to approve a call it runs itself.
///
/// `adk-agent` reads the same key: the agent authorizes the call to the built-in tool and,
/// once it is authorized, answers `{"approve": true}` without running the tool.
pub(super) const PROVIDER_APPROVAL_KEY: &str = "x-adk-provider-approval";

/// The kinds of output item the client runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Shell,
    ApplyPatch,
    Computer,
    Custom,
    ToolSearch,
    McpApproval,
}

impl Kind {
    fn of(item: &Value) -> Option<Self> {
        match item.get("type")?.as_str()? {
            "shell_call" => Some(Self::Shell),
            "apply_patch_call" => Some(Self::ApplyPatch),
            "computer_call" => Some(Self::Computer),
            "custom_tool_call" => Some(Self::Custom),
            // A hosted search runs on the provider and returns its own output.
            "tool_search_call"
                if item.get("execution").and_then(Value::as_str) == Some("client") =>
            {
                Some(Self::ToolSearch)
            }
            "mcp_approval_request" => Some(Self::McpApproval),
            _ => None,
        }
    }

    fn output_type(self) -> &'static str {
        match self {
            Self::Shell => "shell_call_output",
            Self::ApplyPatch => "apply_patch_call_output",
            Self::Computer => "computer_call_output",
            Self::Custom => "custom_tool_call_output",
            Self::ToolSearch => "tool_search_output",
            Self::McpApproval => "mcp_approval_response",
        }
    }

    /// The ID the item's answer refers to it by: an approval request's `id`, otherwise its
    /// `call_id`.
    fn answer_id(self, item: &Value) -> Option<&str> {
        let key = if self == Self::McpApproval { "id" } else { "call_id" };
        item.get(key)?.as_str().filter(|id| !id.is_empty())
    }

    /// Whether the native declaration `native` of the tool `name` runs `item`.
    fn declared_by(self, native: &Value, name: &str, item: &Value) -> bool {
        let declared = native.get("type").and_then(Value::as_str);
        match self {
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
            Self::Shell => object("action"),
            Self::ApplyPatch => object("operation"),
            Self::Computer => {
                // A GA call carries a batch of `actions`; a preview call one `action`.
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
                // The API sends the arguments as a JSON string; a policy reads them as JSON.
                "arguments": object("arguments"),
                PROVIDER_APPROVAL_KEY: true,
            }),
        }
    }
}

/// The provider item a part carries: an item the SDK read, or an opaque one.
fn native_item(part: &Part) -> Option<Value> {
    if let Some(item) = OpaqueItem::from_part(part) {
        return Some(item.payload);
    }
    match part {
        Part::ServerToolCall { server_tool_call: item }
        | Part::ServerToolResponse { server_tool_response: item }
            if item.get("type").is_some() =>
        {
            Some(item.clone())
        }
        _ => None,
    }
}

/// The request's tools with a native OpenAI declaration: the tool's name and the declaration.
pub(super) struct ClientTools(Vec<(String, Value)>);

impl ClientTools {
    pub(super) fn of(request: &LlmRequest) -> Self {
        Self(
            request
                .tools
                .iter()
                .filter_map(|(name, declaration)| {
                    Some((name.clone(), declaration.get("x-adk-openai-tool")?.clone()))
                })
                .collect(),
        )
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds a `Part::FunctionCall` after each item of `response` the client runs: with the
    /// item's answer ID, the arguments the module table lists, and the name of the declared
    /// tool that runs it. A call the response also answers ran on the provider; a call not
    /// yet `completed`, or without a declared tool, gets none.
    pub(super) fn expose(&self, response: &mut LlmResponse) {
        if self.0.is_empty() || response.partial {
            return;
        }
        let Some(content) = response.content.as_mut() else { return };
        let items: Vec<Option<Value>> = content.parts.iter().map(native_item).collect();
        let answered: HashSet<(&str, &str)> = items
            .iter()
            .flatten()
            .filter_map(|item| Some((item.get("type")?.as_str()?, item.get("call_id")?.as_str()?)))
            .collect();
        let calls: Vec<Option<Part>> = items
            .iter()
            .map(|item| {
                let item = item.as_ref()?;
                let kind = Kind::of(item)?;
                let id = kind.answer_id(item)?;
                // The model may still be producing a call; only a finished one runs.
                if item.get("status").and_then(Value::as_str).is_some_and(|s| s != "completed")
                    || answered.contains(&(kind.output_type(), id))
                {
                    return None;
                }
                let Some((name, _)) =
                    self.0.iter().find(|(name, native)| kind.declared_by(native, name, item))
                else {
                    tracing::debug!(
                        item.kind = kind.output_type(),
                        "no declared tool runs the client call; it is left unanswered"
                    );
                    return None;
                };
                Some(Part::FunctionCall {
                    name: name.clone(),
                    args: kind.arguments(item),
                    id: Some(id.to_owned()),
                    thought_signature: None,
                })
            })
            .collect();
        if calls.iter().all(Option::is_none) {
            return;
        }
        let parts = std::mem::take(&mut content.parts);
        content.parts = parts
            .into_iter()
            .zip(calls)
            .flat_map(|(part, call)| std::iter::once(part).chain(call))
            .collect();
    }
}

/// The client calls of a request's history: the function calls the items replay in place of,
/// and the answer each function response becomes.
#[derive(Default)]
pub(super) struct Replay {
    calls: HashSet<String>,
    /// The answer item by call ID; `None` leaves a response out, as for an approval still
    /// waiting for a decision.
    answers: HashMap<String, Option<Value>>,
    /// Computer calls that did not run before any screenshot existed: the item is left out and
    /// the answer is a message saying why.
    dropped: HashSet<String>,
}

impl Replay {
    /// Reads the client calls of `contents`, and returns them with `contents` less the media
    /// of their answers, which the answer items carry.
    ///
    /// # Errors
    ///
    /// `model.openai_responses.computer_screenshot_required` when a computer call that ran
    /// is answered with no screenshot, or one that did not run has neither a screenshot nor an
    /// earlier one to repeat.
    pub(super) fn of(contents: &[Content]) -> Result<(Self, Cow<'_, [Content]>), AdkError> {
        let mut calls = HashMap::new();
        for content in contents.iter().filter(|c| matches!(c.role.as_str(), "model" | "assistant"))
        {
            for item in content.parts.iter().filter_map(native_item) {
                if let Some(kind) = Kind::of(&item)
                    && let Some(id) = kind.answer_id(&item)
                {
                    calls.insert(id.to_owned(), (kind, item.clone()));
                }
            }
        }
        if calls.is_empty() {
            return Ok((Self::default(), Cow::Borrowed(contents)));
        }
        let mut answers = HashMap::new();
        let mut dropped = HashSet::new();
        // The screen as the last answered computer call left it, for a call that did not run.
        let mut screen: Option<Value> = None;
        for part in contents.iter().flat_map(|content| &content.parts) {
            if let Part::FunctionResponse { id: Some(id), .. } = part
                && let Some((kind, item)) = calls.get(id)
            {
                let answered = answer(*kind, id, item, part, screen.as_ref())?;
                if answered.as_ref().is_some_and(|answer| answer["type"] == "message") {
                    dropped.insert(id.clone());
                }
                if let Some(output) = answered
                    .as_ref()
                    .filter(|answer| answer["type"] == "computer_call_output")
                    .map(|answer| answer["output"].clone())
                {
                    screen = Some(output);
                }
                answers.insert(id.clone(), answered);
            }
        }
        let mut stripped = contents.to_vec();
        for part in stripped.iter_mut().flat_map(|content| &mut content.parts) {
            if let Part::FunctionResponse { id: Some(id), function_response, .. } = part
                && answers.contains_key(id.as_str())
            {
                function_response.inline_data.clear();
                function_response.file_data.clear();
            }
        }
        Ok((Self { calls: calls.into_keys().collect(), answers, dropped }, Cow::Owned(stripped)))
    }

    /// Whether `part` is the item of a computer call that is left out of the request, its
    /// answer sent as a message instead.
    pub(super) fn drops(&self, part: &Part) -> bool {
        native_item(part).is_some_and(|item| {
            Kind::of(&item) == Some(Kind::Computer)
                && Kind::Computer.answer_id(&item).is_some_and(|id| self.dropped.contains(id))
        })
    }

    /// Whether the function call `id` stands for a client call, whose item replays instead.
    pub(super) fn replaces_call(&self, id: Option<&str>) -> bool {
        id.is_some_and(|id| self.calls.contains(id))
    }

    /// The answer the function response `id` becomes: `Some(None)` leaves it out, `None` sends
    /// it as a function call output.
    pub(super) fn answer(&self, id: Option<&str>) -> Option<Option<&Value>> {
        self.answers.get(id?).map(Option::as_ref)
    }
}

/// The answer item for the client call `item` of `kind`, from the function response `part`;
/// `screen` is the last screenshot an earlier computer call was answered with.
///
/// A held call is left unanswered until a later run decides it. An unmade call is answered as
/// failed, so the model never reads a patch or command that did not run as one that did.
fn answer(
    kind: Kind,
    id: &str,
    item: &Value,
    part: &Part,
    screen: Option<&Value>,
) -> Result<Option<Value>, AdkError> {
    let Part::FunctionResponse { function_response, .. } = part else { return Ok(None) };
    let status = part.tool_result_status();
    if status == Some(ToolResultStatus::Held) {
        return Ok(None);
    }
    let failed =
        status.is_some_and(|status| status.is_error() || status == ToolResultStatus::Unmade);
    let not_run = matches!(
        status,
        Some(ToolResultStatus::Refused | ToolResultStatus::NotRun | ToolResultStatus::Unmade)
    );
    let response = &function_response.response;
    let text = crate::tool_result::serialize_tool_result(response);
    // A refusal or failure explains itself in `error`.
    let message = response.get("error").and_then(Value::as_str).unwrap_or(text.as_str());
    let mut answer = match kind {
        Kind::Shell => {
            let output = match response.get("output").filter(|output| output.is_array()) {
                Some(output) => output.clone(),
                None => {
                    let field = |key: &str| response.get(key).and_then(Value::as_str);
                    let exit_code = response.get("exit_code").and_then(Value::as_i64);
                    let (stdout, stderr, exit_code) =
                        if field("stdout").is_some() || field("stderr").is_some() {
                            let code = exit_code.unwrap_or(if failed { 1 } else { 0 });
                            (field("stdout").unwrap_or(""), field("stderr").unwrap_or(""), code)
                        } else if failed {
                            ("", message, 1)
                        } else {
                            (text.as_str(), "", 0)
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
            // An executor may state the outcome itself.
            let stated = response.get("status").and_then(Value::as_str);
            let status = match stated {
                Some(status @ ("completed" | "failed")) => status,
                _ if failed => "failed",
                _ => "completed",
            };
            let output = response.get("output").and_then(Value::as_str).unwrap_or(if failed {
                message
            } else {
                text.as_str()
            });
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
                function_response
                    .inline_data
                    .iter()
                    .find(|data| data.mime_type.starts_with("image/"))
                    .map(|data| {
                        json!({
                            "type": "computer_screenshot",
                            "image_url": format!(
                                "data:{};base64,{}",
                                data.mime_type,
                                attachment::encode_base64(&data.data)
                            ),
                        })
                    })
            };
            let file = || {
                function_response
                    .file_data
                    .iter()
                    .find(|file| file.mime_type.starts_with("image/"))
                    .map(|file| {
                        let source = if file.file_uri.starts_with("file-") {
                            "file_id"
                        } else {
                            "image_url"
                        };
                        json!({ "type": "computer_screenshot", source: file.file_uri })
                    })
            };
            // A call refused or not run left the screen as it was, so the last screenshot
            // still shows it; with none to repeat, the call is left out and its refusal sent
            // as text, since an output must carry a screenshot.
            let unchanged = || screen.filter(|_| not_run).cloned();
            let screenshot = stated.or_else(inline).or_else(file).or_else(unchanged);
            if screenshot.is_none() && not_run {
                return Ok(Some(json!({
                    "type": "message", "role": "user", "content": [{
                        "type": "input_text",
                        "text": format!("The computer action {id} was not run: {message}"),
                    }],
                })));
            }
            let screenshot = screenshot.ok_or_else(|| {
                AdkError::new(
                    adk_core::ErrorComponent::Model,
                    adk_core::ErrorCategory::InvalidInput,
                    "model.openai_responses.computer_screenshot_required",
                    format!(
                        "OpenAI answers computer call {id} only with a screenshot, and its \
                             result carries none; return the screen as an image in the tool's \
                             result, also when an action is refused or not run"
                    ),
                )
                .with_provider("openai-responses")
            })?;
            let mut answer =
                json!({ "type": "computer_call_output", "call_id": id, "output": screenshot });
            // Only a call that ran acknowledges checks, and only ones the call asked about.
            let pending: Vec<&Value> = item
                .get("pending_safety_checks")
                .and_then(Value::as_array)
                .map(|checks| checks.iter().filter_map(|check| check.get("id")).collect())
                .unwrap_or_default();
            let acknowledged: Vec<Value> = response
                .get("acknowledged_safety_checks")
                .and_then(Value::as_array)
                .filter(|_| !not_run)
                .map(|checks| {
                    checks
                        .iter()
                        .filter(|check| check.get("id").is_some_and(|id| pending.contains(&id)))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if !acknowledged.is_empty() {
                answer["acknowledged_safety_checks"] = Value::Array(acknowledged);
            }
            answer
        }
        Kind::Custom => json!({ "type": "custom_tool_call_output", "call_id": id, "output": text }),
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
        Kind::McpApproval => {
            // Arguments that are not JSON reached the policy as `{}`, so it never saw what
            // OpenAI would run: the call is declined.
            let unreadable = match item.get("arguments") {
                Some(Value::String(text)) => serde_json::from_str::<Value>(text).err(),
                _ => None,
            };
            let approve = unreadable.is_none()
                && matches!(status, None | Some(ToolResultStatus::Succeeded))
                && response.get("approve").and_then(Value::as_bool) == Some(true);
            let mut answer = json!({
                "type": "mcp_approval_response", "approval_request_id": id, "approve": approve,
            });
            if let Some(error) = unreadable {
                answer["reason"] = format!(
                    "the MCP call's arguments are not valid JSON ({error}), so no policy could \
                     check them; the call is declined"
                )
                .into();
            } else if !approve {
                answer["reason"] = message.into();
            }
            return Ok(Some(answer));
        }
    };
    // A call a program made is answered to that program (programmatic tool calling).
    if let Some(caller) = item.get("caller").filter(|caller| !caller.is_null()) {
        answer["caller"] = caller.clone();
    }
    Ok(Some(answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::FunctionResponseData;

    fn request_with(tools: &[(&str, Value)]) -> LlmRequest {
        let mut request = LlmRequest::new("gpt-6.3-astra", Vec::new());
        for (name, native) in tools {
            request
                .tools
                .insert(name.to_string(), json!({ "name": name, "x-adk-openai-tool": native }));
        }
        request
    }

    fn model_turn(items: Vec<Value>) -> LlmResponse {
        LlmResponse {
            content: Some(Content {
                role: "model".into(),
                parts: items
                    .into_iter()
                    .map(|item| {
                        let kind = item["type"].as_str().unwrap().to_owned();
                        OpaqueItem::new("openai", kind, item).to_part()
                    })
                    .collect(),
            }),
            ..Default::default()
        }
    }

    fn calls(response: &LlmResponse) -> Vec<(String, Value, String)> {
        response
            .content
            .iter()
            .flat_map(|content| &content.parts)
            .filter_map(|part| match part {
                Part::FunctionCall { name, args, id, .. } => {
                    Some((name.clone(), args.clone(), id.clone().unwrap_or_default()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn each_client_item_becomes_a_call_to_its_declared_tool() {
        let tools = ClientTools::of(&request_with(&[
            ("run_shell", json!({ "type": "shell", "environment": { "type": "local" } })),
            ("patcher", json!({ "type": "apply_patch" })),
            ("screen", json!({ "type": "computer" })),
            ("sql", json!({ "type": "custom", "name": "run_sql" })),
            ("finder", json!({ "type": "tool_search", "execution": "client" })),
            ("docs", json!({ "type": "mcp", "server_label": "docs", "server_url": "https://x" })),
        ]));
        let mut response = model_turn(vec![
            json!({"type": "shell_call", "id": "sh_1", "call_id": "call_sh", "status": "completed",
                "action": {"commands": ["ls"], "timeout_ms": 1000, "max_output_length": 4096}}),
            json!({"type": "apply_patch_call", "id": "ap_1", "call_id": "call_ap", "status": "completed",
                "operation": {"type": "update_file", "path": "a.rs", "diff": "@@"}}),
            json!({"type": "computer_call", "id": "cu_1", "call_id": "call_cu", "status": "completed",
                "pending_safety_checks": [{"id": "sc_1", "code": "malicious_instructions"}],
                "actions": [{"type": "click", "button": "left", "x": 1, "y": 2}, {"type": "type", "text": "hi"}]}),
            json!({"type": "custom_tool_call", "id": "ct_1", "call_id": "call_ct", "name": "run_sql",
                "input": "select 1"}),
            json!({"type": "tool_search_call", "id": "ts_1", "call_id": "call_ts", "execution": "client",
                "status": "completed", "arguments": {"query": "crm"}}),
            json!({"type": "mcp_approval_request", "id": "mcpr_1", "server_label": "docs",
                "name": "search", "arguments": "{\"q\":\"rust\"}"}),
        ]);
        tools.expose(&mut response);

        assert_eq!(
            calls(&response),
            vec![
                (
                    "run_shell".into(),
                    json!({"commands": ["ls"], "timeout_ms": 1000, "max_output_length": 4096}),
                    "call_sh".into()
                ),
                (
                    "patcher".into(),
                    json!({"type": "update_file", "path": "a.rs", "diff": "@@"}),
                    "call_ap".into()
                ),
                (
                    "screen".into(),
                    json!({
                        "actions": [{"type": "click", "button": "left", "x": 1, "y": 2},
                            {"type": "type", "text": "hi"}],
                        "pending_safety_checks": [{"id": "sc_1", "code": "malicious_instructions"}],
                    }),
                    "call_cu".into()
                ),
                ("sql".into(), json!({"input": "select 1"}), "call_ct".into()),
                ("finder".into(), json!({"query": "crm"}), "call_ts".into()),
                (
                    "docs".into(),
                    json!({"server_label": "docs", "name": "search", "arguments": {"q": "rust"},
                        PROVIDER_APPROVAL_KEY: true}),
                    "mcpr_1".into()
                ),
            ]
        );
        // Each call follows its item, so the item keeps its place in the turn.
        let parts = &response.content.as_ref().unwrap().parts;
        assert!(OpaqueItem::from_part(&parts[0]).is_some());
        assert!(matches!(&parts[1], Part::FunctionCall { id: Some(id), .. } if id == "call_sh"));
    }

    #[test]
    fn provider_run_unfinished_and_undeclared_calls_are_not_exposed() {
        let tools = ClientTools::of(&request_with(&[("run_shell", json!({ "type": "shell" }))]));
        let mut response = model_turn(vec![
            // Hosted: the response carries the answer.
            json!({"type": "shell_call", "call_id": "call_1", "status": "completed",
                "action": {"commands": ["ls"]}}),
            json!({"type": "shell_call_output", "call_id": "call_1", "output": []}),
            // Still being produced.
            json!({"type": "shell_call", "call_id": "call_2", "status": "in_progress",
                "action": {"commands": ["ls"]}}),
            // No declared tool runs it.
            json!({"type": "apply_patch_call", "call_id": "call_3", "status": "completed",
                "operation": {"type": "delete_file", "path": "a"}}),
            // A hosted search.
            json!({"type": "tool_search_call", "call_id": null, "execution": "server",
                "arguments": {"paths": ["crm"]}}),
        ]);
        let before = response.content.clone();
        tools.expose(&mut response);
        assert_eq!(response.content, before);
    }

    fn function_response(id: &str, response: Value, status: Option<ToolResultStatus>) -> Part {
        let mut part = Part::FunctionResponse {
            function_response: FunctionResponseData::from_tool_result("tool", response),
            id: Some(id.into()),
            annotations: None,
        };
        if let Some(status) = status {
            part.set_tool_result_status(status, None);
        }
        part
    }

    fn replay_answer(item: Value, response: Part) -> Result<Option<Value>, AdkError> {
        let kind = item["type"].as_str().unwrap().to_owned();
        let contents = vec![
            Content {
                role: "model".into(),
                parts: vec![OpaqueItem::new("openai", kind, item).to_part()],
            },
            Content { role: "function".into(), parts: vec![response.clone()] },
        ];
        let (replay, _) = Replay::of(&contents)?;
        let Part::FunctionResponse { id, .. } = &response else { unreachable!() };
        Ok(replay.answer(id.as_deref()).expect("a client call's answer").cloned())
    }

    #[test]
    fn function_responses_become_the_matching_answer_items() {
        let shell = json!({"type": "shell_call", "call_id": "call_sh", "caller": {"type": "program", "caller_id": "prog_1"},
            "action": {"commands": ["ls"], "max_output_length": 100}});
        assert_eq!(
            replay_answer(
                shell.clone(),
                function_response("call_sh", json!({"stdout": "a\n", "exit_code": 0}), None)
            )
            .unwrap(),
            Some(
                json!({"type": "shell_call_output", "call_id": "call_sh", "max_output_length": 100,
                "caller": {"type": "program", "caller_id": "prog_1"},
                "output": [{"stdout": "a\n", "stderr": "", "outcome": {"type": "exit", "exit_code": 0}}]})
            )
        );
        assert_eq!(
            replay_answer(
                shell,
                function_response(
                    "call_sh",
                    json!({"error": "denied"}),
                    Some(ToolResultStatus::Refused)
                )
            )
            .unwrap()
            .unwrap()["output"],
            json!([{"stdout": "", "stderr": "denied", "outcome": {"type": "exit", "exit_code": 1}}])
        );

        let patch = json!({"type": "apply_patch_call", "call_id": "call_ap",
            "operation": {"type": "delete_file", "path": "a"}});
        assert_eq!(
            replay_answer(patch, function_response("call_ap", json!("Done"), None)).unwrap(),
            Some(
                json!({"type": "apply_patch_call_output", "call_id": "call_ap", "status": "completed",
                "output": "Done"})
            )
        );

        let computer = json!({"type": "computer_call", "call_id": "call_cu", "actions": [],
            "pending_safety_checks": [{"id": "sc_1", "code": "malicious_instructions"}]});
        // A check the call did not ask about is not acknowledged.
        let screenshot = json!({"inline_data": [{"mime_type": "image/png", "data": [1, 2, 3]}],
            "acknowledged_safety_checks": [{"id": "sc_1"}, {"id": "sc_9"}]});
        assert_eq!(
            replay_answer(computer.clone(), function_response("call_cu", screenshot, None))
                .unwrap(),
            Some(json!({"type": "computer_call_output", "call_id": "call_cu",
                "acknowledged_safety_checks": [{"id": "sc_1"}],
                "output": {"type": "computer_screenshot", "image_url": "data:image/png;base64,AQID"}}))
        );
        // A call that ran must return the screen.
        let unscreened = replay_answer(
            computer.clone(),
            function_response(
                "call_cu",
                json!({"error": "crashed"}),
                Some(ToolResultStatus::Failed),
            ),
        )
        .unwrap_err();
        assert_eq!(unscreened.code, "model.openai_responses.computer_screenshot_required");
        // One refused before any screenshot existed is answered as text.
        assert_eq!(
            replay_answer(
                computer,
                function_response(
                    "call_cu",
                    json!({"error": "no"}),
                    Some(ToolResultStatus::Refused)
                ),
            )
            .unwrap(),
            Some(json!({"type": "message", "role": "user", "content": [{"type": "input_text",
                "text": "The computer action call_cu was not run: no"}]}))
        );

        let custom = json!({"type": "custom_tool_call", "call_id": "call_ct", "name": "run_sql", "input": "x"});
        assert_eq!(
            replay_answer(custom, function_response("call_ct", json!("3 rows"), None)).unwrap(),
            Some(
                json!({"type": "custom_tool_call_output", "call_id": "call_ct", "output": "3 rows"})
            )
        );

        let search =
            json!({"type": "tool_search_call", "call_id": "call_ts", "execution": "client"});
        let found = json!({"tools": [{"type": "function", "name": "crm_lookup"}]});
        assert_eq!(
            replay_answer(search, function_response("call_ts", found, None)).unwrap(),
            Some(json!({"type": "tool_search_output", "execution": "client", "call_id": "call_ts",
                "status": "completed", "tools": [{"type": "function", "name": "crm_lookup"}]}))
        );
    }

    #[test]
    fn a_held_call_is_left_unanswered_and_an_unmade_one_is_failed() {
        let shell = json!({"type": "shell_call", "call_id": "call_sh",
            "action": {"commands": ["rm -rf build"]}});
        let patch = json!({"type": "apply_patch_call", "call_id": "call_ap",
            "operation": {"type": "delete_file", "path": "a"}});
        let note = json!("waiting for a confirmation");
        for item in [shell.clone(), patch.clone()] {
            let id = item["call_id"].as_str().unwrap().to_owned();
            let held = function_response(&id, note.clone(), Some(ToolResultStatus::Held));
            assert_eq!(replay_answer(item, held).unwrap(), None);
        }
        let unmade = |id: &str| {
            function_response(
                id,
                json!("not made: the policy returned it"),
                Some(ToolResultStatus::Unmade),
            )
        };
        assert_eq!(
            replay_answer(shell, unmade("call_sh")).unwrap().unwrap()["output"][0]["outcome"],
            json!({"type": "exit", "exit_code": 1})
        );
        assert_eq!(
            replay_answer(patch, unmade("call_ap")).unwrap().unwrap()["status"],
            json!("failed")
        );
    }

    #[test]
    fn a_computer_call_that_did_not_run_repeats_the_last_screenshot() {
        let call = |id: &str, checks: Value| {
            OpaqueItem::new(
                "openai",
                "computer_call",
                json!({"type": "computer_call", "call_id": id, "actions": [],
                    "pending_safety_checks": checks}),
            )
            .to_part()
        };
        let shown = json!({"inline_data": [{"mime_type": "image/png", "data": [1, 2, 3]}]});
        let refused = json!({"error": "denied by policy",
            "acknowledged_safety_checks": [{"id": "sc_2"}]});
        let contents = vec![
            Content { role: "model".into(), parts: vec![call("call_1", json!([]))] },
            Content {
                role: "function".into(),
                parts: vec![function_response("call_1", shown, None)],
            },
            Content {
                role: "model".into(),
                parts: vec![call("call_2", json!([{"id": "sc_2", "code": "irrelevant_domain"}]))],
            },
            Content {
                role: "function".into(),
                parts: vec![function_response("call_2", refused, Some(ToolResultStatus::Refused))],
            },
        ];
        let (replay, _) = Replay::of(&contents).unwrap();
        // The refused call repeats the screen and acknowledges nothing.
        assert_eq!(
            replay.answer(Some("call_2")).unwrap().cloned(),
            Some(json!({"type": "computer_call_output", "call_id": "call_2",
                "output": {"type": "computer_screenshot", "image_url": "data:image/png;base64,AQID"}}))
        );
    }

    #[test]
    fn an_approval_with_unreadable_arguments_is_declined() {
        let request = json!({"type": "mcp_approval_request", "id": "mcpr_2", "server_label": "docs",
            "name": "delete", "arguments": "{\"path\": "});
        let answer =
            replay_answer(request, function_response("mcpr_2", json!({"approve": true}), None))
                .unwrap()
                .unwrap();
        assert_eq!(answer["approve"], json!(false));
        assert!(answer["reason"].as_str().unwrap().contains("not valid JSON"), "{answer}");
    }

    #[test]
    fn an_approval_request_is_answered_from_the_decision() {
        let request = json!({"type": "mcp_approval_request", "id": "mcpr_1", "server_label": "docs",
            "name": "delete", "arguments": "{}"});
        assert_eq!(
            replay_answer(
                request.clone(),
                function_response("mcpr_1", json!({"approve": true}), None)
            )
            .unwrap(),
            Some(
                json!({"type": "mcp_approval_response", "approval_request_id": "mcpr_1", "approve": true})
            )
        );
        assert_eq!(
            replay_answer(
                request.clone(),
                function_response(
                    "mcpr_1",
                    json!({"error": "a person declined"}),
                    Some(ToolResultStatus::Refused)
                )
            )
            .unwrap(),
            Some(json!({"type": "mcp_approval_response", "approval_request_id": "mcpr_1",
                "approve": false, "reason": "a person declined"}))
        );
        // A call held for a decision is not answered yet.
        assert_eq!(
            replay_answer(
                request,
                function_response(
                    "mcpr_1",
                    json!({"status": "pending"}),
                    Some(ToolResultStatus::Held)
                )
            )
            .unwrap(),
            None
        );
    }
}
