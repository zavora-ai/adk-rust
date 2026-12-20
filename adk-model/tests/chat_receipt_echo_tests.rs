//! Chat Completions receipts (wave A review A-CORE-2): the response `id` of each recorded
//! answer becomes the receipt's request id, and OpenAI's own `service_tier` the tier served.
//! A compatible server's tier name is not on the rate cards, so it is not echoed; Muse and
//! Groq serve one tier.

#![cfg(any(feature = "openai", feature = "muse", feature = "groq"))]

use std::sync::Arc;

use adk_core::{Content, InMemoryReceiptSink, Llm, LlmRequest, ModelCallScope, Receipt};
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn answering(route: &str, response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path(route)).respond_with(response).mount(&server).await;
    server
}

#[cfg(feature = "openai")]
fn event_stream(chunks: &[Value]) -> ResponseTemplate {
    let mut body: String = chunks.iter().map(|chunk| format!("data: {chunk}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// The one receipt a metered call to `model` stores.
async fn receipt(model: &dyn Llm, request_model: &str, stream: bool) -> Receipt {
    let sink = Arc::new(InMemoryReceiptSink::new());
    let request = LlmRequest::new(request_model, vec![Content::new("user").with_text("Hello")]);
    let responses: Vec<_> = ModelCallScope::new()
        .with_receipt_sink(sink.clone())
        .generate(model, request, stream)
        .await
        .unwrap()
        .collect()
        .await;
    assert!(responses.iter().all(Result::is_ok), "{responses:?}");
    sink.receipts().await.pop().expect("one receipt")
}

fn ids(receipt: &Receipt) -> (Option<&str>, Option<&str>) {
    (receipt.request_id.as_deref(), receipt.tier_served.as_deref())
}

/// A Chat Completions answer in the shape the API returns, with `id` and `service_tier`.
fn chat_completion(id: &str, model: &str, tier: Option<&str>) -> Value {
    let mut body = json!({
        "id": id,
        "object": "chat.completion",
        "created": 1_765_700_000,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "Hello.", "refusal": null},
            "logprobs": null,
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 9, "completion_tokens": 2, "total_tokens": 11},
        "system_fingerprint": "fp_06737a9306"
    });
    if let Some(tier) = tier {
        body["service_tier"] = json!(tier);
    }
    body
}

#[cfg(feature = "openai")]
mod openai_chat {
    use super::*;
    use adk_model::openai::{OpenAIClient, OpenAIConfig};
    use adk_model::retry::RetryConfig;
    use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

    const MODEL: &str = "gpt-5.6-luna";

    fn client(server: &MockServer) -> OpenAIClient {
        OpenAIClient::new(OpenAIConfig {
            api_key: "test-key".to_string(),
            model: MODEL.to_string(),
            base_url: Some(server.uri()),
            organization_id: None,
            project_id: None,
            reasoning_effort: None,
        })
        .unwrap()
        .with_retry_config(RetryConfig::disabled())
    }

    #[tokio::test]
    async fn an_openai_answer_echoes_its_id_and_served_tier() {
        let body =
            chat_completion("chatcmpl-B9MHDbslfkBeAs8l4bebGdFOJ6PeG", MODEL, Some("priority"));
        let server =
            answering("/chat/completions", ResponseTemplate::new(200).set_body_json(body)).await;
        assert_eq!(
            ids(&receipt(&client(&server), MODEL, false).await),
            (Some("chatcmpl-B9MHDbslfkBeAs8l4bebGdFOJ6PeG"), Some("priority"))
        );
    }

    #[tokio::test]
    async fn an_openai_stream_echoes_its_id_and_served_tier() {
        let chunk = |delta: Value, finish: Value| {
            json!({
                "id": "chatcmpl-stream-1", "object": "chat.completion.chunk",
                "created": 1_765_700_000, "model": MODEL, "service_tier": "default",
                "choices": [{"index": 0, "delta": delta, "logprobs": null, "finish_reason": finish}]
            })
        };
        let usage = json!({
            "id": "chatcmpl-stream-1", "object": "chat.completion.chunk",
            "created": 1_765_700_000, "model": MODEL, "service_tier": "default", "choices": [],
            "usage": {"prompt_tokens": 9, "completion_tokens": 2, "total_tokens": 11}
        });
        let server = answering(
            "/chat/completions",
            event_stream(&[
                chunk(json!({"role": "assistant", "content": "Hel"}), Value::Null),
                chunk(json!({"content": "lo."}), json!("stop")),
                usage,
            ]),
        )
        .await;
        assert_eq!(
            ids(&receipt(&client(&server), MODEL, true).await),
            (Some("chatcmpl-stream-1"), Some("default"))
        );
    }

    /// A compatible server's own tier name is not on the rate cards, so it is not echoed and
    /// the call stays priced at the standard rate.
    #[tokio::test]
    async fn a_compatible_server_echoes_its_id_but_not_its_tier_name() {
        let model = "meta-llama/Llama-3.3-70B-Instruct-Turbo";
        let body = chat_completion("o4F3tXy-2j9zxv-9a1f", model, Some("on_demand"));
        let server =
            answering("/chat/completions", ResponseTemplate::new(200).set_body_json(body)).await;
        let client = OpenAICompatible::new(
            OpenAICompatibleConfig::together("test-key", model).with_base_url(server.uri()),
        )
        .unwrap();
        assert_eq!(ids(&receipt(&client, model, false).await), (Some("o4F3tXy-2j9zxv-9a1f"), None));
    }
}

#[cfg(feature = "muse")]
#[tokio::test]
async fn a_muse_chat_answer_echoes_its_id() {
    use adk_model::muse::{MuseClient, MuseConfig};

    let body = chat_completion("chatcmpl-muse-7f2e", "muse-spark-1.3", None);
    let server =
        answering("/chat/completions", ResponseTemplate::new(200).set_body_json(body)).await;
    let client = MuseClient::new(MuseConfig::spark_1_3("test-key").with_base_url(server.uri()))
        .unwrap()
        .with_retry_config(adk_model::retry::RetryConfig::disabled());
    assert_eq!(
        ids(&receipt(&client, "muse-spark-1.3", false).await),
        (Some("chatcmpl-muse-7f2e"), None)
    );
}

#[cfg(feature = "groq")]
#[tokio::test]
async fn a_groq_answer_echoes_its_id() {
    use adk_model::groq::{GroqClient, GroqConfig};

    let model = "llama-3.3-70b-versatile";
    let body = chat_completion("chatcmpl-f51b2cd2-bef7-417e-964e-a08f0b513c22", model, None);
    let server =
        answering("/chat/completions", ResponseTemplate::new(200).set_body_json(body)).await;
    let client = GroqClient::new(GroqConfig::new("test-key", model).with_base_url(server.uri()))
        .unwrap()
        .with_retry_config(adk_model::retry::RetryConfig::disabled());
    assert_eq!(
        ids(&receipt(&client, model, false).await),
        (Some("chatcmpl-f51b2cd2-bef7-417e-964e-a08f0b513c22"), None)
    );
}
