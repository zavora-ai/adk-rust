#![cfg(feature = "openai")]

//! Every Responses item type decodes, an item the client does not project replays exactly as
//! it arrived, policy stops are final, and the settled incomplete states end a turn.

use adk_core::{
    AdkError, Content, ErrorCategory, FinishReason, Llm, LlmRequest, LlmResponse, OpaqueItem, Part,
};
use adk_model::{
    openai::{OpenAIResponsesClient, OpenAIResponsesConfig},
    retry::RetryConfig,
};
use futures::TryStreamExt;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

/// One item of each of the 35 types a Responses history can hold.
const ITEMS: &str = include_str!("fixtures/openai/responses-35-items.json");

/// Item types the client projects onto its own parts; the fixture's `shell_call_output` (in
/// the documented nested `outcome` shape) and its `mcp_call` (with a typed error object) do not
/// read into the SDK's types, so they are kept opaque with every other type.
const PROJECTED: &[&str] = &[
    "file_search_call",
    "web_search_call",
    "computer_call",
    "function_call",
    "image_generation_call",
    "code_interpreter_call",
    "shell_call",
    "apply_patch_call",
    "apply_patch_call_output",
    "mcp_list_tools",
    "mcp_approval_request",
    "custom_tool_call",
    "reasoning",
];

const SECRET: &str = "PRIVATE_POLICY_SENTINEL";

fn items() -> Vec<Value> {
    serde_json::from_str(ITEMS).expect("the fixture is a JSON array")
}

/// The fixture items the client carries opaque, in fixture order.
fn opaque_items() -> Vec<Value> {
    items()
        .into_iter()
        .filter(|item| {
            let kind = item["type"].as_str().unwrap();
            !(PROJECTED.contains(&kind) || (kind == "message" && item["role"] == "assistant"))
        })
        .collect()
}

fn response(output: Value) -> Value {
    json!({"id": "resp_items", "status": "completed", "output": output,
        "usage": {"input_tokens": 5, "output_tokens": 3, "total_tokens": 8}})
}

fn client(server: &MockServer, retry: RetryConfig) -> OpenAIResponsesClient {
    OpenAIResponsesClient::new(
        OpenAIResponsesConfig::new("fixture-key", "fixture-model").with_base_url(server.uri()),
    )
    .unwrap()
    .with_retry_config(retry)
}

async fn generate_with(
    reply: ResponseTemplate,
    request: LlmRequest,
    streaming: bool,
) -> (Result<Vec<LlmResponse>, AdkError>, Value) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(reply)
        .expect(1)
        .mount(&server)
        .await;
    // A streamed request's HTTP failure surfaces before the stream does.
    let result =
        match client(&server, RetryConfig::default()).generate_content(request, streaming).await {
            Ok(responses) => responses.try_collect::<Vec<_>>().await,
            Err(error) => Err(error),
        };
    let sent = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    (result, sent)
}

async fn generate(body: String, streaming: bool) -> Result<Vec<LlmResponse>, AdkError> {
    let reply = ResponseTemplate::new(200)
        .set_body_raw(body, if streaming { "text/event-stream" } else { "application/json" });
    let request = LlmRequest::new("fixture-model", vec![Content::new("user").with_text("fixture")]);
    generate_with(reply, request, streaming).await.0
}

async fn events(events: &[Value]) -> Result<Vec<LlmResponse>, AdkError> {
    generate(events.iter().map(|event| format!("data: {event}\n\n")).collect(), true).await
}

async fn unary(value: &Value) -> Result<Vec<LlmResponse>, AdkError> {
    generate(value.to_string(), false).await
}

/// Each item as a `response.output_item.done` event, then the terminal response.
fn done_events(output: &[Value], terminal_output: Value) -> Vec<Value> {
    let mut events = output
        .iter()
        .enumerate()
        .map(|(index, item)| {
            json!({"type": "response.output_item.done", "sequence_number": index,
                "output_index": index, "item": item})
        })
        .collect::<Vec<_>>();
    events.push(json!({"type": "response.completed", "response": response(terminal_output)}));
    events
}

fn parts(responses: &[LlmResponse]) -> Vec<Part> {
    responses
        .iter()
        .filter_map(|response| response.content.as_ref())
        .flat_map(|content| content.parts.clone())
        .collect()
}

/// Asserts `expected` occurs in `found` in order.
fn assert_in_order(found: &[Value], expected: &[Value]) {
    let mut found = found.iter();
    for item in expected {
        assert!(found.any(|candidate| candidate == item), "missing or out of order: {item}");
    }
}

fn opaque_payloads(parts: &[Part]) -> Vec<Value> {
    parts
        .iter()
        .filter_map(OpaqueItem::from_part)
        .map(|item| {
            assert_eq!(item.provider, "openai");
            assert_eq!(item.payload["type"].as_str(), Some(item.item_type.as_str()));
            item.payload
        })
        .collect()
}

#[tokio::test]
async fn every_item_type_decodes_and_unknown_items_stay_opaque() {
    let items = items();
    assert_eq!(items.len(), 35);
    let expected = opaque_items();
    assert_eq!(expected.len(), 21);
    for responses in [
        unary(&response(json!(items))).await,
        events(&done_events(&items, json!(items))).await,
        // A terminal response without output is recovered from the done items, opaque ones too.
        events(&done_events(&items, json!([]))).await,
    ] {
        let responses = responses.expect("every item type decodes");
        assert_eq!(responses.last().unwrap().finish_reason, Some(FinishReason::Stop));
        let parts = parts(&responses);
        assert_in_order(&opaque_payloads(&parts), &expected);
        assert!(parts.contains(&Part::Text { text: "Done.".into() }));
        assert!(parts.iter().any(|part| matches!(
            part,
            Part::FunctionCall { name, id, .. }
                if name == "lookup" && id.as_deref() == Some("call_fc_1")
        )));
        // The MCP call kept opaque for its typed error is still a hosted tool use.
        let usage = responses.last().unwrap().usage_metadata.as_ref().unwrap();
        assert!(
            usage.builtin_tool_uses.iter().any(|tool| tool.kind == "mcp" && tool.count == 1),
            "{:?}",
            usage.builtin_tool_uses
        );
    }
}

#[tokio::test]
async fn opaque_items_replay_verbatim_from_the_model_turn() {
    let first = unary(&response(json!(items()))).await.unwrap();
    let model_turn = first.last().unwrap().content.clone().unwrap();
    let request = LlmRequest::new(
        "fixture-model",
        vec![
            Content::new("user").with_text("fixture"),
            model_turn,
            Content::new("user").with_text("next"),
        ],
    );
    let reply = ResponseTemplate::new(200).set_body_json(response(json!([])));
    let (result, sent) = generate_with(reply, request, false).await;
    result.unwrap();
    let input = sent["input"].as_array().unwrap();
    // A user or developer message the model returned is never replayed as the model's input.
    let (foreign, replayable): (Vec<_>, Vec<_>) =
        opaque_items().into_iter().partition(|item| item["type"] == "message");
    assert_eq!(foreign.len(), 2);
    assert!(foreign.iter().all(|item| !input.contains(item)));
    assert_in_order(input, &replayable);
    assert!(
        input.iter().any(|item| item["type"] == "function_call" && item["call_id"] == "call_fc_1")
    );
}

#[tokio::test]
async fn a_polled_background_response_keeps_unknown_items() {
    let server = MockServer::start().await;
    let item = json!({"type": "multi_agent_call", "id": "ma_1", "agents": [{"name": "critic"}]});
    let mut body = response(json!([item]));
    body["background"] = json!(true);
    Mock::given(method("GET"))
        .and(path("/responses/resp_items"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let polled =
        client(&server, RetryConfig::disabled()).poll_response("resp_items").await.unwrap();
    assert_eq!(
        polled.content.unwrap().parts,
        vec![OpaqueItem::new("openai", "multi_agent_call", item).to_part()]
    );
}

#[tokio::test]
async fn a_named_provider_owns_the_items_it_decodes() {
    let server = MockServer::start().await;
    let item = json!({"type": "compaction", "id": "cmp_1", "encrypted_content": "gAAAAB"});
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response(json!([item]))))
        .mount(&server)
        .await;
    let responses = client(&server, RetryConfig::disabled())
        .with_provider_name("muse")
        .generate_content(
            LlmRequest::new("fixture-model", vec![Content::new("user").with_text("fixture")]),
            false,
        )
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        responses.last().unwrap().content.as_ref().unwrap().parts,
        vec![OpaqueItem::new("muse", "compaction", item).to_part()]
    );
}

fn assert_policy_stop(error: &AdkError, policy: &str) {
    assert_eq!(
        (
            error.code,
            error.category,
            error.is_retryable(),
            error.details.metadata.get(AdkError::POLICY_METADATA_KEY).and_then(Value::as_str),
            error.details.metadata.get("provider_error_code").and_then(Value::as_str),
        ),
        (AdkError::POLICY_STOP_CODE, ErrorCategory::Forbidden, false, Some(policy), Some(policy)),
        "{error:?}"
    );
    assert!(!format!("{error} {error:?}").contains(SECRET));
}

#[tokio::test]
async fn policy_stops_are_final_on_every_path() {
    let misalignment = json!({"message": SECRET, "type": "invalid_request_error", "param": null,
        "code": "misalignment_policy_violation",
        "misalignment": {"detailed_explanation": SECRET, "error_type": "unsafe_action",
            "review_target": "resp_items", "steer": {"message": SECRET}}});
    let cyber = json!({"message": SECRET, "type": "invalid_request_error", "param": null,
        "code": "cyber_policy"});
    for (failure, policy) in
        [(misalignment, "misalignment_policy_violation"), (cyber, "cyber_policy")]
    {
        // HTTP 403 is answered once: the client's default retries never resend a stopped request.
        for streaming in [false, true] {
            let reply = ResponseTemplate::new(403).set_body_json(json!({"error": failure}));
            let request =
                LlmRequest::new("fixture-model", vec![Content::new("user").with_text("fixture")]);
            let error = generate_with(reply, request, streaming).await.0.unwrap_err();
            assert_policy_stop(&error, policy);
            assert_eq!(error.details.upstream_status_code, Some(403));
        }
        // Mid-stream, as an `error` event or a failed response, and in a failed unary body.
        let mut failed = response(json!([]));
        failed["status"] = json!("failed");
        failed["error"] = failure.clone();
        for error in [
            events(&[json!({"type": "error", "error": failure})]).await.unwrap_err(),
            events(&[json!({"type": "response.failed", "response": failed})]).await.unwrap_err(),
            unary(&failed).await.unwrap_err(),
        ] {
            assert_policy_stop(&error, policy);
        }
    }
}

#[tokio::test]
async fn settled_incomplete_states_end_the_turn() {
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup",
        "arguments": "{}", "status": "completed"});
    for (reason, finish) in [
        ("steered", FinishReason::Steered),
        ("reasoning_deadline_exceeded", FinishReason::DeadlineExceeded),
        ("max_messages", FinishReason::Other),
    ] {
        let mut value = response(json!([call]));
        value["status"] = json!("incomplete");
        value["incomplete_details"] = json!({"reason": reason});
        for responses in [
            unary(&value).await,
            events(&[json!({"type": "response.incomplete", "response": value})]).await,
        ] {
            let responses = responses.unwrap();
            let last = responses.last().unwrap();
            assert_eq!(last.finish_reason, Some(finish), "{reason}");
            // A call the model finished before the stop stands.
            assert!(parts(&responses).iter().any(|part| matches!(part,
                Part::FunctionCall { id, .. } if id.as_deref() == Some("call_1"))));
        }
        // A call the stop left unfinished is still refused.
        let mut unfinished = value.clone();
        unfinished["output"][0]["status"] = json!("in_progress");
        let error = unary(&unfinished).await.unwrap_err();
        assert_eq!(error.code, "model.openai_responses.invalid_terminal");
    }
}

#[tokio::test]
async fn a_computer_call_refused_before_any_screenshot_is_sent_as_text() {
    let call = json!({"type": "computer_call", "id": "cu_1", "call_id": "call_cu",
        "status": "completed", "actions": [{"type": "screenshot"}], "pending_safety_checks": []});
    let mut refusal = Part::FunctionResponse {
        function_response: adk_core::FunctionResponseData::new(
            "computer",
            json!({"error": "denied by policy"}),
        ),
        id: Some("call_cu".to_string()),
        annotations: None,
    };
    refusal.set_tool_result_status(adk_core::ToolResultStatus::Refused, None);
    let request = LlmRequest::new(
        "fixture-model",
        vec![
            Content::new("user").with_text("Open the settings."),
            Content {
                role: "model".to_string(),
                parts: vec![OpaqueItem::new("openai", "computer_call", call).to_part()],
            },
            Content { role: "function".to_string(), parts: vec![refusal] },
        ],
    );
    let reply = ResponseTemplate::new(200).set_body_json(response(json!([])));
    let (result, sent) = generate_with(reply, request, false).await;
    result.unwrap();
    assert_eq!(
        sent["input"],
        json!([
            {"type": "message", "role": "user", "content": "Open the settings."},
            {"type": "message", "role": "user", "content": [{"type": "input_text",
                "text": "The computer action call_cu was not run: denied by policy"}]},
        ])
    );
}
