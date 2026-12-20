//! A client that reads no `RequestOptions` says so at `debug`: each control the request set,
//! and the per-request model override, which a provider client ignores (spec 3.8 §7.2; wave A
//! review A-CORE-3 and A-CORE-12).
#![cfg(any(feature = "openai", feature = "groq", feature = "ollama"))]

use std::sync::{Arc, Mutex};

use adk_core::{Content, EffortLevel, Llm, LlmRequest, RequestOptions, ServiceTier};
use futures::StreamExt;
use serde_json::json;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The fields of every event, one string per event.
#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<String>>>);

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{}={value:?} ", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push_str(&format!("{}={value} ", field.name()));
    }
}

impl<S: Subscriber> Layer<S> for Recorded {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

fn chat_completion() -> serde_json::Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion", "created": 1_765_700_000,
        "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hi."},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    })
}

/// The events one call with an effort, a tier and a model override left.
async fn events(model: &dyn Llm) -> Vec<String> {
    let logs = Recorded::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let mut request = LlmRequest::new("m", vec![Content::new("user").with_text("Hello")]);
    RequestOptions::new()
        .with_effort(EffortLevel::High)
        .with_service_tier(ServiceTier::Priority)
        .with_model("gpt-6.3-astra")
        .apply_to_request(&mut request);
    let responses: Vec<_> = model.generate_content(request, false).await.unwrap().collect().await;
    assert!(responses.iter().all(Result::is_ok), "{responses:?}");
    logs.0.lock().unwrap().clone()
}

fn assert_logged(events: &[String], provider: &str) {
    assert!(
        events.iter().any(|event| event.contains(&format!("provider={provider} "))
            && event.contains(r#"options=["effort", "service_tier"]"#)),
        "the unsent options are logged: {events:#?}"
    );
    assert!(
        events.iter().any(|event| event.contains(&format!("provider={provider} "))
            && event.contains("request.model_override=gpt-6.3-astra")),
        "the ignored model override is logged: {events:#?}"
    );
}

async fn answering(body: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    server
}

#[cfg(feature = "openai")]
#[tokio::test]
async fn a_compatible_client_logs_the_request_options_it_does_not_send() {
    use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

    let server = answering(chat_completion()).await;
    let client = OpenAICompatible::new(
        OpenAICompatibleConfig::together("key", "m").with_base_url(server.uri()),
    )
    .unwrap();
    assert_logged(&events(&client).await, "together");
}

#[cfg(feature = "groq")]
#[tokio::test]
async fn groq_logs_the_request_options_it_does_not_send() {
    use adk_model::groq::{GroqClient, GroqConfig};

    let server = answering(chat_completion()).await;
    let client = GroqClient::new(GroqConfig::new("key", "m").with_base_url(server.uri()))
        .unwrap()
        .with_retry_config(adk_model::retry::RetryConfig::disabled());
    assert_logged(&events(&client).await, "groq");
}

#[cfg(feature = "ollama")]
#[tokio::test]
async fn ollama_logs_the_request_options_it_does_not_send() {
    use adk_model::ollama::{OllamaConfig, OllamaModel};

    let server = answering(json!({
        "model": "m", "created_at": "2026-12-14T10:00:00Z",
        "message": {"role": "assistant", "content": "Hi."},
        "done": true, "done_reason": "stop",
        "prompt_eval_count": 3, "eval_count": 1
    }))
    .await;
    let client = OllamaModel::new(OllamaConfig::with_host(server.uri(), "m")).unwrap();
    assert_logged(&events(&client).await, "ollama");
}

/// Options left unset log nothing.
#[cfg(feature = "groq")]
#[tokio::test]
async fn a_request_without_options_logs_no_unsent_options() {
    use adk_model::groq::{GroqClient, GroqConfig};

    let server = answering(chat_completion()).await;
    let client = GroqClient::new(GroqConfig::new("key", "m").with_base_url(server.uri()))
        .unwrap()
        .with_retry_config(adk_model::retry::RetryConfig::disabled());
    let logs = Recorded::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let request = LlmRequest::new("m", vec![Content::new("user").with_text("Hello")]);
    let _: Vec<_> = client.generate_content(request, false).await.unwrap().collect().await;
    let events = logs.0.lock().unwrap().clone();
    assert!(
        !events.iter().any(|event| event.contains("options=") || event.contains("model_override")),
        "{events:#?}"
    );
}
