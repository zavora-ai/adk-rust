#![cfg(feature = "anthropic")]

use adk_core::{Content, ErrorCategory, Llm, LlmRequest};
use adk_model::{
    HttpTimeouts,
    anthropic::{AnthropicClient, AnthropicConfig},
    retry::RetryConfig,
};
use futures::StreamExt;
use serde_json::Value;
use std::time::Duration;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn request() -> LlmRequest {
    LlmRequest::new("claude-sonnet-4-6", vec![Content::new("user").with_text("Hello")])
}

#[tokio::test]
async fn preserves_http_status_and_retry_delay() {
    for (status, category) in [
        (429, ErrorCategory::RateLimited),
        (500, ErrorCategory::Unavailable),
        (502, ErrorCategory::Unavailable),
        (503, ErrorCategory::Unavailable),
        (504, ErrorCategory::Unavailable),
        (529, ErrorCategory::Unavailable),
        (599, ErrorCategory::Internal),
    ] {
        for stream in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).and(path("/v1/messages"))
                .respond_with(ResponseTemplate::new(status).insert_header("retry-after","17").set_body_json(serde_json::json!({"error":{"type":"api_error","message":"Fixture failure"}})))
                .expect(1).mount(&server).await;
            let model = AnthropicClient::new(
                AnthropicConfig::new("fixture-key", "claude-sonnet-4-6")
                    .with_base_url(server.uri()),
            )
            .unwrap()
            .with_retry_config(RetryConfig::disabled());
            let result = model.generate_content(request(), stream).await;
            let error = match result {
                Err(error) => error,
                Ok(mut events) => events.next().await.unwrap().unwrap_err(),
            };
            assert_eq!(error.details.upstream_status_code, Some(status));
            assert_eq!(error.category, category);
            assert_eq!(
                error.retry.retry_after(),
                error.retry.should_retry.then_some(Duration::from_secs(17))
            );
            server.verify().await;
        }
    }
}

#[tokio::test]
async fn classifies_response_header_timeouts() {
    for stream in [false, true] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(300)))
            .expect(1)
            .mount(&server)
            .await;
        let model = AnthropicClient::new(
            AnthropicConfig::new("fixture-key", "claude-sonnet-4-6").with_base_url(server.uri()),
        )
        .unwrap()
        .with_retry_config(RetryConfig::disabled())
        .with_timeouts(HttpTimeouts::new(Duration::from_secs(1), Duration::from_millis(40)))
        .unwrap();
        let error = match model.generate_content(request(), stream).await {
            Err(error) => error,
            Ok(mut events) => events.next().await.unwrap().unwrap_err(),
        };
        assert_eq!(error.category, ErrorCategory::Timeout);
        assert_eq!(error.code, "model.anthropic.timeout");
        assert!(error.retry.should_retry);
        server.verify().await;
    }
}

fn client(server: &MockServer, retry: RetryConfig) -> AnthropicClient {
    AnthropicClient::new(
        AnthropicConfig::new("fixture-key", "claude-sonnet-4-6").with_base_url(server.uri()),
    )
    .unwrap()
    .with_retry_config(retry)
}

#[tokio::test]
async fn keeps_the_request_id_and_error_type_of_every_client_error_status() {
    for (status, error_type, category) in [
        (400, "invalid_request_error", ErrorCategory::InvalidInput),
        (401, "authentication_error", ErrorCategory::Unauthorized),
        (403, "permission_error", ErrorCategory::Forbidden),
        (404, "not_found_error", ErrorCategory::NotFound),
        (429, "rate_limit_error", ErrorCategory::RateLimited),
    ] {
        for stream in [false, true] {
            let server = MockServer::start().await;
            let body = serde_json::json!({
                "type": "error",
                "error": {"type": error_type, "message": "Fixture failure"},
            });
            Mock::given(method("POST"))
                .and(path("/v1/messages"))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("request-id", "req_fixture")
                        .set_body_json(body),
                )
                .expect(1)
                .mount(&server)
                .await;
            let model = client(&server, RetryConfig::disabled());
            let error = match model.generate_content(request(), stream).await {
                Err(error) => error,
                Ok(mut events) => events.next().await.unwrap().unwrap_err(),
            };
            assert_eq!(
                (
                    error.category,
                    error.code,
                    error.details.upstream_status_code,
                    error.details.request_id.as_deref(),
                    error.details.metadata.get("provider_error_code").and_then(Value::as_str),
                ),
                (
                    category,
                    "model.anthropic.api_error",
                    Some(status),
                    Some("req_fixture"),
                    Some(error_type)
                ),
                "status {status}, stream {stream}"
            );
            server.verify().await;
        }
    }
}

#[tokio::test]
async fn a_response_that_does_not_decode_is_an_internal_error_and_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_string("{\"id\": \"msg_1\""),
        )
        .expect(1)
        .mount(&server)
        .await;
    let model = client(&server, RetryConfig::default());

    let error = model.generate_content(request(), false).await.unwrap().next().await.unwrap();
    let error = error.unwrap_err();

    assert_eq!(
        (error.category, error.code, error.details.upstream_status_code, error.is_retryable()),
        (ErrorCategory::Internal, "model.anthropic.decode", None, false)
    );
    assert!(error.message.contains("Failed to parse response"), "{}", error.message);
    assert_eq!(error.details.metadata["previous_code"], "model.anthropic.api_error");
    server.verify().await;
}

#[tokio::test]
async fn a_malformed_stream_event_ends_the_turn_with_the_decode_code() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("event: message_start\ndata: {not json}\n\n"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let model = client(&server, RetryConfig::disabled());

    let items: Vec<_> = model.generate_content(request(), true).await.unwrap().collect().await;
    let last = items.last().expect("the stream yields its failure").as_ref().unwrap();

    assert_eq!(last.error_code.as_deref(), Some("model.anthropic.decode"));
    assert!(last.turn_complete);
    server.verify().await;
}
