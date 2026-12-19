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
