//! Chat requests and responses between the ADK [`Llm`](adk_core::Llm) interface and mistral.rs,
//! shared by the text, vision and adapter models.

use std::sync::Arc;

use adk_core::{
    AdkError, Content, ErrorCategory, ErrorComponent, LlmRequest, LlmResponse, LlmResponseStream,
    Part,
};
use either::Either;
use futures::StreamExt;
use image::DynamicImage;
use indexmap::IndexMap;
use mistralrs::{
    AudioInput, Constraint, CustomLogitsProcessor, MessageContent, ModelCategory, RequestBuilder,
    RequestLike, RequestMessage, ResponseOk, SamplingParams, StopTokens, TextMessageRole, Tool,
    ToolChoice, WebSearchOptions,
};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::config::MistralRsConfig;
use crate::convert::{self, AudioFormat, ImageFormat, PROVIDER};
use crate::tracing_utils::log_inference_complete;

/// A chat request for mistral.rs built from an [`LlmRequest`] by [`chat_request`].
///
/// mistral.rs's `RequestBuilder` cannot attach structured tool calls to an assistant message
/// (`add_message_with_tool_call` stores them under a `function` key that chat templates do not
/// read) or a function name to a tool message, so those fields are merged into the messages
/// when the request is sent.
pub(crate) struct ChatRequest {
    builder: RequestBuilder,
    message_fields: Vec<(usize, &'static str, MessageContent)>,
}

impl RequestLike for ChatRequest {
    fn messages_ref(&self) -> &[IndexMap<String, MessageContent>] {
        self.builder.messages_ref()
    }

    fn images_ref(&self) -> &[DynamicImage] {
        self.builder.images_ref()
    }

    fn take_messages(&mut self) -> RequestMessage {
        let mut message = self.builder.take_messages();
        match &mut message {
            RequestMessage::Chat { messages, .. }
            | RequestMessage::MultimodalChat { messages, .. } => {
                for (index, key, value) in self.message_fields.drain(..) {
                    if let Some(entry) = messages.get_mut(index) {
                        entry.insert(key.to_string(), value);
                    }
                }
            }
            // A chat builder produces only chat messages.
            RequestMessage::Completion { .. }
            | RequestMessage::CompletionTokens(_)
            | RequestMessage::ImageGeneration { .. }
            | RequestMessage::SpeechGeneration { .. }
            | RequestMessage::Embedding { .. }
            | RequestMessage::EmbeddingTokens { .. } => {}
        }
        message
    }

    fn take_logits_processors(&mut self) -> Option<Vec<Arc<dyn CustomLogitsProcessor>>> {
        self.builder.take_logits_processors()
    }

    fn take_adapters(&mut self) -> Option<Vec<String>> {
        self.builder.take_adapters()
    }

    fn return_logprobs(&self) -> bool {
        RequestLike::return_logprobs(&self.builder)
    }

    fn enable_search(&self) -> Option<bool> {
        RequestLike::enable_search(&self.builder)
    }

    fn take_constraint(&mut self) -> Constraint {
        self.builder.take_constraint()
    }

    fn take_tools(&mut self) -> Option<(Vec<Tool>, ToolChoice)> {
        self.builder.take_tools()
    }

    fn take_sampling_params(&mut self) -> SamplingParams {
        self.builder.take_sampling_params()
    }

    fn take_web_search_options(&mut self) -> Option<WebSearchOptions> {
        self.builder.take_web_search_options()
    }

    fn truncate_sequence(&self) -> bool {
        RequestLike::truncate_sequence(&self.builder)
    }

    fn resolve_pending_prefixes(&mut self, category: &ModelCategory) {
        self.builder.resolve_pending_prefixes(category);
    }
}

/// Builds the mistral.rs request for `request`.
///
/// - **History**: function calls become an assistant message's `tool_calls`, and function
///   responses become `tool` messages with the call's ID and the function's name. A call
///   without an ID gets one, and its response, also without an ID, takes it by function name.
///   Earlier thinking is not sent back.
/// - **Tools**: the request's declarations, with automatic tool choice; `adk-core` has no
///   tool-choice setting.
/// - **Sampling**: the request's `GenerateContentConfig` over `config`'s defaults; without a
///   temperature, top-p or top-k the decoding is greedy. `response_schema` is not sent: with
///   mistral.rs 0.8.1's schema constraint, a model whose tokenizer and chat template name
///   different end tokens (Qwen 3 GGUF) keeps generating end tokens after the JSON until the
///   token limit.
/// - **Media**: with `media`, image and audio parts go to the model; otherwise they are
///   dropped with a warning. `adapter` selects a LoRA or X-LoRA adapter.
///
/// # Errors
///
/// Fails with `model.unsupported_config` for a config field mistral.rs cannot honour
/// (`seed`, `top_logprobs`, `response_modalities`), with `model.mistralrs.invalid_request` for
/// a non-positive `top_k` or token limit, and with the converted [`MistralRsError`](crate::MistralRsError) for a tool
/// declaration or media part that cannot be converted.
pub(crate) fn chat_request(
    request: &LlmRequest,
    config: &MistralRsConfig,
    media: bool,
    adapter: Option<String>,
) -> adk_core::Result<ChatRequest> {
    let generation = request.config.as_ref();
    let invalid = |message: String, code: &'static str| {
        AdkError::new(ErrorComponent::Model, ErrorCategory::InvalidInput, code, message)
            .with_provider(PROVIDER)
    };
    if let Some(generation) = generation {
        let unsupported: Vec<&str> = [
            ("`seed`", generation.seed.is_some()),
            ("`top_logprobs`", generation.top_logprobs.is_some()),
            ("`response_modalities`", generation.response_modalities.is_some()),
        ]
        .into_iter()
        .filter_map(|(field, set)| set.then_some(field))
        .collect();
        if !unsupported.is_empty() {
            return Err(invalid(
                format!(
                    "the mistralrs client does not support {}; remove it from the \
                     GenerateContentConfig, or use a provider that supports it",
                    unsupported.join(", ")
                ),
                "model.unsupported_config",
            ));
        }
        if generation.effort.is_some() {
            debug!("mistral.rs has no reasoning-effort control; the effort is ignored");
        }
    }

    let mut builder = RequestBuilder::new();
    let mut message_fields = Vec::new();
    // Calls the history carries without an ID, waiting for their responses.
    let mut unanswered: Vec<(String, String)> = Vec::new();
    let mut generated_ids = 0;
    let mut next_id = || {
        generated_ids += 1;
        format!("call_{generated_ids}")
    };

    for content in &request.contents {
        let role = match content.role.as_str() {
            "model" | "assistant" => TextMessageRole::Assistant,
            "system" => TextMessageRole::System,
            // "user", "function" and "tool" contents, and roles mistral.rs has no name for.
            _ => TextMessageRole::User,
        };
        let mut text: Vec<&str> = Vec::new();
        let mut images: Vec<DynamicImage> = Vec::new();
        let mut audios: Vec<AudioInput> = Vec::new();
        let mut calls: Vec<IndexMap<String, Value>> = Vec::new();

        for part in &content.parts {
            match part {
                Part::Text { text: part_text } => text.push(part_text),
                Part::Thinking { .. } => {}
                Part::InlineData { mime_type, data, .. } => {
                    let image = ImageFormat::is_supported_mime_type(mime_type);
                    let audio = AudioFormat::is_supported_mime_type(mime_type);
                    if !media || !(image || audio) {
                        warn!(part.mime_type = %mime_type, "mistral.rs model drops an inline part it cannot take");
                    } else if image {
                        images.push(convert::image_from_bytes(data)?);
                    } else {
                        audios.push(convert::audio_from_bytes(data)?);
                    }
                }
                Part::FileData { mime_type, .. } => {
                    warn!(part.mime_type = %mime_type, "mistral.rs model drops a file reference; send the data inline");
                }
                Part::FunctionCall { name, args, id, .. } => {
                    let id = id.clone().unwrap_or_else(|| {
                        let id = next_id();
                        unanswered.push((name.clone(), id.clone()));
                        id
                    });
                    calls.push(IndexMap::from([
                        ("id".to_string(), Value::String(id)),
                        ("type".to_string(), Value::String("function".to_string())),
                        ("function".to_string(), json!({ "name": name, "arguments": args })),
                    ]));
                }
                Part::FunctionResponse { function_response, id, .. } => {
                    let name = &function_response.name;
                    let id = match id {
                        Some(id) => id.clone(),
                        None => match unanswered.iter().position(|(call, _)| call == name) {
                            Some(index) => unanswered.remove(index).1,
                            None => next_id(),
                        },
                    };
                    let body = match &function_response.response {
                        Value::String(body) => body.clone(),
                        other => other.to_string(),
                    };
                    let index = builder.messages_ref().len();
                    builder = builder.add_tool_message(body, id);
                    message_fields.push((index, "name", Either::Left(name.clone())));
                }
                Part::EmbeddedResource { resource } => match resource {
                    adk_core::EmbeddedResource::Text(contents) => text.push(&contents.text),
                    adk_core::EmbeddedResource::Blob(contents) => {
                        warn!(resource.uri = %contents.uri, "mistral.rs model drops a binary resource");
                    }
                },
                // Gemini's built-in tool traffic means nothing to a local model.
                Part::ServerToolCall { .. } | Part::ServerToolResponse { .. } => {}
            }
        }

        let text = text.join("\n");
        if !calls.is_empty() {
            let index = builder.messages_ref().len();
            builder = builder.add_message(TextMessageRole::Assistant, text);
            message_fields.push((index, "tool_calls", Either::Right(calls)));
        } else if !images.is_empty() || !audios.is_empty() {
            builder = builder.add_multimodal_message(role, text, images, audios, Vec::new());
        } else if !text.is_empty() {
            builder = builder.add_message(role, text);
        }
    }

    if !request.tools.is_empty() {
        builder = builder.set_tools(convert::tools_to_mistralrs(&request.tools)?);
    }

    let positive = |field: &str, value: i32| {
        usize::try_from(value).ok().filter(|value| *value > 0).ok_or_else(|| {
            invalid(
                format!("{field} must be positive, got {value}"),
                "model.mistralrs.invalid_request",
            )
        })
    };
    let temperature = generation.and_then(|g| g.temperature).or(config.temperature);
    let top_p = generation.and_then(|g| g.top_p).or(config.top_p);
    let top_k = generation.and_then(|g| g.top_k).or(config.top_k);
    let mut sampling = SamplingParams::deterministic();
    if temperature.is_some() || top_p.is_some() || top_k.is_some() {
        sampling.top_k = top_k.map(|k| positive("top_k", k)).transpose()?;
        sampling.temperature = temperature.map(f64::from);
        sampling.top_p = top_p.map(f64::from);
    }
    sampling.max_len = generation
        .and_then(|g| g.max_output_tokens)
        .or(config.max_tokens)
        .map(|max| positive("max_output_tokens", max))
        .transpose()?;
    if let Some(generation) = generation {
        if !generation.stop_sequences.is_empty() {
            sampling.stop_toks = Some(StopTokens::Seqs(generation.stop_sequences.clone()));
        }
        sampling.frequency_penalty = generation.frequency_penalty;
        sampling.presence_penalty = generation.presence_penalty;
    }
    builder = builder.set_sampling(sampling);

    if let Some(enabled) = config.enable_thinking {
        builder = builder.enable_thinking(enabled);
    }
    if let Some(adapter) = adapter {
        builder = builder.set_adapters(vec![adapter]);
    }
    Ok(ChatRequest { builder, message_fields })
}

/// Maps an error from the mistral.rs engine to an [`AdkError`].
fn engine_error(error: mistralrs::error::Error) -> AdkError {
    use mistralrs::error::Error;
    let (category, code) = match &error {
        Error::RequestValidation(_) => {
            (ErrorCategory::InvalidInput, "model.mistralrs.invalid_request")
        }
        Error::ModelError { .. } => (ErrorCategory::Internal, "model.mistralrs.model_error"),
        Error::Inference(_) => (ErrorCategory::Internal, "model.mistralrs.inference_failed"),
        Error::Channel(_) | Error::Management(_) => {
            (ErrorCategory::Unavailable, "model.mistralrs.engine_unavailable")
        }
        Error::ModelLoad(_) => (ErrorCategory::Internal, "model.mistralrs.load_failed"),
        Error::Json(_) | Error::UnexpectedResponse { .. } => {
            (ErrorCategory::Internal, "model.mistralrs.unexpected_response")
        }
        // The error enum is non-exhaustive.
        _ => (ErrorCategory::Internal, "model.mistralrs.error"),
    };
    AdkError::new(ErrorComponent::Model, category, code, error.to_string()).with_provider(PROVIDER)
}

/// Sends `request` to `model` and returns the ADK response stream; see [`stream_responses`]
/// for a streamed turn.
pub(crate) async fn generate(
    model: Arc<mistralrs::Model>,
    name: String,
    request: ChatRequest,
    stream: bool,
) -> adk_core::Result<LlmResponseStream> {
    let started = std::time::Instant::now();
    let log_usage = move |response: &LlmResponse| {
        if let Some(usage) = &response.usage_metadata {
            log_inference_complete(
                &name,
                started.elapsed().as_millis() as u64,
                usage.prompt_token_count,
                usage.candidates_token_count,
            );
        }
    };

    if !stream {
        let response = model.send_chat_request(request).await.map_err(engine_error)?;
        let response = convert::chat_response_to_llm(&response);
        log_usage(&response);
        return Ok(Box::pin(futures::stream::once(async move { Ok(response) })));
    }

    Ok(Box::pin(async_stream::stream! {
        match model.stream_chat_request(request).await {
            Ok(chunks) => {
                let mut responses = std::pin::pin!(stream_responses(chunks));
                while let Some(response) = responses.next().await {
                    if let Ok(response) = &response && !response.partial {
                        log_usage(response);
                    }
                    yield response;
                }
            }
            Err(error) => yield Err(engine_error(error)),
        }
    }))
}

/// Turns mistral.rs's streamed responses into ADK responses.
///
/// Text and thinking deltas become partial responses. The chunk with a finish reason becomes
/// one non-partial response with the whole content, the tool calls, the finish reason and
/// that chunk's usage, marked `content_complete` so `LlmAgent` replaces the deltas with it.
/// mistral.rs sends no `Done` while streaming; one that arrives is converted the same way. A
/// stream that closes before its final chunk ends with a `model.mistralrs.unfinished_stream`
/// error, and every error mistral.rs reports ends the stream as an `Err` item.
fn stream_responses<S>(chunks: S) -> impl futures::Stream<Item = adk_core::Result<LlmResponse>>
where
    S: futures::Stream<Item = mistralrs::Response> + Unpin,
{
    async_stream::stream! {
        let mut chunks = chunks;
        let mut thinking = String::new();
        let mut text = String::new();
        let mut calls: Vec<Part> = Vec::new();
        while let Some(response) = chunks.next().await {
            let chunk = match response.as_result() {
                Ok(ResponseOk::Chunk(chunk)) => chunk,
                Ok(ResponseOk::Done(done)) => {
                    let mut response = convert::chat_response_to_llm(&done);
                    response.provider_metadata = Some(json!({ "content_complete": true }));
                    yield Ok(response);
                    return;
                }
                Ok(
                    ResponseOk::CompletionDone(_)
                    | ResponseOk::CompletionChunk(_)
                    | ResponseOk::ImageGeneration(_)
                    | ResponseOk::Speech { .. }
                    | ResponseOk::Raw { .. }
                    | ResponseOk::Embeddings { .. },
                ) => {
                    yield Err(AdkError::new(
                        ErrorComponent::Model,
                        ErrorCategory::Internal,
                        "model.mistralrs.unexpected_response",
                        "mistral.rs answered a chat request with a non-chat response",
                    )
                    .with_provider(PROVIDER));
                    return;
                }
                Err(error) => {
                    yield Err(engine_error(mistralrs::error::Error::from(error)));
                    return;
                }
            };
            let Some(choice) = chunk.choices.first() else {
                continue;
            };
            let mut parts = Vec::new();
            if let Some(delta) = choice.delta.reasoning_content.as_ref().filter(|d| !d.is_empty()) {
                thinking.push_str(delta);
                parts.push(Part::Thinking { thinking: delta.clone(), signature: None });
            }
            if let Some(delta) = choice.delta.content.as_ref().filter(|d| !d.is_empty()) {
                text.push_str(delta);
                parts.push(Part::Text { text: delta.clone() });
            }
            if let Some(tool_calls) = &choice.delta.tool_calls {
                calls.extend(tool_calls.iter().map(convert::tool_call_to_part));
            }
            if let Some(reason) = &choice.finish_reason {
                let mut content = Vec::new();
                if !thinking.is_empty() {
                    content.push(Part::Thinking {
                        thinking: std::mem::take(&mut thinking),
                        signature: None,
                    });
                }
                if !text.is_empty() {
                    content.push(Part::Text { text: std::mem::take(&mut text) });
                }
                content.append(&mut calls);
                let mut response = convert::final_response(
                    content,
                    Some(reason),
                    chunk.usage.as_ref(),
                    &chunk.model,
                );
                response.provider_metadata = Some(json!({ "content_complete": true }));
                yield Ok(response);
                return;
            }
            if !parts.is_empty() {
                yield Ok(LlmResponse {
                    content: Some(Content { role: "model".to_string(), parts }),
                    partial: true,
                    turn_complete: false,
                    model: Some(chunk.model.clone()).filter(|model| !model.is_empty()),
                    provider: Some(PROVIDER.to_string()),
                    ..Default::default()
                });
            }
        }
        yield Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::Unavailable,
            "model.mistralrs.unfinished_stream",
            "mistral.rs closed the stream before its final chunk",
        )
        .with_provider(PROVIDER));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{FinishReason, FunctionResponseData, GenerateContentConfig, ToolDeclarations};
    use mistralrs::{
        CalledFunction, ChatCompletionChunkResponse, ChunkChoice, Delta, Response,
        ToolCallResponse, ToolCallType, Usage,
    };

    fn messages(mut request: ChatRequest) -> Vec<Value> {
        let (RequestMessage::Chat { messages, .. }
        | RequestMessage::MultimodalChat { messages, .. }) = request.take_messages()
        else {
            panic!("a chat request takes chat messages");
        };
        messages
            .into_iter()
            .map(|message| {
                Value::Object(
                    message
                        .into_iter()
                        .map(|(key, value)| {
                            let value = match value {
                                Either::Left(text) => Value::String(text),
                                Either::Right(items) => Value::Array(
                                    items
                                        .into_iter()
                                        .map(|item| Value::Object(item.into_iter().collect()))
                                        .collect(),
                                ),
                            };
                            (key, value)
                        })
                        .collect(),
                )
            })
            .collect()
    }

    fn call(name: &str, args: Value, id: Option<&str>) -> Part {
        Part::FunctionCall {
            name: name.to_string(),
            args,
            id: id.map(str::to_string),
            thought_signature: None,
        }
    }

    fn response(name: &str, body: Value, id: Option<&str>) -> Part {
        Part::FunctionResponse {
            function_response: FunctionResponseData::new(name, body),
            id: id.map(str::to_string),
            annotations: None,
        }
    }

    fn content(role: &str, parts: Vec<Part>) -> Content {
        Content { role: role.to_string(), parts }
    }

    fn build(request: &LlmRequest) -> ChatRequest {
        chat_request(request, &MistralRsConfig::default(), false, None).unwrap()
    }

    #[test]
    fn tool_history_uses_tool_calls_and_tool_messages_with_matching_ids() {
        let request = LlmRequest::new(
            "local",
            vec![
                content("system", vec![Part::Text { text: "Be brief.".to_string() }]),
                content("user", vec![Part::Text { text: "Weather in Nairobi?".to_string() }]),
                content(
                    "model",
                    vec![
                        Part::Thinking {
                            thinking: "I need the tool.".to_string(),
                            signature: None,
                        },
                        call("get_weather", json!({"city": "Nairobi"}), Some("call-1")),
                    ],
                ),
                content(
                    "function",
                    vec![response("get_weather", json!({"temp": 21}), Some("call-1"))],
                ),
                content("model", vec![Part::Text { text: "It is 21 degrees.".to_string() }]),
            ],
        );

        assert_eq!(
            messages(build(&request)),
            vec![
                json!({"role": "system", "content": "Be brief."}),
                json!({"role": "user", "content": "Weather in Nairobi?"}),
                json!({"role": "assistant", "content": "", "tool_calls": [{
                    "id": "call-1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": {"city": "Nairobi"}},
                }]}),
                json!({"role": "tool", "content": "{\"temp\":21}", "tool_call_id": "call-1", "name": "get_weather"}),
                json!({"role": "assistant", "content": "It is 21 degrees."}),
            ]
        );
    }

    #[test]
    fn parallel_calls_without_ids_pair_with_their_responses_by_name() {
        let request = LlmRequest::new(
            "local",
            vec![
                content(
                    "model",
                    vec![
                        call("get_weather", json!({"city": "Lagos"}), None),
                        call("get_time", json!({}), None),
                    ],
                ),
                content(
                    "function",
                    vec![
                        response("get_time", json!("09:00"), None),
                        response("get_weather", json!({"temp": 30}), None),
                    ],
                ),
            ],
        );

        let messages = messages(build(&request));
        let call_ids: Vec<&str> = messages[0]["tool_calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| call["id"].as_str().unwrap())
            .collect();
        assert_eq!(call_ids, vec!["call_1", "call_2"]);
        assert_eq!(
            messages[1..],
            [
                json!({"role": "tool", "content": "09:00", "tool_call_id": "call_2", "name": "get_time"}),
                json!({"role": "tool", "content": "{\"temp\":30}", "tool_call_id": "call_1", "name": "get_weather"}),
            ]
        );
    }

    #[test]
    fn declared_tools_reach_mistralrs_with_automatic_choice() {
        let mut request = LlmRequest::new(
            "local",
            vec![content("user", vec![Part::Text { text: "hi".to_string() }])],
        );
        request.tools = ToolDeclarations::from_iter([(
            "get_weather",
            json!({"description": "Weather", "parameters": {"type": "object", "properties": {}}}),
        )]);

        let (tools, choice) = build(&request).take_tools().expect("tools are declared");
        assert_eq!(
            tools.iter().map(|tool| tool.function.name.as_str()).collect::<Vec<_>>(),
            vec!["get_weather"]
        );
        assert!(matches!(choice, ToolChoice::Auto));

        request.tools = ToolDeclarations::new();
        assert!(build(&request).take_tools().is_none());
    }

    #[test]
    fn without_sampling_settings_decoding_is_greedy() {
        let request = LlmRequest::new("local", vec![]);
        let sampling = build(&request).take_sampling_params();
        assert_eq!((sampling.top_k, sampling.temperature, sampling.max_len), (Some(1), None, None));
    }

    #[test]
    fn the_request_config_overrides_the_model_defaults() {
        let config = MistralRsConfig::builder().temperature(0.9).top_k(40).max_tokens(512).build();
        let mut request = LlmRequest::new("local", vec![]);
        request.config = Some(GenerateContentConfig {
            temperature: Some(0.25),
            top_p: Some(0.5),
            max_output_tokens: Some(16),
            stop_sequences: vec!["END".to_string()],
            frequency_penalty: Some(0.1),
            presence_penalty: Some(0.2),
            ..Default::default()
        });

        let sampling = chat_request(&request, &config, false, None).unwrap().take_sampling_params();
        assert_eq!(sampling.temperature, Some(0.25));
        assert_eq!(sampling.top_p, Some(0.5));
        assert_eq!(sampling.top_k, Some(40));
        assert_eq!(sampling.max_len, Some(16));
        assert!(matches!(sampling.stop_toks, Some(StopTokens::Seqs(ref seqs)) if seqs == &["END"]));
        assert_eq!((sampling.frequency_penalty, sampling.presence_penalty), (Some(0.1), Some(0.2)));

        let defaults =
            chat_request(&LlmRequest::new("local", vec![]), &config, false, None).unwrap();
        let sampling = defaults.builder.clone().take_sampling_params();
        assert_eq!(
            (sampling.temperature, sampling.top_k, sampling.max_len),
            (Some(0.9f32 as f64), Some(40), Some(512))
        );
    }

    #[test]
    fn a_response_schema_is_not_sent() {
        let mut request = LlmRequest::new("local", vec![]);
        request.config = Some(GenerateContentConfig {
            response_schema: Some(json!({"type": "object"})),
            ..Default::default()
        });
        assert!(matches!(build(&request).take_constraint(), Constraint::None));
    }

    #[test]
    fn unsupported_or_invalid_settings_fail_the_request() {
        let mut request = LlmRequest::new("local", vec![]);
        request.config = Some(GenerateContentConfig { seed: Some(7), ..Default::default() });
        let error = chat_request(&request, &MistralRsConfig::default(), false, None).err().unwrap();
        assert_eq!(
            (error.code, error.category),
            ("model.unsupported_config", ErrorCategory::InvalidInput)
        );
        assert!(error.message.contains("`seed`"), "{}", error.message);

        request.config =
            Some(GenerateContentConfig { max_output_tokens: Some(0), ..Default::default() });
        let error = chat_request(&request, &MistralRsConfig::default(), false, None).err().unwrap();
        assert_eq!(error.code, "model.mistralrs.invalid_request");
    }

    #[test]
    fn a_text_model_drops_images_and_a_vision_model_rejects_broken_ones() {
        let request = LlmRequest::new(
            "local",
            vec![content(
                "user",
                vec![
                    Part::Text { text: "What is this?".to_string() },
                    Part::InlineData {
                        mime_type: "image/png".to_string(),
                        data: vec![1, 2, 3],
                        uri: None,
                        annotations: None,
                    },
                ],
            )],
        );
        let text_only = build(&request);
        assert!(text_only.images_ref().is_empty());
        assert_eq!(messages(text_only), vec![json!({"role": "user", "content": "What is this?"})]);

        let error = chat_request(&request, &MistralRsConfig::default(), true, None).err().unwrap();
        assert_eq!(error.code, "model.mistralrs.image_processing");
    }

    #[test]
    fn thinking_and_adapters_are_forwarded() {
        let config = MistralRsConfig::builder().enable_thinking(false).build();
        let mut request = chat_request(
            &LlmRequest::new("local", vec![]),
            &config,
            false,
            Some("tone".to_string()),
        )
        .unwrap();
        assert_eq!(request.take_adapters(), Some(vec!["tone".to_string()]));
        assert!(matches!(
            request.take_messages(),
            RequestMessage::Chat { enable_thinking: Some(false), .. }
        ));
    }

    fn chunk(delta: Delta, finish_reason: Option<&str>, usage: Option<Usage>) -> Response {
        Response::Chunk(ChatCompletionChunkResponse {
            id: "1".to_string(),
            choices: vec![ChunkChoice {
                finish_reason: finish_reason.map(str::to_string),
                index: 0,
                delta,
                logprobs: None,
            }],
            created: 0,
            model: "local".to_string(),
            system_fingerprint: "local".to_string(),
            object: "chat.completion.chunk".to_string(),
            usage,
        })
    }

    fn delta(
        content: Option<&str>,
        reasoning: Option<&str>,
        tool_calls: Option<Vec<ToolCallResponse>>,
    ) -> Delta {
        Delta {
            content: content.map(str::to_string),
            role: "assistant".to_string(),
            tool_calls,
            reasoning_content: reasoning.map(str::to_string),
        }
    }

    fn usage() -> Usage {
        Usage {
            completion_tokens: 3,
            prompt_tokens: 10,
            total_tokens: 13,
            avg_tok_per_sec: 0.0,
            avg_prompt_tok_per_sec: 0.0,
            avg_compl_tok_per_sec: 0.0,
            total_time_sec: 0.0,
            total_prompt_time_sec: 0.0,
            total_completion_time_sec: 0.0,
        }
    }

    async fn collect(responses: Vec<Response>) -> Vec<adk_core::Result<LlmResponse>> {
        stream_responses(futures::stream::iter(responses)).collect().await
    }

    #[tokio::test]
    async fn a_streamed_reply_ends_with_one_complete_response_carrying_usage() {
        let items = collect(vec![
            chunk(delta(None, Some("Thinking"), None), None, None),
            chunk(delta(Some("Hel"), None, None), None, None),
            chunk(delta(Some("lo"), None, None), Some("stop"), Some(usage())),
        ])
        .await;

        let items: Vec<LlmResponse> = items.into_iter().map(Result::unwrap).collect();
        assert_eq!(items.len(), 3);
        assert!(items[..2].iter().all(|item| item.partial && !item.turn_complete));
        let last = &items[2];
        assert!(!last.partial && last.turn_complete);
        assert_eq!(
            last.content,
            Some(Content {
                role: "model".to_string(),
                parts: vec![
                    Part::Thinking { thinking: "Thinking".to_string(), signature: None },
                    Part::Text { text: "Hello".to_string() },
                ],
            })
        );
        assert_eq!(last.finish_reason, Some(FinishReason::Stop));
        let usage = last.usage_metadata.clone().unwrap();
        assert_eq!(
            (usage.prompt_token_count, usage.candidates_token_count, usage.total_token_count),
            (10, 3, 13)
        );
        assert_eq!(last.provider_metadata, Some(json!({"content_complete": true})));
    }

    #[tokio::test]
    async fn a_streamed_tool_call_arrives_in_the_final_response() {
        let tool_call = ToolCallResponse {
            index: 0,
            id: "call-9".to_string(),
            tp: ToolCallType::Function,
            function: CalledFunction {
                name: "get_weather".to_string(),
                arguments: r#"{"city":"Accra"}"#.to_string(),
            },
        };
        let items = collect(vec![chunk(
            delta(None, None, Some(vec![tool_call])),
            Some("tool_calls"),
            Some(usage()),
        )])
        .await;

        assert_eq!(items.len(), 1);
        let last = items.into_iter().next().unwrap().unwrap();
        assert_eq!(
            last.content.unwrap().parts,
            vec![call("get_weather", json!({"city": "Accra"}), Some("call-9"))]
        );
        assert_eq!(last.finish_reason, Some(FinishReason::Stop));
        assert!(!last.turn_complete);
    }

    #[tokio::test]
    async fn engine_errors_and_unfinished_streams_end_with_an_error() {
        let items = collect(vec![
            chunk(delta(Some("par"), None, None), None, None),
            Response::ModelError(
                "decode failed".to_string(),
                mistralrs::ChatCompletionResponse {
                    id: "1".to_string(),
                    choices: vec![],
                    created: 0,
                    model: "local".to_string(),
                    system_fingerprint: "local".to_string(),
                    object: "chat.completion".to_string(),
                    usage: usage(),
                },
            ),
        ])
        .await;
        assert_eq!(items.len(), 2);
        let error = items.into_iter().nth(1).unwrap().unwrap_err();
        assert_eq!(
            (error.code, error.category),
            ("model.mistralrs.model_error", ErrorCategory::Internal)
        );

        let items = collect(vec![Response::ValidationError("prompt too long".into())]).await;
        assert_eq!(
            items.into_iter().next().unwrap().unwrap_err().code,
            "model.mistralrs.invalid_request"
        );

        let items = collect(vec![chunk(delta(Some("cut"), None, None), None, None)]).await;
        let error = items.into_iter().nth(1).unwrap().unwrap_err();
        assert_eq!(
            (error.code, error.category),
            ("model.mistralrs.unfinished_stream", ErrorCategory::Unavailable)
        );
    }
}
