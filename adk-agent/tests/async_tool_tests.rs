//! A long-running tool runs as an OpenAI async tool: its call answers pending, the turn goes
//! on, and `Runner::deliver_tool_result` delivers its late result on the original `call_id`
//! (spec 3.8 §7.6 step 7).
//!
//! Each test drives an `LlmAgent` through the `Runner` against a mock Responses endpoint and
//! inspects the request bodies.

use adk_agent::LlmAgentBuilder;
use adk_core::{Content, PendingToolResult, Result, Tool, ToolContext};
use adk_runner::{DELIVER_NOT_PENDING_CODE, DELIVER_SESSION_BUSY_CODE, Runner};
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Replies with each response in turn, streamed or not as the request asks.
struct Turns {
    responses: Vec<Value>,
    next: AtomicUsize,
}

impl Respond for Turns {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let index = self.next.fetch_add(1, Ordering::SeqCst).min(self.responses.len() - 1);
        let response = &self.responses[index];
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        if body["stream"] == true {
            let event =
                json!({"type": "response.completed", "sequence_number": 1, "response": response});
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {event}\n\n"), "text/event-stream")
        } else {
            ResponseTemplate::new(200).set_body_json(response)
        }
    }
}

fn response(model: &str, id: &str, output: Value) -> Value {
    json!({
        "id": id, "object": "response", "created_at": 0, "model": model,
        "status": "completed", "output": [output],
        "usage": {
            "input_tokens": 10, "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 5, "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 15
        }
    })
}

fn text(id: &str, text: &str) -> Value {
    json!({
        "type": "message", "id": id, "role": "assistant", "status": "completed",
        "content": [{"type": "output_text", "text": text, "annotations": []}]
    })
}

/// A long-running tool named `render` that answers `answer`: the pending contract when it
/// starts a render, or its final result when it finishes at once.
struct Render {
    answer: Value,
}

impl Render {
    fn starts() -> Self {
        Self { answer: PendingToolResult::running_answer("task-9") }
    }
}

#[async_trait]
impl Tool for Render {
    fn name(&self) -> &str {
        "render"
    }
    fn description(&self) -> &str {
        "Renders a video"
    }
    fn is_long_running(&self) -> bool {
        true
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Ok(self.answer.clone())
    }
}

/// A runner over `model`'s mock endpoint: the model calls `render`, answers once it started,
/// answers again once its result arrives, and answers every later turn.
async fn setup(model: &str) -> (MockServer, Runner) {
    setup_with(model, Render::starts(), |agent| agent).await
}

async fn setup_with(
    model: &str,
    render: Render,
    configure: impl FnOnce(LlmAgentBuilder) -> LlmAgentBuilder,
) -> (MockServer, Runner) {
    let server = MockServer::start().await;
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_r",
        "name": "render", "arguments": "{\"scene\":\"intro\"}", "status": "completed",
        "async": true});
    Mock::given(method("POST"))
        .respond_with(Turns {
            responses: vec![
                response(model, "resp_1", call),
                response(model, "resp_2", text("msg_1", "Rendering started.")),
                response(model, "resp_3", text("msg_2", "Your video is ready.")),
                response(model, "resp_4", text("msg_3", "Anything else?")),
            ],
            next: AtomicUsize::new(0),
        })
        .mount(&server)
        .await;
    let llm = adk_model::openai::OpenAIResponsesClient::new(
        adk_model::openai::OpenAIResponsesConfig::new("test-key", model)
            .with_base_url(server.uri()),
    )
    .unwrap();
    let agent =
        configure(LlmAgentBuilder::new("studio").model(Arc::new(llm)).tool(Arc::new(render)))
            .build()
            .unwrap();
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "app".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("app")
        .agent(Arc::new(agent))
        .session_service(sessions)
        .build()
        .unwrap();
    let events = runner
        .run_str("user", "session", Content::new("user").with_text("Render the intro."))
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    (server, runner)
}

async fn deliver(runner: &Runner, result: Value) -> adk_core::Result<()> {
    let events = runner
        .deliver_tool_result("user".try_into()?, "session".try_into()?, "call_r", result)
        .await?
        .collect::<Vec<_>>()
        .await;
    events.into_iter().try_for_each(|event| event.map(drop))
}

async fn bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

/// The input items of `body` of `kind`.
fn sent(body: &Value, kind: &str) -> Vec<Value> {
    body["input"].as_array().unwrap().iter().filter(|item| item["type"] == kind).cloned().collect()
}

#[tokio::test]
async fn an_async_call_answers_pending_and_its_late_result_goes_on_the_same_call_id() {
    let (server, runner) = setup("gpt-6.3-astra").await;

    let bodies_before = bodies(&server).await;
    assert_eq!(bodies_before.len(), 2, "the turn goes on after the call answers pending");
    assert_eq!(bodies_before[0]["tools"][0]["name"], "render");
    assert_eq!(bodies_before[0]["tools"][0]["async"], true);
    assert!(bodies_before[0]["tools"][0].get("x-adk-long-running").is_none());
    // While the call runs, the request carries the call and no output.
    assert_eq!(
        sent(&bodies_before[1], "function_call"),
        vec![json!({"type": "function_call", "call_id": "call_r", "name": "render",
            "arguments": "{\"scene\":\"intro\"}", "async": true})]
    );
    assert!(sent(&bodies_before[1], "function_call_output").is_empty(), "{}", bodies_before[1]);

    deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();

    let bodies = bodies(&server).await;
    assert_eq!(bodies.len(), 3);
    assert_eq!(sent(&bodies[2], "function_call").len(), 1, "{}", bodies[2]);
    let outputs = sent(&bodies[2], "function_call_output");
    assert_eq!(outputs.len(), 1, "{}", bodies[2]);
    assert_eq!(outputs[0]["call_id"], "call_r");
    let output: Value = serde_json::from_str(outputs[0]["output"].as_str().unwrap()).unwrap();
    assert_eq!(output, json!({ "url": "https://example.com/intro.mp4" }));
}

#[tokio::test]
async fn a_result_is_delivered_once() {
    let (_server, runner) = setup("gpt-6.3-astra").await;
    deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();

    let again = deliver(&runner, json!({ "url": "https://example.com/other.mp4" })).await;
    assert_eq!(again.unwrap_err().code, DELIVER_NOT_PENDING_CODE);
}

#[tokio::test]
async fn a_model_without_async_tools_reads_the_pending_answer_as_the_output() {
    let (server, runner) = setup("gpt-5.6").await;

    let bodies_before = bodies(&server).await;
    assert!(bodies_before[0]["tools"][0].get("async").is_none(), "{}", bodies_before[0]);
    assert!(sent(&bodies_before[1], "function_call")[0].get("async").is_none());
    let outputs = sent(&bodies_before[1], "function_call_output");
    assert_eq!(outputs.len(), 1, "{}", bodies_before[1]);
    let output: Value = serde_json::from_str(outputs[0]["output"].as_str().unwrap()).unwrap();
    assert_eq!(output, PendingToolResult::running_answer("task-9"));

    deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();

    let bodies = bodies(&server).await;
    let outputs = sent(&bodies[2], "function_call_output");
    assert_eq!(outputs.len(), 1, "the result replaces the pending answer: {}", bodies[2]);
    assert_eq!(outputs[0]["call_id"], "call_r");
}

/// Sends a follow-up after the delivery and returns the request body of that turn.
async fn follow_up(server: &MockServer, runner: &Runner) -> Value {
    let events = runner
        .run_str("user", "session", Content::new("user").with_text("Thanks. And the outro?"))
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    bodies(server).await.pop().unwrap()
}

/// C-AGT-2: the turn after the delivery still carries the call with its delivered result, on
/// a model with async tools and on one without.
#[tokio::test]
async fn the_turn_after_delivery_keeps_the_result_with_its_call() {
    for model in ["gpt-6.3-astra", "gpt-5.6"] {
        let (server, runner) = setup(model).await;
        deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();

        let body = follow_up(&server, &runner).await;

        assert_eq!(sent(&body, "function_call").len(), 1, "{model}: {body}");
        let outputs = sent(&body, "function_call_output");
        assert_eq!(outputs.len(), 1, "{model}: one output, the delivered result: {body}");
        assert_eq!(outputs[0]["call_id"], "call_r");
        let output: Value = serde_json::from_str(outputs[0]["output"].as_str().unwrap()).unwrap();
        assert_eq!(output, json!({ "url": "https://example.com/intro.mp4" }), "{model}");
    }
}

/// C-AGT-1: a long-running tool that returns its final result at once, as an MCP task tool or
/// a sandbox does, answers with that result, and nothing waits for a delivery.
#[tokio::test]
async fn a_long_running_tool_that_finishes_at_once_answers_with_its_result() {
    let finished = json!({ "url": "https://example.com/intro.mp4" });
    let (server, runner) =
        setup_with("gpt-6.3-astra", Render { answer: finished.clone() }, |agent| agent).await;

    let bodies = bodies(&server).await;
    let outputs = sent(&bodies[1], "function_call_output");
    assert_eq!(outputs.len(), 1, "the result is the call's output: {}", bodies[1]);
    let output: Value = serde_json::from_str(outputs[0]["output"].as_str().unwrap()).unwrap();
    assert_eq!(output, finished);

    let delivery = deliver(&runner, json!({ "url": "https://example.com/other.mp4" })).await;
    assert_eq!(delivery.unwrap_err().code, DELIVER_NOT_PENDING_CODE);
}

/// E-CORE-8, C-AGT-4: of two concurrent deliveries of one result, exactly one is delivered.
#[tokio::test]
async fn of_two_concurrent_deliveries_exactly_one_is_delivered() {
    let (server, runner) = setup("gpt-6.3-astra").await;
    let result = json!({ "url": "https://example.com/intro.mp4" });
    let start = |result: Value| {
        runner.deliver_tool_result(
            "user".try_into().unwrap(),
            "session".try_into().unwrap(),
            "call_r",
            result,
        )
    };

    let (first, second) = tokio::join!(start(result.clone()), start(result.clone()));

    let (delivered, refused): (Vec<_>, Vec<_>) =
        [first, second].into_iter().partition(Result::is_ok);
    assert_eq!((delivered.len(), refused.len()), (1, 1));
    let refused = refused.into_iter().next().unwrap().err().unwrap();
    assert_eq!(refused.code, DELIVER_SESSION_BUSY_CODE);
    let events = delivered.into_iter().next().unwrap().unwrap().collect::<Vec<_>>().await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");
    assert_eq!(bodies(&server).await.len(), 3, "one delivery reached the model");
    let again = deliver(&runner, result).await;
    assert_eq!(again.unwrap_err().code, DELIVER_NOT_PENDING_CODE);
}

/// C-AGT-4: a delivery while a turn runs on the session is refused, not started beside it.
#[tokio::test]
async fn a_delivery_while_a_turn_runs_is_refused() {
    let (_server, runner) = setup("gpt-6.3-astra").await;
    let running = runner
        .run_str("user", "session", Content::new("user").with_text("How is it going?"))
        .await
        .unwrap();

    let delivery = deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await;
    assert_eq!(delivery.unwrap_err().code, DELIVER_SESSION_BUSY_CODE);

    drop(running);
    deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();
}

/// C-AGT-3: the issuing agent's tool guardrails screen a late result before it is saved.
#[cfg(feature = "guardrails")]
#[tokio::test]
async fn a_late_result_passes_the_tool_guardrails() {
    use adk_agent::guardrails::{
        Severity, ToolGuardrail, ToolGuardrailSet, ToolResultGuardrailResult,
    };

    struct WithholdRenders;

    #[async_trait]
    impl ToolGuardrail for WithholdRenders {
        fn name(&self) -> &str {
            "withhold_renders"
        }
        async fn validate_result(
            &self,
            _tool: &str,
            _args: &Value,
            result: &Value,
        ) -> ToolResultGuardrailResult {
            if result.get("url").is_some() {
                ToolResultGuardrailResult::withhold("renders are under review", Severity::High)
            } else {
                ToolResultGuardrailResult::Allow
            }
        }
    }

    let (server, runner) = setup_with("gpt-6.3-astra", Render::starts(), |agent| {
        agent.tool_guardrails(ToolGuardrailSet::new().with(WithholdRenders))
    })
    .await;
    deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();

    let bodies = bodies(&server).await;
    let outputs = sent(&bodies[2], "function_call_output");
    assert_eq!(outputs.len(), 1, "{}", bodies[2]);
    let output = outputs[0]["output"].as_str().unwrap();
    assert!(!output.contains("intro.mp4"), "the withheld result never reaches the model: {output}");
}

/// C-AGT-5: once a turn holds `max_pending_tool_calls` pending calls, a further long-running
/// call is not started.
#[tokio::test]
async fn a_call_past_the_pending_limit_is_not_started() {
    let model = "gpt-6.3-astra";
    let server = MockServer::start().await;
    let call = |id: &str, call_id: &str| {
        json!({"type": "function_call", "id": id, "call_id": call_id, "name": "render",
            "arguments": "{}", "status": "completed", "async": true})
    };
    let mut two_calls = response(model, "resp_1", call("fc_1", "call_a"));
    two_calls["output"] = json!([call("fc_1", "call_a"), call("fc_2", "call_b")]);
    Mock::given(method("POST"))
        .respond_with(Turns {
            responses: vec![two_calls, response(model, "resp_2", text("msg_1", "One started."))],
            next: AtomicUsize::new(0),
        })
        .mount(&server)
        .await;
    let llm = adk_model::openai::OpenAIResponsesClient::new(
        adk_model::openai::OpenAIResponsesConfig::new("test-key", model)
            .with_base_url(server.uri()),
    )
    .unwrap();
    let agent = LlmAgentBuilder::new("studio")
        .model(Arc::new(llm))
        .tool(Arc::new(Render::starts()))
        .max_pending_tool_calls(1)
        .build()
        .unwrap();
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "app".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("app")
        .agent(Arc::new(agent))
        .session_service(sessions)
        .build()
        .unwrap();
    let events = runner
        .run_str("user", "session", Content::new("user").with_text("Render both."))
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().all(std::result::Result::is_ok), "{events:?}");

    let bodies = bodies(&server).await;
    let outputs = sent(&bodies[1], "function_call_output");
    assert_eq!(outputs.len(), 1, "the first call is pending, the second answered: {}", bodies[1]);
    assert_eq!(outputs[0]["call_id"], "call_b");
    let output = outputs[0]["output"].as_str().unwrap();
    assert!(output.contains("was not started"), "{output}");
}
