use crate::{
    AdkError, Content, ErrorCategory, ErrorComponent, InvocationContext, Result, RunConfig,
    event::Event,
};
use async_trait::async_trait;
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;

/// The error code the default [`Agent::screen_late_tool_result`] returns: the agent does not
/// say how it screens a late tool result, so the result is refused.
pub const LATE_RESULT_NOT_SCREENED_CODE: &str = "agent.deliver_tool_result.not_screened";

/// A pinned, boxed stream of [`Event`] results emitted by an agent during execution.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Event>> + Send>>;

/// What kind of agent an agent is, as [`Agent::profile`] reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentKind {
    /// An agent that calls a model (`LlmAgent`).
    Llm,
    /// Runs its sub-agents one after another (`SequentialAgent`).
    Sequential,
    /// Runs its sub-agents at the same time (`ParallelAgent`).
    Parallel,
    /// Runs its sub-agents in a loop (`LoopAgent`), at most `max_iterations` times when set.
    Loop {
        /// The most iterations the loop runs; `None` for no limit.
        max_iterations: Option<u32>,
    },
    /// Any other agent.
    #[default]
    Custom,
}

/// A tool an agent offers, as [`Agent::profile`] reports it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolProfile {
    /// The tool's name.
    pub name: String,
    /// What the tool does.
    pub description: String,
}

/// What an agent tells callers about itself when they list its skills, such as an A2A
/// agent card ([`Agent::profile`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentProfile {
    /// The kind of agent.
    pub kind: AgentKind,
    /// The agent's fixed instruction, when it has one.
    pub instruction: Option<String>,
    /// The agent's fixed global instruction, when it has one.
    pub global_instruction: Option<String>,
    /// The tools the agent always offers, in declaration order.
    pub tools: Vec<ToolProfile>,
}

/// Runtime composition features an [`Agent`] can consume or enforce.
///
/// The declaration is intentionally separate from an agent's domain-specific
/// skills. It lets portable composition validate that a coordinator can accept
/// invocation-scoped tools, emit governed transfers, and participate in safe
/// resume before execution starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    /// The agent consumes [`RunConfig::runtime_toolsets`].
    pub runtime_tools: bool,
    /// The agent can emit agent-to-agent transfer actions.
    pub handoff: bool,
    /// Runtime-injected tools can use exact-call confirmation policy.
    pub relationship_confirmation: bool,
    /// The agent can safely resume an unresolved operation from a durable checkpoint.
    pub checkpoint_resume: bool,
    /// The agent observes invocation shared state when it is supplied.
    pub shared_state: bool,
    /// The agent forwards cancellation and authenticated request metadata.
    pub invocation_metadata: bool,
}

/// Primary interaction pattern exposed by an [`Agent`].
///
/// This describes how a runtime should present the agent, not how the agent is
/// composed. Teams and workflows therefore retain their existing agent
/// primitives while a realtime implementation can advertise audio-oriented
/// interaction to generic servers and user interfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AgentInteractionMode {
    /// A bounded request produces a bounded stream of response events.
    #[default]
    RequestResponse,
    /// A long-lived bidirectional session may emit audio and transcript events.
    Realtime,
}

/// Portable description of a member in an agent composition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTopologyMember {
    /// Stable member name used by the runtime.
    pub name: String,
    /// Human-readable member purpose.
    pub description: String,
    /// Whether this member receives the initial request.
    pub coordinator: bool,
    /// Runtime capabilities declared by the bound member.
    pub capabilities: AgentCapabilities,
}

/// Control-flow semantics for one portable composition relationship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentRelationshipKind {
    /// Deterministic workflow control flows from the source node to the target node.
    Flow,
    /// Invoke the target and return its result to the caller.
    Delegate,
    /// Transfer active control to the target.
    Handoff,
}

/// One exact directed relationship in a portable agent composition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTopologyRelationship {
    /// Calling or transferring member.
    pub from: String,
    /// Exact target member.
    pub to: String,
    /// Relationship execution semantics.
    pub kind: AgentRelationshipKind,
}

/// Portable topology metadata for a composed agent root.
///
/// The metadata is deliberately execution-provider neutral. Runtimes and user
/// interfaces can inspect a composition without depending on a concrete team,
/// graph, workflow, or model implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTopology {
    /// Stable executable root name.
    pub root: String,
    /// Member that receives the initial request.
    pub coordinator: String,
    /// Members bound to the composition.
    pub members: Vec<AgentTopologyMember>,
    /// Exact directed relationships between members.
    pub relationships: Vec<AgentTopologyRelationship>,
}

/// One proposed agent-to-agent transfer presented to a composite root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTransferRequest {
    /// Root invocation that owns the transfer chain.
    pub invocation_id: String,
    /// Member requesting the transfer.
    pub from: String,
    /// Proposed target member.
    pub to: String,
    /// One-based transfer depth if the transfer is accepted.
    pub depth: u32,
}

/// Result of asynchronous transfer governance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "decision")]
pub enum AgentTransferDecision {
    /// Accept the exact proposed target.
    Allow,
    /// Reject the transfer with an auditable reason.
    Deny {
        /// Human-readable policy reason.
        reason: String,
    },
}

/// The fundamental trait for all ADK agents.
///
/// Every agent — whether a simple LLM wrapper, a multi-step workflow, or a
/// composite orchestrator — implements this trait. The runtime invokes
/// [`run`](Self::run) with an [`InvocationContext`] and consumes the returned
/// [`EventStream`].
#[async_trait]
pub trait Agent: Send + Sync {
    /// Returns the unique name of this agent.
    fn name(&self) -> &str;
    /// Returns a human-readable description of this agent's purpose.
    fn description(&self) -> &str;
    /// Returns the child agents managed by this agent.
    fn sub_agents(&self) -> &[Arc<dyn Agent>];

    /// Returns the agent's primary interaction pattern.
    ///
    /// Existing agents remain request/response by default. Realtime agents
    /// override this without introducing a new atomic agent kind or changing
    /// composition semantics.
    fn interaction_mode(&self) -> AgentInteractionMode {
        AgentInteractionMode::RequestResponse
    }

    /// Whether this agent participates in LLM-driven agent transfer and may be
    /// resumed directly across conversation turns.
    ///
    /// When a session persists across turns, the runner inspects history to
    /// decide which agent should handle the next user message. LLM-based and
    /// custom agents return the default `true`, so the runner can hand a new
    /// turn back to whichever agent responded last.
    ///
    /// Deterministic workflow agents (sequential, parallel, loop, conditional)
    /// override this to return `false`. Their sub-agents must not be resumed
    /// individually: doing so would skip the workflow's other sub-agents on
    /// subsequent turns. Returning `false` makes the runner resume the workflow
    /// root instead, so every sub-agent runs again on each turn.
    fn supports_agent_transfer(&self) -> bool {
        true
    }

    /// Declares the execution-plane capabilities this agent supports.
    ///
    /// The default remains compatible with existing custom agents: transfer,
    /// shared-state, cancellation, and request metadata follow the established
    /// [`Agent`] and [`InvocationContext`] contracts. Runtime tool injection and
    /// exact-call relationship confirmation are opt-in because an implementation
    /// must actively consume those facilities.
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            runtime_tools: false,
            handoff: self.supports_agent_transfer(),
            relationship_confirmation: false,
            checkpoint_resume: false,
            shared_state: true,
            invocation_metadata: true,
        }
    }

    /// Cancels `task_id`, a task this agent started on another agent, for `acting`: the
    /// task that waited on it was cancelled, so the input it waits for will never come.
    ///
    /// The default does nothing: only an agent that starts tasks elsewhere, such as an A2A
    /// remote agent, has any to cancel.
    ///
    /// # Errors
    ///
    /// Returns an error when the other agent cannot be reached or refuses the cancel.
    async fn cancel_remote_task(
        &self,
        _task_id: &str,
        _acting: &crate::ActingContext,
    ) -> Result<()> {
        Ok(())
    }

    /// What the agent tells callers about itself when they list its skills, such as an A2A
    /// agent card: its kind, its fixed instructions and its tools.
    ///
    /// The default is a [`AgentKind::Custom`] agent with nothing more to say. `LlmAgent`
    /// and the workflow agents describe themselves.
    fn profile(&self) -> AgentProfile {
        AgentProfile::default()
    }

    /// Returns portable composition metadata when this agent owns an explicit topology.
    ///
    /// Leaf agents and legacy composites return `None`. The default keeps this
    /// additive API backward compatible for existing [`Agent`] implementations.
    fn topology(&self) -> Option<AgentTopology> {
        None
    }

    /// Applies agent-composition policy to a run before the runtime creates the
    /// invocation context for `agent_name`.
    ///
    /// Composite agents can use this hook to inject invocation-scoped tools,
    /// constrain transfer targets, or tighten depth and concurrency limits.
    /// The default is a no-op, preserving the behavior of existing agents.
    fn configure_run(&self, _agent_name: &str, _config: &mut RunConfig) {}

    /// Returns the exact handoff targets allowed for `agent_name`, when this
    /// agent owns an explicit transfer topology.
    ///
    /// `None` asks the runtime to retain its legacy parent/peer discovery.
    /// `Some(vec![])` explicitly forbids handoff from the named agent.
    fn transfer_targets_for(&self, _agent_name: &str) -> Option<Vec<String>> {
        None
    }

    /// Whether transfer-policy violations should fail the run.
    ///
    /// Legacy agent trees return `false`, so missing targets and exceeded depth
    /// retain their historical warn-and-stop behavior. Validated composites
    /// return `true` to make topology violations observable errors.
    fn strict_transfer_policy(&self) -> bool {
        false
    }

    /// Applies asynchronous policy to an otherwise valid transfer.
    ///
    /// Runner calls this after exact target validation and before control moves
    /// to the target. Ordinary agents allow transfers, preserving legacy
    /// behavior; validated composites can attach authorization, lifecycle hooks,
    /// audit logging, or other policy without teaching Runner their schema.
    async fn govern_transfer(
        &self,
        _request: &AgentTransferRequest,
    ) -> Result<AgentTransferDecision> {
        Ok(AgentTransferDecision::Allow)
    }

    /// Whether this agent may hand control back to the agent that lists it as a sub-agent.
    ///
    /// The runner checks every transfer an agent's events request, whether its model or one
    /// of its tools set [`EventActions::transfer_to_agent`](crate::EventActions), against the
    /// agents it may transfer to: its sub-agents, its parent when this returns `true`, and
    /// its parent's other sub-agents when
    /// [`allows_transfer_to_peers`](Self::allows_transfer_to_peers) returns `true`. Defaults
    /// to `true`.
    fn allows_transfer_to_parent(&self) -> bool {
        true
    }

    /// Whether this agent may hand control to the other sub-agents of its parent.
    ///
    /// See [`allows_transfer_to_parent`](Self::allows_transfer_to_parent). Defaults to `true`.
    fn allows_transfer_to_peers(&self) -> bool {
        true
    }

    /// Releases the resources this agent and its sub-agents hold, such as toolset
    /// connections.
    ///
    /// `adk_runner::Runner::close` calls this on its root agent when the application shuts
    /// down. The default closes each of [`sub_agents`](Self::sub_agents); an agent that owns
    /// toolsets or plugins closes them, then its sub-agents.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{Agent, EventStream, InvocationContext, Result};
    /// use async_trait::async_trait;
    /// use std::sync::Arc;
    ///
    /// struct Indexer {
    ///     connection: tokio::sync::Mutex<Option<String>>,
    /// }
    ///
    /// #[async_trait]
    /// impl Agent for Indexer {
    ///     fn name(&self) -> &str {
    ///         "indexer"
    ///     }
    ///
    ///     fn description(&self) -> &str {
    ///         "indexes documents"
    ///     }
    ///
    ///     fn sub_agents(&self) -> &[Arc<dyn Agent>] {
    ///         &[]
    ///     }
    ///
    ///     async fn close(&self) {
    ///         self.connection.lock().await.take();
    ///     }
    ///
    ///     async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
    ///         Ok(Box::pin(futures::stream::empty()))
    ///     }
    /// }
    /// ```
    async fn close(&self) {
        for agent in self.sub_agents() {
            agent.close().await;
        }
    }

    /// Readies what this agent's first turn would otherwise start, such as its model's
    /// connection and its toolsets' servers, so the turn starts without that wait.
    ///
    /// `adk_runner::Runner::prewarm` calls this on its root agent. It sends no prompt and
    /// runs no tool. The default prewarms each of [`sub_agents`](Self::sub_agents); an agent
    /// that owns a model or toolsets readies them, then its sub-agents.
    ///
    /// # Errors
    ///
    /// Returns the first error a model or toolset gave; a turn would meet the same error.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{Agent, EventStream, InvocationContext, Result};
    /// use async_trait::async_trait;
    /// use std::sync::Arc;
    ///
    /// struct Leaf;
    ///
    /// #[async_trait]
    /// impl Agent for Leaf {
    ///     fn name(&self) -> &str {
    ///         "leaf"
    ///     }
    ///     fn description(&self) -> &str {
    ///         "does nothing"
    ///     }
    ///     fn sub_agents(&self) -> &[Arc<dyn Agent>] {
    ///         &[]
    ///     }
    ///     async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
    ///         Ok(Box::pin(futures::stream::empty()))
    ///     }
    /// }
    ///
    /// # futures::executor::block_on(async {
    /// Leaf.prewarm().await?;
    /// # Ok::<(), adk_core::AdkError>(())
    /// # }).unwrap();
    /// ```
    async fn prewarm(&self) -> Result<()> {
        for agent in self.sub_agents() {
            agent.prewarm().await?;
        }
        Ok(())
    }

    /// Screens a user message with the input guardrails of this agent and of every agent
    /// below it.
    ///
    /// The runner calls this on its root agent before it saves a user message, and saves
    /// only what it returns, so the session and every later model request hold only the
    /// screened message. It also screens, before any model call, a saved user message that
    /// carries no [`EventActions::input_screened`](crate::EventActions::input_screened)
    /// marker. `Ok(None)` means no agent in the tree screens input; `Ok(Some(content))` is
    /// the screened message, transformed when a guardrail redacts it.
    ///
    /// The default screens the message with each of [`sub_agents`](Self::sub_agents) in
    /// order. An agent with input guardrails applies its own first, then its sub-agents'.
    /// An agent that wraps another agent without listing it in `sub_agents` delegates to it.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{Agent, Content, EventStream, InvocationContext, Result};
    /// use async_trait::async_trait;
    /// use std::sync::Arc;
    ///
    /// /// Runs `inner` without listing it as a sub-agent.
    /// struct Wrapper {
    ///     inner: Arc<dyn Agent>,
    /// }
    ///
    /// #[async_trait]
    /// impl Agent for Wrapper {
    ///     fn name(&self) -> &str {
    ///         "wrapper"
    ///     }
    ///
    ///     fn description(&self) -> &str {
    ///         "runs its inner agent"
    ///     }
    ///
    ///     fn sub_agents(&self) -> &[Arc<dyn Agent>] {
    ///         &[]
    ///     }
    ///
    ///     async fn screen_user_input(&self, content: &Content) -> Result<Option<Content>> {
    ///         self.inner.screen_user_input(content).await
    ///     }
    ///
    ///     async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
    ///         self.inner.run(ctx).await
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the guardrail's error when it blocks the message, which is then neither
    /// saved nor sent to a model.
    async fn screen_user_input(&self, content: &Content) -> Result<Option<Content>> {
        screen_user_input_with(self.sub_agents(), content).await
    }

    /// Screens the late result of a long-running tool call this agent made before the runner
    /// saves it ([`Runner::deliver_tool_result`](https://docs.rs/adk-runner)), as the agent
    /// screens a tool result it receives in a run.
    ///
    /// Returns the result to deliver: `result`, a revision of it, or
    /// [`result_blocked_response`](crate::result_blocked_response) when a guardrail withholds
    /// it. `LlmAgent` applies its tool guardrails. An agent that wraps another delegates to it,
    /// and an agent that records pending calls itself and has no guardrail returns `Ok(result)`.
    ///
    /// The default refuses the result, so an agent that hides the one that made the call cannot
    /// deliver a result no guardrail has seen.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{Agent, EventStream, InvocationContext, Result, async_trait};
    /// use serde_json::{Value, json};
    /// use std::sync::Arc;
    ///
    /// struct Redacting;
    ///
    /// #[async_trait]
    /// impl Agent for Redacting {
    ///     fn name(&self) -> &str {
    ///         "redacting"
    ///     }
    ///     fn description(&self) -> &str {
    ///         "drops account numbers from late results"
    ///     }
    ///     fn sub_agents(&self) -> &[Arc<dyn Agent>] {
    ///         &[]
    ///     }
    ///     async fn screen_late_tool_result(
    ///         &self,
    ///         _tool: &str,
    ///         _args: &Value,
    ///         mut result: Value,
    ///     ) -> Result<Value> {
    ///         if let Some(fields) = result.as_object_mut() {
    ///             fields.remove("account");
    ///         }
    ///         Ok(result)
    ///     }
    ///     async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
    ///         unimplemented!()
    ///     }
    /// }
    ///
    /// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
    /// let late = json!({ "status": "paid", "account": "12345678" });
    /// let screened = Redacting.screen_late_tool_result("pay", &json!({}), late).await.unwrap();
    /// assert_eq!(screened, json!({ "status": "paid" }));
    /// # });
    /// ```
    ///
    /// # Errors
    ///
    /// The default returns [`LATE_RESULT_NOT_SCREENED_CODE`]. The runner saves nothing then, so
    /// the call stays pending.
    async fn screen_late_tool_result(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        result: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let _ = (args, result);
        Err(AdkError::new(
            ErrorComponent::Agent,
            ErrorCategory::Unsupported,
            LATE_RESULT_NOT_SCREENED_CODE,
            format!(
                "agent '{}' does not screen late tool results, so the result of '{tool_name}' is \
                 not delivered; implement Agent::screen_late_tool_result, delegating to the agent \
                 that made the call, or returning the result when no guardrail applies",
                self.name()
            ),
        ))
    }

    /// Executes the agent and returns a stream of events.
    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream>;
}

/// Screens a user message with each agent's [`Agent::screen_user_input`] in order, each
/// agent receiving the previous agent's output.
///
/// Returns `Ok(None)` when none of the agents screens input. An [`Agent`] with its own
/// input guardrails calls this on its sub-agents after applying them.
///
/// # Example
///
/// ```rust
/// use adk_core::{Agent, Content, screen_user_input_with};
/// use std::sync::Arc;
///
/// # async fn demo() -> adk_core::Result<()> {
/// let agents: Vec<Arc<dyn Agent>> = Vec::new();
/// let message = Content::new("user").with_text("hello");
/// assert!(screen_user_input_with(&agents, &message).await?.is_none());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns the first error an agent returns, which is a guardrail blocking the message.
pub async fn screen_user_input_with(
    agents: &[Arc<dyn Agent>],
    content: &Content,
) -> Result<Option<Content>> {
    let mut screened: Option<Content> = None;
    for agent in agents {
        if let Some(next) = agent.screen_user_input(screened.as_ref().unwrap_or(content)).await? {
            screened = Some(next);
        }
    }
    Ok(screened)
}

/// A validated context containing engineered instructions and resolved tool instances.
///
/// This structure serves as the "Atomic Unit of Capability" for an agent. It guarantees
/// that the agent's cognitive frame (the instructions telling it what it can do) is
/// perfectly aligned with its physical capabilities (the binary tool instances bound
/// to the session).
///
/// By using `ResolvedContext`, the framework eliminates "Phantom Tool" hallucinations,
/// where an agent tries to call a tool that was mentioned in its prompt but never
/// actually registered in the runtime.
#[derive(Clone)]
pub struct ResolvedContext {
    /// The engineered system instruction.
    pub system_instruction: String,
    /// The resolved, executable tools.
    pub active_tools: Vec<Arc<dyn crate::Tool>>,
}

impl std::fmt::Debug for ResolvedContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedContext")
            .field("system_instruction_len", &self.system_instruction.len())
            .field("active_tools_count", &self.active_tools.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, ReadonlyContext, RunConfig};
    use async_stream::stream;

    struct TestAgent {
        name: String,
    }

    use crate::{CallbackContext, Session, State};
    use std::collections::HashMap;

    struct MockState;
    impl State for MockState {
        fn get(&self, _key: &str) -> Option<serde_json::Value> {
            None
        }
        fn set(&mut self, _key: String, _value: serde_json::Value) {}
        fn all(&self) -> HashMap<String, serde_json::Value> {
            HashMap::new()
        }
    }

    struct MockSession;
    impl Session for MockSession {
        fn id(&self) -> &str {
            "session"
        }
        fn app_name(&self) -> &str {
            "app"
        }
        fn user_id(&self) -> &str {
            "user"
        }
        fn state(&self) -> &dyn State {
            &MockState
        }
        fn conversation_history(&self) -> Vec<Content> {
            Vec::new()
        }
    }

    #[allow(dead_code)]
    struct TestContext {
        content: Content,
        config: RunConfig,
        session: MockSession,
    }

    #[allow(dead_code)]
    impl TestContext {
        fn new() -> Self {
            Self {
                content: Content::new("user"),
                config: RunConfig::default(),
                session: MockSession,
            }
        }
    }

    #[async_trait]
    impl ReadonlyContext for TestContext {
        fn invocation_id(&self) -> &str {
            "test"
        }
        fn agent_name(&self) -> &str {
            "test"
        }
        fn user_id(&self) -> &str {
            "user"
        }
        fn app_name(&self) -> &str {
            "app"
        }
        fn session_id(&self) -> &str {
            "session"
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &Content {
            &self.content
        }
    }

    #[async_trait]
    impl CallbackContext for TestContext {
        fn artifacts(&self) -> Option<Arc<dyn crate::Artifacts>> {
            None
        }
    }

    #[async_trait]
    impl InvocationContext for TestContext {
        fn agent(&self) -> Arc<dyn Agent> {
            unimplemented!()
        }
        fn memory(&self) -> Option<Arc<dyn crate::Memory>> {
            None
        }
        fn session(&self) -> &dyn Session {
            &self.session
        }
        fn run_config(&self) -> &RunConfig {
            &self.config
        }
        fn end_invocation(&self) {}
        fn ended(&self) -> bool {
            false
        }
    }

    #[async_trait]
    impl Agent for TestAgent {
        fn name(&self) -> &str {
            &self.name
        }

        fn description(&self) -> &str {
            "test agent"
        }

        fn sub_agents(&self) -> &[Arc<dyn Agent>] {
            &[]
        }

        async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
            let s = stream! {
                yield Ok(Event::new("test"));
            };
            Ok(Box::pin(s))
        }
    }

    #[test]
    fn test_agent_trait() {
        let agent = TestAgent { name: "test".to_string() };
        assert_eq!(agent.name(), "test");
        assert_eq!(agent.description(), "test agent");
        assert!(agent.capabilities().handoff);
        assert!(!agent.capabilities().runtime_tools);
        assert_eq!(agent.interaction_mode(), AgentInteractionMode::RequestResponse);
        assert_eq!(agent.topology(), None);
    }

    #[tokio::test]
    async fn default_transfer_governance_is_backward_compatible() {
        let agent = TestAgent { name: "test".to_string() };
        let request = AgentTransferRequest {
            invocation_id: "inv-1".to_string(),
            from: "test".to_string(),
            to: "peer".to_string(),
            depth: 1,
        };
        assert_eq!(agent.govern_transfer(&request).await.unwrap(), AgentTransferDecision::Allow);
    }
}
