//! A long-running tool runs as an OpenAI async tool: its call answers pending, the turn goes
//! on, and `Runner::deliver_tool_result` delivers its late result on the original `call_id`
//! (spec 3.8 §7.6 step 7).
//!
//! Each test drives an `LlmAgent` through the `Runner` against a mock Responses endpoint and
//! inspects the request bodies.

use adk_agent::LlmAgentBuilder;
use adk_core::{Content, Result, Tool, ToolContext};
use adk_runner::{DELIVER_NOT_PENDING_CODE, Runner};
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

/// A long-running tool that starts a render and answers with its task.
struct Render;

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
        Ok(json!({ "status": "pending", "task_id": "task-9" }))
    }
}

/// A runner over `model`'s mock endpoint: the model calls `render`, answers once it started,
/// and answers again once its result arrives.
async fn setup(model: &str) -> (MockServer, Runner) {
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
        LlmAgentBuilder::new("studio").model(Arc::new(llm)).tool(Arc::new(Render)).build().unwrap();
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
    assert_eq!(output, json!({ "status": "pending", "task_id": "task-9" }));

    deliver(&runner, json!({ "url": "https://example.com/intro.mp4" })).await.unwrap();

    let bodies = bodies(&server).await;
    let outputs = sent(&bodies[2], "function_call_output");
    assert_eq!(outputs.len(), 1, "the result replaces the pending answer: {}", bodies[2]);
    assert_eq!(outputs[0]["call_id"], "call_r");
}
