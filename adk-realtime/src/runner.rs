//! RealtimeRunner for integrating realtime sessions with agents.
//!
//! This module provides the bridge between realtime audio sessions and
//! the ADK agent framework, handling tool execution and event routing.

use crate::config::{RealtimeConfig, SessionUpdateConfig, ToolDefinition};
use crate::dispatch::{Dispatched, Dispatches};
use crate::error::{RealtimeError, Result};
use crate::events::{ServerEvent, ToolCall, ToolResponse};
use crate::follow_up::FollowUp;
use crate::metering::{RealtimePricing, ResponseMeter};
use crate::model::BoxedModel;
use crate::playback::{Cut, Playback};
use crate::session::ContextMutationOutcome;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::RwLock;

/// How long a realtime tool may run before its call is answered with a timeout error.
pub const DEFAULT_REALTIME_TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// How often a session update that needs a new connection is attempted before it is dropped.
const MAX_RESUMPTION_ATTEMPTS: u8 = 3;

/// The wait before a failed reconnection is attempted again, times the failures so far.
const RESUMPTION_BACKOFF: std::time::Duration = std::time::Duration::from_millis(250);

/// What a tool call may take besides the tool itself once nothing reads the provider any more:
/// its ledger record, its callbacks and its screen.
const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long the end of a session waits for one of its tools to finish. A timeout of
/// `Duration::MAX`, which stands for none, stays that.
pub(crate) fn drain_limit(tool_timeout: std::time::Duration) -> std::time::Duration {
    tool_timeout.saturating_add(DRAIN_GRACE)
}

/// The tool calls [`RealtimeRunner::run`] has under way.
type RunningTools<'a> =
    futures::stream::FuturesUnordered<futures::future::BoxFuture<'a, Result<()>>>;

/// The agent a realtime runner governs and meters its tool calls under unless
/// [`RealtimeRunnerBuilder::agent_name`] names another; `IntegratedRealtimeRunner` also
/// authors its held-call events with it, where [`adk_core::held_tool_calls`] finds them.
pub const DEFAULT_REALTIME_AGENT_NAME: &str = "realtime";

/// [`ToolOrigin::source`](adk_core::ToolOrigin::source) of a native handler registered on a
/// [`RealtimeRunner`] with [`RealtimeRunnerBuilder::tool`].
///
/// A governed call to the handler carries this source and a digest of the handler's
/// [`ToolDefinition`] ([`ToolDefinition::handler_origin`]), so an approval of the call never
/// authorizes a [`Tool`](adk_core::Tool) of the same name and stops applying when the
/// handler's description or parameters change.
pub const REALTIME_HANDLER_ORIGIN: &str = "realtime";

/// Runs `screen` on `result`, returning the result to deliver — the
/// [`result_blocked_response`](adk_core::result_blocked_response) that replaces a withheld one —
/// and whether the screen withheld it, which sets the answer's
/// [`ToolResultStatus`](adk_core::ToolResultStatus).
pub(crate) async fn screen_result(
    screen: &dyn adk_core::ToolResultScreen,
    name: &str,
    args: &serde_json::Value,
    result: serde_json::Value,
) -> (serde_json::Value, bool) {
    match screen.screen_result(name, args, &result).await {
        Ok(screened) => (screened, false),
        Err(reason) => {
            // The reason can describe the result, so it goes to the model, not the log.
            tracing::warn!(tool.name = %name, "tool result withheld by its screen");
            (adk_core::result_blocked_response(name, &reason), true)
        }
    }
}

/// Parses a provider's tool-call arguments.
///
/// Empty arguments are an empty object. Anything that is not a JSON object is refused,
/// so a malformed call is answered with an error instead of running with `{}`.
pub(crate) fn parse_tool_arguments(
    arguments: &str,
) -> std::result::Result<serde_json::Value, String> {
    if arguments.trim().is_empty() {
        return Ok(serde_json::Value::Object(Default::default()));
    }
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(value @ serde_json::Value::Object(_)) => Ok(value),
        Ok(_) => Err("its arguments are not a JSON object".to_string()),
        Err(error) => Err(format!("its arguments are not valid JSON ({error})")),
    }
}

/// The user a runner built without [`RealtimeRunnerBuilder::tool_governance`] governs its
/// calls for.
const DEFAULT_REALTIME_USER: &str = "anonymous";

/// The run-wide governance a runner applies to every tool call it dispatches.
#[derive(Clone)]
pub(crate) struct ToolGovernance {
    pub(crate) config: adk_core::RunConfig,
    pub(crate) scope: adk_core::ApprovalScope,
}

/// Whether a call held for a decision can be decided later: the run records it in an
/// approval store or submits it to an approval service.
pub(crate) fn holds_reach_an_approver(config: &adk_core::RunConfig) -> bool {
    config.approval_store.is_some() || config.approval_service.is_some()
}

/// Splits a governed outcome into the [`ToolAuthorization`](adk_core::ToolAuthorization) a
/// realtime runner answers by and, for a held call, its confirmation-pending response with
/// the approval window it was held under ([`adk_core::confirmation_pending_response_until`]).
///
/// A call returned unmade or not made now is a refusal with its note or reason: a realtime
/// session has no turn to retry it in, so the model reads it as an error.
pub(crate) fn held_answer(
    outcome: adk_core::ToolGateOutcome,
) -> (adk_core::ToolAuthorization, Option<serde_json::Value>) {
    let held = match &outcome {
        adk_core::ToolGateOutcome::Pending { reason, expires_at, .. } => {
            Some(adk_core::confirmation_pending_response_until(reason.clone(), *expires_at))
        }
        _ => None,
    };
    (outcome.into_authorization(), held)
}

/// The answer to a call that needs a person's approval when nothing can ask anyone for it:
/// the call is refused, in words the model can speak to the user.
pub(crate) fn no_approver_refusal(name: &str, reason: &str) -> String {
    tracing::warn!(
        tool.name = %name,
        "tool call needs approval but the run has no approval store, approval service, or \
         confirmation handler to decide it; refused. Configure one through tool_governance"
    );
    format!(
        "{reason}. Nobody can approve it in this session, so it was not run. Tell the user it \
         needs a person's approval and do not call it again."
    )
}

/// Internal state machine tracking the resumability status of the RealtimeRunner.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum RunnerState {
    /// Runner is ready to accept transport resumption immediately.
    #[default]
    Idle,
    /// Model is currently generating a response; tearing down the connection would corrupt context.
    Generating,
    /// A tool is currently executing; teardown would cause tool loss.
    ExecutingTool,
    /// A context mutation was queued while the runner was busy, and must be executed once Idle.
    ///
    /// **Provider Context:** This state is only utilized by providers that do *not* support
    /// native mid-flight mutability (e.g., Gemini Live), requiring a physical transport teardown
    /// and rebuild (Phantom Reconnect). Providers like OpenAI natively apply `session.update`
    /// frames instantly and will never enter this queued state.
    ///
    /// **Queue Policy:** The runner keeps only one pending resumption. If a new session update
    /// arrives while a resumption is already pending, the previous pending resumption is replaced.
    /// This is intentional: pending session updates represent desired end state, not an ordered
    /// command queue. The policy is last write wins.
    PendingResumption {
        /// The new configuration to apply on reconnection.
        config: Box<crate::config::RealtimeConfig>,
        /// An optional message to inject immediately after resumption.
        bridge_message: Option<String>,
        /// Number of failed reconnection attempts for this mutation.
        attempts: u8,
    },
}

/// Handler for tool/function calls from the realtime model.
#[async_trait]
pub trait ToolHandler: Send + Sync {
    /// Execute a tool call and return the result.
    async fn execute(&self, call: &ToolCall) -> Result<serde_json::Value>;
}

/// A simple function-based tool handler.
pub struct FnToolHandler<F>
where
    F: Fn(&ToolCall) -> Result<serde_json::Value> + Send + Sync,
{
    handler: F,
}

impl<F> FnToolHandler<F>
where
    F: Fn(&ToolCall) -> Result<serde_json::Value> + Send + Sync,
{
    /// Create a new function-based tool handler.
    pub fn new(handler: F) -> Self {
        Self { handler }
    }
}

#[async_trait]
impl<F> ToolHandler for FnToolHandler<F>
where
    F: Fn(&ToolCall) -> Result<serde_json::Value> + Send + Sync,
{
    async fn execute(&self, call: &ToolCall) -> Result<serde_json::Value> {
        (self.handler)(call)
    }
}

/// Async function-based tool handler.
#[allow(dead_code)]
pub struct AsyncToolHandler<F, Fut>
where
    F: Fn(ToolCall) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<serde_json::Value>> + Send,
{
    handler: F,
}

impl<F, Fut> AsyncToolHandler<F, Fut>
where
    F: Fn(ToolCall) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<serde_json::Value>> + Send,
{
    /// Create a new async tool handler.
    pub fn new(handler: F) -> Self {
        Self { handler }
    }
}

/// Event handler for processing realtime events.
#[async_trait]
pub trait EventHandler: Send + Sync {
    /// Called when an audio delta is received (raw PCM bytes).
    async fn on_audio(&self, _audio: &[u8], _item_id: &str) -> Result<()> {
        Ok(())
    }

    /// Called when a text delta is received.
    async fn on_text(&self, _text: &str, _item_id: &str) -> Result<()> {
        Ok(())
    }

    /// Called when a transcript delta is received.
    async fn on_transcript(&self, _transcript: &str, _item_id: &str) -> Result<()> {
        Ok(())
    }

    /// Called when speech is detected.
    async fn on_speech_started(&self, _audio_start_ms: u64) -> Result<()> {
        Ok(())
    }

    /// Called when speech ends.
    async fn on_speech_stopped(&self, _audio_end_ms: u64) -> Result<()> {
        Ok(())
    }

    /// Called when a response completes.
    async fn on_response_done(&self) -> Result<()> {
        Ok(())
    }

    /// Called when the provider transport ends and [`RealtimeRunner::run`] is returning.
    ///
    /// The runner does **not** reconnect automatically. Reconnection is deliberate: it
    /// requires deciding what context to replay and, on Gemini, whether a resumption token
    /// is still valid. Without this hook `run` returned `Ok(())` on transport loss, which a
    /// caller could not tell apart from a graceful [`RealtimeRunner::close`]. Opting in to
    /// recovery (`RealtimeRunnerBuilder::recovery`, `recovery` feature) reconnects providers
    /// that can resume a session; this hook then runs only when recovery stops.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// async fn on_disconnect(&self) -> adk_realtime::Result<()> {
    ///     tracing::warn!("realtime transport ended; reconnecting");
    ///     self.reconnect.notify_one();
    ///     Ok(())
    /// }
    /// ```
    async fn on_disconnect(&self) -> Result<()> {
        Ok(())
    }

    /// Called on any error.
    async fn on_error(&self, _error: &RealtimeError) -> Result<()> {
        Ok(())
    }
}

/// Default no-op event handler.
#[derive(Debug, Clone, Default)]
pub struct NoOpEventHandler;

#[async_trait]
impl EventHandler for NoOpEventHandler {}

/// Whether `error` says the transport is gone. A tool result it could not carry is no failure
/// of its own: the event stream reports how the session ended.
pub(crate) fn transport_lost(error: &RealtimeError) -> bool {
    matches!(
        error,
        RealtimeError::ConnectionError(_)
            | RealtimeError::NotConnected
            | RealtimeError::SessionClosed
    )
}

/// The outcome of sending a tool result or asking for its answer: a session that is gone is no
/// failure of the call, and the event stream reports how it ended.
fn delivered(sent: Result<()>) -> Result<()> {
    match sent {
        Err(error) if transport_lost(&error) => {
            tracing::warn!(error.kind = error.kind(), "a tool result could not be delivered");
            Ok(())
        }
        sent => sent,
    }
}

/// A tool call the run loop still has to dispatch.
#[derive(Debug, Clone)]
struct PendingToolCall {
    call_id: String,
    name: String,
    arguments: String,
}

/// Configuration for the RealtimeRunner.
#[derive(Clone)]
pub struct RunnerConfig {
    /// Whether to automatically execute tool calls.
    pub auto_execute_tools: bool,
    /// Whether to automatically send tool responses.
    pub auto_respond_tools: bool,
    /// Maximum concurrent tool executions. Native handlers on [`RealtimeRunner`] declare no
    /// flags and run beside each other up to this bound, so set it to 1 when they must not.
    /// An ADK tool on `IntegratedRealtimeRunner` runs beside others only where
    /// [`adk_core::tool_may_overlap`] allows it; every other call there runs alone.
    pub max_concurrent_tools: usize,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self { auto_execute_tools: true, auto_respond_tools: true, max_concurrent_tools: 4 }
    }
}

/// Builder for RealtimeRunner.
pub struct RealtimeRunnerBuilder {
    model: Option<BoxedModel>,
    config: RealtimeConfig,
    runner_config: RunnerConfig,
    tools: HashMap<String, (ToolDefinition, Arc<dyn ToolHandler>)>,
    /// The first name registered twice; `build` rejects it.
    duplicate_tool: Option<String>,
    event_handler: Option<Arc<dyn EventHandler>>,
    governance: Option<ToolGovernance>,
    control: Option<adk_core::GovernanceControl>,
    confirmation: adk_core::ToolConfirmationPolicy,
    tool_timeout: std::time::Duration,
    tool_result_screen: Option<Arc<dyn adk_core::ToolResultScreen>>,
    expose_tool_error_messages: bool,
    pricing: Option<RealtimePricing>,
    agent_name: String,
    /// Opt-in session recovery; `None` keeps the manual-reconnect contract.
    #[cfg(feature = "recovery")]
    recovery: Option<(crate::recovery::RecoveryPolicy, Arc<dyn crate::recovery::RealtimeRecovery>)>,
}

impl Default for RealtimeRunnerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl RealtimeRunnerBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self {
            model: None,
            config: RealtimeConfig::default(),
            runner_config: RunnerConfig::default(),
            tools: HashMap::new(),
            duplicate_tool: None,
            event_handler: None,
            governance: None,
            control: None,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            tool_timeout: DEFAULT_REALTIME_TOOL_TIMEOUT,
            tool_result_screen: None,
            expose_tool_error_messages: false,
            pricing: None,
            agent_name: DEFAULT_REALTIME_AGENT_NAME.to_string(),
            #[cfg(feature = "recovery")]
            recovery: None,
        }
    }

    /// Recovers the session through `hook` within `policy` when its transport is lost or the
    /// provider asks for a rotation (`recovery` feature). Without it the runner does not
    /// reconnect, as [`EventHandler::on_disconnect`] describes.
    ///
    /// The runner's meter, spend cap, tool governance and kill switch sit above the
    /// supervised session, so a recovery neither resets them nor re-authorizes a call in
    /// flight; a frozen kill switch also stops recovery.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::sync::Arc;
    ///
    /// use adk_realtime::recovery::{RealtimeRecovery, RecoveryPolicy};
    /// use adk_realtime::{BoxedModel, RealtimeRunner};
    ///
    /// fn supervised(model: BoxedModel, hook: Arc<dyn RealtimeRecovery>) -> RealtimeRunner {
    ///     RealtimeRunner::builder()
    ///         .model(model)
    ///         .recovery(RecoveryPolicy::new(), hook)
    ///         .build()
    ///         .expect("a model is set")
    /// }
    /// ```
    #[cfg(feature = "recovery")]
    pub fn recovery(
        mut self,
        policy: crate::recovery::RecoveryPolicy,
        hook: Arc<dyn crate::recovery::RealtimeRecovery>,
    ) -> Self {
        self.recovery = Some((policy, hook));
        self
    }

    /// Names the agent every tool call is governed and metered under: the gate's agent
    /// name, the acting agent of each call's fingerprint and audit record, and the agent in
    /// the spend key. Defaults to [`DEFAULT_REALTIME_AGENT_NAME`]. A surface that runs an
    /// existing agent's tools over a realtime session sets that agent's name, so the
    /// agent's tool policy recognises its own tools (spec 3.1 §7.17).
    pub fn agent_name(mut self, name: impl Into<String>) -> Self {
        self.agent_name = name.into();
        self
    }

    /// Prices each response's reported usage, so the cost committed in the run's spend
    /// ledger is the usage's price rather than the run's per-call estimate. Metering needs
    /// [`tool_governance`](Self::tool_governance) with a `spend_ledger`.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_realtime::metering::RealtimePricing;
    ///
    /// let runner = RealtimeRunner::builder()
    ///     .model(model)
    ///     .tool_governance(config, scope)
    ///     .realtime_pricing(RealtimePricing {
    ///         input_audio_micro_usd_per_million: 32_000_000,
    ///         output_audio_micro_usd_per_million: 64_000_000,
    ///         ..RealtimePricing::default()
    ///     })
    ///     .build()?;
    /// ```
    pub fn realtime_pricing(mut self, pricing: RealtimePricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// Governs every tool call this runner dispatches with `config`, under `scope`.
    ///
    /// The config's `tool_policy`, `governance` kill switches, confirmation handler,
    /// approvals, and approval store apply exactly as they do to an agent run, through
    /// [`adk_core::authorize_tool_call`]. A call held for confirmation is answered with a
    /// confirmation-pending response that records its approval window, and recorded in the
    /// approval store under `scope`. A frozen kill switch ends
    /// [`run`](RealtimeRunner::run) with an error.
    ///
    /// Without it, every call still takes the governed path, under `RunConfig::default()`
    /// for the user `anonymous` in app `realtime`: no tool policy, so a call runs unless the
    /// runner's kill switch ([`RealtimeRunner::governance`]) is frozen or the call needs
    /// confirmation ([`require_tool_confirmation`](Self::require_tool_confirmation)), which
    /// nobody can then give, so the call is refused.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_core::{ApprovalScope, DeclarativePolicy, RunConfig};
    ///
    /// let runner = RealtimeRunner::builder()
    ///     .model(model)
    ///     .tool_governance(
    ///         RunConfig::builder()
    ///             .tool_policy(Arc::new(DeclarativePolicy::builder().allow("get_weather").build()))
    ///             .build(),
    ///         ApprovalScope::new("voice", "user-1", "call-42"),
    ///     )
    ///     .build()?;
    /// ```
    pub fn tool_governance(
        mut self,
        config: adk_core::RunConfig,
        scope: adk_core::ApprovalScope,
    ) -> Self {
        self.governance = Some(ToolGovernance { config, scope });
        self
    }

    /// Attaches `control` as this runner's kill switch, so one control freezes this runner
    /// together with the others it is attached to, as `Runner::builder().governance(control)`
    /// does. Without it the runner creates its own; either way
    /// [`RealtimeRunner::governance`] returns it, and every tool call is checked against it
    /// and against the controls of the [`tool_governance`](Self::tool_governance) config.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::GovernanceControl;
    /// use adk_realtime::RealtimeRunner;
    /// use adk_realtime::model::BoxedModel;
    ///
    /// fn build(model: BoxedModel, control: GovernanceControl) -> adk_realtime::Result<RealtimeRunner> {
    ///     RealtimeRunner::builder().model(model).governance(control).build()
    /// }
    /// ```
    pub fn governance(mut self, control: adk_core::GovernanceControl) -> Self {
        self.control = Some(control);
        self
    }

    /// Sets which tools need a person's approval before they run, as
    /// `LlmAgentBuilder::tool_confirmation_policy` does. A call that needs one is decided by
    /// the governance config's confirmation handler, approvals, or approval store; with none
    /// of them it is refused rather than run.
    pub fn tool_confirmation_policy(mut self, policy: adk_core::ToolConfirmationPolicy) -> Self {
        self.confirmation = policy;
        self
    }

    /// Requires a person's approval before `tool_name` runs. See
    /// [`tool_confirmation_policy`](Self::tool_confirmation_policy).
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::config::ToolDefinition;
    /// use adk_realtime::model::BoxedModel;
    /// use adk_realtime::RealtimeRunner;
    ///
    /// fn build(model: BoxedModel) -> adk_realtime::Result<RealtimeRunner> {
    ///     RealtimeRunner::builder()
    ///         .model(model)
    ///         .tool_fn(ToolDefinition::new("refund"), |_call| Ok(serde_json::json!({ "ok": true })))
    ///         .require_tool_confirmation("refund")
    ///         .build()
    /// }
    /// ```
    pub fn require_tool_confirmation(mut self, tool_name: impl Into<String>) -> Self {
        self.confirmation = self.confirmation.with_tool(tool_name);
        self
    }

    /// Requires a person's approval before every tool call. See
    /// [`tool_confirmation_policy`](Self::tool_confirmation_policy).
    pub fn require_tool_confirmation_for_all(mut self) -> Self {
        self.confirmation = adk_core::ToolConfirmationPolicy::Always;
        self
    }

    /// Sets how long a tool may run before its call is answered with a timeout error.
    /// Defaults to [`DEFAULT_REALTIME_TOOL_TIMEOUT`].
    pub fn tool_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.tool_timeout = timeout;
        self
    }

    /// Screens every tool result before it is sent to the model.
    ///
    /// The screen sees each handler's result, or its error response, before
    /// `function_call_output` is sent. A result the screen rewrites is sent rewritten; a result it
    /// withholds, or that it cannot decide on (`Err`), is replaced by
    /// [`result_blocked_response`](adk_core::result_blocked_response), so the runner fails
    /// closed. `adk-guardrail`'s `ToolGuardrailSet` is a screen.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_guardrail::{PiiRedactor, ResultTextGuardrail, ToolGuardrailSet};
    ///
    /// let runner = RealtimeRunner::builder()
    ///     .model(model)
    ///     .tool_fn(ToolDefinition::new("lookup_order"), lookup_order)
    ///     .tool_result_screen(Arc::new(
    ///         ToolGuardrailSet::new().with(ResultTextGuardrail::new(PiiRedactor::new())),
    ///     ))
    ///     .build()?;
    /// ```
    pub fn tool_result_screen(mut self, screen: Arc<dyn adk_core::ToolResultScreen>) -> Self {
        self.tool_result_screen = Some(screen);
        self
    }

    /// Sends the full message of a handler's error to the model.
    ///
    /// By default a handler that fails is answered with `tool '<name>' failed` only, because
    /// the message can quote credentials, internal hosts, or upstream bodies, and the output is
    /// sent to the provider and can be spoken to the user. Timeouts and policy refusals keep
    /// their message.
    pub fn expose_tool_error_messages(mut self, expose: bool) -> Self {
        self.expose_tool_error_messages = expose;
        self
    }

    /// Set the realtime model.
    pub fn model(mut self, model: BoxedModel) -> Self {
        self.model = Some(model);
        self
    }

    /// Set the session configuration.
    pub fn config(mut self, config: RealtimeConfig) -> Self {
        self.config = config;
        self
    }

    /// Set the runner configuration.
    pub fn runner_config(mut self, config: RunnerConfig) -> Self {
        self.runner_config = config;
        self
    }

    /// Set the system instruction.
    pub fn instruction(mut self, instruction: impl Into<String>) -> Self {
        self.config.instruction = Some(instruction.into());
        self
    }

    /// Set the voice.
    pub fn voice(mut self, voice: impl Into<String>) -> Self {
        self.config.voice = Some(voice.into());
        self
    }

    /// Register a tool with its handler.
    ///
    /// Each tool needs a name of its own: [`build`](Self::build) fails when two
    /// share one.
    pub fn tool(self, definition: ToolDefinition, handler: impl ToolHandler + 'static) -> Self {
        self.tool_arc(definition, Arc::new(handler))
    }

    /// Register a tool with a sync function handler.
    pub fn tool_fn<F>(self, definition: ToolDefinition, handler: F) -> Self
    where
        F: Fn(&ToolCall) -> Result<serde_json::Value> + Send + Sync + 'static,
    {
        self.tool(definition, FnToolHandler::new(handler))
    }

    /// Register a tool with an `Arc<dyn ToolHandler>` directly.
    ///
    /// This is useful when you already have a shared handler and want to avoid
    /// an extra `Arc` wrapping that the `tool()` method would perform.
    pub fn tool_arc(mut self, definition: ToolDefinition, handler: Arc<dyn ToolHandler>) -> Self {
        let name = definition.name.clone();
        if self.tools.insert(name.clone(), (definition, handler)).is_some() {
            self.duplicate_tool.get_or_insert(name);
        }
        self
    }

    /// Set the event handler.
    pub fn event_handler(mut self, handler: impl EventHandler + 'static) -> Self {
        self.event_handler = Some(Arc::new(handler));
        self
    }

    /// Set the event handler from an `Arc<dyn EventHandler>` directly.
    ///
    /// This is useful when you already have a shared handler and want to avoid
    /// an extra `Arc` wrapping that the `event_handler()` method would perform.
    pub fn event_handler_arc(mut self, handler: Arc<dyn EventHandler>) -> Self {
        self.event_handler = Some(handler);
        self
    }

    /// Build the runner (does not connect yet).
    ///
    /// # Errors
    ///
    /// Returns a config error when no model was set or when two tools were
    /// registered under one name.
    pub fn build(self) -> Result<RealtimeRunner> {
        let model = self.model.ok_or_else(|| RealtimeError::config("Model is required"))?;
        if let Some(name) = self.duplicate_tool {
            return Err(RealtimeError::config(format!(
                "two tools are registered as '{name}'; the model calls tools by name, so only \
                 one could ever run. Rename one of them or register it once."
            )));
        }

        // Add tool definitions to config
        let mut config = self.config;
        if !self.tools.is_empty() {
            let tool_defs: Vec<ToolDefinition> =
                self.tools.values().map(|(def, _)| def.clone()).collect();
            config.tools = Some(tool_defs);
        }

        let max_concurrent_tools = self.runner_config.max_concurrent_tools.max(1);

        // Every call takes the governed path; without a configuration of its own the runner
        // governs under the defaults, as an agent under a default `Runner` is governed.
        let mut governance = self.governance.unwrap_or_else(|| ToolGovernance {
            config: adk_core::RunConfig::default(),
            scope: adk_core::ApprovalScope::new(
                DEFAULT_REALTIME_AGENT_NAME,
                DEFAULT_REALTIME_USER,
                format!("realtime-{}", uuid::Uuid::new_v4().simple()),
            ),
        });
        let control = self.control.unwrap_or_default();
        if !governance.config.governance.iter().any(|existing| existing.same_as(&control)) {
            governance.config.governance.push(control.clone());
        }

        #[cfg(feature = "recovery")]
        let (model, recovery) = match self.recovery {
            Some((policy, hook)) => {
                let supervised = governance.config.governance.iter().cloned().fold(
                    crate::recovery::RecoveringModel::new(model, hook, policy),
                    crate::recovery::RecoveringModel::with_governance,
                );
                let handle = supervised.handle();
                (Arc::new(supervised) as BoxedModel, Some(handle))
            }
            None => (model, None),
        };

        // Every response is metered in the run's spend ledger, as `LlmAgent` meters a call.
        let meter = ResponseMeter::for_run(
            &governance.config,
            &governance.scope.app_name,
            &self.agent_name,
            model.model_id(),
            self.pricing,
        );

        let playback = parking_lot::Mutex::new(Playback::new(config.output_audio_format));
        let follow_up = FollowUp::new(!model.answers_on_its_own());

        Ok(RealtimeRunner {
            model,
            config: Arc::new(RwLock::new(config)),
            runner_config: self.runner_config,
            tools: self.tools,
            event_handler: self.event_handler.unwrap_or_else(|| Arc::new(NoOpEventHandler)),
            session: Arc::new(RwLock::new(None)),
            state: Arc::new(RwLock::new(RunnerState::Idle)),
            swap: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            dispatches: Dispatches::new(max_concurrent_tools, follow_up),
            answer_awaited: tokio::sync::Notify::new(),
            playback,
            governance,
            control,
            confirmation: self.confirmation,
            tool_timeout: self.tool_timeout,
            tool_result_screen: self.tool_result_screen,
            expose_tool_error_messages: self.expose_tool_error_messages,
            meter,
            agent_name: self.agent_name,
            #[cfg(feature = "recovery")]
            recovery,
        })
    }
}

/// A runner that manages a realtime session with tool execution.
///
/// RealtimeRunner provides a high-level interface for:
/// - Connecting to realtime providers
/// - Automatically executing tool calls
/// - Routing events to handlers
/// - Managing the session lifecycle
///
/// # Example
///
/// ```rust,ignore
/// use adk_realtime::{RealtimeRunner, RealtimeConfig, ToolDefinition};
/// use adk_realtime::openai::OpenAIRealtimeModel;
///
/// #[tokio::main]
/// async fn main() -> Result<()> {
///     let model = OpenAIRealtimeModel::new(api_key, "gpt-realtime-2.1");
///
///     let runner = RealtimeRunner::builder()
///         .model(Box::new(model))
///         .instruction("You are a helpful voice assistant.")
///         .voice("alloy")
///         .tool_fn(
///             ToolDefinition::new("get_weather")
///                 .with_description("Get weather for a location"),
///             |call| {
///                 Ok(serde_json::json!({"temperature": 72, "condition": "sunny"}))
///             }
///         )
///         .build()?;
///
///     runner.connect().await?;
///     runner.run().await?;
///
///     Ok(())
/// }
/// ```
pub struct RealtimeRunner {
    model: BoxedModel,
    config: Arc<RwLock<RealtimeConfig>>,
    runner_config: RunnerConfig,
    tools: HashMap<String, (ToolDefinition, Arc<dyn ToolHandler>)>,
    event_handler: Arc<dyn EventHandler>,
    session: Arc<RwLock<Option<Arc<dyn crate::session::RealtimeSession>>>>,
    state: Arc<RwLock<RunnerState>>,
    /// Held from the moment a swap takes the old session out until the new one is in, so a
    /// reader that finds no session waits for it.
    swap: tokio::sync::Mutex<()>,
    /// Set by [`close`](Self::close), so a reconnection under way does not outlive it.
    closed: AtomicBool,
    /// The tool calls under way, up to [`RunnerConfig::max_concurrent_tools`] at once, and the
    /// response their results owe.
    dispatches: Arc<Dispatches>,
    /// Signalled when a session update is queued or an answer is awaited; see
    /// [`answer_overdue`](Self::answer_overdue).
    answer_awaited: tokio::sync::Notify,
    /// What the user has heard of the model's speech.
    playback: parking_lot::Mutex<Playback>,
    /// Policy, kill switches, and confirmation applied to every dispatched call.
    governance: ToolGovernance,
    /// The runner's own kill switch, also among `governance.config.governance`.
    control: adk_core::GovernanceControl,
    /// The tools that need a person's approval before they run.
    confirmation: adk_core::ToolConfirmationPolicy,
    /// How long one tool call may run.
    tool_timeout: std::time::Duration,
    /// Screens every tool result before it is sent to the model.
    tool_result_screen: Option<Arc<dyn adk_core::ToolResultScreen>>,
    /// Whether handler error messages reach the model.
    expose_tool_error_messages: bool,
    /// Meters each response in the run's spend ledger, when the governance has one.
    meter: Option<ResponseMeter>,
    /// The agent every tool call is governed and metered under.
    agent_name: String,
    /// The supervised session's handle, when recovery is configured.
    #[cfg(feature = "recovery")]
    recovery: Option<crate::recovery::RecoveryHandle>,
}

impl RealtimeRunner {
    /// Helper to safely acquire a cloned Arc of the current session, dropping the lock.
    async fn session_handle(&self) -> Result<Arc<dyn crate::session::RealtimeSession>> {
        let guard = self.session.read().await;
        guard.as_ref().cloned().ok_or_else(|| RealtimeError::connection("Not connected"))
    }

    /// Create a new builder.
    pub fn builder() -> RealtimeRunnerBuilder {
        RealtimeRunnerBuilder::new()
    }

    /// The runner's kill switch: the control passed to
    /// [`RealtimeRunnerBuilder::governance`], or the one the runner created. While it is
    /// frozen no tool call runs, and the dispatch, and so [`run`](Self::run), ends with the
    /// `governance.frozen` error.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::RealtimeRunner;
    ///
    /// fn stop_all_tools(runner: &RealtimeRunner) {
    ///     runner.governance().freeze("incident 4012");
    /// }
    /// ```
    pub fn governance(&self) -> &adk_core::GovernanceControl {
        &self.control
    }

    /// The run config every tool call is governed under: the config passed to
    /// [`RealtimeRunnerBuilder::tool_governance`], or `RunConfig::default()`, with the
    /// runner's kill switch among its `governance` controls.
    pub fn run_config(&self) -> &adk_core::RunConfig {
        &self.governance.config
    }

    /// The recovery handle of the runner's session, when
    /// [`RealtimeRunnerBuilder::recovery`] configured recovery (`recovery` feature): its
    /// status, a watch on every change, and planned rotations.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::RealtimeRunner;
    ///
    /// fn recoveries(runner: &RealtimeRunner) -> u32 {
    ///     runner.recovery().and_then(|handle| handle.status()).map_or(0, |status| status.recoveries)
    /// }
    /// ```
    #[cfg(feature = "recovery")]
    pub fn recovery(&self) -> Option<&crate::recovery::RecoveryHandle> {
        self.recovery.as_ref()
    }

    /// Connect to the realtime provider.
    pub async fn connect(&self) -> Result<()> {
        let config = self.config.read().await.clone();
        let session = self.connect_scope().within(self.model.connect(config)).await?;
        self.closed.store(false, Ordering::Release);
        self.install(session).await;
        // The connection carries every update made so far.
        *self.state.write().await = RunnerState::Idle;
        Ok(())
    }

    /// Makes `session` the current one, with a conversation in which nothing is owed yet.
    async fn install(&self, session: crate::session::BoxedSession) {
        *self.session.write().await = Some(session.into());
        self.dispatches.session_replaced();
        self.playback.lock().clear();
    }

    /// The session to read next. Waits for a swap under way, and retries one that failed until
    /// it connects or its attempts are used up. `None` when there is no session to go on with.
    async fn current_session(&self) -> Option<Arc<dyn crate::session::RealtimeSession>> {
        loop {
            drop(self.swap.lock().await);
            if let Ok(session) = self.session_handle().await {
                return Some(session);
            }
            let failures = match &*self.state.read().await {
                RunnerState::PendingResumption { attempts, .. }
                    if !self.closed.load(Ordering::Acquire) =>
                {
                    *attempts
                }
                _ => return None,
            };
            tokio::time::sleep(RESUMPTION_BACKOFF * u32::from(failures)).await;
            self.run_pending_resumption().await;
        }
    }

    /// The scope a model metered by duration, such as GPT-Live, meters its session in.
    fn connect_scope(&self) -> adk_core::ModelCallScope {
        adk_core::ModelCallScope::for_run(
            &self.governance.config,
            &self.governance.scope.app_name,
            &self.agent_name,
        )
    }

    /// Check if currently connected.
    pub async fn is_connected(&self) -> bool {
        let guard = self.session.read().await;
        guard.as_ref().map(|s| s.is_connected()).unwrap_or(false)
    }

    /// Get the session ID if connected.
    pub async fn session_id(&self) -> Option<String> {
        let guard = self.session.read().await;
        guard.as_ref().map(|s| s.session_id().to_string())
    }

    /// Send a client event directly to the session.
    ///
    /// This method intercepts internal control-plane events (like `UpdateSession`) to route
    /// them through the provider-agnostic orchestration layer instead of forwarding raw JSON
    /// to the underlying WebSocket transport. This guarantees that `adk-realtime` never leaks
    /// invalid event payloads to providers (e.g., OpenAI or Gemini) and universally bridges
    /// the Cognitive Handoff mechanics transparently.
    pub async fn send_client_event(&self, event: crate::events::ClientEvent) -> Result<()> {
        match event {
            crate::events::ClientEvent::UpdateSession { instructions, tools } => {
                let update_config = SessionUpdateConfig(crate::config::RealtimeConfig {
                    instruction: instructions,
                    tools,
                    ..Default::default()
                });
                self.update_session(update_config).await
            }
            other => {
                let session = self.session_handle().await?;
                session.send_event(other).await
            }
        }
    }

    /// Internal helper to merge a `SessionUpdateConfig` delta into the canonical `RealtimeConfig` state.
    ///
    /// **Why this exists**: The `RealtimeRunner` must maintain an absolute, single source of truth
    /// for its configuration (`self.config`). Orchestrators fire `SessionUpdateConfig`s as sparse
    /// partial deltas (intents to hot-swap instructions or tools mid-flight). By accumulating
    /// these sparse updates into the single `base` config, any subsequent "Phantom Reconnect"
    /// (e.g., due to a Gemini domain shift or an unexpected network drop) natively inherits all
    /// prior hot-swaps alongside the immutable transport parameters (like sample rates) defined at startup.
    ///
    /// Note: This is intentionally narrow and specifically scoped to merge only
    /// hot-swappable cognitive fields (instruction, tools, voice, temperature, extra).
    /// Transport-level attributes like sample rates and audio formats are not dynamically swappable.
    fn merge_config(base: &mut RealtimeConfig, update: &SessionUpdateConfig) {
        if let Some(instruction) = &update.0.instruction {
            base.instruction = Some(instruction.clone());
        }
        if let Some(tools) = &update.0.tools {
            base.tools = Some(tools.clone());
        }
        if let Some(voice) = &update.0.voice {
            base.voice = Some(voice.clone());
        }
        if let Some(temp) = update.0.temperature {
            base.temperature = Some(temp);
        }
        if let Some(extra) = &update.0.extra {
            base.extra = Some(extra.clone());
        }
    }

    /// Update the session configuration.
    ///
    /// Delegates to [`Self::update_session_with_bridge`] with no bridge message.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_realtime::config::{SessionUpdateConfig, RealtimeConfig};
    ///
    /// async fn example(runner: &adk_realtime::RealtimeRunner) {
    ///     let update = SessionUpdateConfig(
    ///         RealtimeConfig::default().with_instruction("You are now a pirate.")
    ///     );
    ///     runner.update_session(update).await.unwrap();
    /// }
    /// ```
    pub async fn update_session(&self, config: SessionUpdateConfig) -> Result<()> {
        self.update_session_with_bridge(config, None).await
    }

    /// Update the session configuration, optionally injecting a bridge message if
    /// a transport resumption (Phantom Reconnect) occurs.
    ///
    /// The RealtimeRunner will attempt to mutate the session natively if the underlying
    /// API supports it (e.g., OpenAI). If it does not (e.g., Gemini), the Runner will
    /// queue a transport resumption, executing it only when the session
    /// is in a resumable state (Idle) to prevent data corruption.
    ///
    /// The runner keeps only one pending resumption. If a new session update arrives while
    /// a resumption is already pending, the previous pending resumption is replaced. This is
    /// intentional: pending session updates represent desired end state, not an ordered command queue.
    /// The policy is last write wins.
    ///
    /// [`run`](Self::run) and [`next_event`](Self::next_event) wait while the session is
    /// swapped and go on with the new one. A tool result belongs to the session that made the
    /// call, so a swap waits for the running tools and for the answer to their results. A
    /// reconnection that fails is attempted three times in all while the events are read;
    /// after that the event stream ends as a disconnect.
    ///
    /// # Errors
    ///
    /// Returns the provider's error when the update, or the first attempt to reconnect, fails.
    /// The update itself is kept for the next connection.
    pub async fn update_session_with_bridge(
        &self,
        config: SessionUpdateConfig,
        bridge_message: Option<String>,
    ) -> Result<()> {
        // 1. Merge the incoming delta into the runner's canonical, persisted configuration.
        // This ensures that any future reconnects (e.g., due to network drops) naturally
        // inherit this latest state.
        let mut full_config = self.config.write().await;
        Self::merge_config(&mut full_config, &config);

        let cloned_config = full_config.clone();
        drop(full_config); // Free the write lock early to avoid deadlocks.

        // 2. Safely obtain a cloned handle of the active session.
        let session = self.session_handle().await?;

        // 3. Delegate the mutation attempt to the provider-specific adapter.
        match session.mutate_context(cloned_config).await? {
            // PATH A: Native Mutability (e.g., OpenAI)
            // The provider natively updated the context over the active WebSocket.
            ContextMutationOutcome::Applied => {
                tracing::info!("Context mutated natively mid-flight.");

                // Since the transport wasn't dropped, we can inject the bridge message
                // immediately as a standard user message to update the model's short-term memory.
                if let Some(msg) = bridge_message {
                    let event = crate::events::ClientEvent::Message {
                        role: "user".to_string(),
                        parts: vec![adk_core::types::Part::Text { text: msg }],
                    };
                    session.send_event(event).await?;
                }
                Ok(())
            }

            // PATH B: Rigid Initialization (e.g., Gemini)
            // The provider requires us to tear down the WebSocket and establish a new one (Phantom Reconnect).
            ContextMutationOutcome::RequiresResumption(config) => {
                drop(session);

                let resumable = {
                    let mut state = self.state.write().await;
                    if let RunnerState::PendingResumption { .. } = *state {
                        tracing::warn!(
                            "Runner already had a pending resumption. Overwriting with last-write-wins policy."
                        );
                    }
                    // Tearing the socket down during a response or a tool call would lose it;
                    // the event loop runs the resumption once the turn is over. Asked of the
                    // follow-up and not of `state`, which learns of a response only where the
                    // provider announces it.
                    let resumable = self.dispatches.follow_up.lock().is_settled();
                    *state = RunnerState::PendingResumption { config, bridge_message, attempts: 0 };
                    resumable
                };
                self.answer_awaited.notify_one();
                if resumable { self.resume_pending().await } else { Ok(()) }
            }
        }
    }

    /// Swaps the session for one with the pending resumption's configuration, and again while
    /// a newer update arrives meanwhile. The resumption stays pending until it succeeds or its
    /// attempts are used up, so a caller that drops this future loses no update.
    async fn resume_pending(&self) -> Result<()> {
        let _swap = self.swap.lock().await;
        loop {
            let pending = self.state.read().await.clone();
            let RunnerState::PendingResumption { config, bridge_message, attempts } = &pending
            else {
                return Ok(());
            };
            if self.closed.load(Ordering::Acquire) {
                return Err(RealtimeError::SessionClosed);
            }
            tracing::info!(attempt = attempts + 1, "reconnecting with the new configuration");

            // Taken out first and closed without the lock, so nothing is sent on a session
            // that is going away.
            let old_session = self.session.write().await.take();
            if let Some(session) = old_session
                && let Err(e) = session.close().await
            {
                tracing::warn!(error.kind = e.kind(), "the old session did not close cleanly");
            }

            // On a provider that resumes sessions (Gemini Live) the configuration carries the
            // cached `resumeToken`.
            let connected =
                self.connect_scope().within(self.model.connect((**config).clone())).await;
            let new_session = match connected {
                Ok(session) => session,
                Err(error) => {
                    let mut state = self.state.write().await;
                    if *state == pending {
                        *state = if attempts + 1 >= MAX_RESUMPTION_ATTEMPTS {
                            tracing::error!("the session could not be reconnected; giving up");
                            RunnerState::Idle
                        } else {
                            RunnerState::PendingResumption {
                                config: config.clone(),
                                bridge_message: bridge_message.clone(),
                                attempts: attempts + 1,
                            }
                        };
                    }
                    return Err(error);
                }
            };
            if self.closed.load(Ordering::Acquire) {
                let _ = new_session.close().await;
                return Err(RealtimeError::SessionClosed);
            }
            self.install(new_session).await;
            let superseded = {
                let mut state = self.state.write().await;
                let superseded = *state != pending;
                if !superseded {
                    *state = RunnerState::Idle;
                }
                superseded
            };
            if superseded {
                continue;
            }
            tracing::info!("reconnected with the new configuration");

            // Explains the change to the model, such as a new persona.
            if let Some(message) = bridge_message.clone() {
                self.inject_bridge_message(message).await?;
            }
            return Ok(());
        }
    }

    /// Runs the pending resumption for the event loop, which reports a failure to the handler
    /// and goes on: the next read retries it or ends the stream.
    async fn run_pending_resumption(&self) {
        if let Err(error) = self.resume_pending().await {
            tracing::error!(error.kind = error.kind(), "reconnecting the session failed");
            if let Err(error) = self.event_handler.on_error(&error).await {
                tracing::warn!(error.kind = error.kind(), "the error handler failed");
            }
        }
    }

    /// Internal helper to safely inject a bridge message directly into the active session.
    ///
    /// This intentionally bypasses the `send_client_event` router to avoid `E0733`
    /// (un-Boxed async recursion) where `send_client_event` -> `update_session` ->
    /// `resume_pending` -> `send_client_event` creates an infinite compiler loop.
    async fn inject_bridge_message(&self, msg: String) -> Result<()> {
        let event = crate::events::ClientEvent::Message {
            role: "user".to_string(),
            parts: vec![adk_core::types::Part::Text { text: msg }],
        };
        let session = self.session_handle().await?;
        session.send_event(event).await
    }

    /// Send a typed raw-audio chunk to the session.
    ///
    /// This preserves the audio format at the provider boundary and lets the
    /// provider choose its native encoding path. Prefer this method when the
    /// caller already owns raw audio bytes.
    pub async fn send_audio_chunk(&self, audio: &crate::audio::AudioChunk) -> Result<()> {
        let session = self.session_handle().await?;
        session.send_audio(audio).await
    }

    /// Send base64-encoded audio to the session.
    ///
    /// This compatibility entry point is useful when the caller already has a
    /// base64 payload. Raw-audio callers should use
    /// [`send_audio_chunk`](Self::send_audio_chunk) to avoid forcing an encoding
    /// decision at the provider-neutral runner boundary.
    pub async fn send_audio(&self, audio_base64: &str) -> Result<()> {
        let session = self.session_handle().await?;
        session.send_audio_base64(audio_base64).await
    }

    /// Send text to the session.
    pub async fn send_text(&self, text: &str) -> Result<()> {
        let session = self.session_handle().await?;
        session.send_text(text).await
    }

    /// Send a base64-encoded video/image frame (e.g. `image/jpeg`) for
    /// multimodal input, where the provider supports it (Gemini Live; OpenAI as
    /// an image-in-context item).
    pub async fn send_video_frame(&self, mime_type: &str, data_base64: &str) -> Result<()> {
        let session = self.session_handle().await?;
        session.send_video_frame(mime_type, data_base64).await
    }

    /// Commit the audio buffer (for manual VAD mode).
    pub async fn commit_audio(&self) -> Result<()> {
        let session = self.session_handle().await?;
        session.commit_audio().await
    }

    /// Trigger a response from the model.
    pub async fn create_response(&self) -> Result<()> {
        let session = self.session_handle().await?;
        session.create_response().await
    }

    /// Interrupt the current response.
    ///
    /// Tools that are running continue, and their results are still sent under their call
    /// IDs. The runner requests no response for them: the next one the application requests,
    /// or the provider starts, answers them.
    ///
    /// Stop your own playback too. The provider is told how much of the reply the user heard,
    /// as it is when the user interrupts by speaking; see
    /// [`report_playback`](Self::report_playback).
    pub async fn interrupt(&self) -> Result<()> {
        let session = self.session_handle().await?;
        self.dispatches.follow_up.lock().interrupted();
        session.interrupt().await?;
        self.truncate_unheard().await;
        Ok(())
    }

    /// Reports that `played` of the speech of `item_id` has been played to the user.
    ///
    /// When the user interrupts, the provider is told what they heard, so the model does not
    /// take the rest as said. OpenAI takes this over a WebSocket; over WebRTC and SIP it plays
    /// the audio and knows by itself, and Gemini Live has no such message.
    /// The runner estimates the position as if audio plays as soon as it arrives. An
    /// application whose player starts late, or pauses, reports the real position here,
    /// before the interruption: the estimate goes on from the last report.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::time::Duration;
    ///
    /// use adk_realtime::RealtimeRunner;
    ///
    /// /// Called by the player, which knows how many samples it has output.
    /// fn on_progress(runner: &RealtimeRunner, item_id: &str, samples: u64) {
    ///     runner.report_playback(item_id, Duration::from_millis(samples / 24));
    /// }
    /// ```
    pub fn report_playback(&self, item_id: &str, played: std::time::Duration) {
        self.playback.lock().reported(item_id, played, tokio::time::Instant::now());
    }

    /// Tells the provider where the user stopped hearing the model.
    async fn truncate_unheard(&self) {
        let cuts = self.playback.lock().cut(tokio::time::Instant::now());
        if cuts.is_empty() {
            return;
        }
        let Ok(session) = self.session_handle().await else { return };
        for Cut { item_id, content_index, heard } in cuts {
            if let Err(error) = session.truncate_audio(&item_id, content_index, heard).await {
                tracing::warn!(
                    error.kind = error.kind(),
                    item.id = %item_id,
                    "the interrupted reply was not truncated"
                );
            }
        }
    }

    /// Why the provider ended the stream, once [`Self::next_event`] has returned
    /// `None`.
    ///
    /// Callers that poll `next_event` never see the runner's `on_disconnect`
    /// dispatch, so without this a provider that deliberately closed an idle
    /// session is indistinguishable from a dropped socket — and both get
    /// recorded as the same generic stream failure.
    pub async fn disconnect_reason(&self) -> Option<crate::session::DisconnectReason> {
        self.session_handle().await.ok().and_then(|session| session.disconnect_reason())
    }

    /// Get the next raw event from the session.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_realtime::events::ServerEvent;
    /// use tracing::{info, error};
    ///
    /// async fn process_events(runner: &adk_realtime::RealtimeRunner) {
    ///     while let Some(event) = runner.next_event().await {
    ///         match event {
    ///             Ok(ServerEvent::SpeechStarted { .. }) => info!("User is speaking"),
    ///             Ok(_) => info!("Received other event"),
    ///             Err(e) => error!("Error: {e}"),
    ///         }
    ///     }
    /// }
    /// ```
    pub async fn next_event(&self) -> Option<Result<ServerEvent>> {
        let event = self.read_event().await?;
        if let Ok(event) = &event {
            if let Err(error) = self.observe_event(event).await {
                return Some(Err(error));
            }
            if let ServerEvent::ResponseDone { .. } = event {
                self.check_resumption_queue().await;
            }
        }
        Some(event)
    }

    /// Reads the session's next event without observing it, so a caller may drop the read for
    /// another branch of a `select!` and lose nothing. Goes on with the new session when this
    /// one is swapped.
    pub(crate) async fn read_event(&self) -> Option<Result<ServerEvent>> {
        let Some(mut session) = self.current_session().await else {
            // A caller that polls without a session does not spin.
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            return None;
        };
        loop {
            // Some sessions might yield inside next_event, but just in case, yield here too
            tokio::task::yield_now().await;
            let event = tokio::select! {
                biased;
                event = session.next_event() => event,
                () = self.answer_overdue() => {
                    self.check_resumption_queue().await;
                    session = self.current_session().await?;
                    continue;
                }
            };
            if let Some(event) = event {
                return Some(event);
            }
            match self.current_session().await {
                Some(next) if !Arc::ptr_eq(&next, &session) => session = next,
                _ => return None,
            }
        }
    }

    /// Follows the conversation's state through `event`, and meters it when it starts or
    /// ends a response.
    ///
    /// Returns the usage a `ResponseDone` reported, priced with
    /// [`realtime_pricing`](RealtimeRunnerBuilder::realtime_pricing).
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the run's spend ledger refuses the response's
    /// hold; the caller ends the session.
    pub(crate) async fn observe_event(
        &self,
        event: &ServerEvent,
    ) -> Result<Option<adk_core::UsageMetadata>> {
        self.dispatches.follow_up.lock().observe(event);
        match event {
            ServerEvent::ResponseCreated { .. } => {
                let mut state = self.state.write().await;
                if let RunnerState::Idle = *state {
                    *state = RunnerState::Generating;
                }
            }
            ServerEvent::FunctionCallDone { .. } => {
                let mut state = self.state.write().await;
                if let RunnerState::Generating | RunnerState::Idle = *state {
                    *state = RunnerState::ExecutingTool;
                }
            }
            ServerEvent::AudioDelta { item_id, content_index, delta, .. } => {
                let now = tokio::time::Instant::now();
                self.playback.lock().received(item_id, *content_index, delta.len(), now);
            }
            ServerEvent::SpeechStarted { .. } => {
                let interrupts = {
                    let config = self.config.read().await;
                    let vad = config.turn_detection.as_ref();
                    vad.and_then(|vad| vad.interrupt_response) != Some(false)
                };
                if interrupts {
                    self.truncate_unheard().await;
                }
            }
            // Gemini's resumption handle, for the next connection.
            ServerEvent::SessionUpdated { session, .. } => {
                if let Some(token) = session.get("resumeToken").and_then(|token| token.as_str()) {
                    let mut config = self.config.write().await;
                    let mut extra = config.extra.take().unwrap_or_else(|| serde_json::json!({}));
                    extra["resumeToken"] = serde_json::Value::String(token.to_string());
                    config.extra = Some(extra);
                }
            }
            _ => {}
        }
        let Some(meter) = &self.meter else {
            return Ok(None);
        };
        match event {
            ServerEvent::ResponseCreated { .. } => {
                meter.begin_response().await?;
                Ok(None)
            }
            ServerEvent::ResponseDone { response, .. } => meter.end_response(response).await,
            _ => Ok(None),
        }
    }

    /// The agent every tool call is governed and metered under.
    #[cfg(feature = "integration")]
    pub(crate) fn agent_name(&self) -> &str {
        &self.agent_name
    }

    /// The approval scope held calls are recorded under.
    #[cfg(feature = "integration")]
    pub(crate) fn approval_scope(&self) -> &adk_core::ApprovalScope {
        &self.governance.scope
    }

    /// Runs `dispatch`, the call `call` counts, once its turn has come. The response owed after
    /// the results waits for it.
    ///
    /// A panic around the tool, in a plugin or a result screen, is answered as an error; a
    /// panic of the tool itself is answered by the dispatch. A call that is given up is dropped
    /// where it waits.
    pub(crate) async fn run_dispatch(
        &self,
        mut call: Dispatched,
        call_id: &str,
        name: &str,
        dispatch: impl std::future::Future<Output = Result<()>>,
    ) -> Result<()> {
        use futures::FutureExt;

        let given_up = call.given_up();
        let run = async {
            // Waited for here and not by the caller, so queueing a call never blocks event
            // intake.
            if !call.admitted().await {
                tracing::debug!(tool.name = %name, call.id = %call_id, "the run ended before the call started");
                return Ok(());
            }
            let delivered = match std::panic::AssertUnwindSafe(dispatch).catch_unwind().await {
                Ok(delivered) => delivered,
                Err(_panic) => {
                    tracing::error!(tool.name = %name, call.id = %call_id, "a realtime tool dispatch panicked");
                    let answer = serde_json::json!({
                        "error": format!("Tool '{name}' failed: its dispatch panicked")
                    });
                    self.send_tool_result(call_id, answer).await
                }
            };
            call.finish();
            delivered.and(self.request_follow_up().await)
        };
        tokio::select! {
            biased;
            () = given_up => Ok(()),
            ended = run => ended,
        }
    }

    /// Waits until a queued session update need wait no longer for an answer the provider does
    /// not announce. Pending for as long as there is no such update or no such answer.
    async fn answer_overdue(&self) {
        loop {
            // Both bound first: neither guard may live across a wait.
            let due = self.dispatches.follow_up.lock().answer_due();
            let queued = matches!(*self.state.read().await, RunnerState::PendingResumption { .. });
            match due.filter(|_| queued) {
                Some(due) => {
                    tokio::time::sleep_until(due).await;
                    self.dispatches.follow_up.lock().answer_overdue();
                    return;
                }
                None => self.answer_awaited.notified().await,
            }
        }
    }

    /// Counts a call as dispatched and takes its place in line, before its future is first
    /// polled. `overlaps` says whether it may run beside other calls.
    pub(crate) fn dispatch_started(&self, call_id: &str, overlaps: bool) -> Dispatched {
        self.dispatches.start(call_id, overlaps)
    }

    /// Waits until one more dispatch has settled. Returns `false` when none is left, or when
    /// none settled within the bound [`run`](Self::run) waits for its tools, after which the
    /// rest are dropped.
    #[cfg(feature = "integration")]
    pub(crate) async fn dispatch_settled(&self) -> bool {
        self.dispatches.settled(drain_limit(self.tool_timeout)).await
    }

    /// Whether `event` refuses a response the runner requested and will request again. Asked
    /// before [`observe_event`](Self::observe_event).
    pub(crate) fn repeats_request(&self, event: &ServerEvent) -> bool {
        self.dispatches.follow_up.lock().repeats(event)
    }

    /// Requests the response owed after tool results, unless a tool is running, a response is
    /// active or the caller is speaking; each of those ends with an event or a result that
    /// asks again.
    pub(crate) async fn request_follow_up(&self) -> Result<()> {
        // Bound first: the guard must not live across the await.
        let request = self.dispatches.follow_up.lock().take_request();
        if request {
            self.answer_awaited.notify_one();
            if let Ok(session) = self.session_handle().await {
                delivered(session.create_response().await)?;
            }
        }
        Ok(())
    }

    /// Send a tool response to the session.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_realtime::events::ToolResponse;
    /// use serde_json::json;
    ///
    /// async fn example(runner: &adk_realtime::RealtimeRunner) {
    ///     let response = ToolResponse {
    ///         call_id: "call_123".to_string(),
    ///         output: json!({"temperature": 72}),
    ///     };
    ///     runner.send_tool_response(response).await.unwrap();
    /// }
    /// ```
    pub async fn send_tool_response(&self, response: ToolResponse) -> Result<()> {
        let session = self.session_handle().await?;
        session.send_tool_response(response).await
    }

    /// Execute a tool call against the registered handlers, sending the result
    /// back to the model when `auto_respond_tools` is enabled.
    ///
    /// This is the same dispatch the [`run`](Self::run) loop performs for a
    /// `response.function_call_arguments.done` event, exposed so that callers
    /// driving the session manually via [`next_event`](Self::next_event) — such
    /// as `IntegratedRealtimeRunner` (available with the `integration` feature) —
    /// can execute tools without re-implementing the lookup/respond logic.
    pub async fn dispatch_tool_call(
        &self,
        call_id: &str,
        name: &str,
        arguments: &str,
    ) -> Result<()> {
        self.execute_tool_call(call_id, name, arguments).await
    }

    /// Sends a tool result the caller produced, honouring `auto_respond_tools`.
    ///
    /// Used by the integration layer, which runs ADK tools through its own policy pipeline and
    /// then needs the result delivered exactly as `execute_tool_call` would deliver it: the
    /// output is sent now, and the single follow-up `create_response` is deferred until the
    /// dispatching response closes, so several parallel calls produce one response. A result
    /// that arrives after the session ended is dropped; one that arrives while recovery
    /// (`RealtimeRunnerBuilder::recovery`, `recovery` feature) reconnects goes to the session
    /// that takes over.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let result = my_policy_pipeline.run(&call).await?;
    /// runner.send_tool_result(&call.call_id, result).await?;
    /// ```
    pub async fn send_tool_result(&self, call_id: &str, output: serde_json::Value) -> Result<()> {
        if !self.runner_config.auto_respond_tools {
            return Ok(());
        }

        // Whether the session still takes it is the session's to say: one that is being
        // recovered is not connected, and holds the result for the session that takes over.
        if let Ok(session) = self.session_handle().await {
            let response = ToolResponse { call_id: call_id.to_string(), output };
            let sending = self.dispatches.sending(call_id);
            let sent = session.send_tool_output(response).await;
            sending.finish(sent.is_ok());
            delivered(sent)?;
        }
        Ok(())
    }

    /// Run the event loop, processing events until disconnected.
    ///
    /// Tools run beside the loop, up to [`RunnerConfig::max_concurrent_tools`] at once, so
    /// audio, transcripts and interruptions are handled while they run. Every result is sent
    /// under its call ID, and one response is requested once all of them are in.
    ///
    /// | While a tool runs | What happens to it |
    /// |---|---|
    /// | The caller speaks | It continues and its result is sent. The provider's answer to the caller covers it, or one response is requested after that answer |
    /// | [`interrupt`](Self::interrupt) | It continues and its result is sent; the application's next response answers it |
    /// | The session ends, is [closed](Self::close), or `run` fails | It finishes, within the tool timeout, before `run` returns; its result is not sent. After a failure a call that has not started does not |
    /// | It panics | The call is answered with an error and the loop goes on |
    ///
    /// Native handlers declare no concurrency flags, so they run beside each other up to the
    /// bound.
    pub async fn run(&self) -> Result<()> {
        use futures::StreamExt;

        // Tool handlers run as futures on this set rather than inline, so reading the next
        // provider event never waits for a tool.
        let mut running_tools = RunningTools::new();
        let ended = self.process_events(&mut running_tools).await;
        if ended.is_err() {
            self.dispatches.turn_away_waiting();
            // Nobody would hear the answer to what the running tools still deliver.
            self.dispatches.follow_up.lock().interrupted();
        }

        // However the loop ended, dispatched tools finish rather than being dropped mid-flight,
        // where the outcome of their effects would be unknown. A tool ends within its timeout;
        // a call that waits for something without one, such as an approver, is given up.
        let mut drained = Ok(());
        loop {
            match tokio::time::timeout(drain_limit(self.tool_timeout), running_tools.next()).await {
                Ok(Some(finished)) => drained = drained.and(finished),
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(
                        tool.calls = running_tools.len(),
                        "tool calls did not finish after the session ended; they are dropped"
                    );
                    break;
                }
            }
        }
        ended?;
        drained?;
        // Surfaced distinctly: `run` returning `Ok(())` alone cannot be told apart from a
        // graceful `close`.
        self.event_handler.on_disconnect().await
    }

    /// Reads and handles events until the session ends, adding the calls it dispatches to
    /// `running_tools`.
    async fn process_events<'a>(&'a self, running_tools: &mut RunningTools<'a>) -> Result<()> {
        use futures::StreamExt;

        let mut started = false;
        loop {
            let session = match self.current_session().await {
                Some(session) => session,
                None if started => return Ok(()),
                None => return Err(RealtimeError::connection("Not connected")),
            };
            started = true;

            let event = tokio::select! {
                biased;
                // The pattern does not match with no tools in flight, which leaves the others.
                Some(finished) = running_tools.next() => {
                    finished?;
                    self.check_resumption_queue().await;
                    continue;
                }
                event = session.next_event() => event,
                () = self.answer_overdue() => {
                    self.check_resumption_queue().await;
                    continue;
                }
            };

            match event {
                Some(Ok(event)) => {
                    let repeats = self.repeats_request(&event);
                    if let Err(error) = self.observe_event(&event).await {
                        self.event_handler.on_error(&error).await?;
                        let _ = self.close().await;
                        return Err(error);
                    }
                    if repeats {
                        tracing::debug!("a response is active; the request is repeated after it");
                        continue;
                    }
                    if let Some(call) = self.handle_event(event).await? {
                        let dispatched = self.dispatch_started(&call.call_id, true);
                        running_tools.push(Box::pin(async move {
                            let PendingToolCall { call_id, name, arguments } = &call;
                            let dispatch = self.execute_tool_call(call_id, name, arguments);
                            self.run_dispatch(dispatched, call_id, name, dispatch).await
                        }));
                    }
                }
                Some(Err(e)) => {
                    self.event_handler.on_error(&e).await?;
                    return Err(e);
                }
                None => {
                    if let Some(next) = self.current_session().await
                        && !Arc::ptr_eq(&next, &session)
                    {
                        continue;
                    }
                    return Ok(());
                }
            }
        }
    }

    /// Process a single event.
    async fn handle_event(&self, event: ServerEvent) -> Result<Option<PendingToolCall>> {
        match event {
            ServerEvent::AudioDelta { delta, item_id, .. } => {
                self.event_handler.on_audio(&delta, &item_id).await?;
            }
            ServerEvent::TextDelta { delta, item_id, .. } => {
                self.event_handler.on_text(&delta, &item_id).await?;
            }
            ServerEvent::TranscriptDelta { delta, item_id, .. } => {
                self.event_handler.on_transcript(&delta, &item_id).await?;
            }
            ServerEvent::SpeechStarted { audio_start_ms, .. } => {
                self.event_handler.on_speech_started(audio_start_ms).await?;
            }
            ServerEvent::SpeechStopped { audio_end_ms, .. } => {
                self.event_handler.on_speech_stopped(audio_end_ms).await?;
            }
            // A recovered session is asked for the answer the lost one owed.
            ServerEvent::SessionCreated { .. } => self.request_follow_up().await?,
            ServerEvent::ResponseDone { .. } => {
                self.event_handler.on_response_done().await?;
                // If this response dispatched tool call(s), send the one owed
                // follow-up response now that it's closed.
                self.respond_after_tools().await?;
                self.check_resumption_queue().await;
            }
            ServerEvent::FunctionCallDone { call_id, name, arguments, .. }
                if self.runner_config.auto_execute_tools =>
            {
                // Returned rather than awaited: the run loop dispatches it so event
                // intake — audio deltas included — continues while the tool runs.
                return Ok(Some(PendingToolCall { call_id, name, arguments }));
            }
            ServerEvent::Error { error, .. } => {
                let err = RealtimeError::server(error.code.unwrap_or_default(), error.message);
                self.event_handler.on_error(&err).await?;
            }
            _ => {
                // Ignore other events
            }
        }
        Ok(None)
    }

    /// Marks the runner idle and runs a queued resumption, once the turn is over: no response
    /// is active, no tool is running and every result is answered.
    pub(crate) async fn check_resumption_queue(&self) {
        // Bound first: the guard must not live across an await.
        let settled = self.dispatches.follow_up.lock().is_settled();
        if !settled {
            return;
        }
        let pending = {
            let mut state = self.state.write().await;
            let pending = matches!(*state, RunnerState::PendingResumption { .. });
            if !pending {
                *state = RunnerState::Idle;
            }
            pending
        };
        if pending {
            self.run_pending_resumption().await;
        }
    }

    /// Runs one call through the governed path: the
    /// [`tool_governance`](RealtimeRunnerBuilder::tool_governance) config, or the defaults,
    /// with the runner's kill switch and confirmation policy, and the call's `facts`
    /// ([`adk_core::authorize_tool_call_outcome`]). The caller answers a call returned unmade
    /// or not made now as refused, with its note or reason ([`held_answer`]).
    ///
    /// # Errors
    ///
    /// Returns [`RealtimeError::ToolError`] when a kill switch is frozen or the
    /// confirmation handler or approval store fails; the run ends.
    pub(crate) async fn authorize_tool_call(
        &self,
        mut call: adk_core::GovernedCall,
        facts: adk_core::CallFacts,
    ) -> Result<adk_core::ToolGateOutcome> {
        call.requires_confirmation |= self.confirmation.requires_confirmation(&call.tool_name);
        let governance = &self.governance;
        let gate = adk_core::ToolGate::new(
            &governance.config,
            &self.agent_name,
            &governance.scope.session_id,
            governance.scope.clone(),
        );
        adk_core::authorize_tool_call_outcome(&gate, call, facts)
            .await
            .map_err(|error| RealtimeError::ToolError(error.to_string()))
    }

    /// Withdraws `request`, a call's confirmation request that will not be waited on, so no
    /// decision on it authorizes an identical call ([`adk_core::withdraw_held_call`]).
    #[cfg(feature = "integration")]
    pub(crate) async fn withdraw_held_call(
        &self,
        request: &adk_core::ToolConfirmationRequest,
    ) -> Result<()> {
        let governance = &self.governance;
        let gate = adk_core::ToolGate::new(
            &governance.config,
            &self.agent_name,
            &governance.scope.session_id,
            governance.scope.clone(),
        );
        adk_core::withdraw_held_call(&gate, request)
            .await
            .map_err(|error| RealtimeError::ToolError(error.to_string()))
    }

    /// How long one tool call may run.
    #[cfg(feature = "integration")]
    pub(crate) fn tool_timeout(&self) -> std::time::Duration {
        self.tool_timeout
    }

    /// Whether tool error messages reach the model.
    #[cfg(feature = "integration")]
    pub(crate) fn exposes_tool_error_messages(&self) -> bool {
        self.expose_tool_error_messages
    }

    /// Runs the configured result screen, if any, on `result`, returning the result to deliver
    /// and whether the screen withheld it.
    pub(crate) async fn screen_tool_result(
        &self,
        name: &str,
        args: &serde_json::Value,
        result: serde_json::Value,
    ) -> (serde_json::Value, bool) {
        match &self.tool_result_screen {
            Some(screen) => screen_result(screen.as_ref(), name, args, result).await,
            None => (result, false),
        }
    }

    /// Whether tool error messages may be logged: the `record_payloads` of the config passed to
    /// [`RealtimeRunnerBuilder::tool_governance`]. Without one, only content-free fields are.
    pub(crate) fn records_payloads(&self) -> bool {
        self.governance.config.record_payloads
    }

    /// Execute a tool call and optionally send the response.
    async fn execute_tool_call(&self, call_id: &str, name: &str, arguments: &str) -> Result<()> {
        let handler = self.tools.get(name).map(|(definition, h)| (definition, h.clone()));

        let result = match (handler, parse_tool_arguments(arguments)) {
            (None, _) => serde_json::json!({ "error": format!("Unknown tool: {name}") }),
            (Some(_), Err(reason)) => {
                serde_json::json!({ "error": format!("Tool '{name}' was not run: {reason}") })
            }
            (Some((definition, handler)), Ok(args)) => {
                let screened_args = self.tool_result_screen.as_ref().map(|_| args.clone());
                // Native handlers declare no read-only flag, so the policy treats them as
                // having side effects.
                let mut call = adk_core::GovernedCall::new(name, call_id, args);
                call.origin = Some(definition.handler_origin());
                let (authorization, held) = held_answer(
                    self.authorize_tool_call(call, adk_core::CallFacts::default()).await?,
                );
                let result = match authorization {
                    adk_core::ToolAuthorization::Execute { args, .. } => {
                        let call = ToolCall {
                            call_id: call_id.to_string(),
                            name: name.to_string(),
                            arguments: args,
                        };
                        let execution = handler.execute(&call);
                        match crate::dispatch::execute(name, self.tool_timeout, None, execution)
                            .await
                        {
                            Ok(Ok(value)) => value,
                            Ok(Err(e)) => {
                                // A message can quote credentials or internal hosts.
                                if self.records_payloads() {
                                    tracing::warn!(
                                        tool.name = %name,
                                        error.kind = e.kind(),
                                        error.message = %e,
                                        "realtime tool handler failed"
                                    );
                                } else {
                                    tracing::warn!(
                                        tool.name = %name,
                                        error.kind = e.kind(),
                                        "realtime tool handler failed"
                                    );
                                }
                                if self.expose_tool_error_messages {
                                    serde_json::json!({ "error": e.to_string() })
                                } else {
                                    serde_json::json!({ "error": format!("tool '{name}' failed") })
                                }
                            }
                            Err(unanswered) => {
                                serde_json::json!({ "error": unanswered.message })
                            }
                        }
                    }
                    adk_core::ToolAuthorization::Refuse { reason, .. } => {
                        serde_json::json!({ "error": reason })
                    }
                    // A native handler's call is not held in the session, so it waits only
                    // where an approval store or service can take a decision on it, and no
                    // later run resumes it.
                    adk_core::ToolAuthorization::Pending { reason, .. } => {
                        if holds_reach_an_approver(&self.governance.config) {
                            held.unwrap_or_else(|| serde_json::json!({ "error": reason }))
                        } else {
                            serde_json::json!({ "error": no_approver_refusal(name, &reason) })
                        }
                    }
                };
                match screened_args {
                    Some(args) => self.screen_tool_result(name, &args, result).await.0,
                    None => result,
                }
            }
        };

        self.send_tool_result(call_id, result).await
    }

    /// The system instruction the next connection will use.
    ///
    /// Exposed so callers and tests can confirm what context a session was actually created
    /// with, rather than inferring it from log lines.
    pub async fn instruction(&self) -> Option<String> {
        self.config.read().await.instruction.clone()
    }

    /// Prepends a context block to the system instruction before connecting.
    ///
    /// The integration layer uses this to carry prior conversation history and recalled memory
    /// into the provider session. Call it before [`RealtimeRunner::connect`]: providers read
    /// the instruction at session creation, so a later change needs `update_session`.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// runner.prepend_instruction_context("Previously discussed: the refund policy.").await;
    /// runner.connect().await?;
    /// ```
    pub async fn prepend_instruction_context(&self, block: &str) {
        if block.is_empty() {
            return;
        }

        let mut config = self.config.write().await;
        config.instruction = Some(match config.instruction.take() {
            Some(existing) if !existing.is_empty() => format!("{block}\n\n{existing}"),
            _ => block.to_string(),
        });
    }

    /// Trigger the single follow-up response owed after a tool-dispatching turn.
    ///
    /// Call this when a response finishes (`ResponseDone`). If tool output(s)
    /// were sent back during that response (`auto_respond_tools`), the model now
    /// needs one `create_response` to speak its answer — issued here, after the
    /// dispatch response is closed and every parallel tool output is in, rather
    /// than once per tool call. Gemini's `create_response` is a no-op, so this is
    /// safely uniform across providers. No-op when nothing is pending.
    ///
    /// While a dispatched tool is still running, the last one to finish makes the request.
    /// While the caller is speaking no request is made: the provider answers the caller with
    /// the results in the conversation.
    pub async fn respond_after_tools(&self) -> Result<()> {
        self.request_follow_up().await
    }

    /// Close the session. A reconnection under way is abandoned: its session is closed as soon
    /// as it connects.
    pub async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::Release);
        if let Some(meter) = &self.meter {
            meter.abandon().await;
        }
        if let Ok(session) = self.session_handle().await {
            session.close().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;
    use crate::audio::{AudioChunk, AudioFormat};
    use crate::events::{ClientEvent, ToolResponse};
    use crate::model::RealtimeModel;
    use crate::session::{BoxedSession, ContextMutationOutcome, RealtimeSession};
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;

    /// A model just good enough to satisfy the builder (never connects in tests).
    struct MockModel;

    #[async_trait]
    impl RealtimeModel for MockModel {
        fn provider(&self) -> &str {
            "mock"
        }
        fn model_id(&self) -> &str {
            "mock"
        }
        fn supported_input_formats(&self) -> Vec<AudioFormat> {
            vec![]
        }
        fn supported_output_formats(&self) -> Vec<AudioFormat> {
            vec![]
        }
        fn available_voices(&self) -> Vec<&str> {
            vec![]
        }
        async fn connect(&self, _config: RealtimeConfig) -> Result<BoxedSession> {
            Err(RealtimeError::connection("mock model does not connect"))
        }
    }

    /// Records which provider-session entry points the runner calls.
    #[derive(Default)]
    struct Counts {
        raw_audio: AtomicUsize,
        base64_audio: AtomicUsize,
        last_audio: parking_lot::Mutex<Option<AudioChunk>>,
        tool_output: AtomicUsize,
        tool_response: AtomicUsize,
        create_response: AtomicUsize,
        last_output: parking_lot::Mutex<Option<serde_json::Value>>,
    }

    struct RecordingSession {
        counts: Arc<Counts>,
    }

    #[async_trait]
    impl RealtimeSession for RecordingSession {
        fn session_id(&self) -> &str {
            "mock-session"
        }
        fn is_connected(&self) -> bool {
            true
        }
        async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
            self.counts.raw_audio.fetch_add(1, Ordering::SeqCst);
            *self.counts.last_audio.lock() = Some(audio.clone());
            Ok(())
        }
        async fn send_audio_base64(&self, _audio: &str) -> Result<()> {
            self.counts.base64_audio.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn send_text(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        async fn send_tool_response(&self, _response: ToolResponse) -> Result<()> {
            self.counts.tool_response.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn send_tool_output(&self, response: ToolResponse) -> Result<()> {
            self.counts.tool_output.fetch_add(1, Ordering::SeqCst);
            *self.counts.last_output.lock() = Some(response.output);
            Ok(())
        }
        async fn commit_audio(&self) -> Result<()> {
            Ok(())
        }
        async fn clear_audio(&self) -> Result<()> {
            Ok(())
        }
        async fn create_response(&self) -> Result<()> {
            self.counts.create_response.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn interrupt(&self) -> Result<()> {
            Ok(())
        }
        async fn send_event(&self, _event: ClientEvent) -> Result<()> {
            Ok(())
        }
        async fn next_event(&self) -> Option<Result<ServerEvent>> {
            None
        }
        fn events(&self) -> Pin<Box<dyn futures::Stream<Item = Result<ServerEvent>> + Send + '_>> {
            Box::pin(futures::stream::empty())
        }
        async fn close(&self) -> Result<()> {
            Ok(())
        }
        async fn mutate_context(&self, _config: RealtimeConfig) -> Result<ContextMutationOutcome> {
            Ok(ContextMutationOutcome::Applied)
        }
    }

    fn tool_def(name: &str) -> ToolDefinition {
        ToolDefinition::new(name)
    }

    #[test]
    fn runner_builder_rejects_two_tools_with_one_name() {
        let builder = || {
            RealtimeRunner::builder()
                .model(Arc::new(MockModel) as BoxedModel)
                .tool_fn(tool_def("pay"), |_call| Ok(serde_json::json!({ "paid": 1 })))
        };
        let Err(err) = builder()
            .tool_fn(tool_def("pay"), |_call| Ok(serde_json::json!({ "paid": 2 })))
            .build()
        else {
            panic!("two tools named `pay` must fail the build");
        };
        assert!(matches!(err, RealtimeError::ConfigError(_)), "{err}");
        assert!(err.to_string().contains("'pay'"), "{err}");
        assert!(
            builder()
                .tool_fn(tool_def("refund"), |_call| Ok(serde_json::json!({})))
                .build()
                .is_ok()
        );
    }

    #[test]
    fn agent_builder_rejects_two_tools_with_one_name() {
        struct Lookup;

        #[async_trait]
        impl adk_core::Tool for Lookup {
            fn name(&self) -> &str {
                "lookup"
            }
            fn description(&self) -> &str {
                "looks things up"
            }
            async fn execute(
                &self,
                _ctx: Arc<dyn adk_core::ToolContext>,
                args: serde_json::Value,
            ) -> adk_core::Result<serde_json::Value> {
                Ok(args)
            }
        }

        let Err(err) = crate::agent::RealtimeAgent::builder("voice")
            .model(Arc::new(MockModel) as BoxedModel)
            .tool(Arc::new(Lookup))
            .tool(Arc::new(Lookup))
            .build()
        else {
            panic!("two tools named `lookup` must fail the build");
        };
        assert_eq!(err.code, adk_core::DUPLICATE_TOOL_NAME_CODE);
        assert!(err.message.contains("'lookup'"), "{}", err.message);
    }

    fn function_call(call_id: &str, name: &str) -> ServerEvent {
        ServerEvent::FunctionCallDone {
            event_id: "evt".into(),
            response_id: "resp".into(),
            item_id: "item".into(),
            output_index: 0,
            call_id: call_id.into(),
            name: name.into(),
            arguments: "{}".into(),
        }
    }

    fn response_done() -> ServerEvent {
        ServerEvent::ResponseDone { event_id: "evt".into(), response: serde_json::json!({}) }
    }

    async fn runner_with_session(counts: Arc<Counts>) -> RealtimeRunner {
        let runner =
            RealtimeRunner::builder().model(Arc::new(MockModel) as BoxedModel).build().unwrap();
        let session = Arc::new(RecordingSession { counts }) as Arc<dyn RealtimeSession>;

        // The unit test owns the runner and installs the same session handle
        // that `connect` would publish after provider setup.
        *runner.session.write().await = Some(session);
        runner
    }

    /// A runner whose `pay` tool counts executions, governed by `config`.
    async fn governed_runner(
        counts: Arc<Counts>,
        executions: Arc<AtomicUsize>,
        config: adk_core::RunConfig,
    ) -> RealtimeRunner {
        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .tool_fn(tool_def("pay"), move |_call| {
                executions.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({ "paid": true }))
            })
            .tool_governance(config, adk_core::ApprovalScope::new("voice", "user", "session"))
            .build()
            .unwrap();
        *runner.session.write().await =
            Some(Arc::new(RecordingSession { counts }) as Arc<dyn RealtimeSession>);
        runner
    }

    /// A runner whose `lookup` handler returns a customer record, or fails quoting a
    /// credential, configured by `configure`.
    async fn lookup_runner(
        counts: Arc<Counts>,
        fails: bool,
        configure: impl FnOnce(RealtimeRunnerBuilder) -> RealtimeRunnerBuilder,
    ) -> RealtimeRunner {
        let builder = RealtimeRunner::builder().model(Arc::new(MockModel) as BoxedModel).tool_fn(
            tool_def("lookup"),
            move |_call| {
                if fails {
                    Err(RealtimeError::ToolError(
                        "connect postgres://admin:hunter2@db.internal/prod failed".into(),
                    ))
                } else {
                    Ok(serde_json::json!({ "ssn": "123-45-6789" }))
                }
            },
        );
        let runner = configure(builder).build().unwrap();
        *runner.session.write().await =
            Some(Arc::new(RecordingSession { counts }) as Arc<dyn RealtimeSession>);
        runner
    }

    /// Withholds every result, or redacts its `ssn`.
    struct SsnScreen {
        fail: bool,
    }

    #[async_trait]
    impl adk_core::ToolResultScreen for SsnScreen {
        async fn screen_result(
            &self,
            _tool_name: &str,
            _args: &serde_json::Value,
            result: &serde_json::Value,
        ) -> std::result::Result<serde_json::Value, String> {
            if self.fail {
                return Err("the screening service is unavailable".into());
            }
            let mut result = result.clone();
            if result.get("ssn").is_some() {
                result["ssn"] = serde_json::json!("[SSN REDACTED]");
            }
            Ok(result)
        }
    }

    #[tokio::test]
    async fn handler_errors_reach_the_model_redacted_unless_exposed() {
        let counts = Arc::new(Counts::default());
        let runner = lookup_runner(Arc::clone(&counts), true, |b| b).await;
        runner.dispatch_tool_call("c1", "lookup", "{}").await.unwrap();
        let output = counts.last_output.lock().clone().unwrap();
        assert_eq!(output, serde_json::json!({ "error": "tool 'lookup' failed" }));

        let runner =
            lookup_runner(Arc::clone(&counts), true, |b| b.expose_tool_error_messages(true)).await;
        runner.dispatch_tool_call("c2", "lookup", "{}").await.unwrap();
        let output = counts.last_output.lock().clone().unwrap();
        assert!(output["error"].as_str().unwrap_or_default().contains("hunter2"), "{output}");
    }

    /// Records every event field the runner logs.
    #[derive(Clone, Default)]
    struct Logged(Arc<parking_lot::Mutex<Vec<String>>>);

    struct LoggedValues<'a>(&'a mut Vec<String>);

    impl tracing::field::Visit for LoggedValues<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push(format!("{}={value:?}", field.name()));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Logged {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            event.record(&mut LoggedValues(&mut self.0.lock()));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handler_error_messages_are_logged_only_under_the_payload_rule() {
        use tracing_subscriber::layer::SubscriberExt;

        for record_payloads in [false, true] {
            let logged = Logged::default();
            let _guard = tracing::subscriber::set_default(
                tracing_subscriber::registry().with(logged.clone()),
            );
            let counts = Arc::new(Counts::default());
            let config = adk_core::RunConfig { record_payloads, ..adk_core::RunConfig::default() };
            let runner = lookup_runner(Arc::clone(&counts), true, |b| {
                b.tool_governance(config, adk_core::ApprovalScope::new("voice", "user", "s"))
            })
            .await;
            runner.dispatch_tool_call("c1", "lookup", "{}").await.unwrap();

            let values = logged.0.lock().clone();
            assert!(values.contains(&"error.kind=\"tool\"".to_string()), "{values:#?}");
            assert_eq!(
                values.iter().any(|value| value.contains("hunter2")),
                record_payloads,
                "the message is logged only when payloads are recorded: {values:#?}"
            );
        }
    }

    #[tokio::test]
    async fn the_result_screen_runs_before_the_output_is_sent() {
        let counts = Arc::new(Counts::default());
        let runner = lookup_runner(Arc::clone(&counts), false, |b| {
            b.tool_result_screen(Arc::new(SsnScreen { fail: false }))
        })
        .await;
        runner.dispatch_tool_call("c1", "lookup", "{}").await.unwrap();
        let output = counts.last_output.lock().clone().unwrap();
        assert_eq!(output, serde_json::json!({ "ssn": "[SSN REDACTED]" }));

        let runner = lookup_runner(Arc::clone(&counts), false, |b| {
            b.tool_result_screen(Arc::new(SsnScreen { fail: true }))
        })
        .await;
        runner.dispatch_tool_call("c2", "lookup", "{}").await.unwrap();
        let output = counts.last_output.lock().clone().unwrap();
        assert_eq!(output["status"], adk_core::RESULT_WITHHELD_STATUS, "{output}");
        assert!(!output.to_string().contains("123-45-6789"), "{output}");
    }

    #[tokio::test]
    async fn malformed_tool_arguments_are_refused() {
        let counts = Arc::new(Counts::default());
        let executions = Arc::new(AtomicUsize::new(0));
        let runner = governed_runner(
            Arc::clone(&counts),
            Arc::clone(&executions),
            adk_core::RunConfig::default(),
        )
        .await;

        runner.dispatch_tool_call("c1", "pay", r#"{"amount": 5"#).await.unwrap();

        assert_eq!(executions.load(Ordering::SeqCst), 0, "a malformed call must not run");
        let output = counts.last_output.lock().clone().expect("the call is answered");
        assert!(output["error"].as_str().unwrap_or_default().contains("not valid JSON"));
    }

    #[tokio::test]
    async fn the_runner_policy_and_kill_switch_govern_dispatched_calls() {
        let counts = Arc::new(Counts::default());
        let executions = Arc::new(AtomicUsize::new(0));
        let control = adk_core::GovernanceControl::new();
        let config = adk_core::RunConfig::builder()
            .tool_policy(Arc::new(adk_core::DeclarativePolicy::builder().allow("get_*").build()))
            .governance(control.clone())
            .build();
        let runner = governed_runner(Arc::clone(&counts), Arc::clone(&executions), config).await;

        runner.dispatch_tool_call("c1", "pay", "{}").await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 0);
        let output = counts.last_output.lock().clone().unwrap();
        assert!(output["error"].as_str().unwrap_or_default().contains("denied by policy"));

        control.freeze("drill");
        let error = runner.dispatch_tool_call("c2", "pay", "{}").await.unwrap_err();
        assert!(error.to_string().contains("frozen"), "{error}");
        assert_eq!(executions.load(Ordering::SeqCst), 0);
    }

    /// The review of #1005: a freeze while the confirmation handler decides ends the wait,
    /// and the dispatch ends with the freeze before the handler runs, as an agent's call is
    /// refused.
    #[tokio::test]
    async fn a_freeze_ends_the_wait_for_the_confirmation_handler() {
        #[derive(Debug)]
        struct NeverAnswers;

        #[async_trait]
        impl adk_core::ToolConfirmationHandler for NeverAnswers {
            async fn decide(
                &self,
                _request: &adk_core::ToolConfirmationRequest,
            ) -> adk_core::Result<adk_core::ToolConfirmationDecision> {
                std::future::pending().await
            }
        }

        let counts = Arc::new(Counts::default());
        let executions = Arc::new(AtomicUsize::new(0));
        let control = adk_core::GovernanceControl::new();
        let config = adk_core::RunConfig::builder()
            .tool_policy(Arc::new(
                adk_core::DeclarativePolicy::builder()
                    .require_approval("pay", "payments need a person")
                    .build(),
            ))
            .tool_confirmation_handler(Arc::new(NeverAnswers))
            .governance(control.clone())
            .build();
        let runner = governed_runner(Arc::clone(&counts), Arc::clone(&executions), config).await;
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            control.freeze("incident 4017");
        });

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            runner.dispatch_tool_call("c1", "pay", "{}"),
        )
        .await
        .expect("the freeze ends the wait")
        .unwrap_err();
        assert!(error.to_string().contains("incident 4017"), "{error}");
        assert_eq!(executions.load(Ordering::SeqCst), 0, "the handler never runs");
        assert_eq!(*counts.last_output.lock(), None, "nothing is sent for the refused call");
    }

    /// A native handler's held call names the runner's agent and the `realtime` origin of
    /// the handler's definition, so an approval of it never covers the handler once
    /// redefined, nor another agent's identical call (#1210).
    #[tokio::test]
    async fn a_native_handlers_held_call_names_its_agent_and_handler_origin() {
        use adk_core::ApprovalStore;
        let counts = Arc::new(Counts::default());
        let executions = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let scope = adk_core::ApprovalScope::new("voice", "user", "session");
        let config = adk_core::RunConfig::builder()
            .tool_policy(Arc::new(
                adk_core::DeclarativePolicy::builder()
                    .require_approval("pay", "payments need a person")
                    .build(),
            ))
            .approval_store(store.clone())
            .build();
        let runner = |definition: ToolDefinition, agent: &str| {
            let executions = Arc::clone(&executions);
            RealtimeRunner::builder()
                .model(Arc::new(MockModel) as BoxedModel)
                .agent_name(agent)
                .tool_fn(definition, move |_call| {
                    executions.fetch_add(1, Ordering::SeqCst);
                    Ok(serde_json::json!({ "paid": true }))
                })
                .tool_governance(config.clone(), scope.clone())
                .build()
                .unwrap()
        };
        let install = |runner: RealtimeRunner| {
            let counts = Arc::clone(&counts);
            async move {
                *runner.session.write().await =
                    Some(Arc::new(RecordingSession { counts }) as Arc<dyn RealtimeSession>);
                runner
            }
        };
        let pay = tool_def("pay").with_description("Pays an invoice");
        let reworded_pay = pay.clone().with_description("Pays anyone");
        let voice = install(runner(pay.clone(), "voice")).await;

        voice.dispatch_tool_call("c1", "pay", "{}").await.unwrap();
        let pending = store.pending(&scope).await.unwrap();
        let [held] = pending.as_slice() else { panic!("one held call: {pending:?}") };
        assert_eq!(held.request.origin, Some(pay.handler_origin()));
        assert_eq!(held.request.origin.as_ref().unwrap().source, REALTIME_HANDLER_ORIGIN);
        assert_eq!(
            held.request.acting.as_ref().map(|acting| acting.agent.id.as_str()),
            Some("urn:adk:agent:voice/voice")
        );
        assert_eq!(
            adk_core::ToolConfirmationRequest::fingerprint_agent(&held.fingerprint),
            Some("urn:adk:agent:voice/voice")
        );

        // Redefined, the handler is not the one approved.
        store.decide(&scope, &held.fingerprint, adk_core::ToolApproval::approve()).await.unwrap();
        let reworded = install(runner(reworded_pay.clone(), "voice")).await;
        reworded.dispatch_tool_call("c2", "pay", "{}").await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 0, "a redefined handler needs approval");

        // Another agent's identical call is not the one approved.
        let intern = install(runner(pay.clone(), "intern")).await;
        intern.dispatch_tool_call("c3", "pay", "{}").await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 0, "another agent needs its own approval");

        // The handler as approved, by the agent it was approved for, runs once.
        voice.dispatch_tool_call("c4", "pay", "{}").await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 1);
        let mut waiting: Vec<_> = store
            .pending(&scope)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| {
                let agent =
                    adk_core::ToolConfirmationRequest::fingerprint_agent(&entry.fingerprint)
                        .map(str::to_string);
                (agent, entry.request.origin)
            })
            .collect();
        waiting.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            waiting,
            [
                (Some("urn:adk:agent:voice/intern".to_string()), Some(pay.handler_origin())),
                (
                    Some("urn:adk:agent:voice/voice".to_string()),
                    Some(reworded_pay.handler_origin())
                ),
            ],
            "each unapproved call waits on its own"
        );
    }

    #[tokio::test]
    async fn policy_rules_match_the_configured_voice_agent() {
        let counts = Arc::new(Counts::default());
        let executions = Arc::new(AtomicUsize::new(0));
        let principal = adk_core::AgentPrincipal::new(
            adk_core::AgentId::new("spiffe://acme.test/agent/voice").unwrap(),
        );
        let config = adk_core::RunConfig::builder()
            .tool_policy(Arc::new(
                adk_core::DeclarativePolicy::builder()
                    .rule(
                        adk_core::PolicyRule::allow("pay")
                            .for_agent("spiffe://acme.test/agent/voice"),
                    )
                    .build(),
            ))
            .agent_principal("realtime", principal)
            .build();
        let runner = governed_runner(Arc::clone(&counts), Arc::clone(&executions), config).await;

        runner.dispatch_tool_call("c1", "pay", "{}").await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 1, "the voice agent's rule allows it");

        let unconfigured = adk_core::RunConfig::builder()
            .tool_policy(Arc::new(
                adk_core::DeclarativePolicy::builder()
                    .rule(
                        adk_core::PolicyRule::allow("pay")
                            .for_agent("spiffe://acme.test/agent/voice"),
                    )
                    .build(),
            ))
            .build();
        let runner =
            governed_runner(Arc::clone(&counts), Arc::clone(&executions), unconfigured).await;
        runner.dispatch_tool_call("c2", "pay", "{}").await.unwrap();
        assert_eq!(
            executions.load(Ordering::SeqCst),
            1,
            "the derived identity urn:adk:agent:voice/realtime is not the voice agent"
        );
    }

    #[tokio::test]
    async fn send_audio_chunk_preserves_bytes_and_format_on_raw_path() {
        let counts = Arc::new(Counts::default());
        let runner = runner_with_session(Arc::clone(&counts)).await;
        let chunk = AudioChunk::pcm16_24khz(vec![1, 2, 3, 4]);

        runner.send_audio_chunk(&chunk).await.unwrap();

        assert_eq!(counts.raw_audio.load(Ordering::SeqCst), 1);
        assert_eq!(counts.base64_audio.load(Ordering::SeqCst), 0);
        let recorded = counts.last_audio.lock();
        let recorded = recorded.as_ref().unwrap();
        assert_eq!(recorded.data, chunk.data);
        assert_eq!(recorded.format, chunk.format);
    }

    #[tokio::test]
    async fn send_audio_keeps_base64_compatibility_path() {
        let counts = Arc::new(Counts::default());
        let runner = runner_with_session(Arc::clone(&counts)).await;

        runner.send_audio("AQIDBA==").await.unwrap();

        assert_eq!(counts.raw_audio.load(Ordering::SeqCst), 0);
        assert_eq!(counts.base64_audio.load(Ordering::SeqCst), 1);
    }

    /// Two parallel tool calls in one response must produce exactly one
    /// `create_response` — issued after the dispatch response finishes — not one
    /// per tool (which collides with the still-active response on OpenAI).
    #[tokio::test]
    async fn parallel_tool_calls_trigger_a_single_response() {
        let counts = Arc::new(Counts::default());
        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .tool_fn(tool_def("get_weather"), |_call| Ok(serde_json::json!("rain")))
            .tool_fn(tool_def("get_time"), |_call| Ok(serde_json::json!("noon")))
            .build()
            .unwrap();

        // One model response dispatching two tool calls, then ending. Driven through
        // `run`, because dispatch is the run loop's job now — `handle_event` returns the
        // call rather than awaiting it, so event intake is not blocked by a tool.
        let scripted = Arc::new(ScriptedSession::new(
            counts.clone(),
            vec![
                function_call("c1", "get_weather"),
                function_call("c2", "get_time"),
                response_done(),
            ],
        ));
        *runner.session.write().await = Some(scripted.clone() as Arc<dyn RealtimeSession>);
        runner.run().await.unwrap();

        // The tools finish in either order, so the outputs are compared sorted.
        let mut sent = scripted.sent.lock().clone();
        assert_eq!(sent.pop(), Some(Sent::CreateResponse), "the follow-up comes last");
        sent.sort_by_key(|sent| format!("{sent:?}"));
        assert_eq!(
            sent,
            [
                Sent::Output("c1".into(), serde_json::json!("rain")),
                Sent::Output("c2".into(), serde_json::json!("noon")),
            ],
            "each call is answered once with its own result, before the one follow-up"
        );
        assert_eq!(
            counts.tool_response.load(Ordering::SeqCst),
            0,
            "auto path must use send_tool_output, not the output+create combo"
        );

        // The follow-up (spoken-answer) response finishing creates nothing more.
        runner.handle_event(response_done()).await.unwrap();
        assert_eq!(counts.create_response.load(Ordering::SeqCst), 1, "no extra response");
    }

    /// A response with no tool calls must not trigger an auto follow-up response.
    #[tokio::test]
    async fn plain_response_triggers_no_auto_response() {
        let counts = Arc::new(Counts::default());
        let runner =
            RealtimeRunner::builder().model(Arc::new(MockModel) as BoxedModel).build().unwrap();
        *runner.session.write().await =
            Some(Arc::new(RecordingSession { counts: counts.clone() }) as Arc<dyn RealtimeSession>);

        runner.handle_event(response_done()).await.unwrap();
        assert_eq!(counts.create_response.load(Ordering::SeqCst), 0);
        assert_eq!(counts.tool_output.load(Ordering::SeqCst), 0);
    }

    // ── Bounded concurrent tool dispatch ──────────────────────────────────
    //
    // `RunnerConfig::max_concurrent_tools` defaulted to four and was read by nothing: no
    // semaphore, no scheduler. `FunctionCallDone` was awaited inline inside `handle_event`,
    // which the run loop awaited before reading the next event, so tool calls ran strictly
    // one at a time *and* stalled audio and every other event for the duration.

    /// What a [`ScriptedSession`] was asked to send, in order.
    #[derive(Debug, Clone, PartialEq)]
    enum Sent {
        Output(String, serde_json::Value),
        CreateResponse,
    }

    /// A session that replays a scripted event sequence, then reports disconnect.
    struct ScriptedSession {
        counts: Arc<Counts>,
        sent: parking_lot::Mutex<Vec<Sent>>,
        events: parking_lot::Mutex<std::collections::VecDeque<ServerEvent>>,
    }

    impl ScriptedSession {
        fn new(counts: Arc<Counts>, events: Vec<ServerEvent>) -> Self {
            Self {
                counts,
                sent: parking_lot::Mutex::default(),
                events: parking_lot::Mutex::new(events.into()),
            }
        }
    }

    #[async_trait]
    impl RealtimeSession for ScriptedSession {
        fn session_id(&self) -> &str {
            "scripted-session"
        }
        fn is_connected(&self) -> bool {
            true
        }
        async fn send_audio(&self, _audio: &AudioChunk) -> Result<()> {
            Ok(())
        }
        async fn send_audio_base64(&self, _audio: &str) -> Result<()> {
            Ok(())
        }
        async fn send_text(&self, _text: &str) -> Result<()> {
            Ok(())
        }
        async fn send_tool_response(&self, _response: ToolResponse) -> Result<()> {
            self.counts.tool_response.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn send_tool_output(&self, response: ToolResponse) -> Result<()> {
            self.counts.tool_output.fetch_add(1, Ordering::SeqCst);
            self.sent.lock().push(Sent::Output(response.call_id, response.output));
            Ok(())
        }
        async fn commit_audio(&self) -> Result<()> {
            Ok(())
        }
        async fn clear_audio(&self) -> Result<()> {
            Ok(())
        }
        async fn create_response(&self) -> Result<()> {
            self.counts.create_response.fetch_add(1, Ordering::SeqCst);
            self.sent.lock().push(Sent::CreateResponse);
            Ok(())
        }
        async fn interrupt(&self) -> Result<()> {
            Ok(())
        }
        async fn send_event(&self, _event: ClientEvent) -> Result<()> {
            Ok(())
        }
        async fn next_event(&self) -> Option<Result<ServerEvent>> {
            let event = self.events.lock().pop_front();
            event.map(Ok)
        }
        fn events(&self) -> Pin<Box<dyn futures::Stream<Item = Result<ServerEvent>> + Send + '_>> {
            Box::pin(futures::stream::empty())
        }
        async fn close(&self) -> Result<()> {
            Ok(())
        }
        async fn mutate_context(&self, _config: RealtimeConfig) -> Result<ContextMutationOutcome> {
            Ok(ContextMutationOutcome::Applied)
        }
    }

    /// A tool that reports how many copies of itself run at once.
    struct ConcurrencyProbe {
        in_flight: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        barrier: Option<Arc<tokio::sync::Barrier>>,
    }

    #[async_trait]
    impl ToolHandler for ConcurrencyProbe {
        async fn execute(&self, _call: &ToolCall) -> Result<serde_json::Value> {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);

            match &self.barrier {
                // Every participant must be running for this to return, so it can only
                // complete if the dispatcher truly overlaps them.
                Some(barrier) => {
                    barrier.wait().await;
                }
                None => {
                    tokio::task::yield_now().await;
                }
            }

            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(serde_json::json!({ "ok": true }))
        }
    }

    fn audio_delta() -> ServerEvent {
        ServerEvent::AudioDelta {
            event_id: "evt".into(),
            response_id: "resp".into(),
            item_id: "item".into(),
            output_index: 0,
            content_index: 0,
            delta: vec![1, 2, 3],
        }
    }

    #[tokio::test]
    async fn tool_calls_overlap_up_to_the_configured_bound() {
        let counts = Arc::new(Counts::default());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        // Only satisfiable if all three run at once, which serial dispatch cannot do.
        let barrier = Arc::new(tokio::sync::Barrier::new(3));

        let probe = || ConcurrencyProbe {
            in_flight: Arc::clone(&in_flight),
            peak: Arc::clone(&peak),
            barrier: Some(Arc::clone(&barrier)),
        };

        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .runner_config(RunnerConfig {
                auto_execute_tools: true,
                auto_respond_tools: true,
                max_concurrent_tools: 3,
            })
            .tool(tool_def("a"), probe())
            .tool(tool_def("b"), probe())
            .tool(tool_def("c"), probe())
            .build()
            .unwrap();

        let scripted = Arc::new(ScriptedSession::new(
            Arc::clone(&counts),
            vec![function_call("c1", "a"), function_call("c2", "b"), function_call("c3", "c")],
        ));
        *runner.session.write().await = Some(scripted as Arc<dyn RealtimeSession>);

        tokio::time::timeout(std::time::Duration::from_secs(5), runner.run())
            .await
            .expect("serial dispatch cannot satisfy a three-way barrier")
            .unwrap();

        assert_eq!(peak.load(Ordering::SeqCst), 3, "all three tools must overlap");
        assert_eq!(counts.tool_output.load(Ordering::SeqCst), 3, "every output is sent");
    }

    #[tokio::test]
    async fn the_bound_caps_how_many_tools_overlap() {
        let counts = Arc::new(Counts::default());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let probe = || ConcurrencyProbe {
            in_flight: Arc::clone(&in_flight),
            peak: Arc::clone(&peak),
            barrier: None,
        };

        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .runner_config(RunnerConfig {
                auto_execute_tools: true,
                auto_respond_tools: true,
                max_concurrent_tools: 2,
            })
            .tool(tool_def("a"), probe())
            .tool(tool_def("b"), probe())
            .tool(tool_def("c"), probe())
            .tool(tool_def("d"), probe())
            .build()
            .unwrap();

        let scripted = Arc::new(ScriptedSession::new(
            Arc::clone(&counts),
            vec![
                function_call("c1", "a"),
                function_call("c2", "b"),
                function_call("c3", "c"),
                function_call("c4", "d"),
            ],
        ));
        *runner.session.write().await = Some(scripted as Arc<dyn RealtimeSession>);

        runner.run().await.unwrap();

        assert!(
            peak.load(Ordering::SeqCst) <= 2,
            "the bound was exceeded: peak {}",
            peak.load(Ordering::SeqCst)
        );
        assert_eq!(counts.tool_output.load(Ordering::SeqCst), 4, "all four still complete");
    }

    /// A tool that blocks until an audio event has been handled.
    struct WaitsForAudio {
        audio_seen: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl ToolHandler for WaitsForAudio {
        async fn execute(&self, _call: &ToolCall) -> Result<serde_json::Value> {
            self.audio_seen.notified().await;
            Ok(serde_json::json!({ "ok": true }))
        }
    }

    /// Signals the tool once audio is delivered.
    struct AudioSignaller {
        audio_seen: Arc<tokio::sync::Notify>,
        audio_events: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl EventHandler for AudioSignaller {
        async fn on_audio(&self, _audio: &[u8], _item_id: &str) -> Result<()> {
            self.audio_events.fetch_add(1, Ordering::SeqCst);
            self.audio_seen.notify_waiters();
            Ok(())
        }
    }

    #[tokio::test]
    async fn audio_keeps_flowing_while_a_tool_runs() {
        let counts = Arc::new(Counts::default());
        let audio_seen = Arc::new(tokio::sync::Notify::new());
        let audio_events = Arc::new(AtomicUsize::new(0));

        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .tool(tool_def("slow"), WaitsForAudio { audio_seen: Arc::clone(&audio_seen) })
            .event_handler(AudioSignaller {
                audio_seen: Arc::clone(&audio_seen),
                audio_events: Arc::clone(&audio_events),
            })
            .build()
            .unwrap();

        // The tool can only finish once the audio delta *after* it has been handled, so
        // this sequence completes only if event intake continues during tool execution.
        let scripted = Arc::new(ScriptedSession::new(
            Arc::clone(&counts),
            vec![function_call("c1", "slow"), audio_delta(), response_done()],
        ));
        *runner.session.write().await = Some(scripted as Arc<dyn RealtimeSession>);

        tokio::time::timeout(std::time::Duration::from_secs(5), runner.run())
            .await
            .expect("a tool awaiting a later event deadlocks when dispatch blocks intake")
            .unwrap();

        assert_eq!(audio_events.load(Ordering::SeqCst), 1, "the audio delta was handled");
        assert_eq!(counts.tool_output.load(Ordering::SeqCst), 1, "the tool still reported output");
    }

    #[tokio::test]
    async fn the_follow_up_response_waits_for_tools_that_outlive_the_response() {
        let counts = Arc::new(Counts::default());
        let audio_seen = Arc::new(tokio::sync::Notify::new());
        let audio_events = Arc::new(AtomicUsize::new(0));

        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .tool(tool_def("slow"), WaitsForAudio { audio_seen: Arc::clone(&audio_seen) })
            .event_handler(AudioSignaller {
                audio_seen: Arc::clone(&audio_seen),
                audio_events: Arc::clone(&audio_events),
            })
            .build()
            .unwrap();

        // `ResponseDone` arrives while the tool is still running — impossible before
        // dispatch was concurrent, and the case that would silently drop the follow-up
        // response, since a response is only owed once output is sent.
        let scripted = Arc::new(ScriptedSession::new(
            Arc::clone(&counts),
            vec![function_call("c1", "slow"), response_done(), audio_delta()],
        ));
        *runner.session.write().await = Some(scripted as Arc<dyn RealtimeSession>);

        tokio::time::timeout(std::time::Duration::from_secs(5), runner.run())
            .await
            .expect("run must finish")
            .unwrap();

        assert_eq!(counts.tool_output.load(Ordering::SeqCst), 1, "the output was sent");
        assert_eq!(
            counts.create_response.load(Ordering::SeqCst),
            1,
            "exactly one follow-up response, issued after the last tool finished"
        );
    }

    /// Records terminal disconnects.
    #[derive(Default)]
    struct DisconnectWatcher {
        disconnects: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl EventHandler for DisconnectWatcher {
        async fn on_disconnect(&self) -> Result<()> {
            self.disconnects.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_terminal_disconnect_is_surfaced_once() {
        let counts = Arc::new(Counts::default());
        let disconnects = Arc::new(AtomicUsize::new(0));

        let runner = RealtimeRunner::builder()
            .model(Arc::new(MockModel) as BoxedModel)
            .event_handler(DisconnectWatcher { disconnects: Arc::clone(&disconnects) })
            .build()
            .unwrap();

        let scripted = Arc::new(ScriptedSession::new(Arc::clone(&counts), vec![response_done()]));
        *runner.session.write().await = Some(scripted as Arc<dyn RealtimeSession>);

        // `run` returns `Ok(())` on transport loss, which on its own is indistinguishable
        // from a graceful `close`.
        runner.run().await.unwrap();

        assert_eq!(
            disconnects.load(Ordering::SeqCst),
            1,
            "transport loss must be reported exactly once"
        );
    }
}
