//! Responses request bodies follow each model's capability row: system text placement,
//! sampling parameters and message phases; the client's service tier and prompt cache
//! retention reach the wire; server-side and standalone compaction use the documented fields
//! and endpoint (spec 3.8 §7.6 step 3, OA-D5…D7, D9, D10, D12).

#![cfg(feature = "openai")]

use adk_core::{Content, ErrorCategory, GenerateContentConfig, Llm, LlmRequest, OpaqueItem};
use adk_model::openai::{
    OpenAIResponsesClient, OpenAIResponsesConfig, PromptCacheRetention, ServiceTier,
};
use adk_model::retry::RetryConfig;
use futures::TryStreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn responses_server(model: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_2", "object": "response", "created_at": 0, "model": model,
            "status": "completed",
            "output": [{"type": "message", "id": "msg_2", "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
            "usage": {
                "input_tokens": 1, "input_tokens_details": {"cached_tokens": 0},
                "output_tokens": 1, "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 2
            }
        })))
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer, config: OpenAIResponsesConfig) -> OpenAIResponsesClient {
    OpenAIResponsesClient::new(config.with_base_url(server.uri()))
        .unwrap()
        .with_retry_config(RetryConfig::disabled())
}

/// A conversation with system text, an earlier answer and sampling parameters.
fn conversation(model: &str, openai: Value) -> LlmRequest {
    let mut config =
        GenerateContentConfig { temperature: Some(0.5), top_p: Some(0.25), ..Default::default() };
    config.extensions.insert("openai".to_string(), openai);
    LlmRequest::new(
        model,
        vec![
            Content::new("system").with_text("Be brief."),
            Content::new("user").with_text("Hi"),
            Content::new("model").with_text("Hello."),
            Content::new("user").with_text("Next?"),
        ],
    )
    .with_config(config)
}

/// The body of the one generation request `model` sent for `request`.
async fn sent_body(config: OpenAIResponsesConfig, request: LlmRequest) -> Value {
    let server = responses_server(&config.model).await;
    let model = client(&server, config);
    model.generate_content(request, false).await.unwrap().try_collect::<Vec<_>>().await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    serde_json::from_slice(&requests[0].body).unwrap()
}

fn user(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": text})
}

#[tokio::test]
async fn gpt_6_3_astra_takes_a_leading_developer_message_and_no_sampling_parameters() {
    let config = OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra")
        .with_service_tier(ServiceTier::Priority)
        .with_prompt_cache_retention(PromptCacheRetention::TwentyFourHours);
    let body = sent_body(config, conversation("gpt-6.3-astra", json!({}))).await;
    assert_eq!(
        body,
        json!({
            "model": "gpt-6.3-astra",
            "input": [
                {"type": "message", "role": "developer", "content": "Be brief."},
                user("Hi"),
                {"type": "message", "role": "assistant", "content": "Hello.",
                 "phase": "final_answer"},
                user("Next?"),
            ],
            "service_tier": "priority",
            "prompt_cache_retention": "24h",
            "stream": false,
        })
    );
}

#[tokio::test]
async fn gpt_6_1_sol_keeps_instructions_and_sampling_parameters() {
    let config = OpenAIResponsesConfig::new("test-key", "gpt-6.1-sol");
    let body = sent_body(config, conversation("gpt-6.1-sol", json!({}))).await;
    assert_eq!(
        body,
        json!({
            "model": "gpt-6.1-sol",
            "instructions": "Be brief.",
            "input": [
                user("Hi"),
                {"type": "message", "role": "assistant", "content": "Hello.",
                 "phase": "final_answer"},
                user("Next?"),
            ],
            "temperature": 0.5,
            "top_p": 0.25,
            "stream": false,
        })
    );
}

#[tokio::test]
async fn a_chained_gpt_6_3_astra_request_keeps_instructions_and_the_request_tier() {
    let config = OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra")
        .with_service_tier(ServiceTier::Priority)
        .with_prompt_cache_retention(PromptCacheRetention::TwentyFourHours);
    let openai = json!({
        "previous_response_id": "resp_1",
        // 6.3 Astra is not served at flex, so the request asks for the standard tier.
        "service_tier": "default",
        "prompt_cache_retention": "in_memory",
    });
    let body = sent_body(config, conversation("gpt-6.3-astra", openai)).await;
    assert_eq!(
        (
            &body["instructions"],
            &body["input"][0],
            &body["previous_response_id"],
            &body["service_tier"],
            &body["prompt_cache_retention"]
        ),
        (
            &json!("Be brief."),
            &user("Hi"),
            &json!("resp_1"),
            &json!("default"),
            &json!("in_memory")
        )
    );
}

#[tokio::test]
async fn a_fine_tune_without_a_capability_row_is_sent_as_before() {
    let config = OpenAIResponsesConfig::new("test-key", "ft:gpt-6.1-sol:acme:support");
    let body = sent_body(config, conversation("ft:gpt-6.1-sol:acme:support", json!({}))).await;
    assert_eq!(
        body,
        json!({
            "model": "ft:gpt-6.1-sol:acme:support",
            "instructions": "Be brief.",
            "input": [
                user("Hi"),
                {"type": "message", "role": "assistant", "content": "Hello."},
                user("Next?"),
            ],
            "temperature": 0.5,
            "top_p": 0.25,
            "stream": false,
        })
    );
}

#[tokio::test]
async fn auto_compaction_is_sent_as_context_management() {
    let config = OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra");
    let openai = json!({"auto_compaction": true, "compact_threshold": 200_000});
    let body = sent_body(config, conversation("gpt-6.3-astra", openai)).await;
    assert_eq!(
        (&body["context_management"], body.get("metadata")),
        (&json!([{"type": "compaction", "compact_threshold": 200_000}]), None)
    );
}

async fn compaction_server(status: u16, body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses/compact"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    server
}

fn compaction() -> Value {
    json!({
        "id": "cmp_resp_1", "object": "response.compaction", "created_at": 1_764_967_971,
        "output": [
            {"id": "msg_0", "type": "message", "role": "user", "status": "completed",
             "content": [{"type": "input_text", "text": "Hi"}]},
            {"id": "cmp_1", "type": "compaction", "encrypted_content": "gAAAA"}
        ],
        "usage": {
            "input_tokens": 139, "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 438, "output_tokens_details": {"reasoning_tokens": 64},
            "total_tokens": 577
        }
    })
}

#[tokio::test]
async fn compact_history_posts_the_history_to_the_compact_endpoint() {
    let server = compaction_server(200, compaction()).await;
    let model = client(
        &server,
        OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra")
            .with_service_tier(ServiceTier::Priority),
    );
    let window = model.compact_history(&conversation("gpt-6.3-astra", json!({}))).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "gpt-6.3-astra",
            "input": [
                {"type": "message", "role": "developer", "content": "Be brief."},
                user("Hi"),
                {"type": "message", "role": "assistant", "content": "Hello.",
                 "phase": "final_answer"},
                user("Next?"),
            ],
            "service_tier": "priority",
        })
    );
    assert_eq!(
        (window.id.as_str(), window.contents, window.usage.map(|usage| usage.total_token_count)),
        (
            "cmp_resp_1",
            vec![
                Content::new("user").with_text("Hi"),
                Content {
                    role: "model".to_string(),
                    parts: vec![
                        OpaqueItem::new("openai", "compaction", compaction()["output"][1].clone())
                            .to_part()
                    ],
                },
            ],
            Some(577)
        )
    );
}

#[tokio::test]
async fn compact_response_compacts_a_stored_conversation_without_chaining_from_it() {
    let server = compaction_server(200, compaction()).await;
    let model = client(&server, OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra"));
    let response = model.compact_response("resp_1").await.unwrap();

    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body, json!({"model": "gpt-6.3-astra", "previous_response_id": "resp_1"}));
    assert_eq!(
        (response.content, response.provider_metadata, response.turn_complete),
        (
            Some(Content {
                role: "model".to_string(),
                parts: vec![
                    OpaqueItem::new("openai", "compaction", compaction()["output"][1].clone())
                        .to_part()
                ],
            }),
            Some(json!({"openai": {"compaction_id": "cmp_resp_1"}})),
            true
        )
    );
}

#[tokio::test]
async fn an_unknown_stored_conversation_is_not_found() {
    let server = compaction_server(
        404,
        json!({"error": {"message": "Previous response not found", "type": "invalid_request_error",
            "code": "previous_response_not_found"}}),
    )
    .await;
    let model = client(&server, OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra"));
    let error = model.compact_response("resp_missing").await.unwrap_err();
    assert_eq!(
        (error.code, error.category, error.details.upstream_status_code),
        ("model.openai_responses.compaction_not_found", ErrorCategory::NotFound, Some(404))
    );
}

#[tokio::test]
async fn a_compaction_stopped_by_a_safety_policy_is_a_final_policy_stop() {
    for policy in ["cyber_policy", "misalignment_policy_violation"] {
        let server = compaction_server(
            403,
            json!({"error": {"message": "This request was stopped.", "type": "invalid_request_error",
                "code": policy}}),
        )
        .await;
        let model = client(&server, OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra"));
        let error = model.compact_response("resp_1").await.unwrap_err();
        assert!(error.is_policy_stop(), "{policy}: {error}");
        assert!(!error.is_retryable(), "{policy}");
        assert_eq!(error.details.upstream_status_code, Some(403));
    }
}
