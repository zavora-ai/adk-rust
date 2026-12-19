//! Type conversion utilities for DeepSeek API.

use crate::attachment;
use adk_core::{
    AdkError, BuiltinToolUse, CitationMetadata, CitationSource, Content, FinishReason, LlmResponse,
    OpaqueItem, Part, UsageMetadata,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// DeepSeek chat message.
#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: Option<String>,
    #[serde(skip)]
    pub content_parts: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Reasoning content from thinking mode (only in responses).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    /// What the safety check blocked, when it blocked the reply (only in responses).
    #[serde(default)]
    pub refusal: Option<String>,
    /// The conversation title a request with `title` enabled asked for (only in responses).
    #[serde(default)]
    pub title: Option<String>,
    /// The steps DeepSeek's hosted web tools took, sent back unchanged in history.
    #[serde(default)]
    pub server_tool_calls: Option<Value>,
    /// The `url_citation` annotations of a hosted-tool answer (only in responses).
    #[serde(default)]
    pub annotations: Option<Vec<Value>>,
}

impl Serialize for Message {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", &self.role)?;
        if let Some(parts) = &self.content_parts {
            map.serialize_entry("content", parts)?;
        } else {
            map.serialize_entry("content", &self.content)?;
        }
        if let Some(name) = &self.name {
            map.serialize_entry("name", name)?;
        }
        if let Some(calls) = &self.tool_calls {
            map.serialize_entry("tool_calls", calls)?;
        }
        if let Some(id) = &self.tool_call_id {
            map.serialize_entry("tool_call_id", id)?;
        }
        if let Some(reasoning) = &self.reasoning_content {
            map.serialize_entry("reasoning_content", reasoning)?;
        }
        if let Some(steps) = &self.server_tool_calls {
            map.serialize_entry("server_tool_calls", steps)?;
        }
        map.end()
    }
}

/// Tool call in a message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: FunctionCall,
}

/// Function call details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// Tool definition for DeepSeek: a function, or one of the hosted web tools, which carries
/// its type and nothing else.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    #[serde(rename = "type")]
    pub tool_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<FunctionDef>,
    /// The name the request declares the tool under, which `ToolChoice::Only` names.
    #[serde(skip)]
    pub name: String,
}

/// The hosted web tools DeepSeek serves on Chat Completions
/// (<https://api-docs.deepseek.com/guides/web_tools>).
pub const HOSTED_WEB_TOOLS: [&str; 2] = ["deepseek_web_search", "deepseek_read_url"];
/// A hosted web tool this client does not know, or one sent to a model that does not serve it.
pub const HOSTED_TOOL_UNSUPPORTED: &str = "model.deepseek.hosted_tool_unsupported";
/// A hosted web tool declared with an option; DeepSeek documents none.
const HOSTED_TOOL_OPTION: &str = "model.deepseek.hosted_tool_option";
/// A hosted web tool declared twice, which DeepSeek answers with HTTP 400.
const DUPLICATE_HOSTED_TOOL: &str = "model.deepseek.duplicate_hosted_tool";
/// The history item that carries a response's `server_tool_calls`.
const SERVER_TOOL_CALLS: &str = "server_tool_calls";

/// Function definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    /// When `true` (beta), the model strictly follows the JSON schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// DeepSeek chat completion request.
#[derive(Debug, Clone, Serialize)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
    /// Thinking mode configuration (`{"type": "enabled"}` or `{"type": "disabled"}`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,
    /// Reasoning effort level (`"low"`, `"high"` or `"max"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Stop sequences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
    /// `none`, `auto`, `required` or `{"type": "function", "function": {"name": ...}}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    /// `{"level": "low" | "high"}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_check: Option<Value>,
    /// `{"enabled": true}` asks for a conversation title in `message.title`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Value>,
    /// The end user, for DeepSeek's safety review and KV-cache isolation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

/// Response format configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseFormat {
    #[serde(rename = "type")]
    pub format_type: String,
}

/// Thinking mode configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThinkingConfig {
    #[serde(rename = "type")]
    pub thinking_type: String,
}

impl ThinkingConfig {
    /// Create a thinking config that enables chain-of-thought reasoning.
    pub fn enabled() -> Self {
        Self { thinking_type: "enabled".to_string() }
    }

    /// Create a thinking config that explicitly disables thinking.
    pub fn disabled() -> Self {
        Self { thinking_type: "disabled".to_string() }
    }
}

/// DeepSeek chat completion response.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatCompletionResponse {
    /// Response ID (used for API tracking).
    #[serde(rename = "id")]
    pub _id: String,
    /// Object type (always "chat.completion").
    #[serde(rename = "object")]
    pub _object: String,
    /// Unix timestamp of creation.
    #[serde(rename = "created")]
    pub _created: u64,
    /// Model used for completion.
    #[serde(rename = "model")]
    pub _model: String,
    pub choices: Vec<Choice>,
    /// The `usage` object as received; counts are read from it leniently.
    #[serde(default)]
    pub usage: Option<Value>,
}

/// Response choice.
#[derive(Debug, Clone, Deserialize)]
pub struct Choice {
    /// Choice index in multi-choice responses.
    #[serde(rename = "index")]
    pub _index: u32,
    pub message: Option<Message>,
    pub delta: Option<DeltaMessage>,
    pub finish_reason: Option<String>,
}

/// Streaming delta message.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct DeltaMessage {
    /// Role in the message (assistant, etc.).
    #[serde(default, rename = "role")]
    pub _role: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<DeltaToolCall>>,
    /// What the safety check blocked, when it blocked the reply.
    #[serde(default)]
    pub refusal: Option<String>,
}

/// Streaming delta tool call.
#[derive(Debug, Clone, Deserialize)]
pub struct DeltaToolCall {
    pub index: u32,
    #[serde(default)]
    pub id: Option<String>,
    /// Tool call type (always "function").
    #[serde(rename = "type", default)]
    pub _call_type: Option<String>,
    #[serde(default)]
    pub function: Option<DeltaFunction>,
}

/// Streaming delta function.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct DeltaFunction {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

/// Normalizes a DeepSeek `usage` object, keeping it as received. DeepSeek reports cache hits
/// as `prompt_cache_hit_tokens` and may report `reasoning_tokens` at the top level; a `null`
/// or missing count never fails the response.
pub fn usage(u: &Value) -> Option<UsageMetadata> {
    use crate::usage_json::count;
    let mut meta = crate::usage_json::chat_completions(u)?;
    meta.thinking_token_count = count(u, "/reasoning_tokens").or(meta.thinking_token_count);
    // Cache misses are ordinary input, not separately billed cache writes.
    meta.cache_read_input_token_count =
        count(u, "/prompt_cache_hit_tokens").or(meta.cache_read_input_token_count);
    // The hosted web tools' calls; DeepSeek bills their tokens, not the calls.
    meta.builtin_tool_uses = [
        ("tool_search", "web_search"),
        ("tool_fetch", "web_fetch"),
        ("tool_image_search", "image_search"),
    ]
    .into_iter()
    .filter_map(|(field, kind)| {
        let uses = count(u, &format!("/server_tool_use/{field}"))?;
        u32::try_from(uses)
            .ok()
            .filter(|uses| *uses > 0)
            .map(|uses| BuiltinToolUse::new(kind, uses))
    })
    .collect();
    Some(meta)
}

/// Builds a system message carrying `text`.
pub fn system_message(text: impl Into<String>) -> Message {
    Message {
        role: "system".to_string(),
        content: Some(text.into()),
        content_parts: None,
        name: None,
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        refusal: None,
        title: None,
        server_tool_calls: None,
        annotations: None,
    }
}

/// The `finish_reason` DeepSeek sends when it stops a generation for lack of server capacity.
pub const INSUFFICIENT_SYSTEM_RESOURCE: &str = "insufficient_system_resource";
/// The `finish_reason` DeepSeek sends when a generation was aborted partway.
pub const ABORTED: &str = "aborted";

/// The ADK finish reason of a DeepSeek `finish_reason`.
///
/// `aborted` is `Other`, and its response is also marked interrupted;
/// `insufficient_system_resource` never reaches a response, since the client fails it as a
/// retryable error.
pub fn finish_reason(reason: &str) -> FinishReason {
    match reason {
        "stop" | "tool_calls" => FinishReason::Stop,
        "length" => FinishReason::MaxTokens,
        "content_filter" => FinishReason::Safety,
        _ => FinishReason::Other,
    }
}

/// An `image_url` part carrying `data` as a data URL, for the image types DeepSeek reads.
fn image_url_part(mime_type: &str, data: &[u8]) -> Option<Value> {
    matches!(mime_type, "image/png" | "image/jpeg" | "image/gif" | "image/webp").then(|| {
        serde_json::json!({
            "type": "image_url",
            "image_url": {"url": format!("data:{mime_type};base64,{}", attachment::encode_base64(data))}
        })
    })
}

/// Convert one ADK content to the DeepSeek messages that carry it.
///
/// A content holding function responses becomes one `tool` message per response, in order,
/// followed by a user message with any other parts; every other content is one message.
/// With `images_beyond_user`, for models that take images in `tool` and `system` messages,
/// the images a tool returned follow its result inside its `tool` message.
pub fn content_to_messages(content: &Content, images_beyond_user: bool) -> Vec<Message> {
    if matches!(content.role.as_str(), "user" | "function" | "tool")
        && let Some((responses, rest)) = crate::tool_result::split_function_responses(content)
    {
        let mut messages: Vec<Message> = responses
            .into_iter()
            .map(|(id, response)| {
                let text = crate::tool_result::serialize_tool_result(&response.response);
                let images: Vec<Value> = if images_beyond_user {
                    response
                        .inline_data
                        .iter()
                        .filter_map(|data| image_url_part(&data.mime_type, &data.data))
                        .collect()
                } else {
                    Vec::new()
                };
                let content_parts = (!images.is_empty()).then(|| {
                    std::iter::once(serde_json::json!({"type": "text", "text": text}))
                        .chain(images)
                        .collect()
                });
                Message {
                    role: "tool".to_string(),
                    content: Some(text),
                    content_parts,
                    name: None,
                    tool_calls: None,
                    tool_call_id: id.map(str::to_string),
                    reasoning_content: None,
                    refusal: None,
                    title: None,
                    server_tool_calls: None,
                    annotations: None,
                }
            })
            .collect();
        messages.extend(rest.map(|rest| content_to_message(&rest, images_beyond_user)));
        return messages;
    }
    vec![content_to_message(content, images_beyond_user)]
}

/// Convert ADK Content to DeepSeek Message.
///
/// Images become `image_url` parts in a user message, and also in a `system` or `tool`
/// message when `images_beyond_user` is set; otherwise they are described in text.
pub fn content_to_message(content: &Content, images_beyond_user: bool) -> Message {
    let role = match content.role.as_str() {
        "model" | "assistant" => "assistant",
        "user" => "user",
        "system" => "system",
        "tool" | "function" => "tool", // DeepSeek uses "tool" for function responses
        other => other,
    };

    let mut text_parts = Vec::new();
    let mut reasoning_parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut tool_call_id = None;
    let mut content_parts = Vec::new();
    let mut has_image = false;
    let mut server_tool_calls = None;
    // DeepSeek refuses images in assistant messages with HTTP 400.
    let takes_images = role == "user" || (images_beyond_user && matches!(role, "system" | "tool"));

    for part in &content.parts {
        let previous = text_parts.len();
        match part {
            Part::Text { text } => text_parts.push(text.clone()),
            Part::FunctionCall { name, args, id, .. } => {
                tool_calls.push(ToolCall {
                    id: id.clone().unwrap_or_else(|| format!("call_{}", tool_calls.len())),
                    call_type: "function".to_string(),
                    function: FunctionCall {
                        name: name.clone(),
                        arguments: serde_json::to_string(args).unwrap_or_default(),
                    },
                });
            }
            Part::FunctionResponse { function_response, id, .. } => {
                // Tool response - set tool_call_id and content
                tool_call_id = id.clone();
                text_parts
                    .push(crate::tool_result::serialize_tool_result(&function_response.response));
            }
            Part::InlineData { mime_type, data, .. } => {
                let image = if takes_images { image_url_part(mime_type, data) } else { None };
                match image {
                    Some(image) => {
                        has_image = true;
                        content_parts.push(image);
                    }
                    None => text_parts.push(attachment::inline_attachment_to_text(mime_type, data)),
                }
            }
            // A Files API ID is sent by reference: an image inside `file`, a document beside it.
            Part::FileData { mime_type, file_uri, .. }
                if takes_images && file_uri.starts_with("file-") =>
            {
                has_image = true;
                content_parts.push(if mime_type.starts_with("image/") {
                    serde_json::json!({"type": "file", "file": {"file_id": file_uri}})
                } else {
                    serde_json::json!({"type": "file", "file_id": file_uri})
                });
            }
            Part::FileData { mime_type, file_uri, .. } => {
                text_parts.push(attachment::file_attachment_to_text(mime_type, file_uri));
            }
            Part::Thinking { thinking, .. } => {
                reasoning_parts.push(thinking.clone());
            }
            // The hosted web tools' steps go back unchanged on the assistant message, each read
            // page's `signature` with them; other server-side parts are other providers'.
            Part::ServerToolCall { .. } if role == "assistant" => {
                if let Some(item) = OpaqueItem::from_part(part).filter(|item| {
                    item.provider == "deepseek" && item.item_type == SERVER_TOOL_CALLS
                }) {
                    server_tool_calls = Some(item.payload);
                }
            }
            Part::ServerToolCall { .. } | Part::ServerToolResponse { .. } => {}
            // Embedded resources: text → text; blob → inline-bytes text representation.
            Part::EmbeddedResource { resource } => match resource {
                adk_core::EmbeddedResource::Text(text) => text_parts.push(text.text.clone()),
                adk_core::EmbeddedResource::Blob(blob) => {
                    let mime_type = blob.mime_type.as_deref().unwrap_or("application/octet-stream");
                    text_parts.push(attachment::inline_attachment_to_text(mime_type, &blob.data));
                }
            },
        }
        content_parts.extend(
            text_parts[previous..]
                .iter()
                .map(|text| serde_json::json!({"type":"text", "text":text})),
        );
    }

    // Interrupted calls and cross-provider histories may retain only thinking.
    // DeepSeek rejects an assistant with neither content nor tool_calls; an
    // explicit empty string preserves the reasoning without inventing an answer.
    let content_str = if text_parts.is_empty() {
        (role == "assistant" && tool_calls.is_empty()).then(String::new)
    } else {
        Some(text_parts.join("\n"))
    };
    let reasoning_content =
        if reasoning_parts.is_empty() { None } else { Some(reasoning_parts.join("\n")) };

    Message {
        role: role.to_string(),
        content: content_str,
        content_parts: has_image.then_some(content_parts),
        name: None,
        tool_calls: if tool_calls.is_empty() { None } else { Some(tool_calls) },
        tool_call_id,
        reasoning_content,
        refusal: None,
        title: None,
        server_tool_calls,
        annotations: None,
    }
}

/// Reasoning that the terminal chunk still owes the consumer.
///
/// With thinking enabled, each `reasoning_content` delta is yielded as a
/// partial `Part::Thinking` while it arrives, so the terminal chunk must not
/// replay `buffer`. With thinking disabled the deltas are buffered and never
/// yielded, so the terminal chunk is the only place they can surface.
///
/// # Example
///
/// ```rust,ignore
/// // thinking enabled: already streamed, nothing left to emit
/// assert!(pending_reasoning(&mut buffer, true).is_none());
/// ```
pub fn pending_reasoning(buffer: &mut String, thinking_enabled: bool) -> Option<String> {
    if thinking_enabled || buffer.is_empty() {
        return None;
    }
    Some(std::mem::take(buffer))
}

/// Parts the terminal chunk of a stream contributes, on top of everything its
/// earlier chunks already yielded.
///
/// ADK accumulates the parts of *every* chunk it receives, partial ones
/// included, so each piece of a response must be emitted exactly once across
/// the stream. The terminal chunk therefore carries only its own `delta` —
/// plus any reasoning that was buffered but never streamed.
///
/// # Example
///
/// ```rust,ignore
/// // The usual DeepSeek finish chunk has an empty delta and contributes nothing.
/// assert!(final_chunk_parts(None, &mut String::new(), false).is_empty());
/// ```
pub fn final_chunk_parts(
    delta: Option<&DeltaMessage>,
    reasoning_buffer: &mut String,
    thinking_enabled: bool,
) -> Vec<Part> {
    let mut parts = Vec::new();
    if let Some(thinking) = pending_reasoning(reasoning_buffer, thinking_enabled) {
        parts.push(Part::Thinking { thinking, signature: None });
    }
    if let Some(text) = delta.and_then(|d| d.content.as_deref())
        && !text.is_empty()
    {
        parts.push(Part::Text { text: text.to_string() });
    }
    parts
}

/// Convert ADK tools to DeepSeek tools.
///
/// When `strict` is `true`, each function definition includes `"strict": true` for the beta
/// strict tool mode. A declaration carrying `x-adk-deepseek-tool` is one of the hosted web
/// tools and is sent as its type alone.
///
/// # Errors
///
/// Returns `model.deepseek.hosted_tool_unsupported` for a hosted type outside
/// [`HOSTED_WEB_TOOLS`], `model.deepseek.hosted_tool_option` for a hosted declaration with
/// any field besides `type`, and `model.deepseek.duplicate_hosted_tool` for a hosted type
/// declared twice; DeepSeek answers the last two with HTTP 400.
pub fn convert_tools(
    tools: &adk_core::ToolDeclarations,
    strict: bool,
) -> Result<Vec<Tool>, AdkError> {
    let mut converted: Vec<Tool> = Vec::new();
    for tool in tools.values() {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            continue;
        };
        if let Some(hosted) = tool.get("x-adk-deepseek-tool") {
            let hosted_type = hosted
                .get("type")
                .and_then(Value::as_str)
                .filter(|hosted_type| HOSTED_WEB_TOOLS.contains(hosted_type))
                .ok_or_else(|| {
                    super::client::refused(
                        HOSTED_TOOL_UNSUPPORTED,
                        format!(
                            "`{name}` declares the DeepSeek hosted tool {hosted}, and Chat \
                             Completions hosts deepseek_web_search and deepseek_read_url only"
                        ),
                    )
                })?;
            if let Some(option) = hosted
                .as_object()
                .into_iter()
                .flat_map(|fields| fields.keys())
                .find(|key| *key != "type")
            {
                return Err(super::client::refused(
                    HOSTED_TOOL_OPTION,
                    format!(
                        "DeepSeek's hosted {hosted_type} takes no options, and returns HTTP 400 \
                         for allowed_domains, blocked_domains and user_location; remove \
                         `{option}` from `{name}`"
                    ),
                ));
            }
            if let Some(first) = converted.iter().find(|tool| tool.tool_type == hosted_type) {
                return Err(super::client::refused(
                    DUPLICATE_HOSTED_TOOL,
                    format!(
                        "DeepSeek returns HTTP 400 for a hosted web tool declared twice, and \
                         {hosted_type} is declared by `{}` and `{name}`; declare it once",
                        first.name
                    ),
                ));
            }
            converted.push(Tool {
                tool_type: hosted_type.to_string(),
                function: None,
                name: name.to_string(),
            });
            continue;
        }
        let description = tool.get("description").and_then(|d| d.as_str()).unwrap_or("");
        let parameters = tool.get("parameters").cloned().unwrap_or(serde_json::json!({
            "type": "object",
            "properties": {}
        }));
        converted.push(Tool {
            tool_type: "function".to_string(),
            function: Some(FunctionDef {
                name: name.to_string(),
                description: description.to_string(),
                parameters,
                strict: if strict { Some(true) } else { None },
            }),
            name: name.to_string(),
        });
    }
    Ok(converted)
}

/// Convert DeepSeek response to ADK LlmResponse.
///
/// A reply the safety check blocked finishes with `FinishReason::Safety` and its `refusal`
/// text in `error_message`; a requested conversation title is returned in
/// `provider_metadata["deepseek"]["title"]`. The hosted web tools' `server_tool_calls` become
/// an [`OpaqueItem`] part, replayed unchanged, and their `url_citation` annotations the
/// response's citations.
pub fn from_response(response: &ChatCompletionResponse) -> LlmResponse {
    let choice = response.choices.first();
    let interrupted = choice.and_then(|choice| choice.finish_reason.as_deref()) == Some(ABORTED);
    let message = choice.and_then(|choice| choice.message.as_ref());
    let refusal = message.and_then(|message| message.refusal.clone()).filter(|r| !r.is_empty());
    let provider_metadata = message
        .and_then(|message| message.title.as_deref())
        .filter(|title| !title.is_empty())
        .map(|title| serde_json::json!({"deepseek": {"title": title}}));

    let (content, finish_reason) = if let Some(choice) = choice {
        let finish = choice.finish_reason.as_deref().map(finish_reason);

        if let Some(msg) = &choice.message {
            let mut parts = Vec::new();

            // Add reasoning content if present (thinking mode)
            if let Some(reasoning) = &msg.reasoning_content
                && !reasoning.is_empty()
            {
                parts.push(Part::Thinking { thinking: reasoning.clone(), signature: None });
            }

            if let Some(steps) = msg
                .server_tool_calls
                .as_ref()
                .filter(|steps| steps.as_array().is_some_and(|steps| !steps.is_empty()))
            {
                parts.push(OpaqueItem::new("deepseek", SERVER_TOOL_CALLS, steps.clone()).to_part());
            }

            // Add main content
            if let Some(text) = &msg.content
                && !text.is_empty()
            {
                parts.push(Part::Text { text: text.clone() });
            }

            // Add tool calls
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    let args = crate::tool_args::tool_call_arguments(
                        "deepseek",
                        &tc.function.name,
                        Some(&Value::String(tc.function.arguments.clone())),
                    );
                    parts.push(Part::FunctionCall {
                        name: tc.function.name.clone(),
                        args,
                        id: Some(tc.id.clone()),
                        thought_signature: None,
                    });
                }
            }

            (
                if parts.is_empty() {
                    None
                } else {
                    Some(Content { role: "model".to_string(), parts })
                },
                finish,
            )
        } else {
            (None, finish)
        }
    } else {
        (None, None)
    };

    let usage = response.usage.as_ref().and_then(usage);
    let citation_sources: Vec<CitationSource> = message
        .and_then(|message| message.annotations.as_deref())
        .unwrap_or_default()
        .iter()
        .filter(|annotation| annotation.get("type").and_then(Value::as_str) == Some("url_citation"))
        .filter_map(|annotation| annotation.get("url_citation"))
        .map(|citation| {
            let text = |key: &str| citation.get(key).and_then(Value::as_str).map(str::to_string);
            // DeepSeek counts the offsets in code points, as `CitationSource` does.
            let index = |key: &str| {
                citation.get(key).and_then(Value::as_i64).and_then(|i| i32::try_from(i).ok())
            };
            CitationSource {
                uri: text("url"),
                title: text("title"),
                start_index: index("start_index"),
                end_index: index("end_index"),
                license: None,
                publication_date: None,
            }
        })
        .collect();
    let citation_metadata =
        (!citation_sources.is_empty()).then_some(CitationMetadata { citation_sources });

    // A turn that emits tool calls is not complete — tool results must still be
    // processed and sent back to the model (issue #401).
    let turn_complete = content.as_ref().is_none_or(|c| !c.has_function_calls());

    LlmResponse {
        content,
        usage_metadata: usage,
        finish_reason,
        citation_metadata,
        partial: false,
        turn_complete,
        interrupted,
        error_code: None,
        error_message: refusal,
        provider_metadata,
        interaction_id: None,
        model: None,
        provider: None,
    }
}

/// Create a tool call response for accumulated tool calls.
pub fn create_tool_call_response(
    tool_calls: Vec<(String, String, Value)>, // (id, name, args)
    finish_reason: Option<FinishReason>,
    reasoning: Option<String>,
) -> LlmResponse {
    let mut parts: Vec<Part> = Vec::new();

    if let Some(ref text) = reasoning
        && !text.is_empty()
    {
        parts.push(Part::Thinking { thinking: text.clone(), signature: None });
    }

    parts.extend(tool_calls.into_iter().map(|(id, name, args)| Part::FunctionCall {
        name,
        args,
        id: Some(id),
        thought_signature: None,
    }));

    LlmResponse {
        content: Some(Content { role: "model".to_string(), parts }),
        usage_metadata: None,
        finish_reason,
        citation_metadata: None,
        partial: false,
        // This response carries tool calls, so the turn continues (issue #401).
        turn_complete: false,
        interrupted: false,
        error_code: None,
        error_message: None,
        provider_metadata: None,
        interaction_id: None,
        model: None,
        provider: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pending_reasoning_is_owed_only_when_it_was_never_streamed() {
        // Thinking enabled: the deltas were yielded as they arrived.
        let mut buffer = String::from("because");
        assert_eq!(pending_reasoning(&mut buffer, true), None);
        assert_eq!(buffer, "because", "buffer must not be consumed");

        // Thinking disabled: the terminal chunk is the only place it can surface.
        assert_eq!(pending_reasoning(&mut buffer, false), Some("because".to_string()));
        assert!(buffer.is_empty(), "buffer is drained once emitted");
        assert_eq!(pending_reasoning(&mut buffer, false), None);
    }

    #[test]
    fn final_chunk_carries_only_its_own_delta() {
        // Regression: the terminal chunk used to replay the accumulated text
        // buffer on top of the deltas it had already yielded, so consumers that
        // accumulate every chunk saw the whole response twice.
        let delta = DeltaMessage { content: Some("tail".into()), ..Default::default() };
        let parts = final_chunk_parts(Some(&delta), &mut String::new(), false);
        assert_eq!(parts.len(), 1);
        assert!(matches!(&parts[0], Part::Text { text } if text == "tail"));

        // The usual DeepSeek finish chunk has an empty delta.
        assert!(final_chunk_parts(None, &mut String::new(), false).is_empty());
        let empty = DeltaMessage { content: Some(String::new()), ..Default::default() };
        assert!(final_chunk_parts(Some(&empty), &mut String::new(), false).is_empty());
    }

    #[test]
    fn final_chunk_orders_unstreamed_reasoning_before_text() {
        let delta = DeltaMessage { content: Some("answer".into()), ..Default::default() };
        let mut buffer = String::from("because");
        let parts = final_chunk_parts(Some(&delta), &mut buffer, false);
        assert!(matches!(&parts[0], Part::Thinking { thinking, .. } if thinking == "because"));
        assert!(matches!(&parts[1], Part::Text { text } if text == "answer"));
    }

    use super::*;

    #[test]
    fn tool_call_response_is_not_turn_complete() {
        // Issue #401: a response carrying tool calls must not mark the turn complete.
        let resp = create_tool_call_response(
            vec![("call_1".to_string(), "get_weather".to_string(), serde_json::json!({}))],
            Some(FinishReason::Stop),
            None,
        );
        assert!(!resp.turn_complete);
        assert!(resp.content.as_ref().unwrap().has_function_calls());
    }

    #[test]
    fn content_to_message_keeps_inline_attachment_payload() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![Part::inline_data("application/pdf", b"%PDF".to_vec())],
        };
        let message = content_to_message(&content, false);
        let payload = message.content.unwrap_or_default();
        assert!(payload.contains("application/pdf"));
        assert!(payload.contains("encoding=\"base64\""));
    }

    #[test]
    fn files_api_ids_are_sent_as_file_parts() {
        let content = Content::new("user")
            .with_text("Compare them.")
            .with_file_uri("image/png", "file-api-img")
            .with_file_uri("application/pdf", "file-api-doc");
        let message = content_to_message(&content, false);
        assert_eq!(
            message.content_parts,
            Some(vec![
                serde_json::json!({"type": "text", "text": "Compare them."}),
                serde_json::json!({"type": "file", "file": {"file_id": "file-api-img"}}),
                serde_json::json!({"type": "file", "file_id": "file-api-doc"}),
            ])
        );

        // An assistant message takes no file parts.
        let replayed = content_to_message(
            &Content::new("model").with_file_uri("image/png", "file-api-img"),
            true,
        );
        assert_eq!(replayed.content_parts, None);
    }

    #[test]
    fn content_to_message_keeps_file_attachment_payload() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![Part::file_data("text/csv", "https://example.com/data.csv")],
        };
        let message = content_to_message(&content, false);
        let payload = message.content.unwrap_or_default();
        assert!(payload.contains("text/csv"));
        assert!(payload.contains("https://example.com/data.csv"));
    }

    #[test]
    fn thinking_only_history_has_explicit_content() {
        let content = Content {
            role: "model".into(),
            parts: vec![Part::Thinking {
                thinking: "Retained reasoning from an interrupted turn".into(),
                signature: None,
            }],
        };
        let message = content_to_message(&content, false);
        let json = serde_json::to_value(&message).unwrap();
        assert_eq!(json["content"], "");
        assert_eq!(json["reasoning_content"], "Retained reasoning from an interrupted turn");
        assert!(json.get("tool_calls").is_none());
    }

    #[test]
    fn content_to_message_maps_thinking_to_reasoning_content() {
        let content = Content {
            role: "model".to_string(),
            parts: vec![
                Part::Thinking {
                    thinking: "reason through the tool plan".to_string(),
                    signature: None,
                },
                Part::Text { text: "let me check the prices".to_string() },
            ],
        };

        let message = content_to_message(&content, false);

        assert_eq!(message.role, "assistant");
        assert_eq!(message.reasoning_content.as_deref(), Some("reason through the tool plan"));
        assert_eq!(message.content.as_deref(), Some("let me check the prices"));
    }

    #[test]
    fn several_function_responses_become_one_tool_message_each() {
        let response = |id: &str| Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "get_weather",
                serde_json::json!({"ok": id}),
            ),
            id: Some(id.to_string()),
            annotations: None,
        };
        let content = Content {
            role: "function".to_string(),
            parts: vec![
                response("call_a"),
                response("call_b"),
                Part::Text { text: "note".to_string() },
            ],
        };
        let messages = content_to_messages(&content, false);
        let shape: Vec<(String, Option<String>)> =
            messages.iter().map(|m| (m.role.clone(), m.tool_call_id.clone())).collect();
        assert_eq!(
            shape,
            vec![
                ("tool".to_string(), Some("call_a".to_string())),
                ("tool".to_string(), Some("call_b".to_string())),
                ("user".to_string(), None),
            ]
        );
    }

    fn screenshot_result() -> Content {
        Content {
            role: "function".to_string(),
            parts: vec![Part::FunctionResponse {
                function_response: adk_core::FunctionResponseData::with_inline_data(
                    "screenshot",
                    serde_json::json!({"ok": true}),
                    vec![adk_core::InlineDataPart {
                        mime_type: "image/png".to_string(),
                        data: vec![1, 2, 3],
                        uri: None,
                        annotations: None,
                    }],
                ),
                id: Some("call_shot".to_string()),
                annotations: None,
            }],
        }
    }

    #[test]
    fn a_tool_image_stays_in_its_tool_message_when_the_model_takes_it() {
        let messages = content_to_messages(&screenshot_result(), true);
        let wire: Vec<Value> =
            messages.iter().map(|message| serde_json::to_value(message).unwrap()).collect();
        assert_eq!(
            wire,
            vec![serde_json::json!({
                "role": "tool",
                "content": [
                    {"type": "text", "text": "{\"ok\":true}"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AQID"}}
                ],
                "tool_call_id": "call_shot"
            })]
        );
    }

    #[test]
    fn a_tool_message_carries_only_text_when_the_model_takes_no_tool_images() {
        let messages = content_to_messages(&screenshot_result(), false);
        let wire = serde_json::to_value(&messages[0]).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"role": "tool", "content": "{\"ok\":true}", "tool_call_id": "call_shot"})
        );
    }

    #[test]
    fn system_images_are_sent_only_to_models_that_take_them() {
        let content = Content {
            role: "system".to_string(),
            parts: vec![
                Part::Text { text: "The brand guide:".to_string() },
                Part::inline_data("image/webp", vec![9, 9]),
            ],
        };
        let wire = serde_json::to_value(content_to_message(&content, true)).unwrap();
        assert_eq!(
            wire["content"],
            serde_json::json!([
                {"type": "text", "text": "The brand guide:"},
                {"type": "image_url", "image_url": {"url": "data:image/webp;base64,CQk="}}
            ])
        );

        let text_only = content_to_message(&content, false);
        assert!(text_only.content_parts.is_none());
        assert!(text_only.content.unwrap().contains("image/webp"));
    }

    #[test]
    fn finish_reasons_map_and_aborted_marks_the_response_interrupted() {
        let reasons: Vec<FinishReason> =
            ["stop", "tool_calls", "length", "content_filter", ABORTED, "something_new"]
                .into_iter()
                .map(finish_reason)
                .collect();
        assert_eq!(
            reasons,
            vec![
                FinishReason::Stop,
                FinishReason::Stop,
                FinishReason::MaxTokens,
                FinishReason::Safety,
                FinishReason::Other,
                FinishReason::Other,
            ]
        );

        let aborted: ChatCompletionResponse = serde_json::from_value(serde_json::json!({
            "id": "c", "object": "chat.completion", "created": 0, "model": "deepseek-flash",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "Part"},
                         "finish_reason": "aborted"}]
        }))
        .unwrap();
        let response = from_response(&aborted);
        assert!(response.interrupted);
        assert_eq!(response.finish_reason, Some(FinishReason::Other));
    }
}
