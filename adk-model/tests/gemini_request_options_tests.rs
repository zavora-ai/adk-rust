//! Spec 3.8 §7.2 on Gemini: `RequestOptions` reach the `generateContent` wire. Effort becomes
//! `thinkingLevel` under the model's capability row, and `ToolChoice` becomes the
//! function-calling mode.
#![cfg(feature = "gemini")]

use adk_core::{
    Content, EffortLevel, EffortPolicy, GenerateContentConfig, Llm, LlmRequest, RequestOptions,
    ToolChoice,
};
use adk_model::GeminiModel;
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "Hi"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4}
        })))
        .mount(&server)
        .await;
    server
}

fn model(server: &MockServer, name: &str) -> GeminiModel {
    GeminiModel::new_with_base_url("test-key", name, format!("{}/v1beta/", server.uri())).unwrap()
}

/// A request for `model` with one declared function, `lookup`, and the given options.
fn request(model: &str, options: RequestOptions) -> LlmRequest {
    let mut request = LlmRequest::new(model, vec![Content::new("user").with_text("Say hi.")]);
    request.tools.insert(
        "lookup".to_string(),
        json!({
            "name": "lookup",
            "description": "Look a word up.",
            "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
        }),
    );
    let mut config = GenerateContentConfig::default();
    options.apply(&mut config);
    request.config = Some(config);
    request
}

/// The body sent for `request`, or the error returned before anything was sent.
async fn send(
    model: &GeminiModel,
    request: LlmRequest,
    server: &MockServer,
) -> Result<Value, &'static str> {
    let mut stream = model.generate_content(request, false).await.map_err(|error| error.code)?;
    while stream.next().await.is_some() {}
    let requests = server.received_requests().await.unwrap();
    Ok(serde_json::from_slice(&requests.last().unwrap().body).unwrap())
}

#[tokio::test]
async fn request_effort_is_clamped_to_the_row_or_refused() {
    let server = server().await;
    let carbon = model(&server, "gemini-4-carbon");

    let options = RequestOptions::default().with_effort(EffortLevel::Max);
    let body = send(&carbon, request("gemini-4-carbon", options), &server).await.unwrap();
    assert_eq!(body["generationConfig"]["thinkingConfig"], json!({"thinkingLevel": "high"}));

    let options = RequestOptions::default()
        .with_effort(EffortLevel::Max)
        .with_effort_policy(EffortPolicy::Refuse);
    let refused = send(&carbon, request("gemini-4-carbon", options), &server).await;
    assert_eq!(refused, Err("model.gemini.effort_unsupported"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn request_effort_wins_over_the_config_effort() {
    let server = server().await;
    let hydrogen = model(&server, "gemini-4-hydrogen");
    let mut request =
        request("gemini-4-hydrogen", RequestOptions::default().with_effort(EffortLevel::XHigh));
    request.config.as_mut().unwrap().effort = Some(adk_core::Effort::Low);

    let body = send(&hydrogen, request, &server).await.unwrap();
    assert_eq!(body["generationConfig"]["thinkingConfig"], json!({"thinkingLevel": "xhigh"}));
}

#[tokio::test]
async fn tool_choice_becomes_the_function_calling_mode() {
    let server = server().await;
    let hydrogen = model(&server, "gemini-4-hydrogen");
    let mut sent = Vec::new();
    for choice in [ToolChoice::Required, ToolChoice::None, ToolChoice::Only(Vec::new())] {
        let options = RequestOptions::default().with_tool_choice(choice);
        let body = send(&hydrogen, request("gemini-4-hydrogen", options), &server).await.unwrap();
        sent.push(body["toolConfig"]["function_calling_config"].clone());
    }
    assert_eq!(sent, [json!({"mode": "ANY"}), json!({"mode": "NONE"}), json!({"mode": "NONE"})]);
}

/// `ANY` with `allowed_function_names` forces a call on every turn, so a named list is
/// refused before sending rather than trapping the agent in tool calls.
#[tokio::test]
async fn only_with_names_is_refused_instead_of_forcing_a_call_every_turn() {
    let server = server().await;
    let hydrogen = model(&server, "gemini-4-hydrogen");
    for names in [vec!["lookup".to_string()], vec!["google_search".to_string()]] {
        let options = RequestOptions::default().with_tool_choice(ToolChoice::Only(names));
        let refused = send(&hydrogen, request("gemini-4-hydrogen", options), &server).await;
        assert_eq!(refused, Err("model.gemini.tool_choice_unsupported"));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// generateContent sends no tier, so a flex or priority request is refused before it is held
/// and priced at a tier it would not be served at.
#[tokio::test]
async fn generate_content_refuses_a_tier_it_cannot_send() {
    use adk_core::ServiceTier;

    let server = server().await;
    let hydrogen = model(&server, "gemini-4-hydrogen");
    for tier in [ServiceTier::Flex, ServiceTier::Priority] {
        let options = RequestOptions::default().with_service_tier(tier);
        let refused = send(&hydrogen, request("gemini-4-hydrogen", options), &server).await;
        assert_eq!(refused, Err("model.gemini.service_tier_unsupported"), "{tier:?}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    for tier in [ServiceTier::Auto, ServiceTier::Standard] {
        let options = RequestOptions::default().with_service_tier(tier);
        let body = send(&hydrogen, request("gemini-4-hydrogen", options), &server).await.unwrap();
        assert!(body.get("serviceTier").is_none() && body.get("service_tier").is_none());
    }
}
