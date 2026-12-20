//! Muse Responses mode: `MuseClient` drives `/responses` through the shared Open Responses
//! engine, streamed or not, attributed and priced as `muse`, and refuses settings the Meta
//! Responses API rejects before sending anything.
#![cfg(feature = "muse-responses")]

use adk_core::{Content, ErrorCategory, GenerateContentConfig, Llm, LlmRequest, LlmResponse, Part};
use adk_model::muse::{MuseApi, MuseClient, MuseConfig};
use adk_model::pricing::PricingCatalog;
use futures::TryStreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn completed(output: Value) -> Value {
    json!({
        "type": "response.completed", "sequence_number": 20,
        "response": {
            "id": "resp_muse", "object": "response", "created_at": 0,
            "model": "muse-spark-1.3", "status": "completed", "output": output,
            "usage": {
                "input_tokens": 100, "input_tokens_details": {"cached_tokens": 40},
                "output_tokens": 20, "output_tokens_details": {"reasoning_tokens": 8},
                "total_tokens": 120
            }
        }
    })
}

fn delta(value: &str, sequence: u32) -> Value {
    json!({
        "type": "response.output_text.delta", "sequence_number": sequence, "item_id": "msg_1",
        "output_index": 1, "content_index": 0, "delta": value, "logprobs": []
    })
}

/// A Meta-shaped stream: keepalives, a reasoning summary, text deltas, one function call.
fn meta_stream() -> Vec<Value> {
    vec![
        json!({"type": "response.created", "sequence_number": 0,
            "response": {"id": "resp_muse", "object": "response", "created_at": 0,
                "model": "muse-spark-1.3", "status": "in_progress", "output": []}}),
        json!({"type": "keepalive", "sequence_number": 1}),
        json!({"type": "response.reasoning_summary_text.delta", "sequence_number": 2,
            "item_id": "rs_1", "output_index": 0, "summary_index": 0, "delta": "Plan"}),
        delta("Hel", 3),
        json!({"type": "keepalive", "sequence_number": 4}),
        delta("lo", 5),
        json!({"type": "response.output_item.added", "sequence_number": 6, "output_index": 2,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1",
                "name": "lookup", "arguments": "", "status": "in_progress"}}),
        json!({"type": "response.function_call_arguments.delta", "sequence_number": 7,
            "output_index": 2, "item_id": "fc_1", "delta": "{\"q\":\"barn\"}"}),
        completed(json!([
            {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "Plan"}]},
            {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": "Hello", "annotations": []}]},
            {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup",
                "arguments": "{\"q\":\"barn\"}", "status": "completed"}
        ])),
    ]
}

async fn server_streaming(events: &[Value]) -> MockServer {
    let server = MockServer::start().await;
    let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
    Mock::given(method("POST"))
        .and(path("/responses"))
        .and(header("authorization", "Bearer muse-key"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> MuseClient {
    MuseClient::new(
        MuseConfig::spark_1_3("muse-key").with_base_url(server.uri()).with_api(MuseApi::Responses),
    )
    .unwrap()
}

fn request(config: GenerateContentConfig) -> LlmRequest {
    let mut request =
        LlmRequest::new("muse-spark-1.3", vec![Content::new("user").with_text("find the barn")]);
    request.config = Some(config);
    request
}

fn muse_options(options: Value) -> GenerateContentConfig {
    let mut config = GenerateContentConfig::default();
    config.extensions.insert("muse".to_string(), options);
    config
}

async fn collect(
    client: &MuseClient,
    request: LlmRequest,
    stream: bool,
) -> adk_core::Result<Vec<LlmResponse>> {
    client.generate_content(request, stream).await?.try_collect().await
}

async fn sent_body(server: &MockServer) -> Value {
    let requests = server.received_requests().await.unwrap();
    serde_json::from_slice(&requests[0].body).unwrap()
}

#[tokio::test]
async fn a_streamed_turn_yields_partials_and_a_final_call_priced_as_muse() {
    let server = server_streaming(&meta_stream()).await;
    let client = client(&server);
    let options = json!({ "previous_response_id": "resp_prev", "store": true });
    let mut config = muse_options(options);
    config.max_output_tokens = Some(200);
    let responses = collect(&client, request(config), true).await.unwrap();

    let partial_text: String = responses
        .iter()
        .filter(|response| response.partial)
        .flat_map(|response| response.content.iter().flat_map(|content| &content.parts))
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(partial_text, "Hello");

    let last = responses.last().unwrap();
    assert!(last.turn_complete && !last.partial);
    assert!(last.content.as_ref().unwrap().parts.contains(&Part::FunctionCall {
        id: Some("call_1".to_string()),
        name: "lookup".to_string(),
        args: json!({ "q": "barn" }),
        thought_signature: None,
    }));
    assert_eq!(last.provider.as_deref(), Some("muse"));
    let usage = last.usage_metadata.as_ref().unwrap();
    let expected = PricingCatalog::standard().cost_usd(Some("muse"), "muse-spark-1.3", usage);
    assert!(expected.is_some());
    assert_eq!(usage.cost, expected);

    let body = sent_body(&server).await;
    assert_eq!(body["model"], "muse-spark-1.3");
    assert_eq!(body["stream"], true);
    assert_eq!(body["previous_response_id"], "resp_prev");
    assert_eq!(body["store"], true);
    // Spark reasoning counts toward the cap, so small caps are raised.
    assert_eq!(body["max_output_tokens"], 1024);
}

#[tokio::test]
async fn a_non_streamed_turn_returns_the_same_answer() {
    let server = MockServer::start().await;
    let response = completed(json!([
        {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "Hello", "annotations": []}]}
    ]))["response"]
        .clone();
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(&server)
        .await;
    let responses =
        collect(&client(&server), request(GenerateContentConfig::default()), false).await.unwrap();
    let last = responses.last().unwrap();
    assert_eq!(last.content.as_ref().unwrap().parts, vec![Part::Text { text: "Hello".into() }]);
    assert_eq!(last.provider.as_deref(), Some("muse"));
    assert!(last.usage_metadata.as_ref().unwrap().cost.is_some());
    assert_eq!(sent_body(&server).await["stream"], false);
}

#[tokio::test]
async fn a_server_shutting_down_error_event_is_retryable_and_names_muse() {
    let server = server_streaming(&[
        delta("Hel", 1),
        json!({"type": "error", "sequence_number": 2,
            "error": {"code": "server_shutting_down", "message": "retry the request"}}),
    ])
    .await;
    let error = collect(&client(&server), request(GenerateContentConfig::default()), true)
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::Unavailable);
    assert!(error.is_retryable());
    assert_eq!(error.details.provider.as_deref(), Some("muse"));
}

#[tokio::test]
async fn a_failed_or_unfinished_stream_fails_as_muse() {
    let failed = server_streaming(&[json!({"type": "response.failed", "sequence_number": 1,
        "response": {"error": {"code": "server_error", "message": "boom"}}})])
    .await;
    let error = collect(&client(&failed), request(GenerateContentConfig::default()), true)
        .await
        .unwrap_err();
    assert_eq!(error.details.provider.as_deref(), Some("muse"));

    let unfinished = server_streaming(&[delta("Hel", 1)]).await;
    let error = collect(&client(&unfinished), request(GenerateContentConfig::default()), true)
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::Unavailable);
    assert_eq!(error.details.provider.as_deref(), Some("muse"));
}

#[tokio::test]
async fn settings_meta_rejects_fail_before_anything_is_sent() {
    let server = server_streaming(&meta_stream()).await;
    let client = client(&server);
    let top_logprobs = GenerateContentConfig { top_logprobs: Some(3), ..Default::default() };
    let stop =
        GenerateContentConfig { stop_sequences: vec!["END".to_string()], ..Default::default() };
    let cases = [
        (muse_options(json!({ "background": true })), true),
        (muse_options(json!({ "reasoning": { "effort": "none" } })), false),
        (
            muse_options(json!({
                "previous_response_id": "resp_prev",
                "include": ["reasoning.encrypted_content"]
            })),
            false,
        ),
        (top_logprobs, true),
        (stop, false),
        (muse_options(json!({ "tool_choice": "required" })), true),
        (muse_options(json!({ "tool_choice": { "type": "function", "name": "lookup" } })), false),
    ];
    for (config, stream) in cases {
        let error = collect(&client, request(config.clone()), stream).await.unwrap_err();
        assert_eq!(error.code, "model.unsupported_config", "{config:?}");
        assert_eq!(error.details.provider.as_deref(), Some("muse"));
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    // Background without streaming is a valid request.
    let background = muse_options(json!({ "background": true }));
    let _ = collect(&client, request(background), false).await;
    assert_eq!(sent_body(&server).await["background"], true);
}

#[tokio::test]
async fn an_openai_namespace_is_not_sent_to_meta() {
    let server = server_streaming(&meta_stream()).await;
    let mut config = GenerateContentConfig::default();
    config.extensions.insert(
        "openai".to_string(),
        json!({ "built_in_tools": [{ "type": "web_search" }], "service_tier": "priority" }),
    );
    collect(&client(&server), request(config), true).await.unwrap();
    let body = sent_body(&server).await;
    assert!(body.get("tools").is_none(), "{body}");
    assert!(body.get("service_tier").is_none(), "{body}");
}

#[tokio::test]
async fn text_format_is_strict_only_when_every_property_is_required() {
    let schema = |required: Value| {
        json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "card": {"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]}
            },
            "required": required
        })
    };
    // Every object is closed and `required` is sent as given; an optional `card` turns strict off.
    let sent = |required: Value| {
        json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "card": {
                    "type": "object",
                    "properties": {"x": {"type": "string"}},
                    "required": ["x"],
                    "additionalProperties": false
                }
            },
            "required": required,
            "additionalProperties": false
        })
    };
    for (required, strict) in [(json!(["title", "card"]), true), (json!(["title"]), false)] {
        let server = server_streaming(&meta_stream()).await;
        let config = GenerateContentConfig {
            response_schema: Some(schema(required.clone())),
            ..Default::default()
        };
        collect(&client(&server), request(config), true).await.unwrap();
        assert_eq!(
            sent_body(&server).await["text"]["format"],
            json!({
                "type": "json_schema",
                "name": "muse_spark_1_3",
                "strict": strict,
                "schema": sent(required)
            })
        );
    }
}

#[test]
fn chat_completions_stays_the_default() {
    let client = MuseClient::new(MuseConfig::spark_1_3("muse-key")).unwrap();
    assert_eq!(client.api(), MuseApi::ChatCompletions);
}

/// The `reasoning.effort` of every request `server` received, in order.
async fn sent_efforts(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            body["reasoning"]["effort"].clone()
        })
        .collect()
}

/// Spec 3.8 §7.13 item 1 (MU-5): `max` reaches the Responses wire per request, from
/// `extensions["muse"]` or from `RequestOptions::effort`, while another request on the same
/// client keeps its own level.
#[tokio::test]
async fn max_effort_reaches_the_responses_wire_per_request() {
    use adk_core::{EffortLevel, RequestOptions};

    // Meta echoes the level in the response; `max` is not a level the OpenAI SDK knows.
    let mut events = meta_stream();
    if let Some(completed) = events.last_mut() {
        completed["response"]["reasoning"] = json!({"effort": "max"});
    }
    let server = server_streaming(&events).await;
    let client = client(&server);
    collect(&client, request(muse_options(json!({"reasoning": {"effort": "max"}}))), true)
        .await
        .unwrap();
    let mut config = GenerateContentConfig::default();
    RequestOptions::default().with_effort(EffortLevel::Max).apply(&mut config);
    collect(&client, request(config), true).await.unwrap();
    collect(&client, request(muse_options(json!({"reasoning": {"effort": "xhigh"}}))), true)
        .await
        .unwrap();
    collect(&client, request(GenerateContentConfig::default()), true).await.unwrap();

    assert_eq!(
        sent_efforts(&server).await,
        vec![json!("max"), json!("max"), json!("xhigh"), Value::Null]
    );
}

/// Spark 1.2 takes `minimal` to `xhigh`: `max` runs as `xhigh` under the default policy and is
/// refused before sending under `EffortPolicy::Refuse`.
#[tokio::test]
async fn max_effort_follows_the_capability_row() {
    use adk_core::{EffortLevel, EffortPolicy, RequestOptions};

    let server = server_streaming(&meta_stream()).await;
    let client = MuseClient::new(
        MuseConfig::new("muse-key", "muse-spark-1.2")
            .with_base_url(server.uri())
            .with_api(MuseApi::Responses),
    )
    .unwrap();
    collect(&client, request(muse_options(json!({"reasoning": {"effort": "max"}}))), true)
        .await
        .unwrap();
    assert_eq!(sent_efforts(&server).await, vec![json!("xhigh")]);

    let mut config = GenerateContentConfig::default();
    RequestOptions::default()
        .with_effort(EffortLevel::Max)
        .with_effort_policy(EffortPolicy::Refuse)
        .apply(&mut config);
    let error = collect(&client, request(config), true).await.unwrap_err();
    assert_eq!(error.code, "model.muse.effort_unsupported");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// Spec 3.8 §7.13 item 3: Responses mode forwards the cache, tool and safety fields from
/// `extensions["muse"]`, and the neutral `RequestOptions` fill what the extension leaves unset.
#[tokio::test]
async fn request_options_and_muse_keys_reach_the_responses_wire() {
    use adk_core::{CachePolicy, CacheTtl, EndUser, RequestOptions};

    let server = server_streaming(&meta_stream()).await;
    let client = client(&server);
    let mut config = muse_options(json!({
        "prompt_cache_key": "ideate",
        "max_tool_calls": 3,
        "parallel_tool_calls": false,
    }));
    RequestOptions::default()
        .with_cache(CachePolicy::new().with_key("tenant-7").with_ttl(CacheTtl::Long))
        .with_end_user(EndUser::opaque("user-42"))
        .apply(&mut config);
    collect(&client, request(config), true).await.unwrap();

    let body = sent_body(&server).await;
    let fields = [
        "prompt_cache_key",
        "prompt_cache_retention",
        "max_tool_calls",
        "parallel_tool_calls",
        "safety_identifier",
    ]
    .map(|key| body[key].clone());
    assert_eq!(fields, [json!("ideate"), json!("24h"), json!(3), json!(false), json!("user-42")]);
    // The engine's OpenAI mapping of the neutral options does not reach Meta.
    assert_eq!(body.get("prompt_cache_options"), None);
}

/// Meta's `safety_identifier` takes at most 64 characters, so a longer end user is refused
/// before sending; `EndUser::hashed` always fits.
#[tokio::test]
async fn a_long_end_user_is_refused_before_sending() {
    use adk_core::{EndUser, RequestOptions};

    let server = server_streaming(&meta_stream()).await;
    let client = client(&server);
    let mut config = GenerateContentConfig::default();
    RequestOptions::default().with_end_user(EndUser::opaque("u".repeat(65))).apply(&mut config);
    let error = collect(&client, request(config), true).await.unwrap_err();
    assert_eq!(error.code, "model.muse.invalid_safety_identifier");
    assert!(server.received_requests().await.unwrap().is_empty());

    let mut config = GenerateContentConfig::default();
    RequestOptions::default()
        .with_end_user(EndUser::hashed(b"application salt", "user-42"))
        .apply(&mut config);
    collect(&client, request(config), true).await.unwrap();
    assert_eq!(sent_body(&server).await["safety_identifier"].as_str().map(str::len), Some(64));
}

#[tokio::test]
async fn built_in_tool_calls_are_metered_per_tool() {
    let server = MockServer::start().await;
    let response = completed(json!([
        {"type": "web_search_call", "id": "ws_1", "status": "completed",
            "action": {"type": "search", "query": "barn prices"}},
        {"type": "web_search_call", "id": "ws_2", "status": "completed",
            "action": {"type": "search", "query": "barn paint"}},
        {"type": "code_interpreter_call", "id": "ci_1", "status": "completed",
            "container_id": "cntr_1", "code": "print(6 * 7)", "outputs": null},
        {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "Red.", "annotations": []}]}
    ]))["response"]
        .clone();
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(&server)
        .await;
    let mut searching = request(GenerateContentConfig::default());
    for (name, tool) in [
        ("web_search", json!({ "type": "web_search" })),
        (
            "code_interpreter",
            json!({ "type": "code_interpreter", "container": { "type": "auto" } }),
        ),
    ] {
        searching
            .tools
            .insert(name.to_string(), json!({ "name": name, "x-adk-openai-tool": tool }));
    }
    let responses = collect(&client(&server), searching, false).await.unwrap();
    let usage = responses.last().unwrap().usage_metadata.clone().unwrap();
    assert_eq!(
        usage.builtin_tool_uses,
        [
            adk_core::BuiltinToolUse::new("code_execution", 1),
            adk_core::BuiltinToolUse::new("web_search", 2),
        ]
    );
    let catalog = PricingCatalog::standard();
    let tokens = adk_core::UsageMetadata { builtin_tool_uses: Vec::new(), ..usage.clone() };
    let tokens = catalog.cost_usd(Some("muse"), "muse-spark-1.3", &tokens).unwrap();
    // Two searches at $2.50 per 1,000; code interpreter is free during Meta's pilot.
    let cost = usage.cost.unwrap();
    assert!((cost - tokens - 0.005).abs() < 1e-12, "{cost} vs {tokens}");
    let sent = sent_body(&server).await;
    let types: Vec<&str> = sent["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["type"].as_str())
        .collect();
    assert_eq!(types, ["web_search", "code_interpreter"]);
}
