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
//!
//! When the request also declares the members of the computer tool ([`COMPUTER_MEMBER_KEY`]),
//! a `computer_call` `C` becomes several calls, so the agent governs each action on its own:
//!
//! | Call ID | Tool | Arguments |
//! |---------|------|-----------|
//! | `C` | the declared computer tool | as above |
//! | `C/0`, `C/1`, ... | the member that performs each action | the action |
//! | `C/screen` | the member that captures the screen | `{}` |
//!
//! Their answers fold into the one `computer_call_output` the call takes: the latest
//! screenshot among them, else the latest an earlier computer call was answered with, and the
//! `acknowledged_safety_checks` the answer to `C` carries.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use adk_core::{AdkError, Content, LlmRequest, LlmResponse, OpaqueItem, Part, ToolResultStatus};
use serde_json::{Value, json};

use crate::attachment;

/// Declaration key of a tool that performs a `computer_call`'s actions on calls of its own:
/// `{"actions": [...]}` names the actions a member performs, each as `type/button`, `type`, or
/// `*` for any action no other member names, and `{"screen": true}` marks the tool that
/// captures the screen the call is answered with.
pub(super) const COMPUTER_MEMBER_KEY: &str = "x-adk-openai-computer-member";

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

/// The request's tools with a native OpenAI declaration (the tool's name and the
/// declaration), and the members of its computer tool.
pub(super) struct ClientTools {
    native: Vec<(String, Value)>,
    computer: ComputerMembers,
}

/// The tools that perform a `computer_call`'s actions on calls of their own.
#[derive(Default)]
struct ComputerMembers {
    /// The tool that performs each action key, in declaration order.
    actions: Vec<(String, String)>,
    /// The tool that captures the closing screen.
    screen: Option<String>,
}

impl ComputerMembers {
    fn of(request: &LlmRequest) -> Self {
        let mut members = Self::default();
        for (name, declaration) in &request.tools {
            let Some(marker) = declaration.get(COMPUTER_MEMBER_KEY) else { continue };
            if marker.get("screen").and_then(Value::as_bool) == Some(true) {
                members.screen = Some(name.clone());
            }
            for key in marker.get("actions").and_then(Value::as_array).into_iter().flatten() {
                if let Some(key) = key.as_str() {
                    members.actions.push((key.to_owned(), name.clone()));
                }
            }
        }
        members
    }

    /// The member that performs `action`: by `type/button`, then `type`, then `*`.
    fn member(&self, action: &Value) -> Option<&str> {
        let kind = action.get("type").and_then(Value::as_str).unwrap_or_default();
        let performs = |key: &str| {
            self.actions.iter().find(|(action, _)| action == key).map(|(_, name)| name.as_str())
        };
        action
            .get("button")
            .and_then(Value::as_str)
            .and_then(|button| performs(&format!("{kind}/{button}")))
            .or_else(|| performs(kind))
            .or_else(|| performs("*"))
    }

    /// The calls a `computer_call` `id` with `args` becomes after the call to the computer
    /// tool, or `None` when the members do not cover it.
    fn expand(&self, id: &str, args: &Value) -> Option<Vec<Part>> {
        let screen = self.screen.as_ref()?;
        let actions = args.get("actions")?.as_array()?;
        let mut calls = actions
            .iter()
            .enumerate()
            .map(|(index, action)| {
                Some(Part::FunctionCall {
                    name: self.member(action)?.to_owned(),
                    args: action.clone(),
                    id: Some(format!("{id}/{index}")),
                    thought_signature: None,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        calls.push(Part::FunctionCall {
            name: screen.clone(),
            args: json!({}),
            id: Some(format!("{id}/screen")),
            thought_signature: None,
        });
        Some(calls)
    }
}

/// Whether `declaration` is a member of the computer tool, which the computer tool's own
/// declaration stands for on the wire.
pub(super) fn is_computer_member(declaration: &Value) -> bool {
    declaration.get(COMPUTER_MEMBER_KEY).is_some()
}

impl ClientTools {
    pub(super) fn of(request: &LlmRequest) -> Self {
        Self {
            native: request
                .tools
                .iter()
                .filter_map(|(name, declaration)| {
                    Some((name.clone(), declaration.get("x-adk-openai-tool")?.clone()))
                })
                .collect(),
            computer: ComputerMembers::of(request),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.native.is_empty()
    }

    /// Adds a `Part::FunctionCall` after each item of `response` the client runs: with the
    /// item's answer ID, the arguments the module table lists, and the name of the declared
    /// tool that runs it, followed by one call per action of a `computer_call` when the
    /// computer tool's members are declared. A call the response also answers ran on the
    /// provider; a call not yet `completed`, or without a declared tool, gets none.
    pub(super) fn expose(&self, response: &mut LlmResponse) {
        if self.native.is_empty() || response.partial {
            return;
        }
        let Some(content) = response.content.as_mut() else { return };
        let items: Vec<Option<Value>> = content.parts.iter().map(native_item).collect();
        let answered: HashSet<(&str, &str)> = items
            .iter()
            .flatten()
            .filter_map(|item| Some((item.get("type")?.as_str()?, item.get("call_id")?.as_str()?)))
            .collect();
        let calls: Vec<Vec<Part>> = items
            .iter()
            .map(|item| {
                let Some(item) = item.as_ref() else { return Vec::new() };
                let Some(kind) = Kind::of(item) else { return Vec::new() };
                let Some(id) = kind.answer_id(item) else { return Vec::new() };
                // The model may still be producing a call; only a finished one runs.
                if item.get("status").and_then(Value::as_str).is_some_and(|s| s != "completed")
                    || answered.contains(&(kind.output_type(), id))
                {
                    return Vec::new();
                }
                let Some((name, _)) =
                    self.native.iter().find(|(name, native)| kind.declared_by(native, name, item))
                else {
                    tracing::debug!(
                        item.kind = kind.output_type(),
                        "no declared tool runs the client call; it is left unanswered"
                    );
                    return Vec::new();
                };
                let args = kind.arguments(item);
                let actions = match kind {
                    Kind::Computer => self.computer.expand(id, &args).unwrap_or_default(),
                    _ => Vec::new(),
                };
                let call = Part::FunctionCall {
                    name: name.clone(),
                    args,
                    id: Some(id.to_owned()),
                    thought_signature: None,
                };
                std::iter::once(call).chain(actions).collect()
            })
            .collect();
        if calls.iter().all(Vec::is_empty) {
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
    /// The computer calls, whose actions' calls are `C/0`, `C/1`, ... and `C/screen`.
    computer: HashSet<String>,
    /// The answer item by call ID; `None` leaves a response out, as for an approval still
    /// waiting for a decision.
    answers: HashMap<String, Option<Value>>,
}

impl Replay {
    /// Reads the client calls of `contents`, and returns them with `contents` less what their
    /// answer items stand for: each call's answer is its last function response, without its
    /// media, which the answer item carries, and the call's other responses are left out.
    ///
    /// # Errors
    ///
    /// `model.openai_responses.computer_screenshot_required` when neither the answers to a
    /// computer call nor the answer to an earlier one carry a screenshot.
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
        let computer: HashSet<String> = calls
            .iter()
            .filter(|(_, (kind, _))| *kind == Kind::Computer)
            .map(|(id, _)| id.clone())
            .collect();
        // Each call's responses, by position, in the order the calls were first answered.
        let mut groups: Vec<(&str, Vec<(usize, usize)>)> = Vec::new();
        for (index, content) in contents.iter().enumerate() {
            for (position, part) in content.parts.iter().enumerate() {
                let Part::FunctionResponse { id: Some(id), .. } = part else { continue };
                let Some(root) = root_of(&calls, &computer, id) else { continue };
                match groups.iter_mut().find(|(call, _)| *call == root) {
                    Some((_, responses)) => responses.push((index, position)),
                    None => groups.push((root, vec![(index, position)])),
                }
            }
        }
        let mut answers = HashMap::new();
        let mut carriers = HashSet::new();
        let mut last_screen: Option<Value> = None;
        for (root, responses) in &groups {
            let (kind, item) = &calls[*root];
            let parts: Vec<&Part> = responses
                .iter()
                .map(|(index, position)| &contents[*index].parts[*position])
                .collect();
            let Some(last) = parts.last() else { continue };
            let Part::FunctionResponse { id: Some(id), .. } = last else { continue };
            let answer = match kind {
                Kind::Computer => computer_answer(root, item, &parts, last_screen.as_ref())?.map(
                    |(answer, screen)| {
                        last_screen = Some(screen);
                        answer
                    },
                ),
                _ => answer(*kind, root, item, last)?,
            };
            answers.insert(id.clone(), answer);
            carriers.extend(responses.last().copied());
        }
        let answered: HashSet<(usize, usize)> =
            groups.iter().flat_map(|(_, responses)| responses.iter().copied()).collect();
        let mut stripped = contents.to_vec();
        for (index, content) in stripped.iter_mut().enumerate() {
            let mut position = 0;
            content.parts.retain_mut(|part| {
                let at = (index, position);
                position += 1;
                if !answered.contains(&at) {
                    return true;
                }
                if let Part::FunctionResponse { function_response, .. } = part {
                    function_response.inline_data.clear();
                    function_response.file_data.clear();
                }
                carriers.contains(&at)
            });
        }
        Ok((Self { calls: calls.into_keys().collect(), computer, answers }, Cow::Owned(stripped)))
    }

    /// Whether the function call `id` stands for a client call, whose item replays instead.
    pub(super) fn replaces_call(&self, id: Option<&str>) -> bool {
        id.is_some_and(|id| {
            self.calls.contains(id)
                || id.split_once('/').is_some_and(|(root, _)| self.computer.contains(root))
        })
    }

    /// The answer the function response `id` becomes: `Some(None)` leaves it out, `None` sends
    /// it as a function call output.
    pub(super) fn answer(&self, id: Option<&str>) -> Option<Option<&Value>> {
        self.answers.get(id?).map(Option::as_ref)
    }
}

/// The client call a function response `id` answers: the call `id`, or the computer call an
/// action's call `C/...` belongs to.
fn root_of<'a>(
    calls: &'a HashMap<String, (Kind, Value)>,
    computer: &HashSet<String>,
    id: &str,
) -> Option<&'a str> {
    let root = match calls.get_key_value(id) {
        Some((root, _)) => root,
        None => {
            let (root, _) = id.split_once('/')?;
            calls.get_key_value(root).filter(|(root, _)| computer.contains(*root))?.0
        }
    };
    Some(root.as_str())
}

/// The screenshot a function response carries, as a `computer_screenshot`.
fn screenshot_of(part: &Part) -> Option<Value> {
    let Part::FunctionResponse { function_response, .. } = part else { return None };
    let stated = function_response
        .response
        .get("output")
        .filter(|output| output.get("type").and_then(Value::as_str) == Some("computer_screenshot"))
        .cloned();
    let inline = || {
        function_response.inline_data.iter().find(|data| data.mime_type.starts_with("image/")).map(
            |data| {
                json!({
                    "type": "computer_screenshot",
                    "image_url": format!(
                        "data:{};base64,{}",
                        data.mime_type,
                        attachment::encode_base64(&data.data)
                    ),
                })
            },
        )
    };
    let file = || {
        function_response.file_data.iter().find(|file| file.mime_type.starts_with("image/")).map(
            |file| {
                let source =
                    if file.file_uri.starts_with("file-") { "file_id" } else { "image_url" };
                json!({ "type": "computer_screenshot", source: file.file_uri })
            },
        )
    };
    stated.or_else(inline).or_else(file)
}

/// The `computer_call_output` for the computer call `id` from the function responses that
/// answer it and its actions, in order, with the screenshot it carries. The screenshot is the
/// latest among them, else `earlier`, the one the previous computer call was answered with: a
/// call or action that did not run left the screen as it was. `None` while the call or one of
/// its actions is held for a decision, which a later run answers.
fn computer_answer(
    id: &str,
    item: &Value,
    responses: &[&Part],
    earlier: Option<&Value>,
) -> Result<Option<(Value, Value)>, AdkError> {
    let mut latest: HashMap<&str, Option<ToolResultStatus>> = HashMap::new();
    for part in responses {
        if let Part::FunctionResponse { id: Some(call), .. } = part {
            latest.insert(call.as_str(), part.tool_result_status());
        }
    }
    if latest.values().any(|status| *status == Some(ToolResultStatus::Held)) {
        return Ok(None);
    }
    let screenshot = responses
        .iter()
        .rev()
        .find_map(|part| screenshot_of(part))
        .or_else(|| earlier.cloned())
        .ok_or_else(|| {
            AdkError::new(
                adk_core::ErrorComponent::Model,
                adk_core::ErrorCategory::InvalidInput,
                "model.openai_responses.computer_screenshot_required",
                format!(
                    "OpenAI answers computer call {id} only with a screenshot, and neither its \
                     results nor an earlier computer call's answer carry one; return the \
                     screen as an image in a result of the call"
                ),
            )
            .with_provider("openai-responses")
        })?;
    let mut answer =
        json!({ "type": "computer_call_output", "call_id": id, "output": screenshot.clone() });
    // Only the executor knows whether a person approved the safety checks. An answer to the
    // call that did not run acknowledges none, and a check the call did not ask about is
    // never acknowledged.
    let pending: Vec<&Value> = item
        .get("pending_safety_checks")
        .and_then(Value::as_array)
        .map(|checks| checks.iter().filter_map(|check| check.get("id")).collect())
        .unwrap_or_default();
    let acknowledged: Vec<Value> = responses
        .iter()
        .rev()
        .filter(|part| {
            matches!(part, Part::FunctionResponse { id: Some(call), .. } if call == id)
                && part.tool_result_status().is_none_or(|status| {
                    !status.is_error()
                        && !matches!(status, ToolResultStatus::Unmade | ToolResultStatus::Held)
                })
        })
        .find_map(|part| match part {
            Part::FunctionResponse { function_response, .. } => {
                function_response.response.get("acknowledged_safety_checks")?.as_array()
            }
            _ => None,
        })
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
    if let Some(caller) = item.get("caller").filter(|caller| !caller.is_null()) {
        answer["caller"] = caller.clone();
    }
    Ok(Some((answer, screenshot)))
}

/// The answer item for the client call `item` of `kind`, from the function response `part`.
/// A computer call's answer is [`computer_answer`].
///
/// A held call is left unanswered until a later run decides it. An unmade call is answered as
/// failed, so the model never reads a patch or command that did not run as one that did.
fn answer(kind: Kind, id: &str, item: &Value, part: &Part) -> Result<Option<Value>, AdkError> {
    let Part::FunctionResponse { function_response, .. } = part else { return Ok(None) };
    let status = part.tool_result_status();
    if status == Some(ToolResultStatus::Held) {
        return Ok(None);
    }
    let failed =
        status.is_some_and(|status| status.is_error() || status == ToolResultStatus::Unmade);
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
            return computer_answer(id, item, &[part], None)
                .map(|answer| answer.map(|(answer, _)| answer));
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
        let refused = replay_answer(
            computer.clone(),
            function_response("call_cu", json!({"error": "no"}), Some(ToolResultStatus::Refused)),
        )
        .unwrap_err();
        assert_eq!(refused.code, "model.openai_responses.computer_screenshot_required");
        // A call that ran must return the screen too.
        let unscreened = replay_answer(
            computer,
            function_response(
                "call_cu",
                json!({"error": "crashed"}),
                Some(ToolResultStatus::Failed),
            ),
        )
        .unwrap_err();
        assert_eq!(unscreened.code, "model.openai_responses.computer_screenshot_required");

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
        // A held computer call is left unanswered too, whether it or one of its actions waits.
        let computer = json!({"type": "computer_call", "call_id": "call_cu", "actions": []});
        let held = function_response("call_cu", note.clone(), Some(ToolResultStatus::Held));
        assert_eq!(replay_answer(computer.clone(), held).unwrap(), None);
        let contents = function_contents(
            computer,
            vec![
                function_response("call_cu/0", note, Some(ToolResultStatus::Held)),
                image_response("call_cu/screen"),
            ],
        );
        let (replay, _) = Replay::of(&contents).unwrap();
        assert_eq!(replay.answer(Some("call_cu/screen")), Some(None));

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
                "output": {"type": "computer_screenshot", "image_url": SCREEN}}))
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

    fn computer_request() -> LlmRequest {
        let mut request = request_with(&[("computer", json!({ "type": "computer" }))]);
        for (name, marker) in [
            ("computer.left_click", json!({"actions": ["click/left", "click"]})),
            ("computer.type", json!({"actions": ["type"]})),
            ("computer.unsupported_action", json!({"actions": ["*"]})),
            ("computer.capture_screen", json!({"screen": true})),
        ] {
            request
                .tools
                .insert(name.to_string(), json!({ "name": name, COMPUTER_MEMBER_KEY: marker }));
        }
        request
    }

    #[test]
    fn a_computer_call_becomes_one_call_per_action_when_its_members_are_declared() {
        let checks = json!([{"id": "sc_1", "code": "malicious_instructions"}]);
        let actions = json!([
            {"type": "click", "button": "left", "x": 1, "y": 2},
            {"type": "click", "x": 3, "y": 4},
            {"type": "type", "text": "hi"},
            {"type": "zoom"},
        ]);
        let mut response = model_turn(vec![json!({"type": "computer_call", "call_id": "call_cu",
            "status": "completed", "pending_safety_checks": checks, "actions": actions})]);
        ClientTools::of(&computer_request()).expose(&mut response);

        assert_eq!(
            calls(&response),
            vec![
                (
                    "computer".into(),
                    json!({"actions": actions, "pending_safety_checks": checks}),
                    "call_cu".into()
                ),
                ("computer.left_click".into(), actions[0].clone(), "call_cu/0".into()),
                ("computer.left_click".into(), actions[1].clone(), "call_cu/1".into()),
                ("computer.type".into(), actions[2].clone(), "call_cu/2".into()),
                ("computer.unsupported_action".into(), actions[3].clone(), "call_cu/3".into()),
                ("computer.capture_screen".into(), json!({}), "call_cu/screen".into()),
            ]
        );
    }

    fn function_contents(item: Value, responses: Vec<Part>) -> Vec<Content> {
        let kind = item["type"].as_str().unwrap().to_owned();
        let mut contents = vec![Content {
            role: "model".into(),
            parts: vec![OpaqueItem::new("openai", kind, item).to_part()],
        }];
        contents.extend(
            responses
                .into_iter()
                .map(|part| Content { role: "function".into(), parts: vec![part] }),
        );
        contents
    }

    fn image_response(id: &str) -> Part {
        function_response(
            id,
            json!({"response": "Screenshot captured.",
                "inline_data": [{"mime_type": "image/png", "data": [1, 2, 3]}]}),
            None,
        )
    }

    fn left(contents: &[Content]) -> Vec<String> {
        contents
            .iter()
            .flat_map(|content| &content.parts)
            .filter_map(|part| match part {
                Part::FunctionResponse { id, .. } => id.clone(),
                _ => None,
            })
            .collect()
    }

    const SCREEN: &str = "data:image/png;base64,AQID";

    #[test]
    fn the_answers_to_a_computer_calls_actions_fold_into_one_output() {
        let checks = json!([{"id": "sc_1", "code": "malicious_instructions"}]);
        let contents = function_contents(
            json!({"type": "computer_call", "call_id": "call_cu", "actions": [],
                "pending_safety_checks": checks}),
            vec![
                function_response("call_cu", json!({"acknowledged_safety_checks": checks}), None),
                function_response("call_cu/0", json!("OK"), Some(ToolResultStatus::Succeeded)),
                function_response(
                    "call_cu/1",
                    json!({"error": "shortcuts need a supervisor"}),
                    Some(ToolResultStatus::Refused),
                ),
                function_response(
                    "call_cu/2",
                    json!("Not executed: an earlier computer action in this turn failed."),
                    Some(ToolResultStatus::NotRun),
                ),
                image_response("call_cu/screen"),
            ],
        );
        let (replay, stripped) = Replay::of(&contents).unwrap();

        // One answer, at the last response; the rest of the call's responses are left out.
        assert_eq!(left(&stripped), vec!["call_cu/screen".to_string()]);
        assert_eq!(
            replay.answer(Some("call_cu/screen")),
            Some(Some(&json!({"type": "computer_call_output", "call_id": "call_cu",
                "acknowledged_safety_checks": checks,
                "output": {"type": "computer_screenshot", "image_url": SCREEN}})))
        );
        for call in ["call_cu", "call_cu/0", "call_cu/3", "call_cu/screen"] {
            assert!(replay.replaces_call(Some(call)), "{call}");
        }
        assert!(!replay.replaces_call(Some("call_other/0")));
    }

    #[test]
    fn a_computer_call_answered_without_a_screenshot_takes_the_previous_one() {
        let mut contents = function_contents(
            json!({"type": "computer_call", "call_id": "call_1", "actions": []}),
            vec![image_response("call_1/screen")],
        );
        // The kill switch refused every call of the second computer call, the capture too.
        contents.extend(function_contents(
            json!({"type": "computer_call", "call_id": "call_2", "actions": []}),
            vec![
                function_response(
                    "call_2",
                    json!({"error": "frozen"}),
                    Some(ToolResultStatus::NotRun),
                ),
                function_response(
                    "call_2/screen",
                    json!({"error": "frozen"}),
                    Some(ToolResultStatus::NotRun),
                ),
            ],
        ));
        let (replay, _) = Replay::of(&contents).unwrap();
        assert_eq!(
            replay.answer(Some("call_2/screen")),
            Some(Some(&json!({"type": "computer_call_output", "call_id": "call_2",
                "output": {"type": "computer_screenshot", "image_url": SCREEN}})))
        );

        // With no screenshot anywhere in the history, OpenAI cannot be answered.
        let refused = Replay::of(&contents[2..]).err().expect("no screenshot to answer with");
        assert_eq!(refused.code, "model.openai_responses.computer_screenshot_required");
    }

    #[test]
    fn a_resumed_action_is_answered_once() {
        let contents = function_contents(
            json!({"type": "computer_call", "call_id": "call_cu", "actions": []}),
            vec![
                function_response(
                    "call_cu/0",
                    json!({"status": "pending"}),
                    Some(ToolResultStatus::Held),
                ),
                image_response("call_cu/screen"),
                // A later run resumed the held action once a person approved it.
                function_response("call_cu/0", json!("OK"), Some(ToolResultStatus::Succeeded)),
            ],
        );
        let (replay, stripped) = Replay::of(&contents).unwrap();
        assert_eq!(left(&stripped), vec!["call_cu/0".to_string()]);
        assert_eq!(
            replay.answer(Some("call_cu/0")).flatten().unwrap()["output"]["image_url"],
            SCREEN
        );
    }
}
