use adk_core::{Agent, Content, EventStream, InvocationContext, Part, Result, SessionId, UserId};
use adk_plugin::{Plugin, PluginConfig, PluginManager};
use adk_runner::Runner;
use adk_session::{
    Event, Events, GetRequest, InMemorySessionService, Session, SessionService, State,
};
#[cfg(feature = "skills")]
use adk_skill::{SelectionPolicy, SkillInjector, SkillInjectorConfig};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::StreamExt;
#[cfg(feature = "skills")]
use std::fs;
use std::sync::{Arc, Mutex};

// Mock Agent
struct MockAgent {
    name: String,
}

#[async_trait]
impl Agent for MockAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Mock agent"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

// Mock Events
struct MockEvents {
    events: Vec<Event>,
}

impl Events for MockEvents {
    fn all(&self) -> Vec<Event> {
        self.events.clone()
    }

    fn len(&self) -> usize {
        self.events.len()
    }

    fn at(&self, index: usize) -> Option<&Event> {
        self.events.get(index)
    }
}

// Mock State
struct MockState;

impl adk_session::ReadonlyState for MockState {
    fn get(&self, _key: &str) -> Option<serde_json::Value> {
        None
    }

    fn all(&self) -> std::collections::HashMap<String, serde_json::Value> {
        std::collections::HashMap::new()
    }
}

impl adk_session::State for MockState {
    fn get(&self, _key: &str) -> Option<serde_json::Value> {
        None
    }

    fn set(&mut self, _key: String, _value: serde_json::Value) {}

    fn all(&self) -> std::collections::HashMap<String, serde_json::Value> {
        std::collections::HashMap::new()
    }
}

// Mock Session
struct MockSession {
    id: String,
    app_name: String,
    user_id: String,
    events: MockEvents,
    state: MockState,
}

impl Session for MockSession {
    fn id(&self) -> &str {
        &self.id
    }

    fn app_name(&self) -> &str {
        &self.app_name
    }

    fn user_id(&self) -> &str {
        &self.user_id
    }

    fn state(&self) -> &dyn State {
        &self.state
    }

    fn events(&self) -> &dyn Events {
        &self.events
    }

    fn last_update_time(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

// Mock SessionService
struct MockSessionService;

#[async_trait]
impl SessionService for MockSessionService {
    async fn create(&self, _req: adk_session::CreateRequest) -> Result<Box<dyn Session>> {
        unimplemented!()
    }

    async fn get(&self, req: GetRequest) -> Result<Box<dyn Session>> {
        Ok(Box::new(MockSession {
            id: req.session_id,
            app_name: req.app_name,
            user_id: req.user_id,
            events: MockEvents { events: vec![] },
            state: MockState,
        }))
    }

    async fn list(&self, _req: adk_session::ListRequest) -> Result<Vec<Box<dyn Session>>> {
        Ok(vec![])
    }

    async fn delete(&self, _req: adk_session::DeleteRequest) -> Result<()> {
        Ok(())
    }

    async fn append_event(&self, _session_id: &str, _event: Event) -> Result<()> {
        Ok(())
    }
}

#[test]
fn test_runner_creation() {
    let agent = Arc::new(MockAgent { name: "test_agent".to_string() });

    let session_service = Arc::new(MockSessionService);

    let runner = Runner::builder()
        .app_name("test_app")
        .agent(agent as Arc<dyn Agent>)
        .session_service(session_service as Arc<dyn SessionService>)
        .build();

    assert!(runner.is_ok());
}

#[tokio::test]
async fn test_runner_run() {
    let agent = Arc::new(MockAgent { name: "test_agent".to_string() });

    let session_service = Arc::new(MockSessionService);

    let runner = Runner::builder()
        .app_name("test_app")
        .agent(agent as Arc<dyn Agent>)
        .session_service(session_service as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let content =
        Content { role: "user".to_string(), parts: vec![Part::Text { text: "Hello".to_string() }] };

    let result = runner
        .run(UserId::new("user123").unwrap(), SessionId::new("session456").unwrap(), content)
        .await;

    assert!(result.is_ok());
}

struct TransferAgent {
    name: String,
    target: Option<String>,
}

#[async_trait]
impl Agent for TransferAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "emits a deterministic handoff"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let mut event = Event::new(ctx.invocation_id());
        event.author = self.name.clone();
        event.actions.transfer_to_agent = self.target.clone();
        Ok(Box::pin(futures::stream::iter(vec![Ok(event)])))
    }
}

#[tokio::test]
async fn started_run_exposes_the_invocation_identity_before_polling() {
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(Arc::new(TransferAgent { name: "test_agent".to_string(), target: None })
            as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let started = runner
        .start_with_config(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("Hello"),
            None,
        )
        .await
        .unwrap();
    let invocation_id = started.invocation_id().to_string();
    let events = started.into_events().collect::<Vec<_>>().await;

    assert!(!invocation_id.is_empty());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].as_ref().unwrap().invocation_id, invocation_id);
}

struct StrictTransferRoot {
    root: TransferAgent,
    children: Vec<Arc<dyn Agent>>,
    allowlists: std::collections::HashMap<String, Vec<String>>,
    max_depth: u32,
    denied_target: Option<String>,
}

#[async_trait]
impl Agent for StrictTransferRoot {
    fn name(&self) -> &str {
        self.root.name()
    }

    fn description(&self) -> &str {
        self.root.description()
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &self.children
    }

    fn configure_run(&self, _agent_name: &str, config: &mut adk_core::RunConfig) {
        config.max_transfer_depth = Some(self.max_depth);
    }

    fn transfer_targets_for(&self, agent_name: &str) -> Option<Vec<String>> {
        Some(self.allowlists.get(agent_name).cloned().unwrap_or_default())
    }

    fn strict_transfer_policy(&self) -> bool {
        true
    }

    async fn govern_transfer(
        &self,
        request: &adk_core::AgentTransferRequest,
    ) -> Result<adk_core::AgentTransferDecision> {
        if self.denied_target.as_deref() == Some(request.to.as_str()) {
            Ok(adk_core::AgentTransferDecision::Deny {
                reason: "deployment policy rejected target".to_string(),
            })
        } else {
            Ok(adk_core::AgentTransferDecision::Allow)
        }
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        self.root.run(ctx).await
    }
}

#[tokio::test]
async fn strict_root_rejects_peer_widening() {
    let billing: Arc<dyn Agent> =
        Arc::new(TransferAgent { name: "billing".to_string(), target: None });
    let technical: Arc<dyn Agent> =
        Arc::new(TransferAgent { name: "technical".to_string(), target: None });
    let root: Arc<dyn Agent> = Arc::new(StrictTransferRoot {
        root: TransferAgent {
            name: "supervisor".to_string(),
            target: Some("technical".to_string()),
        },
        children: vec![billing, technical],
        allowlists: std::collections::HashMap::from([(
            "supervisor".to_string(),
            vec!["billing".to_string()],
        )]),
        max_depth: 4,
        denied_target: None,
    });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(root)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("route"),
        )
        .await
        .unwrap();
    let mut error = None;
    while let Some(result) = stream.next().await {
        if let Err(value) = result {
            error = Some(value);
            break;
        }
    }
    let error = error.unwrap();
    assert_eq!(error.code, "agent.transfer.target_forbidden");
    assert!(error.to_string().contains("cannot hand off to 'technical'"));
}

#[tokio::test]
async fn strict_root_reports_handoff_depth_overflow() {
    let first: Arc<dyn Agent> =
        Arc::new(TransferAgent { name: "first".to_string(), target: Some("second".to_string()) });
    let second: Arc<dyn Agent> =
        Arc::new(TransferAgent { name: "second".to_string(), target: None });
    let root: Arc<dyn Agent> = Arc::new(StrictTransferRoot {
        root: TransferAgent { name: "supervisor".to_string(), target: Some("first".to_string()) },
        children: vec![first, second],
        allowlists: std::collections::HashMap::from([
            ("supervisor".to_string(), vec!["first".to_string()]),
            ("first".to_string(), vec!["second".to_string()]),
        ]),
        max_depth: 1,
        denied_target: None,
    });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(root)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("route"),
        )
        .await
        .unwrap();
    let mut error = None;
    while let Some(result) = stream.next().await {
        if let Err(value) = result {
            error = Some(value);
            break;
        }
    }
    let error = error.unwrap();
    assert_eq!(error.code, "agent.transfer.depth_exceeded");
    assert!(error.to_string().contains("maximum handoff depth 1 exceeded"));
}

#[tokio::test]
async fn runner_applies_async_transfer_governance_before_target_execution() {
    let target: Arc<dyn Agent> =
        Arc::new(TransferAgent { name: "billing".to_string(), target: None });
    let root: Arc<dyn Agent> = Arc::new(StrictTransferRoot {
        root: TransferAgent { name: "supervisor".to_string(), target: Some("billing".to_string()) },
        children: vec![target],
        allowlists: std::collections::HashMap::from([(
            "supervisor".to_string(),
            vec!["billing".to_string()],
        )]),
        max_depth: 4,
        denied_target: Some("billing".to_string()),
    });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(root)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("route"),
        )
        .await
        .unwrap();
    let mut error = None;
    while let Some(result) = stream.next().await {
        if let Err(value) = result {
            error = Some(value);
            break;
        }
    }
    let error = error.expect("governance must reject the transfer");
    assert_eq!(error.code, "agent.transfer.denied");
    assert!(error.to_string().contains("deployment policy rejected target"));
}

struct OrchestrationRootProbe {
    observed: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl Agent for OrchestrationRootProbe {
    fn name(&self) -> &str {
        "billing"
    }

    fn description(&self) -> &str {
        "checks root invocation propagation"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        self.observed.store(
            ctx.orchestration_root_invocation_id() != ctx.invocation_id(),
            std::sync::atomic::Ordering::SeqCst,
        );
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn runner_preserves_orchestration_root_across_handoffs() {
    let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let target: Arc<dyn Agent> = Arc::new(OrchestrationRootProbe { observed: observed.clone() });
    let root: Arc<dyn Agent> = Arc::new(StrictTransferRoot {
        root: TransferAgent { name: "supervisor".to_string(), target: Some("billing".to_string()) },
        children: vec![target],
        allowlists: std::collections::HashMap::from([(
            "supervisor".to_string(),
            vec!["billing".to_string()],
        )]),
        max_depth: 4,
        denied_target: None,
    });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(root)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("route"),
        )
        .await
        .unwrap();
    let results = stream.collect::<Vec<_>>().await;
    assert!(results.into_iter().all(|result| result.is_ok()));
    assert!(observed.load(std::sync::atomic::Ordering::SeqCst));
}

/// Session service whose history ends with an event from `last_author`.
struct HistorySessionService {
    last_author: String,
}

#[async_trait]
impl SessionService for HistorySessionService {
    async fn create(&self, _req: adk_session::CreateRequest) -> Result<Box<dyn Session>> {
        unimplemented!()
    }

    async fn get(&self, req: GetRequest) -> Result<Box<dyn Session>> {
        let mut event = Event::new("earlier-invocation");
        event.author = self.last_author.clone();
        event.llm_response.content = Some(Content::new("model").with_text("earlier answer"));
        Ok(Box::new(MockSession {
            id: req.session_id,
            app_name: req.app_name,
            user_id: req.user_id,
            events: MockEvents { events: vec![event] },
            state: MockState,
        }))
    }

    async fn list(&self, _req: adk_session::ListRequest) -> Result<Vec<Box<dyn Session>>> {
        Ok(vec![])
    }

    async fn delete(&self, _req: adk_session::DeleteRequest) -> Result<()> {
        Ok(())
    }

    async fn append_event(&self, _session_id: &str, _event: Event) -> Result<()> {
        Ok(())
    }
}

/// Transfer targets and parent agent seen by a probe agent.
type ObservedTargets = Arc<Mutex<Option<(Vec<String>, Option<String>)>>>;

/// Records the transfer targets and parent it is run with.
struct TransferTargetsProbe {
    name: String,
    observed: ObservedTargets,
}

#[async_trait]
impl Agent for TransferTargetsProbe {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "records its transfer targets"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let config = ctx.run_config();
        *self.observed.lock().unwrap() =
            Some((config.transfer_targets.clone(), config.parent_agent.clone()));
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn resumed_sub_agent_receives_parent_and_peer_transfer_targets() {
    let observed = Arc::new(Mutex::new(None));
    let resumed: Arc<dyn Agent> =
        Arc::new(TransferTargetsProbe { name: "billing".to_string(), observed: observed.clone() });
    let peer: Arc<dyn Agent> = Arc::new(MockAgent { name: "support".to_string() });
    let root: Arc<dyn Agent> = Arc::new(MockAgentWithSubs {
        name: "coordinator".to_string(),
        sub_agents: vec![resumed, peer],
    });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(root)
        .session_service(Arc::new(HistorySessionService { last_author: "billing".to_string() })
            as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("now something else"),
        )
        .await
        .unwrap();
    let results = stream.collect::<Vec<_>>().await;
    assert!(results.into_iter().all(|result| result.is_ok()));

    assert_eq!(
        observed.lock().unwrap().clone(),
        Some((
            vec!["coordinator".to_string(), "support".to_string()],
            Some("coordinator".to_string())
        ))
    );
}

#[test]
fn test_find_agent_in_tree() {
    let sub_agent: Arc<dyn Agent> = Arc::new(MockAgent { name: "sub_agent".to_string() });

    let root_agent: Arc<dyn Agent> = Arc::new(MockAgentWithSubs {
        name: "root".to_string(),
        sub_agents: vec![sub_agent.clone()],
    });

    // Find root
    let found = Runner::find_agent(&root_agent, "root");
    assert!(found.is_some());
    assert_eq!(found.unwrap().name(), "root");

    // Find sub-agent
    let found = Runner::find_agent(&root_agent, "sub_agent");
    assert!(found.is_some());
    assert_eq!(found.unwrap().name(), "sub_agent");

    // Not found
    let found = Runner::find_agent(&root_agent, "nonexistent");
    assert!(found.is_none());
}

#[tokio::test]
async fn test_find_agent_to_run_with_history() {
    let sub_agent: Arc<dyn Agent> = Arc::new(MockAgent { name: "assistant".to_string() });

    let root_with_subs: Arc<dyn Agent> = Arc::new(MockAgentWithSubs {
        name: "root".to_string(),
        sub_agents: vec![sub_agent.clone()],
    });

    // Session with assistant event
    let mut events = vec![];
    let mut event = adk_session::Event::new("inv-1");
    event.author = "assistant".to_string();
    events.push(event);

    let session = MockSession {
        id: "session1".to_string(),
        app_name: "test".to_string(),
        user_id: "user1".to_string(),
        events: MockEvents { events },
        state: MockState,
    };

    let agent = Runner::find_agent_to_run(&root_with_subs, &session);
    assert_eq!(agent.name(), "assistant");
}

#[tokio::test]
async fn test_find_agent_to_run_defaults_to_root() {
    let root_agent: Arc<dyn Agent> = Arc::new(MockAgent { name: "root".to_string() });

    // Empty session
    let session = MockSession {
        id: "session1".to_string(),
        app_name: "test".to_string(),
        user_id: "user1".to_string(),
        events: MockEvents { events: vec![] },
        state: MockState,
    };

    let agent = Runner::find_agent_to_run(&root_agent, &session);
    assert_eq!(agent.name(), "root");
}

#[tokio::test]
async fn test_find_agent_to_run_skips_user_events() {
    let root_agent: Arc<dyn Agent> = Arc::new(MockAgent { name: "root".to_string() });

    // Session with only user events
    let mut events = vec![];
    let mut event = adk_session::Event::new("inv-1");
    event.author = "user".to_string();
    events.push(event);

    let session = MockSession {
        id: "session1".to_string(),
        app_name: "test".to_string(),
        user_id: "user1".to_string(),
        events: MockEvents { events },
        state: MockState,
    };

    let agent = Runner::find_agent_to_run(&root_agent, &session);
    assert_eq!(agent.name(), "root");
}

// Mock agent with sub-agents
struct MockAgentWithSubs {
    name: String,
    sub_agents: Vec<Arc<dyn Agent>>,
}

#[async_trait]
impl Agent for MockAgentWithSubs {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Mock agent with subs"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &self.sub_agents
    }

    async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

// Mock workflow agent (parallel/sequential/loop-like) that does not participate
// in cross-turn transfer — mirrors the real workflow agents' override.
struct MockWorkflowAgent {
    name: String,
    sub_agents: Vec<Arc<dyn Agent>>,
}

#[async_trait]
impl Agent for MockWorkflowAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Mock workflow agent"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &self.sub_agents
    }

    fn supports_agent_transfer(&self) -> bool {
        false
    }

    async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

/// Regression test for #419: when a workflow agent's sub-agent responded on a
/// previous turn, the runner must resume the workflow *root* (so every
/// sub-agent runs again), not the single sub-agent that responded last.
#[tokio::test]
async fn test_find_agent_to_run_resumes_workflow_root_not_subagent() {
    let technical: Arc<dyn Agent> = Arc::new(MockAgent { name: "technical_analyst".to_string() });
    let business: Arc<dyn Agent> = Arc::new(MockAgent { name: "business_analyst".to_string() });
    let ux: Arc<dyn Agent> = Arc::new(MockAgent { name: "ux_analyst".to_string() });

    let root: Arc<dyn Agent> = Arc::new(MockWorkflowAgent {
        name: "multi_analyst".to_string(),
        sub_agents: vec![technical, business, ux],
    });

    // History: a user turn followed by one sub-agent (ux_analyst) responding.
    let mut events = vec![];
    let mut user_event = adk_session::Event::new("inv-1");
    user_event.author = "user".to_string();
    events.push(user_event);
    let mut sub_event = adk_session::Event::new("inv-1");
    sub_event.author = "ux_analyst".to_string();
    events.push(sub_event);

    let session = MockSession {
        id: "session1".to_string(),
        app_name: "test".to_string(),
        user_id: "user1".to_string(),
        events: MockEvents { events },
        state: MockState,
    };

    let agent = Runner::find_agent_to_run(&root, &session);
    assert_eq!(
        agent.name(),
        "multi_analyst",
        "workflow root must be resumed, not the last-responding sub-agent"
    );
}

struct EchoUserContentAgent;

#[async_trait]
impl Agent for EchoUserContentAgent {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Echoes current user content"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let input_text = ctx
            .user_content()
            .parts
            .iter()
            .find_map(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default();

        let mut event = Event::new(ctx.invocation_id());
        event.author = "echo".to_string();
        event.llm_response.content =
            Some(Content::new("model").with_text(format!("agent-saw:{input_text}")));

        let s = futures::stream::iter(vec![Ok(event)]);
        Ok(Box::pin(s))
    }
}

#[tokio::test]
async fn test_plugin_callback_order_and_mutation() {
    let call_order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let before_order = call_order.clone();
    let on_user_order = call_order.clone();
    let on_event_order = call_order.clone();
    let after_order = call_order.clone();

    let plugin = Plugin::new(PluginConfig {
        name: "test-plugin".to_string(),
        before_run: Some(Box::new(move |_ctx| {
            let before_order = before_order.clone();
            Box::pin(async move {
                before_order.lock().unwrap().push("before_run".to_string());
                Ok(None)
            })
        })),
        on_user_message: Some(Box::new(move |_ctx, mut content| {
            let on_user_order = on_user_order.clone();
            Box::pin(async move {
                on_user_order.lock().unwrap().push("on_user_message".to_string());
                if let Some(Part::Text { text }) = content.parts.first_mut() {
                    *text = format!("{text} [plugin]");
                }
                Ok(Some(content))
            })
        })),
        on_event: Some(Box::new(move |_ctx, mut event| {
            let on_event_order = on_event_order.clone();
            Box::pin(async move {
                on_event_order.lock().unwrap().push("on_event".to_string());
                if let Some(content) = &mut event.llm_response.content {
                    content.parts.push(Part::Text { text: "[event-mutated]".to_string() });
                }
                Ok(Some(event))
            })
        })),
        after_run: Some(Box::new(move |_ctx| {
            let after_order = after_order.clone();
            Box::pin(async move {
                after_order.lock().unwrap().push("after_run".to_string());
            })
        })),
        ..Default::default()
    });

    let runner = Runner::builder()
        .app_name("test_app")
        .agent(Arc::new(EchoUserContentAgent) as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .plugin_manager(Arc::new(PluginManager::new(vec![plugin])))
        .build()
        .unwrap();

    let content = Content::new("user").with_text("hello");
    let mut stream = runner
        .run(UserId::new("user123").unwrap(), SessionId::new("session456").unwrap(), content)
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }

    assert_eq!(
        call_order.lock().unwrap().clone(),
        vec!["before_run", "on_user_message", "on_event", "after_run"]
    );

    assert_eq!(events.len(), 1);
    let text_parts: Vec<String> = events[0]
        .llm_response
        .content
        .as_ref()
        .unwrap()
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert!(text_parts.iter().any(|t| t.contains("agent-saw:hello [plugin]")));
    assert!(text_parts.iter().any(|t| t == "[event-mutated]"));
}

#[tokio::test]
async fn test_plugin_error_propagates_from_on_user_message() {
    let plugin = Plugin::new(PluginConfig {
        name: "failing-plugin".to_string(),
        on_user_message: Some(Box::new(|_ctx, _content| {
            Box::pin(async move { Err(adk_core::AdkError::agent("boom")) })
        })),
        ..Default::default()
    });

    let runner = Runner::builder()
        .app_name("test_app")
        .agent(Arc::new(EchoUserContentAgent) as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .plugin_manager(Arc::new(PluginManager::new(vec![plugin])))
        .build()
        .unwrap();

    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("hello"),
        )
        .await
        .unwrap();

    let first = stream.next().await.expect("expected stream item");
    assert!(first.is_err());
}

#[cfg(feature = "skills")]
#[tokio::test]
async fn test_skill_injector_plugin_mutates_user_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join(".skills")).unwrap();
    fs::write(
        root.join(".skills/search.md"),
        "---\nname: search\ndescription: search repository code\ntags: [search, code]\n---\nUse `rg --files` then `rg <pattern>`.\n",
    )
    .unwrap();

    let injector = SkillInjector::from_root(
        root,
        SkillInjectorConfig {
            policy: SelectionPolicy { top_k: 1, min_score: 0.1, ..SelectionPolicy::default() },
            max_injected_chars: 500,
            ..SkillInjectorConfig::default()
        },
    )
    .unwrap();

    let plugin_manager = Arc::new(injector.build_plugin_manager("skills"));
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(Arc::new(EchoUserContentAgent) as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .plugin_manager(plugin_manager)
        .build()
        .unwrap();

    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("Please search this repository quickly"),
        )
        .await
        .unwrap();

    let first = stream.next().await.unwrap().unwrap();
    let text = first
        .llm_response
        .content
        .unwrap()
        .parts
        .iter()
        .find_map(|p| p.text())
        .unwrap()
        .to_string();

    assert!(text.contains("agent-saw:[skill:search]"));
    assert!(text.contains("Use `rg --files` then `rg <pattern>`."));
}

#[cfg(feature = "skills")]
#[tokio::test]
async fn test_runner_with_auto_skills_mutates_user_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join(".skills")).unwrap();
    fs::write(
        root.join(".skills/search.md"),
        "---\nname: search\ndescription: search repository code\ntags: [search, code]\n---\nUse `rg` first.\n",
    )
    .unwrap();

    let mut runner = Runner::builder()
        .app_name("test_app")
        .agent(Arc::new(EchoUserContentAgent) as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();
    runner
        .with_auto_skills_mut(
            root,
            SkillInjectorConfig {
                policy: SelectionPolicy { top_k: 1, min_score: 0.1, ..SelectionPolicy::default() },
                max_injected_chars: 500,
                ..SkillInjectorConfig::default()
            },
        )
        .unwrap();

    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("session456").unwrap(),
            Content::new("user").with_text("Please search this repository quickly"),
        )
        .await
        .unwrap();

    let first = stream.next().await.unwrap().unwrap();
    let text = first
        .llm_response
        .content
        .unwrap()
        .parts
        .iter()
        .find_map(|p| p.text())
        .unwrap()
        .to_string();

    assert!(text.contains("agent-saw:[skill:search]"));
    assert!(text.contains("Use `rg` first."));
}

#[test]
fn test_compute_transfer_context_for_sub_agent() {
    // Build a tree: root -> [sourcing_agent, ranking_agent, tailoring_agent]
    let sourcing: Arc<dyn Agent> = Arc::new(MockAgent { name: "sourcing_agent".to_string() });
    let ranking: Arc<dyn Agent> = Arc::new(MockAgent { name: "ranking_agent".to_string() });
    let tailoring: Arc<dyn Agent> = Arc::new(MockAgent { name: "tailoring_agent".to_string() });

    let root: Arc<dyn Agent> = Arc::new(MockAgentWithSubs {
        name: "coordinator".to_string(),
        sub_agents: vec![sourcing.clone(), ranking.clone(), tailoring.clone()],
    });

    // For sourcing_agent: parent=coordinator, peers=[ranking_agent, tailoring_agent]
    let (parent, peers) = Runner::compute_transfer_context(&root, "sourcing_agent");
    assert_eq!(parent, Some("coordinator".to_string()));
    assert_eq!(peers.len(), 2);
    assert!(peers.contains(&"ranking_agent".to_string()));
    assert!(peers.contains(&"tailoring_agent".to_string()));
    assert!(!peers.contains(&"sourcing_agent".to_string()));
}

#[test]
fn test_compute_transfer_context_for_root() {
    let root: Arc<dyn Agent> = Arc::new(MockAgent { name: "root".to_string() });

    // Root has no parent or peers
    let (parent, peers) = Runner::compute_transfer_context(&root, "root");
    assert_eq!(parent, None);
    assert!(peers.is_empty());
}

#[test]
fn test_compute_transfer_context_not_found() {
    let root: Arc<dyn Agent> = Arc::new(MockAgent { name: "root".to_string() });

    // Agent not in tree
    let (parent, peers) = Runner::compute_transfer_context(&root, "nonexistent");
    assert_eq!(parent, None);
    assert!(peers.is_empty());
}

#[test]
fn test_compute_transfer_context_nested() {
    // Build: root -> [mid] -> [leaf_a, leaf_b]
    let leaf_a: Arc<dyn Agent> = Arc::new(MockAgent { name: "leaf_a".to_string() });
    let leaf_b: Arc<dyn Agent> = Arc::new(MockAgent { name: "leaf_b".to_string() });
    let mid: Arc<dyn Agent> = Arc::new(MockAgentWithSubs {
        name: "mid".to_string(),
        sub_agents: vec![leaf_a.clone(), leaf_b.clone()],
    });
    let root: Arc<dyn Agent> =
        Arc::new(MockAgentWithSubs { name: "root".to_string(), sub_agents: vec![mid.clone()] });

    // leaf_a's parent is mid, peer is leaf_b
    let (parent, peers) = Runner::compute_transfer_context(&root, "leaf_a");
    assert_eq!(parent, Some("mid".to_string()));
    assert_eq!(peers, vec!["leaf_b".to_string()]);

    // mid's parent is root, no peers
    let (parent, peers) = Runner::compute_transfer_context(&root, "mid");
    assert_eq!(parent, Some("root".to_string()));
    assert!(peers.is_empty());
}

struct InterruptedHistoryAgent {
    call_persisted: Arc<tokio::sync::Notify>,
    captured_history: Arc<Mutex<Option<Vec<Content>>>>,
}

#[async_trait]
impl Agent for InterruptedHistoryAgent {
    fn name(&self) -> &str {
        "interrupted-history"
    }

    fn description(&self) -> &str {
        "Captures history after an interrupted tool call"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let is_first =
            ctx.user_content().parts.iter().filter_map(Part::text).any(|text| text == "first");
        if !is_first {
            *self.captured_history.lock().unwrap_or_else(|error| error.into_inner()) =
                Some(ctx.session().conversation_history());
            return Ok(Box::pin(futures::stream::empty()));
        }

        let invocation_id = ctx.invocation_id().to_string();
        let call_persisted = self.call_persisted.clone();
        Ok(Box::pin(async_stream::stream! {
            let mut call = Event::new(&invocation_id);
            call.author = "interrupted-history".to_string();
            call.llm_response.content = Some(Content {
                role: "model".to_string(),
                parts: vec![Part::FunctionCall {
                    name: "slow_tool".to_string(),
                    args: serde_json::json!({}),
                    id: Some("call-1".to_string()),
                    thought_signature: None,
                }],
            });
            yield Ok(call);

            call_persisted.notify_one();
            futures::future::pending::<()>().await;
        }))
    }
}

#[tokio::test]
async fn interrupted_run_answers_its_in_flight_call_with_an_unknown_outcome() {
    let session_service = Arc::new(InMemorySessionService::new());
    session_service
        .create(adk_session::CreateRequest {
            app_name: "test_app".to_string(),
            user_id: "user123".to_string(),
            session_id: Some("interrupted-history".to_string()),
            state: Default::default(),
        })
        .await
        .unwrap();

    let call_persisted = Arc::new(tokio::sync::Notify::new());
    let captured_history = Arc::new(Mutex::new(None));
    let agent = Arc::new(InterruptedHistoryAgent {
        call_persisted: call_persisted.clone(),
        captured_history: captured_history.clone(),
    });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(agent as Arc<dyn Agent>)
        .session_service(session_service as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let first = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("interrupted-history").unwrap(),
            Content::new("user").with_text("first"),
        )
        .await
        .unwrap();
    let first_task = tokio::spawn(async move {
        let mut first = first;
        while let Some(result) = first.next().await {
            result.unwrap();
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), call_persisted.notified())
        .await
        .expect("the first invocation must persist its tool call");

    assert!(runner.interrupt("interrupted-history"));
    tokio::time::timeout(std::time::Duration::from_secs(2), first_task)
        .await
        .expect("the interrupted invocation must stop promptly")
        .unwrap();

    let mut second = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("interrupted-history").unwrap(),
            Content::new("user").with_text("second"),
        )
        .await
        .unwrap();
    while let Some(result) = second.next().await {
        result.unwrap();
    }

    let history = captured_history
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .expect("the second invocation must capture history");
    // The call stays visible and is answered exactly once, so the model knows the
    // tool may have taken effect instead of the call silently disappearing.
    let roles: Vec<&str> = history.iter().map(|content| content.role.as_str()).collect();
    assert_eq!(roles, ["user", "model", "function", "user"]);
    let responses: Vec<_> = history
        .iter()
        .flat_map(|content| &content.parts)
        .filter_map(|part| match part {
            Part::FunctionResponse { function_response, id, .. } => Some((
                id.clone(),
                function_response.name.clone(),
                function_response.response.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(responses.len(), 1);
    let (id, name, response) = &responses[0];
    assert_eq!(id.as_deref(), Some("call-1"));
    assert_eq!(name, "slow_tool");
    assert!(adk_core::is_outcome_unknown(response), "{response}");
}

// Agent that emits events in a loop until cancelled or `max_ticks` is reached.
// Used to validate cooperative cancellation (issue #402): it honors
// `ctx.is_cancelled()` between ticks, and the runner's cancellation race
// interrupts the in-flight await.
struct CancellableLoopAgent {
    max_ticks: usize,
}

#[async_trait]
impl Agent for CancellableLoopAgent {
    fn name(&self) -> &str {
        "cancellable-loop"
    }

    fn description(&self) -> &str {
        "Emits events until cancelled or max_ticks reached"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let max_ticks = self.max_ticks;
        let stream = futures::stream::unfold((0usize, ctx), move |(i, ctx)| async move {
            // Stop before starting another tick if cancelled (Part 1/2 analog).
            if i >= max_ticks || ctx.is_cancelled() {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            if ctx.is_cancelled() {
                return None;
            }
            let mut event = Event::new(ctx.invocation_id());
            event.author = "cancellable-loop".to_string();
            event.llm_response.content = Some(Content::new("model").with_text(format!("tick-{i}")));
            Some((Ok(event), (i + 1, ctx)))
        });
        Ok(Box::pin(stream))
    }
}

#[tokio::test]
async fn test_runner_interrupt_stops_agent_stream() {
    // Issue #402: Runner::interrupt() must stop a long-running agent promptly
    // rather than letting it run to natural completion.
    let agent = Arc::new(CancellableLoopAgent { max_ticks: 1000 });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(agent as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let session_id = "cancel-session";
    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new(session_id).unwrap(),
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap();

    // Ensure the agent is actually running (received at least one event).
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("first event should arrive within timeout");
    assert!(first.is_some(), "expected at least one event before interrupt");

    // Interrupt the running agent.
    let interrupted = runner.interrupt(session_id);
    assert!(interrupted, "interrupt() should find the active session");

    // The stream must terminate promptly and well before max_ticks.
    let mut extra = 0usize;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await {
            Ok(Some(_)) => {
                extra += 1;
                assert!(extra < 50, "stream kept producing events after interrupt");
            }
            Ok(None) => break, // stream ended — cancellation was honored
            Err(_) => panic!("stream did not terminate after interrupt (timed out)"),
        }
    }
}

#[tokio::test]
async fn test_runner_runs_to_completion_without_interrupt() {
    // Control case: without interrupt, the same agent runs to completion.
    let agent = Arc::new(CancellableLoopAgent { max_ticks: 3 });
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(agent as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("normal-session").unwrap(),
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap();

    let mut count = 0usize;
    while let Some(result) = stream.next().await {
        result.unwrap();
        count += 1;
    }
    assert_eq!(count, 3, "agent should emit exactly max_ticks events when not interrupted");
}

// ── Global cancellation token ──────────────────────────────────────────

fn runner_with_global_token(
    agent: Arc<dyn Agent>,
    global: tokio_util::sync::CancellationToken,
) -> Runner {
    Runner::builder()
        .app_name("test_app")
        .agent(agent)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .cancellation_token(global)
        .build()
        .unwrap()
}

#[tokio::test]
async fn global_cancellation_token_leaves_no_task_behind_per_run() {
    let global = tokio_util::sync::CancellationToken::new();
    let runner = runner_with_global_token(
        Arc::new(MockAgent { name: "test_agent".to_string() }),
        global.clone(),
    );
    let metrics = tokio::runtime::Handle::current().metrics();
    let baseline = metrics.num_alive_tasks();

    for run in 0..5 {
        let mut stream = runner
            .run(
                UserId::new("user123").unwrap(),
                SessionId::new(format!("session-{run}")).unwrap(),
                Content::new("user").with_text("go"),
            )
            .await
            .unwrap();
        while let Some(result) = stream.next().await {
            result.unwrap();
        }
    }
    tokio::task::yield_now().await;

    assert_eq!(metrics.num_alive_tasks(), baseline, "a completed run must not leave tasks behind");
    assert_eq!(runner.active_runs(), Vec::new());
    assert!(!global.is_cancelled());
}

#[tokio::test]
async fn global_cancellation_token_stops_an_in_flight_run() {
    let global = tokio_util::sync::CancellationToken::new();
    let runner = runner_with_global_token(
        Arc::new(CancellableLoopAgent { max_ticks: 1000 }),
        global.clone(),
    );
    let mut stream = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("global-cancel").unwrap(),
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("first event should arrive within timeout");
    assert!(first.is_some(), "expected at least one event before cancellation");

    global.cancel();

    let remaining = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut count = 0usize;
        while stream.next().await.is_some() {
            count += 1;
        }
        count
    })
    .await
    .expect("stream should terminate after the global token is cancelled");
    assert!(remaining < 50, "stream kept producing events after cancellation");
}

#[tokio::test]
async fn interrupt_with_a_global_token_cancels_only_the_target_run() {
    let global = tokio_util::sync::CancellationToken::new();
    let runner =
        runner_with_global_token(Arc::new(CancellableLoopAgent { max_ticks: 3 }), global.clone());
    let mut interrupted = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("interrupted").unwrap(),
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), interrupted.next())
        .await
        .expect("first event should arrive within timeout");
    assert!(first.is_some(), "expected at least one event before interrupt");

    assert!(runner.interrupt("interrupted"));
    while interrupted.next().await.is_some() {}
    assert!(!global.is_cancelled(), "interrupting one run must not cancel the global token");

    let mut next = runner
        .run(
            UserId::new("user123").unwrap(),
            SessionId::new("next").unwrap(),
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap();
    let mut count = 0usize;
    while let Some(result) = next.next().await {
        result.unwrap();
        count += 1;
    }
    assert_eq!(count, 3, "a later run must not inherit the interrupted run's cancellation");
}

// ── Durable stores ─────────────────────────────────────────────────────

/// The durable stores one run's config carried.
type SeenStores = (
    Option<Arc<dyn adk_core::ActionLedger>>,
    Option<Arc<dyn adk_core::ApprovalStore>>,
    Option<Arc<dyn adk_core::SpendLedger>>,
);

/// Records the durable stores each run's config carries.
#[derive(Default)]
struct StoreCapturingAgent {
    seen: Mutex<Vec<SeenStores>>,
}

#[async_trait]
impl Agent for StoreCapturingAgent {
    fn name(&self) -> &str {
        "store_capturing_agent"
    }

    fn description(&self) -> &str {
        "Records the durable stores in its run config"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let config = ctx.run_config();
        self.seen.lock().unwrap().push((
            config.action_ledger.clone(),
            config.approval_store.clone(),
            config.spend_ledger.clone(),
        ));
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn runner_installs_its_durable_stores_on_runs_that_carry_none() {
    let agent = Arc::new(StoreCapturingAgent::default());
    let actions: Arc<dyn adk_core::ActionLedger> = Arc::new(adk_core::InMemoryActionLedger::new());
    let approvals: Arc<dyn adk_core::ApprovalStore> =
        Arc::new(adk_core::InMemoryApprovalStore::new());
    let spend: Arc<dyn adk_core::SpendLedger> = Arc::new(adk_core::InMemorySpendLedger::default());
    let runner = Runner::builder()
        .app_name("test_app")
        .agent(agent.clone() as Arc<dyn Agent>)
        .session_service(Arc::new(MockSessionService) as Arc<dyn SessionService>)
        .action_ledger(actions.clone())
        .approval_store(approvals.clone())
        .spend_ledger(spend.clone())
        .build()
        .unwrap();

    let run_own = adk_core::RunConfig::builder()
        .action_ledger(Arc::new(adk_core::InMemoryActionLedger::new()))
        .build();
    let own_ledger = run_own.action_ledger.clone().unwrap();
    for config in [None, Some(run_own)] {
        let mut stream = runner
            .run_with_config(
                UserId::new("user123").unwrap(),
                SessionId::new("stores-session").unwrap(),
                Content::new("user").with_text("go"),
                config,
            )
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    }

    let seen = agent.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let (action, approval, spent) = &seen[0];
    assert!(Arc::ptr_eq(action.as_ref().unwrap(), &actions), "runner's action ledger");
    assert!(Arc::ptr_eq(approval.as_ref().unwrap(), &approvals), "runner's approval store");
    assert!(Arc::ptr_eq(spent.as_ref().unwrap(), &spend), "runner's spend ledger");
    let (action, approval, _) = &seen[1];
    assert!(Arc::ptr_eq(action.as_ref().unwrap(), &own_ledger), "a run's own ledger is kept");
    assert!(Arc::ptr_eq(approval.as_ref().unwrap(), &approvals), "missing stores are filled");
}

/// An agent with a description and children, for walking agent trees.
struct TreeAgent {
    name: &'static str,
    description: &'static str,
    children: Vec<Arc<dyn Agent>>,
}

#[async_trait]
impl Agent for TreeAgent {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        self.description
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &self.children
    }

    async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[test]
fn transfer_targets_are_described_from_the_agent_tree() {
    let leaf = |name, description| -> Arc<dyn Agent> {
        Arc::new(TreeAgent { name, description, children: Vec::new() })
    };
    let root: Arc<dyn Agent> = Arc::new(TreeAgent {
        name: "root",
        description: "Routes requests.",
        children: vec![
            leaf("billing", "Invoices and refunds."),
            Arc::new(TreeAgent {
                name: "support",
                description: "Account problems.",
                children: vec![leaf("silent", "  ")],
            }),
        ],
    });

    let names = ["root", "support", "silent", "absent"].map(String::from);
    let described = Runner::describe_agents(&root, &names);
    assert_eq!(described.len(), 2, "{described:?}");
    assert_eq!(described["root"], "Routes requests.");
    assert_eq!(described["support"], "Account problems.");
    assert!(Runner::describe_agents(&root, &[]).is_empty());
}

#[tokio::test]
async fn a_run_on_a_session_that_was_never_created_names_the_call_that_creates_it() {
    let runner = Runner::builder()
        .app_name("support")
        .agent(Arc::new(MockAgent { name: "assistant".to_string() }))
        .session_service(Arc::new(InMemorySessionService::new()))
        .build()
        .unwrap();

    let mut events =
        runner.run_str("alice", "s-1", Content::new("user").with_text("Hi")).await.unwrap();
    let error = events.next().await.unwrap().unwrap_err();

    assert_eq!(error.code, "session.not_found");
    assert!(
        error.message.starts_with(
            "session 's-1' was not found for app 'support' and user 'alice'; a run does not create \
             its session, so call `SessionService::create`"
        ),
        "{}",
        error.message
    );
    assert!(events.next().await.is_none());
}
