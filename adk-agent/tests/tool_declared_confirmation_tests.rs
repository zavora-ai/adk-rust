//! A tool can declare that a call needs a confirmation decision ([`Tool::requires_confirmation`]),
//! and reads who let the call run ([`ToolContext::confirmation_source`]) (spec 3.8 §7.11, V-I11).
//!
//! Every test drives a real `LlmAgent` through a `Runner` with `adk_model::ScriptedLlm`.

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_core::{
    ApprovalScope, ApprovalStore, ConfirmationSource, Content, Event, InMemoryApprovalStore, Llm,
    Part, Result, RunConfig, SessionId, Tool, ToolApproval, ToolConfirmationDecision,
    ToolConfirmationHandler, ToolConfirmationRequest, ToolContext, ToolResultStatus, UserId,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Needs a decision for a call that carries `checks`, and records who let each call run.
#[derive(Default)]
struct Acknowledge {
    sources: Mutex<Vec<Option<ConfirmationSource>>>,
}

impl Acknowledge {
    fn sources(&self) -> Vec<Option<ConfirmationSource>> {
        self.sources.lock().unwrap().clone()
    }
}

#[async_trait]
impl Tool for Acknowledge {
    fn name(&self) -> &str {
        "acknowledge"
    }

    fn description(&self) -> &str {
        "acknowledges checks"
    }

    fn requires_confirmation(&self, args: &Value) -> bool {
        args.get("checks").is_some()
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        self.sources.lock().unwrap().push(ctx.confirmation_source());
        Ok(
            json!({ "person": ctx.confirmation_source().is_some_and(ConfirmationSource::is_person) }),
        )
    }
}

/// Approves every call; a person decides only when `person` is set.
#[derive(Debug)]
struct Approves {
    person: bool,
}

#[async_trait]
impl ToolConfirmationHandler for Approves {
    async fn decide(&self, _request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        Ok(ToolConfirmationDecision::Approve)
    }

    fn asks_a_person(&self) -> bool {
        self.person
    }
}

fn model(args: Value) -> Arc<ScriptedLlm> {
    Arc::new(ScriptedLlm::new(
        "scripted",
        [
            ScriptedResponse::function_calls([("acknowledge", args)]),
            ScriptedResponse::text("done"),
            ScriptedResponse::text("done"),
        ],
    ))
}

async fn runner(agent: LlmAgent) -> Runner {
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
    Runner::builder()
        .app_name("app")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .build()
        .unwrap()
}

async fn run(runner: &Runner, config: RunConfig) -> Vec<Event> {
    let stream = runner
        .run_with_config(
            UserId::new("alice").unwrap(),
            SessionId::new("session").unwrap(),
            Content::new("user").with_text("go"),
            Some(config),
        )
        .await
        .unwrap();
    let events = tokio::time::timeout(Duration::from_secs(30), stream.collect::<Vec<_>>())
        .await
        .expect("the run must finish");
    events.into_iter().map(|event| event.expect("the run must not fail")).collect()
}

async fn setup(args: Value) -> (Runner, Arc<Acknowledge>, Arc<ScriptedLlm>) {
    let tool = Arc::new(Acknowledge::default());
    let model = model(args);
    let agent = LlmAgentBuilder::new("operator")
        .model(model.clone() as Arc<dyn Llm>)
        .tool(tool.clone())
        .build()
        .unwrap();
    (runner(agent).await, tool, model)
}

/// The status of every function response the agent wrote, in order.
fn statuses(events: &[Event]) -> Vec<Option<ToolResultStatus>> {
    events
        .iter()
        .filter_map(Event::content)
        .flat_map(|content| &content.parts)
        .filter(|part| matches!(part, Part::FunctionResponse { .. }))
        .map(Part::tool_result_status)
        .collect()
}

#[tokio::test]
async fn a_call_the_tool_requires_confirmation_for_is_held_and_resumes_with_a_persons_decision() {
    let (runner, tool, _) = setup(json!({ "checks": ["sc_1"] })).await;
    let store = Arc::new(InMemoryApprovalStore::new());
    let config = || RunConfig::builder().approval_store(store.clone()).build();

    // No policy and no handler: the tool's own requirement holds the call and parks the run.
    let events = run(&runner, config()).await;
    let request = events
        .iter()
        .find_map(|event| event.actions.tool_confirmation.clone())
        .expect("the call waits for a decision");
    assert_eq!(request.tool_name, "acknowledge");
    assert_eq!(statuses(&events), vec![Some(ToolResultStatus::Held)]);
    assert!(tool.sources().is_empty(), "a held call does not run");

    // A person decides in the store; the next run resumes the call with that decision.
    let scope = ApprovalScope::new("app", "alice", "session");
    store.decide(&scope, &request.fingerprint(), ToolApproval::approve()).await.unwrap();
    run(&runner, config()).await;
    assert_eq!(tool.sources(), vec![Some(ConfirmationSource::Person)]);
}

#[tokio::test]
async fn a_tool_reads_who_let_its_call_run() {
    // A call the tool does not ask about runs on the policy.
    let (runner, tool, _) = setup(json!({})).await;
    run(&runner, RunConfig::default()).await;
    assert_eq!(tool.sources(), vec![Some(ConfirmationSource::Policy)]);

    // An automated handler's approval is the handler's, not a person's.
    let (runner, tool, model) = setup(json!({ "checks": ["sc_1"] })).await;
    let handler = Arc::new(Approves { person: false });
    run(&runner, RunConfig::builder().tool_confirmation_handler(handler).build()).await;
    assert_eq!(tool.sources(), vec![Some(ConfirmationSource::Handler)]);
    let last = model.last_request().unwrap();
    let answered = last.contents.iter().flat_map(|content| &content.parts).any(|part| {
        matches!(part, Part::FunctionResponse { function_response, .. }
            if function_response.response == json!({ "person": false }))
    });
    assert!(answered, "the tool answered from the source it read");

    // A handler that asks a person reports their decision as theirs.
    let (runner, tool, _) = setup(json!({ "checks": ["sc_1"] })).await;
    let handler = Arc::new(Approves { person: true });
    run(&runner, RunConfig::builder().tool_confirmation_handler(handler).build()).await;
    assert_eq!(tool.sources(), vec![Some(ConfirmationSource::Person)]);

    // A standing approval of the call's fingerprint is no person's decision on this call.
    let (runner, tool, _) = setup(json!({ "checks": ["sc_1"] })).await;
    let store = Arc::new(InMemoryApprovalStore::new());
    let events = run(&runner, RunConfig::builder().approval_store(store).build()).await;
    let request = events
        .iter()
        .find_map(|event| event.actions.tool_confirmation.clone())
        .expect("the call waits for a decision");
    let mut standing = RunConfig::default();
    standing.tool_approvals.insert(request.fingerprint(), ToolApproval::approve());
    let (runner, tool_again, _) = setup(json!({ "checks": ["sc_1"] })).await;
    run(&runner, standing).await;
    assert!(tool.sources().is_empty());
    assert_eq!(tool_again.sources(), vec![Some(ConfirmationSource::StandingApproval)]);
}
