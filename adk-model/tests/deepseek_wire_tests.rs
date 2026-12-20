//! `DeepSeekClient` against recorded Chat Completions shapes: a V4.1-Flash-1214 stream of
//! parallel tool calls, failures reported after HTTP 200, the `insufficient_system_resource`
//! and `aborted` finish reasons, images a tool returns, and the output cap of the thinking
//! constructors (spec 3.8 §7.9, PR-A10).
#![cfg(feature = "deepseek")]

use adk_core::{
    AdkError, Content, ErrorCategory, FinishReason, FunctionResponseData, InlineDataPart, Llm,
    LlmRequest, LlmResponse, Part,
};
use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig};
use adk_model::retry::RetryConfig;
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A V4.1-Flash-1214 stream: reasoning, then three parallel calls, `: keep-alive` comments
/// between chunks, and a final chunk with `finish_reason: "tool_calls"` and cache-hit usage.
const FLASH_1214_PARALLEL_CALLS: &str =
    include_str!("fixtures/deepseek/flash-1214-parallel-tool-calls.sse");

async fn server_answering(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

fn event_stream(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_raw(body, "text/event-stream")
        .insert_header("content-type", "text/event-stream")
}

fn sse(chunks: &[Value]) -> String {
    chunks.iter().map(|chunk| format!("data: {chunk}\n\n")).collect()
}

fn client(server: &MockServer, config: DeepSeekConfig) -> DeepSeekClient {
    DeepSeekClient::new(config.with_base_url(server.uri()))
        .expect("client builds")
        .with_retry_config(RetryConfig::disabled())
}

fn ask(model: &str) -> LlmRequest {
    LlmRequest::new(model, vec![Content::new("user").with_text("What is the weather in Paris?")])
}

/// Every response and the error that ended the call, if any.
async fn collect(
    client: &DeepSeekClient,
    request: LlmRequest,
    stream: bool,
) -> (Vec<LlmResponse>, Option<AdkError>) {
    let mut responses = Vec::new();
    let mut items = match client.generate_content(request, stream).await {
        Ok(items) => items,
        Err(error) => return (responses, Some(error)),
    };
    while let Some(item) = items.next().await {
        match item {
            Ok(response) => responses.push(response),
            Err(error) => return (responses, Some(error)),
        }
    }
    (responses, None)
}

fn chunk(delta: Value, finish_reason: Value) -> Value {
    json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "deepseek-flash",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]
    })
}

fn completion(content: &str, finish_reason: &str) -> Value {
    json!({
        "id": "c1", "object": "chat.completion", "created": 0, "model": "deepseek-flash",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": finish_reason
        }],
        "usage": {"prompt_tokens": 40, "completion_tokens": 12, "total_tokens": 52}
    })
}

/// The token counts of the usage an error carries, and whether the catalog priced it.
fn billed(error: &AdkError) -> (i32, i32, i32, bool) {
    let usage = error.usage_metadata().expect("the error carries the billed usage");
    (
        usage.prompt_token_count,
        usage.candidates_token_count,
        usage.total_token_count,
        usage.cost.is_some_and(|cost| cost > 0.0),
    )
}

fn text(responses: &[LlmResponse]) -> String {
    responses
        .iter()
        .filter_map(|response| response.content.as_ref())
        .flat_map(|content| &content.parts)
        .filter_map(Part::text)
        .collect()
}

#[tokio::test]
async fn a_flash_1214_stream_streams_reasoning_live_and_returns_every_parallel_call() {
    let server = server_answering(event_stream(FLASH_1214_PARALLEL_CALLS.to_string())).await;
    // The default Flash config sets no thinking mode; the API thinks anyway.
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let (responses, error) = collect(&client, ask("deepseek-flash"), true).await;
    assert!(error.is_none(), "{error:?}");

    let (last, earlier) = responses.split_last().expect("responses");
    let reasoning: Vec<&str> = earlier
        .iter()
        .filter(|response| response.partial)
        .flat_map(|response| &response.content.as_ref().expect("content").parts)
        .filter_map(|part| match part {
            Part::Thinking { thinking, .. } => Some(thinking.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasoning,
        vec![
            "The user wants weather in Paris and Tokyo",
            " and the time in Tokyo; the three lookups are independent, so I call them together.",
        ]
    );

    let call = |id: &str, name: &str, args: Value| Part::FunctionCall {
        name: name.to_string(),
        args,
        id: Some(id.to_string()),
        thought_signature: None,
    };
    assert_eq!(
        last.content.as_ref().expect("the calls").parts,
        vec![
            call("call_00_paris", "get_weather", json!({"city": "Paris"})),
            call("call_01_tokyo", "get_weather", json!({"city": "Tokyo"})),
            call("call_02_time", "get_time", json!({"timezone": "Asia/Tokyo"})),
        ],
        "the reasoning streamed live is not repeated on the final response"
    );
    assert_eq!((last.partial, last.turn_complete), (false, false));
    assert_eq!(last.finish_reason, Some(FinishReason::Stop));
    let usage = last.usage_metadata.as_ref().expect("usage");
    assert_eq!(
        (
            usage.prompt_token_count,
            usage.candidates_token_count,
            usage.total_token_count,
            usage.thinking_token_count,
            usage.cache_read_input_token_count,
        ),
        (812, 164, 976, Some(97), Some(768))
    );
}

#[tokio::test]
async fn a_200_body_carrying_an_error_fails_retryably_with_its_usage() {
    let body = json!({
        "error": {"message": "Generation failed.", "type": "server_error", "code": "generation_failed"},
        "usage": {"prompt_tokens": 40, "completion_tokens": 12, "total_tokens": 52}
    });
    let server = server_answering(ResponseTemplate::new(200).set_body_json(body)).await;
    let (_, error) =
        collect(&client(&server, DeepSeekConfig::v4_flash("key")), ask("deepseek-flash"), false)
            .await;
    let error = error.expect("an error body fails the call");

    assert_eq!(
        (error.code, error.category, error.is_retryable()),
        ("model.deepseek.stream_error", ErrorCategory::Unavailable, true)
    );
    assert!(error.message.contains("Generation failed."), "{error}");
    assert_eq!(error.details.metadata["provider_error_code"], "generation_failed");
    assert_eq!(billed(&error), (40, 12, 52, true));
}

#[tokio::test]
async fn a_final_stream_chunk_carrying_an_error_fails_with_its_usage() {
    // DeepSeek ends a failed stream with an `error` chunk, empty `choices`, and no `[DONE]`.
    let failure = json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "deepseek-flash",
        "choices": [],
        "error": {"message": "Generation failed.", "type": "server_error"},
        "usage": {"prompt_tokens": 40, "completion_tokens": 3, "total_tokens": 43}
    });
    let body = sse(&[chunk(json!({"content": "It is"}), Value::Null), failure]);
    let server = server_answering(event_stream(body)).await;
    let (responses, error) =
        collect(&client(&server, DeepSeekConfig::v4_flash("key")), ask("deepseek-flash"), true)
            .await;
    let error = error.expect("the error chunk fails the stream");

    assert_eq!(text(&responses), "It is");
    assert_eq!(
        (error.code, error.category, error.is_retryable()),
        ("model.deepseek.stream_error", ErrorCategory::Unavailable, true)
    );
    assert_eq!(billed(&error), (40, 3, 43, true));
}

#[tokio::test]
async fn insufficient_system_resource_fails_retryably_with_its_usage() {
    let server = server_answering(
        ResponseTemplate::new(200)
            .set_body_json(completion("Partial answer", "insufficient_system_resource")),
    )
    .await;
    let (responses, error) =
        collect(&client(&server, DeepSeekConfig::v4_flash("key")), ask("deepseek-flash"), false)
            .await;
    let error = error.expect("the finish reason fails the call");

    assert!(responses.is_empty(), "no partial answer is returned as a success");
    assert_eq!(
        (error.code, error.category, error.is_retryable()),
        ("model.deepseek.insufficient_system_resource", ErrorCategory::Unavailable, true)
    );
    assert_eq!(error.details.metadata["provider_error_code"], "insufficient_system_resource");
    assert_eq!(billed(&error), (40, 12, 52, true));
}

#[tokio::test]
async fn a_streamed_insufficient_system_resource_carries_the_usage_trailer() {
    let trailer = json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "deepseek-flash",
        "choices": [],
        "usage": {"prompt_tokens": 40, "completion_tokens": 7, "total_tokens": 47}
    });
    let mut body = sse(&[
        chunk(json!({"content": "Partial"}), Value::Null),
        chunk(json!({}), json!("insufficient_system_resource")),
        trailer,
    ]);
    body.push_str("data: [DONE]\n\n");
    let server = server_answering(event_stream(body)).await;
    let (responses, error) =
        collect(&client(&server, DeepSeekConfig::v4_flash("key")), ask("deepseek-flash"), true)
            .await;
    let error = error.expect("the finish reason fails the stream");

    assert_eq!(text(&responses), "Partial");
    assert!(responses.iter().all(|response| response.partial));
    assert_eq!(
        (error.code, error.is_retryable()),
        ("model.deepseek.insufficient_system_resource", true)
    );
    assert_eq!(billed(&error), (40, 7, 47, true));
}

#[tokio::test]
async fn aborted_ends_the_response_interrupted() {
    let unary = server_answering(
        ResponseTemplate::new(200).set_body_json(completion("Partial answer", "aborted")),
    )
    .await;
    let (responses, error) =
        collect(&client(&unary, DeepSeekConfig::v4_flash("key")), ask("deepseek-flash"), false)
            .await;
    assert!(error.is_none(), "{error:?}");
    let last = responses.last().expect("a response");
    assert_eq!(
        (last.interrupted, last.finish_reason, text(&responses)),
        (true, Some(FinishReason::Other), "Partial answer".to_string())
    );

    let mut body = sse(&[
        chunk(json!({"content": "Partial"}), Value::Null),
        chunk(json!({}), json!("aborted")),
    ]);
    body.push_str("data: [DONE]\n\n");
    let streamed = server_answering(event_stream(body)).await;
    let (responses, error) =
        collect(&client(&streamed, DeepSeekConfig::v4_flash("key")), ask("deepseek-flash"), true)
            .await;
    assert!(error.is_none(), "{error:?}");
    let last = responses.last().expect("a response");
    assert_eq!((last.interrupted, last.finish_reason), (true, Some(FinishReason::Other)));
}

/// A conversation whose last turn answers `screenshot` with a PNG.
fn screenshot_turn(model: &str) -> LlmRequest {
    let call = Part::FunctionCall {
        name: "screenshot".to_string(),
        args: json!({}),
        id: Some("call_shot".to_string()),
        thought_signature: None,
    };
    let result = Part::FunctionResponse {
        function_response: FunctionResponseData::with_inline_data(
            "screenshot",
            json!({"ok": true}),
            vec![InlineDataPart {
                mime_type: "image/png".to_string(),
                data: vec![1, 2, 3],
                uri: None,
                annotations: None,
            }],
        ),
        id: Some("call_shot".to_string()),
        annotations: None,
    };
    LlmRequest::new(
        model,
        vec![
            Content::new("user").with_text("What is on the screen?"),
            Content { role: "model".to_string(), parts: vec![call] },
            Content { role: "function".to_string(), parts: vec![result] },
        ],
    )
}

/// The messages of the one request `server` received.
async fn sent_messages(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.expect("recorded requests");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("a JSON body");
    body["messages"].as_array().expect("messages").clone()
}

#[tokio::test]
async fn a_tool_image_stays_in_its_tool_message_on_flash() {
    let server = server_answering(
        ResponseTemplate::new(200).set_body_json(completion("A login form.", "stop")),
    )
    .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let (_, error) = collect(&client, screenshot_turn("deepseek-flash"), false).await;
    assert!(error.is_none(), "{error:?}");

    let messages = sent_messages(&server).await;
    assert_eq!(messages.len(), 3, "no user message is added after the tool message");
    assert_eq!(
        messages[2],
        json!({
            "role": "tool",
            "tool_call_id": "call_shot",
            "content": [
                {"type": "text", "text": "{\"ok\":true}"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AQID"}}
            ]
        })
    );
}

#[tokio::test]
async fn a_tool_image_follows_its_tool_message_on_v4_pro() {
    let server = server_answering(
        ResponseTemplate::new(200).set_body_json(completion("A login form.", "stop")),
    )
    .await;
    let client = client(&server, DeepSeekConfig::v4_pro("key"));
    let (_, error) = collect(&client, screenshot_turn("deepseek-v4-pro"), false).await;
    assert!(error.is_none(), "{error:?}");

    let messages = sent_messages(&server).await;
    let roles: Vec<&str> = messages.iter().filter_map(|message| message["role"].as_str()).collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "user"]);
    assert_eq!(messages[2]["content"], "{\"ok\":true}");
    assert_eq!(
        messages[3]["content"][1],
        json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AQID"}})
    );
}

#[tokio::test]
async fn the_thinking_constructors_leave_the_output_cap_to_the_server() {
    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Hi", "stop"))).await;
    for config in [DeepSeekConfig::v4_pro("key"), DeepSeekConfig::reasoner("key")] {
        let (_, error) = collect(&client(&server, config), ask("deepseek-v4-pro"), false).await;
        assert!(error.is_none(), "{error:?}");
    }
    let capped = DeepSeekConfig::v4_pro("key").with_max_tokens(100_000);
    let (_, error) = collect(&client(&server, capped), ask("deepseek-v4-pro"), false).await;
    assert!(error.is_none(), "{error:?}");

    let caps: Vec<Value> = server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
            body["max_tokens"].clone()
        })
        .collect();
    assert_eq!(caps, vec![Value::Null, Value::Null, json!(100_000)]);
}

/// The body of the one request `server` received.
async fn sent_body(server: &MockServer) -> Value {
    let requests = server.received_requests().await.expect("recorded requests");
    serde_json::from_slice(&requests[0].body).expect("a JSON body")
}

fn weather_tools(request: &mut LlmRequest) {
    for name in ["get_weather", "get_time"] {
        request.tools.insert(
            name.to_string(),
            json!({"name": name, "description": name, "parameters": {"type": "object"}}),
        );
    }
}

fn with_options(mut request: LlmRequest, options: adk_core::RequestOptions) -> LlmRequest {
    options.apply_to_request(&mut request);
    request
}

fn with_deepseek_extension(mut request: LlmRequest, fields: Value) -> LlmRequest {
    request
        .config
        .get_or_insert_with(Default::default)
        .extensions
        .insert("deepseek".to_string(), fields);
    request
}

/// Spec 3.8 §7.9 item 8: `safety_check`, `user_id` from `EndUser`, `tool_choice` and `title`
/// reach the wire in DeepSeek's shapes.
#[tokio::test]
async fn request_options_reach_the_wire() {
    use adk_core::{EndUser, RequestOptions, ToolChoice};
    use adk_model::deepseek::{DeepSeekEffort, DeepSeekSafety};

    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"))
        .with_safety_check(DeepSeekSafety::High)
        .with_effort(DeepSeekEffort::None);
    let mut request = ask("deepseek-flash");
    weather_tools(&mut request);
    let request = with_options(
        request,
        RequestOptions::default()
            .with_tool_choice(ToolChoice::Required)
            .with_end_user(EndUser::opaque("user-7f3a")),
    );
    let request = with_deepseek_extension(request, json!({"title": true}));
    let (_, error) = collect(&client, request, false).await;
    assert!(error.is_none(), "{error:?}");

    let body = sent_body(&server).await;
    assert_eq!(body["safety_check"], json!({"level": "high"}));
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(body["user_id"], "user-7f3a");
    assert_eq!(body["title"], json!({"enabled": true}));
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
}

/// A request's `extensions["deepseek"]` wins over the client's safety level, and
/// `ToolChoice::Only` declares only the named tools, since DeepSeek has no allowed-tools list.
#[tokio::test]
async fn the_extension_wins_and_only_narrows_the_declared_tools() {
    use adk_core::{RequestOptions, ToolChoice};
    use adk_model::deepseek::DeepSeekSafety;

    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let client =
        client(&server, DeepSeekConfig::v4_flash("key")).with_safety_check(DeepSeekSafety::High);
    let mut request = ask("deepseek-flash");
    weather_tools(&mut request);
    let request = with_options(
        request,
        RequestOptions::default().with_tool_choice(ToolChoice::Only(vec!["get_time".into()])),
    );
    let request = with_deepseek_extension(request, json!({"safety_check": "low"}));
    let (_, error) = collect(&client, request, false).await;
    assert!(error.is_none(), "{error:?}");

    let body = sent_body(&server).await;
    assert_eq!(body["safety_check"], json!({"level": "low"}));
    assert_eq!(body["tool_choice"], "auto");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert_eq!(names, vec!["get_time"]);
    assert!(body.get("user_id").is_none(), "no end user, no user_id");
    assert!(body.get("title").is_none());
}

/// DeepSeek answers `required` or a named function with HTTP 400 in thinking mode, so the
/// client refuses either before sending while thinking is on, as it is by default.
#[tokio::test]
async fn a_forced_tool_choice_in_thinking_mode_is_refused_before_sending() {
    use adk_core::{RequestOptions, ToolChoice};

    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let mut forced = ask("deepseek-flash");
    weather_tools(&mut forced);
    let required = with_options(
        forced.clone(),
        RequestOptions::default().with_tool_choice(ToolChoice::Required),
    );
    let named = with_deepseek_extension(
        forced.clone(),
        json!({"tool_choice": {"type": "function", "function": {"name": "get_weather"}}}),
    );
    for request in [required, named] {
        let (_, error) = collect(&client, request, false).await;
        let error = error.expect("refused");
        assert_eq!(error.code, "model.deepseek.tool_choice_in_thinking_mode");
        assert_eq!(error.category, ErrorCategory::InvalidInput);
    }
    // `none` and `auto` leave the choice to the model, so thinking mode takes them.
    let auto = with_options(forced, RequestOptions::default().with_tool_choice(ToolChoice::None));
    let (_, error) = collect(&client, auto, false).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(server.received_requests().await.expect("recorded").len(), 1);
}

/// `user_id` takes at most 512 ASCII bytes; a longer or non-ASCII identifier is refused before
/// sending, and an undeclared tool in `ToolChoice::Only` is too.
#[tokio::test]
async fn an_invalid_user_id_or_unknown_tool_is_refused_before_sending() {
    use adk_core::{EndUser, RequestOptions, ToolChoice};

    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    for id in ["x".repeat(513), "usér".to_string()] {
        let request = with_options(
            ask("deepseek-flash"),
            RequestOptions::default().with_end_user(EndUser::opaque(id)),
        );
        let (_, error) = collect(&client, request, false).await;
        assert_eq!(error.expect("refused").code, "model.deepseek.invalid_user_id");
    }
    let mut request = ask("deepseek-flash");
    weather_tools(&mut request);
    let request = with_options(
        request,
        RequestOptions::default().with_tool_choice(ToolChoice::Only(vec!["get_stock".into()])),
    );
    let (_, error) = collect(&client, request, false).await;
    assert_eq!(error.expect("refused").code, "model.deepseek.tool_choice_unsupported");
    assert!(server.received_requests().await.expect("recorded").is_empty());
}

/// A reply the safety check blocked: `finish_reason: "content_filter"`, empty content and
/// `message.refusal`, with `completion_tokens_details.safety_tokens` kept in the usage.
#[tokio::test]
async fn a_blocked_reply_finishes_with_safety_and_its_refusal() {
    let blocked = json!({
        "id": "c1", "object": "chat.completion", "created": 0, "model": "deepseek-flash",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "", "refusal": "image 1 was blocked"},
            "finish_reason": "content_filter"
        }],
        "usage": {
            "prompt_tokens": 40, "completion_tokens": 3, "total_tokens": 43,
            "completion_tokens_details": {"safety_tokens": 3}
        }
    });
    let server = server_answering(ResponseTemplate::new(200).set_body_json(blocked)).await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let (responses, error) = collect(&client, ask("deepseek-flash"), false).await;
    assert!(error.is_none(), "{error:?}");
    let response = responses.last().expect("a response");
    assert_eq!(response.finish_reason, Some(FinishReason::Safety));
    assert_eq!(response.error_message.as_deref(), Some("image 1 was blocked"));
    assert!(response.content.is_none());
    let usage = response.usage_metadata.as_ref().expect("usage");
    assert_eq!(
        usage
            .provider_usage
            .as_ref()
            .and_then(|raw| raw.pointer("/completion_tokens_details/safety_tokens")),
        Some(&json!(3))
    );

    // Streamed, the refusal arrives in `delta.refusal`.
    let body = sse(&[
        chunk(json!({"role": "assistant", "content": ""}), Value::Null),
        chunk(json!({"refusal": "image 1 was blocked"}), json!("content_filter")),
    ]);
    let server = server_answering(event_stream(body)).await;
    let client = self::client(&server, DeepSeekConfig::v4_flash("key"));
    let (responses, error) = collect(&client, ask("deepseek-flash"), true).await;
    assert!(error.is_none(), "{error:?}");
    let last = responses.iter().rfind(|response| !response.partial).expect("a final response");
    assert_eq!(last.finish_reason, Some(FinishReason::Safety));
    assert_eq!(last.error_message.as_deref(), Some("image 1 was blocked"));
}

/// A requested title returns in `message.title`, and the client keeps it in
/// `provider_metadata["deepseek"]["title"]`.
#[tokio::test]
async fn a_requested_title_returns_in_provider_metadata() {
    let titled = json!({
        "id": "c1", "object": "chat.completion", "created": 0, "model": "deepseek-flash",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "Sunny.", "title": "Paris weather"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 40, "completion_tokens": 3, "total_tokens": 43}
    });
    let server = server_answering(ResponseTemplate::new(200).set_body_json(titled)).await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let request = with_deepseek_extension(ask("deepseek-flash"), json!({"title": true}));
    let (responses, error) = collect(&client, request, false).await;
    assert!(error.is_none(), "{error:?}");
    let metadata = responses.last().and_then(|response| response.provider_metadata.clone());
    let title = metadata.as_ref().and_then(|metadata| metadata.pointer("/deepseek/title"));
    assert_eq!(title, Some(&json!("Paris weather")));
    assert_eq!(text(&responses), "Sunny.");
}

fn json_request() -> LlmRequest {
    let mut request = ask("deepseek-flash");
    request.config = Some(adk_core::GenerateContentConfig {
        response_schema: Some(json!({
            "type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]
        })),
        ..Default::default()
    });
    request
}

/// DeepSeek replaces JSON Output it cannot complete with spaces and `finish_reason: "stop"`;
/// the client fails that reply as retryable, with the billed usage.
#[tokio::test]
async fn a_blank_json_output_reply_fails_retryably_with_its_usage() {
    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("   \n ", "stop")))
            .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let (responses, error) = collect(&client, json_request(), false).await;
    let error = error.expect("a blank reply fails");
    assert!(responses.is_empty());
    assert_eq!(error.code, "model.deepseek.blank_json_output");
    assert!(error.is_retryable());
    assert_eq!(billed(&error), (40, 12, 52, true));

    // Streamed, the usage trailer after the finish chunk is kept.
    let usage = json!({"prompt_tokens": 40, "completion_tokens": 12, "total_tokens": 52});
    let body = sse(&[
        chunk(json!({"role": "assistant", "content": "  "}), Value::Null),
        chunk(json!({"content": " "}), json!("stop")),
        json!({"id": "c1", "object": "chat.completion.chunk", "created": 0,
               "model": "deepseek-flash", "choices": [], "usage": usage}),
    ]);
    let server = server_answering(event_stream(body)).await;
    let client = self::client(&server, DeepSeekConfig::v4_flash("key"));
    let (_, error) = collect(&client, json_request(), true).await;
    let error = error.expect("a blank streamed reply fails");
    assert_eq!(error.code, "model.deepseek.blank_json_output");
    assert_eq!(billed(&error), (40, 12, 52, true));

    // Without JSON Output, an empty reply is the model's answer.
    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("", "stop"))).await;
    let client = self::client(&server, DeepSeekConfig::v4_flash("key"));
    let (_, error) = collect(&client, ask("deepseek-flash"), false).await;
    assert!(error.is_none(), "{error:?}");
}

/// `OpenAIResponsesClient` on DeepSeek's Responses endpoint sends a response schema as
/// `text.format` `json_schema`, the path that enforces it.
#[cfg(feature = "openai")]
#[tokio::test]
async fn the_responses_endpoint_receives_the_schema_as_json_schema() {
    use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_1", "object": "response", "created_at": 0, "status": "completed",
            "model": "deepseek-flash",
            "output": [{
                "type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": "{\"city\":\"Paris\"}", "annotations": []}]
            }],
            "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}
        })))
        .mount(&server)
        .await;
    let client = OpenAIResponsesClient::new(
        OpenAIResponsesConfig::new("key", "deepseek-flash").with_base_url(server.uri()),
    )
    .expect("client builds");
    let mut stream = client.generate_content(json_request(), false).await.expect("sent");
    while stream.next().await.is_some() {}

    let body = sent_body(&server).await;
    assert_eq!(body["text"]["format"]["type"], "json_schema");
    assert_eq!(body["text"]["format"]["schema"]["properties"], json!({"city": {"type": "string"}}));
}

/// A `deepseek-flash` answer that searched and read a page with the hosted web tools, in the
/// documented shape: `server_tool_calls` with each call's `signature`, a `url_citation`
/// annotation, and `usage.server_tool_use` (spec 3.8 §7.9 item 7).
const FLASH_HOSTED_WEB_TOOLS: &str = include_str!("fixtures/deepseek/flash-hosted-web-tools.json");

fn hosted_tool(request: &mut LlmRequest, name: &str, hosted: Value) {
    request.tools.insert(
        name.to_string(),
        json!({"name": name, "description": name, "x-adk-deepseek-tool": hosted}),
    );
}

fn hosted_web_tools(request: &mut LlmRequest) {
    for name in ["deepseek_web_search", "deepseek_read_url"] {
        hosted_tool(request, name, json!({"type": name}));
    }
}

/// Spec 3.8 §7.9 item 7: the hosted tools are declared by type, their steps come back as an
/// opaque item that the next request sends back unchanged, signatures included, and the
/// annotations and `server_tool_use` become citations and built-in tool uses.
#[tokio::test]
async fn hosted_web_tools_replay_server_tool_calls_with_their_signatures() {
    use adk_core::{BuiltinToolUse, CitationMetadata, CitationSource, OpaqueItem};

    let fixture: Value = serde_json::from_str(FLASH_HOSTED_WEB_TOOLS).expect("fixture parses");
    let steps = fixture["choices"][0]["message"]["server_tool_calls"].clone();
    let server = server_answering(ResponseTemplate::new(200).set_body_json(fixture.clone())).await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));

    let mut request = ask("deepseek-flash");
    hosted_web_tools(&mut request);
    weather_tools(&mut request);
    let (responses, error) = collect(&client, request.clone(), false).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        sent_body(&server).await["tools"],
        json!([
            {"type": "deepseek_web_search"},
            {"type": "deepseek_read_url"},
            {"type": "function", "function": {
                "name": "get_weather", "description": "get_weather", "parameters": {"type": "object"}
            }},
            {"type": "function", "function": {
                "name": "get_time", "description": "get_time", "parameters": {"type": "object"}
            }},
        ])
    );

    let answer = &responses[0];
    let content = answer.content.clone().expect("the answer has content");
    assert_eq!(
        content.parts,
        vec![
            OpaqueItem::new("deepseek", "server_tool_calls", steps.clone()).to_part(),
            Part::Text { text: "Paris is sunny today, with a high of 21 °C.".to_string() },
        ]
    );
    assert_eq!(
        answer.citation_metadata,
        Some(CitationMetadata {
            citation_sources: vec![CitationSource {
                uri: Some("https://weather.example/paris".to_string()),
                title: Some("Paris forecast".to_string()),
                start_index: Some(0),
                end_index: Some(43),
                license: None,
                publication_date: None,
            }],
        })
    );
    assert_eq!(
        answer.usage_metadata.as_ref().map(|usage| usage.builtin_tool_uses.clone()),
        Some(vec![BuiltinToolUse::new("web_search", 1), BuiltinToolUse::new("web_fetch", 1)])
    );

    // The next turn sends the assistant message back with `server_tool_calls` unchanged.
    request.contents.push(content);
    request.contents.push(Content::new("user").with_text("And tomorrow?"));
    let (_, error) = collect(&client, request, false).await;
    assert!(error.is_none(), "{error:?}");
    let requests = server.received_requests().await.expect("recorded requests");
    let replayed: Value = serde_json::from_slice(&requests[1].body).expect("a JSON body");
    assert_eq!(
        replayed["messages"][1],
        json!({
            "role": "assistant",
            "content": "Paris is sunny today, with a high of 21 °C.",
            "server_tool_calls": steps,
        })
    );
    assert_eq!(
        replayed["messages"][1]["server_tool_calls"][0]["calls"][1]["signature"],
        "sig-read-02"
    );
}

/// Spec 3.8 §7.9 item 7: what DeepSeek answers with HTTP 400 for the hosted tools, and a hosted
/// tool on a model that does not serve it, is refused before anything is sent.
#[tokio::test]
async fn hosted_web_tools_are_refused_before_sending_where_deepseek_rejects_them() {
    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let flash = client(&server, DeepSeekConfig::v4_flash("key"));
    let pro = client(&server, DeepSeekConfig::v4_pro("key"));

    let mut on_pro = ask("deepseek-v4-pro");
    hosted_web_tools(&mut on_pro);
    let mut with_option = ask("deepseek-flash");
    hosted_tool(
        &mut with_option,
        "deepseek_web_search",
        json!({"type": "deepseek_web_search", "allowed_domains": ["example.com"]}),
    );
    let mut twice = ask("deepseek-flash");
    hosted_tool(&mut twice, "search", json!({"type": "deepseek_web_search"}));
    hosted_tool(&mut twice, "search_again", json!({"type": "deepseek_web_search"}));
    let mut unknown = ask("deepseek-flash");
    hosted_tool(&mut unknown, "image_search", json!({"type": "deepseek_image_search"}));
    let mut named = ask("deepseek-flash");
    hosted_web_tools(&mut named);
    let named = with_deepseek_extension(
        named,
        json!({"tool_choice": {"type": "function", "function": {"name": "deepseek_web_search"}}}),
    );

    let mut codes = Vec::new();
    for (client, request) in
        [(&pro, on_pro), (&flash, with_option), (&flash, twice), (&flash, unknown), (&flash, named)]
    {
        let (_, error) = collect(client, request, false).await;
        let error = error.expect("the request is refused");
        assert_eq!(error.category, ErrorCategory::InvalidInput, "{error}");
        codes.push(error.code);
    }
    assert_eq!(
        codes,
        vec![
            "model.deepseek.hosted_tool_unsupported",
            "model.deepseek.hosted_tool_option",
            "model.deepseek.duplicate_hosted_tool",
            "model.deepseek.hosted_tool_unsupported",
            "model.deepseek.tool_choice_unsupported",
        ]
    );
    assert!(server.received_requests().await.expect("recorded").is_empty(), "nothing is sent");
}

/// DeepSeek treats `required` beside a hosted web tool as `auto`, so thinking mode takes it.
#[tokio::test]
async fn required_beside_a_hosted_web_tool_is_sent_in_thinking_mode() {
    use adk_core::{RequestOptions, ToolChoice};

    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let mut request = ask("deepseek-flash");
    hosted_tool(&mut request, "deepseek_web_search", json!({"type": "deepseek_web_search"}));
    let request =
        with_options(request, RequestOptions::default().with_tool_choice(ToolChoice::Required));
    let (_, error) = collect(&client, request, false).await;
    assert!(error.is_none(), "{error:?}");
    assert_eq!(sent_body(&server).await["tool_choice"], "required");
}

/// An empty `ToolChoice::Only` allows no tool: `tool_choice: "none"` with the tools kept.
#[tokio::test]
async fn an_empty_only_sends_none_and_keeps_the_tools() {
    use adk_core::{RequestOptions, ToolChoice};

    let server =
        server_answering(ResponseTemplate::new(200).set_body_json(completion("Sunny.", "stop")))
            .await;
    let client = client(&server, DeepSeekConfig::v4_flash("key"));
    let mut request = ask("deepseek-flash");
    weather_tools(&mut request);
    let request =
        with_options(request, RequestOptions::default().with_tool_choice(ToolChoice::Only(vec![])));
    let (_, error) = collect(&client, request, false).await;
    assert!(error.is_none(), "{error:?}");
    let body = sent_body(&server).await;
    assert_eq!(body["tool_choice"], "none");
    assert_eq!(body["tools"].as_array().map(Vec::len), Some(2));
}

/// The safety check's input rejection is a final policy stop carrying the billed usage, so
/// neither a retry nor a fallback sends the same input again.
#[tokio::test]
async fn a_content_exists_risk_rejection_is_a_policy_stop_with_its_usage() {
    let server = server_answering(ResponseTemplate::new(400).set_body_json(json!({
        "error": {"message": "Content Exists Risk", "type": "invalid_request_error"},
        "usage": {"prompt_tokens": 12, "completion_tokens": 0, "total_tokens": 12,
                  "prompt_cache_hit_tokens": 12, "prompt_cache_miss_tokens": 0}
    })))
    .await;
    let client = DeepSeekClient::new(DeepSeekConfig::v4_flash("key").with_base_url(server.uri()))
        .expect("client builds");
    let (_, error) = collect(&client, ask("deepseek-flash"), false).await;
    let error = error.expect("rejected");
    assert!(error.is_policy_stop(), "{error:?}");
    assert!(!error.is_retryable());
    assert_eq!(error.details.upstream_status_code, Some(400));
    assert_eq!(error.usage_metadata().map(|usage| usage.prompt_token_count), Some(12));
    // The default retry policy does not send it again.
    assert_eq!(server.received_requests().await.expect("recorded").len(), 1);
}

/// A tiny valid PNG, for the live tool-image test.
const ONE_PIXEL_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

fn live_client() -> DeepSeekClient {
    let api_key = std::env::var("DEEPSEEK_API_KEY").expect("DEEPSEEK_API_KEY is set");
    DeepSeekClient::new(DeepSeekConfig::v4_flash(api_key)).expect("client builds")
}

#[tokio::test]
#[ignore = "calls the DeepSeek API; requires DEEPSEEK_API_KEY"]
async fn live_flash_answers_at_low_effort() {
    use adk_core::{EffortLevel, RequestOptions};

    let request = with_options(
        LlmRequest::new("deepseek-flash", vec![Content::new("user").with_text("Say hello.")]),
        RequestOptions::default().with_effort(EffortLevel::Low),
    );
    let (responses, error) = collect(&live_client(), request, false).await;
    assert!(error.is_none(), "{error:?}");
    assert!(responses.iter().any(|response| response.content.is_some()));
}

#[tokio::test]
#[ignore = "calls the DeepSeek API; requires DEEPSEEK_API_KEY"]
async fn live_flash_searches_with_the_hosted_web_tool() {
    let mut request = LlmRequest::new(
        "deepseek-flash",
        vec![Content::new("user").with_text("Search the web: what is the latest Rust release?")],
    );
    hosted_tool(&mut request, "deepseek_web_search", json!({"type": "deepseek_web_search"}));
    let (responses, error) = collect(&live_client(), request, false).await;
    assert!(error.is_none(), "{error:?}");
    let usage = responses.iter().find_map(|response| response.usage_metadata.clone());
    assert!(usage.is_some_and(|usage| !usage.builtin_tool_uses.is_empty()));
}

#[tokio::test]
#[ignore = "calls the DeepSeek API; requires DEEPSEEK_API_KEY"]
async fn live_flash_reads_an_image_a_tool_returned() {
    use base64::Engine;

    let mut request = screenshot_turn("deepseek-flash");
    let png = base64::engine::general_purpose::STANDARD.decode(ONE_PIXEL_PNG).expect("PNG");
    if let Some(Part::FunctionResponse { function_response, .. }) =
        request.contents.last_mut().and_then(|content| content.parts.first_mut())
    {
        function_response.inline_data[0].data = png;
    }
    request.tools.insert(
        "screenshot".to_string(),
        json!({"name": "screenshot", "description": "Takes a screenshot", "parameters": {"type": "object"}}),
    );
    let (responses, error) = collect(&live_client(), request, false).await;
    assert!(error.is_none(), "{error:?}");
    assert!(responses.iter().any(|response| response.content.is_some()));
}

/// Wave A review A-CORE-2: the response `id` of the recorded Flash-1214 stream and of a
/// recorded unary answer is the receipt's request id. DeepSeek serves one tier, so none is
/// reported.
#[tokio::test]
async fn the_receipt_keeps_the_recorded_response_id_as_the_request_id() {
    use adk_core::{InMemoryReceiptSink, ModelCallScope};
    use std::sync::Arc;

    let streamed = server_answering(event_stream(FLASH_1214_PARALLEL_CALLS.to_string())).await;
    let unary = server_answering(
        ResponseTemplate::new(200).set_body_raw(FLASH_HOSTED_WEB_TOOLS, "application/json"),
    )
    .await;
    for (server, stream, id) in
        [(&streamed, true, "5c0e1a2b-7f3d-4e8a-9b21-1214a0c0ffee"), (&unary, false, "c-hosted-1")]
    {
        let mut request = ask("deepseek-flash");
        if !stream {
            hosted_web_tools(&mut request);
        }
        let sink = Arc::new(InMemoryReceiptSink::new());
        let responses: Vec<_> = ModelCallScope::new()
            .with_receipt_sink(sink.clone())
            .generate(&client(server, DeepSeekConfig::v4_flash("key")), request, stream)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(responses.iter().all(Result::is_ok), "{responses:?}");
        let receipt = sink.receipts().await.pop().expect("one receipt");
        assert_eq!(
            (receipt.request_id.as_deref(), receipt.tier_served.as_deref()),
            (Some(id), None),
            "stream: {stream}"
        );
    }
}
