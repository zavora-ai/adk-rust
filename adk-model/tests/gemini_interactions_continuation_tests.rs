//! A request that continues a stored interaction carries every turn the server does not hold,
//! and falls back to the full transcript when the conversation is not the one it holds.

#![cfg(feature = "gemini-interactions")]

use adk_core::{Content, FunctionResponseData, InlineDataPart, Llm, LlmRequest, LlmResponse, Part};
use adk_model::GeminiModel;
use adk_model::gemini::InteractionOptions;
use adk_model::retry::RetryConfig;
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODEL: &str = "gemini-3.8-flash";

fn model(server: &MockServer) -> GeminiModel {
    GeminiModel::new_with_base_url("test-key", MODEL, format!("{}/v1beta/", server.uri()))
        .unwrap()
        .with_retry_config(RetryConfig::disabled())
        .use_interactions_api(true)
        .unwrap()
}

/// A completed interaction `id` that says `text`, in the form `stream` asks for.
fn answer(id: &str, text: &str, stream: bool) -> ResponseTemplate {
    let step = json!({ "type": "model_output", "content": [{ "type": "text", "text": text }] });
    if !stream {
        return ResponseTemplate::new(200)
            .set_body_json(json!({ "id": id, "status": "completed", "steps": [step] }));
    }
    let body: String = [
        json!({ "event_type": "step.start", "index": 0, "step": step }),
        json!({
            "event_type": "interaction.completed",
            "interaction": { "id": id, "status": "completed" },
        }),
    ]
    .iter()
    .map(|event| format!("event: {}\ndata: {event}\n\n", event["event_type"].as_str().unwrap()))
    .collect();
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

async fn send(model: &GeminiModel, request: LlmRequest, stream: bool) -> Vec<LlmResponse> {
    model.generate_content(request, stream).await.unwrap().map(|item| item.unwrap()).collect().await
}

fn continuing(id: &str, contents: Vec<Content>) -> LlmRequest {
    let mut request = LlmRequest::new(MODEL, contents);
    request.previous_response_id = Some(id.to_string());
    request
}

fn user(text: &str) -> Content {
    Content::new("user").with_text(text)
}

fn says(text: &str) -> Content {
    Content::new("model").with_text(text)
}

fn calls(id: &str) -> Content {
    Content {
        role: "model".into(),
        parts: vec![Part::FunctionCall {
            name: "photo".into(),
            args: json!({}),
            id: Some(id.into()),
            thought_signature: None,
        }],
    }
}

fn answers(id: &str, response: FunctionResponseData) -> Content {
    Content {
        role: "function".into(),
        parts: vec![Part::FunctionResponse {
            function_response: response,
            id: Some(id.into()),
            annotations: None,
        }],
    }
}

fn input_step(kind: &str, text: &str) -> Value {
    json!({ "type": kind, "content": [{ "type": "text", "text": text }] })
}

async fn bodies(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.unwrap();
    requests.iter().map(|request| request.body_json().unwrap()).collect()
}

/// Sends a first turn, then a second one that continues it with `history`; returns the second
/// request body.
async fn second_request(stream: bool, history: Vec<Content>) -> Value {
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(answer("v1_a", "Hello.", stream)).mount(&server).await;
    let model = model(&server);
    let first = send(&model, LlmRequest::new(MODEL, vec![user("Hi")]), stream).await;
    let id = first.last().unwrap().interaction_id.clone().expect("the turn's interaction ID");
    send(&model, continuing(&id, history), stream).await;
    bodies(&server).await.pop().unwrap()
}

/// A steering message or a second user turn after the tool result is sent with it, in order;
/// a tool's image travels as a content block of its result.
#[tokio::test]
async fn every_turn_after_the_last_model_turn_is_sent() {
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(answer("v1_b", "Done.", false)).mount(&server).await;
    let mut photo = FunctionResponseData::new("photo", json!({ "ok": true }));
    photo.inline_data.push(InlineDataPart {
        mime_type: "image/png".into(),
        data: vec![1, 2, 3],
        uri: None,
        annotations: None,
    });
    let history =
        vec![user("Take a photo"), calls("call-1"), answers("call-1", photo), user("In colour.")];
    send(&model(&server), continuing("v1_a", history), false).await;

    let sent = bodies(&server).await.pop().unwrap();
    assert_eq!(sent["previous_interaction_id"], "v1_a");
    assert_eq!(
        sent["input"],
        json!([
            {
                "type": "function_result", "call_id": "call-1", "name": "photo",
                "result": [
                    { "type": "text", "text": "{\"ok\":true}" },
                    { "type": "image", "data": "AQID", "mime_type": "image/png" },
                ],
            },
            input_step("user_input", "In colour."),
        ])
    );
}

/// The conversation the interaction holds is continued with the new turn only.
#[tokio::test]
async fn an_unchanged_conversation_is_continued() {
    for stream in [false, true] {
        let sent = second_request(stream, vec![user("Hi"), says("Hello."), user("Bye")]).await;
        assert_eq!(sent["previous_interaction_id"], "v1_a", "stream: {stream}");
        assert_eq!(sent["input"], json!([{ "type": "text", "text": "Bye" }]), "stream: {stream}");
    }
}

/// The server holds the turn as the model wrote it, so a turn a guardrail rewrote, or one
/// another model added since, reaches the model only in a full transcript.
#[tokio::test]
async fn a_conversation_the_server_does_not_hold_is_sent_whole() {
    for stream in [false, true] {
        let rewritten = vec![user("Hi"), says("[REDACTED]"), user("Bye")];
        let sent = second_request(stream, rewritten).await;
        assert_eq!(sent.get("previous_interaction_id"), None, "stream: {stream}");
        assert_eq!(
            sent["input"],
            json!([
                input_step("user_input", "Hi"),
                input_step("model_output", "[REDACTED]"),
                input_step("user_input", "Bye"),
            ]),
            "stream: {stream}"
        );

        let another = vec![user("Hi"), says("Hello."), user("Who?"), says("Me."), user("Bye")];
        let sent = second_request(stream, another).await;
        assert_eq!(sent.get("previous_interaction_id"), None, "stream: {stream}");
        assert_eq!(sent["input"].as_array().map(Vec::len), Some(5), "stream: {stream}");
    }
}

/// An interaction past its retention is answered with 404: the transcript is sent once more
/// without it, streamed or not.
#[tokio::test]
async fn an_expired_interaction_is_replaced_by_the_transcript() {
    for stream in [false, true] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({ "previous_interaction_id": "v1_gone" })))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "error": { "code": 404, "message": "not found", "status": "NOT_FOUND" },
            })))
            .expect(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(answer("v1_new", "Hello.", stream))
            .expect(1)
            .mount(&server)
            .await;
        let history = vec![
            user("Photo?"),
            calls("call-1"),
            answers("call-1", FunctionResponseData::new("photo", json!({ "ok": true }))),
        ];
        let responses = send(&model(&server), continuing("v1_gone", history), stream).await;
        assert_eq!(responses.last().unwrap().interaction_id.as_deref(), Some("v1_new"));
        let sent = bodies(&server).await.pop().unwrap();
        let kinds: Vec<&str> = sent["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["user_input", "function_call", "function_result"], "stream: {stream}");
    }
}

/// With `stateful` or `store` off every request carries the transcript.
#[tokio::test]
async fn a_stateless_transport_never_continues() {
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(answer("v1_b", "Bye.", false)).mount(&server).await;
    let model = model(&server)
        .interaction_options(InteractionOptions { stateful: false, ..Default::default() });
    let history = vec![user("Hi"), says("Hello."), user("Bye")];
    send(&model, continuing("v1_a", history), false).await;
    let sent = bodies(&server).await.pop().unwrap();
    assert_eq!(sent.get("previous_interaction_id"), None);
    assert_eq!(sent["input"].as_array().map(Vec::len), Some(3));
}
