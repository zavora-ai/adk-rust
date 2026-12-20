use super::*;
use crate::anthropic::{AnthropicClient, AnthropicConfig};
use crate::retry::RetryConfig;
use adk_anthropic::HeaderValue;
use adk_core::{Content, GenerateContentConfig, Llm, LlmRequest, Part};
use futures::TryStreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn client(server: &MockServer) -> AnthropicClient {
    let mut headers = HeaderMap::new();
    headers.insert("x-fixture", HeaderValue::from_static("original"));
    headers.insert("anthropic-version", HeaderValue::from_static("fixture-version"));
    headers.insert(
        "anthropic-beta",
        HeaderValue::from_static("fixture-beta,structured-outputs-2025-11-13"),
    );
    AnthropicClient::new(
        AnthropicConfig::new("fixture-key", "claude-opus-5")
            .with_base_url(format!("{}/gateway", server.uri()))
            .with_fast_mode(true)
            .with_context_management(adk_anthropic::ContextManagement::clear_thinking()),
    )
    .unwrap()
    .with_default_headers(headers)
    .with_retry_config(RetryConfig::disabled())
}

fn request() -> LlmRequest {
    let mut request = LlmRequest::new(
        "claude-opus-5",
        vec![
            Content::new("system").with_text("System instructions"),
            Content::new("user").with_text("Hello"),
        ],
    );
    let mut config = GenerateContentConfig::default();
    config.extensions.insert(
        "anthropic".into(),
        json!({"built_in_tools":[{
            "type":"custom", "name":"fixture", "strict":true,
            "input_schema":{"type":"object","properties":{},"additionalProperties":false}
        }]}),
    );
    request.config = Some(config);
    request
}

fn response(streaming: bool) -> ResponseTemplate {
    let message = json!({
        "id":"msg_fixture", "type":"message", "role":"assistant",
        "model":"claude-opus-5", "content":[{"type":"text","text":"done"}],
        "stop_reason":"end_turn", "stop_sequence":null,
        "usage":{"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":4}
    });
    if !streaming {
        return ResponseTemplate::new(200).set_body_json(message);
    }
    let mut start = message;
    start["content"] = json!([]);
    start["stop_reason"] = Value::Null;
    start["usage"]["output_tokens"] = json!(0);
    let events = [
        json!({"type":"message_start","message":start}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ];
    let body = events
        .iter()
        .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
        .collect::<String>();
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

async fn mount(server: &MockServer, streaming: bool, count: u64) {
    Mock::given(method("POST"))
        .and(path("/gateway/v1/messages"))
        .respond_with(response(streaming))
        .expect(count)
        .mount(server)
        .await;
}

#[tokio::test]
async fn preserves_composed_tool_parameters() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        mount(&server, streaming, 1).await;
        let schema = json!({
            "type":"object",
            "properties":{
                "action":{"type":"string","enum":["read","write"]},
                "value":{"type":"string","description":"Required when writing"}
            },
            "required":["action"],
            "additionalProperties":false,
            "oneOf":[
                {"type":"object","properties":{"action":{"const":"read"}},"required":["action"],"additionalProperties":false},
                {"type":"object","properties":{"action":{"const":"write"},"value":{"type":"string"}},"required":["action","value"],"additionalProperties":false}
            ]
        });
        let mut request = request();
        request.config = None;
        request.tools.insert(
            "composed".into(),
            json!({"description":"Read or write a value","parameters":schema,"strict":false}),
        );
        // Anthropic documents no `not` keyword for strict tools.
        request.tools.insert(
            "strict_composed".into(),
            json!({"description":"Read or write a value","parameters":schema,"strict":true}),
        );
        request.tools.insert(
            "unspecified".into(),
            json!({"description":"Read or write a value","parameters":schema}),
        );
        client(&server)
            .generate_content(request.clone(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        let body: Value = serde_json::from_slice(&received[0].body).unwrap();
        let input = &body["tools"][0]["input_schema"];
        for keyword in ["oneOf", "allOf", "anyOf"] {
            assert!(input.get(keyword).is_none());
        }
        assert_eq!(input["type"], "object");
        assert_eq!(input["properties"], schema["properties"]);
        assert_eq!(input["required"], schema["required"]);
        assert_eq!(input["not"]["not"]["oneOf"], schema["oneOf"]);
        assert_eq!(body["tools"][0]["strict"], false);
        assert_eq!(body["tools"][1]["input_schema"], schema);
        assert_eq!(body["tools"][1]["strict"], true);
        assert_eq!(body["tools"][2]["input_schema"], *input);
        assert!(body["tools"][2].get("strict").is_none());
        assert_eq!(request.tools["composed"]["parameters"], schema);
    }
}

#[tokio::test]
async fn replaces_body_and_headers() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        mount(&server, streaming, 1).await;
        let adapter: RequestAdapter = Arc::new(move |body, headers| {
            assert_eq!(body["stream"], streaming);
            assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
            assert_eq!(body["tools"][0]["strict"], true);
            assert_eq!(body["context_management"]["edits"][0]["type"], "clear_thinking_20251015");
            assert_eq!(
                headers["anthropic-beta"],
                "fixture-beta,structured-outputs-2025-11-13,context-management-2025-06-27,fast-mode-2026-02-01"
            );
            body["metadata"] = json!({"user_id":"fixture-user"});
            body["max_tokens"] = json!(321);
            body["system"][0]["text"] = json!("Adapted instructions");
            body["tools"][0]["description"] = json!("Adapted tool");
            headers.remove("x-api-key");
            headers.remove("x-fixture");
            headers.insert("authorization", HeaderValue::from_static("Bearer fixture-token"));
            Ok(())
        });
        let replies = client(&server)
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let final_reply = replies.last().unwrap();
        assert!(final_reply.turn_complete);
        let usage = final_reply.usage_metadata.as_ref().unwrap();
        assert_eq!(usage.prompt_token_count, 14);
        assert_eq!(usage.cache_read_input_token_count, Some(4));
        assert!(
            final_reply
                .content
                .as_ref()
                .unwrap()
                .parts
                .iter()
                .any(|part| { matches!(part, Part::Text { text } if text == "done") })
        );
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        let headers = &received[0].headers;
        assert!(!headers.contains_key("x-api-key"));
        assert!(!headers.contains_key("x-fixture"));
        assert_eq!(headers["authorization"], "Bearer fixture-token");
        assert_eq!(headers["anthropic-version"], "fixture-version");
        assert_eq!(
            headers["accept"],
            if streaming { "text/event-stream" } else { "application/json" }
        );
        assert_eq!(
            headers["anthropic-beta"],
            "fixture-beta,structured-outputs-2025-11-13,context-management-2025-06-27,fast-mode-2026-02-01"
        );
        let body: Value = serde_json::from_slice(&received[0].body).unwrap();
        assert_eq!(body["metadata"]["user_id"], "fixture-user");
        assert_eq!(body["max_tokens"], 321);
        assert_eq!(body["system"][0]["text"], "Adapted instructions");
        assert_eq!(body["tools"][0]["description"], "Adapted tool");
        assert_eq!(body["cache_control"]["type"], "ephemeral");
        assert_eq!(body["stream"], streaming);
    }
}

#[tokio::test]
async fn no_op_matches_default_request() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        mount(&server, streaming, 2).await;
        let no_op: RequestAdapter = Arc::new(|_, _| Ok(()));
        for adapter in [None, Some(no_op.clone())] {
            let mut client = client(&server);
            if let Some(adapter) = adapter {
                client = client.with_request_adapter(adapter);
            }
            client
                .generate_content(request(), streaming)
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].body, requests[1].body);
        assert_eq!(requests[0].headers, requests[1].headers);
    }
}

#[tokio::test]
async fn adapter_error_prevents_dispatch() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        let adapter: RequestAdapter = Arc::new(|_, _| {
            Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                "fixture.adapter",
                "Request adaptation failed",
            ))
        });
        let error = client(&server)
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err();
        assert_eq!(error.code, "fixture.adapter");
        assert_eq!(error.message, "Request adaptation failed");
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn invalid_body_prevents_dispatch() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        let adapter: RequestAdapter = Arc::new(|body, _| {
            body["messages"] = json!("invalid");
            Ok(())
        });
        let error = client(&server)
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err();
        assert_eq!(error.code, "model.anthropic.request_adapter");
        assert_eq!(error.category, ErrorCategory::InvalidInput);
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn an_unmodelled_field_is_sent_through_the_raw_path() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        mount(&server, streaming, 1).await;
        let adapter: RequestAdapter = Arc::new(|body, headers| {
            body["gateway_route"] = json!("fixture");
            body["messages"][0]["content"][0]["x_trace"] = json!("kept");
            body["temperature"] = Value::Null;
            headers.insert("x-fixture", HeaderValue::from_static("adapted"));
            Ok(())
        });
        let replies = client(&server)
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(replies.last().unwrap().turn_complete);
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].headers["x-fixture"], "adapted");
        assert_eq!(
            received[0].headers["anthropic-beta"],
            "fixture-beta,structured-outputs-2025-11-13,context-management-2025-06-27,fast-mode-2026-02-01"
        );
        let body: Value = serde_json::from_slice(&received[0].body).unwrap();
        assert_eq!(body["gateway_route"], "fixture");
        assert_eq!(body["messages"][0]["content"][0]["x_trace"], "kept");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["stream"], streaming);
        assert_eq!(body["tools"][0]["name"], "fixture");
    }
}

#[tokio::test]
async fn a_tool_the_typed_parameters_cannot_hold_reaches_the_wire_unchanged() {
    let future_tool = json!({
        "type": "future_tool_20270101",
        "name": "future",
        "knob": {"level": 3, "modes": ["a", "b"]}
    });
    for streaming in [false, true] {
        let server = MockServer::start().await;
        mount(&server, streaming, 1).await;
        let mut request = request();
        request.config.as_mut().unwrap().extensions.insert(
            "anthropic".into(),
            json!({"built_in_tools": [
                future_tool.clone(),
                {"type": "web_search_20260209", "name": "web_search", "max_uses": 2}
            ]}),
        );
        client(&server)
            .generate_content(request, streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        let body: Value = serde_json::from_slice(&received[0].body).unwrap();
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        // The modelled tool keeps its place among the typed tools; the other follows them.
        assert_eq!(tools[0]["type"], "web_search_20260209");
        assert_eq!(tools[1], future_tool);
        assert_eq!(body["stream"], streaming);
        assert_eq!(received[0].headers["x-fixture"], "original");
        assert_eq!(
            received[0].headers["accept"],
            if streaming { "text/event-stream" } else { "application/json" }
        );
    }
}

#[tokio::test]
async fn response_mode_is_fixed() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        let adapter: RequestAdapter = Arc::new(move |body, _| {
            body["stream"] = json!(!streaming);
            Ok(())
        });
        let error = client(&server)
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err();
        assert_eq!(error.code, "model.anthropic.request_adapter");
        assert_eq!(error.category, ErrorCategory::InvalidInput);
        assert_eq!(error.message, "Request adapter changed Anthropic response mode");
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn invalid_parameters_prevent_dispatch() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        let adapter: RequestAdapter = Arc::new(|body, _| {
            body["max_tokens"] = json!(0);
            Ok(())
        });
        let error = client(&server)
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err();
        assert_eq!(error.code, "model.anthropic.request_adapter");
        assert_eq!(error.category, ErrorCategory::InvalidInput);
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn disabled_retry_runs_once() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_json(
                json!({"type":"error","error":{"type":"overloaded_error","message":"Unavailable"}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let adapter: RequestAdapter = Arc::new(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let client = client(&server).with_request_adapter(adapter);
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            client.generate_content(request(), streaming).await?.try_collect::<Vec<_>>().await
        })
        .await
        .expect("Disabled retries must return the first failure");
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn retry_reapplies_adapter() {
    for streaming in [false, true] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/gateway/v1/messages"))
            .respond_with(ResponseTemplate::new(503).set_body_json(
                json!({"type":"error","error":{"type":"overloaded_error","message":"Unavailable"}}),
            ))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        mount(&server, streaming, 1).await;
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let adapter: RequestAdapter = Arc::new(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        client(&server)
            .with_retry_config(
                RetryConfig::default()
                    .with_max_retries(1)
                    .with_initial_delay(Duration::ZERO)
                    .with_max_delay(Duration::ZERO),
            )
            .with_request_adapter(adapter)
            .generate_content(request(), streaming)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn beta_header_can_be_removed() {
    let server = MockServer::start().await;
    let client = client(&server);
    let params = AnthropicClient::build_message_params(
        "claude-opus-5",
        4096,
        &request(),
        client.anthropic_config(),
    )
    .unwrap();
    let adapter: RequestAdapter = Arc::new(|_, headers| {
        assert!(headers.contains_key("anthropic-beta"));
        headers.remove("anthropic-beta");
        Ok(())
    });
    let Outgoing::Typed(_, headers) =
        prepare(client.inner(), &params, &[], Some(&adapter)).unwrap()
    else {
        panic!("a header change keeps the typed parameters");
    };
    assert!(!headers.contains_key("anthropic-beta"));
}

#[tokio::test]
async fn unpolled_stream_skips_adapter() {
    let server = MockServer::start().await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let observed = attempts.clone();
    let adapter: RequestAdapter = Arc::new(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let stream = client(&server)
        .with_request_adapter(adapter)
        .generate_content(request(), true)
        .await
        .unwrap();
    drop(stream);
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[test]
fn a_thread_continue_sends_no_unmodelled_tool() {
    let client = adk_anthropic::Anthropic::new(Some("fixture-key".to_string())).unwrap();
    let wait = json!({"type": "wait_20261101", "name": "wait"});
    let mut params = adk_anthropic::MessageCreateParams::new(
        1_024,
        vec![adk_anthropic::MessageParam::new_with_string(
            "And the food?".to_string(),
            adk_anthropic::MessageRole::User,
        )],
        adk_anthropic::Model::Custom("claude-opus-5-5".to_string()),
    );
    params.thread = Some(adk_anthropic::ThreadParam::continue_from("msg_1"));
    let Outgoing::Typed(sent, _) =
        prepare(&client, &params, std::slice::from_ref(&wait), None).expect("request prepares")
    else {
        panic!("a continue request holds only modelled fields");
    };
    assert_eq!(sent.tools, None);

    params.thread = Some(adk_anthropic::ThreadParam::Create);
    let Outgoing::Raw(body, _) =
        prepare(&client, &params, std::slice::from_ref(&wait), None).expect("request prepares")
    else {
        panic!("a create request carries the unmodelled tool");
    };
    assert_eq!(body["tools"], json!([wait]));
}

#[test]
fn the_raw_fallback_sends_the_typed_body_and_applies_the_typed_guards() {
    let client = adk_anthropic::Anthropic::new(Some("fixture-key".to_string())).unwrap();
    let future_tool = json!({"type": "future_tool_20270101", "name": "future"});
    let mut params = adk_anthropic::MessageCreateParams::new(
        1_024,
        vec![adk_anthropic::MessageParam::new_with_string(
            "Hello".to_string(),
            adk_anthropic::MessageRole::User,
        )],
        adk_anthropic::Model::Custom("claude-opus-5-5".to_string()),
    );
    let Outgoing::Raw(raw, raw_headers) =
        prepare(&client, &params, std::slice::from_ref(&future_tool), None).unwrap()
    else {
        panic!("an unmodelled tool sends a raw body");
    };
    let mut typed = serde_json::to_value(&params).unwrap();
    typed.as_object_mut().unwrap().retain(|_, value| !value.is_null());
    typed["tools"] = json!([future_tool]);
    assert_eq!(raw, typed);
    assert_eq!(raw_headers, client.message_headers_for_request(&params, false).unwrap());

    params.max_tokens = 0;
    assert!(params.validate().is_err());
    let error = match prepare(&client, &params, std::slice::from_ref(&future_tool), None) {
        Ok(_) => panic!("the typed guard refuses the raw body too"),
        Err(error) => error,
    };
    assert_eq!(error.code, "model.anthropic.request_adapter");
}
