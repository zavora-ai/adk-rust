//! Real inference on a small local model: replies, streaming, token limits, GGUF loading, and
//! tool calls through an `LlmAgent` on a `Runner`.
//!
//! Every test downloads `Qwen/Qwen3-0.6B-GGUF` (`Qwen3-0.6B-Q8_0.gguf`, about 640 MB) to the
//! Hugging Face cache on first use and runs on the CPU. Run them with:
//!
//! ```bash
//! cargo nextest run -p adk-mistralrs --features mcp --test inference_tests --run-ignored all --no-capture
//! ```
//!
//! Prompts to the 0.6B model are direct: they name the tool to call.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    Content, Event, FinishReason, GenerateContentConfig, Llm, LlmRequest, LlmResponse, Part,
    SessionId, UserId,
};
use adk_mistralrs::{
    Device, DeviceConfig, LayerDeviceRange, MistralRsConfig, MistralRsError, MistralRsModel,
    ModelSource,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use adk_tool::FunctionTool;
use futures::StreamExt;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;

const REPO: &str = "Qwen/Qwen3-0.6B-GGUF";
const FILE: &str = "Qwen3-0.6B-Q8_0.gguf";

fn config(source: ModelSource) -> MistralRsConfig {
    MistralRsConfig::builder()
        .model_source(source)
        .device(DeviceConfig::new(Device::Cpu))
        .enable_thinking(false)
        .build()
}

async fn model() -> MistralRsModel {
    MistralRsModel::new(config(ModelSource::huggingface_gguf(REPO, FILE)))
        .await
        .expect("the GGUF model loads from the Hugging Face Hub")
}

fn user(text: &str) -> LlmRequest {
    LlmRequest::new("local", vec![Content::new("user").with_text(text)])
}

fn text_of(response: &LlmResponse) -> String {
    response.content.iter().flat_map(|content| &content.parts).filter_map(Part::text).collect()
}

#[tokio::test]
#[ignore = "downloads Qwen/Qwen3-0.6B-GGUF (640 MB)"]
async fn a_plain_reply_completes_the_turn() {
    let model = model().await;
    let responses: Vec<LlmResponse> = model
        .generate_content(user("What is the capital of France? Answer in one word."), false)
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;

    assert_eq!(responses.len(), 1);
    let reply = &responses[0];
    println!(
        "reply: {:?} finish={:?} usage={:?}",
        text_of(reply),
        reply.finish_reason,
        reply.usage_metadata
    );
    assert!(text_of(reply).contains("Paris"));
    assert_eq!(reply.finish_reason, Some(FinishReason::Stop));
    assert!(reply.turn_complete && !reply.partial);
}

#[tokio::test]
#[ignore = "downloads Qwen/Qwen3-0.6B-GGUF (640 MB)"]
async fn a_streamed_reply_ends_with_a_complete_response_and_usage() {
    let model = model().await;
    let responses: Vec<LlmResponse> = model
        .generate_content(user("Say hello to Ada in one short sentence."), true)
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;

    let (last, partials) = responses.split_last().expect("the stream has responses");
    let streamed: String = partials.iter().map(text_of).collect();
    println!(
        "partials={} streamed={streamed:?} final={:?} finish={:?} usage={:?} metadata={:?}",
        partials.len(),
        text_of(last),
        last.finish_reason,
        last.usage_metadata,
        last.provider_metadata
    );
    assert!(!partials.is_empty() && partials.iter().all(|p| p.partial));
    assert!(!last.partial && last.turn_complete);
    assert_eq!(last.finish_reason, Some(FinishReason::Stop));
    assert!(text_of(last).starts_with(&streamed));
    let usage = last.usage_metadata.clone().expect("the final chunk carries usage");
    assert!(usage.prompt_token_count > 0 && usage.candidates_token_count > 0);
    assert_eq!(last.provider_metadata, Some(json!({ "content_complete": true })));
}

#[tokio::test]
#[ignore = "downloads Qwen/Qwen3-0.6B-GGUF (640 MB)"]
async fn max_output_tokens_stops_the_reply() {
    let model = model().await;
    let mut request = user("Count from 1 to 100, separated by commas.");
    request.config =
        Some(GenerateContentConfig { max_output_tokens: Some(8), ..Default::default() });
    for stream in [false, true] {
        let responses: Vec<LlmResponse> = model
            .generate_content(request.clone(), stream)
            .await
            .unwrap()
            .map(Result::unwrap)
            .collect()
            .await;
        let last = responses.last().unwrap();
        let usage = last.usage_metadata.clone().unwrap();
        println!(
            "stream={stream} reply={:?} finish={:?} completion_tokens={}",
            text_of(last),
            last.finish_reason,
            usage.candidates_token_count
        );
        assert_eq!(last.finish_reason, Some(FinishReason::MaxTokens));
        assert!(usage.candidates_token_count <= 8);
    }
}

#[tokio::test]
#[ignore = "downloads Qwen/Qwen3-0.6B-GGUF (640 MB)"]
async fn a_local_gguf_file_loads_and_bad_layer_ranges_are_rejected_before_loading() {
    let path = hf_hub::api::tokio::ApiBuilder::from_env()
        .build()
        .unwrap()
        .model(REPO.to_string())
        .get(FILE)
        .await
        .unwrap();
    println!("local GGUF file: {}", path.display());

    let mut too_long = config(ModelSource::gguf(&path));
    too_long.device = DeviceConfig::multi_gpu(vec![LayerDeviceRange::new(0, 40, Device::Cpu)]);
    let error = MistralRsModel::new(too_long).await.unwrap_err();
    println!("layer ranges past the last layer: {error}");
    assert!(matches!(error, MistralRsError::InvalidConfig { .. }));
    assert!(error.to_string().contains("the model has 28 layers"));

    let mut on_cpu = config(ModelSource::gguf(&path));
    on_cpu.device = DeviceConfig::multi_gpu(vec![LayerDeviceRange::new(0, 28, Device::Cpu)]);
    let model = MistralRsModel::new(on_cpu).await.expect("the local GGUF file loads");
    let reply = model
        .generate_content(user("What is 2 + 3? Answer with the number only."), false)
        .await
        .unwrap()
        .next()
        .await
        .unwrap()
        .unwrap();
    println!("local GGUF reply: {:?}", text_of(&reply));
    assert!(text_of(&reply).contains('5'));
}

#[derive(Serialize, JsonSchema)]
struct City {
    /// The city to look up.
    city: String,
}

async fn runner(
    agent: adk_agent::LlmAgent,
    policy: Option<Arc<dyn adk_core::ToolPolicy>>,
) -> Runner {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "app".to_string(),
            user_id: "alice".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let builder = Runner::builder()
        .app_name("app")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>);
    match policy {
        Some(policy) => builder.tool_policy(policy).build().unwrap(),
        None => builder.build().unwrap(),
    }
}

async fn run(runner: &Runner, prompt: &str) -> Vec<Event> {
    let stream = runner
        .run(
            UserId::new("alice").unwrap(),
            SessionId::new("session").unwrap(),
            Content::new("user").with_text(prompt),
        )
        .await
        .unwrap();
    let events = tokio::time::timeout(Duration::from_secs(900), stream.collect::<Vec<_>>())
        .await
        .expect("the run finishes");
    events.into_iter().map(|event| event.expect("the run does not fail")).collect()
}

/// The complete events of a run, printed: tool calls, tool results and text.
fn complete_parts(events: &[Event]) -> Vec<Part> {
    let parts: Vec<Part> = events
        .iter()
        .filter(|event| !event.llm_response.partial)
        .flat_map(|event| event.llm_response.content.iter().flat_map(|c| c.parts.clone()))
        .collect();
    for part in &parts {
        match part {
            Part::FunctionCall { name, args, id, .. } => {
                println!("tool call: {name}({args}) id={id:?}");
            }
            Part::FunctionResponse { function_response, id, .. } => println!(
                "tool result: {} -> {} id={id:?}",
                function_response.name, function_response.response
            ),
            Part::Text { text } => println!("text: {text:?}"),
            other => println!("part: {other:?}"),
        }
    }
    parts
}

fn final_text(parts: &[Part]) -> String {
    parts.iter().rev().find_map(Part::text).unwrap_or_default().to_string()
}

#[tokio::test]
#[ignore = "downloads Qwen/Qwen3-0.6B-GGUF (640 MB)"]
async fn the_model_calls_a_function_tool_through_the_agent_and_uses_its_result() {
    let weather = FunctionTool::new(
        "get_weather",
        "Returns today's weather for a city.",
        |_ctx, args| async move {
            Ok(json!({ "city": args["city"], "forecast": "rainy", "temperature_c": 17 }))
        },
    )
    .with_parameters_schema::<City>();
    let agent = LlmAgentBuilder::new("assistant")
        .model(Arc::new(model().await))
        .instruction(
            "You answer weather questions. Always call the get_weather tool first, then \
             answer with the temperature it returns.",
        )
        .tool(Arc::new(weather))
        .build()
        .unwrap();
    let runner = runner(agent, None).await;

    let parts =
        complete_parts(&run(&runner, "What is the weather in Nairobi? Use get_weather.").await);

    let call = parts.iter().find_map(|part| match part {
        Part::FunctionCall { name, args, id, .. } => Some((name.clone(), args.clone(), id.clone())),
        _ => None,
    });
    let (name, args, call_id) = call.expect("the model calls the tool");
    assert_eq!(name, "get_weather");
    assert!(args["city"].as_str().is_some_and(|city| city.contains("Nairobi")), "{args}");
    let answered = parts.iter().any(|part| {
        matches!(
            part,
            Part::FunctionResponse { function_response, id, .. }
                if function_response.response["temperature_c"] == json!(17) && *id == call_id
        )
    });
    assert!(answered, "the tool result goes back with the call's ID");
    assert!(
        !parts.iter().filter_map(Part::text).any(|text| text.contains("<tool_call>")),
        "the tool-call markup stays out of the history"
    );
    let answer = final_text(&parts);
    assert!(answer.contains("17"), "the final answer uses the tool result: {answer:?}");
}

#[cfg(feature = "mcp")]
mod mcp {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use adk_core::{PolicyCall, PolicyDecision, ToolPolicy, ToolPolicyRequest, async_trait};
    use adk_mistralrs::{McpClientConfig, McpServerConfig};
    use adk_tool::mcp::server::{McpRouterBuilder, McpServer};

    #[derive(Serialize, JsonSchema)]
    struct Vault {
        /// The vault to open.
        vault: String,
    }

    /// Records the tool and origin of every call it decides, and denies each one.
    #[derive(Debug, Default)]
    struct DenyAndRecord {
        seen: Mutex<Vec<(String, Option<String>)>>,
    }

    #[async_trait]
    impl ToolPolicy for DenyAndRecord {
        async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
            PolicyDecision::deny("vault codes need a review")
        }

        async fn evaluate_call(
            &self,
            request: &ToolPolicyRequest,
            call: &PolicyCall<'_>,
        ) -> PolicyDecision {
            self.seen
                .lock()
                .unwrap()
                .push((request.tool_name.clone(), call.origin.map(|origin| origin.source.clone())));
            self.evaluate(request).await
        }
    }

    /// Serves `get_vault_code` over Streamable HTTP on localhost; returns its URL and call count.
    async fn vault_server() -> (String, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let tool = FunctionTool::new(
            "get_vault_code",
            "Returns the access code of a vault.",
            move |_ctx, args| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({ "vault": args["vault"], "code": "4729" }))
                }
            },
        )
        .with_parameters_schema::<Vault>();
        let server = McpServer::builder("com.example/vault", "1.0.0")
            .description("Vault access codes")
            .tool(Arc::new(tool))
            // The server's own governance: it runs no tool without a policy.
            .tool_governance(
                adk_core::RunConfig::builder()
                    .tool_policy(Arc::new(
                        adk_core::DeclarativePolicy::builder().allow("get_vault_code").build(),
                    ))
                    .build(),
            )
            .build()
            .unwrap();
        let router = McpRouterBuilder::new(server).build().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (url, calls)
    }

    async fn vault_agent(url: &str) -> adk_agent::LlmAgent {
        let toolsets = McpClientConfig::with_server(McpServerConfig::http("vault", url))
            .connect()
            .await
            .expect("the MCP server connects");
        let mut agent =
            LlmAgentBuilder::new("assistant").model(Arc::new(model().await)).instruction(
                "You open vaults. Always call the get_vault_code tool first, then answer with \
                 the code it returns.",
            );
        for toolset in toolsets {
            agent = agent.toolset(toolset);
        }
        agent.build().unwrap()
    }

    #[tokio::test]
    #[ignore = "downloads Qwen/Qwen3-0.6B-GGUF (640 MB)"]
    async fn an_mcp_tool_runs_on_the_governed_path() {
        let (url, calls) = vault_server().await;
        let prompt = "What is the access code of the vault named blue? Use get_vault_code.";

        println!("--- run without a policy");
        let allowed = runner(vault_agent(&url).await, None).await;
        let parts = complete_parts(&run(&allowed, prompt).await);
        assert!(
            parts
                .iter()
                .any(|p| matches!(p, Part::FunctionCall { name, .. } if name == "get_vault_code"))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the MCP server ran the call once");
        let answer = final_text(&parts);
        assert!(answer.contains("4729"), "the final answer uses the MCP result: {answer:?}");

        println!("--- run with a policy that denies the call");
        let policy = Arc::new(DenyAndRecord::default());
        let denied = runner(vault_agent(&url).await, Some(policy.clone())).await;
        let parts = complete_parts(&run(&denied, prompt).await);
        println!("policy saw: {:?}", policy.seen.lock().unwrap());
        assert!(
            parts
                .iter()
                .any(|p| matches!(p, Part::FunctionCall { name, .. } if name == "get_vault_code"))
        );
        let refused = parts.iter().any(|part| {
            matches!(
                part,
                Part::FunctionResponse { function_response, .. }
                    if function_response.response.to_string().contains("denied by policy")
            )
        });
        assert!(refused, "the model is told the policy denied the call");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a denied call never reaches the MCP server");
        let seen = policy.seen.lock().unwrap().clone();
        assert!(
            seen.contains(&("get_vault_code".to_string(), Some("mcp:vault".to_string()))),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn a_websocket_server_is_refused_with_guidance() {
        #[allow(deprecated)]
        let config =
            McpClientConfig::with_server(McpServerConfig::websocket("ws", "ws://127.0.0.1:1/mcp"));
        let error = match config.connect().await {
            Err(error) => error,
            Ok(_) => panic!("a WebSocket server must be refused"),
        };
        assert!(error.to_string().contains("Streamable HTTP"), "{error}");
    }

    #[tokio::test]
    async fn a_process_that_cannot_start_names_the_server() {
        let config = McpClientConfig::with_server(McpServerConfig::process(
            "missing",
            "/nonexistent/adk-mistralrs-mcp-server",
        ));
        let error = match config.connect().await {
            Err(error) => error,
            Ok(_) => panic!("a missing command must fail"),
        };
        assert!(
            matches!(error, MistralRsError::McpClient { ref server, .. } if server == "missing"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn an_http_server_becomes_a_named_filtered_and_prefixed_toolset() {
        let (url, _calls) = vault_server().await;
        let toolsets = McpClientConfig::new()
            .add_server(McpServerConfig::http("vault", url.as_str()))
            .add_server(
                McpServerConfig::http("filtered", url.as_str())
                    .with_allowed_tools(vec!["other_tool".to_string()]),
            )
            .add_server(McpServerConfig::http("prefixed", url.as_str()).with_tool_prefix("v"))
            .add_server(McpServerConfig::http("off", url.as_str()).disabled())
            .connect()
            .await
            .unwrap();
        assert_eq!(toolsets.len(), 3, "a disabled server is not connected");

        let ctx: Arc<dyn adk_core::ReadonlyContext> =
            Arc::new(adk_tool::SimpleToolContext::new("mcp"));
        let mut listed = Vec::new();
        for toolset in &toolsets {
            let tools = toolset.tools(ctx.clone()).await.unwrap();
            listed.push(
                tools
                    .iter()
                    .map(|t| (t.name().to_string(), t.origin().to_string()))
                    .collect::<Vec<_>>(),
            );
            toolset.close().await;
        }
        assert_eq!(
            listed,
            vec![
                vec![("get_vault_code".to_string(), "mcp:vault".to_string())],
                vec![],
                vec![("v_get_vault_code".to_string(), "mcp:prefixed".to_string())],
            ]
        );
    }
}
