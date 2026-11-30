//! Conversion layer between ADK types and mistral.rs types.
//!
//! The text, vision and adapter models share these conversions: tool declarations become
//! mistral.rs [`Tool`]s, and mistral.rs responses become ADK [`LlmResponse`]s with their tool
//! calls, thinking, finish reason and token usage.

use adk_core::{
    Content, FinishReason, LlmResponse, Part, ToolDeclarations, UsageMetadata,
    invalid_tool_arguments,
};
use image::DynamicImage;
use mistralrs::{
    AudioInput, ChatCompletionResponse, Function, Tool, ToolCallResponse, ToolType, Usage,
};
use serde_json::Value;

use crate::error::{MistralRsError, Result};

/// The provider name responses and errors carry.
pub(crate) const PROVIDER: &str = "mistralrs";

/// Converts ADK tool declarations to mistral.rs tools, in declaration order.
///
/// A declaration's `description` and `parameters` (a JSON Schema object) carry over; a
/// declaration without `parameters` takes an empty object schema.
///
/// # Errors
///
/// Returns [`MistralRsError::ToolConversion`] when a declaration is not a JSON object, or its
/// `parameters` is not a JSON object.
///
/// # Example
///
/// ```rust
/// use adk_core::ToolDeclarations;
/// use adk_mistralrs::convert::tools_to_mistralrs;
/// use serde_json::json;
///
/// let declarations = ToolDeclarations::from_iter([(
///     "get_weather".to_string(),
///     json!({
///         "description": "Weather for a city",
///         "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
///     }),
/// )]);
/// let tools = tools_to_mistralrs(&declarations)?;
/// assert_eq!(tools[0].function.name, "get_weather");
/// # Ok::<(), adk_mistralrs::MistralRsError>(())
/// ```
pub fn tools_to_mistralrs(tools: &ToolDeclarations) -> Result<Vec<Tool>> {
    tools
        .iter()
        .map(|(name, declaration)| {
            let declaration = declaration.as_object().ok_or_else(|| {
                MistralRsError::tool_conversion(name, "the declaration is not a JSON object")
            })?;
            let parameters = match declaration.get("parameters") {
                Some(Value::Object(schema)) => schema.clone(),
                None | Some(Value::Null) => serde_json::Map::from_iter([
                    ("type".to_string(), Value::String("object".to_string())),
                    ("properties".to_string(), Value::Object(serde_json::Map::new())),
                ]),
                Some(_) => {
                    return Err(MistralRsError::tool_conversion(
                        name,
                        "`parameters` is not a JSON Schema object",
                    ));
                }
            };
            Ok(Tool {
                tp: ToolType::Function,
                function: Function {
                    name: name.clone(),
                    description: declaration
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    parameters: Some(parameters.into_iter().collect()),
                },
            })
        })
        .collect()
}

/// Converts a tool call from a mistral.rs response into a [`Part::FunctionCall`] with the
/// call's ID.
///
/// Arguments that are not a JSON object, such as truncated or malformed JSON, become
/// [`adk_core::invalid_tool_arguments`]: the call is kept, and `LlmAgent` answers it with an
/// error instead of running the tool, so the model can send the call again. Empty arguments
/// are a call without arguments.
///
/// # Example
///
/// ```rust
/// use adk_core::{Part, invalid_tool_arguments_reason};
/// use adk_mistralrs::convert::tool_call_to_part;
/// use mistralrs::{CalledFunction, ToolCallResponse, ToolCallType};
///
/// let call = ToolCallResponse {
///     index: 0,
///     id: "call-1".to_string(),
///     tp: ToolCallType::Function,
///     function: CalledFunction { name: "add".to_string(), arguments: r#"{"a": 1"#.to_string() },
/// };
/// let Part::FunctionCall { args, id, .. } = tool_call_to_part(&call) else { unreachable!() };
/// assert_eq!(id.as_deref(), Some("call-1"));
/// assert!(invalid_tool_arguments_reason(&args).is_some());
/// ```
pub fn tool_call_to_part(call: &ToolCallResponse) -> Part {
    let raw = call.function.arguments.as_str();
    let invalid = |reason: String| {
        tracing::warn!(
            provider = PROVIDER,
            tool.name = %call.function.name,
            reason = %reason,
            "model sent tool-call arguments that are not a JSON object"
        );
        invalid_tool_arguments(reason, raw)
    };
    let args = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(fields)) => Value::Object(fields),
        Ok(Value::Null) => Value::Object(serde_json::Map::new()),
        Ok(other @ (Value::Array(_) | Value::Bool(_) | Value::Number(_) | Value::String(_))) => {
            invalid(format!("arguments must be a JSON object, got {other}"))
        }
        Err(_) if raw.trim().is_empty() => Value::Object(serde_json::Map::new()),
        Err(error) => invalid(format!("arguments are not valid JSON: {error}")),
    };
    Part::FunctionCall {
        name: call.function.name.clone(),
        args,
        id: Some(call.id.clone()),
        thought_signature: None,
    }
}

/// Maps a mistral.rs finish reason to an ADK [`FinishReason`].
///
/// A tool-call turn finishes with [`FinishReason::Stop`], as the other Chat Completions
/// providers report it; its response has `turn_complete: false`.
///
/// # Example
///
/// ```rust
/// use adk_core::FinishReason;
/// use adk_mistralrs::convert::finish_reason;
///
/// assert_eq!(finish_reason("tool_calls"), FinishReason::Stop);
/// assert_eq!(finish_reason("length"), FinishReason::MaxTokens);
/// ```
pub fn finish_reason(reason: &str) -> FinishReason {
    match reason {
        "stop" | "tool_calls" => FinishReason::Stop,
        "length" => FinishReason::MaxTokens,
        // "canceled", and any reason a later mistral.rs adds.
        _ => FinishReason::Other,
    }
}

/// Converts a complete mistral.rs chat response into a non-partial ADK response.
///
/// The content holds the reasoning as [`Part::Thinking`], then the text, then the tool calls.
/// A response with tool calls has `turn_complete: false`, so the agent runs the tools and
/// calls the model again.
///
/// # Example
///
/// ```rust,no_run
/// use adk_mistralrs::convert::chat_response_to_llm;
///
/// # fn convert(response: &mistralrs::ChatCompletionResponse) {
/// let response = chat_response_to_llm(response);
/// assert!(!response.partial);
/// # }
/// ```
pub fn chat_response_to_llm(response: &ChatCompletionResponse) -> LlmResponse {
    let choice = response.choices.first();
    let mut parts = Vec::new();
    if let Some(choice) = choice {
        let message = &choice.message;
        if let Some(thinking) = message.reasoning_content.as_ref().filter(|t| !t.is_empty()) {
            parts.push(Part::Thinking { thinking: thinking.clone(), signature: None });
        }
        if let Some(text) = message.content.as_ref().filter(|t| !t.is_empty()) {
            parts.push(Part::Text { text: text.clone() });
        }
        if let Some(calls) = &message.tool_calls {
            parts.extend(calls.iter().map(tool_call_to_part));
        }
    }
    final_response(
        parts,
        choice.map(|choice| choice.finish_reason.as_str()),
        Some(&response.usage),
        &response.model,
    )
}

/// Openings of a tool call in model text, as mistral.rs's tool parser recognizes them.
const TOOL_CALL_MARKERS: [&str; 5] =
    ["<tool_call>", "<|tool_call>", "<｜tool▁call▁begin｜>", "<|python_tag|>", "[TOOL_CALLS]"];

/// Builds the non-partial response that ends a turn.
///
/// In a turn with tool calls, the text keeps only what comes before the tool-call markup:
/// mistral.rs 0.8.1 leaves the markup in the content of a model with a reasoning parser
/// (Qwen 3) beside the calls it parsed from it, and the markup would reach the history twice.
pub(crate) fn final_response(
    parts: Vec<Part>,
    reason: Option<&str>,
    usage: Option<&Usage>,
    model: &str,
) -> LlmResponse {
    let tool_call_turn = parts.iter().any(|part| matches!(part, Part::FunctionCall { .. }));
    let parts: Vec<Part> = if tool_call_turn {
        parts
            .into_iter()
            .filter_map(|part| match part {
                Part::Text { text } => {
                    let end = TOOL_CALL_MARKERS
                        .iter()
                        .filter_map(|marker| text.find(marker))
                        .min()
                        .unwrap_or(text.len());
                    let kept = text[..end].trim_end();
                    // A bare JSON call, which the parser also accepts, is markup too.
                    let bare_call = serde_json::from_str::<Value>(kept.trim_start())
                        .is_ok_and(|value| value.get("name").is_some() || value.is_array());
                    (!kept.is_empty() && !bare_call).then(|| Part::Text { text: kept.to_string() })
                }
                other => Some(other),
            })
            .collect()
    } else {
        parts
    };
    let count = |tokens: usize| i32::try_from(tokens).unwrap_or(i32::MAX);
    LlmResponse {
        content: (!parts.is_empty()).then(|| Content { role: "model".to_string(), parts }),
        usage_metadata: usage.map(|usage| UsageMetadata {
            prompt_token_count: count(usage.prompt_tokens),
            candidates_token_count: count(usage.completion_tokens),
            total_token_count: count(usage.total_tokens),
            ..Default::default()
        }),
        finish_reason: reason.map(finish_reason),
        partial: false,
        turn_complete: !tool_call_turn,
        model: Some(model.to_string()).filter(|model| !model.is_empty()),
        provider: Some(PROVIDER.to_string()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mistralrs::{CalledFunction, Choice, ResponseMessage, ToolCallType};
    use serde_json::json;

    fn call(arguments: &str) -> ToolCallResponse {
        ToolCallResponse {
            index: 0,
            id: "call-7".to_string(),
            tp: ToolCallType::Function,
            function: CalledFunction {
                name: "get_weather".to_string(),
                arguments: arguments.to_string(),
            },
        }
    }

    fn usage(prompt: usize, completion: usize) -> Usage {
        Usage {
            completion_tokens: completion,
            prompt_tokens: prompt,
            total_tokens: prompt + completion,
            avg_tok_per_sec: 0.0,
            avg_prompt_tok_per_sec: 0.0,
            avg_compl_tok_per_sec: 0.0,
            total_time_sec: 0.0,
            total_prompt_time_sec: 0.0,
            total_completion_time_sec: 0.0,
        }
    }

    fn response(message: ResponseMessage, finish_reason: &str) -> ChatCompletionResponse {
        ChatCompletionResponse {
            id: "1".to_string(),
            choices: vec![Choice {
                finish_reason: finish_reason.to_string(),
                index: 0,
                message,
                logprobs: None,
            }],
            created: 0,
            model: "Qwen/Qwen3-0.6B".to_string(),
            system_fingerprint: "local".to_string(),
            object: "chat.completion".to_string(),
            usage: usage(12, 5),
        }
    }

    #[test]
    fn tools_carry_name_description_and_schema_in_order() {
        let schema = json!({"type": "object", "properties": {"city": {"type": "string"}}});
        let declarations = ToolDeclarations::from_iter([
            (
                "get_weather".to_string(),
                json!({"description": "Weather for a city", "parameters": schema}),
            ),
            ("now".to_string(), json!({"description": "The time"})),
        ]);

        let tools = tools_to_mistralrs(&declarations).unwrap();

        let as_json: Vec<Value> = tools.iter().map(|t| serde_json::to_value(t).unwrap()).collect();
        assert_eq!(
            as_json,
            vec![
                json!({"type": "function", "function": {
                    "name": "get_weather",
                    "description": "Weather for a city",
                    "parameters": schema,
                }}),
                json!({"type": "function", "function": {
                    "name": "now",
                    "description": "The time",
                    "parameters": {"type": "object", "properties": {}},
                }}),
            ]
        );
    }

    #[test]
    fn a_declaration_that_is_not_an_object_is_rejected() {
        let declarations = ToolDeclarations::from_iter([("bad".to_string(), json!("text"))]);
        let error = tools_to_mistralrs(&declarations).unwrap_err();
        assert!(
            matches!(error, MistralRsError::ToolConversion { ref tool_name, .. } if tool_name == "bad")
        );

        let declarations = ToolDeclarations::from_iter([(
            "bad_schema".to_string(),
            json!({"description": "x", "parameters": ["not", "a", "schema"]}),
        )]);
        assert!(tools_to_mistralrs(&declarations).is_err());
    }

    #[test]
    fn a_tool_call_keeps_its_id_and_parsed_arguments() {
        assert_eq!(
            tool_call_to_part(&call(r#"{"city": "Nairobi"}"#)),
            Part::FunctionCall {
                name: "get_weather".to_string(),
                args: json!({"city": "Nairobi"}),
                id: Some("call-7".to_string()),
                thought_signature: None,
            }
        );
    }

    #[test]
    fn empty_or_null_arguments_are_a_call_without_arguments() {
        for raw in ["", "  ", "null"] {
            let Part::FunctionCall { args, .. } = tool_call_to_part(&call(raw)) else {
                panic!("expected a function call");
            };
            assert_eq!(args, json!({}), "arguments {raw:?}");
        }
    }

    #[test]
    fn malformed_arguments_keep_the_call_marked_invalid() {
        for raw in [r#"{"city": "Nair"#, "[1, 2]", "42", r#""Nairobi""#] {
            let Part::FunctionCall { name, args, id, .. } = tool_call_to_part(&call(raw)) else {
                panic!("expected a function call");
            };
            assert_eq!((name.as_str(), id.as_deref()), ("get_weather", Some("call-7")));
            let reason = adk_core::invalid_tool_arguments_reason(&args);
            assert!(reason.is_some(), "arguments {raw:?} must be marked invalid, got {args}");
        }
    }

    #[test]
    fn finish_reasons_map_like_the_chat_completions_providers() {
        assert_eq!(finish_reason("stop"), FinishReason::Stop);
        assert_eq!(finish_reason("tool_calls"), FinishReason::Stop);
        assert_eq!(finish_reason("length"), FinishReason::MaxTokens);
        assert_eq!(finish_reason("canceled"), FinishReason::Other);
    }

    #[test]
    fn a_text_reply_completes_the_turn_with_usage() {
        let converted = chat_response_to_llm(&response(
            ResponseMessage {
                content: Some("Paris".to_string()),
                role: "assistant".to_string(),
                tool_calls: None,
                reasoning_content: Some("The capital of France.".to_string()),
            },
            "stop",
        ));

        assert_eq!(
            converted.content,
            Some(Content {
                role: "model".to_string(),
                parts: vec![
                    Part::Thinking {
                        thinking: "The capital of France.".to_string(),
                        signature: None
                    },
                    Part::Text { text: "Paris".to_string() },
                ],
            })
        );
        assert_eq!(converted.finish_reason, Some(FinishReason::Stop));
        assert!(converted.turn_complete && !converted.partial);
        let usage = converted.usage_metadata.unwrap();
        assert_eq!(
            (usage.prompt_token_count, usage.candidates_token_count, usage.total_token_count),
            (12, 5, 17)
        );
        assert_eq!(converted.provider.as_deref(), Some("mistralrs"));
        assert_eq!(converted.model.as_deref(), Some("Qwen/Qwen3-0.6B"));
    }

    #[test]
    fn tool_call_markup_beside_parsed_calls_is_removed_from_the_text() {
        let reply = |content: &str| {
            chat_response_to_llm(&response(
                ResponseMessage {
                    content: Some(content.to_string()),
                    role: "assistant".to_string(),
                    tool_calls: Some(vec![call(r#"{"city": "Nairobi"}"#)]),
                    reasoning_content: None,
                },
                "tool_calls",
            ))
            .content
            .unwrap()
            .parts
        };
        let tagged = "<tool_call>\n{\"name\": \"get_weather\", \"arguments\": {\"city\": \"Nairobi\"}}\n</tool_call>";
        assert_eq!(reply(tagged), vec![tool_call_to_part(&call(r#"{"city": "Nairobi"}"#))]);
        assert_eq!(
            reply(&format!("Let me check.\n{tagged}")),
            vec![
                Part::Text { text: "Let me check.".to_string() },
                tool_call_to_part(&call(r#"{"city": "Nairobi"}"#)),
            ]
        );
        assert_eq!(
            reply(r#"{"name": "get_weather", "arguments": {"city": "Nairobi"}}"#),
            vec![tool_call_to_part(&call(r#"{"city": "Nairobi"}"#))]
        );
    }

    #[test]
    fn a_tool_call_reply_leaves_the_turn_open() {
        let mut second = call(r#"{"city": "Lagos"}"#);
        second.id = "call-8".to_string();
        let converted = chat_response_to_llm(&response(
            ResponseMessage {
                content: None,
                role: "assistant".to_string(),
                tool_calls: Some(vec![call(r#"{"city": "Nairobi"}"#), second]),
                reasoning_content: None,
            },
            "tool_calls",
        ));

        let parts = converted.content.unwrap().parts;
        let ids: Vec<_> = parts
            .iter()
            .filter_map(|part| match part {
                Part::FunctionCall { id, .. } => id.as_deref(),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["call-7", "call-8"]);
        assert_eq!(converted.finish_reason, Some(FinishReason::Stop));
        assert!(!converted.turn_complete);
    }
}

// ============================================================================
// Image Conversion Functions
// ============================================================================

/// Supported image formats for vision models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// JPEG format
    Jpeg,
    /// PNG format
    Png,
    /// WebP format
    WebP,
    /// GIF format
    Gif,
}

impl ImageFormat {
    /// Get the MIME type for this format.
    pub fn mime_type(&self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Png => "image/png",
            ImageFormat::WebP => "image/webp",
            ImageFormat::Gif => "image/gif",
        }
    }

    /// Try to detect format from MIME type.
    pub fn from_mime_type(mime_type: &str) -> Option<Self> {
        match mime_type.to_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => Some(ImageFormat::Jpeg),
            "image/png" => Some(ImageFormat::Png),
            "image/webp" => Some(ImageFormat::WebP),
            "image/gif" => Some(ImageFormat::Gif),
            _ => None,
        }
    }

    /// Check if a MIME type is a supported image format.
    pub fn is_supported_mime_type(mime_type: &str) -> bool {
        Self::from_mime_type(mime_type).is_some()
    }
}

/// Convert an ADK Part containing image data to a DynamicImage.
///
/// Supports:
/// - InlineData with base64-encoded or raw bytes
/// - FileData with URL (requires `reqwest` feature)
/// - JPEG, PNG, WebP, GIF formats
///
/// # Arguments
///
/// * `part` - The ADK Part to convert
///
/// # Returns
///
/// A DynamicImage if the part contains valid image data, None otherwise.
pub fn image_part_to_mistralrs(part: &Part) -> Option<DynamicImage> {
    match part {
        Part::InlineData { mime_type, data, .. } => {
            if ImageFormat::is_supported_mime_type(mime_type) {
                image::load_from_memory(data).ok()
            } else {
                None
            }
        }
        Part::FileData { mime_type, file_uri, .. } => {
            if ImageFormat::is_supported_mime_type(mime_type) {
                image_from_uri(file_uri).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Load an image from a URI (file path or URL).
///
/// # Arguments
///
/// * `uri` - File path or URL to the image
///
/// # Returns
///
/// A Result containing the DynamicImage or an error.
pub fn image_from_uri(uri: &str) -> Result<DynamicImage> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        #[cfg(feature = "reqwest")]
        {
            // Use blocking reqwest for URL fetching
            let bytes = reqwest::blocking::get(uri)
                .map_err(|e| {
                    MistralRsError::image_processing(format!(
                        "Failed to fetch URL '{}': {}",
                        uri, e
                    ))
                })?
                .bytes()
                .map_err(|e| {
                    MistralRsError::image_processing(format!("Failed to read response: {}", e))
                })?;
            image::load_from_memory(&bytes).map_err(|e| {
                MistralRsError::image_processing(format!("Failed to decode image: {}", e))
            })
        }
        #[cfg(not(feature = "reqwest"))]
        {
            Err(MistralRsError::image_processing(
                "URL loading requires the 'reqwest' feature. Enable it in Cargo.toml.",
            ))
        }
    } else if uri.starts_with("gs://") || uri.starts_with("s3://") {
        // Cloud storage URIs not supported yet
        Err(MistralRsError::image_processing(format!(
            "Cloud storage URIs not yet supported: {}",
            uri
        )))
    } else {
        // Treat as local file path
        image_from_path(uri)
    }
}

/// Load an image from a URI asynchronously (file path or URL).
///
/// # Arguments
///
/// * `uri` - File path or URL to the image
///
/// # Returns
///
/// A Result containing the DynamicImage or an error.
#[cfg(feature = "reqwest")]
pub async fn image_from_uri_async(uri: &str) -> Result<DynamicImage> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        let bytes = reqwest::get(uri)
            .await
            .map_err(|e| {
                MistralRsError::image_processing(format!("Failed to fetch URL '{}': {}", uri, e))
            })?
            .bytes()
            .await
            .map_err(|e| {
                MistralRsError::image_processing(format!("Failed to read response: {}", e))
            })?;
        image::load_from_memory(&bytes)
            .map_err(|e| MistralRsError::image_processing(format!("Failed to decode image: {}", e)))
    } else {
        // For local files, use sync loading (file I/O is fast)
        image_from_path(uri)
    }
}

/// Convert raw image bytes to a DynamicImage.
///
/// # Arguments
///
/// * `data` - Raw image bytes
///
/// # Returns
///
/// A Result containing the DynamicImage or an error.
pub fn image_from_bytes(data: &[u8]) -> Result<DynamicImage> {
    image::load_from_memory(data)
        .map_err(|e| MistralRsError::image_processing(format!("Failed to decode image: {}", e)))
}

/// Convert a base64-encoded image string to a DynamicImage.
///
/// # Arguments
///
/// * `base64_data` - Base64-encoded image data
///
/// # Returns
///
/// A Result containing the DynamicImage or an error.
pub fn image_from_base64(base64_data: &str) -> Result<DynamicImage> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_data)
        .map_err(|e| MistralRsError::image_processing(format!("Invalid base64 encoding: {}", e)))?;

    image_from_bytes(&bytes)
}

/// Load an image from a file path.
///
/// # Arguments
///
/// * `path` - Path to the image file
///
/// # Returns
///
/// A Result containing the DynamicImage or an error.
pub fn image_from_path(path: impl AsRef<std::path::Path>) -> Result<DynamicImage> {
    let path = path.as_ref();
    image::open(path).map_err(|e| {
        MistralRsError::image_processing(format!(
            "Failed to load image from '{}': {}",
            path.display(),
            e
        ))
    })
}

// ============================================================================
// Audio Conversion Functions
// ============================================================================

/// Supported audio formats for multimodal models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    /// WAV format
    Wav,
    /// MP3 format
    Mp3,
    /// FLAC format
    Flac,
    /// OGG format
    Ogg,
}

impl AudioFormat {
    /// Get the MIME type for this format.
    pub fn mime_type(&self) -> &'static str {
        match self {
            AudioFormat::Wav => "audio/wav",
            AudioFormat::Mp3 => "audio/mpeg",
            AudioFormat::Flac => "audio/flac",
            AudioFormat::Ogg => "audio/ogg",
        }
    }

    /// Try to detect format from MIME type.
    pub fn from_mime_type(mime_type: &str) -> Option<Self> {
        match mime_type.to_lowercase().as_str() {
            "audio/wav" | "audio/wave" | "audio/x-wav" => Some(AudioFormat::Wav),
            "audio/mp3" | "audio/mpeg" => Some(AudioFormat::Mp3),
            "audio/flac" | "audio/x-flac" => Some(AudioFormat::Flac),
            "audio/ogg" => Some(AudioFormat::Ogg),
            _ => None,
        }
    }

    /// Check if a MIME type is a supported audio format.
    pub fn is_supported_mime_type(mime_type: &str) -> bool {
        Self::from_mime_type(mime_type).is_some()
    }
}

/// Convert an ADK Part containing audio data to an AudioInput.
///
/// Supports:
/// - InlineData with raw bytes
/// - WAV, MP3, FLAC, OGG formats
///
/// # Arguments
///
/// * `part` - The ADK Part to convert
///
/// # Returns
///
/// An AudioInput if the part contains valid audio data, None otherwise.
pub fn audio_part_to_mistralrs(part: &Part) -> Option<AudioInput> {
    match part {
        Part::InlineData { mime_type, data, .. } => {
            if AudioFormat::is_supported_mime_type(mime_type) {
                AudioInput::from_bytes(data).ok()
            } else {
                None
            }
        }
        Part::FileData { mime_type, file_uri, .. } => {
            if AudioFormat::is_supported_mime_type(mime_type) {
                audio_from_uri(file_uri).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Load audio from a URI (file path or URL).
///
/// # Arguments
///
/// * `uri` - File path or URL to the audio file
///
/// # Returns
///
/// A Result containing the AudioInput or an error.
pub fn audio_from_uri(uri: &str) -> Result<AudioInput> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        #[cfg(feature = "reqwest")]
        {
            let bytes = reqwest::blocking::get(uri)
                .map_err(|e| {
                    MistralRsError::audio_processing(format!(
                        "Failed to fetch URL '{}': {}",
                        uri, e
                    ))
                })?
                .bytes()
                .map_err(|e| {
                    MistralRsError::audio_processing(format!("Failed to read response: {}", e))
                })?;
            AudioInput::from_bytes(&bytes).map_err(|e| {
                MistralRsError::audio_processing(format!("Failed to decode audio: {}", e))
            })
        }
        #[cfg(not(feature = "reqwest"))]
        {
            Err(MistralRsError::audio_processing(
                "URL loading requires the 'reqwest' feature. Enable it in Cargo.toml.",
            ))
        }
    } else if uri.starts_with("gs://") || uri.starts_with("s3://") {
        Err(MistralRsError::audio_processing(format!(
            "Cloud storage URIs not yet supported: {}",
            uri
        )))
    } else {
        audio_from_path(uri)
    }
}

/// Convert raw audio bytes to an AudioInput.
///
/// # Arguments
///
/// * `data` - Raw audio bytes
///
/// # Returns
///
/// A Result containing the AudioInput or an error.
pub fn audio_from_bytes(data: &[u8]) -> Result<AudioInput> {
    AudioInput::from_bytes(data)
        .map_err(|e| MistralRsError::audio_processing(format!("Failed to decode audio: {}", e)))
}

/// Convert a base64-encoded audio string to an AudioInput.
///
/// # Arguments
///
/// * `base64_data` - Base64-encoded audio data
///
/// # Returns
///
/// A Result containing the AudioInput or an error.
pub fn audio_from_base64(base64_data: &str) -> Result<AudioInput> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_data)
        .map_err(|e| MistralRsError::audio_processing(format!("Invalid base64 encoding: {}", e)))?;

    audio_from_bytes(&bytes)
}

/// Load audio from a file path.
///
/// # Arguments
///
/// * `path` - Path to the audio file
///
/// # Returns
///
/// A Result containing the AudioInput or an error.
pub fn audio_from_path(path: impl AsRef<std::path::Path>) -> Result<AudioInput> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).map_err(|e| {
        MistralRsError::audio_processing(format!(
            "Failed to read audio file '{}': {}",
            path.display(),
            e
        ))
    })?;

    audio_from_bytes(&bytes)
}

// ============================================================================
// Content Extraction Helpers
// ============================================================================

/// Extract all images from an ADK Content.
///
/// # Arguments
///
/// * `content` - The ADK Content to extract images from
///
/// # Returns
///
/// A vector of DynamicImages found in the content.
pub fn extract_images_from_content(content: &Content) -> Vec<DynamicImage> {
    content.parts.iter().filter_map(image_part_to_mistralrs).collect()
}

/// Extract all audio inputs from an ADK Content.
///
/// # Arguments
///
/// * `content` - The ADK Content to extract audio from
///
/// # Returns
///
/// A vector of AudioInputs found in the content.
pub fn extract_audio_from_content(content: &Content) -> Vec<AudioInput> {
    content.parts.iter().filter_map(audio_part_to_mistralrs).collect()
}

/// Extract text from an ADK Content.
///
/// # Arguments
///
/// * `content` - The ADK Content to extract text from
///
/// # Returns
///
/// A string containing all text parts joined by newlines.
pub fn extract_text_from_content(content: &Content) -> String {
    content
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod image_audio_tests {
    use super::*;

    #[test]
    fn test_image_format_from_mime_type() {
        assert_eq!(ImageFormat::from_mime_type("image/jpeg"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_mime_type("image/jpg"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_mime_type("image/png"), Some(ImageFormat::Png));
        assert_eq!(ImageFormat::from_mime_type("image/webp"), Some(ImageFormat::WebP));
        assert_eq!(ImageFormat::from_mime_type("image/gif"), Some(ImageFormat::Gif));
        assert_eq!(ImageFormat::from_mime_type("IMAGE/JPEG"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_mime_type("text/plain"), None);
    }

    #[test]
    fn test_image_format_mime_type() {
        assert_eq!(ImageFormat::Jpeg.mime_type(), "image/jpeg");
        assert_eq!(ImageFormat::Png.mime_type(), "image/png");
        assert_eq!(ImageFormat::WebP.mime_type(), "image/webp");
        assert_eq!(ImageFormat::Gif.mime_type(), "image/gif");
    }

    #[test]
    fn test_audio_format_from_mime_type() {
        assert_eq!(AudioFormat::from_mime_type("audio/wav"), Some(AudioFormat::Wav));
        assert_eq!(AudioFormat::from_mime_type("audio/wave"), Some(AudioFormat::Wav));
        assert_eq!(AudioFormat::from_mime_type("audio/x-wav"), Some(AudioFormat::Wav));
        assert_eq!(AudioFormat::from_mime_type("audio/mp3"), Some(AudioFormat::Mp3));
        assert_eq!(AudioFormat::from_mime_type("audio/mpeg"), Some(AudioFormat::Mp3));
        assert_eq!(AudioFormat::from_mime_type("audio/flac"), Some(AudioFormat::Flac));
        assert_eq!(AudioFormat::from_mime_type("audio/ogg"), Some(AudioFormat::Ogg));
        assert_eq!(AudioFormat::from_mime_type("AUDIO/WAV"), Some(AudioFormat::Wav));
        assert_eq!(AudioFormat::from_mime_type("text/plain"), None);
    }

    #[test]
    fn test_audio_format_mime_type() {
        assert_eq!(AudioFormat::Wav.mime_type(), "audio/wav");
        assert_eq!(AudioFormat::Mp3.mime_type(), "audio/mpeg");
        assert_eq!(AudioFormat::Flac.mime_type(), "audio/flac");
        assert_eq!(AudioFormat::Ogg.mime_type(), "audio/ogg");
    }

    #[test]
    fn test_image_part_to_mistralrs_non_image() {
        let part = Part::Text { text: "hello".to_string() };
        assert!(image_part_to_mistralrs(&part).is_none());
    }

    #[test]
    fn test_audio_part_to_mistralrs_non_audio() {
        let part = Part::Text { text: "hello".to_string() };
        assert!(audio_part_to_mistralrs(&part).is_none());
    }

    #[test]
    fn test_extract_text_from_content() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::Text { text: "Hello".to_string() },
                Part::Text { text: "World".to_string() },
            ],
        };
        assert_eq!(extract_text_from_content(&content), "Hello\nWorld");
    }

    #[test]
    fn test_image_from_base64_invalid() {
        let result = image_from_base64("not-valid-base64!!!");
        assert!(result.is_err());
    }

    #[test]
    fn test_audio_from_base64_invalid() {
        let result = audio_from_base64("not-valid-base64!!!");
        assert!(result.is_err());
    }
}
