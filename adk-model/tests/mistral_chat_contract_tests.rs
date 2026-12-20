//! Mistral's native Chat Completions contract through `OpenAICompatibleConfig::mistral`:
//! request field names, reasoning chunks in replies and streams, thinking replay, and the
//! reasoning effort levels of Mistral Large 4.
//!
//! Fixtures follow https://docs.mistral.ai/inference/conversations/reasoning,
//! https://docs.mistral.ai/inference/conversations/chat-completion and the
//! `ChatCompletionRequest`, `ThinkChunk` and `CompletionChunk` schemas of
//! https://docs.mistral.ai/openapi.yaml. The live tests are ignored; run them with a key:
//!
//! ```bash
//! MISTRAL_API_KEY=... cargo test -p adk-model --features openai --test mistral_chat_contract_tests -- --ignored
//! ```

#![cfg(feature = "openai")]

use adk_core::{
    AdkError, Content, Effort, FinishReason, GenerateContentConfig, Llm, LlmRequest, LlmResponse,
    Part,
};
use adk_model::RetryConfig;
use adk_model::openai::OpenAIReasoningEffort;
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODEL: &str = "mistral-large-latest";

fn mistral(server: &MockServer) -> OpenAICompatible {
    OpenAICompatible::new(
        OpenAICompatibleConfig::mistral("test-key", MODEL).with_base_url(server.uri()),
    )
    .expect("client should build")
    .with_retry_config(RetryConfig::disabled())
}

fn question(config: Option<GenerateContentConfig>) -> LlmRequest {
    let mut request =
        LlmRequest::new(MODEL, vec![Content::new("user").with_text("What is 17 * 23?")]);
    request.config = config;
    request
}

fn event_stream(chunks: &[Value]) -> ResponseTemplate {
    let body = chunks.iter().map(|chunk| format!("data: {chunk}\n\n")).collect::<String>()
        + "data: [DONE]\n\n";
    ResponseTemplate::new(200)
        .set_body_string(body)
        .insert_header("content-type", "text/event-stream")
}

/// Answers only a request whose body is `expected`, and reports any other body it receives.
async fn expect_body(server: &MockServer, expected: Value, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(expected))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

async fn run(
    server: &MockServer,
    client: &OpenAICompatible,
    request: LlmRequest,
    stream: bool,
) -> Vec<LlmResponse> {
    let result: Result<Vec<LlmResponse>, AdkError> = async {
        let mut responses = Vec::new();
        let mut items = client.generate_content(request, stream).await?;
        while let Some(item) = items.next().await {
            responses.push(item?);
        }
        Ok(responses)
    }
    .await;
    match result {
        Ok(responses) => responses,
        Err(error) => {
            let sent = server
                .received_requests()
                .await
                .unwrap_or_default()
                .last()
                .and_then(|request| request.body_json::<Value>().ok())
                .unwrap_or(Value::Null);
            panic!("request failed: {error}\nbody sent: {sent:#}");
        }
    }
}

/// The kind and text of every thinking and text part, in the order the responses carried them.
fn transcript(responses: &[LlmResponse]) -> Vec<(&'static str, String)> {
    responses
        .iter()
        .flat_map(|response| response.content.iter().flat_map(|content| content.parts.iter()))
        .filter_map(|part| match part {
            Part::Thinking { thinking, .. } => Some(("thinking", thinking.clone())),
            Part::Text { text } => Some(("text", text.clone())),
            _ => None,
        })
        .collect()
}

fn stream_chunk(delta: Value, finish_reason: Value, usage: Value) -> Value {
    json!({
        "id": "59060ef9339a4112b2c9e57e3ee6199d",
        "object": "chat.completion.chunk",
        "created": 1_766_100_000,
        "model": "mistral-large-4-0",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
        "usage": usage
    })
}

/// A streamed reasoning reply in its three documented phases: lists holding a `thinking`
/// chunk, one list holding the closing `thinking` chunk and the first `text` chunk, then plain
/// strings. Usage arrives on the finishing chunk, as in Mistral's streaming example.
fn reasoning_stream() -> Vec<Value> {
    let thinking =
        |text: &str| json!({"type": "thinking", "thinking": [{"type": "text", "text": text}]});
    vec![
        stream_chunk(json!({"role": "assistant", "content": ""}), Value::Null, Value::Null),
        stream_chunk(json!({"content": [thinking("17 * 20 is 340")]}), Value::Null, Value::Null),
        stream_chunk(
            json!({"content": [thinking(" and 17 * 3 is 51.")]}),
            Value::Null,
            Value::Null,
        ),
        stream_chunk(
            json!({"content": [
                {"type": "thinking", "thinking": [{"type": "text", "text": " 340 + 51 = 391."}], "closed": true},
                {"type": "text", "text": "17 * 23"}
            ]}),
            Value::Null,
            Value::Null,
        ),
        stream_chunk(json!({"content": " = 391."}), Value::Null, Value::Null),
        stream_chunk(
            json!({"content": ""}),
            json!("stop"),
            json!({"prompt_tokens": 12, "completion_tokens": 40, "total_tokens": 52}),
        ),
    ]
}

#[tokio::test]
async fn mistral_stream_keeps_thinking_and_the_first_answer_fragment_in_order() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": "What is 17 * 23?"}],
            "max_tokens": 512,
            "random_seed": 7,
            "stream": true
        }),
        event_stream(&reasoning_stream()),
    )
    .await;
    let config =
        GenerateContentConfig { max_output_tokens: Some(512), seed: Some(7), ..Default::default() };

    let responses = run(&server, &mistral(&server), question(Some(config)), true).await;

    assert_eq!(
        transcript(&responses),
        vec![
            ("thinking", "17 * 20 is 340".to_string()),
            ("thinking", " and 17 * 3 is 51.".to_string()),
            ("thinking", " 340 + 51 = 391.".to_string()),
            ("text", "17 * 23".to_string()),
            ("text", " = 391.".to_string()),
        ]
    );
    let last = responses.last().expect("a final response");
    assert_eq!(
        (last.partial, last.turn_complete, last.finish_reason),
        (false, true, Some(FinishReason::Stop))
    );
    assert_eq!(last.usage_metadata.as_ref().map(|usage| usage.total_token_count), Some(52));
}

#[tokio::test]
async fn other_providers_keep_openai_field_names_and_stream_options() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": "What is 17 * 23?"}],
            "max_completion_tokens": 512,
            "seed": 7,
            "stream": true,
            "stream_options": {"include_usage": true}
        }),
        event_stream(&[stream_chunk(
            json!({"content": "391"}),
            json!("stop"),
            json!({"prompt_tokens": 12, "completion_tokens": 1, "total_tokens": 13}),
        )]),
    )
    .await;
    let client = OpenAICompatible::new(
        OpenAICompatibleConfig::new("test-key", MODEL)
            .with_provider_name("openai")
            .with_base_url(server.uri()),
    )
    .expect("client should build")
    .with_retry_config(RetryConfig::disabled());
    let config =
        GenerateContentConfig { max_output_tokens: Some(512), seed: Some(7), ..Default::default() };

    let responses = run(&server, &client, question(Some(config)), true).await;

    assert_eq!(transcript(&responses), vec![("text", "391".to_string())]);
}

#[tokio::test]
async fn mistral_reply_with_thinking_chunks_keeps_its_answer() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": "What is 17 * 23?"}],
            "max_tokens": 512
        }),
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "0d93cd053f4c4b3ca627ccd07cf2f18c",
            "created": 1_773_842_038,
            "model": "mistral-large-4-0",
            "object": "chat.completion",
            "usage": {"prompt_tokens": 25, "total_tokens": 212, "completion_tokens": 187},
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {
                    "role": "assistant",
                    "tool_calls": null,
                    "content": [
                        {
                            "type": "thinking",
                            "thinking": [{"type": "text", "text": "340 + 51 = 391."}],
                            "signature": "sig-1"
                        },
                        {"type": "text", "text": "17 * 23 = 391."}
                    ]
                }
            }]
        })),
    )
    .await;
    let config = GenerateContentConfig { max_output_tokens: Some(512), ..Default::default() };

    let responses = run(&server, &mistral(&server), question(Some(config)), false).await;

    let [response] = &responses[..] else { panic!("expected one response: {responses:?}") };
    assert_eq!(
        response.content.as_ref().map(|content| content.parts.clone()),
        Some(vec![
            Part::Thinking {
                thinking: "340 + 51 = 391.".to_string(),
                signature: Some("sig-1".to_string()),
            },
            Part::Text { text: "17 * 23 = 391.".to_string() },
        ])
    );
    assert_eq!(response.usage_metadata.as_ref().map(|usage| usage.total_token_count), Some(212));
}

fn reasoning_history() -> Vec<Content> {
    vec![
        Content::new("user").with_text("What is 17 * 23?"),
        Content {
            role: "model".to_string(),
            parts: vec![
                Part::Thinking {
                    thinking: "340 + 51 = 391.".to_string(),
                    signature: Some("sig-1".to_string()),
                },
                Part::Text { text: "17 * 23 = 391.".to_string() },
            ],
        },
        Content::new("user").with_text("Now multiply that by 3."),
    ]
}

fn final_answer() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "1a2b",
        "object": "chat.completion",
        "created": 1_773_842_100,
        "model": "mistral-large-4-0",
        "usage": {"prompt_tokens": 221, "completion_tokens": 143, "total_tokens": 364},
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": "391 * 3 = 1173."}
        }]
    }))
}

#[tokio::test]
async fn mistral_replays_thinking_as_chunks_of_the_assistant_message() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [
                {"role": "user", "content": "What is 17 * 23?"},
                {"role": "assistant", "content": [
                    {
                        "type": "thinking",
                        "thinking": [{"type": "text", "text": "340 + 51 = 391."}],
                        "signature": "sig-1"
                    },
                    {"type": "text", "text": "17 * 23 = 391."}
                ]},
                {"role": "user", "content": "Now multiply that by 3."}
            ]
        }),
        final_answer(),
    )
    .await;

    let responses =
        run(&server, &mistral(&server), LlmRequest::new(MODEL, reasoning_history()), false).await;

    assert_eq!(transcript(&responses), vec![("text", "391 * 3 = 1173.".to_string())]);
}

#[tokio::test]
async fn mistral_replays_thinking_ahead_of_tool_calls() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [
                {"role": "user", "content": "Look this up"},
                {
                    "role": "assistant",
                    "content": [{
                        "type": "thinking",
                        "thinking": [{"type": "text", "text": "I should call the tool."}]
                    }],
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "lookup", "arguments": "{\"query\":\"value\"}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_1", "content": "{\"result\":\"value\"}"}
            ]
        }),
        final_answer(),
    )
    .await;
    let mut assistant = Content::new("model").with_thinking("I should call the tool.");
    assistant.parts.push(Part::FunctionCall {
        name: "lookup".to_string(),
        args: json!({"query": "value"}),
        id: Some("call_1".to_string()),
        thought_signature: None,
    });
    let tool = Content {
        role: "tool".to_string(),
        parts: vec![Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "lookup",
                json!({"result": "value"}),
            ),
            id: Some("call_1".to_string()),
            annotations: None,
        }],
    };
    let request = LlmRequest::new(
        MODEL,
        vec![Content::new("user").with_text("Look this up"), assistant, tool],
    );

    run(&server, &mistral(&server), request, false).await;
}

#[tokio::test]
async fn mistral_replay_turned_off_sends_the_answer_text_only() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [
                {"role": "user", "content": "What is 17 * 23?"},
                {"role": "assistant", "content": "17 * 23 = 391."},
                {"role": "user", "content": "Now multiply that by 3."}
            ]
        }),
        final_answer(),
    )
    .await;
    let client = mistral(&server).with_reasoning_replay(false);

    run(&server, &client, LlmRequest::new(MODEL, reasoning_history()), false).await;
}

#[tokio::test]
async fn mistral_large_4_takes_the_request_effort() {
    let server = MockServer::start().await;
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": "What is 17 * 23?"}],
            "reasoning_effort": "medium"
        }),
        final_answer(),
    )
    .await;
    let config = GenerateContentConfig { effort: Some(Effort::Medium), ..Default::default() };

    run(&server, &mistral(&server), question(Some(config)), false).await;
}

/// Spec 3.8 §7.14 item 6: `ServiceTier::Priority` and a cache key reach the wire as
/// `service_tier` and `prompt_cache_key`, and the tier Mistral reports serving in
/// `usage.service_tier` is the response's echo, priced on the Mistral rate card at 1.75×.
#[tokio::test]
async fn mistral_priority_tier_is_sent_echoed_and_priced() {
    use adk_core::{CachePolicy, ProviderEcho, RequestOptions, ServiceTier};

    let server = MockServer::start().await;
    let usage = json!({
        "prompt_tokens": 1_000_000, "completion_tokens": 0, "total_tokens": 1_000_000,
        "service_tier": "priority"
    });
    expect_body(
        &server,
        json!({
            "model": MODEL,
            "messages": [{"role": "user", "content": "What is 17 * 23?"}],
            "service_tier": "priority",
            "prompt_cache_key": "tenant-42"
        }),
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "c1", "object": "chat.completion", "created": 0, "model": MODEL,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "391"},
                "finish_reason": "stop"
            }],
            "usage": usage
        })),
    )
    .await;
    let mut config = GenerateContentConfig::default();
    RequestOptions::default()
        .with_service_tier(ServiceTier::Priority)
        .with_cache(CachePolicy::new().with_key("tenant-42"))
        .apply(&mut config);

    let responses = run(&server, &mistral(&server), question(Some(config)), false).await;
    let response = responses.last().expect("a response");
    let echo = ProviderEcho::of_response(response.provider_metadata.as_ref()).expect("an echo");
    assert_eq!(echo.service_tier.as_deref(), Some("priority"));
    // 1M input tokens of Large 4 at $0.70, times 1.75 at Priority.
    let cost = response.usage_metadata.as_ref().and_then(|usage| usage.cost).expect("priced");
    assert!((cost - 1.225).abs() < 1e-9, "{cost}");
}

#[tokio::test]
async fn mistral_large_4_refuses_effort_outside_its_row_under_refuse_before_sending() {
    use adk_core::{EffortPolicy, RequestOptions};

    let server = MockServer::start().await;
    for effort in [
        OpenAIReasoningEffort::None,
        OpenAIReasoningEffort::Minimal,
        OpenAIReasoningEffort::XHigh,
        OpenAIReasoningEffort::Max,
    ] {
        let client = OpenAICompatible::new_with_reasoning_effort(
            OpenAICompatibleConfig::mistral("test-key", MODEL).with_base_url(server.uri()),
            Some(effort),
        )
        .expect("client should build");

        let mut config = GenerateContentConfig::default();
        RequestOptions::default().with_effort_policy(EffortPolicy::Refuse).apply(&mut config);
        let Err(error) = client.generate_content(question(Some(config)), false).await else {
            panic!("{effort:?} should be refused");
        };

        assert_eq!(error.code, "model.mistral.effort_unsupported", "{effort:?}");
    }
    assert!(server.received_requests().await.unwrap_or_default().is_empty());
}

/// Mistral shuts Codestral 25.08 down on 2026-12-31; both of its IDs are refused, streamed or
/// not, with the catalog's replacement and no request sent.
#[tokio::test]
async fn mistral_refuses_codestral_before_sending() {
    let server = MockServer::start().await;
    for stream in [false, true] {
        for model in ["codestral-2508", "codestral-latest"] {
            let client = OpenAICompatible::new(
                OpenAICompatibleConfig::mistral("test-key", model).with_base_url(server.uri()),
            )
            .expect("client should build")
            .with_retry_config(RetryConfig::disabled());
            let request = LlmRequest::new(model, vec![Content::new("user").with_text("hi")]);

            let Err(error) = client.generate_content(request, stream).await else {
                panic!("{model} should be refused");
            };

            assert_eq!(
                (error.code, error.message),
                (
                    "model.catalog.retired_model",
                    format!(
                        "model '{model}' is retired for provider 'mistral'; use 'mistral-small-latest' instead"
                    ),
                ),
                "stream: {stream}"
            );
        }
    }
    assert!(server.received_requests().await.unwrap_or_default().is_empty());
}

fn live_client() -> OpenAICompatible {
    let api_key = std::env::var("MISTRAL_API_KEY")
        .expect("MISTRAL_API_KEY must be set for live Mistral tests");
    OpenAICompatible::new(OpenAICompatibleConfig::mistral(api_key, MODEL))
        .expect("client should build")
}

async fn live_run(
    client: &OpenAICompatible,
    request: LlmRequest,
    stream: bool,
) -> Vec<LlmResponse> {
    client
        .generate_content(request, stream)
        .await
        .expect("Mistral should accept the request")
        .map(|item| item.expect("Mistral should answer"))
        .collect()
        .await
}

fn answer_text(responses: &[LlmResponse]) -> String {
    transcript(responses)
        .into_iter()
        .filter_map(|(kind, text)| (kind == "text").then_some(text))
        .collect()
}

#[tokio::test]
#[ignore = "calls the Mistral API; needs MISTRAL_API_KEY"]
async fn live_mistral_large_answers_streamed_and_not_streamed() {
    let client = live_client();
    for stream in [false, true] {
        let mut request = LlmRequest::new(
            MODEL,
            vec![Content::new("user").with_text("What is 17 * 23? Answer with the number only.")],
        );
        request.config = Some(GenerateContentConfig {
            max_output_tokens: Some(4096),
            seed: Some(7),
            effort: Some(Effort::Low),
            ..Default::default()
        });

        let responses = live_run(&client, request, stream).await;

        let text = answer_text(&responses);
        assert!(text.contains("391"), "stream={stream}: {text:?}");
        assert!(
            responses.iter().any(|response| response.usage_metadata.is_some()),
            "stream={stream}: no usage reported"
        );
    }
}

#[tokio::test]
#[ignore = "calls the Mistral API; needs MISTRAL_API_KEY"]
async fn live_mistral_large_takes_its_thinking_back() {
    let client = live_client();
    let mut contents = vec![Content::new("user").with_text("What is 17 * 23?")];
    let first = live_run(&client, LlmRequest::new(MODEL, contents.clone()), false).await;
    let reply = first.into_iter().find_map(|response| response.content).expect("a reply");
    assert!(
        reply.parts.iter().any(|part| matches!(part, Part::Thinking { .. })),
        "Mistral Large 4 always reasons: {reply:?}"
    );
    contents.push(Content { role: "model".to_string(), parts: reply.parts });
    contents.push(
        Content::new("user").with_text("Now multiply that by 3. Answer with the number only."),
    );

    let second = live_run(&client, LlmRequest::new(MODEL, contents), false).await;

    let text = answer_text(&second);
    assert!(text.contains("1173"), "{text:?}");
}

#[tokio::test]
#[ignore = "calls the Mistral API; needs MISTRAL_API_KEY"]
async fn live_mistral_5_nano_answers() {
    let api_key = std::env::var("MISTRAL_API_KEY")
        .expect("MISTRAL_API_KEY must be set for live Mistral tests");
    let client = OpenAICompatible::new(OpenAICompatibleConfig::mistral(api_key, "mistral-5-nano"))
        .expect("client should build");
    let request = LlmRequest::new(
        "mistral-5-nano",
        vec![Content::new("user").with_text("What is 17 * 23? Answer with the number only.")],
    );
    let text = answer_text(&live_run(&client, request, false).await);
    assert!(text.contains("391"), "{text:?}");
}

#[tokio::test]
#[ignore = "calls the Mistral API; needs MISTRAL_API_KEY"]
async fn live_mistral_large_calls_a_tool() {
    let client = live_client();
    let mut request = LlmRequest::new(
        MODEL,
        vec![Content::new("user").with_text("What is the weather in Paris? Use the tool.")],
    );
    request.tools.insert(
        "get_weather".to_string(),
        json!({
            "name": "get_weather",
            "description": "Current weather for a city.",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}},
                           "required": ["city"]}
        }),
    );
    let responses = live_run(&client, request, false).await;
    let called = responses.iter().flat_map(|response| response.content.iter()).any(|content| {
        content
            .parts
            .iter()
            .any(|part| matches!(part, Part::FunctionCall { name, .. } if name == "get_weather"))
    });
    assert!(called, "{responses:?}");
}
