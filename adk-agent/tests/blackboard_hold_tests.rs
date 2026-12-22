//! A blackboard team stops on a call held for a person's decision and resumes at the speaker
//! that holds it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use adk_agent::{
    BlackboardPolicy, BlackboardSchedule, BlackboardSpec, BlackboardTransition, LlmAgentBuilder,
};
use adk_core::{
    Agent, Content, Event, EventStream, InvocationContext, Llm, LlmRequest, LlmResponse,
    LlmResponseStream, Part, Result, RunConfig, SessionId, Tool, ToolApproval, ToolContext, UserId,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};

/// Says its name, or hands the turn to `selects`.
struct Speaker {
    name: &'static str,
    selects: Option<&'static str>,
    turns: Arc<AtomicUsize>,
}

#[async_trait]
impl Agent for Speaker {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "speaks"
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        self.turns.fetch_add(1, Ordering::SeqCst);
        let mut event = Event::new(ctx.invocation_id());
        event.author = self.name.to_string();
        event.actions.transfer_to_agent = self.selects.map(str::to_string);
        event.llm_response.content = Some(Content::new("model").with_text(self.name));
        Ok(Box::pin(futures::stream::iter([Ok(event)])))
    }
}

/// Calls `transfer` once, then answers in text.
struct Payer(Mutex<VecDeque<Part>>);

#[async_trait]
impl Llm for Payer {
    fn name(&self) -> &str {
        "scripted"
    }
    async fn generate_content(&self, _: LlmRequest, _: bool) -> Result<LlmResponseStream> {
        let part = self.0.lock().unwrap().pop_front();
        let part = part.unwrap_or_else(|| Part::Text { text: "paid".to_string() });
        let response = LlmResponse {
            content: Some(Content { role: "model".to_string(), parts: vec![part] }),
            turn_complete: true,
            ..Default::default()
        };
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

struct Transfer(Arc<AtomicUsize>);

#[async_trait]
impl Tool for Transfer {
    fn name(&self) -> &str {
        "transfer"
    }
    fn description(&self) -> &str {
        "moves money"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "status": "sent" }))
    }
}

struct Team {
    runner: Runner,
    turns: HashMap<&'static str, Arc<AtomicUsize>>,
    transfers: Arc<AtomicUsize>,
}

impl Team {
    /// `lead`, then `ops`, whose first turn holds a transfer, then `reviewer`.
    async fn new(schedule: BlackboardSchedule, max_rounds: u32) -> Self {
        let turns: HashMap<&'static str, Arc<AtomicUsize>> =
            ["lead", "reviewer"].map(|name| (name, Arc::default())).into();
        let transfers = Arc::new(AtomicUsize::new(0));
        let selects = matches!(schedule, BlackboardSchedule::Selector { .. }).then_some("ops");
        let speaker = |name, selects| -> Arc<dyn Agent> {
            Arc::new(Speaker { name, selects, turns: Arc::clone(&turns[name]) })
        };
        let call = Part::FunctionCall {
            name: "transfer".to_string(),
            args: json!({ "amount": 40 }),
            id: Some("call-1".to_string()),
            thought_signature: None,
        };
        let ops = LlmAgentBuilder::new("ops")
            .model(Arc::new(Payer(Mutex::new(VecDeque::from([call])))))
            .tool(Arc::new(Transfer(Arc::clone(&transfers))))
            .require_tool_confirmation("transfer")
            .build()
            .unwrap();
        let team = BlackboardSpec {
            name: "board".to_string(),
            description: String::new(),
            members: ["lead", "ops", "reviewer"].map(str::to_string).to_vec(),
            schedule,
            transitions: vec![BlackboardTransition { from: "lead".into(), to: "ops".into() }],
            policy: BlackboardPolicy { max_rounds, ..BlackboardPolicy::default() },
        }
        .compile([speaker("lead", selects), Arc::new(ops), speaker("reviewer", None)])
        .unwrap();

        let sessions = Arc::new(InMemorySessionService::new());
        let session = CreateRequest {
            app_name: "app".to_string(),
            user_id: "user".to_string(),
            session_id: Some("session".to_string()),
            state: HashMap::new(),
        };
        sessions.create(session).await.unwrap();
        let runner = Runner::builder()
            .app_name("app")
            .agent(Arc::new(team))
            .session_service(sessions as Arc<dyn SessionService>)
            .build()
            .unwrap();
        Self { runner, turns, transfers }
    }

    /// Runs one turn and returns its events.
    async fn run(&self, text: &str, config: Option<RunConfig>) -> Vec<Event> {
        let content = Content::new("user").with_text(text);
        let (user, session) = (UserId::new("user").unwrap(), SessionId::new("session").unwrap());
        let events = self.runner.run_with_config(user, session, content, config).await.unwrap();
        events.map(|event| event.expect("no run error")).collect().await
    }

    /// Runs the first turn, which must hold the transfer, and returns the approval's config.
    async fn hold(&self) -> RunConfig {
        let events = self.run("pay the invoice", None).await;
        let request = events.iter().find_map(|event| event.actions.tool_confirmation.clone());
        let request = request.expect("the transfer is held");
        assert_eq!(self.transfers.load(Ordering::SeqCst), 0);
        RunConfig::builder().tool_approval(request.fingerprint(), ToolApproval::approve()).build()
    }

    fn turns(&self, name: &str) -> usize {
        self.turns[name].load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn a_held_call_stops_the_round_and_resumes_at_its_speaker() {
    let team = Team::new(BlackboardSchedule::RoundRobin, 2).await;
    let approved = team.hold().await;
    assert_eq!((team.turns("lead"), team.turns("reviewer")), (1, 0), "no one speaks past a hold");

    team.run("", Some(approved)).await;
    assert_eq!(team.transfers.load(Ordering::SeqCst), 1, "the approved call runs once");
    // The first round finishes with the reviewer; the second has every speaker.
    assert_eq!((team.turns("lead"), team.turns("reviewer")), (2, 2));
}

#[tokio::test]
async fn a_selected_speakers_held_call_resumes_without_a_new_selection() {
    let schedule = BlackboardSchedule::Selector { selector: "lead".to_string() };
    let team = Team::new(schedule, 1).await;
    let approved = team.hold().await;
    assert_eq!(team.turns("lead"), 1);

    team.run("", Some(approved)).await;
    assert_eq!(team.transfers.load(Ordering::SeqCst), 1, "the approved call runs once");
    assert_eq!(team.turns("lead"), 1, "the selector does not choose again for the same round");
}
