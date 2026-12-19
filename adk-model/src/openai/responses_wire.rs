//! Responses wire projections validate consumed fields, not echoed request schemas.
//!
//! Output items are projected one by one (OA-D1): an item type the converter maps is read
//! into the SDK's type, and every other item — a type async-openai does not know, or one the
//! converter keeps only for replay — is carried unchanged as an [`OpaqueItem`]. Request
//! placeholders ([`raw_input_item`], [`raw_tool`]) carry JSON the SDK's request types cannot
//! express, and [`splice_raw`] puts it in their place on every transport.

use adk_core::{AdkError, ErrorCategory, ErrorComponent, OpaqueItem};
use async_openai::types::responses::{
    FunctionTool, IncompleteDetails, InputItem, ItemReference, OutputItem, OutputStatus,
    Response as SdkResponse, ResponseStreamEvent, Status, Tool,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;

use super::parse;

/// The provider an opaque item is decoded under; a client with its own provider name renames
/// the items it returns, so they replay to it.
pub(in crate::openai) const PROVIDER: &str = "openai";

/// `incomplete_details.reason` values that end a response as a terminal state, not an error
/// (OA-D3): a steer, the persistent-reasoning deadline and the message limit. Calls the model
/// finished before the stop stand.
const SETTLED_REASONS: &[&str] = &["steered", "reasoning_deadline_exceeded", "max_messages"];

/// Failure codes of OpenAI's safety stops (OA-D4), which are final.
pub(in crate::openai) use crate::retry::POLICY_STOP_CODES;

/// Prefix of the ID of an input-item placeholder that carries an item verbatim.
const RAW_ITEM: &str = "x-adk-raw-item:";

/// Name of a function-tool placeholder whose description carries a tool declaration verbatim.
const RAW_TOOL: &str = "x-adk-raw-tool";

#[derive(Clone)]
pub(crate) struct Response {
    pub id: String,
    pub status: Status,
    pub output: Vec<ProjectedItem>,
    pub output_missing: bool,
    /// The `usage` object as received: counts are read from it leniently, so a `null` or
    /// missing count never fails the response.
    pub usage: Option<Value>,
    pub incomplete_details: Option<IncompleteDetails>,
    pub service_tier: Option<Value>,
    /// The model that served the response, which can be a dated snapshot of the one asked for.
    pub model: Option<String>,
    /// The cache comparison a request with `prompt_cache_options.comparison_response_id` asked
    /// for, as received.
    pub prompt_cache_diagnostics: Option<Value>,
}

impl From<&SdkResponse> for Response {
    fn from(response: &SdkResponse) -> Self {
        Self {
            id: response.id.clone(),
            status: response.status.clone(),
            output: response.output.iter().map(ProjectedItem::from_sdk).collect(),
            output_missing: false,
            usage: response.usage.as_ref().and_then(|usage| serde_json::to_value(usage).ok()),
            incomplete_details: response.incomplete_details.clone(),
            service_tier: response.service_tier.and_then(|tier| serde_json::to_value(tier).ok()),
            model: Some(response.model.clone()),
            prompt_cache_diagnostics: None,
        }
    }
}

/// One Responses output item: read into the SDK's type when the converter maps that type, or
/// carried unchanged as an opaque item that replays as it arrived.
#[derive(Clone, Debug)]
pub(crate) enum ProjectedItem {
    Known(OutputItem),
    Opaque(OpaqueItem),
}

impl ProjectedItem {
    /// The SDK item, when the item is projected onto one.
    pub(crate) fn known(&self) -> Option<&OutputItem> {
        match self {
            Self::Known(item) => Some(item),
            Self::Opaque(_) => None,
        }
    }

    fn from_sdk(item: &OutputItem) -> Self {
        let Ok(value) = serde_json::to_value(item) else {
            return Self::Known(item.clone());
        };
        match value.get("type").and_then(Value::as_str) {
            Some(kind) if matches!(decoding(kind, &value), Decoding::Opaque) => {
                Self::Opaque(OpaqueItem::new(PROVIDER, kind, value.clone()))
            }
            _ => Self::Known(item.clone()),
        }
    }
}

/// How an output item of a given type is read.
enum Decoding {
    /// Read into the SDK's type, and an item that does not read fails the response: it
    /// carries the answer, a call or reasoning.
    Strict,
    /// Read into the SDK's type, or kept opaque when it does not read, such as an MCP call
    /// carrying a typed error object (OA-D2).
    Tolerant,
    /// Kept opaque.
    Opaque,
}

fn decoding(kind: &str, item: &Value) -> Decoding {
    match kind {
        // A message in another role than the assistant's is not an answer the model gave.
        "message"
            if item.get("role").and_then(Value::as_str).is_some_and(|role| role != "assistant") =>
        {
            Decoding::Opaque
        }
        "message" | "function_call" | "custom_tool_call" | "reasoning" => Decoding::Strict,
        "web_search_call"
        | "file_search_call"
        | "computer_call"
        | "image_generation_call"
        | "code_interpreter_call"
        | "local_shell_call"
        | "shell_call"
        | "shell_call_output"
        | "apply_patch_call"
        | "apply_patch_call_output"
        | "mcp_call"
        | "mcp_list_tools"
        | "mcp_approval_request" => Decoding::Tolerant,
        _ => Decoding::Opaque,
    }
}

/// Projects one output item, as [`ProjectedItem`] describes.
///
/// # Errors
///
/// Returns the decode error of an item without a string `type`, or of a message, call or
/// reasoning item that does not read into the SDK's type.
pub(in crate::openai) fn project_item(value: Value) -> Result<ProjectedItem, serde_json::Error> {
    let Kind { r#type: kind } = Kind::deserialize(&value)?;
    match decoding(&kind, &value) {
        Decoding::Opaque => Ok(ProjectedItem::Opaque(OpaqueItem::new(PROVIDER, kind, value))),
        Decoding::Strict => OutputItem::deserialize(&value).map(ProjectedItem::Known),
        Decoding::Tolerant => match OutputItem::deserialize(&value) {
            Ok(item) => Ok(ProjectedItem::Known(item)),
            Err(_) => {
                tracing::debug!(item.kind = %kind, "kept an unreadable tool item opaque");
                Ok(ProjectedItem::Opaque(OpaqueItem::new(PROVIDER, kind, value)))
            }
        },
    }
}

/// An input item the SDK's request types cannot express, such as an opaque item replayed
/// unchanged; [`splice_raw`] puts `item` in its place in the serialized request.
pub(in crate::openai) fn raw_input_item(item: &Value) -> InputItem {
    InputItem::ItemReference(ItemReference { r#type: None, id: format!("{RAW_ITEM}{item}") })
}

/// A tool declaration sent verbatim (OA-D13); [`splice_raw`] puts `tool` in its place in the
/// serialized request.
pub(in crate::openai) fn raw_tool(tool: &Value) -> Tool {
    Tool::Function(FunctionTool {
        name: RAW_TOOL.to_string(),
        description: Some(tool.to_string()),
        parameters: None,
        strict: None,
        defer_loading: None,
    })
}

/// Replaces each [`raw_input_item`] and [`raw_tool`] placeholder in a serialized request with
/// the JSON it carries, and returns whether it replaced any.
pub(in crate::openai) fn splice_raw(body: &mut Value) -> bool {
    let mut spliced = false;
    if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
        for item in items {
            let raw = item
                .as_object()
                .filter(|fields| fields.len() == 1)
                .and_then(|fields| fields.get("id"))
                .and_then(Value::as_str)
                .and_then(|id| id.strip_prefix(RAW_ITEM))
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            if let Some(raw) = raw {
                *item = raw;
                spliced = true;
            }
        }
    }
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if tool.get("type").and_then(Value::as_str) != Some("function")
                || tool.get("name").and_then(Value::as_str) != Some(RAW_TOOL)
            {
                continue;
            }
            let raw = tool
                .get("description")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            if let Some(raw) = raw {
                *tool = raw;
                spliced = true;
            }
        }
    }
    spliced
}

/// The policy stop for a failure OpenAI reports under `policy` (OA-D4): final, never retried.
pub(in crate::openai) fn policy_stop(policy: &str) -> AdkError {
    let error = AdkError::policy_stop(
        "openai-responses",
        policy,
        format!(
            "OpenAI Responses stopped the request under its {policy} safety policy; a policy \
             stop is final, so review the request with an operator before sending it again"
        ),
    );
    crate::error_metadata::with_code(error, Some(policy))
}

pub(in crate::openai) enum Event {
    Activity,
    Content(Box<ResponseStreamEvent>),
    /// A finished output item the converter carries opaque, at its index in the output.
    OpaqueItemDone {
        output_index: u32,
        item: Box<OpaqueItem>,
    },
    Terminal(Box<Response>),
}

fn decode<T: DeserializeOwned>(
    value: Value,
    body: &Value,
    layer: parse::Layer,
) -> Result<T, AdkError> {
    serde_json::from_value(value).map_err(|error| parse::error(&error, &body.to_string(), layer))
}

#[derive(Deserialize)]
struct Kind {
    r#type: String,
}

#[derive(Deserialize)]
struct Identity {
    id: String,
}

#[derive(Deserialize)]
struct Lifecycle {
    response: Identity,
}

struct Failure {
    code: Option<String>,
    kind: Option<String>,
}

impl Failure {
    fn from_value(value: &Value) -> Self {
        Self {
            code: value.get("code").and_then(Value::as_str).map(str::to_owned),
            kind: value.get("type").and_then(Value::as_str).map(str::to_owned),
        }
    }
}

#[derive(Deserialize)]
struct Header {
    status: Status,
}

#[derive(Deserialize)]
struct Position {
    output_index: u32,
}

/// A response body before its output items are projected.
#[derive(Deserialize)]
struct Envelope {
    id: String,
    status: Status,
    #[serde(default)]
    output: Vec<Value>,
    usage: Option<Value>,
    incomplete_details: Option<IncompleteDetails>,
    service_tier: Option<Value>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    prompt_cache_diagnostics: Option<Value>,
}

pub(in crate::openai) fn event(value: Value) -> Result<Event, AdkError> {
    let kind: Kind = decode(value.clone(), &value, parse::Layer::StreamEvent)?;
    match kind.r#type.as_str() {
        "response.created" | "response.in_progress" | "response.queued" => {
            let lifecycle: Lifecycle = decode(value.clone(), &value, parse::Layer::StreamEvent)?;
            if lifecycle.response.id.is_empty() {
                return Err(invalid("invalid_identity", "OpenAI Responses identity is empty"));
            }
            Ok(Event::Activity)
        }
        "response.completed" | "response.done" | "response.incomplete" => {
            let projected = response(
                value.get("response").cloned().unwrap_or(Value::Null),
                &value,
                parse::Layer::StreamEvent,
            )?;
            if kind.r#type == "response.incomplete" && projected.status != Status::Incomplete {
                return Err(invalid(
                    "invalid_terminal",
                    "OpenAI Responses terminal status conflicts",
                ));
            }
            Ok(Event::Terminal(Box::new(projected)))
        }
        "response.failed" => {
            // A failure is not a successful response: identity, output, and status
            // fields are not needed to classify its error.
            let failure =
                Failure::from_value(value.pointer("/response/error").unwrap_or(&Value::Null));
            Err(stream_error(Some(&failure)))
        }
        "response.cancelled" | "response.canceled" => {
            Err(invalid("cancelled", "OpenAI Responses generation was cancelled"))
        }
        "error" => {
            let failure = Failure::from_value(value.get("error").unwrap_or(&value));
            Err(stream_error(Some(&failure)))
        }
        "response.output_item.added" | "response.output_item.done" => {
            if let Some(Ok(ProjectedItem::Opaque(item))) =
                value.get("item").cloned().map(project_item)
            {
                let position: Position = decode(value.clone(), &value, parse::Layer::StreamEvent)?;
                return Ok(if kind.r#type == "response.output_item.done" {
                    Event::OpaqueItemDone {
                        output_index: position.output_index,
                        item: Box::new(item),
                    }
                } else {
                    Event::Activity
                });
            }
            decode(value.clone(), &value, parse::Layer::StreamEvent)
                .map(|event| Event::Content(Box::new(event)))
        }
        "response.output_text.delta"
        | "response.output_text.done"
        | "response.content_part.added"
        | "response.content_part.done"
        | "response.refusal.delta"
        | "response.refusal.done"
        | "response.reasoning_summary_text.delta"
        | "response.reasoning_summary_text.done"
        | "response.reasoning_summary_part.added"
        | "response.reasoning_summary_part.done"
        | "response.reasoning_text.delta"
        | "response.reasoning_text.done"
        | "response.function_call_arguments.delta"
        | "response.function_call_arguments.done"
        | "response.custom_tool_call_input.delta"
        | "response.custom_tool_call_input.done" => {
            decode(value.clone(), &value, parse::Layer::StreamEvent)
                .map(|event| Event::Content(Box::new(event)))
        }
        // Preserve forward compatibility for unknown top-level event types.
        // A terminal response remains mandatory and its output is projected item by item.
        _ => Ok(Event::Activity),
    }
}

/// Projects a response body without validating its terminal state.
///
/// # Errors
///
/// Returns a parse error when the envelope does not read or an output item fails
/// [`project_item`].
pub(in crate::openai) fn project(
    value: Value,
    body: &Value,
    layer: parse::Layer,
) -> Result<Response, AdkError> {
    let envelope: Envelope = decode(value, body, layer)?;
    let output = envelope
        .output
        .into_iter()
        .map(project_item)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| parse::error(&error, &body.to_string(), layer))?;
    Ok(Response {
        id: envelope.id,
        status: envelope.status,
        output,
        output_missing: false,
        usage: envelope.usage,
        incomplete_details: envelope.incomplete_details,
        service_tier: envelope.service_tier,
        model: envelope.model.filter(|model| !model.is_empty()),
        prompt_cache_diagnostics: envelope
            .prompt_cache_diagnostics
            .filter(|value| !value.is_null()),
    })
}

pub(in crate::openai) fn response(
    value: Value,
    body: &Value,
    layer: parse::Layer,
) -> Result<Response, AdkError> {
    let header: Header = decode(value.clone(), body, layer)?;
    if header.status == Status::Failed {
        let failure = Failure::from_value(value.get("error").unwrap_or(&Value::Null));
        return Err(stream_error(Some(&failure)));
    }
    let output_missing = value.get("output").is_none();
    if output_missing && !matches!(layer, parse::Layer::StreamEvent) {
        return Err(parse::error(
            &<serde_json::Error as serde::de::Error>::missing_field("output"),
            &body.to_string(),
            layer,
        ));
    }
    let mut projected = project(value, body, layer)?;
    projected.output_missing = output_missing;
    validate(&projected)?;
    Ok(projected)
}

/// Projects the body of a `background: true` submission, which the API answers before the
/// generation finishes.
///
/// A `queued` or `in_progress` body is returned unvalidated, apart from its identity, so the
/// caller can poll it with [`super::OpenAIResponsesClient::poll_response`]; any other status
/// is validated as a terminal response by [`response`].
pub(in crate::openai) fn background_response(
    value: Value,
    body: &Value,
    layer: parse::Layer,
) -> Result<Response, AdkError> {
    let header: Header = decode(value.clone(), body, layer)?;
    if !is_pending(&header.status) {
        return response(value, body, layer);
    }
    let projected = project(value, body, layer)?;
    if projected.id.is_empty() {
        return Err(invalid("invalid_identity", "OpenAI Responses identity is empty"));
    }
    Ok(projected)
}

/// Whether `status` means a background generation has not finished yet.
pub(in crate::openai) fn is_pending(status: &Status) -> bool {
    match status {
        Status::Queued | Status::InProgress => true,
        Status::Completed | Status::Failed | Status::Cancelled | Status::Incomplete => false,
    }
}

pub(in crate::openai) fn finalized_call(item: &OutputItem) -> Option<&str> {
    match item {
        OutputItem::FunctionCall(call)
            if !call.call_id.is_empty()
                && !call.name.is_empty()
                && call.status.as_ref().is_none_or(|status| *status == OutputStatus::Completed)
                && super::super::convert::decode_tool_call_arguments(Some(&Value::String(
                    call.arguments.clone(),
                )))
                .is_ok() =>
        {
            Some(&call.call_id)
        }
        OutputItem::CustomToolCall(call) if !call.call_id.is_empty() && !call.name.is_empty() => {
            Some(&call.call_id)
        }
        _ => None,
    }
}

/// Whether `response` ended `incomplete` for one of `reasons`.
fn incomplete_for(response: &Response, reasons: &[&str]) -> bool {
    response.status == Status::Incomplete
        && response
            .incomplete_details
            .as_ref()
            .is_some_and(|details| reasons.contains(&details.reason.as_str()))
}

pub(crate) fn validate(response: &Response) -> Result<(), AdkError> {
    if response.id.is_empty() {
        return Err(invalid("invalid_identity", "OpenAI Responses identity is empty"));
    }
    let settled = incomplete_for(response, SETTLED_REASONS);
    let calls_stand = response.status == Status::Completed || settled;
    let mut calls = std::collections::HashSet::new();
    for item in response.output.iter().filter_map(ProjectedItem::known) {
        let (call_id, name, unfinished) = match item {
            OutputItem::FunctionCall(call) => (
                &call.call_id,
                &call.name,
                call.status.as_ref().is_some_and(|status| *status != OutputStatus::Completed),
            ),
            OutputItem::CustomToolCall(call) => (&call.call_id, &call.name, false),
            _ => continue,
        };
        if call_id.is_empty() || name.is_empty() || !calls.insert(call_id) {
            return Err(invalid("invalid_identity", "OpenAI Responses tool identity is ambiguous"));
        }
        if !calls_stand || unfinished {
            return Err(invalid("invalid_terminal", "OpenAI Responses tool call is unfinished"));
        }
    }
    match response.status {
        Status::Completed => Ok(()),
        Status::Incomplete
            if settled || incomplete_for(response, &["max_output_tokens", "content_filter"]) =>
        {
            Ok(())
        }
        Status::Incomplete => {
            Err(invalid("incomplete", "OpenAI Responses generation is incomplete"))
        }
        Status::Failed => Err(stream_error(None)),
        Status::Cancelled => Err(invalid("cancelled", "OpenAI Responses generation was cancelled")),
        Status::InProgress | Status::Queued => {
            Err(invalid("invalid_terminal", "OpenAI Responses generation has not completed"))
        }
    }
}

pub(in crate::openai) fn unfinished() -> AdkError {
    invalid("unfinished_stream", "OpenAI Responses stream ended before completion")
}

pub(in crate::openai) fn missing_output() -> AdkError {
    invalid("invalid_terminal", "OpenAI Responses terminal output is missing")
}

/// OpenAI's documented `response.error.code` values, also shared with WebSocket handling.
/// Compatible generation failures are classified separately in `stream_error`; arbitrary
/// provider codes are free text and can echo request content.
pub(in crate::openai) const DOCUMENTED_ERROR_CODES: &[&str] = &[
    "server_error",
    "rate_limit_exceeded",
    "invalid_prompt",
    "vector_store_timeout",
    "invalid_image",
    "invalid_image_format",
    "invalid_base64_image",
    "invalid_image_url",
    "image_too_large",
    "image_too_small",
    "image_parse_error",
    "image_content_policy_violation",
    "invalid_image_mode",
    "image_file_too_large",
    "unsupported_image_media_type",
    "empty_image_file",
    "failed_to_download_image",
    "image_file_not_found",
];

fn stream_error(failure: Option<&Failure>) -> AdkError {
    // A safety stop can arrive mid-stream; it is final whatever else the failure says.
    if let Some(policy) = failure
        .into_iter()
        .flat_map(|failure| [failure.code.as_deref(), failure.kind.as_deref()])
        .flatten()
        .find(|code| POLICY_STOP_CODES.contains(code))
    {
        return policy_stop(policy);
    }
    // Classification uses recognized codes and types. Preserve a provider's own
    // code separately so embedding applications can apply their existing policy.
    let recognized = failure
        .into_iter()
        .flat_map(|failure| [failure.code.as_deref(), failure.kind.as_deref()])
        .flatten()
        .find_map(|code| {
            let category = match code {
                "rate_limit_exceeded" => ErrorCategory::RateLimited,
                "server_error" => ErrorCategory::Unavailable,
                "vector_store_timeout" | "stream_timeout" => ErrorCategory::Timeout,
                "invalid_api_key" | "authentication_error" => ErrorCategory::Unauthorized,
                "permission_error" => ErrorCategory::Forbidden,
                quota if crate::error_metadata::is_quota_exhausted(quota) => {
                    ErrorCategory::ResourceExhausted
                }
                "context_length_exceeded"
                | "content_policy_violation"
                | "invalid_request_error" => ErrorCategory::InvalidInput,
                known if DOCUMENTED_ERROR_CODES.contains(&known) => ErrorCategory::InvalidInput,
                _ => return None,
            };
            Some((Some(code), category))
        });
    let (code, category) = recognized.unwrap_or((None, ErrorCategory::Unavailable));
    let message = match code {
        Some(code) => format!("OpenAI Responses generation failed: {code}"),
        None => "OpenAI Responses generation failed".to_string(),
    };
    let error = AdkError::new(
        ErrorComponent::Model,
        category,
        "model.openai_responses.response_failed",
        message,
    )
    .with_provider("openai-responses");
    let error =
        crate::error_metadata::classify_quota(error, category == ErrorCategory::ResourceExhausted);
    crate::error_metadata::with_first_code(
        error,
        [failure.and_then(|failure| failure.code.as_deref()), code],
    )
}

fn invalid(cause: &'static str, message: &'static str) -> AdkError {
    let code = match cause {
        "cancelled" => "model.openai_responses.cancelled",
        "incomplete" => "model.openai_responses.incomplete",
        "invalid_identity" => "model.openai_responses.invalid_identity",
        "invalid_terminal" => "model.openai_responses.invalid_terminal",
        "unfinished_stream" => "model.openai_responses.unfinished_stream",
        _ => "model.openai_responses.unsupported_event",
    };
    let category =
        if cause == "cancelled" { ErrorCategory::Cancelled } else { ErrorCategory::Internal };
    AdkError::new(ErrorComponent::Model, category, code, message).with_provider("openai-responses")
}
