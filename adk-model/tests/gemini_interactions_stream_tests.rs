//! The Interactions transport reads Google's documented example streams whole: text and a
//! thought signature, a function call whose name arrives on `step.start` and whose arguments
//! arrive as `arguments_delta`, and a `model_output` step that starts with its first text.
//! Each body is the documented stream verbatim; a `...` line the page uses to elide deltas is
//! left out.

#![cfg(feature = "gemini-interactions")]

use adk_core::{Content, FinishReason, Llm, LlmRequest, LlmResponse, Part};
use adk_model::GeminiModel;
use adk_model::retry::RetryConfig;
use futures::StreamExt;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Every response a streamed turn yields against `body`; any error fails the test.
async fn stream(model_id: &str, body: &'static str) -> Vec<LlmResponse> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let model =
        GeminiModel::new_with_base_url("test-key", model_id, format!("{}/v1beta/", server.uri()))
            .unwrap()
            .with_retry_config(RetryConfig::disabled())
            .use_interactions_api(true)
            .unwrap();
    let request = LlmRequest::new(model_id, vec![Content::new("user").with_text("Hello")]);
    model
        .generate_content(request, true)
        .await
        .unwrap()
        .map(|item| item.unwrap_or_else(|error| panic!("the stream failed: {error}")))
        .collect()
        .await
}

/// The parts of every response, in order.
fn parts(responses: &[LlmResponse]) -> Vec<Part> {
    responses
        .iter()
        .filter_map(|response| response.content.as_ref())
        .flat_map(|content| content.parts.clone())
        .collect()
}

fn thought_signature(signature: &str) -> Part {
    Part::Thinking { thinking: String::new(), signature: Some(signature.to_string()) }
}

fn text(text: &str) -> Part {
    Part::Text { text: text.to_string() }
}

/// The "Count from 1 to 25" stream of <https://aistudio.google.com/docs/streaming>.
const COUNT_STREAM: &str = r#"event: interaction.created
data: {"interaction":{"id":"v1_...","status":"in_progress","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.created"}

event: interaction.status_update
data: {"interaction_id":"v1_...","status":"in_progress","event_type":"interaction.status_update"}

event: step.start
data: {"index":0,"step":{"type":"thought"},"event_type":"step.start"}

event: step.delta
data: {"index":0,"delta":{"signature":"...","type":"thought_signature"},"event_type":"step.delta"}

event: step.stop
data: {"index":0,"event_type":"step.stop"}

event: step.start
data: {"index":1,"step":{"type":"model_output"},"event_type":"step.start"}

event: step.delta
data: {"index":1,"delta":{"text":"1, 2, 3, 4, 5, 6, ","type":"text"},"event_type":"step.delta"}

event: step.delta
data: {"index":1,"delta":{"text":"7, 8, 9, 10, 11, 12, 13,","type":"text"},"event_type":"step.delta"}

event: step.stop
data: {"index":1,"event_type":"step.stop"}

event: interaction.completed
data: {"interaction":{"id":"v1_...","status":"completed","usage":{"total_tokens":346,"total_input_tokens":11,"input_tokens_by_modality":[{"modality":"text","tokens":11}],"total_cached_tokens":0,"total_output_tokens":90,"total_tool_use_tokens":0,"total_thought_tokens":245},"created":"2026-05-12T18:44:51Z","updated":"2026-05-12T18:44:51Z","service_tier":"standard","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.completed"}

event: done
data: [DONE]

"#;

/// The text arrives in `text` deltas and the thought's signature in a `thought_signature`
/// delta; the completed event carries no steps but ends the turn with its usage.
#[tokio::test]
async fn documented_text_stream_reaches_the_turn() {
    let responses = stream("gemini-4-hydrogen", COUNT_STREAM).await;

    assert_eq!(
        parts(&responses),
        vec![
            thought_signature("..."),
            text("1, 2, 3, 4, 5, 6, "),
            text("7, 8, 9, 10, 11, 12, 13,"),
        ]
    );
    let last = responses.last().expect("the turn ends with a final response");
    assert_eq!(
        (last.partial, last.turn_complete, last.finish_reason),
        (false, true, Some(FinishReason::Stop))
    );
    let usage = last.usage_metadata.as_ref().expect("the completed event reports usage");
    assert_eq!(
        (usage.prompt_token_count, usage.candidates_token_count, usage.total_token_count),
        (11, 90, 346)
    );
    assert_eq!(last.interaction_id.as_deref(), Some("v1_..."));
}

/// Wave A review A-CORE-2: the receipt of a streamed turn names the interaction as its request.
/// `Interaction` does not model `service_tier`, so the tier served stays unreported.
#[tokio::test]
async fn the_receipt_keeps_the_interaction_id_as_the_request_id() {
    use adk_core::{InMemoryReceiptSink, ModelCallScope};
    use std::sync::Arc;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(COUNT_STREAM, "text/event-stream"))
        .mount(&server)
        .await;
    let model = GeminiModel::new_with_base_url(
        "test-key",
        "gemini-4-hydrogen",
        format!("{}/v1beta/", server.uri()),
    )
    .unwrap()
    .with_retry_config(RetryConfig::disabled())
    .use_interactions_api(true)
    .unwrap();
    let sink = Arc::new(InMemoryReceiptSink::new());
    let request = LlmRequest::new("gemini-4-hydrogen", vec![Content::new("user").with_text("Hi")]);
    let responses: Vec<_> = ModelCallScope::new()
        .with_receipt_sink(sink.clone())
        .generate(&model, request, true)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(responses.iter().all(Result::is_ok));
    let receipt = sink.receipts().await.pop().expect("one receipt");
    assert_eq!(
        (receipt.request_id.as_deref(), receipt.tier_served.as_deref()),
        (Some("v1_..."), None)
    );
}

/// The "Streaming with function calling" stream with Google Search of
/// <https://aistudio.google.com/docs/streaming#streaming-with-tools>.
const FUNCTION_CALL_STREAM: &str = r#"event: interaction.created
data: {"interaction":{"id":"v1_...","status":"in_progress","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.created"}

event: interaction.status_update
data: {"interaction_id":"v1_...","status":"in_progress","event_type":"interaction.status_update"}

event: step.start
data: {"index":0,"step":{"id":"mkutnkgn","signature":"","type":"google_search_call"},"event_type":"step.start"}

event: step.delta
data: {"index":0,"delta":{"signature":"...","type":"google_search_call","arguments":{"queries":["largest mountain in Europe"]}},"event_type":"step.delta"}

event: step.stop
data: {"index":0,"event_type":"step.stop"}

event: step.start
data: {"index":1,"step":{"call_id":"mkutnkgn","signature":"","type":"google_search_result"},"event_type":"step.start"}

event: step.delta
data: {"index":1,"delta":{"signature":"...","type":"google_search_result","is_error":false},"event_type":"step.delta"}

event: step.stop
data: {"index":1,"event_type":"step.stop"}

event: step.start
data: {"index":2,"step":{"type":"thought"},"event_type":"step.start"}

event: step.delta
data: {"index":2,"delta":{"signature":"...","type":"thought_signature"},"event_type":"step.delta"}

event: step.stop
data: {"index":2,"event_type":"step.stop"}

event: step.start
data: {"index":3,"step":{"id":"ktr5aysg","type":"function_call","name":"get_weather","arguments":{}},"event_type":"step.start"}

event: step.delta
data: {"index":3,"delta":{"arguments":"{\"location\":\"Mount Elbrus, Russia\"}","type":"arguments_delta"},"event_type":"step.delta"}

event: step.stop
data: {"index":3,"event_type":"step.stop"}

event: interaction.completed
data: {"interaction":{"id":"v1_...","status":"requires_action","usage":{"total_tokens":299,"total_input_tokens":138,"input_tokens_by_modality":[{"modality":"text","tokens":138}],"total_cached_tokens":0,"total_output_tokens":20,"total_tool_use_tokens":0,"total_thought_tokens":141},"created":"2026-05-12T17:24:26Z","updated":"2026-05-12T17:24:26Z","service_tier":"standard","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.completed"}

event: done
data: [DONE]

"#;

/// The call's name and id arrive on its `step.start` and its arguments as an
/// `arguments_delta`; the call reaches the agent whole and keeps the turn open.
#[tokio::test]
async fn documented_function_call_stream_reaches_the_tool_loop() {
    let responses = stream("gemini-4-hydrogen", FUNCTION_CALL_STREAM).await;

    assert_eq!(
        parts(&responses),
        vec![
            thought_signature("..."),
            Part::FunctionCall {
                name: "get_weather".to_string(),
                args: serde_json::json!({"location": "Mount Elbrus, Russia"}),
                id: Some("ktr5aysg".to_string()),
                thought_signature: None,
            },
        ]
    );
    let last = responses.last().expect("the turn ends with a final response");
    assert!(!last.partial && !last.turn_complete, "a tool-call turn stays open: {last:?}");
    let usage = last.usage_metadata.as_ref().expect("the completed event reports usage");
    assert_eq!(
        (usage.prompt_token_count, usage.candidates_token_count, usage.total_token_count),
        (138, 20, 299)
    );
}

/// The "After (New Schema)" stream of
/// <https://aistudio.google.com/docs/interactions-breaking-changes-may-2026#streaming>, whose
/// `// ` line prefixes and trailing `// NEW: ...` note are left out.
const STEP_START_CONTENT_STREAM: &str = r#"event: interaction.created
data: {"interaction": {"id": "int_xyz", "status": "in_progress", "object": "interaction", "model": "gemini-3.8-flash"}, "event_type": "interaction.created"}

event: interaction.status_update
data: {"interaction_id": "int_xyz", "status": "in_progress", "event_type": "interaction.status_update"}

event: step.start
data: {"index": 0, "step": {"type": "thought", "signature": "abc123..."}, "event_type": "step.start"}

event: step.stop
data: {"index": 0, "event_type": "step.stop"}

event: step.start
data: {"index": 1, "step": {"content": [{"text": "Once upon", "type": "text"}], "type": "model_output"}, "event_type": "step.start"}

event: step.delta
data: {"index": 1, "delta": {"text": " a time...", "type": "text"}, "event_type": "step.delta"}

event: step.stop
data: {"index": 1, "event_type": "step.stop"}

event: interaction.completed
data: {"interaction": {"id": "int_xyz", "status": "completed", "usage": {"total_input_tokens": 10, "total_output_tokens": 5, "total_tokens": 15}}, "event_type": "interaction.completed"}

"#;

/// A `model_output` step that starts with its first text and a `thought` step that starts
/// with its signature both reach the turn: the reply is not empty.
#[tokio::test]
async fn documented_step_start_content_reaches_the_turn() {
    let responses = stream("gemini-3.8-flash", STEP_START_CONTENT_STREAM).await;

    assert_eq!(
        parts(&responses),
        vec![thought_signature("abc123..."), text("Once upon"), text(" a time...")]
    );
    let last = responses.last().expect("the turn ends with a final response");
    assert_eq!(
        (last.turn_complete, last.finish_reason, last.interaction_id.as_deref()),
        (true, Some(FinishReason::Stop), Some("int_xyz"))
    );
}
