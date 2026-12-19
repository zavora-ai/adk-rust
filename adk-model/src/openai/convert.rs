//! Type conversions between ADK and async-openai types.

use crate::attachment;
use adk_core::{
    Content, FinishReason, LlmResponse, Part, SchemaAdapter, SchemaCache, UsageMetadata,
};
use async_openai::types::chat::{
    ChatCompletionMessageToolCall, ChatCompletionMessageToolCalls,
    ChatCompletionRequestAssistantMessageArgs, ChatCompletionRequestMessage,
    ChatCompletionRequestMessageContentPartAudio, ChatCompletionRequestMessageContentPartFile,
    ChatCompletionRequestMessageContentPartImage, ChatCompletionRequestMessageContentPartText,
    ChatCompletionRequestSystemMessageArgs, ChatCompletionRequestToolMessageArgs,
    ChatCompletionRequestUserMessageArgs, ChatCompletionRequestUserMessageContent,
    ChatCompletionRequestUserMessageContentPart, ChatCompletionTool, ChatCompletionTools,
    CreateChatCompletionResponse, FinishReason as OaiFinishReason, FunctionCall, FunctionObject,
    ImageDetail, ImageUrl, InputAudio, InputAudioFormat,
};
use std::collections::HashSet;

/// Convert one ADK content to the Chat Completions messages that carry it.
///
/// A content holding function responses becomes one `tool` message per response, in order,
/// followed by a user message with any other parts; every other content is one message.
/// `native_pdf` sends inline PDFs as `file` parts; without it they become text.
pub fn content_to_messages(
    content: &Content,
    native_pdf: bool,
) -> Vec<ChatCompletionRequestMessage> {
    if matches!(content.role.as_str(), "user" | "function" | "tool")
        && let Some((responses, rest)) = crate::tool_result::split_function_responses(content)
    {
        let mut messages: Vec<ChatCompletionRequestMessage> = responses
            .into_iter()
            .map(|(id, response)| {
                ChatCompletionRequestToolMessageArgs::default()
                    .tool_call_id(id.unwrap_or("unknown"))
                    .content(crate::tool_result::serialize_tool_result(&response.response))
                    .build()
                    .unwrap()
                    .into()
            })
            .collect();
        messages.extend(rest.map(|rest| content_to_message(&rest, native_pdf)));
        return messages;
    }
    vec![content_to_message(content, native_pdf)]
}

/// Convert an ADK content that carries no function response to one Chat Completions message.
fn content_to_message(content: &Content, native_pdf: bool) -> ChatCompletionRequestMessage {
    match content.role.as_str() {
        "user" => {
            let has_attachments = content
                .parts
                .iter()
                .any(|part| matches!(part, Part::InlineData { .. } | Part::FileData { .. }));
            if has_attachments {
                let content_parts: Vec<ChatCompletionRequestUserMessageContentPart> = content
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::Text { text } => {
                            Some(ChatCompletionRequestUserMessageContentPart::Text(
                                ChatCompletionRequestMessageContentPartText { text: text.clone() },
                            ))
                        }
                        Part::InlineData { mime_type, data, uri, .. } => Some(
                            inline_data_part_to_openai(mime_type, data, uri.as_deref(), native_pdf),
                        ),
                        Part::FileData { mime_type, file_uri, .. } => {
                            if mime_type.starts_with("image/") {
                                Some(ChatCompletionRequestUserMessageContentPart::ImageUrl(
                                    ChatCompletionRequestMessageContentPartImage {
                                        // Emit an explicit "auto" (the API default) rather than
                                        // relying on dependency serialization defaults. This keeps
                                        // requests compatible with strict OpenAI-compatible gateways
                                        // that reject `"detail": null`. See issue #395.
                                        image_url: ImageUrl {
                                            url: file_uri.clone(),
                                            detail: Some(ImageDetail::Auto),
                                        },
                                    },
                                ))
                            } else {
                                Some(ChatCompletionRequestUserMessageContentPart::Text(
                                    ChatCompletionRequestMessageContentPartText {
                                        text: attachment::file_attachment_to_text(
                                            mime_type, file_uri,
                                        ),
                                    },
                                ))
                            }
                        }
                        _ => None,
                    })
                    .collect();
                if content_parts.is_empty() {
                    ChatCompletionRequestUserMessageArgs::default()
                        .content(ChatCompletionRequestUserMessageContent::Text(extract_text(
                            &content.parts,
                        )))
                        .build()
                        .unwrap()
                        .into()
                } else {
                    ChatCompletionRequestUserMessageArgs::default()
                        .content(ChatCompletionRequestUserMessageContent::Array(content_parts))
                        .build()
                        .unwrap()
                        .into()
                }
            } else {
                let text = extract_text(&content.parts);
                ChatCompletionRequestUserMessageArgs::default()
                    .content(ChatCompletionRequestUserMessageContent::Text(text))
                    .build()
                    .unwrap()
                    .into()
            }
        }
        "model" | "assistant" => {
            let mut builder = ChatCompletionRequestAssistantMessageArgs::default();

            // Extract text content
            let text_content = get_text_content(&content.parts);
            if let Some(ref text) = text_content {
                builder.content(text.clone());
            }

            // Extract tool calls
            let tool_calls = extract_tool_calls(&content.parts);
            if !tool_calls.is_empty() {
                builder.tool_calls(tool_calls.clone());
            }

            // OpenAI requires assistant messages to have either content or tool_calls
            // If both are empty, provide a placeholder to avoid 400 Bad Request
            if text_content.is_none() && tool_calls.is_empty() {
                builder.content(" ".to_string()); // Minimal non-empty content
            }

            builder.build().unwrap().into()
        }
        "system" => {
            let text = extract_text(&content.parts);
            ChatCompletionRequestSystemMessageArgs::default().content(text).build().unwrap().into()
        }
        // A tool-role content without a function response carries only user-visible parts.
        "function" | "tool" => content_to_message(
            &Content { role: "user".to_string(), parts: content.parts.clone() },
            native_pdf,
        ),
        _ => {
            let text = extract_text(&content.parts);
            ChatCompletionRequestUserMessageArgs::default()
                .content(ChatCompletionRequestUserMessageContent::Text(text))
                .build()
                .unwrap()
                .into()
        }
    }
}

fn inline_data_part_to_openai(
    mime_type: &str,
    data: &[u8],
    uri: Option<&str>,
    native_pdf: bool,
) -> ChatCompletionRequestUserMessageContentPart {
    if mime_type.starts_with("image/") {
        let data_uri = format!("data:{mime_type};base64,{}", attachment::encode_base64(data));
        return ChatCompletionRequestUserMessageContentPart::ImageUrl(
            ChatCompletionRequestMessageContentPartImage {
                // Explicit "auto" (API default) instead of `None`; see issue #395 — a
                // serialized `"detail": null` is rejected by strict gateways.
                image_url: ImageUrl { url: data_uri, detail: Some(ImageDetail::Auto) },
            },
        );
    }

    if native_pdf && mime_type == "application/pdf" {
        // async-openai 0.41.1 exposes this wire type through Deserialize only.
        let file = serde_json::from_value(serde_json::json!({
            "file_data": format!("data:{mime_type};base64,{}", attachment::encode_base64(data)),
            "filename": attachment::pdf_filename(uri),
        }));
        match file {
            Ok(file) => {
                return ChatCompletionRequestUserMessageContentPart::File(
                    ChatCompletionRequestMessageContentPartFile { file },
                );
            }
            Err(error) => {
                tracing::warn!(error = %error, "inline pdf could not be encoded as a file part; sending it as text");
            }
        }
    }

    if let Some(audio_format) = input_audio_format(mime_type) {
        return ChatCompletionRequestUserMessageContentPart::InputAudio(
            ChatCompletionRequestMessageContentPartAudio {
                input_audio: InputAudio {
                    data: attachment::encode_base64(data),
                    format: audio_format,
                },
            },
        );
    }

    ChatCompletionRequestUserMessageContentPart::Text(ChatCompletionRequestMessageContentPartText {
        text: attachment::inline_attachment_to_text(mime_type, data),
    })
}

fn input_audio_format(mime_type: &str) -> Option<InputAudioFormat> {
    match mime_type {
        "audio/wav" | "audio/x-wav" => Some(InputAudioFormat::Wav),
        "audio/mp3" | "audio/mpeg" => Some(InputAudioFormat::Mp3),
        _ => None,
    }
}

/// Extract text content from parts.
fn extract_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Extract reasoning content without mixing it into the visible message body.
pub(crate) fn extract_reasoning_content(parts: &[Part]) -> Option<String> {
    let reasoning = parts
        .iter()
        .filter_map(|part| match part {
            Part::Thinking { thinking, .. } if !thinking.trim().is_empty() => {
                Some(thinking.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    if reasoning.is_empty() { None } else { Some(reasoning) }
}

/// Get text content if any exists.
fn get_text_content(parts: &[Part]) -> Option<String> {
    let text = extract_text(parts);
    if text.is_empty() { None } else { Some(text) }
}

/// Extract tool calls from parts.
fn extract_tool_calls(parts: &[Part]) -> Vec<ChatCompletionMessageToolCalls> {
    parts
        .iter()
        .filter_map(|part| {
            if let Part::FunctionCall { name, args, id, .. } = part {
                Some(ChatCompletionMessageToolCalls::Function(ChatCompletionMessageToolCall {
                    id: id.clone().unwrap_or_else(|| format!("call_{}", name)),
                    function: FunctionCall {
                        name: name.clone(),
                        arguments: serde_json::to_string(args).unwrap_or_default(),
                    },
                }))
            } else {
                None
            }
        })
        .collect()
}

/// The strict structured-output format OpenAI's Chat Completions `response_format` and
/// Responses `text.format` take for `schema`.
///
/// The schema is sent strict, with `additionalProperties: false` at the top level, and named
/// after `model` with every character the API does not accept in a name replaced by `_`.
pub(crate) fn json_schema_format(
    model: &str,
    schema: &serde_json::Value,
) -> async_openai::types::chat::ResponseFormatJsonSchema {
    let mut schema = schema.clone();
    if let Some(object) = schema.as_object_mut() {
        object.insert("additionalProperties".to_string(), serde_json::json!(false));
    }
    let mut name: String = model
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .take(64)
        .collect();
    if name.is_empty() {
        name.push_str("response");
    }
    async_openai::types::chat::ResponseFormatJsonSchema {
        name,
        description: None,
        schema,
        strict: Some(true),
    }
}

/// Convert ADK tools to OpenAI ChatCompletionTools, in declaration order.
pub fn convert_tools(
    tools: &adk_core::ToolDeclarations,
    adapter: &dyn SchemaAdapter,
    cache: &SchemaCache,
) -> Vec<ChatCompletionTools> {
    tools
        .iter()
        .map(|(name, decl)| {
            let description = decl.get("description").and_then(|d| d.as_str()).map(String::from);

            // Normalize tool name via the schema adapter
            let normalized_name = adapter.normalize_tool_name(name);

            // Get the parameters schema from the declaration, or use the
            // adapter's empty_schema fallback when none is provided.
            let parameters = decl
                .get("parameters")
                .cloned()
                .map(|schema| cache.normalize(&schema))
                .or_else(|| Some(adapter.empty_schema()));

            ChatCompletionTools::Function(ChatCompletionTool {
                function: FunctionObject {
                    name: normalized_name.into_owned(),
                    description,
                    parameters,
                    strict: None,
                },
            })
        })
        .collect()
}

/// Convert OpenAI response to ADK LlmResponse (for non-streaming use).
///
/// Used by [`AzureOpenAIClient`](super::client::AzureOpenAIClient) which still
/// goes through `async-openai`'s typed client.
#[allow(dead_code)]
pub fn from_openai_response(resp: &CreateChatCompletionResponse) -> LlmResponse {
    let content = resp.choices.first().map(|choice| {
        let mut parts = Vec::new();

        // Add text content (skip empty strings from reasoning models)
        if let Some(text) = &choice.message.content
            && !text.is_empty()
        {
            parts.push(Part::Text { text: text.clone() });
        }
        if let Some(refusal) = choice.message.refusal.as_ref().filter(|r| !r.is_empty()) {
            parts.push(Part::Text { text: refusal.clone() });
        }

        // Add tool calls with IDs
        if let Some(tool_calls) = &choice.message.tool_calls {
            for tc in tool_calls {
                if let ChatCompletionMessageToolCalls::Function(func_call) = tc {
                    let encoded = serde_json::Value::String(func_call.function.arguments.clone());
                    parts.push(Part::FunctionCall {
                        name: func_call.function.name.clone(),
                        args: crate::tool_args::tool_call_arguments(
                            "openai",
                            &func_call.function.name,
                            Some(&encoded),
                        ),
                        id: Some(func_call.id.clone()),
                        thought_signature: None,
                    });
                }
            }
        }

        Content { role: "model".to_string(), parts }
    });

    let usage_metadata = resp.usage.as_ref().map(|u| {
        let mut meta = UsageMetadata {
            prompt_token_count: u.prompt_tokens as i32,
            candidates_token_count: u.completion_tokens as i32,
            total_token_count: u.total_tokens as i32,
            ..Default::default()
        };
        if let Some(ref details) = u.prompt_tokens_details {
            meta.cache_read_input_token_count = details.cached_tokens.map(|t| t as i32);
            meta.audio_input_token_count = details.audio_tokens.map(|t| t as i32);
        }
        if let Some(ref details) = u.completion_tokens_details {
            meta.thinking_token_count = details.reasoning_tokens.map(|t| t as i32);
            meta.audio_output_token_count = details.audio_tokens.map(|t| t as i32);
        }
        meta
    });

    let refused = resp
        .choices
        .first()
        .is_some_and(|c| c.message.refusal.as_ref().is_some_and(|r| !r.is_empty()));
    let finish_reason = resp.choices.first().and_then(|c| c.finish_reason).map(|fr| match fr {
        _ if refused => FinishReason::Refusal,
        OaiFinishReason::Stop => FinishReason::Stop,
        OaiFinishReason::Length => FinishReason::MaxTokens,
        OaiFinishReason::ToolCalls => FinishReason::Stop,
        OaiFinishReason::ContentFilter => FinishReason::Safety,
        OaiFinishReason::FunctionCall => FinishReason::Stop,
    });
    let tool_call_turn = resp.choices.first().is_some_and(|choice| {
        matches!(
            choice.finish_reason,
            Some(OaiFinishReason::ToolCalls | OaiFinishReason::FunctionCall)
        )
    }) || content.as_ref().is_some_and(Content::has_function_calls);

    LlmResponse {
        content,
        usage_metadata,
        finish_reason,
        citation_metadata: None,
        partial: false,
        turn_complete: !tool_call_turn,
        interrupted: false,
        error_code: None,
        error_message: None,
        provider_metadata: None,
        interaction_id: None,
        model: Some(resp.model.clone()).filter(|model| !model.is_empty()),
        provider: None,
    }
}

// Shared with the other Chat Completions providers.
pub(crate) use crate::usage_json::chat_completions as usage_metadata_from_raw;

/// Reads a Chat Completions `content` value: a string, or the list of typed chunks Mistral
/// returns while a model reasons (<https://docs.mistral.ai/inference/conversations/reasoning>).
///
/// Returns one `Part::Thinking` per `thinking` chunk, with its signature, and the text of every
/// `text` chunk joined in order. A `thinking` chunk holds a list of text chunks; other chunk
/// types carry no answer text and are skipped.
pub(crate) fn content_chunks(content: Option<&serde_json::Value>) -> (Vec<Part>, String) {
    let mut thinking = Vec::new();
    let mut text = String::new();
    let Some(serde_json::Value::Array(chunks)) = content else {
        if let Some(content) = content.and_then(serde_json::Value::as_str) {
            text.push_str(content);
        }
        return (thinking, text);
    };
    let text_of = |chunk: &serde_json::Value| {
        chunk.get("text").and_then(serde_json::Value::as_str).unwrap_or_default().to_string()
    };
    for chunk in chunks {
        match chunk.get("type").and_then(serde_json::Value::as_str) {
            Some("text") => text.push_str(&text_of(chunk)),
            Some("thinking") => {
                // An inner text chunk may leave out its `type`, which defaults to `text`.
                let trace: String = chunk
                    .get("thinking")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|inner| {
                        inner.get("type").and_then(serde_json::Value::as_str).unwrap_or("text")
                            == "text"
                    })
                    .map(text_of)
                    .collect();
                let signature =
                    chunk.get("signature").and_then(serde_json::Value::as_str).map(str::to_string);
                // A closing chunk may hold only the signature of the block it ends.
                if !trace.is_empty() || signature.is_some() {
                    thinking.push(Part::Thinking { thinking: trace, signature });
                }
            }
            other => {
                tracing::debug!(
                    chunk.kind = other.unwrap_or("untyped"),
                    "content chunk without answer text skipped"
                );
            }
        }
    }
    (thinking, text)
}

/// Convert a raw OpenAI JSON response to ADK LlmResponse.
///
/// Unlike [`from_openai_response`], this parses the raw JSON directly so it can
/// extract fields that `async-openai` does not model, such as `reasoning_content`
/// returned by reasoning models (o3, gpt-5-mini, etc.).
///
/// Text-encoded tool calls are recognised only for tools in `declared_tools`.
pub(crate) fn from_raw_openai_response(
    provider: &str,
    json: &serde_json::Value,
    declared_tools: &HashSet<String>,
) -> LlmResponse {
    let choice = json.get("choices").and_then(|c| c.get(0));
    // The model declined in `message.refusal`: the refusal is the response's text, and the turn
    // finishes with `Refusal` (https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create).
    let refusal = choice
        .and_then(|choice| choice.pointer("/message/refusal"))
        .and_then(serde_json::Value::as_str)
        .filter(|refusal| !refusal.is_empty());

    let content = choice.map(|choice| {
        let message = &choice["message"];
        let mut parts = Vec::new();

        // Extract reasoning_content (returned by reasoning models like o3, gpt-5-mini)
        // Fallback to "reasoning" field for OpenRouter, Kilo Gateway, SambaNova, Cerebras, Groq
        let reasoning = message
            .get("reasoning_content")
            .or_else(|| message.get("reasoning"))
            .and_then(|v| v.as_str());
        if let Some(reasoning) = reasoning
            && !reasoning.is_empty()
        {
            parts.push(Part::Thinking { thinking: reasoning.to_string(), signature: None });
        }

        // Extract visible text content (skip empty strings)
        let (thinking, text) = content_chunks(message.get("content"));
        parts.extend(thinking);
        if !text.is_empty() {
            // Check for text-based tool calls (Qwen, Llama, Mistral Nemo format)
            // to declared tools before adding as plain text
            if let Some(parsed_parts) =
                crate::tool_call_parser::parse_declared_tool_calls(&text, declared_tools)
            {
                parts.extend(parsed_parts);
            } else {
                parts.push(Part::Text { text });
            }
        }

        if let Some(refusal) = refusal {
            parts.push(Part::Text { text: refusal.to_string() });
        }

        // Extract structured tool calls (OpenAI native format)
        if let Some(tool_calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tool_calls {
                let func = &tc["function"];
                if let Some(name) = func.get("name").and_then(|n| n.as_str()) {
                    let args = crate::tool_args::tool_call_arguments(
                        provider,
                        name,
                        func.get("arguments"),
                    );
                    let id = tc.get("id").and_then(|i| i.as_str()).map(String::from);
                    parts.push(Part::FunctionCall {
                        name: name.to_string(),
                        args,
                        id,
                        thought_signature: None,
                    });
                }
            }
        }

        Content { role: "model".to_string(), parts }
    });

    // Parse usage metadata
    let usage_metadata = json.get("usage").and_then(usage_metadata_from_raw);

    // Parse finish reason
    let finish_reason = if refusal.is_some() {
        Some(FinishReason::Refusal)
    } else {
        choice.and_then(|c| c.get("finish_reason")).and_then(|v| v.as_str()).map(|fr| match fr {
            "stop" | "tool_calls" | "function_call" => FinishReason::Stop,
            "length" => FinishReason::MaxTokens,
            "content_filter" => FinishReason::Safety,
            _ => FinishReason::Other,
        })
    };
    let tool_call_turn = choice
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|reason| matches!(reason, "tool_calls" | "function_call"))
        || content.as_ref().is_some_and(Content::has_function_calls);

    LlmResponse {
        content,
        usage_metadata,
        finish_reason,
        citation_metadata: None,
        partial: false,
        turn_complete: !tool_call_turn,
        interrupted: false,
        error_code: None,
        error_message: None,
        provider_metadata: choice
            .and_then(|choice| choice.get("logprobs"))
            .filter(|logprobs| !logprobs.is_null())
            .map(|logprobs| serde_json::json!({"logprobs": logprobs})),
        interaction_id: None,
        model: json
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|model| !model.is_empty())
            .map(str::to_string),
        provider: None,
    }
}

pub(crate) use crate::tool_args::decode_tool_call_arguments;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_text() {
        let parts = vec![
            Part::Text { text: "Hello".to_string() },
            Part::Text { text: "World".to_string() },
        ];
        assert_eq!(extract_text(&parts), "Hello\nWorld");
    }

    #[test]
    fn test_extract_text_excludes_thinking() {
        let parts = vec![
            Part::Thinking { thinking: "private reasoning".to_string(), signature: None },
            Part::Text { text: "visible answer".to_string() },
        ];

        assert_eq!(extract_text(&parts), "visible answer");
        assert_eq!(extract_reasoning_content(&parts).as_deref(), Some("private reasoning"));
    }

    #[test]
    fn test_assistant_message_does_not_expose_thinking() {
        let content = Content {
            role: "assistant".to_string(),
            parts: vec![
                Part::Thinking { thinking: "private reasoning".to_string(), signature: None },
                Part::Text { text: "visible answer".to_string() },
            ],
        };

        let message = serde_json::to_value(content_to_message(&content, false)).unwrap();
        assert_eq!(message["content"], "visible answer");
        assert!(!message.to_string().contains("private reasoning"));
    }

    #[test]
    fn test_user_message_with_inline_data_produces_array_content() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::Text { text: "What is in this image?".to_string() },
                Part::inline_data("image/png", vec![0x89, 0x50, 0x4E, 0x47]), // PNG magic bytes
            ],
        };
        let msg = content_to_message(&content, false);

        // Should produce a user message with Array content (not Text)
        if let ChatCompletionRequestMessage::User(user_msg) = &msg {
            match &user_msg.content {
                ChatCompletionRequestUserMessageContent::Array(parts) => {
                    assert_eq!(parts.len(), 2);
                    // First part should be text
                    assert!(matches!(
                        &parts[0],
                        ChatCompletionRequestUserMessageContentPart::Text(t) if t.text == "What is in this image?"
                    ));
                    // Second part should be image URL with data URI
                    if let ChatCompletionRequestUserMessageContentPart::ImageUrl(img) = &parts[1] {
                        assert!(img.image_url.url.starts_with("data:image/png;base64,"));
                        // Regression (issue #395): detail must be an explicit level,
                        // never `None` (which serializes as invalid `"detail": null`).
                        assert_eq!(img.image_url.detail, Some(ImageDetail::Auto));
                    } else {
                        panic!("Expected ImageUrl part");
                    }
                }
                _ => panic!("Expected Array content for message with InlineData"),
            }
        } else {
            panic!("Expected User message");
        }
    }

    #[test]
    fn test_user_message_with_attachment_does_not_expose_thinking() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::Thinking { thinking: "private reasoning".to_string(), signature: None },
                Part::Text { text: "Describe this".to_string() },
                Part::inline_data("image/png", vec![0x89, 0x50, 0x4E, 0x47]),
            ],
        };
        let message = content_to_message(&content, false);

        let ChatCompletionRequestMessage::User(user_message) = message else {
            panic!("Expected User message");
        };
        let ChatCompletionRequestUserMessageContent::Array(parts) = user_message.content else {
            panic!("Expected Array content");
        };

        assert_eq!(parts.len(), 2);
        assert!(matches!(
            &parts[0],
            ChatCompletionRequestUserMessageContentPart::Text(text) if text.text == "Describe this"
        ));
        assert!(!parts.iter().any(|part| matches!(
            part,
            ChatCompletionRequestUserMessageContentPart::Text(text)
                if text.text.contains("private reasoning")
        )));
    }

    #[test]
    fn test_user_message_with_multiple_attachments() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::Text { text: "Compare these".to_string() },
                Part::inline_data("image/jpeg", vec![0xFF, 0xD8]),
                Part::inline_data("image/png", vec![0x89, 0x50]),
            ],
        };
        let msg = content_to_message(&content, false);

        if let ChatCompletionRequestMessage::User(user_msg) = &msg {
            if let ChatCompletionRequestUserMessageContent::Array(parts) = &user_msg.content {
                assert_eq!(parts.len(), 3); // 1 text + 2 images
            } else {
                panic!("Expected Array content");
            }
        } else {
            panic!("Expected User message");
        }
    }

    #[test]
    fn test_user_message_with_audio_inline_data_uses_input_audio_part() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::Text { text: "Transcribe this".to_string() },
                Part::inline_data("audio/wav", vec![0x52, 0x49, 0x46, 0x46]),
            ],
        };
        let msg = content_to_message(&content, false);

        if let ChatCompletionRequestMessage::User(user_msg) = &msg {
            if let ChatCompletionRequestUserMessageContent::Array(parts) = &user_msg.content {
                assert_eq!(parts.len(), 2);
                assert!(
                    matches!(&parts[1], ChatCompletionRequestUserMessageContentPart::InputAudio(_)),
                    "expected input audio part for wav mime type"
                );
            } else {
                panic!("Expected Array content");
            }
        } else {
            panic!("Expected User message");
        }
    }

    #[test]
    fn pdf_inline_data_uses_file_part_for_openai() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::inline_data("application/pdf", b"%PDF".to_vec()),
                Part::InlineData {
                    mime_type: "application/pdf".to_string(),
                    data: b"%PDF".to_vec(),
                    uri: Some("https://example.com/files/q3-report.pdf?sig=abc".to_string()),
                    annotations: None,
                },
            ],
        };
        let message = serde_json::to_value(content_to_message(&content, true)).unwrap();
        assert_eq!(
            message["content"],
            serde_json::json!([
                {
                    "type": "file",
                    "file": {
                        "filename": "document.pdf",
                        "file_data": "data:application/pdf;base64,JVBERg=="
                    }
                },
                {
                    "type": "file",
                    "file": {
                        "filename": "q3-report.pdf",
                        "file_data": "data:application/pdf;base64,JVBERg=="
                    }
                }
            ])
        );
    }

    #[test]
    fn pdf_inline_data_falls_back_to_text_for_other_compatible_providers() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![Part::inline_data("application/pdf", b"%PDF".to_vec())],
        };
        let message = serde_json::to_value(content_to_message(&content, false)).unwrap();
        assert_eq!(
            message["content"],
            serde_json::json!([{
                "type": "text",
                "text": "<attachment mime_type=\"application/pdf\" encoding=\"base64\">JVBERg==</attachment>"
            }])
        );
    }

    #[test]
    fn test_user_message_with_file_data_falls_back_to_text_part() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![Part::FileData {
                mime_type: "application/pdf".to_string(),
                file_uri: "https://example.com/report.pdf".to_string(),
                annotations: None,
            }],
        };
        let msg = content_to_message(&content, false);

        if let ChatCompletionRequestMessage::User(user_msg) = &msg {
            if let ChatCompletionRequestUserMessageContent::Array(parts) = &user_msg.content {
                assert_eq!(parts.len(), 1);
                if let ChatCompletionRequestUserMessageContentPart::Text(text_part) = &parts[0] {
                    assert!(text_part.text.contains("https://example.com/report.pdf"));
                    assert!(text_part.text.contains("application/pdf"));
                } else {
                    panic!("Expected text part for file uri attachment");
                }
            } else {
                panic!("Expected Array content");
            }
        } else {
            panic!("Expected User message");
        }
    }

    #[test]
    fn test_user_message_with_image_file_data_maps_to_image_url() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![
                Part::Text { text: "Describe this".to_string() },
                Part::FileData {
                    mime_type: "image/jpeg".to_string(),
                    file_uri: "https://example.com/photo.jpg".to_string(),
                    annotations: None,
                },
            ],
        };
        let msg = content_to_message(&content, false);

        if let ChatCompletionRequestMessage::User(user_msg) = &msg {
            if let ChatCompletionRequestUserMessageContent::Array(parts) = &user_msg.content {
                assert_eq!(parts.len(), 2);
                if let ChatCompletionRequestUserMessageContentPart::ImageUrl(img) = &parts[1] {
                    assert_eq!(img.image_url.url, "https://example.com/photo.jpg");
                    // Regression (issue #395): explicit detail level, never `None`.
                    assert_eq!(img.image_url.detail, Some(ImageDetail::Auto));
                } else {
                    panic!("Expected ImageUrl part for image FileData");
                }
            } else {
                panic!("Expected Array content");
            }
        } else {
            panic!("Expected User message");
        }
    }

    #[test]
    fn test_user_message_text_only_stays_text_content() {
        let content = Content {
            role: "user".to_string(),
            parts: vec![Part::Text { text: "Hello".to_string() }],
        };
        let msg = content_to_message(&content, false);

        if let ChatCompletionRequestMessage::User(user_msg) = &msg {
            assert!(matches!(
                &user_msg.content,
                ChatCompletionRequestUserMessageContent::Text(t) if t == "Hello"
            ));
        } else {
            panic!("Expected User message");
        }
    }

    #[test]
    fn typed_response_normalizes_empty_tool_arguments() {
        let response: CreateChatCompletionResponse = serde_json::from_value(serde_json::json!({
            "id": "chatcmpl_empty",
            "object": "chat.completion",
            "created": 0,
            "model": "compatible-model",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_empty",
                        "type": "function",
                        "function": {"name": "no_args", "arguments": "null"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("typed response should deserialize");

        let converted = from_openai_response(&response);
        let parts = converted.content.expect("tool content").parts;
        assert!(matches!(
            &parts[0],
            Part::FunctionCall { args, .. } if args == &serde_json::json!({})
        ));
        assert!(converted.error_code.is_none());
        assert!(!converted.turn_complete);
    }

    #[test]
    fn typed_response_marks_malformed_tool_arguments() {
        let response: CreateChatCompletionResponse = serde_json::from_value(serde_json::json!({
            "id": "chatcmpl_invalid",
            "object": "chat.completion",
            "created": 0,
            "model": "compatible-model",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_invalid",
                        "type": "function",
                        "function": {"name": "bash", "arguments": "{\"command\":\""}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("typed response should deserialize");

        let converted = from_openai_response(&response);
        assert!(converted.error_code.is_none());
        assert!(!converted.turn_complete, "the call still needs an answer");
        let parts = converted.content.expect("tool content").parts;
        assert!(matches!(
            parts.as_slice(),
            [Part::FunctionCall { args, .. }] if adk_core::invalid_tool_arguments_reason(args).is_some()
        ));
    }

    #[test]
    fn test_raw_response_extracts_reasoning_content() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "reasoning_content": "Let me think about this...",
                    "content": "Hello!"
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 50,
                "total_tokens": 60,
                "completion_tokens_details": { "reasoning_tokens": 40 }
            }
        });

        let resp = from_raw_openai_response("openai", &json, &HashSet::new());
        let content = resp.content.unwrap();
        assert_eq!(content.parts.len(), 2);
        assert!(
            matches!(&content.parts[0], Part::Thinking { thinking, .. } if thinking == "Let me think about this...")
        );
        assert!(matches!(&content.parts[1], Part::Text { text } if text == "Hello!"));
        assert_eq!(resp.usage_metadata.unwrap().thinking_token_count, Some(40));
    }

    fn raw_text_response(text: &str) -> serde_json::Value {
        serde_json::json!({
            "choices": [{
                "message": {"role": "assistant", "content": text},
                "finish_reason": "stop"
            }]
        })
    }

    #[test]
    fn json_fence_without_declared_tools_stays_text() {
        let text = "```json\n{\"name\":\"Alice\",\"age\":30}\n```";

        let resp = from_raw_openai_response("openai", &raw_text_response(text), &HashSet::new());

        assert_eq!(resp.content.unwrap().parts, vec![Part::Text { text: text.to_string() }]);
    }

    #[test]
    fn json_fence_naming_no_declared_tool_stays_text() {
        let text = "```json\n{\"name\":\"Alice\",\"age\":30}\n```";
        let declared = HashSet::from(["lookup".to_string()]);

        let resp = from_raw_openai_response("openai", &raw_text_response(text), &declared);

        assert_eq!(resp.content.unwrap().parts, vec![Part::Text { text: text.to_string() }]);
    }

    #[test]
    fn json_fence_calling_declared_tool_parses_and_keeps_trailing_text() {
        let text =
            "```json\n{\"name\":\"lookup\",\"arguments\":{\"id\":7}}\n```\nThen I will summarize.";
        let declared = HashSet::from(["lookup".to_string()]);

        let resp = from_raw_openai_response("openai", &raw_text_response(text), &declared);

        assert_eq!(
            resp.content.unwrap().parts,
            vec![
                Part::FunctionCall {
                    name: "lookup".to_string(),
                    args: serde_json::json!({"id": 7}),
                    id: None,
                    thought_signature: None,
                },
                Part::Text { text: "\nThen I will summarize.".to_string() },
            ]
        );
    }

    #[test]
    fn test_raw_response_skips_empty_content() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": ""
                },
                "finish_reason": "length"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 64,
                "total_tokens": 74,
                "completion_tokens_details": { "reasoning_tokens": 64 }
            }
        });

        let resp = from_raw_openai_response("openai", &json, &HashSet::new());
        let content = resp.content.unwrap();
        assert!(content.parts.is_empty(), "empty text should be filtered out");
        assert_eq!(resp.finish_reason, Some(FinishReason::MaxTokens));
    }

    #[test]
    fn test_raw_response_extracts_tool_calls() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_abc123",
                        "type": "function",
                        "function": {
                            "name": "get_weather",
                            "arguments": "{\"city\":\"Paris\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30 }
        });

        let resp = from_raw_openai_response("openai", &json, &HashSet::new());
        let content = resp.content.unwrap();
        assert_eq!(content.parts.len(), 1);
        if let Part::FunctionCall { name, args, id, .. } = &content.parts[0] {
            assert_eq!(name, "get_weather");
            assert_eq!(args["city"], "Paris");
            assert_eq!(id.as_deref(), Some("call_abc123"));
        } else {
            panic!("Expected FunctionCall part");
        }
        assert!(!resp.turn_complete, "tool-call turns must remain open for execution");
    }

    #[test]
    fn test_raw_response_accepts_structured_and_empty_tool_arguments() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_structured",
                            "type": "function",
                            "function": {
                                "name": "bash",
                                "arguments": {"command": "pwd"}
                            }
                        },
                        {
                            "id": "call_empty",
                            "type": "function",
                            "function": {
                                "name": "no_args",
                                "arguments": "   "
                            }
                        },
                        {
                            "id": "call_empty_array",
                            "type": "function",
                            "function": {
                                "name": "no_args_array",
                                "arguments": []
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        });

        let response = from_raw_openai_response("openai", &json, &HashSet::new());
        let parts = response.content.expect("tool content").parts;
        assert!(matches!(
            &parts[0],
            Part::FunctionCall { name, args, .. }
                if name == "bash" && args == &serde_json::json!({"command": "pwd"})
        ));
        assert!(matches!(
            &parts[1],
            Part::FunctionCall { name, args, .. }
                if name == "no_args" && args == &serde_json::json!({})
        ));
        assert!(matches!(
            &parts[2],
            Part::FunctionCall { name, args, .. }
                if name == "no_args_array" && args == &serde_json::json!({})
        ));
    }

    #[test]
    fn test_raw_response_marks_malformed_tool_arguments() {
        for (arguments, reason) in [
            (serde_json::json!("{\"command\":\""), "not valid JSON"),
            (serde_json::json!(["pwd"]), "array"),
        ] {
            let json = serde_json::json!({
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_invalid",
                            "type": "function",
                            "function": { "name": "bash", "arguments": arguments }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            });

            let response = from_raw_openai_response("openai", &json, &HashSet::new());
            assert!(response.error_code.is_none());
            assert!(!response.turn_complete, "the call still needs an answer");
            let parts = response.content.expect("tool content").parts;
            let [Part::FunctionCall { name, args, .. }] = parts.as_slice() else {
                panic!("expected one call, got {parts:?}");
            };
            assert_eq!(name, "bash");
            let found = adk_core::invalid_tool_arguments_reason(args).expect("marked arguments");
            assert!(found.contains(reason), "{found}");
        }
    }

    #[test]
    fn test_raw_response_standard_text() {
        let json = serde_json::json!({
            "choices": [{
                "message": { "role": "assistant", "content": "Hello there!" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
        });

        let resp = from_raw_openai_response("openai", &json, &HashSet::new());
        let content = resp.content.unwrap();
        assert_eq!(content.parts.len(), 1);
        assert!(matches!(&content.parts[0], Part::Text { text } if text == "Hello there!"));
        assert_eq!(resp.finish_reason, Some(FinishReason::Stop));
        let usage = resp.usage_metadata.unwrap();
        assert_eq!(usage.prompt_token_count, 5);
        assert_eq!(usage.candidates_token_count, 3);
    }

    // The non-streamed reply shape of https://docs.mistral.ai/inference/conversations/reasoning.
    #[test]
    fn raw_response_reads_mistral_thinking_and_text_chunks() {
        let json = serde_json::json!({
            "id": "0d93cd053f4c4b3ca627ccd07cf2f18c",
            "created": 1_773_842_038,
            "model": "mistral-small-2603",
            "usage": {
                "prompt_tokens": 77,
                "total_tokens": 1191,
                "completion_tokens": 1114,
                "prompt_tokens_details": {"cached_tokens": 0}
            },
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "tool_calls": null,
                    "content": [
                        {
                            "type": "thinking",
                            "thinking": [{
                                "type": "text",
                                "text": "S2 is 9, so S3 is 11 and John is 22."
                            }]
                        },
                        {"type": "text", "text": "John is 22 years old."}
                    ]
                }
            }]
        });

        let resp = from_raw_openai_response("mistral", &json, &HashSet::new());

        assert_eq!(
            resp.content.unwrap().parts,
            vec![
                Part::Thinking {
                    thinking: "S2 is 9, so S3 is 11 and John is 22.".to_string(),
                    signature: None,
                },
                Part::Text { text: "John is 22 years old.".to_string() },
            ]
        );
        assert_eq!(resp.finish_reason, Some(FinishReason::Stop));
        assert!(resp.turn_complete);
        assert_eq!(resp.usage_metadata.unwrap().total_token_count, 1191);
    }

    // Chunk shapes of the `ThinkChunk`, `TextChunk` and `ReferenceChunk` schemas in
    // https://docs.mistral.ai/openapi.yaml.
    #[test]
    fn content_chunks_keep_signatures_and_skip_chunks_without_answer_text() {
        let content = serde_json::json!([
            {
                "type": "thinking",
                "thinking": [
                    {"type": "text", "text": "First, "},
                    {"text": "then."},
                    {"type": "reference", "reference_ids": [1]}
                ],
                "signature": "sig-1",
                "closed": true
            },
            {"type": "thinking", "thinking": [], "signature": "sig-2"},
            {"type": "thinking", "thinking": []},
            {"type": "text", "text": "The answer"},
            {"type": "reference", "reference_ids": [1]},
            {"type": "text", "text": " is 42."}
        ]);

        assert_eq!(
            content_chunks(Some(&content)),
            (
                vec![
                    Part::Thinking {
                        thinking: "First, then.".to_string(),
                        signature: Some("sig-1".to_string()),
                    },
                    Part::Thinking {
                        thinking: String::new(),
                        signature: Some("sig-2".to_string())
                    },
                ],
                "The answer is 42.".to_string()
            )
        );
        assert_eq!(
            content_chunks(Some(&serde_json::json!("plain"))),
            (Vec::new(), "plain".to_string())
        );
        for absent in [None, Some(&serde_json::Value::Null)] {
            assert_eq!(content_chunks(absent), (Vec::new(), String::new()));
        }
    }

    #[test]
    fn raw_response_parses_declared_tool_calls_in_text_chunks() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": [{"type": "text", "text": "Look it up."}]},
                        {"type": "text", "text": "[TOOL_CALLS][{\"name\":\"lookup\",\"arguments\":{\"q\":\"x\"}}]"}
                    ]
                },
                "finish_reason": "stop"
            }]
        });
        let declared = HashSet::from(["lookup".to_string()]);

        let parts = from_raw_openai_response("mistral", &json, &declared).content.unwrap().parts;

        assert!(
            matches!(
                &parts[..],
                [Part::Thinking { thinking, .. }, Part::FunctionCall { name, args, .. }]
                    if thinking == "Look it up." && name == "lookup" && args["q"] == "x"
            ),
            "{parts:?}"
        );
    }

    #[test]
    fn raw_response_preserves_complete_provider_usage() {
        let provider_usage = serde_json::json!({
            "prompt_tokens": 120,
            "completion_tokens": 30,
            "total_tokens": 150,
            "prompt_tokens_details": {
                "cached_tokens": 80,
                "cache_write_tokens": 12,
                "audio_tokens": 4
            },
            "completion_tokens_details": {
                "reasoning_tokens": 18,
                "audio_tokens": 2
            },
            "provider_meter": {"units": 9}
        });
        let json = serde_json::json!({
            "choices": [{
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }],
            "usage": provider_usage.clone()
        });

        let response = from_raw_openai_response("openai", &json, &HashSet::new());
        let usage = response.usage_metadata.expect("usage should be parsed");

        assert_eq!(usage.prompt_token_count, 120);
        assert_eq!(usage.candidates_token_count, 30);
        assert_eq!(usage.total_token_count, 150);
        assert_eq!(usage.cache_read_input_token_count, Some(80));
        assert_eq!(usage.cache_creation_input_token_count, Some(12));
        assert_eq!(usage.thinking_token_count, Some(18));
        assert_eq!(usage.audio_input_token_count, Some(4));
        assert_eq!(usage.audio_output_token_count, Some(2));
        assert_eq!(usage.provider_usage, Some(provider_usage));
    }

    #[test]
    fn test_convert_tools() {
        use super::super::schema_adapter::OpenAiSchemaAdapter;

        let mut tools = adk_core::ToolDeclarations::new();
        tools.insert(
            "get_weather".to_string(),
            serde_json::json!({
                "description": "Get weather for a city",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "city": { "type": "string" }
                    }
                }
            }),
        );

        let adapter = OpenAiSchemaAdapter;
        let cache = SchemaCache::for_adapter(std::sync::Arc::new(OpenAiSchemaAdapter));
        let openai_tools = convert_tools(&tools, &adapter, &cache);
        assert_eq!(openai_tools.len(), 1);
        if let ChatCompletionTools::Function(tool) = &openai_tools[0] {
            assert_eq!(tool.function.name, "get_weather");
        } else {
            panic!("Expected Function variant");
        }
    }

    #[test]
    fn convert_tools_keeps_declaration_order() {
        use super::super::schema_adapter::OpenAiSchemaAdapter;

        let adapter = OpenAiSchemaAdapter;
        let cache = SchemaCache::for_adapter(std::sync::Arc::new(OpenAiSchemaAdapter));
        let tools = adk_core::ToolDeclarations::from_iter([
            ("zeta".to_string(), serde_json::json!({})),
            ("alpha".to_string(), serde_json::json!({})),
            ("middle".to_string(), serde_json::json!({})),
        ]);
        let names = convert_tools(&tools, &adapter, &cache)
            .into_iter()
            .map(|tool| match tool {
                ChatCompletionTools::Function(tool) => tool.function.name,
                ChatCompletionTools::Custom(_) => panic!("expected a function tool"),
            })
            .collect::<Vec<_>>();

        assert_eq!(names, ["zeta", "alpha", "middle"]);
    }

    /// Regression test for issue #395.
    ///
    /// A serialized image request must never carry `"detail": null` — strict
    /// OpenAI-compatible gateways validate `detail` against the literal set
    /// `{auto, low, high}` and reject `null` with HTTP 400. We emit the API
    /// default `"auto"` instead. This test serializes both the inline-data and
    /// file-URI image paths and asserts the wire format is valid.
    #[test]
    fn test_image_detail_serializes_as_auto_not_null() {
        for part in [
            Part::inline_data("image/png", vec![0x89, 0x50, 0x4E, 0x47]),
            Part::FileData {
                mime_type: "image/jpeg".to_string(),
                file_uri: "https://example.com/photo.jpg".to_string(),
                annotations: None,
            },
        ] {
            let content = Content {
                role: "user".to_string(),
                parts: vec![Part::Text { text: "describe".to_string() }, part],
            };
            let msg = content_to_message(&content, false);
            let json = serde_json::to_string(&msg).expect("message serializes");

            assert!(
                !json.contains("\"detail\":null"),
                "serialized request must not contain `\"detail\":null`: {json}"
            );
            assert!(
                json.contains("\"detail\":\"auto\""),
                "serialized request should carry `\"detail\":\"auto\"`: {json}"
            );
        }
    }
}
