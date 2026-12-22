//! The Bedrock client against the documented Converse wire shapes: error categories, retries,
//! and streaming with tools.
#![cfg(feature = "bedrock")]

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    AdkError, Content, ErrorCategory, FinishReason, Llm, LlmRequest, LlmResponse, Part,
};
use adk_model::RetryConfig;
use adk_model::bedrock::{BedrockClient, BedrockConfig};
use adk_model::fallback::{FallbackLlm, FallbackTrigger};
use adk_model::{ScriptedLlm, ScriptedResponse};
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODEL: &str = "test.model";

fn client(server: &MockServer) -> BedrockClient {
    let config = BedrockConfig::new("us-east-1", MODEL).with_endpoint_url(server.uri());
    BedrockClient::new_with_api_key(config, "test-key").unwrap()
}

/// Retries `max_retries` times without waiting.
fn retries(max_retries: u32) -> RetryConfig {
    RetryConfig::default()
        .with_max_retries(max_retries)
        .with_initial_delay(Duration::ZERO)
        .with_max_delay(Duration::ZERO)
}

fn request() -> LlmRequest {
    LlmRequest::new(MODEL, vec![Content::new("user").with_text("Weather in Nairobi?")])
}

fn request_with_tool() -> LlmRequest {
    let mut request = request();
    request.tools.insert(
        "weather".to_string(),
        json!({
            "name": "weather",
            "description": "Current weather",
            "parameters": { "type": "object", "properties": { "city": { "type": "string" } } },
        }),
    );
    request
}

fn exception(status: u16, name: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("x-amzn-errortype", name)
        .set_body_json(json!({ "message": message }))
}

async fn call(
    model: &dyn Llm,
    request: LlmRequest,
    stream: bool,
) -> Result<Vec<LlmResponse>, AdkError> {
    let mut responses = model.generate_content(request, stream).await?;
    let mut collected = Vec::new();
    while let Some(response) = responses.next().await {
        collected.push(response?);
    }
    Ok(collected)
}

/// One `application/vnd.amazon.eventstream` message.
fn frame(kind: &str, name: &str, payload: &Value) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(u32::MAX, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
            })
        })
    }
    let name_header = format!(":{kind}-type");
    let mut headers = Vec::new();
    for (name, value) in
        [(":message-type", kind), (&name_header, name), (":content-type", "application/json")]
    {
        headers.push(name.len() as u8);
        headers.extend_from_slice(name.as_bytes());
        headers.push(7);
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value.as_bytes());
    }
    let payload = payload.to_string();
    let total = 12 + headers.len() + payload.len() + 4;
    let mut message = Vec::new();
    message.extend_from_slice(&(total as u32).to_be_bytes());
    message.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    message.extend_from_slice(&crc32(&message).to_be_bytes());
    message.extend_from_slice(&headers);
    message.extend_from_slice(payload.as_bytes());
    message.extend_from_slice(&crc32(&message).to_be_bytes());
    message
}

fn events(events: &[(&str, Value)]) -> ResponseTemplate {
    let body: Vec<u8> =
        events.iter().flat_map(|(name, payload)| frame("event", name, payload)).collect();
    ResponseTemplate::new(200).set_body_raw(body, "application/vnd.amazon.eventstream")
}

fn text_delta(text: &str) -> (&'static str, Value) {
    ("contentBlockDelta", json!({ "contentBlockIndex": 0, "delta": { "text": text } }))
}

fn whole_answer(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "output": { "message": { "role": "assistant", "content": [{ "text": text }] } },
        "stopReason": "end_turn",
        "usage": { "inputTokens": 3, "outputTokens": 2, "totalTokens": 5 },
        "metrics": { "latencyMs": 1 },
    }))
}

/// Every error `Converse` and `ConverseStream` document, with its documented status.
#[tokio::test]
async fn a_documented_error_has_the_category_the_other_clients_report() {
    let cases = [
        (429, "ThrottlingException", ErrorCategory::RateLimited, Some(FallbackTrigger::Retryable)),
        (
            429,
            "ModelNotReadyException",
            ErrorCategory::Unavailable,
            Some(FallbackTrigger::Retryable),
        ),
        (
            503,
            "ServiceUnavailableException",
            ErrorCategory::Unavailable,
            Some(FallbackTrigger::Retryable),
        ),
        (
            500,
            "InternalServerException",
            ErrorCategory::Unavailable,
            Some(FallbackTrigger::Retryable),
        ),
        (424, "ModelErrorException", ErrorCategory::Unavailable, Some(FallbackTrigger::Retryable)),
        (408, "ModelTimeoutException", ErrorCategory::Timeout, Some(FallbackTrigger::Retryable)),
        (
            404,
            "ResourceNotFoundException",
            ErrorCategory::NotFound,
            Some(FallbackTrigger::ModelNotFound),
        ),
        (
            403,
            "AccessDeniedException",
            ErrorCategory::Forbidden,
            Some(FallbackTrigger::AuthFailure),
        ),
        (
            403,
            "ExpiredTokenException",
            ErrorCategory::Unauthorized,
            Some(FallbackTrigger::AuthFailure),
        ),
        (
            400,
            "ServiceQuotaExceededException",
            ErrorCategory::ResourceExhausted,
            Some(FallbackTrigger::QuotaExhausted),
        ),
        (400, "ValidationException", ErrorCategory::InvalidInput, None),
        (502, "SomethingNew", ErrorCategory::Unavailable, Some(FallbackTrigger::Retryable)),
    ];
    for (status, name, category, trigger) in cases {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(exception(status, name, "the reason"))
            .mount(&server)
            .await;
        let model = client(&server).with_retry_config(RetryConfig::disabled());
        for stream in [false, true] {
            let error = call(&model, request(), stream).await.unwrap_err();
            assert_eq!(error.category, category, "{name}, stream {stream}: {error}");
            assert_eq!(FallbackTrigger::for_error(&error), trigger, "{name}: {error}");
            assert_eq!(error.code, "model.bedrock.api_error");
            assert_eq!(error.details.upstream_status_code, Some(status));
            assert_eq!(error.details.metadata["provider_error_code"], name);
            assert!(error.message.ends_with(&format!("{name}: the reason")), "{}", error.message);
        }
    }
}

/// Bedrock words a full context window as a validation error, which compaction and a chain
/// with a larger model recognize by its message.
#[tokio::test]
async fn an_input_over_the_context_window_is_recognized() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(exception(
            400,
            "ValidationException",
            "Input is too long for requested model.",
        ))
        .mount(&server)
        .await;
    let error = call(&client(&server), request(), true).await.unwrap_err();
    assert_eq!(FallbackTrigger::for_error(&error), Some(FallbackTrigger::ContextOverflow));
}

#[tokio::test]
async fn an_unreachable_endpoint_is_unavailable() {
    let config = BedrockConfig::new("us-east-1", MODEL).with_endpoint_url("http://127.0.0.1:1");
    let model = BedrockClient::new_with_api_key(config, "test-key")
        .unwrap()
        .with_retry_config(RetryConfig::disabled());
    let error = call(&model, request(), false).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::Unavailable, "{error}");
    assert_eq!(error.code, "model.bedrock.request");
}

#[tokio::test]
async fn a_throttled_bedrock_model_fails_over() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(exception(429, "ThrottlingException", "Too many requests"))
        .mount(&server)
        .await;
    for stream in [false, true] {
        let bedrock = client(&server).with_retry_config(RetryConfig::disabled());
        let second = ScriptedLlm::new("second", [ScriptedResponse::text("from the second model")]);
        let chain = FallbackLlm::builder(Arc::new(bedrock)).fallback(Arc::new(second)).build();
        let answer = call(&chain, request(), stream).await.unwrap();
        let text: String = answer
            .iter()
            .filter_map(|response| response.content.as_ref())
            .flat_map(|content| content.parts.iter().filter_map(Part::text))
            .collect();
        assert!(text.contains("from the second model"), "stream {stream}: {text}");
    }
}

/// A failure reported inside the stream is named by its event.
#[tokio::test]
async fn an_error_inside_the_stream_has_its_category() {
    for (name, category) in [
        ("throttlingException", ErrorCategory::RateLimited),
        ("serviceUnavailableException", ErrorCategory::Unavailable),
        ("internalServerException", ErrorCategory::Unavailable),
        ("modelStreamErrorException", ErrorCategory::Unavailable),
        ("validationException", ErrorCategory::InvalidInput),
    ] {
        let server = MockServer::start().await;
        let body = [
            frame("event", "messageStart", &json!({ "role": "assistant" })),
            frame("exception", name, &json!({ "message": "the reason" })),
        ]
        .concat();
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(body, "application/vnd.amazon.eventstream"),
            )
            .mount(&server)
            .await;
        let error = call(&client(&server), request(), true).await.unwrap_err();
        assert_eq!(error.category, category, "{name}: {error}");
        assert!(error.message.ends_with("the reason"), "{}", error.message);
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(events(&[("messageStart", json!({ "role": "assistant" })), text_delta("Su")]))
        .mount(&server)
        .await;
    let error = call(&client(&server), request(), true).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::Unavailable, "{error}");
    assert_eq!(error.code, "model.bedrock.incomplete_stream");
}

#[tokio::test]
async fn the_retry_configuration_sets_the_number_of_attempts() {
    for (config, attempts) in
        [(RetryConfig::disabled(), 1), (retries(0), 1), (retries(1), 2), (retries(4), 5)]
    {
        for stream in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(exception(503, "ServiceUnavailableException", "busy"))
                .mount(&server)
                .await;
            let model = client(&server).with_retry_config(config.clone());
            call(&model, request(), stream).await.unwrap_err();
            let received = server.received_requests().await.unwrap().len();
            assert_eq!(received, attempts, "{config:?}, stream {stream}");
        }
    }
}

#[tokio::test]
async fn a_retry_succeeds_and_a_refused_request_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            exception(429, "ThrottlingException", "slow down")
                .insert_header("x-amz-retry-after", "1"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST")).respond_with(whole_answer("Sunny.")).mount(&server).await;
    let answer = call(&client(&server), request(), false).await.unwrap();
    assert_eq!(answer[0].content.as_ref().unwrap().parts[0].text(), Some("Sunny."));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(exception(400, "ValidationException", "bad request"))
        .expect(1)
        .mount(&server)
        .await;
    call(&client(&server).with_retry_config(retries(3)), request(), false).await.unwrap_err();
}

/// A request with tools streams: the text arrives as it is written, and each call arrives
/// once, with its arguments, in the response that ends the turn.
#[tokio::test]
async fn a_request_with_tools_streams_its_text_and_its_calls() {
    let server = MockServer::start().await;
    let tool_start = |index: u32, id: &str| {
        let start = json!({ "toolUse": { "toolUseId": id, "name": "weather" } });
        ("contentBlockStart", json!({ "contentBlockIndex": index, "start": start }))
    };
    let tool_delta = |index: u32, input: &str| {
        let delta = json!({ "toolUse": { "input": input } });
        ("contentBlockDelta", json!({ "contentBlockIndex": index, "delta": delta }))
    };
    let stop = |index: u32| ("contentBlockStop", json!({ "contentBlockIndex": index }));
    Mock::given(method("POST"))
        .and(path(format!("/model/{MODEL}/converse-stream")))
        .respond_with(events(&[
            ("messageStart", json!({ "role": "assistant" })),
            text_delta("Let me "),
            text_delta("look."),
            stop(0),
            tool_start(1, "tooluse_1"),
            tool_delta(1, "{\"city\":"),
            tool_delta(1, "\"Nairobi\"}"),
            stop(1),
            tool_start(2, "tooluse_2"),
            stop(2),
            ("messageStop", json!({ "stopReason": "tool_use" })),
            (
                "metadata",
                json!({
                    "usage": { "inputTokens": 9, "outputTokens": 4, "totalTokens": 13 },
                    "metrics": { "latencyMs": 1 },
                }),
            ),
        ]))
        .expect(1)
        .mount(&server)
        .await;

    let responses = call(&client(&server), request_with_tool(), true).await.unwrap();
    let [first, second, last] = responses.as_slice() else {
        panic!("two deltas and the end of the turn, got {responses:#?}");
    };
    let text = |response: &LlmResponse| {
        (response.partial, response.content.as_ref().unwrap().parts[0].text().unwrap().to_string())
    };
    assert_eq!(text(first), (true, "Let me ".to_string()));
    assert_eq!(text(second), (true, "look.".to_string()));

    let call = |id: &str, args: Value| Part::FunctionCall {
        name: "weather".to_string(),
        args,
        id: Some(id.to_string()),
        thought_signature: None,
    };
    assert_eq!(
        last.content.as_ref().unwrap().parts,
        [call("tooluse_1", json!({ "city": "Nairobi" })), call("tooluse_2", json!({}))]
    );
    assert!(!last.partial && !last.turn_complete, "the tools have yet to run");
    assert_eq!(last.finish_reason, Some(FinishReason::Stop));
    assert_eq!(last.usage_metadata.as_ref().unwrap().total_token_count, 13);
}

/// Some models take tools in `Converse` only. Their refusal is learnt from the first request.
#[tokio::test]
async fn a_model_without_streamed_tools_is_answered_by_converse() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/model/{MODEL}/converse-stream")))
        .respond_with(exception(
            400,
            "ValidationException",
            "This model doesn't support tool use in streaming mode.",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/model/{MODEL}/converse")))
        .respond_with(whole_answer("Sunny."))
        .expect(2)
        .mount(&server)
        .await;
    let model = client(&server);
    for _ in 0..2 {
        let answer = call(&model, request_with_tool(), true).await.unwrap();
        assert_eq!(answer[0].content.as_ref().unwrap().parts[0].text(), Some("Sunny."));
    }
}

/// AWS's answer to a role whose policy lacks the action a streamed request needs.
fn streaming_denied() -> ResponseTemplate {
    exception(
        403,
        "AccessDeniedException",
        "User: arn:aws:iam::123456789012:user/app is not authorized to perform: \
         bedrock:InvokeModelWithResponseStream on resource: \
         arn:aws:bedrock:us-east-1::foundation-model/test.model because no identity-based policy \
         allows the bedrock:InvokeModelWithResponseStream action",
    )
}

/// `Converse` needs `bedrock:InvokeModel` only, which is all a role needed to run tools before
/// they streamed.
#[tokio::test]
async fn a_role_without_the_streaming_permission_still_runs_tools() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/model/{MODEL}/converse-stream")))
        .respond_with(streaming_denied())
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/model/{MODEL}/converse")))
        .respond_with(whole_answer("Sunny."))
        .expect(2)
        .mount(&server)
        .await;
    let model = client(&server);
    for _ in 0..2 {
        let answer = call(&model, request_with_tool(), true).await.unwrap();
        assert_eq!(answer[0].content.as_ref().unwrap().parts[0].text(), Some("Sunny."));
    }

    // A streamed request without tools needs the permission, as it always did.
    let error = call(&model, request(), true).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::Forbidden);
}

/// A role that `Converse` refuses too has no access to the model, which says nothing about
/// streaming: once it has access, its requests stream.
#[tokio::test]
async fn a_role_without_access_to_the_model_streams_once_it_has_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(exception(
            403,
            "AccessDeniedException",
            "You don't have access to the model with the specified model ID.",
        ))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/model/{MODEL}/converse-stream")))
        .respond_with(events(&[
            text_delta("Sunny."),
            ("messageStop", json!({ "stopReason": "end_turn" })),
        ]))
        .expect(1)
        .mount(&server)
        .await;
    let model = client(&server);

    let error = call(&model, request_with_tool(), true).await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::Forbidden);

    let answer = call(&model, request_with_tool(), true).await.unwrap();
    assert!(answer[0].partial, "{answer:?}");
}
