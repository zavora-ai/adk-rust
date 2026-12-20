//! OpenAI Responses items the client runs reach the agent's tools through the governed tool
//! path, and their answers go back as the matching items (spec 3.8 §7.6 step 5).
//!
//! Each test drives an `LlmAgent` through the `Runner` against a mock Responses endpoint that
//! first asks for client calls and then answers, and inspects the second request body.

use adk_agent::LlmAgentBuilder;
use adk_core::{
    AdkError, Agent, Content, Event, Result, RunConfig, Tool, ToolConfirmationDecision, ToolContext,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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

fn response(id: &str, output: Vec<Value>) -> Value {
    json!({
        "id": id, "object": "response", "created_at": 0, "model": "gpt-6.3-astra",
        "status": "completed", "output": output,
        "usage": {
            "input_tokens": 10, "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 5, "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 15
        }
    })
}

fn answer() -> Value {
    response(
        "resp_2",
        vec![json!({
            "type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "Done.", "annotations": []}]
        })],
    )
}

/// A tool the application runs for a provider-native declaration; it records its arguments.
struct Executor {
    name: &'static str,
    native: Value,
    result: Value,
    calls: Arc<Mutex<Vec<Value>>>,
}

impl Executor {
    fn new(name: &'static str, native: Value, result: Value) -> Arc<Self> {
        Arc::new(Self { name, native, result, calls: Arc::default() })
    }

    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Tool for Executor {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "Runs a provider-native call on the client"
    }
    fn declaration(&self) -> Value {
        json!({ "name": self.name, "description": self.description(), "x-adk-openai-tool": self.native })
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        self.calls.lock().unwrap().push(args);
        Ok(self.result.clone())
    }
}

async fn run(
    agent: Arc<dyn Agent>,
    config: RunConfig,
) -> Vec<std::result::Result<Event, AdkError>> {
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
        .agent(agent)
        .session_service(sessions)
        .run_config(config)
        .build()
        .unwrap();
    runner
        .run_with_config(
            "user".try_into().unwrap(),
            "session".try_into().unwrap(),
            Content::new("user").with_text("Tidy the repository."),
            None,
        )
        .await
        .unwrap()
        .collect()
        .await
}

async fn server(first: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(Turns { responses: vec![first, answer()], next: AtomicUsize::new(0) })
        .mount(&server)
        .await;
    server
}

fn model(server: &MockServer) -> Arc<dyn adk_core::Llm> {
    Arc::new(
        adk_model::openai::OpenAIResponsesClient::new(
            adk_model::openai::OpenAIResponsesConfig::new("test-key", "gpt-6.3-astra")
                .with_base_url(server.uri()),
        )
        .unwrap(),
    )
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

/// The second request's input items of `kind`.
fn sent(bodies: &[Value], kind: &str) -> Vec<Value> {
    bodies[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == kind)
        .cloned()
        .collect()
}

fn approval_request() -> Value {
    json!({"type": "mcp_approval_request", "id": "mcpr_1", "server_label": "docs",
        "name": "delete_page", "arguments": "{\"page\":\"intro\"}"})
}

#[tokio::test]
async fn each_client_call_runs_on_its_tool_and_is_answered_with_its_item() {
    let server = server(response(
        "resp_1",
        vec![
            json!({"type": "shell_call", "id": "sh_1", "call_id": "call_sh", "status": "completed",
                "action": {"commands": ["ls"], "timeout_ms": 1000, "max_output_length": 4096}}),
            json!({"type": "apply_patch_call", "id": "ap_1", "call_id": "call_ap",
                "status": "completed",
                "operation": {"type": "update_file", "path": "a.rs", "diff": "@@ -1 +1 @@"}}),
            json!({"type": "computer_call", "id": "cu_1", "call_id": "call_cu", "status": "completed",
                "pending_safety_checks": [],
                "actions": [{"type": "click", "button": "left", "x": 4, "y": 2}]}),
            json!({"type": "custom_tool_call", "id": "ct_1", "call_id": "call_ct",
                "name": "run_sql", "input": "select 1"}),
            approval_request(),
        ],
    ))
    .await;
    let shell = Executor::new(
        "shell",
        json!({"type": "shell", "environment": {"type": "local"}}),
        json!({"stdout": "a.rs\n", "stderr": "", "exit_code": 0}),
    );
    let patch = Executor::new("patch", json!({"type": "apply_patch"}), json!("Done"));
    let screen = Executor::new(
        "screen",
        json!({"type": "computer"}),
        json!({"inline_data": [{"mime_type": "image/png", "data": [1, 2, 3]}]}),
    );
    let sql =
        Executor::new("run_sql", json!({"type": "custom", "name": "run_sql"}), json!("1 row"));
    let agent = LlmAgentBuilder::new("coder")
        .model(model(&server))
        .tool(shell.clone())
        .tool(patch.clone())
        .tool(screen.clone())
        .tool(sql.clone())
        .tool(Arc::new(adk_tool::OpenAIMcpTool::new_with_url("docs", "https://example.com/mcp")))
        .build()
        .unwrap();

    // The policy allows every call, the approval request included.
    let allow_all = adk_core::DeclarativePolicy::builder().allow("*").build();
    let config = RunConfig::builder().tool_policy(Arc::new(allow_all)).build();
    let results = run(Arc::new(agent), config).await;
    assert!(results.iter().all(std::result::Result::is_ok), "{results:?}");

    assert_eq!(
        shell.calls(),
        vec![json!({"commands": ["ls"], "timeout_ms": 1000, "max_output_length": 4096})]
    );
    assert_eq!(
        patch.calls(),
        vec![json!({"type": "update_file", "path": "a.rs", "diff": "@@ -1 +1 @@"})]
    );
    assert_eq!(
        screen.calls(),
        vec![json!({"actions": [{"type": "click", "button": "left", "x": 4, "y": 2}]})]
    );
    assert_eq!(sql.calls(), vec![json!({"input": "select 1"})]);

    let bodies = bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        sent(&bodies, "shell_call_output"),
        vec![json!({"type": "shell_call_output", "call_id": "call_sh", "max_output_length": 4096,
            "output": [{"stdout": "a.rs\n", "stderr": "", "outcome": {"type": "exit", "exit_code": 0}}]})]
    );
    assert_eq!(
        sent(&bodies, "apply_patch_call_output"),
        vec![
            json!({"type": "apply_patch_call_output", "call_id": "call_ap", "status": "completed",
            "output": "Done"})
        ]
    );
    assert_eq!(
        sent(&bodies, "computer_call_output"),
        vec![json!({"type": "computer_call_output", "call_id": "call_cu",
            "output": {"type": "computer_screenshot", "image_url": "data:image/png;base64,AQID"}})]
    );
    assert_eq!(
        sent(&bodies, "custom_tool_call_output"),
        vec![json!({"type": "custom_tool_call_output", "call_id": "call_ct", "output": "1 row"})]
    );
    assert_eq!(
        sent(&bodies, "mcp_approval_response"),
        vec![
            json!({"type": "mcp_approval_response", "approval_request_id": "mcpr_1", "approve": true})
        ]
    );
    // The items replay in place of the calls that ran them; no function call is invented.
    assert!(sent(&bodies, "function_call").is_empty(), "{}", bodies[1]);
    assert!(sent(&bodies, "function_call_output").is_empty(), "{}", bodies[1]);
    assert_eq!(sent(&bodies, "shell_call").len(), 1);
    assert_eq!(sent(&bodies, "mcp_approval_request").len(), 1);
}

/// E-AGENT-2, C-OAI-15: with no policy and no decision, nobody approves a provider's MCP call.
#[tokio::test]
async fn an_approval_request_with_no_policy_waits_for_a_person() {
    let server = server(response("resp_1", vec![approval_request()])).await;
    let agent = LlmAgentBuilder::new("writer")
        .model(model(&server))
        .tool(Arc::new(adk_tool::OpenAIMcpTool::new_with_url("docs", "https://example.com/mcp")))
        .build()
        .unwrap();

    let results = run(Arc::new(agent), RunConfig::default()).await;
    assert!(results.iter().all(std::result::Result::is_ok), "{results:?}");

    let held = results
        .iter()
        .filter_map(|event| event.as_ref().ok()?.actions.tool_confirmation.clone())
        .collect::<Vec<_>>();
    assert_eq!(held.len(), 1, "{results:?}");
    assert_eq!(held[0].tool_name, "docs");
    let bodies = bodies(&server).await;
    let approved = bodies.iter().skip(1).any(|body| {
        body["input"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["type"] == "mcp_approval_response" && item["approve"] == true)
    });
    assert!(!approved, "{bodies:?}");
}

#[tokio::test]
async fn an_approval_a_person_declines_is_answered_with_approve_false() {
    let server = server(response("resp_1", vec![approval_request()])).await;
    let agent = LlmAgentBuilder::new("writer")
        .model(model(&server))
        .tool(Arc::new(adk_tool::OpenAIMcpTool::new_with_url("docs", "https://example.com/mcp")))
        .require_tool_confirmation("docs")
        .build()
        .unwrap();
    let config = RunConfig::builder()
        .tool_confirmation_decisions(HashMap::from([(
            "mcpr_1".to_string(),
            ToolConfirmationDecision::Deny,
        )]))
        .build();

    let results = run(Arc::new(agent), config).await;
    assert!(results.iter().all(std::result::Result::is_ok), "{results:?}");

    let bodies = bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    let answers = sent(&bodies, "mcp_approval_response");
    assert_eq!(answers.len(), 1, "{}", bodies[1]);
    assert_eq!(answers[0]["approval_request_id"], "mcpr_1");
    assert_eq!(answers[0]["approve"], false);
    assert!(answers[0]["reason"].as_str().is_some_and(|reason| !reason.is_empty()));
}

#[tokio::test]
async fn a_policy_reads_the_approval_request_s_server_tool_and_arguments() {
    let server = server(response("resp_1", vec![approval_request()])).await;
    let agent = LlmAgentBuilder::new("writer")
        .model(model(&server))
        .tool(Arc::new(adk_tool::OpenAIMcpTool::new_with_url("docs", "https://example.com/mcp")))
        .require_tool_confirmation("docs")
        .build()
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let config =
        RunConfig::builder().tool_confirmation_handler(Arc::new(Recording(seen.clone()))).build();

    run(Arc::new(agent), config).await;

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["server_label"], "docs");
    assert_eq!(seen[0]["name"], "delete_page");
    assert_eq!(seen[0]["arguments"], json!({"page": "intro"}));
    let bodies = bodies(&server).await;
    assert_eq!(sent(&bodies, "mcp_approval_response")[0]["approve"], true);
}

/// Approves every call and records the arguments it was asked about.
#[derive(Debug)]
struct Recording(Arc<Mutex<Vec<Value>>>);

#[async_trait]
impl adk_core::ToolConfirmationHandler for Recording {
    async fn decide(
        &self,
        request: &adk_core::ToolConfirmationRequest,
    ) -> Result<ToolConfirmationDecision> {
        self.0.lock().unwrap().push(request.args.clone());
        Ok(ToolConfirmationDecision::Approve)
    }
}
