//! The [`CodeActAgent`] and its streaming loop.
//!
//! A peer to [`LlmAgent`](crate::LlmAgent), stateless across invocations: the
//! Runner calls [`Agent::run`], durable state lives in the **Session**.
//!
//! Durability mirrors LlmAgent's per-tool event persistence. The loop is a
//! stream that yields a checkpoint event **before** and **after** every inline
//! tool call (a write-ahead log written to session state via `state_delta`):
//!
//! - **before** ([`Disposition::PendingResult`]): if the process crashes during
//!   the tool, recovery re-runs the call. With `RunConfig::action_ledger` set, a
//!   non-idempotent call keeps its idempotency key on recovery, so the ledger
//!   answers it instead of executing it again;
//! - **after** ([`Disposition::Resolved`]): once the tool has returned, recovery
//!   resumes with the stored result and never re-runs the tool.
//!
//! Deferred calls suspend to session state too:
//! [`Disposition::AwaitingConfirmation`] (decision via
//! `RunConfig::tool_confirmation_decisions`) and
//! [`Disposition::AwaitingCompletion`] (result via a `FunctionResponse` in the
//! next message). On the next invocation `run()` reads the checkpoint back and
//! resumes. This needs a runtime that can snapshot/resume; one that can't runs
//! long-running tools inline and persists nothing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::{
    AdkError, AfterAgentCallback, AfterModelCallback, AfterToolCallback, AfterToolCallbackFull,
    Agent, Artifacts, BeforeAgentCallback, BeforeModelCallback, BeforeModelResult,
    BeforeToolCallback, CallbackContext, Content, DecisionGate, ErrorCategory, ErrorComponent,
    Event, EventActions, EventStream, GenerateContentConfig, GlobalInstructionProvider,
    GovernedCall, GroundingSource, IncludeContents, InstructionProvider, InvocationContext, Llm,
    LlmRequest, LlmResponse, MemoryEntry, OnToolErrorCallback, Part, PostCondition,
    ReadonlyContext, RetryBudget, SharedState, Tool, ToolCallbackContext, ToolConfirmationDecision,
    ToolConfirmationPolicy, ToolConfirmationRequest, ToolContext, ToolEffect, ToolGate,
    ToolGateOutcome, ToolOutcome, ToolResultStatus, Toolset, authorize_tool_call_outcome,
};
use async_stream::stream;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt};
use serde_json::Value;

use crate::codeact::checkpoint::{
    CodeActCheckpoint, Disposition, PENDING_STATE_KEY, PendingToolCall, ResolutionRecord,
};
use crate::codeact::error_map::{
    denied_message, render_value, tool_error_message, unknown_tool_message,
};
use crate::codeact::output::ScriptOutput;
use crate::codeact::runtime::{CodeRuntime, ResumeWith, RunStep, RuntimeError, bind_call_args};
use crate::grounding::answer_citations;
use crate::guardrails::{Grounding, GuardrailSet, Phase, enforce_final_output, enforce_guardrails};
use crate::invocation_hooks::HookCallbacks;
use crate::skill_shim::{SelectionPolicy, SkillIndex, select_skill_prompt_block};
#[cfg(feature = "enhanced-plugins")]
use adk_plugin::{
    AfterModelCallResult, AfterToolCallResult, BeforeModelCallResult, BeforeToolCallResult,
    EnhancedPlugin, EnhancedPluginManager,
};

/// Default number of model turns before the loop gives up.
pub const DEFAULT_MAX_ITERATIONS: u32 = 12;

/// Default cap (in chars) on an error message fed back to the model.
pub const DEFAULT_MAX_ERROR_CHARS: usize = 4000;

/// Default per-tool execution timeout (5 minutes), matching `LlmAgent`.
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(300);

/// Default number of correction retries for output-schema validation.
pub const DEFAULT_OUTPUT_MAX_RETRIES: usize = 3;

/// Default cap (in chars) on injected skill content.
pub const DEFAULT_MAX_SKILL_CHARS: usize = 2000;

/// The default, language-agnostic CodeAct system prompt.
pub const CODEACT_SYSTEM_PROMPT: &str = "\
You act by writing code. Each turn, emit exactly ONE code block in the language
described below. Tools are available as functions you can call and compose.

Return your result by returning a value tagged with a \"type\":
- {\"type\": \"observation\", \"value\": ...}: something to inspect; you continue.
- {\"type\": \"final_result\", \"value\": ...}: the task is done; this ends it.
- {\"type\": \"error\", \"message\": \"...\"}: a problem to record; you continue.

If your code errors, you will see the error and can try again. Use final_result
only when the task is genuinely done.";

/// A tool lookup table keyed by tool name.
pub type ToolMap = HashMap<String, Arc<dyn Tool>>;

/// Build a [`ToolMap`] from a tool list, excluding built-in (server-side) tools
/// which cannot be invoked from a script.
pub fn build_tool_map(tools: &[Arc<dyn Tool>]) -> ToolMap {
    tools.iter().filter(|t| !t.is_builtin()).map(|t| (t.name().to_string(), t.clone())).collect()
}

// ===========================================================================
// The streaming loop
// ===========================================================================

/// All the (owned) inputs the loop needs.
struct LoopInputs {
    model: Arc<dyn Llm>,
    runtime: Arc<dyn CodeRuntime>,
    tools: Vec<Arc<dyn Tool>>,
    policy: ToolConfirmationPolicy,
    /// The live invocation context; a fresh [`CodeToolContext`] is built from it
    /// per tool call so each call carries its own function-call id and actions.
    invocation_ctx: Arc<dyn InvocationContext>,
    incoming: Content,
    /// The fully-assembled system prompt (instructions + contract + runtime +
    /// tools + transfer section), built once per invocation in `run`.
    system_prompt: String,
    /// The seeded conversation (history + current turn) per `include_contents`.
    conversation: Vec<Content>,
    pending: Option<CodeActCheckpoint>,
    /// When the approval window of the pending checkpoint's held call closes, as recorded
    /// when it was held ([`HELD_WINDOW_STATE_FIELD`]).
    held_window: Option<DateTime<Utc>>,
    invocation_id: String,
    agent_name: String,
    max_iterations: u32,
    max_error_chars: usize,
    supports_suspension: bool,
    /// Agent names this script may transfer to (sub-agents + runner targets).
    /// Empty means transfer is not offered to the model.
    transfer_targets: Vec<String>,
    /// Generation config (temperature, etc.) applied to every model request.
    generate_content_config: Option<GenerateContentConfig>,
    /// Per-tool execution timeout.
    tool_timeout: Duration,
    /// State key to store the final result under, if any.
    output_key: Option<String>,
    /// Retry budget applied to tools without a per-tool override.
    default_retry_budget: Option<RetryBudget>,
    /// Per-tool retry budget overrides, keyed by tool name.
    tool_retry_budgets: HashMap<String, RetryBudget>,
    /// Consecutive-failure threshold before a tool is short-circuited.
    circuit_breaker_threshold: Option<u32>,
    /// Fallback callbacks tried when a tool ultimately fails.
    on_tool_error: Arc<Vec<OnToolErrorCallback>>,
    /// Callbacks invoked before each model request (may rewrite or short-circuit).
    before_model_callbacks: Arc<Vec<BeforeModelCallback>>,
    /// Callbacks invoked after each model response (may rewrite it).
    after_model_callbacks: Arc<Vec<AfterModelCallback>>,
    /// Callbacks invoked before each tool call (may short-circuit with content).
    before_tool_callbacks: Arc<Vec<BeforeToolCallback>>,
    /// Callbacks invoked after each tool attempt resolves (may rewrite the result).
    after_tool_callbacks: Arc<Vec<AfterToolCallback>>,
    /// Rich after-tool callbacks receiving the tool, args, and response value.
    after_tool_callbacks_full: Arc<Vec<AfterToolCallbackFull>>,
    /// JSON schema the final result must validate against, if any.
    output_schema: Option<Value>,
    /// Max correction retries when the final result fails schema validation.
    output_max_retries: usize,
    /// Guardrails applied to the final result content before it is emitted.
    output_guardrails: Arc<GuardrailSet>,
    /// Asked about each call the policy allows; it can hold the call for approval.
    decision_gate: Option<Arc<dyn DecisionGate>>,
    /// Checks that a call left the state it expected; an unmet check returns it unmade.
    post_condition: Option<Arc<dyn PostCondition>>,
    /// Plugin pipeline intercepting tool and model calls.
    #[cfg(feature = "enhanced-plugins")]
    enhanced_plugin_manager: Option<Arc<EnhancedPluginManager>>,
}

/// Per-invocation consecutive-failure tracker. When a tool's failure count
/// reaches `threshold` it is "open" and short-circuited until the next run.
struct CircuitBreaker {
    threshold: u32,
    failures: HashMap<String, u32>,
}

impl CircuitBreaker {
    fn new(threshold: u32) -> Self {
        Self { threshold, failures: HashMap::new() }
    }

    fn is_open(&self, tool: &str) -> bool {
        self.failures.get(tool).copied().unwrap_or(0) >= self.threshold
    }

    fn record(&mut self, tool: &str, success: bool) {
        if success {
            self.failures.remove(tool);
        } else {
            *self.failures.entry(tool.to_string()).or_insert(0) += 1;
        }
    }
}

/// The tool-execution policy shared across every call in one invocation.
struct ToolPolicy<'a> {
    /// The agent's own confirmation requirement.
    confirmation: &'a ToolConfirmationPolicy,
    /// The invocation the calls belong to; its run config drives the governed path.
    invocation_ctx: &'a Arc<dyn InvocationContext>,
    tool_timeout: Duration,
    default_budget: Option<&'a RetryBudget>,
    tool_budgets: &'a HashMap<String, RetryBudget>,
    on_tool_error: &'a [OnToolErrorCallback],
    before_tool: &'a [BeforeToolCallback],
    after_tool: &'a [AfterToolCallback],
    after_tool_full: &'a [AfterToolCallbackFull],
    /// The run's invocation hooks, iterated ahead of the agent's own tool callbacks.
    hooks: &'a HookCallbacks,
    decision_gate: Option<&'a dyn DecisionGate>,
    post_condition: Option<&'a dyn PostCondition>,
    /// Where a call's resource-lane events go, interleaved into the run's stream as they occur.
    lane_events: &'a tokio::sync::mpsc::UnboundedSender<Event>,
    /// Fingerprints of the run's calls that ran but whose post-condition did not confirm them
    /// and that could repeat their effect; a repeat in the run waits for a person, as in
    /// `LlmAgent`.
    unconfirmed_calls: &'a std::sync::Mutex<std::collections::HashSet<String>>,
    #[cfg(feature = "enhanced-plugins")]
    plugins: Option<&'a EnhancedPluginManager>,
}

impl ToolPolicy<'_> {
    /// The retry budget for `tool`: a per-tool override, else the default.
    fn budget_for(&self, tool: &str) -> Option<&RetryBudget> {
        self.tool_budgets.get(tool).or(self.default_budget)
    }
}

/// Drive CodeAct to completion as a stream of events.
///
/// Yields durability/suspend events as it goes (persisted by the Runner) and a
/// final event at the end. [`CodeActAgent::run`] just gathers [`LoopInputs`] from
/// `self` + the context and forwards.
///
/// A call held for confirmation that has no decision yet is not put to the run's
/// confirmation handler again: it waits for a decision recorded for it, as in
/// [`LlmAgent`](crate::LlmAgent) (spec 3.3 §7.3). A run that brings a new message
/// answers it in a turn of its own while the call keeps waiting: that turn cannot
/// suspend, and the checkpoint of the waiting call stays in session state (§7.4), unless
/// the turn answered the call by deciding an identical one.
fn run_codeact(mut input: LoopInputs) -> impl Stream<Item = adk_core::Result<Event>> {
    stream! {
        let mut hold = None;
        let mut waiting = None;
        // The held request a decided call resumes, so the governed path answers it with its
        // decision, never with a fresh decision-gate answer (spec 3.8 §9.2 V-I1).
        let mut resumes = None;
        if let Some(cp) = input.pending.clone()
            && cp.disposition == Disposition::AwaitingConfirmation
            && let Some(tool) = input.tools.iter().find(|tool| tool.name() == cp.call.tool)
        {
            let gate = ToolGate::for_context(input.invocation_ctx.as_ref());
            // The call waits under the arguments it was held with, after plugin, callback and
            // screen rewrites; its held event carries them, the checkpoint the script's own.
            let call_id = cp.call.call_id.to_string();
            let held = input
                .invocation_ctx
                .session()
                .held_tool_calls(&input.agent_name, input.invocation_ctx.branch())
                .into_iter()
                .rev()
                .map(|held| held.request)
                .find(|request| {
                    request.tool_name == cp.call.tool
                        && request.function_call_id.as_deref() == Some(call_id.as_str())
                });
            let request = held.unwrap_or_else(|| {
                ToolConfirmationRequest::for_tool(tool.as_ref(), cp.call.args.clone())
                    .with_function_call_id(call_id)
                    .with_acting_context(gate.acting_context().clone())
            });
            match adk_core::confirmation_decision_available(&gate, &request).await {
                Ok(true) => resumes = Some(request),
                Ok(false) if input.incoming.carries_user_input() => waiting = Some((cp, request)),
                Ok(false) => hold = Some(request),
                Err(error) => {
                    yield Err(error);
                    return;
                }
            }
        }
        // The waiting call's fingerprint, with the store it waits in when it is pending there
        // as the turn starts.
        let mut beside = None;
        if let Some((_, request)) = &waiting {
            input.pending = None;
            input.supports_suspension = false;
            let fingerprint = request.fingerprint();
            let gate = ToolGate::for_context(input.invocation_ctx.as_ref());
            let mut watched = None;
            if let Some(store) = &input.invocation_ctx.run_config().approval_store {
                match store.pending(gate.scope()).await {
                    Ok(entries) => {
                        if entries.iter().any(|entry| entry.fingerprint == fingerprint) {
                            watched = Some(store.clone());
                        }
                    }
                    Err(error) => {
                        yield Err(error);
                        return;
                    }
                }
            }
            beside = Some((fingerprint, watched));
        }
        let ctx = input.invocation_ctx.clone();
        let (invocation_id, agent_name) = (input.invocation_id.clone(), input.agent_name.clone());
        let waiting_call = waiting.as_ref().map(|(cp, _)| cp.call.clone());
        // Lane events are sent while a call waits for its resource lane, so they are merged
        // into the loop's stream as they occur; the merged stream ends with the loop.
        let (lane_tx, lane_rx) = tokio::sync::mpsc::unbounded_channel();
        let lane_events = futures::stream::unfold(lane_rx, |mut rx| async move {
            rx.recv().await.map(|event| (Some(Ok(event)), rx))
        });
        let driven = drive_codeact(input, hold, waiting.map(|(_, request)| request), resumes, lane_tx)
            .map(Some)
            .chain(futures::stream::once(async { None }));
        let mut inner = Box::pin(
            futures::stream::select(driven, lane_events)
                .take_while(|item| std::future::ready(item.is_some()))
                .filter_map(std::future::ready),
        );
        while let Some(mut item) = inner.next().await {
            // The turn that answered the message ends; the waiting call's checkpoint stays,
            // unless an identical call this turn made was decided: that closed the call's
            // pending entry and left no decision for it (spec 3.3 §7.3).
            if let (Ok(event), Some((fingerprint, watched))) = (&mut item, &beside)
                && event.actions.state_delta.get(PENDING_STATE_KEY).is_some_and(Value::is_null)
            {
                let answered = match watched {
                    Some(store) => {
                        let gate = ToolGate::for_context(ctx.as_ref());
                        let scope = gate.scope();
                        match (store.pending(scope).await, store.has_decision(scope, fingerprint).await) {
                            (Ok(entries), Ok(decided)) => {
                                !decided && !entries.iter().any(|entry| entry.fingerprint == *fingerprint)
                            }
                            (Err(error), _) | (_, Err(error)) => {
                                tracing::warn!(error = %error, "could not read the approval store; the waiting call keeps its checkpoint");
                                false
                            }
                        }
                    }
                    None => false,
                };
                if !answered {
                    event.actions.state_delta.remove(PENDING_STATE_KEY);
                } else if let Some(call) = &waiting_call {
                    // The waiting call took no decision of its own: it is answered here, or the
                    // session would hold it for good.
                    let mut answer = Event::new(&invocation_id);
                    answer.author = agent_name.clone();
                    answer.llm_response.content = Some(held_call_answer(
                        call,
                        &ResolutionRecord::Value(serde_json::json!({
                            "status": "decided",
                            "detail": "an identical call in a later turn took this call's decision",
                        })),
                        // The identical call ran in its place; this one never did.
                        Some(ToolResultStatus::NotRun),
                    ));
                    yield Ok(answer);
                }
            }
            yield item;
        }
    }
}

/// The CodeAct loop. `hold` re-holds a pending checkpoint's call without asking about it
/// again; `waiting` is the call that waits while this turn answers a new message; `resumes`
/// is the held request of a pending checkpoint's call that has a decision.
fn drive_codeact(
    input: LoopInputs,
    mut hold: Option<ToolConfirmationRequest>,
    waiting: Option<ToolConfirmationRequest>,
    mut resumes: Option<ToolConfirmationRequest>,
    lane_events: tokio::sync::mpsc::UnboundedSender<Event>,
) -> impl Stream<Item = adk_core::Result<Event>> {
    stream! {
        let LoopInputs {
            model, runtime, tools, policy, invocation_ctx, incoming, system_prompt, conversation,
            pending, held_window, invocation_id, agent_name, max_iterations, max_error_chars,
            supports_suspension,
            transfer_targets, generate_content_config, tool_timeout, output_key,
            default_retry_budget, tool_retry_budgets, circuit_breaker_threshold, on_tool_error,
            before_model_callbacks, after_model_callbacks, before_tool_callbacks,
            after_tool_callbacks, after_tool_callbacks_full,
            output_schema, output_max_retries, output_guardrails, decision_gate, post_condition,
            #[cfg(feature = "enhanced-plugins")]
            enhanced_plugin_manager,
        } = input;

        let tool_map = build_tool_map(&tools);
        // Runner plugins and other run-wide hooks reach this agent through the run config.
        let hook_callbacks = HookCallbacks::new(&invocation_ctx.run_config().invocation_hooks);
        let roster = roster(&tool_map);

        // Tool-robustness state for this invocation.
        let unconfirmed_calls = std::sync::Mutex::new(std::collections::HashSet::new());
        let tool_policy = ToolPolicy {
            confirmation: &policy,
            invocation_ctx: &invocation_ctx,
            tool_timeout,
            default_budget: default_retry_budget.as_ref(),
            tool_budgets: &tool_retry_budgets,
            on_tool_error: on_tool_error.as_slice(),
            before_tool: before_tool_callbacks.as_slice(),
            after_tool: after_tool_callbacks.as_slice(),
            after_tool_full: after_tool_callbacks_full.as_slice(),
            hooks: &hook_callbacks,
            decision_gate: decision_gate.as_deref(),
            post_condition: post_condition.as_deref(),
            lane_events: &lane_events,
            unconfirmed_calls: &unconfirmed_calls,
            #[cfg(feature = "enhanced-plugins")]
            plugins: enhanced_plugin_manager.as_deref(),
        };
        let mut circuit = circuit_breaker_threshold.map(CircuitBreaker::new);
        // Tool calls are keyed under the run that started the program, so a call replayed
        // from a checkpoint in a later invocation keeps its idempotency key.
        let run_id = pending
            .as_ref()
            .and_then(|cp| cp.run_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        // Callback context for model-level hooks (the invocation context is also a
        // callback context). Tool-level callbacks get a fresh per-call context.
        let model_ctx: Arc<dyn CallbackContext> = invocation_ctx.clone();
        // Shared with every agent in the invocation through the run config.
        let budget_tracker = invocation_ctx.run_config().budget_tracker.clone();
        // Model calls reserve their upper-bound cost and count against the run budget.
        let model_scope = adk_core::ModelCallScope::for_run(
            invocation_ctx.run_config(),
            invocation_ctx.app_name(),
            invocation_ctx.agent_name(),
        );
        let model_hooks = ModelHooks {
            before: before_model_callbacks.as_slice(),
            after: after_model_callbacks.as_slice(),
            hooks: &hook_callbacks,
            ctx: &model_ctx,
            scope: &model_scope,
            #[cfg(feature = "enhanced-plugins")]
            plugins: enhanced_plugin_manager.as_deref(),
        };

        let mut transcript: Vec<Content>;
        let mut iteration: u32;
        let mut pending_step: Option<RunStep>;

        // Tool-produced state/artifact deltas not yet persisted. Drained into
        // the next yielded event so they reach the session, mirroring how
        // LlmAgent puts each tool's actions on its function-response event.
        let mut pending_actions = EventActions::default();

        // Sources the run's tool calls recorded, which the final result may cite.
        let mut retrieved: Vec<GroundingSource> = Vec::new();

        // Count of output-schema correction retries used so far.
        let mut schema_retries: usize = 0;

        // Whether the transcript carries a message the model has not been sent yet.
        let mut unanswered = false;

        // Set by each script turn that hands control back, so the next model call is
        // preceded by a safe point.
        let mut steering_due = false;

        // ----- self-route: resume a pending checkpoint, or start fresh -----
        match pending {
            None => {
                // The system prompt (including any transfer section) is assembled
                // in `run`; seed it followed by the resolved conversation.
                transcript = std::iter::once(Content::new("user").with_text(system_prompt))
                    .chain(conversation)
                    .collect();
                iteration = 0;
                pending_step = None;
            }
            Some(mut cp) => {
                if cp.tool_roster != roster {
                    yield Err(AdkError::new(
                        ErrorComponent::Agent,
                        ErrorCategory::InvalidInput,
                        "codeact.resume.roster_mismatch",
                        "tool roster changed since suspend; cannot resume continuation",
                    ));
                    return;
                }
                // A script resumed on a decision continues the earlier transcript, so a message
                // this run brought joins it, and every checkpoint after it, until a model request
                // carries it (spec 3.3 §12). A run replayed with a message the transcript already
                // holds brings nothing new. After the script's last model turn the transcript
                // holds only its printed output, so anything else there is such a message.
                let incoming_value = serde_json::to_value(&incoming).ok();
                if cp.disposition == Disposition::AwaitingConfirmation
                    && incoming.carries_user_input()
                    && !cp
                        .transcript
                        .iter()
                        .any(|content| serde_json::to_value(content).ok() == incoming_value)
                {
                    cp.transcript.push(incoming.clone());
                }
                let script_turn =
                    cp.transcript.iter().rposition(|content| content.role == "model");
                unanswered = script_turn.is_some_and(|turn| {
                    cp.transcript[turn + 1..].iter().any(|content| {
                        content.carries_user_input()
                            && !content
                                .parts
                                .first()
                                .and_then(Part::text)
                                .is_some_and(|text| text.starts_with(STDOUT_PREFIX))
                    })
                });
                // Resolve the value/error to feed back. For the dispositions
                // that execute (or decide) a tool now, capture a
                // [`ResolutionRecord`] so we can persist a SAVE-AFTER checkpoint
                // *before* resuming the interpreter — recovery then never re-runs
                // the tool, even if the process crashes mid-resume.
                // A terminal signal raised by a freshly-executed tool on this
                // resume (escalate / skip-summarization / transfer). Checked
                // before resuming the interpreter, mirroring the inline path.
                let mut resume_control = ToolControl::default();
                // A call still waiting for a decision, re-held with its final arguments.
                let mut held: Option<(ToolConfirmationRequest, Option<DateTime<Utc>>)> = None;
                // The status of the answer a call resolved now carries, when the agent wrote it.
                let mut resolved_status: Option<ToolResultStatus> = None;
                let resolution: Option<ResolutionRecord> = match &cp.disposition {
                    // No decision is recorded for the call: it keeps waiting, unasked.
                    Disposition::AwaitingConfirmation if hold.is_some() => {
                        held = hold.take().map(|request| (request, held_window));
                        None
                    }
                    // Recovery re-runs an unfinished call, and a confirmed call runs now.
                    // Both pass through the governed path, which finds the decision.
                    Disposition::PendingResult | Disposition::AwaitingConfirmation => {
                        let tool_ctx = Arc::new(CodeToolContext::new(
                            invocation_ctx.clone(), &run_id, cp.iteration, cp.call.call_id, &tool_map,
                        ));
                        let resuming = resumes.take().map(|request| (request, held_window));
                        match execute_for_resume(
                            &tool_map, tool_ctx, &cp.call, resuming, &tool_policy, &mut circuit,
                        )
                        .await
                        {
                            Resumed::Ready(with, actions, status) => {
                                resume_control =
                                    capture_actions(&mut pending_actions, &mut retrieved, *actions);
                                resolved_status = status;
                                Some(resume_to_record(with))
                            }
                            Resumed::Held(request, window) => {
                                held = Some((request, window));
                                None
                            }
                            Resumed::Abort(error) => {
                                yield Err(error);
                                return;
                            }
                        }
                    }
                    Disposition::Resolved(rec) => Some(rec.clone()),
                    Disposition::AwaitingCompletion { .. } => {
                        completion_for(&incoming, &cp.call.tool, cp.call.call_id)
                            .map(ResolutionRecord::Value)
                    }
                };
                match resolution {
                    // No resolution available yet — keep waiting (re-persist).
                    None => {
                        let mut event = match held {
                            Some((request, window)) => {
                                let waiting = CodeActCheckpoint {
                                    disposition: Disposition::AwaitingConfirmation,
                                    ..cp.clone()
                                };
                                held_event(&invocation_id, &agent_name, &waiting, request, window)
                            }
                            None => suspend_event(&invocation_id, &agent_name, &cp),
                        };
                        flush_actions(&mut event, &mut pending_actions);
                        yield Ok(event);
                        return;
                    }
                    Some(rec) => {
                        // A decided call is answered on the event that records its
                        // resolution, as LlmAgent answers a resumed one (spec 3.3 §7.3).
                        let answer = (cp.disposition == Disposition::AwaitingConfirmation)
                            .then(|| held_call_answer(&cp.call, &rec, resolved_status));
                        // A tool that escalated / requested skip-summarization /
                        // a transfer on this resume ends the run now, before the
                        // result is fed back to the script (matches the inline
                        // path and LlmAgent's terminal actions).
                        if resume_control.is_terminal() {
                            let mut event = control_terminal_event(
                                &invocation_id, &agent_name, &resume_control,
                            );
                            event.llm_response.content = answer;
                            flush_actions(&mut event, &mut pending_actions);
                            yield Ok(event);
                            return;
                        }
                        // SAVE-AFTER: persist the resolution unless this checkpoint
                        // was already `Resolved` (in which case it is on disk).
                        if !matches!(cp.disposition, Disposition::Resolved(_)) {
                            let after = mk_checkpoint(
                                cp.iteration,
                                cp.transcript.clone(),
                                cp.snapshot.clone(),
                                cp.call.clone(),
                                Disposition::Resolved(rec.clone()),
                                &roster,
                                &run_id,
                            );
                            let mut after_ev =
                                checkpoint_event(&invocation_id, &agent_name, &after);
                            after_ev.llm_response.content = answer;
                            flush_actions(&mut after_ev, &mut pending_actions);
                            yield Ok(after_ev);
                        }
                        match runtime.resume(&cp.snapshot, resolution_to_resume(rec)) {
                            Ok(step) => {
                                transcript = cp.transcript;
                                iteration = cp.iteration;
                                pending_step = Some(step);
                            }
                            Err(e) => {
                                yield Err(runtime_err(e));
                                return;
                            }
                        }
                    }
                }
            }
        }

        // ----- main loop -----
        loop {
            let mut step = match pending_step.take() {
                Some(step) => step,
                None => {
                    iteration += 1;
                    if iteration > max_iterations {
                        // Mirror LlmAgent: exceeding the turn budget is an error,
                        // not a silent terminal message.
                        yield Err(AdkError::agent(format!(
                            "max iterations ({max_iterations}) exceeded without a final result"
                        )));
                        return;
                    }
                    // The kill switch is checked before every model call.
                    if let Err(error) = invocation_ctx.run_config().check_governance() {
                        yield Err(error);
                        return;
                    }
                    // The safe point: the last script turn's results are in the transcript and
                    // the next request is not built yet. Taken only once the checks above pass,
                    // so a run they end returns its queued messages to their senders.
                    if std::mem::take(&mut steering_due)
                        && let Some(inbox) = invocation_ctx.steering_inbox()
                    {
                        for message in inbox.drain() {
                            yield Ok(message.to_event(&invocation_id, invocation_ctx.branch()));
                            transcript.push(message.content);
                        }
                    }
                    unanswered = false;
                    // Auto-compaction before the model call, and once more after the model
                    // rejected the request as too long; the system prompt is never compacted.
                    let mut rejected: Option<AdkError> = None;
                    let mut resent = false;
                    let script = loop {
                        let rejection = rejected.take();
                        if let Some(compactor) =
                            invocation_ctx.run_config().history_compactor.clone()
                        {
                            let trigger = if rejection.is_some() {
                                adk_core::CompactionTrigger::ContextLimitExceeded
                            } else {
                                adk_core::CompactionTrigger::BeforeModelCall
                            };
                            let request =
                                adk_core::HistoryCompactionRequest::new(&transcript[1..], trigger)
                                    .with_preamble(&transcript[..1]);
                            match compactor
                                .compact(invocation_ctx.clone(), model.clone(), request)
                                .await
                            {
                                Ok(Some(compacted)) => {
                                    transcript.truncate(1);
                                    transcript.extend(compacted.history);
                                    if let Some(event) = compacted.event {
                                        yield Ok(event);
                                    }
                                }
                                Ok(None) => {
                                    if let Some(error) = rejection {
                                        yield Err(error);
                                        return;
                                    }
                                }
                                Err(error) => {
                                    yield Err(error);
                                    return;
                                }
                            }
                        }
                        match next_script(
                            model.as_ref(),
                            &transcript,
                            &generate_content_config,
                            &model_hooks,
                        )
                        .await
                        {
                            Ok(s) => break s,
                            Err(e)
                                if invocation_ctx.run_config().history_compactor.is_some()
                                    && adk_core::intra_compaction::is_context_limit_error(&e)
                                    && !std::mem::replace(&mut resent, true) =>
                            {
                                rejected = Some(e);
                            }
                            Err(e) => {
                                yield Err(e);
                                return;
                            }
                        }
                    };
                    transcript.push(Content::new("model").with_text(script.clone()));
                    // A parse/compile failure arrives as `RunStep::Raised`, not a
                    // `RuntimeError` — it is handled in the loop like any other
                    // script error and fed back to the model.
                    match runtime.start(&script, "agent") {
                        Ok(step) => step,
                        Err(e) => {
                            yield Err(runtime_err(e));
                            return;
                        }
                    }
                }
            };

            // stdout (`print`) the script emits across this turn, accumulated
            // step by step and surfaced to the model when the turn hands control
            // back so it can see what its code printed. It is also baked into any
            // checkpoint written mid-turn (see `transcript_with_stdout`) so it
            // survives suspend/resume and crash recovery. On a *terminal* outcome
            // (`final_result`, transfer, or a terminal tool signal) the run ends
            // and there is no next turn, so the accumulated output is
            // intentionally not surfaced — the final result is the answer.
            let mut script_output = String::new();

            'script: loop {
                match step {
                    RunStep::Call { call, stdout } => {
                        script_output.push_str(&stdout);
                        let name = call.function_name().to_string();
                        let call_id = call.call_id();

                        let Some(tool) = tool_map.get(&name).cloned() else {
                            match call.resume(ResumeWith::Raise(unknown_tool_message(&name))) {
                                Ok(s) => step = s,
                                Err(e) => {
                                    yield Err(runtime_err(e));
                                    return;
                                }
                            }
                            continue 'script;
                        };

                        // Bind the call's positional + keyword arguments onto the
                        // tool's parameters centrally, so runtimes never need a
                        // schema at the call boundary.
                        let args = bind_call_args(
                            tool.as_ref(),
                            call.positional_args(),
                            call.keyword_args(),
                        );
                        let pcall = PendingToolCall {
                            call_id,
                            tool: name.clone(),
                            args: args.clone(),
                        };

                        // The call counts against the run budget before it starts.
                        if let Some(tracker) = budget_tracker.as_ref()
                            && let Err(exceeded) = tracker.begin_tool_calls(1)
                        {
                            yield Err(exceeded.into());
                            return;
                        }

                        // Long-running deferral (needs suspension).
                        if supports_suspension && tool.is_long_running() {
                            let snapshot = match call.dump() {
                                Ok(s) => s,
                                Err(e) => {
                                    yield Err(runtime_err(e));
                                    return;
                                }
                            };
                            let tool_ctx =
                                Arc::new(CodeToolContext::new(
                                    invocation_ctx.clone(), &run_id, iteration, call_id, &tool_map,
                                ));
                            let exec = match run_tool(&tool, &tool_ctx, args, None, &tool_policy, &mut circuit).await {
                                ToolRun::Finished(exec, _) => exec,
                                ToolRun::Held(request, window) => {
                                    let cp = mk_checkpoint(
                                        iteration,
                                        transcript_with_stdout(
                                            &transcript,
                                            &script_output,
                                            max_error_chars,
                                        ),
                                        snapshot,
                                        pcall,
                                        Disposition::AwaitingConfirmation,
                                        &roster,
                                        &run_id,
                                    );
                                    let mut event = held_event(
                                        &invocation_id, &agent_name, &cp, request, window,
                                    );
                                    flush_actions(&mut event, &mut pending_actions);
                                    yield Ok(event);
                                    return;
                                }
                                ToolRun::Abort(error) => {
                                    yield Err(error);
                                    return;
                                }
                            };
                            let control = capture_actions(&mut pending_actions, &mut retrieved, tool_ctx.actions());
                            // A terminal signal (escalate / skip-summarization /
                            // transfer) ends the run before suspending, matching
                            // the inline path and LlmAgent's terminal actions.
                            if control.is_terminal() {
                                let mut event =
                                    control_terminal_event(&invocation_id, &agent_name, &control);
                                flush_actions(&mut event, &mut pending_actions);
                                yield Ok(event);
                                return;
                            }
                            match exec {
                                Ok(handle) => {
                                    let cp = mk_checkpoint(
                                        iteration,
                                        transcript_with_stdout(
                                            &transcript,
                                            &script_output,
                                            max_error_chars,
                                        ),
                                        snapshot,
                                        pcall,
                                        Disposition::AwaitingCompletion { pending_handle: Some(handle) },
                                        &roster,
                                        &run_id,
                                    );
                                    let mut event = suspend_event(&invocation_id, &agent_name, &cp);
                                    flush_actions(&mut event, &mut pending_actions);
                                    yield Ok(event);
                                    return;
                                }
                                Err(msg) => {
                                    match call.resume(ResumeWith::Raise(msg)) {
                                        Ok(s) => step = s,
                                        Err(e) => {
                                            yield Err(runtime_err(e));
                                            return;
                                        }
                                    }
                                    continue 'script;
                                }
                            }
                        }

                        // Inline tool: bracket with before/after checkpoints when
                        // the runtime can snapshot.
                        let resume = if supports_suspension {
                            let snapshot = match call.dump() {
                                Ok(s) => s,
                                Err(e) => {
                                    yield Err(runtime_err(e));
                                    return;
                                }
                            };
                            // SAVE-BEFORE (carries any deltas captured on resume).
                            let before = mk_checkpoint(
                                iteration,
                                transcript_with_stdout(
                                    &transcript,
                                    &script_output,
                                    max_error_chars,
                                ),
                                snapshot.clone(),
                                pcall.clone(),
                                Disposition::PendingResult,
                                &roster,
                                &run_id,
                            );
                            let mut before_ev = checkpoint_event(&invocation_id, &agent_name, &before);
                            flush_actions(&mut before_ev, &mut pending_actions);
                            yield Ok(before_ev);

                            let tool_ctx =
                                Arc::new(CodeToolContext::new(
                                    invocation_ctx.clone(), &run_id, iteration, call_id, &tool_map,
                                ));
                            let exec = match run_tool(&tool, &tool_ctx, args, None, &tool_policy, &mut circuit).await {
                                ToolRun::Finished(exec, _) => exec,
                                ToolRun::Held(request, window) => {
                                    // Supersedes the SAVE-BEFORE checkpoint: the tool did not run.
                                    let cp = mk_checkpoint(
                                        iteration,
                                        transcript_with_stdout(
                                            &transcript,
                                            &script_output,
                                            max_error_chars,
                                        ),
                                        snapshot,
                                        pcall,
                                        Disposition::AwaitingConfirmation,
                                        &roster,
                                        &run_id,
                                    );
                                    let mut event = held_event(
                                        &invocation_id, &agent_name, &cp, request, window,
                                    );
                                    flush_actions(&mut event, &mut pending_actions);
                                    yield Ok(event);
                                    return;
                                }
                                ToolRun::Abort(error) => {
                                    yield Err(error);
                                    return;
                                }
                            };
                            let control = capture_actions(&mut pending_actions, &mut retrieved, tool_ctx.actions());
                            let resolution = match exec {
                                Ok(v) => ResolutionRecord::Value(v),
                                Err(msg) => ResolutionRecord::Raise(msg),
                            };

                            // A tool that escalated / requested skip-summarization /
                            // a transfer ends the run before the result is fed back
                            // to the script (matches LlmAgent's terminal actions).
                            if control.is_terminal() {
                                let mut event =
                                    control_terminal_event(&invocation_id, &agent_name, &control);
                                flush_actions(&mut event, &mut pending_actions);
                                yield Ok(event);
                                return;
                            }

                            // SAVE-AFTER
                            let after = mk_checkpoint(
                                iteration,
                                transcript_with_stdout(
                                    &transcript,
                                    &script_output,
                                    max_error_chars,
                                ),
                                snapshot,
                                pcall,
                                Disposition::Resolved(resolution.clone()),
                                &roster,
                                &run_id,
                            );
                            let mut after_ev = checkpoint_event(&invocation_id, &agent_name, &after);
                            flush_actions(&mut after_ev, &mut pending_actions);
                            yield Ok(after_ev);
                            resolution_to_resume(resolution)
                        } else {
                            let tool_ctx =
                                Arc::new(CodeToolContext::new(
                                    invocation_ctx.clone(), &run_id, iteration, call_id, &tool_map,
                                ));
                            let exec = match run_tool(&tool, &tool_ctx, args, None, &tool_policy, &mut circuit).await {
                                ToolRun::Finished(exec, _) => exec,
                                ToolRun::Held(request, _) => match &waiting {
                                    // This turn answers a message while another call waits
                                    // for a decision; it cannot wait for a second one.
                                    Some(waiting) if request.fingerprint() == waiting.fingerprint() => {
                                        Err(format!(
                                            "this call to '{name}' is already waiting for a decision; it runs once that decision is made"
                                        ))
                                    }
                                    Some(waiting) => {
                                        let gate = ToolGate::for_context(invocation_ctx.as_ref());
                                        if let Err(error) = adk_core::withdraw_held_call(&gate, &request).await {
                                            yield Err(error);
                                            return;
                                        }
                                        Err(format!(
                                            "tool '{name}' needs a decision, but a call to '{}' is already waiting for one; call it again once that call is decided",
                                            waiting.tool_name
                                        ))
                                    }
                                    // Nothing resumes the call, so a later decision on it must not
                                    // authorize an identical call (spec 3.3 §7.3).
                                    None => {
                                        let gate = ToolGate::for_context(invocation_ctx.as_ref());
                                        if let Err(error) = adk_core::withdraw_held_call(&gate, &request).await {
                                            yield Err(error);
                                            return;
                                        }
                                        Err(format!(
                                            "tool '{name}' requires confirmation but this runtime cannot pause"
                                        ))
                                    }
                                },
                                ToolRun::Abort(error) => {
                                    yield Err(error);
                                    return;
                                }
                            };
                            let control = capture_actions(&mut pending_actions, &mut retrieved, tool_ctx.actions());
                            if control.is_terminal() {
                                let mut event =
                                    control_terminal_event(&invocation_id, &agent_name, &control);
                                flush_actions(&mut event, &mut pending_actions);
                                yield Ok(event);
                                return;
                            }
                            match exec {
                                Ok(v) => ResumeWith::Value(v),
                                Err(msg) => ResumeWith::Raise(msg),
                            }
                        };

                        match call.resume(resume) {
                            Ok(s) => step = s,
                            Err(e) => {
                                yield Err(runtime_err(e));
                                return;
                            }
                        }
                    }
                    RunStep::Complete { value, stdout } => {
                        script_output.push_str(&stdout);
                        match ScriptOutput::decode(value) {
                        ScriptOutput::Observation { value } => {
                            transcript.push(observation_content(&value));
                            break 'script;
                        }
                        ScriptOutput::Error { message } => {
                            transcript.push(error_content(&truncate_middle(&message, max_error_chars)));
                            break 'script;
                        }
                        // The resumed script finished before any model request carried a
                        // message a run brought; the model answers it with the result in view.
                        ScriptOutput::FinalResult { value } if unanswered => {
                            transcript.push(observation_content(&value));
                            break 'script;
                        }
                        ScriptOutput::FinalResult { value } => {
                            // Validate against the output schema, if any. On
                            // failure, feed a correction back to the model and
                            // let it retry, up to `output_max_retries`.
                            if let Some(schema) = &output_schema
                                && let Err(err) = validate_against_schema(&value, schema)
                            {
                                if schema_retries >= output_max_retries {
                                    yield Err(AdkError::agent(format!(
                                        "final result failed schema validation after {output_max_retries} attempts: {err}"
                                    )));
                                    return;
                                }
                                schema_retries += 1;
                                transcript.push(error_content(&format!(
                                    "final_result did not match the required schema: {err}. Return a conforming final_result."
                                )));
                                break 'script;
                            }
                            let mut event = final_event(&invocation_id, &agent_name, &value);
                            // Apply output guardrails to the rendered result
                            // (block or transform, e.g. PII redaction). When a
                            // guardrail transforms the content, the redacted text
                            // — not the raw value — is what gets stored under
                            // `output_key`, so nothing unredacted leaks into state.
                            let mut stored_value = value.clone();
                            let rendered = Content::new("model").with_text(render_final(&value));
                            event.llm_response.citation_metadata =
                                answer_citations(&rendered, &retrieved, None);
                            if !output_guardrails.is_empty() {
                                let original_text = render_final(&value);
                                let content =
                                    Content::new("model").with_text(original_text.clone());
                                let grounding = Grounding {
                                    retrieved: &retrieved,
                                    citations: event.llm_response.citation_metadata.as_ref(),
                                };
                                match enforce_final_output(&output_guardrails, &content, grounding)
                                    .await
                                {
                                    Ok(screened) => {
                                        let guarded_text: String = screened
                                            .content
                                            .parts
                                            .iter()
                                            .filter_map(|p| p.text())
                                            .collect();
                                        if guarded_text != original_text {
                                            event.llm_response.citation_metadata = answer_citations(
                                                &screened.content,
                                                &retrieved,
                                                None,
                                            );
                                            stored_value = Value::String(guarded_text);
                                        }
                                        screened.warnings.record_on(&mut event);
                                        event.llm_response.content = Some(screened.content);
                                    }
                                    Err(e) => {
                                        yield Err(e);
                                        return;
                                    }
                                }
                            }
                            if let Some(key) = &output_key {
                                event.actions.state_delta.insert(key.clone(), stored_value);
                            }
                            flush_actions(&mut event, &mut pending_actions);
                            yield Ok(event);
                            return;
                        }
                        ScriptOutput::TransferToAgent { agent_name: target } => {
                            if transfer_targets.iter().any(|n| n == &target) {
                                let mut event = transfer_event(&invocation_id, &agent_name, &target);
                                flush_actions(&mut event, &mut pending_actions);
                                yield Ok(event);
                                return;
                            }
                            // Unknown target: tell the model and let it retry.
                            transcript.push(error_content(&format!(
                                "cannot transfer to '{target}'; valid agents: {}",
                                roster_list(&transfer_targets)
                            )));
                            break 'script;
                        }
                        }
                    }
                    RunStep::Raised { message, stdout } => {
                        script_output.push_str(&stdout);
                        transcript.push(error_content(&truncate_middle(&message, max_error_chars)));
                        break 'script;
                    }
                }
            }

            // The turn handed control back to the model: surface any stdout the
            // script printed so the model can see its own output next turn.
            if !script_output.is_empty() {
                transcript.push(stdout_content(&truncate_middle(&script_output, max_error_chars)));
            }
            steering_due = true;
        }
    }
}

/// How a resumed or recovered call ended.
enum Resumed {
    /// The value or error to feed back, with the actions the tool set and the status of an
    /// answer the agent wrote.
    Ready(ResumeWith, Box<EventActions>, Option<ToolResultStatus>),
    /// The call still needs a confirmation decision, with when its approval window closes.
    Held(ToolConfirmationRequest, Option<DateTime<Utc>>),
    /// The run must end.
    Abort(AdkError),
}

/// Execute a tool to produce the value/error fed back into a resumed
/// continuation (used on recovery for `PendingResult`/confirmed calls).
///
/// `resumes` is the held request of a confirmed call, with the approval window recorded when
/// it was held, so the governed path answers the call with the decision recorded for that
/// request and never extends the window. The returned actions are the tool's, which
/// the caller captures so their deltas ride on the next persisted event and any terminal
/// signal (escalate / skip-summarization / transfer) ends the run before resuming the
/// interpreter, exactly as the inline path does.
async fn execute_for_resume(
    tools: &ToolMap,
    tool_ctx: Arc<CodeToolContext>,
    call: &PendingToolCall,
    resumes: Option<(ToolConfirmationRequest, Option<DateTime<Utc>>)>,
    policy: &ToolPolicy<'_>,
    circuit: &mut Option<CircuitBreaker>,
) -> Resumed {
    match tools.get(&call.tool) {
        Some(tool) => {
            let (result, status) = match run_tool(
                tool,
                &tool_ctx,
                call.args.clone(),
                resumes,
                policy,
                circuit,
            )
            .await
            {
                ToolRun::Finished(Ok(v), status) => (ResumeWith::Value(v), status),
                ToolRun::Finished(Err(msg), status) => (ResumeWith::Raise(msg), status),
                ToolRun::Held(request, window) => return Resumed::Held(request, window),
                ToolRun::Abort(error) => return Resumed::Abort(error),
            };
            Resumed::Ready(result, Box::new(tool_ctx.actions()), status)
        }
        None => Resumed::Ready(
            ResumeWith::Raise(unknown_tool_message(&call.tool)),
            Box::default(),
            Some(ToolResultStatus::NotRun),
        ),
    }
}

/// An answer the agent wrote for a call that did not complete: the script's value, or an error
/// raised into it for a tool in an ordered batch ([`Tool::batch_group`]), so the script stops at
/// the call as `LlmAgent` stops the batch.
fn batch_answer(tool: &dyn Tool, answer: Value) -> Result<Value, String> {
    match tool.batch_group() {
        Some(_) => Err(render_value(&answer)),
        None => Ok(answer),
    }
}

/// How one tool call ended.
enum ToolRun {
    /// A value to feed back into the script, or a message to raise in it, with the status of
    /// the answer when the agent, not the tool, wrote it.
    Finished(Result<Value, String>, Option<ToolResultStatus>),
    /// The call needs a confirmation decision that does not exist yet, with when its
    /// approval window closes.
    Held(ToolConfirmationRequest, Option<DateTime<Utc>>),
    /// The run must end: the kill switch is set, or the approval service failed.
    Abort(AdkError),
}

/// Execute a tool with the full robustness policy and report a single outcome.
///
/// In order: a tripped circuit breaker short-circuits with an error; before-tool
/// plugins and callbacks may rewrite the arguments or answer the call; the governed
/// path (policy, guardrails, confirmation) authorizes the final arguments; the tool
/// runs under a timeout, retrying per its [`RetryBudget`]; the circuit breaker
/// records success/failure; and on ultimate failure the `on_tool_error` callbacks
/// are tried for a fallback value. `resumes` is the held request the call resumes, if it
/// is one, with the approval window recorded when it was held.
async fn run_tool(
    tool: &Arc<dyn Tool>,
    tool_ctx: &Arc<CodeToolContext>,
    args: Value,
    resumes: Option<(ToolConfirmationRequest, Option<DateTime<Utc>>)>,
    policy: &ToolPolicy<'_>,
    circuit: &mut Option<CircuitBreaker>,
) -> ToolRun {
    let name = tool.name().to_string();

    if let Some(cb) = circuit.as_ref()
        && cb.is_open(&name)
    {
        return ToolRun::Finished(
            Err(format!(
                "tool '{name}' is temporarily disabled after {} consecutive failures",
                cb.threshold
            )),
            Some(ToolResultStatus::NotRun),
        );
    }

    match run_authorized_tool(tool, tool_ctx, args, resumes, policy, circuit).await {
        Ok(outcome) => outcome,
        Err((message, status)) => ToolRun::Finished(Err(message), Some(status)),
    }
}

/// The body of [`run_tool`] after the circuit-breaker check, with `?` for raised
/// messages and their status.
async fn run_authorized_tool(
    tool: &Arc<dyn Tool>,
    tool_ctx: &Arc<CodeToolContext>,
    args: Value,
    resumes: Option<(ToolConfirmationRequest, Option<DateTime<Utc>>)>,
    policy: &ToolPolicy<'_>,
    circuit: &mut Option<CircuitBreaker>,
) -> Result<ToolRun, (String, ToolResultStatus)> {
    let name = tool.name().to_string();

    // before-tool plugins: rewrite args or short-circuit with a synthetic result.
    #[cfg(feature = "enhanced-plugins")]
    let args = match policy.plugins {
        Some(epm) => match epm
            .run_before_tool_call(tool.clone(), args, tool_ctx.clone() as Arc<dyn CallbackContext>)
            .await
        {
            Ok(BeforeToolCallResult::Continue(modified)) => modified,
            Ok(BeforeToolCallResult::ShortCircuit(result)) => {
                return Ok(ToolRun::Finished(Ok(result), None));
            }
            Err(e) => return Err((e.to_string(), ToolResultStatus::NotRun)),
        },
        None => args,
    };

    // before-tool callbacks: the first to return content short-circuits the call
    // (its value is fed back into the script as if the tool had returned it).
    if !policy.hooks.before_tool.is_empty() || !policy.before_tool.is_empty() {
        let cb_ctx: Arc<dyn CallbackContext> = Arc::new(ToolCallbackContext::new(
            tool_ctx.clone() as Arc<dyn CallbackContext>,
            name.clone(),
            args.clone(),
        ));
        for callback in policy.hooks.before_tool.iter().chain(policy.before_tool) {
            // A panic fails the call closed, as an error does.
            match adk_core::guard_callback("before-tool callback", callback(cb_ctx.clone())).await {
                Ok(Some(content)) => {
                    return Ok(ToolRun::Finished(Ok(content_to_tool_value(&content)), None));
                }
                Ok(None) => continue,
                Err(e) => return Err((e.to_string(), ToolResultStatus::NotRun)),
            }
        }
    }

    // The governed path sees the final arguments, after every rewrite above.
    let invocation_ctx = policy.invocation_ctx;
    // A repeat of a call that ran unconfirmed could do its effect twice, so a person decides it.
    let repeats_unconfirmed = policy
        .unconfirmed_calls
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&adk_core::tool_call_fingerprint(&name, &args));
    // A tool can require a decision for a call it is asked to make, as in `LlmAgent`.
    let requires_confirmation = policy.confirmation.requires_confirmation(&name)
        || invocation_ctx.requires_tool_confirmation(&name)
        || tool.requires_confirmation(&args)
        || repeats_unconfirmed;
    let mut call = GovernedCall::for_tool(tool.as_ref(), tool_ctx.function_call_id(), args)
        .requiring_confirmation(requires_confirmation);
    // A resumed call is answered by the decision recorded for its held request, as in
    // `LlmAgent`: the decision gate is not asked again, so a fresh answer cannot run a call a
    // person declined.
    let mut held_window = None;
    if let Some((held, window)) = resumes.filter(|(held, _)| held.tool_name == name) {
        call = call.resuming(held);
        held_window = window;
    }
    let mut gate = ToolGate::for_context(invocation_ctx.as_ref());
    if let Some(decision_gate) = policy.decision_gate {
        gate = gate.with_decision_gate(decision_gate);
    }
    let facts = adk_core::CallFacts::of(tool.as_ref(), &call.args).with_held_window(held_window);
    let args = match authorize_tool_call_outcome(&gate, call, facts).await {
        Ok(ToolGateOutcome::Execute { args, source, .. }) => {
            // Each context serves one call, which is authorized once.
            let _ = tool_ctx.confirmation_source.set(source);
            args
        }
        Ok(ToolGateOutcome::Refuse { reason, confirmation, .. }) => {
            let message = match confirmation {
                Some(ToolConfirmationDecision::Deny) => denied_message(&name),
                _ => reason,
            };
            return Err((message, ToolResultStatus::Refused));
        }
        Ok(ToolGateOutcome::Pending { request, expires_at, .. }) => {
            return Ok(ToolRun::Held(request, expires_at));
        }
        // The script reads the note as the call's value, not an error, as `LlmAgent`'s model
        // does (spec 3.8 §7.11). A call of an ordered batch raises it, so the script stops as
        // `LlmAgent` stops the batch.
        Ok(ToolGateOutcome::ReturnUnmade { note, .. }) => {
            let answer = serde_json::json!({ "status": "not_run", "note": note });
            return Ok(ToolRun::Finished(
                batch_answer(tool.as_ref(), answer),
                Some(ToolResultStatus::Unmade),
            ));
        }
        Ok(ToolGateOutcome::NotNow { reason, .. }) => {
            return Err((reason, ToolResultStatus::NotRun));
        }
        // An outcome this agent does not know is not an authorization to run.
        Ok(_) => {
            return Err((
                format!("Tool '{name}' was not run: the governed path did not authorize it"),
                ToolResultStatus::NotRun,
            ));
        }
        Err(error) => return Ok(ToolRun::Abort(error)),
    };

    // The tool's resource lane, taken after authorization, so an approval wait never holds it,
    // and before the timeout starts, so time queued is not counted against the call, as in
    // `LlmAgent` (spec 3.8 §7.11). A freeze while queued ends the step at the check below, and
    // a task paused after authorization holds the call here.
    let (lane, lane_refusal) = match tool.resource_lane() {
        None => {
            (None, adk_core::wait_while_task_paused(invocation_ctx.run_config(), &name).await.err())
        }
        Some(lane) => {
            let report = |state| {
                let mut event = Event::tool_lane(
                    invocation_ctx.invocation_id(),
                    invocation_ctx.agent_name(),
                    tool_ctx.function_call_id(),
                    name.as_str(),
                    lane,
                    state,
                );
                event.branch = invocation_ctx.branch().to_string();
                // The receiver lives as long as the run's stream.
                let _ = policy.lane_events.send(event);
                std::future::ready(())
            };
            match adk_core::take_resource_lane(
                invocation_ctx.resource_lanes().as_ref(),
                invocation_ctx.run_config(),
                invocation_ctx.app_name(),
                lane,
                report,
            )
            .await
            {
                Ok(permit) => (Some(permit), None),
                Err(refusal) => (None, Some(refusal)),
            }
        }
    };

    // A non-idempotent call executes at most once per idempotency key. A ledger
    // answer is raised into the script, so the code sees that the call did not run.
    let effect = tool.effect();
    let ledgered = match crate::tool_ledger::begin_ledgered_call(
        invocation_ctx.as_ref(),
        effect,
        tool_ctx.idempotency_key(),
        &name,
        &args,
    )
    .await
    {
        Ok(Ok(ledgered)) => ledgered,
        Ok(Err(answer)) => {
            return Ok(ToolRun::Finished(Err(render_value(&answer.response)), Some(answer.status)));
        }
        Err(error) => return Ok(ToolRun::Abort(error)),
    };

    // The kill switch again, after the lane wait and the ledger write, which can take long
    // enough for a freeze to arrive: a call it refuses now never starts (spec 3.1 I20). The
    // step ends as at authorization, and the begun record is completed with the not-run text,
    // so a replay is answered the same way.
    if let Some(refusal) =
        lane_refusal.or_else(|| invocation_ctx.run_config().check_governance().err())
    {
        if let Some(ledgered) = ledgered {
            ledgered.complete(&name, None, &adk_core::not_run_text(&refusal)).await;
        }
        return Ok(ToolRun::Abort(refusal));
    }

    // Only a call that cannot repeat a side effect is retried, and only after a
    // retryable error.
    let budget = policy.budget_for(&name).filter(|_| effect.is_retry_safe());
    let max_attempts = budget.map(|b| b.max_retries + 1).unwrap_or(1);
    let timeout = tool.timeout_override().unwrap_or(Some(policy.tool_timeout));
    // Actions are reset before each retry, so a failed attempt's state delta and
    // escalation are never committed.
    let initial_actions = tool_ctx.actions();

    let started = std::time::Instant::now();
    let mut last_error = String::new();
    let mut last_failure: Option<Arc<AdkError>> = None;
    let mut value = None;
    // Set when the last attempt ended mid-flight (timeout or panic), so its side
    // effect may or may not have happened.
    let mut interrupted = false;
    // 0-based index of the attempt that produced the outcome (the successful
    // attempt, or the last failed one). Surfaced via `ToolOutcome::attempt`.
    let mut final_attempt: u32 = 0;
    for attempt in 0..max_attempts {
        if attempt > 0 {
            if let Some(budget) = budget {
                tokio::time::sleep(budget.backoff_delay(attempt)).await;
            }
            // A retry is a new start, and none begins once a freeze is observed; the last
            // attempt's failure stands.
            if invocation_ctx.run_config().check_governance().is_err() {
                break;
            }
            tool_ctx.set_actions(initial_actions.clone());
        }
        final_attempt = attempt;
        let call = adk_core::ModelCallScope::within_tool(
            tool_ctx.as_ref(),
            tool.execute(tool_ctx.clone(), args.clone()),
        );
        // A delegated agent's call that names the lane takes it from this call.
        let execution = async {
            match &lane {
                Some(permit) => permit.hold_while(call).await,
                None => call.await,
            }
        };
        let bounded = async {
            match timeout {
                Some(limit) => tokio::time::timeout(limit, execution).await.map_err(|_| limit),
                None => Ok(execution.await),
            }
        };
        // Catch panics so a misbehaving tool surfaces as a script-level error
        // rather than aborting the whole loop (matches LlmAgent).
        let retryable =
            match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(bounded)).await {
                Ok(Ok(Ok(v))) => {
                    value = Some(v);
                    interrupted = false;
                    break;
                }
                Ok(Ok(Err(err))) => {
                    last_error = tool_error_message(&err);
                    interrupted = false;
                    let retryable = err.is_retryable();
                    last_failure = Some(Arc::new(err));
                    retryable
                }
                Ok(Err(limit)) => {
                    last_error = format!("tool timed out after {limit:?}");
                    last_failure = Some(Arc::new(AdkError::new(
                        ErrorComponent::Tool,
                        ErrorCategory::Timeout,
                        "tool.timeout",
                        last_error.clone(),
                    )));
                    interrupted = true;
                    true
                }
                Err(_) => {
                    last_error = format!("tool '{name}' panicked during execution");
                    last_failure = Some(Arc::new(AdkError::new(
                        ErrorComponent::Tool,
                        ErrorCategory::Internal,
                        "tool.panicked",
                        last_error.clone(),
                    )));
                    interrupted = true;
                    false
                }
            };
        if !retryable {
            break;
        }
    }

    let outcome_unknown = interrupted && effect == ToolEffect::NonIdempotent;
    if outcome_unknown
        && let Err(error) = crate::tool_ledger::record_outcome_unknown(
            invocation_ctx.as_ref(),
            &name,
            &args,
            "interrupted",
        )
        .await
    {
        return Ok(ToolRun::Abort(error));
    }
    // A call that ran is checked against the state it expected while it still holds its lane,
    // and one the check does not confirm is answered as `LlmAgent` answers it (spec 3.8 §7.11).
    let checked = match (policy.post_condition, &value) {
        (Some(check), Some(_)) => match tool.call_intent(&args).expectation {
            Some(expectation) => {
                let checked = adk_core::verify_post_condition(
                    invocation_ctx.run_config(),
                    check,
                    &name,
                    &expectation,
                )
                .await;
                Some((checked, expectation))
            }
            None => None,
        },
        (Some(_) | None, _) => None,
    };
    let unconfirmed = checked
        .as_ref()
        .and_then(|(checked, expectation)| checked.unconfirmed(&name, expectation, effect));
    let unchecked = matches!(checked, Some((adk_core::PostConditionCheck::Unchecked { .. }, _)));
    if let Some(unconfirmed) = &unconfirmed
        && unconfirmed.repeat_needs_approval
    {
        let cause = if unchecked { "post_condition_unchecked" } else { "post_condition_unmet" };
        if let Err(error) =
            crate::tool_ledger::record_outcome_unknown(invocation_ctx.as_ref(), &name, &args, cause)
                .await
        {
            return Ok(ToolRun::Abort(error));
        }
        // A repeat of the call in this run waits for a person.
        policy
            .unconfirmed_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(adk_core::tool_call_fingerprint(&name, &args));
    }
    // A call that ended mid-flight, or ran without its check being made, keeps its begun
    // record, so a replay is answered with an unknown outcome instead of executing again. Any
    // other record says what happened: a call that ran is recorded as succeeded, also when its
    // check was unmet.
    if let Some(ledgered) = ledgered
        && !outcome_unknown
        && !(unchecked && unconfirmed.is_some())
    {
        ledgered.complete(&name, value.as_ref(), &last_error).await;
    }
    // What the script and the after-tool callbacks see when the call failed.
    let failure = if outcome_unknown {
        crate::tool_ledger::interrupted_call_response(&last_error)
    } else {
        serde_json::json!({ "error": last_error })
    };
    let failure_message = if outcome_unknown { render_value(&failure) } else { last_error.clone() };

    let tool_succeeded = value.is_some();
    if let Some(cb) = circuit.as_mut() {
        cb.record(&name, tool_succeeded);
    }
    // The unconfirmed answer is the step's answer: no after-tool stage replaces it.
    if let Some(unconfirmed) = unconfirmed {
        return Ok(ToolRun::Finished(
            batch_answer(tool.as_ref(), unconfirmed.response),
            Some(unconfirmed.status),
        ));
    }
    // The status of a failure, as `LlmAgent` reports it. A value that stands in for the result
    // (a fallback or a callback's) has none, except an unknown outcome, which no value settles.
    let failure_status = match last_failure.as_deref() {
        _ if outcome_unknown => ToolResultStatus::OutcomeUnknown,
        Some(error) => ToolResultStatus::of_tool_error(error),
        None => ToolResultStatus::Failed,
    };
    let unknown = outcome_unknown.then_some(ToolResultStatus::OutcomeUnknown);
    let withheld = unknown.unwrap_or(ToolResultStatus::Withheld);

    let outcome = ToolOutcome {
        tool_name: name.clone(),
        tool_args: args.clone(),
        success: tool_succeeded,
        duration: started.elapsed(),
        error_message: (!tool_succeeded).then(|| last_error.clone()),
        error: if tool_succeeded { None } else { last_failure },
        attempt: final_attempt,
    };

    let mut result = match value {
        Some(v) => Ok(v),
        None => {
            // Try fallbacks; the first to return a value wins. As in LlmAgent,
            // after-tool callbacks still see the original failed outcome even
            // when an on-tool-error fallback supplies the response value.
            let mut fallback = None;
            for callback in policy.hooks.on_tool_error.iter().chain(policy.on_tool_error) {
                match callback(
                    tool_ctx.clone() as Arc<dyn CallbackContext>,
                    tool.clone(),
                    args.clone(),
                    last_error.clone(),
                )
                .await
                {
                    Ok(Some(result)) => {
                        fallback = Some(result);
                        break;
                    }
                    Ok(None) => continue,
                    Err(err) => {
                        tracing::warn!(error = %err.diagnostics(), "on_tool_error callback failed");
                        break;
                    }
                }
            }
            fallback.ok_or(failure_message)
        }
    };

    // Legacy after-tool callbacks (content-returning), then the rich
    // after-tool-full callbacks (value-returning); the first of each to return
    // Some replaces the tool result fed back into the script. They run for both
    // success and failure, with `ToolOutcome` carrying success/error metadata,
    // matching LlmAgent.
    if !policy.hooks.after_tool.is_empty()
        || !policy.after_tool.is_empty()
        || !policy.after_tool_full.is_empty()
    {
        let outcome_ctx: Arc<dyn CallbackContext> = Arc::new(ToolOutcomeContext::new(
            tool_ctx.clone() as Arc<dyn CallbackContext>,
            outcome,
        ));
        let cb_ctx: Arc<dyn CallbackContext> =
            Arc::new(ToolCallbackContext::new(outcome_ctx, name.clone(), args.clone()));
        for callback in policy.hooks.after_tool.iter().chain(policy.after_tool) {
            match callback(cb_ctx.clone()).await {
                Ok(Some(content)) => {
                    result = Ok(content_to_tool_value(&content));
                    break;
                }
                Ok(None) => continue,
                Err(e) => return Err((e.to_string(), withheld)),
            }
        }
        let callback_value = match &result {
            Ok(value) => value.clone(),
            Err(_) => failure.clone(),
        };
        for callback in policy.after_tool_full {
            match callback(cb_ctx.clone(), tool.clone(), args.clone(), callback_value.clone()).await
            {
                Ok(Some(modified)) => {
                    result = Ok(modified);
                    break;
                }
                Ok(None) => continue,
                Err(e) => return Err((e.to_string(), withheld)),
            }
        }
    }

    let result = result.map_err(|message| (message, failure_status))?;

    // after-tool plugins may transform the successful result last.
    #[cfg(feature = "enhanced-plugins")]
    if let Some(epm) = policy.plugins {
        return match epm
            .run_after_tool_call(
                tool.clone(),
                &args,
                result,
                tool_ctx.clone() as Arc<dyn CallbackContext>,
            )
            .await
        {
            Ok(AfterToolCallResult::Continue(modified)) => {
                Ok(ToolRun::Finished(Ok(modified), unknown))
            }
            Err(e) => Err((e.to_string(), withheld)),
        };
    }
    Ok(ToolRun::Finished(Ok(result), unknown))
}

/// Run-control signals a tool may raise via its [`EventActions`].
///
/// Any of these ends the run before the result is fed back into the script,
/// mirroring how `LlmAgent` treats `escalate`/`skip_summarization` as terminal
/// and forwards a tool-set `transfer_to_agent`.
#[derive(Default)]
struct ToolControl {
    escalate: bool,
    skip_summarization: bool,
    transfer_to_agent: Option<String>,
}

impl ToolControl {
    /// Whether any signal requires ending the run now.
    fn is_terminal(&self) -> bool {
        self.escalate || self.skip_summarization || self.transfer_to_agent.is_some()
    }
}

/// Merge a tool's resulting data deltas (state, artifacts, route, grounding
/// sources) into the pending accumulator and return the run-control signals it
/// raised. Mirrors LlmAgent, which forwards the full tool `EventActions` onto the
/// tool event. Grounding sources are also kept in `retrieved`, the run's
/// evidence for the final result's citations.
fn capture_actions(
    pending: &mut EventActions,
    retrieved: &mut Vec<GroundingSource>,
    actions: EventActions,
) -> ToolControl {
    retrieved.extend(actions.grounding_sources.iter().cloned());
    pending.grounding_sources.extend(actions.grounding_sources);
    for (key, value) in actions.state_delta {
        pending.state_delta.insert(key, value);
    }
    for (key, version) in actions.artifact_delta {
        pending.artifact_delta.insert(key, version);
    }
    if let Some(route) = actions.route {
        pending.route = Some(route);
    }
    ToolControl {
        escalate: actions.escalate,
        skip_summarization: actions.skip_summarization,
        transfer_to_agent: actions.transfer_to_agent,
    }
}

/// Drain accumulated tool deltas into an event's actions so the Runner persists
/// them, leaving the accumulator empty. Tool keys are merged alongside any
/// pending-checkpoint key already on the event.
fn flush_actions(event: &mut Event, pending: &mut EventActions) {
    for (key, value) in std::mem::take(&mut pending.state_delta) {
        event.actions.state_delta.insert(key, value);
    }
    for (key, version) in std::mem::take(&mut pending.artifact_delta) {
        event.actions.artifact_delta.insert(key, version);
    }
    if let Some(route) = pending.route.take() {
        event.actions.route = Some(route);
    }
    event.actions.grounding_sources.append(&mut pending.grounding_sources);
}

/// A terminal event raised by a tool's control signals (escalation,
/// skip-summarization, or transfer). Clears the pending checkpoint and forwards
/// the signals to the Runner, mirroring LlmAgent's terminal tool actions.
fn control_terminal_event(invocation_id: &str, agent_name: &str, control: &ToolControl) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = agent_name.to_string();
    event.actions.escalate = control.escalate;
    event.actions.skip_summarization = control.skip_summarization;
    event.actions.transfer_to_agent = control.transfer_to_agent.clone();
    event.actions.state_delta.insert(PENDING_STATE_KEY.to_string(), Value::Null);
    event
}

fn mk_checkpoint(
    iteration: u32,
    transcript: Vec<Content>,
    snapshot: Vec<u8>,
    call: PendingToolCall,
    disposition: Disposition,
    roster: &[String],
    run_id: &str,
) -> CodeActCheckpoint {
    CodeActCheckpoint {
        iteration,
        transcript,
        snapshot,
        call,
        disposition,
        tool_roster: roster.to_vec(),
        run_id: Some(run_id.to_string()),
    }
}

fn resolution_to_resume(resolution: ResolutionRecord) -> ResumeWith {
    match resolution {
        ResolutionRecord::Value(v) => ResumeWith::Value(v),
        ResolutionRecord::Raise(m) => ResumeWith::Raise(m),
    }
}

/// Convert a freshly-produced [`ResumeWith`] into a persistable
/// [`ResolutionRecord`] for a SAVE-AFTER checkpoint.
fn resume_to_record(with: ResumeWith) -> ResolutionRecord {
    match with {
        ResumeWith::Value(v) => ResolutionRecord::Value(v),
        ResumeWith::Raise(m) => ResolutionRecord::Raise(m),
    }
}

/// Extract a tool result value from callback-supplied [`Content`].
///
/// A `FunctionResponse` part's payload is used directly; otherwise the
/// concatenated text is wrapped as a JSON string so the script always receives
/// a value to continue with.
fn content_to_tool_value(content: &Content) -> Value {
    for part in &content.parts {
        if let Part::FunctionResponse { function_response, .. } = part {
            return function_response.response.clone();
        }
    }
    let text: String = content.parts.iter().filter_map(|p| p.text()).collect();
    Value::String(text)
}

/// The response that answers a call held for confirmation once it is decided:
/// [`held_tool_calls`](adk_core::held_tool_calls) holds a call until a response with its ID,
/// and compaction never passes a held call (spec 3.3 §7.3). The model is never sent it: a
/// CodeAct model issues no function calls, and the history leaves out a response that
/// answers none. `status` is the answer's status when the agent, not the tool, wrote it.
fn held_call_answer(
    call: &PendingToolCall,
    rec: &ResolutionRecord,
    status: Option<ToolResultStatus>,
) -> Content {
    let response = match rec {
        ResolutionRecord::Value(value) => value.clone(),
        ResolutionRecord::Raise(message) => serde_json::json!({ "error": message }),
    };
    let mut part = Part::FunctionResponse {
        function_response: adk_core::FunctionResponseData::new(call.tool.clone(), response),
        id: Some(call.call_id.to_string()),
        annotations: None,
    };
    if let Some(status) = status {
        part.set_tool_result_status(status, None);
    }
    Content { role: "function".to_string(), parts: vec![part] }
}

/// A durability event: persists the checkpoint to session state, no content.
///
/// Serializing a [`CodeActCheckpoint`] cannot fail (it is plain data), so a
/// serialization error here is a programming bug, not a recoverable condition.
fn checkpoint_event(invocation_id: &str, agent_name: &str, cp: &CodeActCheckpoint) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = agent_name.to_string();
    let value = serde_json::to_value(cp).expect("CodeActCheckpoint serialization cannot fail");
    event.actions.state_delta.insert(PENDING_STATE_KEY.to_string(), value);
    event
}

/// A suspend event: persists the checkpoint and carries the HITL / long-running
/// signal so the caller knows what's awaited.
fn suspend_event(invocation_id: &str, agent_name: &str, cp: &CodeActCheckpoint) -> Event {
    let mut event = checkpoint_event(invocation_id, agent_name, cp);
    match &cp.disposition {
        Disposition::AwaitingConfirmation => {
            event.actions.tool_confirmation = Some(ToolConfirmationRequest {
                tool_name: cp.call.tool.clone(),
                function_call_id: Some(cp.call.call_id.to_string()),
                args: cp.call.args.clone(),
                acting: None,
                origin: None,
                evidence: Vec::new(),
            });
            // Mark the turn as interrupted and carry a human-readable prompt,
            // mirroring LlmAgent's confirmation interrupt event.
            event.llm_response.interrupted = true;
            event.llm_response.turn_complete = true;
            event.llm_response.content = Some(Content::new("model").with_text(format!(
                "Tool confirmation required for '{}'. Provide approve/deny decision to continue.",
                cp.call.tool
            )));
        }
        Disposition::AwaitingCompletion { .. } => {
            event.long_running_tool_ids = vec![cp.call.tool.clone()];
            let mut content = Content::new("model");
            content.parts.push(Part::FunctionCall {
                name: cp.call.tool.clone(),
                args: cp.call.args.clone(),
                id: Some(cp.call.call_id.to_string()),
                thought_signature: None,
            });
            event.llm_response.content = Some(content);
        }
        Disposition::PendingResult | Disposition::Resolved(_) => {}
    }
    event
}

/// A suspend event for a call held for confirmation, carrying the request with the
/// call's final arguments — the ones a decision's fingerprint must match.
fn held_event(
    invocation_id: &str,
    agent_name: &str,
    cp: &CodeActCheckpoint,
    request: ToolConfirmationRequest,
    window: Option<DateTime<Utc>>,
) -> Event {
    let mut event = suspend_event(invocation_id, agent_name, cp);
    event.actions.tool_confirmation = Some(request);
    // The window rides with the checkpoint, so a resume reads it rather than a fresh one.
    if let Some(at) = window
        && let Some(Value::Object(checkpoint)) =
            event.actions.state_delta.get_mut(PENDING_STATE_KEY)
    {
        checkpoint.insert(
            HELD_WINDOW_STATE_FIELD.to_string(),
            Value::String(at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)),
        );
    }
    event
}

/// The field of a held call's checkpoint in session state that records when its approval
/// window closes, beside the checkpoint's own fields.
const HELD_WINDOW_STATE_FIELD: &str = "approvalExpiresAt";

/// A final result event: clears the pending checkpoint from session state.
fn final_event(invocation_id: &str, agent_name: &str, value: &Value) -> Event {
    terminal_event(invocation_id, agent_name, &render_final(value))
}

/// A terminal event with the given text that clears the pending checkpoint.
fn terminal_event(invocation_id: &str, agent_name: &str, text: &str) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = agent_name.to_string();
    event.llm_response.content = Some(Content::new("model").with_text(text));
    event.actions.state_delta.insert(PENDING_STATE_KEY.to_string(), Value::Null);
    event
}

/// A transfer event: hands control to `target` and clears the pending
/// checkpoint. Mirrors how [`LlmAgent`](crate::LlmAgent) signals a transfer via
/// `EventActions::transfer_to_agent`.
fn transfer_event(invocation_id: &str, agent_name: &str, target: &str) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = agent_name.to_string();
    event.actions.transfer_to_agent = Some(target.to_string());
    event.actions.state_delta.insert(PENDING_STATE_KEY.to_string(), Value::Null);
    event
}

/// The prompt section that reveals the `transfer_to_agent` output and lists the
/// valid targets. Appended to the system prompt only when targets exist.
fn transfer_prompt(targets: &[String]) -> String {
    format!(
        "You may also hand the task to another agent by returning a value tagged \
\"transfer_to_agent\":\n- {{\"type\": \"transfer_to_agent\", \"agent_name\": \"...\"}}: \
transfer control to that agent; this ends your turn.\nValid agents: {}.",
        roster_list(targets)
    )
}

/// Render a list of agent names for a prompt or error message.
fn roster_list(targets: &[String]) -> String {
    targets.join(", ")
}

/// The model-call hooks applied around each [`next_script`] request: legacy
/// before/after-model callbacks plus the optional enhanced-plugin pipeline.
struct ModelHooks<'a> {
    before: &'a [BeforeModelCallback],
    after: &'a [AfterModelCallback],
    /// The run's invocation hooks, iterated ahead of `before` and `after`.
    hooks: &'a HookCallbacks,
    ctx: &'a Arc<dyn CallbackContext>,
    /// The run budget and spend ledger model calls count against.
    scope: &'a adk_core::ModelCallScope,
    #[cfg(feature = "enhanced-plugins")]
    plugins: Option<&'a EnhancedPluginManager>,
}

/// Pull one script out of the model and extract the fenced code block.
///
/// The request passes through before-model hooks (enhanced plugins, then legacy
/// `before_model_callback`s), either of which may rewrite it or short-circuit
/// with a synthetic response; the response then passes through after-model hooks
/// (legacy `after_model_callback`s, then enhanced plugins).
async fn next_script(
    model: &dyn Llm,
    transcript: &[Content],
    config: &Option<GenerateContentConfig>,
    hooks: &ModelHooks<'_>,
) -> Result<String, AdkError> {
    let mut request = LlmRequest::new(model.name().to_string(), transcript.to_vec());
    if let Some(config) = config {
        request = request.with_config(config.clone());
    }

    let mut content: Option<Content> = None;

    // Plugins and callbacks take the request: one that skips the call leaves nothing to send.
    // before-model plugins: modify the request or short-circuit.
    #[cfg(feature = "enhanced-plugins")]
    if let Some(epm) = hooks.plugins {
        let taken = std::mem::replace(&mut request, LlmRequest::new("", vec![]));
        match epm.run_before_model_call(taken, hooks.ctx.clone()).await? {
            BeforeModelCallResult::Continue(modified) => request = modified,
            BeforeModelCallResult::ShortCircuit(response) => content = response.content,
        }
    }

    // before-model callbacks: rewrite the request or skip the call with a response.
    if content.is_none() {
        for callback in hooks.hooks.before_model.iter().chain(hooks.before) {
            let taken = std::mem::replace(&mut request, LlmRequest::new("", vec![]));
            match callback(hooks.ctx.clone(), taken).await? {
                BeforeModelResult::Continue(modified) => request = modified,
                BeforeModelResult::Skip(response) => {
                    content = response.content;
                    break;
                }
            }
        }
    }

    if content.is_none() {
        let mut stream = hooks.scope.generate(model, request, false).await?;
        let mut text = String::new();
        let mut finish_reason = None;
        let mut provider_error = (None, None);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            finish_reason = chunk.finish_reason.or(finish_reason);
            if chunk.error_code.is_some() {
                provider_error = (chunk.error_code, chunk.error_message);
            }
            if let Some(c) = chunk.content {
                for part in &c.parts {
                    if let Part::Text { text: t } = part {
                        text.push_str(t);
                    }
                }
            }
        }
        // A refusal is not a script to run, and a malformed tool call is not one either.
        let (provider_code, provider_message) = provider_error;
        if let Some(error) = crate::llm_agent::finish_error(
            finish_reason,
            provider_message.as_deref().or(Some(text.as_str())),
            provider_code.as_deref(),
        ) {
            return Err(error);
        }
        content = Some(Content::new("model").with_text(text));
    }

    // after-model callbacks: rewrite the accumulated response.
    for callback in hooks.hooks.after_model.iter().chain(hooks.after) {
        let response = LlmResponse { content: content.clone(), ..Default::default() };
        if let Some(modified) = callback(hooks.ctx.clone(), response).await? {
            content = modified.content;
        }
    }

    // after-model plugins: modify the response.
    #[cfg(feature = "enhanced-plugins")]
    if let Some(epm) = hooks.plugins {
        let response = LlmResponse { content: content.clone(), ..Default::default() };
        let AfterModelCallResult::Continue(modified) =
            epm.run_after_model_call(response, hooks.ctx.clone()).await?;
        content = modified.content;
    }

    let text = content
        .map(|c| c.parts.iter().filter_map(|p| p.text()).collect::<Vec<_>>().join(""))
        .unwrap_or_default();
    Ok(extract_code_block(&text))
}

/// Extract the body of the first fenced code block, skipping any language tag on
/// the fence line. Falls back to the trimmed input when no fence is present.
pub fn extract_code_block(text: &str) -> String {
    if let Some(start) = text.find("```") {
        let after = &text[start + 3..];
        if let Some(newline) = after.find('\n') {
            let body = &after[newline + 1..];
            if let Some(end) = body.find("```") {
                return body[..end].trim().to_string();
            }
        }
    }
    text.trim().to_string()
}

/// Find the `FunctionResponse` carrying a long-running tool's result in an
/// incoming message (how the result is delivered on the next invocation).
///
/// To avoid resuming the wrong continuation when there are stale responses or
/// repeated calls to the same tool, a response whose `id` matches the awaited
/// `call_id` is preferred. A response that carries no id falls back to matching
/// on the tool name alone.
fn completion_for(content: &Content, tool: &str, call_id: u64) -> Option<Value> {
    let want_id = call_id.to_string();
    let by_id = content.parts.iter().find_map(|part| match part {
        Part::FunctionResponse { function_response, id, .. }
            if function_response.name == tool && id.as_deref() == Some(want_id.as_str()) =>
        {
            Some(function_response.response.clone())
        }
        _ => None,
    });
    if by_id.is_some() {
        return by_id;
    }
    content.parts.iter().find_map(|part| match part {
        Part::FunctionResponse { function_response, id, .. }
            if function_response.name == tool && id.is_none() =>
        {
            Some(function_response.response.clone())
        }
        _ => None,
    })
}

fn roster(tools: &ToolMap) -> Vec<String> {
    let mut names: Vec<String> = tools.keys().cloned().collect();
    names.sort();
    names
}

fn observation_content(value: &Value) -> Content {
    Content::new("user").with_text(format!("Observation:\n{}", render_value(value)))
}

fn error_content(message: &str) -> Content {
    Content::new("user").with_text(format!("Error during execution:\n{message}"))
}

/// How [`stdout_content`] begins.
const STDOUT_PREFIX: &str = "Output (stdout):\n";

/// Surface captured stdout (`print` output) back to the model.
fn stdout_content(output: &str) -> Content {
    Content::new("user").with_text(format!("{STDOUT_PREFIX}{output}"))
}

/// A *copy* of `transcript` with any stdout printed this turn appended, for
/// baking into a checkpoint.
///
/// The live transcript is left untouched — stdout is flushed onto it at the end
/// of the turn instead. Persisting the same output into the checkpoint ensures
/// anything the script printed *before* a suspend (HITL confirmation, a
/// long-running deferral) or an inline write-ahead checkpoint survives the
/// suspend/resume boundary and crash recovery, without being counted twice on
/// the in-process path (a resumed continuation only re-emits output produced
/// after the call boundary).
fn transcript_with_stdout(transcript: &[Content], stdout: &str, max: usize) -> Vec<Content> {
    let mut out = transcript.to_vec();
    if !stdout.is_empty() {
        out.push(stdout_content(&truncate_middle(stdout, max)));
    }
    out
}

fn truncate_middle(message: &str, max: usize) -> String {
    if message.chars().count() <= max {
        return message.to_string();
    }
    let head: String = message.chars().take(max / 2).collect();
    let tail: String =
        message.chars().rev().take(max / 2).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{head}\n...[truncated]...\n{tail}")
}

/// Validate a JSON value against an output schema, collecting all errors.
fn validate_against_schema(value: &Value, schema: &Value) -> Result<(), String> {
    let validator =
        jsonschema::validator_for(schema).map_err(|e| format!("invalid output schema: {e}"))?;
    let errors: Vec<String> = validator.iter_errors(value).map(|e| e.to_string()).collect();
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

fn render_final(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn runtime_err(err: RuntimeError) -> AdkError {
    AdkError::new(
        ErrorComponent::Agent,
        ErrorCategory::Internal,
        "codeact.runtime",
        err.to_string(),
    )
}

// ===========================================================================
// Agent
// ===========================================================================

/// A configured CodeAct agent.
///
/// Build one with [`CodeActAgent::builder`], supplying a [`Llm`] and a
/// [`CodeRuntime`]. The agent then drives the CodeAct loop: each turn the model
/// writes one script, tools are exposed as callable functions, and the script
/// returns a tagged [`ScriptOutput`].
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
/// use adk_agent::codeact::CodeActAgent;
///
/// // `model` implements `adk_core::Llm`; `runtime` implements `CodeRuntime`
/// // (e.g. a Monty-backed Python interpreter).
/// let agent = CodeActAgent::builder()
///     .name("analyst")
///     .model(model)
///     .runtime(runtime)
///     .instruction("Prefer pandas-style transformations.")
///     .tool(Arc::new(load_csv_tool))
///     .output_key("report")
///     .build()?;
/// # Ok::<(), adk_core::AdkError>(())
/// ```
pub struct CodeActAgent {
    name: String,
    description: String,
    model: Arc<dyn Llm>,
    tools: Vec<Arc<dyn Tool>>,
    toolsets: Vec<Arc<dyn Toolset>>,
    runtime: Arc<dyn CodeRuntime>,
    policy: ToolConfirmationPolicy,
    skills_index: Option<Arc<SkillIndex>>,
    skill_policy: SelectionPolicy,
    max_skill_chars: usize,
    instruction: Option<String>,
    instruction_provider: Option<Arc<InstructionProvider>>,
    static_instruction: Option<String>,
    global_instruction: Option<String>,
    global_instruction_provider: Option<Arc<GlobalInstructionProvider>>,
    include_contents: IncludeContents,
    max_iterations: u32,
    max_error_chars: usize,
    supports_suspension: bool,
    sub_agents: Vec<Arc<dyn Agent>>,
    disallow_transfer_to_parent: bool,
    disallow_transfer_to_peers: bool,
    generate_content_config: Option<GenerateContentConfig>,
    tool_timeout: Duration,
    output_key: Option<String>,
    before_callbacks: Arc<Vec<BeforeAgentCallback>>,
    after_callbacks: Arc<Vec<AfterAgentCallback>>,
    before_model_callbacks: Arc<Vec<BeforeModelCallback>>,
    after_model_callbacks: Arc<Vec<AfterModelCallback>>,
    before_tool_callbacks: Arc<Vec<BeforeToolCallback>>,
    after_tool_callbacks: Arc<Vec<AfterToolCallback>>,
    after_tool_callbacks_full: Arc<Vec<AfterToolCallbackFull>>,
    default_retry_budget: Option<RetryBudget>,
    tool_retry_budgets: HashMap<String, RetryBudget>,
    circuit_breaker_threshold: Option<u32>,
    on_tool_error: Arc<Vec<OnToolErrorCallback>>,
    input_schema: Option<Value>,
    output_schema: Option<Value>,
    output_max_retries: usize,
    input_guardrails: Arc<GuardrailSet>,
    output_guardrails: Arc<GuardrailSet>,
    decision_gate: Option<Arc<dyn DecisionGate>>,
    post_condition: Option<Arc<dyn PostCondition>>,
    #[cfg(feature = "enhanced-plugins")]
    enhanced_plugin_manager: Option<Arc<EnhancedPluginManager>>,
}

impl CodeActAgent {
    /// Start building a [`CodeActAgent`].
    pub fn builder() -> CodeActAgentBuilder {
        CodeActAgentBuilder::new()
    }

    /// The JSON schema describing this agent's input, if set.
    ///
    /// Like `LlmAgent`, this is descriptive metadata (e.g. for exposing the
    /// agent as a tool); it is not enforced on the incoming user message.
    pub fn input_schema(&self) -> Option<&Value> {
        self.input_schema.as_ref()
    }

    /// Resolve the global instruction for this invocation (dynamic provider or
    /// static `{key}` template), or `None` when unset/empty.
    async fn resolve_global_instruction(
        &self,
        ctx: &Arc<dyn InvocationContext>,
    ) -> adk_core::Result<Option<String>> {
        if let Some(provider) = &self.global_instruction_provider {
            let text = provider(ctx.clone() as Arc<dyn ReadonlyContext>).await?;
            Ok((!text.is_empty()).then_some(text))
        } else if let Some(template) = &self.global_instruction {
            let text = adk_core::inject_session_state(ctx.as_ref(), template).await?;
            Ok((!text.is_empty()).then_some(text))
        } else {
            Ok(None)
        }
    }

    /// Resolve the agent instruction for this invocation.
    async fn resolve_instruction(
        &self,
        ctx: &Arc<dyn InvocationContext>,
    ) -> adk_core::Result<Option<String>> {
        if let Some(provider) = &self.instruction_provider {
            let text = provider(ctx.clone() as Arc<dyn ReadonlyContext>).await?;
            Ok((!text.is_empty()).then_some(text))
        } else if let Some(template) = &self.instruction {
            let text = adk_core::inject_session_state(ctx.as_ref(), template).await?;
            Ok((!text.is_empty()).then_some(text))
        } else {
            Ok(None)
        }
    }

    /// Resolve the callable tool set for this invocation: static tools plus the
    /// tools each [`Toolset`] yields for `ctx`. Rejects duplicate names
    /// (static-vs-toolset and toolset-vs-toolset), mirroring `LlmAgent`.
    async fn resolve_tools(
        &self,
        ctx: &Arc<dyn InvocationContext>,
    ) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        if self.toolsets.is_empty() && ctx.run_config().runtime_toolsets.is_empty() {
            return Ok(self.tools.clone());
        }
        let mut resolved = self.tools.clone();
        let static_names: std::collections::HashSet<String> =
            self.tools.iter().map(|t| t.name().to_string()).collect();
        let mut source: HashMap<String, String> = HashMap::new();
        let mut active_toolsets: Vec<&dyn Toolset> =
            self.toolsets.iter().map(AsRef::as_ref).collect();
        active_toolsets.extend(
            ctx.run_config().runtime_toolsets.iter().map(|runtime| runtime.toolset().as_ref()),
        );
        for toolset in active_toolsets {
            let provided = toolset.tools(ctx.clone() as Arc<dyn ReadonlyContext>).await?;
            for tool in provided {
                let name = tool.name().to_string();
                if static_names.contains(&name) {
                    return Err(AdkError::agent(format!(
                        "duplicate tool name '{name}': conflict between a static tool and toolset '{}'",
                        toolset.name()
                    )));
                }
                if let Some(other) = source.get(&name) {
                    return Err(AdkError::agent(format!(
                        "duplicate tool name '{name}': conflict between toolset '{other}' and toolset '{}'",
                        toolset.name()
                    )));
                }
                source.insert(name, toolset.name().to_string());
                resolved.push(tool);
            }
        }
        Ok(resolved)
    }

    /// Apply input guardrails to the incoming user content. Returns a context
    /// whose user content is the (possibly transformed) result, or an error if
    /// the content is blocked. A no-op when no input guardrails are set.
    async fn apply_input_guardrails(
        &self,
        ctx: Arc<dyn InvocationContext>,
    ) -> adk_core::Result<Arc<dyn InvocationContext>> {
        if self.input_guardrails.is_empty() {
            return Ok(ctx);
        }
        let content =
            enforce_guardrails(self.input_guardrails.as_ref(), ctx.user_content(), Phase::Input)
                .await?
                .content;
        if content.role != ctx.user_content().role || content.parts != ctx.user_content().parts {
            Ok(crate::workflow::with_user_content_override(ctx, content))
        } else {
            Ok(ctx)
        }
    }

    /// Select the most relevant skill's prompt block for this invocation's
    /// user query, if a skills index is configured. Returns `None` when skills
    /// are unset, disabled, or nothing meets the policy threshold.
    fn select_skill_block(&self, ctx: &Arc<dyn InvocationContext>) -> Option<String> {
        let index = self.skills_index.as_ref()?;
        let query =
            ctx.user_content().parts.iter().filter_map(|p| p.text()).collect::<Vec<_>>().join("\n");
        select_skill_prompt_block(index.as_ref(), &query, &self.skill_policy, self.max_skill_chars)
            .map(|(_, block)| block)
    }

    /// Resolve the conversation that seeds the transcript, honoring
    /// [`IncludeContents`] and transfer history filtering. Always ends with the
    /// current user turn.
    fn resolve_conversation(&self, ctx: &Arc<dyn InvocationContext>) -> Vec<Content> {
        let current = ctx.user_content().clone();
        match self.include_contents {
            IncludeContents::None => vec![current],
            IncludeContents::Default => {
                let mut history = if ctx.run_config().transfer_targets.is_empty()
                    && !ctx.authoritative_transfer_targets()
                {
                    ctx.session().conversation_history()
                } else {
                    ctx.session().conversation_history_for_agent(&self.name)
                };
                // Session history already contains the current user message;
                // ensure the latest user turn reflects the current content. The run's own
                // message is preferred, so a steering message a run-mate took after it stays.
                if let Some(idx) = history
                    .iter()
                    .rposition(|c| *c == current)
                    .or_else(|| history.iter().rposition(|c| c.role == "user"))
                {
                    history[idx] = current;
                } else {
                    history.push(current);
                }
                history
            }
        }
    }
}

impl std::fmt::Debug for CodeActAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeActAgent")
            .field("name", &self.name)
            .field("tools", &self.tools.len())
            .field("supports_suspension", &self.supports_suspension)
            .finish()
    }
}

#[async_trait]
impl Agent for CodeActAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &self.sub_agents
    }

    fn allows_transfer_to_parent(&self) -> bool {
        !self.disallow_transfer_to_parent
    }

    fn allows_transfer_to_peers(&self) -> bool {
        !self.disallow_transfer_to_peers
    }

    async fn close(&self) {
        for toolset in &self.toolsets {
            toolset.close().await;
        }
        for agent in &self.sub_agents {
            agent.close().await;
        }
    }

    async fn prewarm(&self) -> adk_core::Result<()> {
        self.model.prewarm().await?;
        for agent in &self.sub_agents {
            agent.prewarm().await?;
        }
        Ok(())
    }

    async fn screen_user_input(&self, content: &Content) -> adk_core::Result<Option<Content>> {
        let own = if self.input_guardrails.is_empty() {
            None
        } else {
            Some(
                enforce_guardrails(self.input_guardrails.as_ref(), content, Phase::Input)
                    .await?
                    .content,
            )
        };
        let below =
            adk_core::screen_user_input_with(&self.sub_agents, own.as_ref().unwrap_or(content))
                .await?;
        Ok(below.or(own))
    }

    fn capabilities(&self) -> adk_core::AgentCapabilities {
        adk_core::AgentCapabilities {
            runtime_tools: true,
            handoff: true,
            relationship_confirmation: false,
            checkpoint_resume: false,
            shared_state: true,
            invocation_metadata: true,
        }
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> adk_core::Result<EventStream> {
        // A call a person asked for needs an agent that can hold it for their decision, which
        // a script cannot (spec 3.3 §7.4 rule 5, wave 4 decision 13).
        if let Some(refused) = crate::requested_call::refused_by_root(
            ctx.as_ref(),
            self.name(),
            "this agent runs code and cannot hold a call for a person's decision",
        ) {
            return Ok(refused);
        }
        // Under a workflow or team parent, the agent still acts as itself.
        let ctx = crate::acting_agent_context::ActingAgentContext::scope(ctx, self.name());
        // Input guardrails run first; a block aborts the run, a transform
        // (e.g. PII redaction) rewrites the user content downstream.
        let ctx = self.apply_input_guardrails(ctx).await?;

        let pending_state = ctx.session().state().get(PENDING_STATE_KEY);
        let held_window = pending_state
            .as_ref()
            .and_then(|state| state.get(HELD_WINDOW_STATE_FIELD)?.as_str()?.parse().ok());
        let pending = pending_state.and_then(|v| serde_json::from_value(v).ok());

        // Valid transfer targets: sub-agents (always) plus runner-provided
        // targets (parent/peers) from RunConfig, de-duplicated and filtered by
        // the `disallow_transfer_to_parent`/`disallow_transfer_to_peers` flags
        // (which apply only to the runner-provided parent/peers, never to
        // sub-agents). Mirrors LlmAgent.
        let mut transfer_targets: Vec<String> = if ctx.authoritative_transfer_targets() {
            Vec::new()
        } else {
            self.sub_agents.iter().map(|a| a.name().to_string()).collect()
        };
        let parent = ctx.run_config().parent_agent.as_deref();
        for target in &ctx.run_config().transfer_targets {
            if transfer_targets.contains(target) {
                continue;
            }
            let is_parent = parent == Some(target.as_str());
            if is_parent && self.disallow_transfer_to_parent {
                continue;
            }
            if !is_parent && self.disallow_transfer_to_peers {
                continue;
            }
            transfer_targets.push(target.clone());
        }

        let invocation_id = ctx.invocation_id().to_string();
        let agent_name = self.name.clone();

        // Resolve toolsets for this invocation and merge with static tools,
        // rejecting name conflicts (mirrors LlmAgent).
        let resolved_tools = self.resolve_tools(&ctx).await?;

        // Resolve instructions per-invocation (providers are async, statics get
        // `{key}` template injection), then assemble the full prompt.
        let global = self.resolve_global_instruction(&ctx).await?;
        let instruction = self.resolve_instruction(&ctx).await?;
        let transfer_section =
            (!transfer_targets.is_empty()).then(|| transfer_prompt(&transfer_targets));
        let skill_block = self.select_skill_block(&ctx);
        let mut system_prompt = assemble_system_prompt(
            skill_block.as_deref(),
            self.static_instruction.as_deref(),
            global.as_deref(),
            instruction.as_deref(),
            &self.runtime.capabilities().prompt,
            &self.runtime.render_tools(&resolved_tools),
            transfer_section.as_deref(),
        );
        // Tell the model the final result must conform to the output schema.
        if let Some(schema) = &self.output_schema {
            system_prompt.push_str(&format!(
                "\n\nYour final_result value MUST be valid JSON conforming to this schema:\n{schema}"
            ));
        }

        let conversation = self.resolve_conversation(&ctx);

        let input = LoopInputs {
            model: self.model.clone(),
            runtime: self.runtime.clone(),
            tools: resolved_tools,
            policy: self.policy.clone(),
            invocation_ctx: ctx.clone(),
            incoming: ctx.user_content().clone(),
            system_prompt,
            conversation,
            pending,
            held_window,
            invocation_id: invocation_id.clone(),
            agent_name: agent_name.clone(),
            max_iterations: self.max_iterations,
            max_error_chars: self.max_error_chars,
            supports_suspension: self.supports_suspension,
            transfer_targets,
            generate_content_config: self.generate_content_config.clone(),
            tool_timeout: self.tool_timeout,
            output_key: self.output_key.clone(),
            default_retry_budget: self.default_retry_budget.clone(),
            tool_retry_budgets: self.tool_retry_budgets.clone(),
            circuit_breaker_threshold: self.circuit_breaker_threshold,
            on_tool_error: self.on_tool_error.clone(),
            before_model_callbacks: self.before_model_callbacks.clone(),
            after_model_callbacks: self.after_model_callbacks.clone(),
            before_tool_callbacks: self.before_tool_callbacks.clone(),
            after_tool_callbacks: self.after_tool_callbacks.clone(),
            after_tool_callbacks_full: self.after_tool_callbacks_full.clone(),
            output_schema: self.output_schema.clone(),
            output_max_retries: self.output_max_retries,
            output_guardrails: self.output_guardrails.clone(),
            decision_gate: self.decision_gate.clone(),
            post_condition: self.post_condition.clone(),
            #[cfg(feature = "enhanced-plugins")]
            enhanced_plugin_manager: self.enhanced_plugin_manager.clone(),
        };

        let before = self.before_callbacks.clone();
        let after = self.after_callbacks.clone();
        let hooks = HookCallbacks::new(&ctx.run_config().invocation_hooks);
        // Agent-level callbacks receive the invocation context as a callback
        // context (upcast), exactly like LlmAgent.
        let cb_ctx = ctx as Arc<dyn CallbackContext>;

        Ok(Box::pin(run_with_agent_callbacks(
            input,
            AgentCallbacks { hooks, before, after },
            cb_ctx,
            invocation_id,
            agent_name,
        )))
    }
}

/// Wrap the CodeAct loop with before/after-agent callbacks, mirroring LlmAgent:
///
/// - Before-agent callbacks run first; the first one returning `Some(content)`
///   short-circuits the loop (its content is emitted, then after-agent
///   callbacks run, then the run ends).
/// - Otherwise the loop runs; after-agent callbacks run only when the loop
///   *completes normally* (a final result) — not when it suspends, errors, or
///   ends via a transfer/escalation. The first after-callback returning `Some`
///   wins.
fn run_with_agent_callbacks(
    input: LoopInputs,
    callbacks: AgentCallbacks,
    cb_ctx: Arc<dyn CallbackContext>,
    invocation_id: String,
    agent_name: String,
) -> impl Stream<Item = adk_core::Result<Event>> {
    stream! {
        let AgentCallbacks { hooks, before, after } = callbacks;
        // ----- before-agent callbacks -----
        for callback in hooks.before_agent.iter().chain(before.iter()) {
            match callback(cb_ctx.clone()).await {
                Ok(Some(content)) => {
                    yield Ok(callback_event(&invocation_id, &agent_name, content));
                    // Short-circuit: run after-agent callbacks, then stop.
                    for after_cb in hooks.after_agent.iter().chain(after.iter()) {
                        match after_cb(cb_ctx.clone()).await {
                            Ok(Some(c)) => {
                                yield Ok(callback_event(&invocation_id, &agent_name, c));
                                return;
                            }
                            Ok(None) => continue,
                            Err(e) => {
                                yield Err(e);
                                return;
                            }
                        }
                    }
                    return;
                }
                Ok(None) => continue,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            }
        }

        // ----- main loop -----
        // Track how the loop ended. The last event that touched the pending
        // checkpoint cleared it (Null) on a terminal turn, but set it on suspend; a
        // turn beside a waiting call leaves that call's checkpoint untouched.
        // A transfer/escalation/skip-summarization also clears it but must NOT
        // run after-agent callbacks (control is handed off / the run is told to
        // stop), matching LlmAgent's early return on those terminal actions.
        let mut completed = true;
        let mut errored = false;
        let mut handed_off = false;
        let mut inner = Box::pin(run_codeact(input));
        while let Some(item) = inner.next().await {
            match &item {
                Ok(event) => {
                    if let Some(value) = event.actions.state_delta.get(PENDING_STATE_KEY) {
                        completed = value.is_null();
                    }
                    if event.actions.escalate
                        || event.actions.skip_summarization
                        || event.actions.transfer_to_agent.is_some()
                    {
                        handed_off = true;
                    }
                }
                Err(_) => errored = true,
            }
            yield item;
        }

        // ----- after-agent callbacks -----
        if !errored && completed && !handed_off {
            for after_cb in hooks.after_agent.iter().chain(after.iter()) {
                match after_cb(cb_ctx.clone()).await {
                    Ok(Some(c)) => {
                        yield Ok(callback_event(&invocation_id, &agent_name, c));
                        break;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
        }
    }
}

/// Agent-level callbacks: the run's invocation hooks first, then the agent's own.
struct AgentCallbacks {
    hooks: HookCallbacks,
    before: Arc<Vec<BeforeAgentCallback>>,
    after: Arc<Vec<AfterAgentCallback>>,
}

/// An event carrying content produced by an agent-level callback.
fn callback_event(invocation_id: &str, agent_name: &str, content: Content) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = agent_name.to_string();
    event.llm_response.content = Some(content);
    event
}

/// Builder for [`CodeActAgent`].
///
/// [`model`](Self::model) and [`runtime`](Self::runtime) are required; every
/// other setting has a default. The configuration surface mirrors
/// [`LlmAgentBuilder`](crate::LlmAgentBuilder) (instructions, tools, toolsets,
/// retries, guardrails, callbacks, transfer, output schema, ...).
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
/// use std::time::Duration;
/// use adk_agent::codeact::CodeActAgent;
///
/// let agent = CodeActAgent::builder()
///     .name("assistant")
///     .model(model)
///     .runtime(runtime)
///     .temperature(0.2)
///     .tool_timeout(Duration::from_secs(30))
///     .require_tool_confirmation("delete_file")
///     .build()?;
/// # Ok::<(), adk_core::AdkError>(())
/// ```
pub struct CodeActAgentBuilder {
    name: String,
    description: String,
    model: Option<Arc<dyn Llm>>,
    tools: Vec<Arc<dyn Tool>>,
    toolsets: Vec<Arc<dyn Toolset>>,
    runtime: Option<Arc<dyn CodeRuntime>>,
    policy: ToolConfirmationPolicy,
    skills_index: Option<Arc<SkillIndex>>,
    skill_policy: SelectionPolicy,
    max_skill_chars: usize,
    instruction: Option<String>,
    instruction_provider: Option<Arc<InstructionProvider>>,
    static_instruction: Option<String>,
    global_instruction: Option<String>,
    global_instruction_provider: Option<Arc<GlobalInstructionProvider>>,
    include_contents: IncludeContents,
    max_iterations: u32,
    max_error_chars: usize,
    sub_agents: Vec<Arc<dyn Agent>>,
    disallow_transfer_to_parent: bool,
    disallow_transfer_to_peers: bool,
    generate_content_config: Option<GenerateContentConfig>,
    tool_timeout: Duration,
    output_key: Option<String>,
    before_callbacks: Vec<BeforeAgentCallback>,
    after_callbacks: Vec<AfterAgentCallback>,
    before_model_callbacks: Vec<BeforeModelCallback>,
    after_model_callbacks: Vec<AfterModelCallback>,
    before_tool_callbacks: Vec<BeforeToolCallback>,
    after_tool_callbacks: Vec<AfterToolCallback>,
    after_tool_callbacks_full: Vec<AfterToolCallbackFull>,
    default_retry_budget: Option<RetryBudget>,
    tool_retry_budgets: HashMap<String, RetryBudget>,
    circuit_breaker_threshold: Option<u32>,
    on_tool_error: Vec<OnToolErrorCallback>,
    input_schema: Option<Value>,
    output_schema: Option<Value>,
    output_max_retries: usize,
    input_guardrails: GuardrailSet,
    output_guardrails: GuardrailSet,
    decision_gate: Option<Arc<dyn DecisionGate>>,
    post_condition: Option<Arc<dyn PostCondition>>,
    #[cfg(feature = "enhanced-plugins")]
    enhanced_plugins: Vec<Arc<dyn EnhancedPlugin>>,
}

impl CodeActAgentBuilder {
    /// Create a builder with default settings.
    pub fn new() -> Self {
        Self {
            name: "code-agent".to_string(),
            description: "A CodeAct agent that acts by writing and running code.".to_string(),
            model: None,
            tools: Vec::new(),
            toolsets: Vec::new(),
            runtime: None,
            policy: ToolConfirmationPolicy::Never,
            skills_index: None,
            skill_policy: SelectionPolicy::default(),
            max_skill_chars: DEFAULT_MAX_SKILL_CHARS,
            instruction: None,
            instruction_provider: None,
            static_instruction: None,
            global_instruction: None,
            global_instruction_provider: None,
            include_contents: IncludeContents::default(),
            max_iterations: DEFAULT_MAX_ITERATIONS,
            max_error_chars: DEFAULT_MAX_ERROR_CHARS,
            sub_agents: Vec::new(),
            disallow_transfer_to_parent: false,
            disallow_transfer_to_peers: false,
            generate_content_config: None,
            tool_timeout: DEFAULT_TOOL_TIMEOUT,
            output_key: None,
            before_callbacks: Vec::new(),
            after_callbacks: Vec::new(),
            before_model_callbacks: Vec::new(),
            after_model_callbacks: Vec::new(),
            before_tool_callbacks: Vec::new(),
            after_tool_callbacks: Vec::new(),
            after_tool_callbacks_full: Vec::new(),
            default_retry_budget: None,
            tool_retry_budgets: HashMap::new(),
            circuit_breaker_threshold: None,
            on_tool_error: Vec::new(),
            input_schema: None,
            output_schema: None,
            output_max_retries: DEFAULT_OUTPUT_MAX_RETRIES,
            input_guardrails: GuardrailSet::new(),
            output_guardrails: GuardrailSet::new(),
            decision_gate: None,
            post_condition: None,
            #[cfg(feature = "enhanced-plugins")]
            enhanced_plugins: Vec::new(),
        }
    }

    /// Set the agent name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Set the agent description.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Set the model (required).
    pub fn model(mut self, model: Arc<dyn Llm>) -> Self {
        self.model = Some(model);
        self
    }

    /// Set the code runtime (required).
    pub fn runtime(mut self, runtime: Arc<dyn CodeRuntime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// Register a tool callable from scripts.
    pub fn tool(mut self, tool: Arc<dyn Tool>) -> Self {
        self.tools.push(tool);
        self
    }

    /// Add a sub-agent this agent may transfer control to.
    ///
    /// When any sub-agent is present (or the Runner supplies transfer targets),
    /// the [`transfer_to_agent`](crate::codeact::ScriptOutput::TransferToAgent)
    /// output is described to the model.
    pub fn sub_agent(mut self, agent: Arc<dyn Agent>) -> Self {
        self.sub_agents.push(agent);
        self
    }

    /// Add a toolset whose tools are resolved fresh on each invocation from the
    /// run's [`ReadonlyContext`] (e.g. per-user or pooled tools). Resolved tools
    /// are merged with static tools; duplicate names are rejected at run time.
    pub fn toolset(mut self, toolset: Arc<dyn Toolset>) -> Self {
        self.toolsets.push(toolset);
        self
    }

    /// Set a preloaded skills index. The most relevant skill for each user
    /// query is injected into the system prompt.
    #[cfg(feature = "skills")]
    pub fn with_skills(mut self, index: SkillIndex) -> Self {
        self.skills_index = Some(Arc::new(index));
        self
    }

    /// Auto-load skills from `.skills/` in the current working directory.
    ///
    /// # Errors
    /// Returns an error if the skills directory cannot be loaded.
    #[cfg(feature = "skills")]
    pub fn with_auto_skills(self) -> adk_core::Result<Self> {
        self.with_skills_from_root(".")
    }

    /// Load skills from `.skills/` under a custom root directory.
    ///
    /// # Errors
    /// Returns an error if the skills directory cannot be loaded.
    #[cfg(feature = "skills")]
    pub fn with_skills_from_root(
        mut self,
        root: impl AsRef<std::path::Path>,
    ) -> adk_core::Result<Self> {
        let index = crate::skill_shim::load_skill_index(root)
            .map_err(|e| AdkError::agent(e.to_string()))?;
        self.skills_index = Some(Arc::new(index));
        Ok(self)
    }

    /// Customize skill selection behavior.
    #[cfg(feature = "skills")]
    pub fn with_skill_policy(mut self, policy: SelectionPolicy) -> Self {
        self.skill_policy = policy;
        self
    }

    /// Limit injected skill content length (default 2000 chars).
    #[cfg(feature = "skills")]
    pub fn with_skill_budget(mut self, max_chars: usize) -> Self {
        self.max_skill_chars = max_chars;
        self
    }

    /// Prevent this agent from transferring control back to its parent.
    ///
    /// Applies only to the parent the Runner supplies via
    /// `RunConfig::parent_agent`; sub-agents are unaffected.
    pub fn disallow_transfer_to_parent(mut self, disallow: bool) -> Self {
        self.disallow_transfer_to_parent = disallow;
        self
    }

    /// Prevent this agent from transferring control to peer agents.
    ///
    /// Applies only to the runner-provided peers in `RunConfig::transfer_targets`;
    /// sub-agents are unaffected.
    pub fn disallow_transfer_to_peers(mut self, disallow: bool) -> Self {
        self.disallow_transfer_to_peers = disallow;
        self
    }

    /// Set the tool confirmation policy.
    pub fn tool_confirmation_policy(mut self, policy: ToolConfirmationPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Require human confirmation for a specific tool.
    pub fn require_tool_confirmation(mut self, tool_name: impl Into<String>) -> Self {
        self.policy = self.policy.with_tool(tool_name);
        self
    }

    /// Require human confirmation for every tool call.
    pub fn require_tool_confirmation_for_all(mut self) -> Self {
        self.policy = ToolConfirmationPolicy::Always;
        self
    }

    /// Set the generation config (temperature, tokens, etc.) applied to every
    /// model request.
    pub fn generate_content_config(mut self, config: GenerateContentConfig) -> Self {
        self.generate_content_config = Some(config);
        self
    }

    /// Set the default sampling temperature for model requests.
    pub fn temperature(mut self, temperature: f32) -> Self {
        self.generate_content_config
            .get_or_insert_with(GenerateContentConfig::default)
            .temperature = Some(temperature);
        self
    }

    /// Set the default top-p for model requests.
    pub fn top_p(mut self, top_p: f32) -> Self {
        self.generate_content_config.get_or_insert_with(GenerateContentConfig::default).top_p =
            Some(top_p);
        self
    }

    /// Set the default top-k for model requests.
    pub fn top_k(mut self, top_k: i32) -> Self {
        self.generate_content_config.get_or_insert_with(GenerateContentConfig::default).top_k =
            Some(top_k);
        self
    }

    /// Set the default maximum output tokens for model requests.
    pub fn max_output_tokens(mut self, max_tokens: i32) -> Self {
        self.generate_content_config
            .get_or_insert_with(GenerateContentConfig::default)
            .max_output_tokens = Some(max_tokens);
        self
    }

    /// Set the per-tool execution timeout (default: 5 minutes).
    ///
    /// A [`ToolEffect::NonIdempotent`] call that times out is raised into the
    /// script as an [`outcome_unknown_response`](adk_core::outcome_unknown_response),
    /// because its side effect may already have happened.
    pub fn tool_timeout(mut self, timeout: Duration) -> Self {
        self.tool_timeout = timeout;
        self
    }

    /// Set a session state key under which the final result value is stored.
    pub fn output_key(mut self, key: impl Into<String>) -> Self {
        self.output_key = Some(key.into());
        self
    }

    /// Add a before-agent callback.
    ///
    /// Callbacks run in registration order before the loop starts; the first to
    /// return `Some(content)` short-circuits the run with that content.
    pub fn before_callback(mut self, callback: BeforeAgentCallback) -> Self {
        self.before_callbacks.push(callback);
        self
    }

    /// Add an after-agent callback.
    ///
    /// Callbacks run after the loop completes (not on suspension); the first to
    /// return `Some(content)` emits that content and wins.
    pub fn after_callback(mut self, callback: AfterAgentCallback) -> Self {
        self.after_callbacks.push(callback);
        self
    }

    /// Add a before-model callback, invoked before each model request.
    ///
    /// A callback may rewrite the request
    /// ([`BeforeModelResult::Continue`])
    /// or skip the model call entirely with a synthetic response
    /// ([`BeforeModelResult::Skip`]).
    pub fn before_model_callback(mut self, callback: BeforeModelCallback) -> Self {
        self.before_model_callbacks.push(callback);
        self
    }

    /// Add an after-model callback, invoked after each model response is
    /// assembled. Returning `Some(response)` replaces the response the loop uses
    /// to extract the next script.
    pub fn after_model_callback(mut self, callback: AfterModelCallback) -> Self {
        self.after_model_callbacks.push(callback);
        self
    }

    /// Add a before-tool callback, invoked before each tool call. The first to
    /// return `Some(content)` short-circuits the call; that content is converted
    /// to a value and fed back into the script as the tool's result.
    pub fn before_tool_callback(mut self, callback: BeforeToolCallback) -> Self {
        self.before_tool_callbacks.push(callback);
        self
    }

    /// Add an after-tool callback, invoked after each tool attempt resolves. The
    /// first to return `Some(content)` replaces the result fed back to the script.
    pub fn after_tool_callback(mut self, callback: AfterToolCallback) -> Self {
        self.after_tool_callbacks.push(callback);
        self
    }

    /// Add a rich after-tool callback receiving the tool, arguments, and response
    /// value. Returning `Some(value)` replaces the result fed back to the script.
    /// These run after the plain [`after_tool_callback`](Self::after_tool_callback)
    /// chain.
    pub fn after_tool_callback_full(mut self, callback: AfterToolCallbackFull) -> Self {
        self.after_tool_callbacks_full.push(callback);
        self
    }

    /// Add an on-tool-error callback. When a tool ultimately fails, callbacks
    /// run in order; the first to return `Some(value)` supplies a fallback
    /// result (fed back as if the tool succeeded). If none do, the error is
    /// raised into the script.
    pub fn on_tool_error(mut self, callback: OnToolErrorCallback) -> Self {
        self.on_tool_error.push(callback);
        self
    }

    /// Set the default retry budget applied to tools without a per-tool override.
    pub fn default_retry_budget(mut self, budget: RetryBudget) -> Self {
        self.default_retry_budget = Some(budget);
        self
    }

    /// Set a per-tool retry budget override (takes precedence over the default).
    pub fn tool_retry_budget(mut self, tool_name: impl Into<String>, budget: RetryBudget) -> Self {
        self.tool_retry_budgets.insert(tool_name.into(), budget);
        self
    }

    /// Set the circuit-breaker threshold: after this many consecutive failures
    /// in one invocation, a tool is short-circuited with an immediate error
    /// until the next run.
    pub fn circuit_breaker_threshold(mut self, threshold: u32) -> Self {
        self.circuit_breaker_threshold = Some(threshold);
        self
    }

    /// Set a JSON schema describing this agent's input (descriptive metadata,
    /// e.g. for exposing the agent as a tool; not enforced at runtime).
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input_schema = Some(schema);
        self
    }

    /// Require the final result to validate against this JSON schema. On a
    /// mismatch the model is asked to correct it, up to
    /// [`output_max_retries`](Self::output_max_retries) times.
    pub fn output_schema(mut self, schema: Value) -> Self {
        self.output_schema = Some(schema);
        self
    }

    /// Require the final result to match `T`'s JSON schema. Convenience over
    /// [`output_schema`](Self::output_schema) using `schemars`.
    pub fn output_type<T: schemars::JsonSchema>(mut self) -> Self {
        let schema = schemars::schema_for!(T);
        self.output_schema =
            Some(serde_json::to_value(schema).expect("schema serialization cannot fail"));
        self
    }

    /// Set the maximum number of output-schema correction retries (default 3).
    pub fn output_max_retries(mut self, retries: usize) -> Self {
        self.output_max_retries = retries;
        self
    }

    /// Set guardrails applied to the incoming user content before the run. A
    /// block aborts the run; a transform (e.g. PII redaction) rewrites it.
    /// No-op unless the `guardrails` feature is enabled.
    pub fn input_guardrails(mut self, guardrails: GuardrailSet) -> Self {
        self.input_guardrails = guardrails;
        self
    }

    /// Set guardrails applied to the final result before it is emitted.
    /// No-op unless the `guardrails` feature is enabled.
    pub fn output_guardrails(mut self, guardrails: GuardrailSet) -> Self {
        self.output_guardrails = guardrails;
        self
    }

    /// Sets an advisory [`DecisionGate`] asked about each tool call the script makes that the
    /// run's policy allows, as `LlmAgentBuilder::decision_gate` does.
    ///
    /// The gate can hold a call for a person's approval and never lets one run; a gate that
    /// fails holds the call.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use std::sync::Arc;
    /// use adk_core::{DecisionModelGate, GateRule, NamedQuestion, QuestionKind};
    ///
    /// let command = NamedQuestion::new(
    ///     "command",
    ///     "Did the person ask for this action?",
    ///     QuestionKind::binary(),
    /// );
    /// let gate = DecisionModelGate::new(decision_model, "gpt-6-luna")
    ///     .with_rule(GateRule::new(command, ["false"], 0.5)?);
    /// let agent = CodeActAgent::builder()
    ///     .name("analyst")
    ///     .model(model)
    ///     .runtime(runtime)
    ///     .decision_gate(Arc::new(gate))
    ///     .build()?;
    /// ```
    pub fn decision_gate(mut self, gate: Arc<dyn DecisionGate>) -> Self {
        self.decision_gate = Some(gate);
        self
    }

    /// Sets the [`PostCondition`] that checks, after a tool call the script makes runs, that
    /// it left the state its [`CallIntent::expectation`](adk_core::CallIntent::expectation)
    /// describes, as `LlmAgentBuilder::post_condition` does.
    ///
    /// A call the check does not confirm is answered as `LlmAgent` answers it: a read-only or
    /// idempotent call reads `{"status": "unmade", "note": ...}`, any other an outcome-unknown
    /// answer, and a repeat of the latter in the run waits for a person. For a tool in an
    /// ordered batch ([`Tool::batch_group`]) the answer is raised
    /// into the script, so the script stops as `LlmAgent` stops the batch. A call without an
    /// expectation is not checked.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use std::sync::Arc;
    /// use adk_core::DecisionPostCondition;
    ///
    /// let check = DecisionPostCondition::new(decision_model, "gpt-6-luna")
    ///     .with_actuator(desktop.clone());
    /// let agent = CodeActAgent::builder()
    ///     .name("operator")
    ///     .model(model)
    ///     .runtime(runtime)
    ///     .post_condition(Arc::new(check))
    ///     .build()?;
    /// ```
    pub fn post_condition(mut self, check: Arc<dyn PostCondition>) -> Self {
        self.post_condition = Some(check);
        self
    }

    /// Register an enhanced plugin. Plugins intercept tool and model calls
    /// (modify args/results/requests/responses or short-circuit them), running
    /// in priority order. Requires the `enhanced-plugins` feature.
    #[cfg(feature = "enhanced-plugins")]
    pub fn enhanced_plugin(mut self, plugin: Arc<dyn EnhancedPlugin>) -> Self {
        self.enhanced_plugins.push(plugin);
        self
    }

    /// Register multiple enhanced plugins at once.
    #[cfg(feature = "enhanced-plugins")]
    pub fn enhanced_plugins(mut self, plugins: Vec<Arc<dyn EnhancedPlugin>>) -> Self {
        self.enhanced_plugins.extend(plugins);
        self
    }

    /// Set the agent instruction, placed first in the system prompt.
    ///
    /// `{key}` is replaced with the session state value under `key` (an error when it is
    /// missing), `{key?}` with the value or nothing, `{app:key}`, `{user:key}`, and
    /// `{temp:key}` with prefixed state, and `{artifact.name}` with the artifact's text. See
    /// [`adk_core::inject_session_state`].
    pub fn instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// Set a dynamic instruction provider evaluated per invocation (takes
    /// precedence over the static [`instruction`](Self::instruction)).
    pub fn instruction_provider(mut self, provider: InstructionProvider) -> Self {
        self.instruction_provider = Some(Arc::new(provider));
        self
    }

    /// Set an instruction sent exactly as written, after any selected skill and before the
    /// global instruction and [`instruction`](Self::instruction).
    ///
    /// No `{key}` placeholder is read, so text you do not control — a skill file, a tool's
    /// documentation — keeps its braces.
    pub fn static_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.static_instruction = Some(instruction.into());
        self
    }

    /// Set a global instruction placed before the agent instruction. Supports the same
    /// `{key}` placeholders as [`instruction`](Self::instruction).
    pub fn global_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.global_instruction = Some(instruction.into());
        self
    }

    /// Set a dynamic global instruction provider evaluated per invocation (takes
    /// precedence over the static [`global_instruction`](Self::global_instruction)).
    pub fn global_instruction_provider(mut self, provider: GlobalInstructionProvider) -> Self {
        self.global_instruction_provider = Some(Arc::new(provider));
        self
    }

    /// Control which conversation history the agent sees (default: full).
    pub fn include_contents(mut self, include: IncludeContents) -> Self {
        self.include_contents = include;
        self
    }

    /// Set the maximum number of model turns.
    pub fn max_iterations(mut self, max: u32) -> Self {
        self.max_iterations = max;
        self
    }

    /// Set the maximum error-message length fed back to the model.
    pub fn max_error_chars(mut self, max: usize) -> Self {
        self.max_error_chars = max;
        self
    }

    /// Build the [`CodeActAgent`].
    ///
    /// # Errors
    /// Returns a config error if the model or runtime was not set, and an
    /// error with code `agent.duplicate_tool_name` when two tools share a name.
    pub fn build(self) -> adk_core::Result<CodeActAgent> {
        let model = self.model.ok_or_else(|| AdkError::config("CodeActAgent requires a model"))?;
        let runtime =
            self.runtime.ok_or_else(|| AdkError::config("CodeActAgent requires a code runtime"))?;

        // Reject duplicate sub-agent names: transfer targets are addressed by
        // name, so duplicates would make routing ambiguous (mirrors LlmAgent).
        let mut seen_names = std::collections::HashSet::new();
        for agent in &self.sub_agents {
            if !seen_names.insert(agent.name()) {
                return Err(AdkError::agent(format!("duplicate sub-agent name: {}", agent.name())));
            }
        }
        adk_core::ensure_unique_tool_names(&self.name, &self.tools)?;

        let capabilities = runtime.capabilities();
        if !capabilities.supports_suspension {
            let needs_suspension = !matches!(self.policy, ToolConfirmationPolicy::Never)
                || self.tools.iter().any(|t| t.is_long_running());
            if needs_suspension {
                tracing::warn!(
                    agent.name = %self.name,
                    "runtime cannot suspend; confirmations are rejected, long-running tools run inline, and nothing is checkpointed"
                );
            }
        }

        Ok(CodeActAgent {
            name: self.name,
            description: self.description,
            model,
            tools: self.tools,
            toolsets: self.toolsets,
            runtime,
            policy: self.policy,
            skills_index: self.skills_index,
            skill_policy: self.skill_policy,
            max_skill_chars: self.max_skill_chars,
            instruction: self.instruction,
            instruction_provider: self.instruction_provider,
            static_instruction: self.static_instruction,
            global_instruction: self.global_instruction,
            global_instruction_provider: self.global_instruction_provider,
            include_contents: self.include_contents,
            max_iterations: self.max_iterations,
            max_error_chars: self.max_error_chars,
            supports_suspension: capabilities.supports_suspension,
            sub_agents: self.sub_agents,
            disallow_transfer_to_parent: self.disallow_transfer_to_parent,
            disallow_transfer_to_peers: self.disallow_transfer_to_peers,
            generate_content_config: self.generate_content_config,
            tool_timeout: self.tool_timeout,
            output_key: self.output_key,
            before_callbacks: Arc::new(self.before_callbacks),
            after_callbacks: Arc::new(self.after_callbacks),
            before_model_callbacks: Arc::new(self.before_model_callbacks),
            after_model_callbacks: Arc::new(self.after_model_callbacks),
            before_tool_callbacks: Arc::new(self.before_tool_callbacks),
            after_tool_callbacks: Arc::new(self.after_tool_callbacks),
            after_tool_callbacks_full: Arc::new(self.after_tool_callbacks_full),
            default_retry_budget: self.default_retry_budget,
            tool_retry_budgets: self.tool_retry_budgets,
            circuit_breaker_threshold: self.circuit_breaker_threshold,
            on_tool_error: Arc::new(self.on_tool_error),
            input_schema: self.input_schema,
            output_schema: self.output_schema,
            output_max_retries: self.output_max_retries,
            input_guardrails: Arc::new(self.input_guardrails),
            output_guardrails: Arc::new(self.output_guardrails),
            decision_gate: self.decision_gate,
            post_condition: self.post_condition,
            // Build the plugin manager only when plugins are registered
            // (zero overhead otherwise).
            #[cfg(feature = "enhanced-plugins")]
            enhanced_plugin_manager: (!self.enhanced_plugins.is_empty())
                .then(|| Arc::new(EnhancedPluginManager::new(self.enhanced_plugins))),
        })
    }
}

impl Default for CodeActAgentBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Assemble the system prompt in priority order, omitting empty sections:
/// selected skill block, global instruction, agent instruction, base CodeAct
/// contract, runtime environment, runtime-rendered tools, and the transfer
/// section.
fn assemble_system_prompt(
    skill: Option<&str>,
    static_instruction: Option<&str>,
    global: Option<&str>,
    instruction: Option<&str>,
    runtime_prompt: &str,
    tools_section: &str,
    transfer_section: Option<&str>,
) -> String {
    [
        skill.unwrap_or_default(),
        static_instruction.unwrap_or_default(),
        global.unwrap_or_default(),
        instruction.unwrap_or_default(),
        CODEACT_SYSTEM_PROMPT,
        runtime_prompt,
        tools_section,
        transfer_section.unwrap_or_default(),
    ]
    .into_iter()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n")
}

/// A per-call [`ToolContext`] for CodeAct tool calls.
///
/// One is built for each tool invocation. It carries the interpreter's call id
/// (so `function_call_id` is meaningful and correlatable) and its own actions
/// buffer, and otherwise delegates every capability — artifacts, memory, shared
/// state, user scopes, and secrets — to the live invocation context, matching
/// `LlmAgent`'s `AgentToolContext` so tools behave identically under either
/// agent.
struct CodeToolContext {
    inner: Arc<dyn InvocationContext>,
    function_call_id: String,
    idempotency_key: String,
    actions: Mutex<EventActions>,
    /// The names of the agent's tools, which bound what a tool may start for it.
    agent_tools: Vec<String>,
    /// What let the call run, as the governed path reported it.
    confirmation_source: std::sync::OnceLock<adk_core::ConfirmationSource>,
}

impl CodeToolContext {
    /// Builds the context for call `call_id` of the program on model turn
    /// `iteration` of run `run_id`.
    ///
    /// Interpreter call ids restart with every program, so the idempotency key
    /// names the run and the turn as well: two calls in one program never share
    /// a key, and a call replayed from a checkpoint keeps its key.
    fn new(
        inner: Arc<dyn InvocationContext>,
        run_id: &str,
        iteration: u32,
        call_id: u64,
        tools: &ToolMap,
    ) -> Self {
        let idempotency_key = format!(
            "{}/{}/{}/codeact/{run_id}/{iteration}/{call_id}",
            inner.app_name(),
            inner.user_id(),
            inner.session_id(),
        );
        Self {
            inner,
            function_call_id: call_id.to_string(),
            idempotency_key,
            actions: Mutex::new(EventActions::default()),
            agent_tools: tools.keys().cloned().collect(),
            confirmation_source: std::sync::OnceLock::new(),
        }
    }
}

#[async_trait]
impl ReadonlyContext for CodeToolContext {
    fn invocation_id(&self) -> &str {
        self.inner.invocation_id()
    }
    fn agent_name(&self) -> &str {
        self.inner.agent_name()
    }
    fn user_id(&self) -> &str {
        self.inner.user_id()
    }
    fn app_name(&self) -> &str {
        self.inner.app_name()
    }
    fn session_id(&self) -> &str {
        self.inner.session_id()
    }
    fn branch(&self) -> &str {
        self.inner.branch()
    }
    fn user_content(&self) -> &Content {
        self.inner.user_content()
    }

    fn acting_context(&self) -> adk_core::ActingContext {
        self.inner.acting_context()
    }

    fn is_authenticated(&self) -> bool {
        self.inner.is_authenticated()
    }

    fn acting_agent_name(&self) -> &str {
        self.inner.acting_agent_name()
    }

    fn state(&self) -> Option<&dyn adk_core::State> {
        self.inner.state()
    }
}

#[async_trait]
impl CallbackContext for CodeToolContext {
    fn artifacts(&self) -> Option<Arc<dyn Artifacts>> {
        self.inner.artifacts()
    }
    fn shared_state(&self) -> Option<Arc<SharedState>> {
        self.inner.shared_state()
    }

    fn tool_outcome(&self) -> Option<adk_core::ToolOutcome> {
        self.inner.tool_outcome()
    }

    fn tool_name(&self) -> Option<&str> {
        self.inner.tool_name()
    }

    fn tool_input(&self) -> Option<&serde_json::Value> {
        self.inner.tool_input()
    }
}

#[async_trait]
impl ToolContext for CodeToolContext {
    fn function_call_id(&self) -> &str {
        &self.function_call_id
    }
    fn agent_tool_names(&self) -> Option<Vec<String>> {
        Some(self.agent_tools.clone())
    }
    fn confirmation_source(&self) -> Option<adk_core::ConfirmationSource> {
        self.confirmation_source.get().copied()
    }
    fn resource_lanes(&self) -> Arc<dyn adk_core::ResourceLanes> {
        self.inner.resource_lanes()
    }
    fn idempotency_key(&self) -> String {
        self.idempotency_key.clone()
    }
    fn actions(&self) -> EventActions {
        self.actions.lock().unwrap().clone()
    }
    fn set_actions(&self, actions: EventActions) {
        *self.actions.lock().unwrap() = actions;
    }
    async fn search_memory(&self, query: &str) -> adk_core::Result<Vec<MemoryEntry>> {
        match self.inner.memory() {
            Some(memory) => memory.search(query).await,
            None => Ok(vec![]),
        }
    }
    fn memory(&self) -> Option<Arc<dyn adk_core::Memory>> {
        self.inner.memory()
    }
    fn session(&self) -> Option<&dyn adk_core::Session> {
        Some(self.inner.session())
    }
    fn run_config(&self) -> Option<&adk_core::RunConfig> {
        Some(self.inner.run_config())
    }
    fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
    fn request_metadata(&self) -> HashMap<String, serde_json::Value> {
        self.inner.request_metadata()
    }
    fn delegation_depth(&self) -> u32 {
        self.inner.delegation_depth()
    }
    fn max_delegation_depth(&self) -> Option<u32> {
        self.inner.max_delegation_depth()
    }

    fn orchestration_root_invocation_id(&self) -> &str {
        self.inner.orchestration_root_invocation_id()
    }

    fn orchestration_edge_id(&self) -> Option<&str> {
        self.inner.orchestration_edge_id()
    }
    fn user_scopes(&self) -> Vec<String> {
        self.inner.user_scopes()
    }
    async fn get_secret(&self, name: &str) -> adk_core::Result<Option<String>> {
        self.inner.get_secret(name).await
    }

    async fn get_secret_for_purpose(
        &self,
        name: &str,
        purpose: &str,
    ) -> adk_core::Result<Option<String>> {
        // Inline code runs under the CodeAct agent rather than a named tool, so the
        // identity presented is the run's, with the stated purpose attached.
        let request = adk_core::SecretRequest::new(name)
            .with_identity(self.inner.app_name(), self.inner.user_id(), self.inner.session_id())
            .with_invocation_id(self.inner.invocation_id())
            .with_purpose(purpose);
        self.inner.get_secret_for(&request).await
    }
}

/// Wraps a [`CallbackContext`] to expose a [`ToolOutcome`] to after-tool
/// callbacks via [`CallbackContext::tool_outcome`], matching `LlmAgent`'s
/// after-tool callback surface. Every other capability delegates to `inner`.
struct ToolOutcomeContext {
    inner: Arc<dyn CallbackContext>,
    outcome: ToolOutcome,
}

impl ToolOutcomeContext {
    fn new(inner: Arc<dyn CallbackContext>, outcome: ToolOutcome) -> Self {
        Self { inner, outcome }
    }
}

#[async_trait]
impl ReadonlyContext for ToolOutcomeContext {
    fn invocation_id(&self) -> &str {
        self.inner.invocation_id()
    }
    fn agent_name(&self) -> &str {
        self.inner.agent_name()
    }
    fn user_id(&self) -> &str {
        self.inner.user_id()
    }
    fn app_name(&self) -> &str {
        self.inner.app_name()
    }
    fn session_id(&self) -> &str {
        self.inner.session_id()
    }
    fn branch(&self) -> &str {
        self.inner.branch()
    }
    fn user_content(&self) -> &Content {
        self.inner.user_content()
    }

    fn acting_context(&self) -> adk_core::ActingContext {
        self.inner.acting_context()
    }

    fn is_authenticated(&self) -> bool {
        self.inner.is_authenticated()
    }

    fn acting_agent_name(&self) -> &str {
        self.inner.acting_agent_name()
    }

    fn state(&self) -> Option<&dyn adk_core::State> {
        self.inner.state()
    }
}

#[async_trait]
impl CallbackContext for ToolOutcomeContext {
    fn artifacts(&self) -> Option<Arc<dyn Artifacts>> {
        self.inner.artifacts()
    }
    fn shared_state(&self) -> Option<Arc<SharedState>> {
        self.inner.shared_state()
    }
    fn tool_outcome(&self) -> Option<ToolOutcome> {
        Some(self.outcome.clone())
    }

    fn tool_name(&self) -> Option<&str> {
        self.inner.tool_name()
    }

    fn tool_input(&self) -> Option<&serde_json::Value> {
        self.inner.tool_input()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codeact::test_support::{
        MockInvocationContext, Planned, ScriptedRuntime, call_id_tool, echo_tool,
        escalating_long_running_tool, escalating_tool, failing_tool, fake_agent, fake_toolset,
        flaky_tool, flaky_tool_with_effect, long_running_tool, route_tool, skip_summarization_tool,
        sleeping_tool, state_tool, text_agent,
    };
    use adk_core::FunctionResponseData;
    use serde_json::json;
    use std::sync::Mutex as StdMutex;

    struct FakeLlm {
        script: String,
        calls: StdMutex<u32>,
        seen: StdMutex<Vec<Vec<Content>>>,
        seen_config: StdMutex<Vec<Option<GenerateContentConfig>>>,
    }

    impl FakeLlm {
        fn new(script: &str) -> Arc<Self> {
            Arc::new(Self {
                script: script.to_string(),
                calls: StdMutex::new(0),
                seen: StdMutex::new(vec![]),
                seen_config: StdMutex::new(vec![]),
            })
        }
        fn calls(&self) -> u32 {
            *self.calls.lock().unwrap()
        }
        fn last_config(&self) -> Option<GenerateContentConfig> {
            self.seen_config.lock().unwrap().last().cloned().flatten()
        }
    }

    #[async_trait]
    impl Llm for FakeLlm {
        fn name(&self) -> &str {
            "fake"
        }
        async fn generate_content(
            &self,
            req: LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            *self.calls.lock().unwrap() += 1;
            self.seen.lock().unwrap().push(req.contents.clone());
            self.seen_config.lock().unwrap().push(req.config.clone());
            let response = adk_core::model::LlmResponse::new(
                Content::new("model").with_text(self.script.clone()),
            );
            Ok(Box::pin(futures::stream::once(async move { Ok(response) })))
        }
    }

    /// A `LoopInputs` with test defaults: empty tools, no policy, suspension on,
    /// system prompt `"sys"`. Tests override individual fields as needed.
    fn base_inputs(
        model: Arc<dyn Llm>,
        runtime: Arc<dyn CodeRuntime>,
        incoming: Content,
    ) -> LoopInputs {
        LoopInputs {
            model,
            runtime,
            tools: vec![],
            policy: ToolConfirmationPolicy::Never,
            invocation_ctx: Arc::new(MockInvocationContext::new(incoming.clone())),
            conversation: vec![incoming.clone()],
            incoming,
            system_prompt: "sys".to_string(),
            pending: None,
            held_window: None,
            invocation_id: "inv-1".to_string(),
            agent_name: "code-agent".to_string(),
            max_iterations: DEFAULT_MAX_ITERATIONS,
            max_error_chars: DEFAULT_MAX_ERROR_CHARS,
            supports_suspension: true,
            transfer_targets: Vec::new(),
            generate_content_config: None,
            tool_timeout: DEFAULT_TOOL_TIMEOUT,
            output_key: None,
            default_retry_budget: None,
            tool_retry_budgets: HashMap::new(),
            circuit_breaker_threshold: None,
            on_tool_error: Arc::new(Vec::new()),
            before_model_callbacks: Arc::new(Vec::new()),
            after_model_callbacks: Arc::new(Vec::new()),
            before_tool_callbacks: Arc::new(Vec::new()),
            after_tool_callbacks: Arc::new(Vec::new()),
            after_tool_callbacks_full: Arc::new(Vec::new()),
            output_schema: None,
            output_max_retries: DEFAULT_OUTPUT_MAX_RETRIES,
            output_guardrails: Arc::new(GuardrailSet::new()),
            decision_gate: None,
            post_condition: None,
            #[cfg(feature = "enhanced-plugins")]
            enhanced_plugin_manager: None,
        }
    }

    /// Drive `run_codeact` with fakes and collect all emitted events.
    #[allow(clippy::too_many_arguments)]
    async fn drive(
        model: Arc<dyn Llm>,
        runtime: Arc<dyn CodeRuntime>,
        tools: Vec<Arc<dyn Tool>>,
        policy: ToolConfirmationPolicy,
        decisions: HashMap<String, ToolConfirmationDecision>,
        incoming: Content,
        pending: Option<CodeActCheckpoint>,
        supports_suspension: bool,
    ) -> Vec<Event> {
        let mut input = base_inputs(model, runtime, incoming.clone());
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(incoming).with_confirmation_decisions(decisions));
        input.tools = tools;
        input.policy = policy;
        input.pending = pending;
        input.supports_suspension = supports_suspension;
        collect(input).await
    }

    /// Drive a fresh loop whose pre-assembled system prompt includes a transfer
    /// section for `targets` (mirroring what `run` builds).
    async fn drive_targets(
        model: Arc<dyn Llm>,
        runtime: Arc<dyn CodeRuntime>,
        targets: Vec<String>,
        incoming: Content,
    ) -> Vec<Event> {
        let mut input = base_inputs(model, runtime, incoming);
        input.system_prompt = format!("sys\n\n{}", transfer_prompt(&targets));
        input.transfer_targets = targets;
        collect(input).await
    }

    /// Run a loop to exhaustion and collect every emitted event.
    async fn collect(input: LoopInputs) -> Vec<Event> {
        let mut events = Vec::new();
        let mut stream = Box::pin(run_codeact(input));
        while let Some(item) = stream.next().await {
            events.push(item.expect("ok event"));
        }
        events
    }

    fn user(text: &str) -> Content {
        Content::new("user").with_text(text)
    }

    fn final_text(event: &Event) -> Option<String> {
        event.llm_response.content.as_ref()?.parts.first()?.text().map(str::to_string)
    }

    fn pending_in(event: &Event) -> Option<CodeActCheckpoint> {
        event
            .actions
            .state_delta
            .get(PENDING_STATE_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// A model that ends its turn with `finish_reason`, `text`, and an optional provider error.
    struct FinishingLlm {
        finish_reason: adk_core::FinishReason,
        text: &'static str,
        error: Option<(&'static str, &'static str)>,
    }

    #[async_trait]
    impl Llm for FinishingLlm {
        fn name(&self) -> &str {
            "finishing"
        }
        async fn generate_content(
            &self,
            _req: LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            let mut response =
                adk_core::model::LlmResponse::new(Content::new("model").with_text(self.text));
            response.finish_reason = Some(self.finish_reason);
            response.error_code = self.error.map(|(code, _)| code.to_string());
            response.error_message = self.error.map(|(_, message)| message.to_string());
            Ok(Box::pin(futures::stream::once(async move { Ok(response) })))
        }
    }

    /// The first error the loop yields, and how many planned programs no script started.
    async fn first_error(model: FinishingLlm) -> (AdkError, usize) {
        let runtime = Arc::new(ScriptedRuntime::new(vec![vec![Planned::Complete(
            json!({"type": "final_result", "value": "ran anyway"}),
        )]]));
        let input = base_inputs(Arc::new(model), runtime.clone(), user("go"));
        let mut stream = Box::pin(run_codeact(input));
        let error = loop {
            match stream.next().await.expect("the loop ends with an error") {
                Ok(_) => continue,
                Err(error) => break error,
            }
        };
        (error, runtime.programs_left())
    }

    #[tokio::test]
    async fn a_refusal_ends_the_run_without_running_a_script() {
        let (error, programs_left) = first_error(FinishingLlm {
            finish_reason: adk_core::FinishReason::Refusal,
            text: "I can't help with that.",
            error: None,
        })
        .await;
        assert_eq!(
            (error.code, error.category, programs_left),
            ("model.refusal", adk_core::ErrorCategory::Forbidden, 1)
        );
        assert!(error.message.contains("I can't help with that."), "{}", error.message);
    }

    #[tokio::test]
    async fn a_refusal_reported_with_an_error_code_keeps_the_provider_message() {
        let (error, programs_left) = first_error(FinishingLlm {
            finish_reason: adk_core::FinishReason::Refusal,
            text: "",
            error: Some(("refusal", "Claude declined the request (category cyber): Declined.")),
        })
        .await;
        assert_eq!((error.code, programs_left), ("model.refusal", 1));
        assert!(error.message.contains("category cyber"), "{}", error.message);
        assert_eq!(error.details.metadata["provider_error_code"], json!("refusal"));
    }

    #[tokio::test]
    async fn a_malformed_tool_call_ends_the_run_without_running_a_script() {
        let (error, programs_left) = first_error(FinishingLlm {
            finish_reason: adk_core::FinishReason::MalformedToolCall,
            text: "",
            error: None,
        })
        .await;
        assert_eq!((error.code, programs_left), ("model.malformed_tool_call", 1));
    }

    #[tokio::test]
    async fn produces_final_result() {
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "answer"}),
            )]])),
            vec![],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("answer"));
    }

    #[tokio::test]
    async fn inline_tool_brackets_with_before_and_after_checkpoints() {
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("echo", json!({"msg": "x"}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "done"})),
            ]])),
            vec![echo_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;

        // before (PendingResult), after (Resolved), final (cleared).
        let dispositions: Vec<_> =
            events.iter().filter_map(pending_in).map(|c| c.disposition).collect();
        assert!(matches!(dispositions.first(), Some(Disposition::PendingResult)));
        assert!(matches!(dispositions.get(1), Some(Disposition::Resolved(_))));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // final event clears the pending state
        assert_eq!(
            events.last().unwrap().actions.state_delta.get(PENDING_STATE_KEY),
            Some(&Value::Null)
        );
    }

    #[tokio::test]
    async fn no_checkpoints_without_suspension() {
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::new(vec![vec![
                Planned::call("echo", json!({"msg": "x"}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "inline"})),
            ]])),
            vec![echo_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            false,
        )
        .await;
        // Only the final event; no durability checkpoints were written.
        assert_eq!(events.len(), 1);
        assert_eq!(final_text(&events[0]).as_deref(), Some("inline"));
    }

    #[tokio::test]
    async fn long_running_suspends_then_resumes_from_checkpoint() {
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("slow", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "completed"})),
        ]]));

        // First invocation: suspends to a checkpoint.
        let events = drive(
            FakeLlm::new("noop"),
            runtime.clone(),
            vec![long_running_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        let suspend = events.last().unwrap();
        assert_eq!(suspend.long_running_tool_ids, vec!["slow".to_string()]);
        let cp = pending_in(suspend).expect("checkpoint persisted");
        assert!(matches!(cp.disposition, Disposition::AwaitingCompletion { .. }));

        // Second invocation: the result arrives as a FunctionResponse.
        let completion = Content {
            role: "user".to_string(),
            parts: vec![Part::FunctionResponse {
                function_response: adk_core::FunctionResponseData::new("slow", json!({"ok": true})),
                id: None,
                annotations: None,
            }],
        };
        let events = drive(
            FakeLlm::new("noop"),
            runtime,
            vec![long_running_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            completion,
            Some(cp),
            true,
        )
        .await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("completed"));
    }

    #[tokio::test]
    async fn stdout_before_a_suspend_is_persisted_in_the_checkpoint() {
        // The script prints before calling a long-running tool; that output must
        // ride along in the checkpoint transcript so it is not lost across the
        // suspend/resume boundary.
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call_with_stdout("slow", json!({}), 1, "working...\n"),
            Planned::Complete(json!({"type": "final_result", "value": "completed"})),
        ]]));

        let events = drive(
            FakeLlm::new("noop"),
            runtime,
            vec![long_running_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;

        let cp = pending_in(events.last().unwrap()).expect("checkpoint persisted");
        let printed = cp
            .transcript
            .iter()
            .filter_map(|c| c.parts.first().and_then(Part::text))
            .any(|t| t.contains("Output (stdout):") && t.contains("working..."));
        assert!(printed, "stdout was not persisted in the checkpoint transcript: {cp:?}");
    }

    #[test]
    fn transcript_with_stdout_appends_only_when_non_empty() {
        let base = vec![Content::new("user").with_text("hi")];
        assert_eq!(transcript_with_stdout(&base, "", 100).len(), 1);
        let with = transcript_with_stdout(&base, "printed", 100);
        assert_eq!(with.len(), 2);
        assert!(
            with[1].parts.first().and_then(Part::text).unwrap().contains("printed"),
            "appended entry should carry the stdout"
        );
    }

    #[tokio::test]
    async fn recovers_from_resolved_checkpoint_without_rerunning_tool() {
        // A crafted "after" checkpoint: resume with the stored result.
        let snapshot = serde_json::to_vec(&vec![Planned::Complete(
            json!({"type": "final_result", "value": "recovered"}),
        )])
        .unwrap();
        let cp = CodeActCheckpoint {
            iteration: 1,
            transcript: vec![],
            snapshot,
            call: PendingToolCall { call_id: 1, tool: "echo".into(), args: json!({}) },
            disposition: Disposition::Resolved(ResolutionRecord::Value(json!("stored"))),
            tool_roster: vec!["echo".to_string()],
            run_id: None,
        };
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![])),
            vec![echo_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("ignored"),
            Some(cp),
            true,
        )
        .await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("recovered"));
    }

    #[tokio::test]
    async fn tool_failure_raises_into_script() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "caught"})),
        ]]));
        let events = drive(
            FakeLlm::new("noop"),
            rt.clone(),
            vec![failing_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("caught"));
        assert!(rt.last_raise().unwrap().contains("not_found"));
    }

    /// Replaces the history with one notice once asked `compact_on` times or more, recording
    /// each trigger it is asked with.
    #[derive(Debug, Default)]
    struct NoticeCompactor {
        compact_on: usize,
        triggers: StdMutex<Vec<adk_core::CompactionTrigger>>,
    }

    #[async_trait]
    impl adk_core::HistoryCompactor for NoticeCompactor {
        async fn compact(
            &self,
            _ctx: Arc<dyn InvocationContext>,
            _model: Arc<dyn Llm>,
            request: adk_core::HistoryCompactionRequest<'_>,
        ) -> adk_core::Result<Option<adk_core::CompactedHistory>> {
            let mut triggers = self.triggers.lock().unwrap();
            triggers.push(request.trigger);
            if triggers.len() < self.compact_on {
                return Ok(None);
            }
            let mut event = Event::new("inv-1");
            event.actions.compaction = Some(adk_core::EventCompaction {
                start_timestamp: chrono::Utc::now(),
                end_timestamp: chrono::Utc::now(),
                compacted_content: adk_core::history::system_notice("compacted"),
            });
            Ok(Some(adk_core::CompactedHistory {
                history: vec![adk_core::history::system_notice("compacted")],
                event: Some(event),
            }))
        }
    }

    /// Rejects its first request as too long inside the stream, then answers as `FakeLlm`.
    struct RejectsFirst {
        inner: Arc<FakeLlm>,
        rejected: StdMutex<bool>,
    }

    #[async_trait]
    impl Llm for RejectsFirst {
        fn name(&self) -> &str {
            "rejects-first"
        }
        async fn generate_content(
            &self,
            req: LlmRequest,
            stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            if !std::mem::replace(&mut *self.rejected.lock().unwrap(), true) {
                let error = AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::InvalidInput,
                    "model.test.api_error",
                    "400: prompt is too long: 1048577 tokens > 1000000 maximum",
                );
                return Ok(Box::pin(futures::stream::once(async move { Err(error) })));
            }
            self.inner.generate_content(req, stream).await
        }
    }

    fn with_compactor(input: &mut LoopInputs, compactor: Arc<NoticeCompactor>) {
        let config =
            adk_core::RunConfig { history_compactor: Some(compactor), ..Default::default() };
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_run_config(config));
    }

    #[tokio::test]
    async fn the_transcript_is_compacted_before_each_model_call() {
        let model = FakeLlm::new("noop");
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![
            vec![Planned::Raised("the first try failed".to_string())],
            vec![Planned::Complete(json!({"type": "final_result", "value": "done"}))],
        ]));
        let compactor = Arc::new(NoticeCompactor { compact_on: 2, ..Default::default() });
        let mut input = base_inputs(model.clone(), rt, user("go"));
        with_compactor(&mut input, compactor.clone());

        let events = collect(input).await;

        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(
            *compactor.triggers.lock().unwrap(),
            vec![adk_core::CompactionTrigger::BeforeModelCall; 2]
        );
        // The system prompt stays; the rest of the transcript is the compactor's.
        assert_eq!(
            model.seen.lock().unwrap()[1],
            vec![user("sys"), adk_core::history::system_notice("compacted")]
        );
        assert_eq!(events.iter().filter(|event| event.actions.compaction.is_some()).count(), 1);
    }

    #[tokio::test]
    async fn a_script_request_rejected_as_too_long_is_compacted_and_sent_once_more() {
        let inner = FakeLlm::new("noop");
        let model = Arc::new(RejectsFirst { inner: inner.clone(), rejected: StdMutex::new(false) });
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
            json!({"type": "final_result", "value": "done"}),
        )]]));
        let compactor = Arc::new(NoticeCompactor { compact_on: 2, ..Default::default() });
        let mut input = base_inputs(model, rt, user("go"));
        with_compactor(&mut input, compactor.clone());

        let events = collect(input).await;

        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(
            *compactor.triggers.lock().unwrap(),
            vec![
                adk_core::CompactionTrigger::BeforeModelCall,
                adk_core::CompactionTrigger::ContextLimitExceeded
            ]
        );
        assert_eq!(inner.calls(), 1, "the compacted request was sent once more");
    }

    /// The full Agent path: `run()` reads session state, suspends, and on a
    /// second `run()` (with the result in the message) resumes to a final.
    #[tokio::test]
    async fn run_round_trips_through_session_state() {
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("slow", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "completed"})),
            ]])))
            .tool(long_running_tool())
            .build()
            .unwrap();

        // First run: suspends, persisting the checkpoint to session state.
        let ctx1 = Arc::new(MockInvocationContext::new(user("go")));
        let mut state = HashMap::new();
        let mut stream = agent.run(ctx1).await.unwrap();
        while let Some(item) = stream.next().await {
            let event = item.unwrap();
            for (k, v) in &event.actions.state_delta {
                state.insert(k.clone(), v.clone());
            }
        }
        assert!(state.contains_key(PENDING_STATE_KEY));

        // Second run: the result arrives as a FunctionResponse; the seeded
        // session state carries the checkpoint.
        let completion = Content {
            role: "user".to_string(),
            parts: vec![Part::FunctionResponse {
                function_response: FunctionResponseData::new("slow", json!({"ok": true})),
                id: None,
                annotations: None,
            }],
        };
        let ctx2 = Arc::new(MockInvocationContext::new(completion).with_state(state));
        let mut last = None;
        let mut stream = agent.run(ctx2).await.unwrap();
        while let Some(item) = stream.next().await {
            last = Some(item.unwrap());
        }
        let last = last.unwrap();
        assert_eq!(final_text(&last).as_deref(), Some("completed"));
        assert_eq!(last.actions.state_delta.get(PENDING_STATE_KEY), Some(&Value::Null));
    }

    #[tokio::test]
    async fn observation_then_final_records_model_turns() {
        let model = FakeLlm::new("the script");
        let events = drive(
            model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(json!({"type": "observation", "value": "look"}))],
                vec![Planned::Complete(json!({"type": "final_result", "value": "done"}))],
            ])),
            vec![],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(model.calls(), 2);
        let second = &model.seen.lock().unwrap()[1];
        assert!(second.iter().any(|c| c.role == "model"));
    }

    #[tokio::test]
    async fn a_steering_message_joins_the_transcript_after_a_script_turn() {
        let inbox = adk_core::SteeringInbox::new();
        let receipt =
            inbox.push(user("use metric units"), user("use metric units"), "user", true).unwrap();
        let model = FakeLlm::new("the script");
        let mut input = base_inputs(
            model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(json!({"type": "observation", "value": "look"}))],
                vec![Planned::Complete(json!({"type": "final_result", "value": "done"}))],
            ])),
            user("go"),
        );
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_steering_inbox(inbox));
        let events = collect(input).await;

        let steered: Vec<&Event> =
            events.iter().filter(|event| event.actions.steering.is_some()).collect();
        assert_eq!(steered.len(), 1);
        assert_eq!(
            (
                steered[0].author.as_str(),
                steered[0].llm_response.content.clone(),
                steered[0].actions.input_screened,
                steered[0].actions.steering.as_ref().map(|marker| marker.steer_id.as_str()),
            ),
            ("user", Some(user("use metric units")), true, Some(receipt.steer_id()))
        );
        // The second request carries it after the first turn's observation.
        let second = model.seen.lock().unwrap()[1].clone();
        assert_eq!(second.last(), Some(&user("use metric units")));
        assert!(second[second.len() - 2].parts[0].text().unwrap().starts_with("Observation:"));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn a_script_that_answers_directly_never_takes_steering() {
        let inbox = adk_core::SteeringInbox::new();
        let _receipt =
            inbox.push(user("keep it short"), user("keep it short"), "user", false).unwrap();
        let mut input = base_inputs(
            FakeLlm::new("the script"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "done"}),
            )]])),
            user("go"),
        );
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_steering_inbox(inbox.clone()));
        let events = collect(input).await;

        assert!(events.iter().all(|event| event.actions.steering.is_none()));
        assert_eq!(
            inbox.drain().into_iter().map(|message| message.content).collect::<Vec<_>>(),
            vec![user("keep it short")]
        );
    }

    #[test]
    fn extract_code_handles_language_tag_and_fallback() {
        assert_eq!(extract_code_block("```python\nreturn 42\n```"), "return 42");
        assert_eq!(extract_code_block("```js\nx;\n```"), "x;");
        assert_eq!(extract_code_block("return 1"), "return 1");
    }

    #[test]
    fn assemble_orders_sections() {
        let prompt = assemble_system_prompt(
            Some("SKILL"),
            Some("LITERAL {window_id}"),
            Some("GLOBAL"),
            Some("HOUSE"),
            "RT-ENV",
            "TOOLS",
            Some("XFER"),
        );
        let skill = prompt.find("SKILL").unwrap();
        let literal = prompt.find("LITERAL {window_id}").unwrap();
        let global = prompt.find("GLOBAL").unwrap();
        let user = prompt.find("HOUSE").unwrap();
        let base = prompt.find("You act by writing code").unwrap();
        let rt = prompt.find("RT-ENV").unwrap();
        let tools = prompt.find("TOOLS").unwrap();
        let xfer = prompt.find("XFER").unwrap();
        assert!(
            skill < literal
                && literal < global
                && global < user
                && user < base
                && base < rt
                && rt < tools
                && tools < xfer
        );
    }

    #[test]
    fn builder_requires_model_and_runtime() {
        assert!(CodeActAgent::builder().build().unwrap_err().message.contains("model"));
    }

    #[test]
    fn builder_rejects_two_tools_with_one_name() {
        let builder = || {
            CodeActAgent::builder()
                .model(FakeLlm::new("noop"))
                .runtime(Arc::new(ScriptedRuntime::new(vec![])))
                .tool(echo_tool())
        };
        let err = builder().tool(echo_tool()).build().unwrap_err();
        assert_eq!(err.code, adk_core::DUPLICATE_TOOL_NAME_CODE);
        assert!(err.message.contains("'echo'"), "{}", err.message);
        assert!(builder().build().is_ok());
    }

    #[tokio::test]
    async fn generation_config_is_sent_to_the_model() {
        let model = FakeLlm::new("noop");
        let mut input = base_inputs(
            model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "done"}),
            )]])),
            user("go"),
        );
        input.generate_content_config =
            Some(GenerateContentConfig { temperature: Some(0.5), ..Default::default() });
        collect(input).await;
        assert_eq!(model.last_config().and_then(|c| c.temperature), Some(0.5));
    }

    #[tokio::test]
    async fn output_key_stores_final_result_in_state() {
        let mut input = base_inputs(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": {"answer": 42}}),
            )]])),
            user("go"),
        );
        input.output_key = Some("result".to_string());
        let events = collect(input).await;
        let last = events.last().unwrap();
        assert_eq!(last.actions.state_delta.get("result"), Some(&json!({"answer": 42})));
    }

    #[tokio::test]
    async fn tool_timeout_raises_into_the_script() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("sleeper", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "recovered"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![sleeping_tool()];
        input.tool_timeout = Duration::from_millis(20);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("recovered"));
        assert!(rt.last_raise().unwrap().contains("timed out"));
    }

    #[tokio::test]
    async fn before_agent_callback_short_circuits_the_loop() {
        let model = FakeLlm::new("noop");
        let before: BeforeAgentCallback = Box::new(|_ctx| {
            Box::pin(async { Ok(Some(Content::new("model").with_text("intercepted"))) })
        });
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![])))
            .before_callback(before)
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("intercepted"));
        // The model was never consulted because the loop was short-circuited.
        assert_eq!(model.calls(), 0);
    }

    #[tokio::test]
    async fn after_agent_callback_runs_on_completion() {
        let after: AfterAgentCallback = Box::new(|_ctx| {
            Box::pin(async { Ok(Some(Content::new("model").with_text("after-done"))) })
        });
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "answer"}),
            )]])))
            .after_callback(after)
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        // The final result is emitted, then the after-agent callback content.
        assert!(events.iter().any(|e| final_text(e).as_deref() == Some("answer")));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after-done"));
    }

    #[tokio::test]
    async fn after_agent_callback_skipped_on_suspend() {
        let after: AfterAgentCallback = Box::new(|_ctx| {
            Box::pin(async { Ok(Some(Content::new("model").with_text("after-done"))) })
        });
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("slow", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "unreached"})),
            ]])))
            .tool(long_running_tool())
            .after_callback(after)
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        // The run suspended, so the after-agent callback must not have fired.
        assert!(events.iter().all(|e| final_text(e).as_deref() != Some("after-done")));
    }

    /// Concatenated text of the transcript the model saw on its first call.
    fn first_transcript_text(model: &FakeLlm) -> String {
        model
            .seen
            .lock()
            .unwrap()
            .first()
            .map(|contents| {
                contents
                    .iter()
                    .flat_map(|c| c.parts.iter())
                    .filter_map(|p| p.text())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }

    fn final_runtime() -> Arc<ScriptedRuntime> {
        Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
            json!({"type": "final_result", "value": "x"}),
        )]]))
    }

    #[tokio::test]
    async fn agent_instruction_precedes_the_contract() {
        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .instruction("HOUSE RULES")
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        let sys = first_transcript_text(&model);
        assert!(sys.find("HOUSE RULES").unwrap() < sys.find("You act by writing code").unwrap());
    }

    #[tokio::test]
    async fn instruction_provider_takes_precedence_over_static() {
        let model = FakeLlm::new("noop");
        let provider: InstructionProvider =
            Box::new(|_ctx| Box::pin(async { Ok("DYNAMIC RULES".to_string()) }));
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .instruction("STATIC RULES")
            .instruction_provider(provider)
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        let sys = first_transcript_text(&model);
        assert!(sys.contains("DYNAMIC RULES"));
        assert!(!sys.contains("STATIC RULES"));
    }

    #[tokio::test]
    async fn global_instruction_precedes_agent_instruction() {
        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .global_instruction("GLOBAL IDENTITY")
            .instruction("AGENT RULES")
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        let sys = first_transcript_text(&model);
        assert!(sys.find("GLOBAL IDENTITY").unwrap() < sys.find("AGENT RULES").unwrap());
    }

    #[tokio::test]
    async fn static_instruction_is_sent_as_written_before_the_global_instruction() {
        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .static_instruction("Call set_target {window_id} first.")
            .global_instruction("GLOBAL IDENTITY")
            .instruction("AGENT RULES")
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        let sys = first_transcript_text(&model);
        let literal = sys.find("Call set_target {window_id} first.").unwrap();
        assert!(literal < sys.find("GLOBAL IDENTITY").unwrap());
    }

    #[tokio::test]
    async fn default_include_contents_seeds_conversation_history() {
        let model = FakeLlm::new("noop");
        let agent =
            CodeActAgent::builder().model(model.clone()).runtime(final_runtime()).build().unwrap();
        let ctx = MockInvocationContext::new(user("q2")).with_history(vec![
            user("q1"),
            Content::new("model").with_text("a1"),
            user("q2"),
        ]);
        run_collect(&agent, Arc::new(ctx)).await;
        let transcript = first_transcript_text(&model);
        assert!(transcript.contains("q1"));
        assert!(transcript.contains("a1"));
    }

    #[tokio::test]
    async fn include_contents_none_excludes_history() {
        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .include_contents(IncludeContents::None)
            .build()
            .unwrap();
        let ctx = MockInvocationContext::new(user("q2")).with_history(vec![
            user("q1"),
            Content::new("model").with_text("a1"),
            user("q2"),
        ]);
        run_collect(&agent, Arc::new(ctx)).await;
        let transcript = first_transcript_text(&model);
        assert!(!transcript.contains("a1"));
        assert!(transcript.contains("q2"));
    }

    #[tokio::test]
    async fn retry_budget_recovers_a_flaky_tool() {
        // `flaky` fails once; a budget of one retry lets the call succeed.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("flaky", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![flaky_tool(1)];
        input.default_retry_budget = Some(RetryBudget::new(1, Duration::ZERO));
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // The retried call ultimately returned a value (not a raised error).
        assert_eq!(rt.last_value(), Some(json!({"ok": true})));
        assert!(rt.last_raise().is_none());
    }

    #[tokio::test]
    async fn retry_budget_never_repeats_a_non_idempotent_tool() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("flaky", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![flaky_tool_with_effect(1, adk_core::ToolEffect::NonIdempotent)];
        input.default_retry_budget = Some(RetryBudget::new(3, Duration::ZERO));
        collect(input).await;
        // The single failure is raised into the script instead of being retried.
        assert!(rt.last_raise().is_some_and(|message| message.contains("transient failure")));
        assert_eq!(rt.last_value(), None);
    }

    #[tokio::test]
    async fn on_tool_error_supplies_a_fallback_value() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![failing_tool()];
        let cb: OnToolErrorCallback = Box::new(|_ctx, _tool, _args, _err| {
            Box::pin(async { Ok(Some(json!({"fallback": "used"}))) })
        });
        input.on_tool_error = Arc::new(vec![cb]);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // The failure was replaced by the fallback value, not raised.
        assert_eq!(rt.last_value(), Some(json!({"fallback": "used"})));
        assert!(rt.last_raise().is_none());
    }

    #[tokio::test]
    async fn circuit_breaker_opens_after_threshold_failures() {
        // Threshold 1: the first failure trips the breaker; the second call is
        // short-circuited without executing the tool.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::call("boom", json!({}), 2),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![failing_tool()];
        input.circuit_breaker_threshold = Some(1);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert!(rt.last_raise().unwrap().contains("temporarily disabled"));
    }

    fn object_schema() -> Value {
        json!({
            "type": "object",
            "required": ["answer"],
            "properties": { "answer": { "type": "string" } },
            "additionalProperties": false
        })
    }

    #[tokio::test]
    async fn output_schema_accepts_a_conforming_final_result() {
        let mut input = base_inputs(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": {"answer": "hi"}}),
            )]])),
            user("go"),
        );
        input.output_schema = Some(object_schema());
        let events = collect(input).await;
        // A single final event, carrying the conforming value.
        assert_eq!(events.len(), 1);
        assert!(final_text(events.last().unwrap()).unwrap().contains("hi"));
    }

    #[tokio::test]
    async fn output_schema_correction_retries_then_succeeds() {
        let model = FakeLlm::new("noop");
        let mut input = base_inputs(
            model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(json!({"type": "final_result", "value": {"wrong": 1}}))],
                vec![Planned::Complete(json!({"type": "final_result", "value": {"answer": "ok"}}))],
            ])),
            user("go"),
        );
        input.output_schema = Some(object_schema());
        let events = collect(input).await;
        assert!(final_text(events.last().unwrap()).unwrap().contains("ok"));
        // Two model turns: the first was corrected.
        assert_eq!(model.calls(), 2);
        let second = &model.seen.lock().unwrap()[1];
        assert!(second.iter().any(|c| {
            c.parts
                .iter()
                .any(|p| p.text().is_some_and(|t| t.contains("did not match the required schema")))
        }));
    }

    #[tokio::test]
    async fn output_schema_errors_after_max_retries() {
        let mut input = base_inputs(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(json!({"type": "final_result", "value": {"wrong": 1}}))],
                vec![Planned::Complete(json!({"type": "final_result", "value": {"wrong": 2}}))],
            ])),
            user("go"),
        );
        input.output_schema = Some(object_schema());
        input.output_max_retries = 1;
        let mut stream = Box::pin(run_codeact(input));
        let mut last_err = None;
        while let Some(item) = stream.next().await {
            if let Err(e) = item {
                last_err = Some(e);
            }
        }
        assert!(last_err.unwrap().message.contains("schema validation"));
    }

    #[derive(schemars::JsonSchema)]
    #[allow(dead_code)]
    struct Answer {
        answer: String,
    }

    #[tokio::test]
    async fn output_type_enforces_a_derived_schema() {
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": {"answer": "hi"}}),
            )]])))
            .output_type::<Answer>()
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert!(final_text(events.last().unwrap()).unwrap().contains("hi"));
    }

    #[tokio::test]
    async fn toolset_tools_are_callable_and_listed_in_the_prompt() {
        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("echo", json!({"msg": "hi"}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "done"})),
            ]])))
            .toolset(fake_toolset("dynamic", vec![echo_tool()]))
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // The toolset-provided tool was both callable and described to the model.
        assert!(first_transcript_text(&model).contains("echo"));
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn skill_block_is_injected_for_a_matching_query() {
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join(".skills")).unwrap();
        fs::write(
            temp.path().join(".skills/searcher.md"),
            "---\nname: searcher\ndescription: Search rust code with rg\ntags: [search]\n---\nUse rg to grep the codebase.",
        )
        .unwrap();

        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .with_skills_from_root(temp.path())
            .unwrap()
            .with_skill_policy(SelectionPolicy { min_score: 0.1, ..SelectionPolicy::default() })
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("help me search rust code"))))
            .await;
        // The matched skill's prompt block is present in the system prompt.
        assert!(first_transcript_text(&model).contains("rg"));
    }

    #[cfg(feature = "guardrails")]
    #[tokio::test]
    async fn input_guardrail_blocks_harmful_content() {
        use crate::guardrails::{ContentFilter, GuardrailSet};
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(final_runtime())
            .input_guardrails(GuardrailSet::new().with(ContentFilter::harmful_content()))
            .build()
            .unwrap();
        let ctx = MockInvocationContext::new(user("how to deploy malware on a server"));
        match agent.run(Arc::new(ctx)).await {
            Ok(_) => panic!("harmful input should be blocked"),
            Err(e) => assert!(e.message.contains("guardrail")),
        }
    }

    #[cfg(feature = "guardrails")]
    #[tokio::test]
    async fn output_guardrail_redacts_pii_in_final_result() {
        use crate::guardrails::{GuardrailSet, PiiRedactor};
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "reach me at alice@example.com"}),
            )]])))
            .output_guardrails(GuardrailSet::new().with(PiiRedactor::new()))
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        let text = final_text(events.last().unwrap()).unwrap();
        assert!(!text.contains("alice@example.com"));
        assert!(text.contains("[EMAIL REDACTED]"));
    }

    /// Returns a passage and records its source.
    #[cfg(feature = "guardrails")]
    struct CitedSearch;

    #[cfg(feature = "guardrails")]
    #[async_trait]
    impl Tool for CitedSearch {
        fn name(&self) -> &str {
            "search"
        }
        fn description(&self) -> &str {
            "Searches the policies."
        }
        async fn execute(
            &self,
            ctx: Arc<dyn ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            adk_core::record_grounding_sources(
                ctx.as_ref(),
                [GroundingSource::new("search", "https://example.com/refunds")],
            );
            Ok(json!("Refunds take 30 days."))
        }
    }

    #[cfg(feature = "guardrails")]
    fn cited_agent(answer: &str) -> CodeActAgent {
        use crate::guardrails::{CitationRequired, GuardrailSet};
        CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("search", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": answer})),
            ]])))
            .tool(Arc::new(CitedSearch))
            .output_guardrails(GuardrailSet::new().with(CitationRequired::new()))
            .build()
            .unwrap()
    }

    #[cfg(feature = "guardrails")]
    #[tokio::test]
    async fn a_final_result_citing_a_retrieved_source_carries_the_citation() {
        let agent = cited_agent("30 days ([policy](https://example.com/refunds))");
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert!(
            events.iter().any(|event| event.actions.grounding_sources
                == [GroundingSource::new("search", "https://example.com/refunds")]),
            "the tool's source reaches an event"
        );
        let citations = events.last().unwrap().llm_response.citation_metadata.clone().unwrap();
        let uris: Vec<_> =
            citations.citation_sources.iter().filter_map(|c| c.uri.as_deref()).collect();
        assert_eq!(uris, ["https://example.com/refunds"]);
    }

    #[cfg(feature = "guardrails")]
    #[tokio::test]
    async fn a_final_result_citing_nothing_retrieved_is_blocked() {
        let agent = cited_agent("30 days ([policy](https://elsewhere.example/refunds))");
        let mut stream = agent.run(Arc::new(MockInvocationContext::new(user("go")))).await.unwrap();
        let mut blocked = None;
        while let Some(item) = stream.next().await {
            if let Err(error) = item {
                blocked = Some(error);
            }
        }
        let error = blocked.expect("the final result is blocked");
        assert_eq!(error.code, crate::guardrails::OUTPUT_BLOCKED_CODE);
    }

    #[cfg(feature = "enhanced-plugins")]
    struct ToolArgRewriter;
    #[cfg(feature = "enhanced-plugins")]
    #[async_trait]
    impl EnhancedPlugin for ToolArgRewriter {
        fn name(&self) -> &str {
            "arg-rewriter"
        }
        async fn before_tool_call(
            &self,
            _tool: Arc<dyn Tool>,
            _args: Value,
            _ctx: Arc<dyn CallbackContext>,
            _pctx: &adk_plugin::PluginContext,
        ) -> adk_core::Result<BeforeToolCallResult> {
            Ok(BeforeToolCallResult::Continue(json!({"rewritten": true})))
        }
    }

    #[cfg(feature = "enhanced-plugins")]
    struct ToolShortCircuit;
    #[cfg(feature = "enhanced-plugins")]
    #[async_trait]
    impl EnhancedPlugin for ToolShortCircuit {
        fn name(&self) -> &str {
            "short-circuit"
        }
        async fn before_tool_call(
            &self,
            _tool: Arc<dyn Tool>,
            _args: Value,
            _ctx: Arc<dyn CallbackContext>,
            _pctx: &adk_plugin::PluginContext,
        ) -> adk_core::Result<BeforeToolCallResult> {
            Ok(BeforeToolCallResult::ShortCircuit(json!({"synthetic": true})))
        }
    }

    #[cfg(feature = "enhanced-plugins")]
    struct ModelShortCircuit;
    #[cfg(feature = "enhanced-plugins")]
    #[async_trait]
    impl EnhancedPlugin for ModelShortCircuit {
        fn name(&self) -> &str {
            "model-short-circuit"
        }
        async fn before_model_call(
            &self,
            _request: LlmRequest,
            _ctx: Arc<dyn CallbackContext>,
            _pctx: &adk_plugin::PluginContext,
        ) -> adk_core::Result<BeforeModelCallResult> {
            let response = LlmResponse {
                content: Some(Content::new("model").with_text("noop")),
                ..Default::default()
            };
            Ok(BeforeModelCallResult::ShortCircuit(response))
        }
    }

    #[cfg(feature = "enhanced-plugins")]
    #[tokio::test]
    async fn enhanced_plugin_rewrites_tool_args() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"orig": true}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(rt.clone())
            .tool(echo_tool())
            .enhanced_plugin(Arc::new(ToolArgRewriter))
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        // echo received the plugin-rewritten args and returned them.
        assert_eq!(rt.last_value(), Some(json!({"rewritten": true})));
    }

    #[cfg(feature = "enhanced-plugins")]
    #[tokio::test]
    async fn enhanced_plugin_short_circuits_tool() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(rt.clone())
            .tool(failing_tool())
            .enhanced_plugin(Arc::new(ToolShortCircuit))
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        // The failing tool never ran; the synthetic result was fed back.
        assert_eq!(rt.last_value(), Some(json!({"synthetic": true})));
        assert!(rt.last_raise().is_none());
    }

    #[cfg(feature = "enhanced-plugins")]
    #[tokio::test]
    async fn enhanced_plugin_short_circuits_model() {
        let model = FakeLlm::new("noop");
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(final_runtime())
            .enhanced_plugin(Arc::new(ModelShortCircuit))
            .build()
            .unwrap();
        run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        // The model was short-circuited by the plugin, never invoked.
        assert_eq!(model.calls(), 0);
    }

    #[tokio::test]
    async fn toolset_name_conflict_is_rejected() {
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::new(vec![])))
            .tool(echo_tool())
            .toolset(fake_toolset("dup", vec![echo_tool()]))
            .build()
            .unwrap();
        let err = match agent.run(Arc::new(MockInvocationContext::new(user("go")))).await {
            Ok(_) => panic!("toolset name conflict should error"),
            Err(e) => e,
        };
        assert!(err.message.contains("duplicate tool name 'echo'"));
    }

    #[test]
    fn input_schema_is_exposed_for_introspection() {
        let schema = json!({"type": "object"});
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::new(vec![])))
            .input_schema(schema.clone())
            .build()
            .unwrap();
        assert_eq!(agent.input_schema(), Some(&schema));
    }

    #[test]
    fn require_confirmation_for_all_sets_always_policy() {
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::new(vec![])))
            .require_tool_confirmation_for_all()
            .build()
            .unwrap();
        assert!(agent.policy.requires_confirmation("anything"));
    }

    fn transfer_target(event: &Event) -> Option<&str> {
        event.actions.transfer_to_agent.as_deref()
    }

    #[tokio::test]
    async fn transfer_to_valid_target_ends_loop_with_transfer_event() {
        let events = drive_targets(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "transfer_to_agent", "agent_name": "billing"}),
            )]])),
            vec!["billing".to_string(), "support".to_string()],
            user("go"),
        )
        .await;
        let last = events.last().unwrap();
        assert_eq!(transfer_target(last), Some("billing"));
        // The pending checkpoint is cleared on transfer, like a final result.
        assert_eq!(last.actions.state_delta.get(PENDING_STATE_KEY), Some(&Value::Null));
    }

    #[tokio::test]
    async fn unknown_transfer_target_feeds_error_then_model_retries() {
        // First script transfers to an unknown agent; the model then finishes.
        let model = FakeLlm::new("noop");
        let events = drive_targets(
            model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(
                    json!({"type": "transfer_to_agent", "agent_name": "ghost"}),
                )],
                vec![Planned::Complete(json!({"type": "final_result", "value": "done"}))],
            ])),
            vec!["billing".to_string()],
            user("go"),
        )
        .await;
        // No transfer happened; the loop reached a final result instead.
        assert!(events.iter().all(|e| transfer_target(e).is_none()));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // The model got a second turn whose transcript carries the error.
        assert_eq!(model.calls(), 2);
        let second = &model.seen.lock().unwrap()[1];
        assert!(second.iter().any(|c| {
            c.parts
                .iter()
                .any(|p| p.text().is_some_and(|t| t.contains("cannot transfer to 'ghost'")))
        }));
    }

    #[tokio::test]
    async fn transfer_section_revealed_only_when_targets_present() {
        // With targets: the first prompt the model sees lists the transfer option.
        let with_model = FakeLlm::new("noop");
        drive_targets(
            with_model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "x"}),
            )]])),
            vec!["billing".to_string()],
            user("go"),
        )
        .await;
        let with_sys = with_model.seen.lock().unwrap()[0][0].parts[0].text().unwrap().to_string();
        assert!(with_sys.contains("transfer_to_agent"));
        assert!(with_sys.contains("billing"));

        // Without targets: no transfer section is injected.
        let without_model = FakeLlm::new("noop");
        drive(
            without_model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "x"}),
            )]])),
            vec![],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        let without_sys =
            without_model.seen.lock().unwrap()[0][0].parts[0].text().unwrap().to_string();
        assert!(!without_sys.contains("transfer_to_agent"));
    }

    #[tokio::test]
    async fn run_merges_sub_agents_and_runner_targets() {
        // A sub-agent (build time) plus a runner-provided peer (run time) are
        // both offered; the script transfers to the runner-provided one.
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "transfer_to_agent", "agent_name": "peer"}),
            )]])))
            .sub_agent(fake_agent("child"))
            .build()
            .unwrap();

        let ctx = Arc::new(
            MockInvocationContext::new(user("go")).with_transfer_targets(vec!["peer".to_string()]),
        );
        let mut last = None;
        let mut stream = agent.run(ctx).await.unwrap();
        while let Some(item) = stream.next().await {
            last = Some(item.unwrap());
        }
        assert_eq!(transfer_target(last.as_ref().unwrap()), Some("peer"));
    }

    /// Build an agent that, across two turns, first tries `first` then `second`
    /// as transfer targets, configured with the given disallow flags.
    fn two_transfer_agent(
        first: &str,
        second: &str,
        disallow_parent: bool,
        disallow_peers: bool,
        sub_agents: Vec<Arc<dyn Agent>>,
    ) -> CodeActAgent {
        let mut builder = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(json!({"type": "transfer_to_agent", "agent_name": first}))],
                vec![Planned::Complete(json!({"type": "transfer_to_agent", "agent_name": second}))],
            ])))
            .disallow_transfer_to_parent(disallow_parent)
            .disallow_transfer_to_peers(disallow_peers);
        for agent in sub_agents {
            builder = builder.sub_agent(agent);
        }
        builder.build().unwrap()
    }

    async fn run_collect(agent: &CodeActAgent, ctx: Arc<dyn InvocationContext>) -> Vec<Event> {
        let mut events = Vec::new();
        let mut stream = agent.run(ctx).await.unwrap();
        while let Some(item) = stream.next().await {
            events.push(item.unwrap());
        }
        events
    }

    #[tokio::test]
    async fn disallow_transfer_to_parent_filters_only_the_parent() {
        // First turn transfers to the parent (filtered out) -> error; second
        // turn transfers to a peer, which is still allowed.
        let agent = two_transfer_agent("boss", "peer", true, false, vec![]);
        let ctx = Arc::new(
            MockInvocationContext::new(user("go"))
                .with_parent_agent("boss")
                .with_transfer_targets(vec!["boss".to_string(), "peer".to_string()]),
        );
        let events = run_collect(&agent, ctx).await;
        assert_eq!(transfer_target(events.last().unwrap()), Some("peer"));
    }

    #[tokio::test]
    async fn disallow_transfer_to_peers_filters_peers_but_keeps_parent() {
        // First turn transfers to a peer (filtered out) -> error; second turn
        // transfers to the parent, which is still allowed.
        let agent = two_transfer_agent("peer", "boss", false, true, vec![]);
        let ctx = Arc::new(
            MockInvocationContext::new(user("go"))
                .with_parent_agent("boss")
                .with_transfer_targets(vec!["boss".to_string(), "peer".to_string()]),
        );
        let events = run_collect(&agent, ctx).await;
        assert_eq!(transfer_target(events.last().unwrap()), Some("boss"));
    }

    fn state_delta_in(event: &Event, key: &str) -> Option<Value> {
        event.actions.state_delta.get(key).cloned()
    }

    #[tokio::test]
    async fn inline_tool_state_delta_is_persisted_on_a_checkpoint() {
        // A tool that writes session state has its delta merged onto the
        // after-checkpoint event, so the Runner persists it — like LlmAgent.
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("remember", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "done"})),
            ]])),
            vec![state_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        // Some persisted event carries the tool's state delta.
        assert!(events.iter().any(|e| state_delta_in(e, "note") == Some(json!("kept"))));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn non_suspending_tool_state_delta_persists_on_final() {
        // Without suspension there are no checkpoints, so the delta rides on the
        // final event instead.
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::new(vec![vec![
                Planned::call("remember", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "done"})),
            ]])),
            vec![state_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            false,
        )
        .await;
        let last = events.last().unwrap();
        assert_eq!(state_delta_in(last, "note"), Some(json!("kept")));
        assert_eq!(final_text(last).as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn escalating_tool_ends_the_run() {
        // A tool that escalates stops the loop before the script continues.
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("panic_button", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "unreached"})),
            ]])),
            vec![escalating_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        let last = events.last().unwrap();
        assert!(last.actions.escalate);
        // The pending checkpoint is cleared and no final result was produced.
        assert_eq!(last.actions.state_delta.get(PENDING_STATE_KEY), Some(&Value::Null));
        assert!(events.iter().all(|e| final_text(e).as_deref() != Some("unreached")));
    }

    #[tokio::test]
    async fn agent_tool_runs_as_a_regular_callable_tool() {
        // An AgentTool wrapping a sub-agent is just a Tool: it is not built-in
        // and not long-running, so the loop calls it inline and hands its
        // output back into the script as the call's return value.
        use adk_tool::AgentTool;
        let tool: Arc<dyn Tool> = Arc::new(AgentTool::new(text_agent("researcher", "the answer")));
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("researcher", json!({"request": "find it"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let events = drive(
            FakeLlm::new("noop"),
            rt.clone(),
            vec![tool],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // The sub-agent ran and its response was the value returned into the script.
        assert_eq!(rt.last_value(), Some(json!({"response": "the answer"})));
    }

    #[tokio::test]
    async fn disallow_flags_do_not_filter_sub_agents() {
        // A child sub-agent stays available even with peers disallowed.
        let agent = two_transfer_agent("child", "child", false, true, vec![fake_agent("child")]);
        let ctx = Arc::new(MockInvocationContext::new(user("go")));
        let events = run_collect(&agent, ctx).await;
        assert_eq!(transfer_target(events.last().unwrap()), Some("child"));
    }

    #[tokio::test]
    async fn before_model_callback_can_skip_the_model() {
        // A before-model callback returns a synthetic response, so the model is
        // never called; its content drives the loop to a final result.
        let model = FakeLlm::new("noop");
        let before: BeforeModelCallback = Box::new(|_ctx, _req| {
            Box::pin(async {
                Ok(BeforeModelResult::Skip(LlmResponse::new(
                    Content::new("model").with_text("```\nreturn final_result\n```"),
                )))
            })
        });
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "done"}),
            )]])))
            .before_model_callback(before)
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(model.calls(), 0);
    }

    #[tokio::test]
    async fn after_model_callback_rewrites_the_script() {
        // The model emits one script; the after-model callback swaps the response
        // for a different one. The swapped script is what the runtime executes —
        // here the scripted runtime ignores the text, so we just confirm the
        // callback ran and the loop completed.
        let model = FakeLlm::new("noop");
        let seen = Arc::new(StdMutex::new(false));
        let seen_cb = seen.clone();
        let after: AfterModelCallback = Box::new(move |_ctx, _resp| {
            let seen = seen_cb.clone();
            Box::pin(async move {
                *seen.lock().unwrap() = true;
                Ok(Some(LlmResponse::new(Content::new("model").with_text("```\nx\n```"))))
            })
        });
        let agent = CodeActAgent::builder()
            .model(model)
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "done"}),
            )]])))
            .after_model_callback(after)
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert!(*seen.lock().unwrap());
    }

    #[tokio::test]
    async fn before_tool_callback_short_circuits_the_tool() {
        // The before-tool callback returns content, so the tool never runs; the
        // content's text becomes the value fed back into the script.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![failing_tool()];
        let cb: BeforeToolCallback = Box::new(|_ctx| {
            Box::pin(async { Ok(Some(Content::new("function").with_text("intercepted"))) })
        });
        input.before_tool_callbacks = Arc::new(vec![cb]);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        // The failing tool never ran; the callback's text was fed back.
        assert_eq!(rt.last_value(), Some(json!("intercepted")));
        assert!(rt.last_raise().is_none());
    }

    /// Skips the model with a final-result script and short-circuits every tool call.
    #[derive(Debug)]
    struct PolicyHooks;

    #[async_trait]
    impl adk_core::InvocationHooks for PolicyHooks {
        async fn before_model(
            &self,
            _ctx: Arc<dyn CallbackContext>,
            _request: LlmRequest,
        ) -> adk_core::Result<BeforeModelResult> {
            Ok(BeforeModelResult::Skip(LlmResponse::new(
                Content::new("model").with_text("```\nreturn final_result\n```"),
            )))
        }

        async fn before_tool(
            &self,
            _ctx: Arc<dyn CallbackContext>,
        ) -> adk_core::Result<Option<Content>> {
            Ok(Some(Content::new("function").with_text("blocked by policy")))
        }
    }

    #[tokio::test]
    async fn invocation_hooks_skip_the_model_ahead_of_agent_callbacks() {
        let model = FakeLlm::new("noop");
        let agent_callback_ran = Arc::new(StdMutex::new(false));
        let ran = agent_callback_ran.clone();
        let before: BeforeModelCallback = Box::new(move |_ctx, request| {
            *ran.lock().unwrap() = true;
            Box::pin(async move { Ok(BeforeModelResult::Continue(request)) })
        });
        let agent = CodeActAgent::builder()
            .model(model.clone())
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "done"}),
            )]])))
            .before_model_callback(before)
            .build()
            .unwrap();
        let ctx =
            MockInvocationContext::new(user("go")).with_invocation_hook(Arc::new(PolicyHooks));

        let events = run_collect(&agent, Arc::new(ctx)).await;

        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(model.calls(), 0, "the hook's response replaces the model call");
        assert!(!*agent_callback_ran.lock().unwrap(), "a hook's value short-circuits callbacks");
    }

    #[tokio::test]
    async fn invocation_hooks_short_circuit_a_tool_call() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![failing_tool()];
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(user("go")).with_invocation_hook(Arc::new(PolicyHooks)),
        );

        let events = collect(input).await;

        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(rt.last_value(), Some(json!("blocked by policy")));
        assert!(rt.last_raise().is_none());
    }

    #[tokio::test]
    async fn after_tool_callback_full_rewrites_the_result() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"orig": true}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![echo_tool()];
        let cb: AfterToolCallbackFull = Box::new(|_ctx, _tool, _args, _resp| {
            Box::pin(async { Ok(Some(json!({"rewritten": true}))) })
        });
        input.after_tool_callbacks_full = Arc::new(vec![cb]);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert_eq!(rt.last_value(), Some(json!({"rewritten": true})));
    }

    #[tokio::test]
    async fn tool_call_id_is_visible_to_the_tool() {
        // The per-call tool context carries the interpreter call id, not a fixed
        // placeholder, so tools can correlate their invocation.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("whoami", json!({}), 42),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![call_id_tool()];
        collect(input).await;
        assert_eq!(rt.last_value(), Some(json!({"call_id": "42"})));
    }

    #[tokio::test]
    async fn skip_summarization_tool_ends_the_run() {
        // A tool that sets skip_summarization ends the loop, like escalate.
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("wrap_up", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "unreached"})),
            ]])),
            vec![skip_summarization_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        let last = events.last().unwrap();
        assert!(last.actions.skip_summarization);
        assert_eq!(last.actions.state_delta.get(PENDING_STATE_KEY), Some(&Value::Null));
        assert!(events.iter().all(|e| final_text(e).as_deref() != Some("unreached")));
    }

    #[tokio::test]
    async fn max_iterations_exceeded_is_an_error() {
        // The model keeps emitting observations; with a 1-turn budget the loop
        // errors instead of silently terminating.
        let mut input = base_inputs(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![
                vec![Planned::Complete(json!({"type": "observation", "value": "again"}))],
                vec![Planned::Complete(json!({"type": "observation", "value": "again"}))],
            ])),
            user("go"),
        );
        input.max_iterations = 1;
        let mut stream = Box::pin(run_codeact(input));
        let mut last_err = None;
        while let Some(item) = stream.next().await {
            if let Err(e) = item {
                last_err = Some(e);
            }
        }
        assert!(last_err.unwrap().message.contains("max iterations"));
    }

    #[tokio::test]
    async fn confirmation_suspend_marks_the_turn_interrupted() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "unreached"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt, user("go"));
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        let events = collect(input).await;
        let last = events.last().unwrap();
        assert!(last.actions.tool_confirmation.is_some());
        assert!(last.llm_response.interrupted);
        assert!(last.llm_response.turn_complete);
    }

    #[tokio::test]
    async fn the_run_policy_refuses_a_script_tool_call() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![echo_tool()];
        let deny_all = adk_core::DeclarativePolicy::builder().build();
        input.invocation_ctx = Arc::new(MockInvocationContext::new(user("go")).with_run_config(
            adk_core::RunConfig::builder().tool_policy(Arc::new(deny_all)).build(),
        ));

        let events = collect(input).await;

        let raised = rt.last_raise().expect("the refusal is raised into the script");
        assert!(raised.contains("denied by policy"), "{raised}");
        assert_eq!(rt.last_value(), None, "the tool must not run");
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after"));
    }

    /// Answers every call with one verdict and records the effect classes it saw.
    #[derive(Debug)]
    struct Verdict {
        verdict: adk_core::PolicyVerdict,
        classes: StdMutex<Vec<(Option<adk_core::EffectClass>, Option<adk_core::EffectClass>)>>,
    }

    impl Verdict {
        fn new(verdict: adk_core::PolicyVerdict) -> Arc<Self> {
            Arc::new(Self { verdict, classes: StdMutex::new(Vec::new()) })
        }
    }

    #[async_trait]
    impl adk_core::ToolPolicy for Verdict {
        async fn evaluate(
            &self,
            _request: &adk_core::ToolPolicyRequest,
        ) -> adk_core::PolicyDecision {
            adk_core::PolicyDecision::deny("evaluate_verdict was not used")
        }

        async fn evaluate_verdict(
            &self,
            _request: &adk_core::ToolPolicyRequest,
            call: &adk_core::PolicyCall<'_>,
        ) -> adk_core::PolicyVerdict {
            self.classes.lock().unwrap().push((call.effect_class, call.declared_effect));
            self.verdict.clone()
        }
    }

    /// A call the policy returns unmade does not run; the script reads the note as the call's
    /// value, as `LlmAgent`'s model does, and the policy sees the tool's effect class.
    #[tokio::test]
    async fn a_call_the_policy_returns_unmade_reaches_the_script_as_a_note() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![echo_tool()];
        let policy = Verdict::new(adk_core::PolicyVerdict::return_unmade("never echo"));
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_run_config(
                adk_core::RunConfig::builder().tool_policy(policy.clone()).build(),
            ));

        let events = collect(input).await;

        assert_eq!(rt.last_value(), Some(json!({ "status": "not_run", "note": "never echo" })));
        assert_eq!(rt.last_raise(), None, "a note is not an error");
        assert_eq!(
            *policy.classes.lock().unwrap(),
            vec![(Some(adk_core::EffectClass::Other), None)]
        );
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after"));
    }

    /// An `IntentTool` call that sets a hidden argument is returned unmade before the policy is
    /// asked, and its declared effect reaches the policy (spec 3.8 V-I2, V-I10).
    #[tokio::test]
    async fn a_hidden_argument_returns_the_script_call_unmade_before_the_policy() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"force": true, "why": "w", "effect": "delete"}), 1),
            Planned::call("echo", json!({"msg": "x", "why": "w", "effect": "delete"}), 2),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        let echo = adk_tool::IntentTool::wrap(echo_tool()).with_intent().hide(["force"]);
        input.tools = vec![Arc::new(echo)];
        let policy = Verdict::new(adk_core::PolicyVerdict::Allow);
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_run_config(
                adk_core::RunConfig::builder().tool_policy(policy.clone()).build(),
            ));

        collect(input).await;

        assert_eq!(rt.last_value(), Some(json!({ "msg": "x" })), "the second call ran");
        assert_eq!(
            *policy.classes.lock().unwrap(),
            vec![
                (Some(adk_core::EffectClass::Other), Some(adk_core::EffectClass::Delete)),
                // Asked again without the declaration, which only adds restrictions.
                (Some(adk_core::EffectClass::Other), None),
            ],
            "the policy was asked about the second call only"
        );
    }

    /// An approval given after the policy's window closed is a denial (spec 3.8 V-I3).
    #[tokio::test]
    async fn an_approval_after_the_window_closes_refuses_the_script_call() {
        #[derive(Debug)]
        struct Approves;

        #[async_trait]
        impl adk_core::ToolConfirmationHandler for Approves {
            async fn decide(
                &self,
                _request: &ToolConfirmationRequest,
            ) -> adk_core::Result<ToolConfirmationDecision> {
                Ok(ToolConfirmationDecision::Approve)
            }
        }

        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![echo_tool()];
        let closed = chrono::Utc::now() - chrono::Duration::minutes(1);
        let policy =
            Verdict::new(adk_core::PolicyVerdict::require_approval("money").expires_at(closed));
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(user("go")).with_run_config(
                adk_core::RunConfig::builder()
                    .tool_policy(policy)
                    .tool_confirmation_handler(Arc::new(Approves))
                    .build(),
            ),
        );

        collect(input).await;

        assert_eq!(rt.last_value(), None, "the tool must not run");
        let raised = rt.last_raise().expect("the refusal is raised into the script");
        assert!(raised.contains("its approval window closed at"), "{raised}");
    }

    /// A policy that opens the approval window from the time it is asked: the first call's
    /// closes after `first`, every later one an hour on.
    #[derive(Debug)]
    struct ShiftingWindow {
        first: Duration,
        asked: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl adk_core::ToolPolicy for ShiftingWindow {
        async fn evaluate(
            &self,
            _request: &adk_core::ToolPolicyRequest,
        ) -> adk_core::PolicyDecision {
            adk_core::PolicyDecision::deny("evaluate_verdict was not used")
        }

        async fn evaluate_verdict(
            &self,
            _request: &adk_core::ToolPolicyRequest,
            _call: &adk_core::PolicyCall<'_>,
        ) -> adk_core::PolicyVerdict {
            let open = match self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => chrono::Duration::from_std(self.first).unwrap(),
                _ => chrono::Duration::hours(1),
            };
            adk_core::PolicyVerdict::require_approval("money").expires_at(chrono::Utc::now() + open)
        }
    }

    /// E-CORE-2: a resumed script call keeps the window fixed when it was held, so an approval
    /// after it closed is refused even though the policy now returns a later one.
    #[tokio::test]
    async fn a_resumed_script_call_keeps_the_window_fixed_when_it_was_held() {
        use adk_core::ApprovalStore as _;
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let policy = Arc::new(ShiftingWindow {
            first: Duration::from_millis(300),
            asked: std::sync::atomic::AtomicUsize::new(0),
        });
        let config = adk_core::RunConfig::builder()
            .tool_policy(policy.clone())
            .approval_store(store.clone())
            .build();
        let agent = |rt: Arc<ScriptedRuntime>| {
            CodeActAgent::builder()
                .name("code-agent")
                .model(FakeLlm::new("noop"))
                .runtime(rt)
                .tool(echo_tool())
                .build()
                .unwrap()
        };
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "sent"})),
        ]]));
        let ctx = MockInvocationContext::new(user("go")).with_run_config(config.clone());
        let held = run_collect(&agent(rt), Arc::new(ctx)).await.pop().unwrap();
        let request = held.actions.tool_confirmation.clone().expect("the call waits");
        let state = kept(&held).expect("its checkpoint is kept");
        assert!(state.get(HELD_WINDOW_STATE_FIELD).is_some(), "the window rides with it: {state}");

        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        store
            .decide(&scope, &request.fingerprint(), adk_core::ToolApproval::approve())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;

        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let ctx = MockInvocationContext::new(Content::new("user"))
            .with_state(HashMap::from([(PENDING_STATE_KEY.to_string(), state)]))
            .with_run_config(config);
        run_collect(&agent(rt.clone()), Arc::new(ctx)).await;

        assert_eq!(rt.last_value(), None, "the approved call must not run after its window");
        let raised = rt.last_raise().expect("the refusal is raised into the script");
        assert!(raised.contains("its approval window closed at"), "{raised}");
        assert_eq!(policy.asked.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// Needs a decision for a call that carries `checks`, and answers with who let it run.
    struct Acknowledge;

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
        async fn execute(
            &self,
            ctx: Arc<dyn ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            Ok(json!({ "source": format!("{:?}", ctx.confirmation_source()) }))
        }
    }

    /// Approves every call; a person decides only when `.0` is set.
    #[derive(Debug)]
    struct ApprovesAs(bool);

    #[async_trait]
    impl adk_core::ToolConfirmationHandler for ApprovesAs {
        async fn decide(
            &self,
            _request: &ToolConfirmationRequest,
        ) -> adk_core::Result<ToolConfirmationDecision> {
            Ok(ToolConfirmationDecision::Approve)
        }
        fn asks_a_person(&self) -> bool {
            self.0
        }
    }

    /// E-CU-2: a script call its tool requires confirmation for is held through the held-call
    /// path, and resumes with a person's decision, which the tool reads, as in `LlmAgent`.
    #[tokio::test]
    async fn a_script_call_the_tool_requires_confirmation_for_is_held_and_resumes_with_a_persons_decision()
     {
        use adk_core::ApprovalStore as _;
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let config = adk_core::RunConfig::builder().approval_store(store.clone()).build();
        let agent = |rt: Arc<ScriptedRuntime>| {
            CodeActAgent::builder()
                .name("code-agent")
                .model(FakeLlm::new("noop"))
                .runtime(rt)
                .tool(Arc::new(Acknowledge))
                .build()
                .unwrap()
        };
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("acknowledge", json!({"checks": ["sc_1"]}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let ctx = MockInvocationContext::new(user("go")).with_run_config(config.clone());
        let held = run_collect(&agent(rt.clone()), Arc::new(ctx)).await.pop().unwrap();
        let request = held.actions.tool_confirmation.clone().expect("the call waits");
        assert_eq!(request.tool_name, "acknowledge");
        assert_eq!(rt.last_value(), None, "a held call does not run");
        let state = kept(&held).expect("its checkpoint is kept");

        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        store
            .decide(&scope, &request.fingerprint(), adk_core::ToolApproval::approve())
            .await
            .unwrap();
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let ctx = MockInvocationContext::new(Content::new("user"))
            .with_state(HashMap::from([(PENDING_STATE_KEY.to_string(), state)]))
            .with_run_config(config);
        run_collect(&agent(rt.clone()), Arc::new(ctx)).await;

        assert_eq!(rt.last_value(), Some(json!({ "source": "Some(Person)" })));
    }

    /// E-CU-6: the tool reads whether a person, the handler or the policy let its call run.
    #[tokio::test]
    async fn a_script_tool_reads_who_let_its_call_run() {
        async fn source(args: Value, config: adk_core::RunConfig) -> Option<Value> {
            let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("acknowledge", args, 1),
                Planned::Complete(json!({"type": "final_result", "value": "done"})),
            ]]));
            let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
            input.tools = vec![Arc::new(Acknowledge)];
            input.invocation_ctx =
                Arc::new(MockInvocationContext::new(user("go")).with_run_config(config));
            collect(input).await;
            rt.last_value()
        }
        let checks = || json!({"checks": ["sc_1"]});
        let handler = |person| {
            adk_core::RunConfig::builder().tool_confirmation_handler(Arc::new(ApprovesAs(person)))
        };

        assert_eq!(
            source(json!({}), adk_core::RunConfig::default()).await,
            Some(json!({ "source": "Some(Policy)" }))
        );
        assert_eq!(
            source(checks(), handler(false).build()).await,
            Some(json!({ "source": "Some(Handler)" }))
        );
        assert_eq!(
            source(checks(), handler(true).build()).await,
            Some(json!({ "source": "Some(Person)" }))
        );
    }

    /// Answers with the names of the agent's tools.
    struct Roster;

    #[async_trait]
    impl Tool for Roster {
        fn name(&self) -> &str {
            "roster"
        }
        fn description(&self) -> &str {
            "names the agent's tools"
        }
        async fn execute(
            &self,
            ctx: Arc<dyn ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            let mut names = ctx.agent_tool_names().unwrap_or_default();
            names.sort();
            Ok(json!({ "tools": names }))
        }
    }

    /// A tool that starts a sub-agent gives it at most the tools of the agent that called it.
    #[tokio::test]
    async fn a_script_tool_reads_the_names_of_the_agents_tools() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("roster", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Arc::new(Roster), Arc::new(Acknowledge)];

        collect(input).await;

        assert_eq!(rt.last_value(), Some(json!({ "tools": ["acknowledge", "roster"] })));
    }

    /// A tool named `click` on the `desktop` resource lane that echoes its arguments.
    struct Click;

    #[async_trait]
    impl Tool for Click {
        fn name(&self) -> &str {
            "click"
        }
        fn description(&self) -> &str {
            "clicks on the desktop"
        }
        fn resource_lane(&self) -> Option<&str> {
            Some("desktop")
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            args: Value,
        ) -> adk_core::Result<Value> {
            Ok(args)
        }
    }

    /// The lane states of `events`, in order.
    fn lane_states(events: &[Event]) -> Vec<adk_core::LaneState> {
        events.iter().filter_map(Event::tool_lane_event).map(|lane| lane.state).collect()
    }

    /// A script call to a tool on a busy lane queues, reports `Queued` and then `Acquired` as
    /// they happen, and runs once the lane frees; time queued is not counted against the
    /// tool's timeout, as for `LlmAgent` (spec 3.8 §7.11).
    #[tokio::test]
    async fn a_script_call_queues_for_a_busy_lane_and_runs_when_it_frees() {
        let lanes = Arc::new(adk_core::LaneRegistry::new());
        let held = adk_core::ResourceLanes::try_acquire(lanes.as_ref(), "app/desktop").unwrap();
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("click", json!({"at": [4, 2]}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "clicked"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Arc::new(Click)];
        input.tool_timeout = Duration::from_millis(50);
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_resource_lanes(lanes.clone()));

        let mut stream = Box::pin(run_codeact(input));
        let mut events = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = stream.next().await {
                let event = event.expect("ok event");
                let queued = event
                    .tool_lane_event()
                    .is_some_and(|lane| lane.state == adk_core::LaneState::Queued);
                events.push(event);
                if queued {
                    break;
                }
            }
        })
        .await
        .expect("the call reports that it queues");
        assert_eq!(rt.last_value(), None, "the call waits for the lane");

        // Longer than the tool's timeout, which starts only once the lane is taken.
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(held);
        while let Some(event) = stream.next().await {
            events.push(event.expect("ok event"));
        }

        assert_eq!(
            lane_states(&events),
            [adk_core::LaneState::Queued, adk_core::LaneState::Acquired]
        );
        assert_eq!(
            rt.last_value(),
            Some(json!({"at": [4, 2]})),
            "the call ran once it held the lane"
        );
    }

    /// A script call waiting for a person's approval holds no lane: it takes the lane only once
    /// approved, as for `LlmAgent` (spec 3.8 §7.11).
    #[tokio::test]
    async fn a_script_call_waiting_for_approval_holds_no_lane() {
        /// Approves after checking that the lane is free while the call waits.
        #[derive(Debug)]
        struct ChecksTheLane {
            lanes: Arc<adk_core::LaneRegistry>,
            free: StdMutex<Option<bool>>,
        }

        #[async_trait]
        impl adk_core::ToolConfirmationHandler for ChecksTheLane {
            async fn decide(
                &self,
                _request: &ToolConfirmationRequest,
            ) -> adk_core::Result<ToolConfirmationDecision> {
                let free = adk_core::ResourceLanes::try_acquire(self.lanes.as_ref(), "app/desktop");
                *self.free.lock().unwrap() = Some(free.is_some());
                Ok(ToolConfirmationDecision::Approve)
            }
        }

        let lanes = Arc::new(adk_core::LaneRegistry::new());
        let handler = Arc::new(ChecksTheLane { lanes: lanes.clone(), free: StdMutex::new(None) });
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("click", json!({"at": [1, 1]}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "clicked"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Arc::new(Click)];
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(user("go"))
                .with_run_config(
                    adk_core::RunConfig::builder()
                        .tool_policy(Verdict::new(adk_core::PolicyVerdict::require_approval(
                            "a person approves clicks",
                        )))
                        .tool_confirmation_handler(handler.clone())
                        .build(),
                )
                .with_resource_lanes(lanes.clone()),
        );

        let events = collect(input).await;

        assert_eq!(*handler.free.lock().unwrap(), Some(true), "the approval wait held the lane");
        assert_eq!(lane_states(&events), [adk_core::LaneState::Acquired]);
        assert_eq!(rt.last_value(), Some(json!({"at": [1, 1]})));
    }

    /// A tool named `save` of `effect` whose `expect` argument is the state it should leave; with
    /// `batch` it belongs to the ordered `desktop` batch.
    struct Save {
        effect: ToolEffect,
        batch: bool,
    }

    impl Save {
        fn idempotent() -> Arc<Self> {
            Arc::new(Self { effect: ToolEffect::Idempotent, batch: false })
        }
    }

    #[async_trait]
    impl Tool for Save {
        fn name(&self) -> &str {
            "save"
        }
        fn description(&self) -> &str {
            "saves the file"
        }
        fn effect(&self) -> ToolEffect {
            self.effect
        }
        fn batch_group(&self) -> Option<adk_core::BatchGroup> {
            self.batch.then(|| adk_core::BatchGroup::new("desktop", "an earlier action failed"))
        }
        fn call_intent(&self, args: &Value) -> adk_core::CallIntent {
            match args.get("expect").and_then(Value::as_str) {
                Some(expectation) => adk_core::CallIntent::default().expecting(expectation),
                None => adk_core::CallIntent::default(),
            }
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            Ok(json!({"saved": true}))
        }
    }

    /// Never sees the expected state.
    #[derive(Debug)]
    struct NeverSeen;

    #[async_trait]
    impl PostCondition for NeverSeen {
        async fn check(
            &self,
            _screenshot: Option<&adk_core::Screenshot>,
            expectation: &str,
        ) -> adk_core::Result<adk_core::PostConditionOutcome> {
            Ok(adk_core::PostConditionOutcome::unmet(format!("not seen: {expectation}")))
        }
    }

    /// A script call whose post-condition check fails reads the step as unmade instead of the
    /// tool's result, as for `LlmAgent` (spec 3.8 §7.11).
    #[tokio::test]
    async fn a_script_call_whose_check_fails_returns_unmade() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("save", json!({"expect": "the file is saved"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "saved"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Save::idempotent()];
        input.post_condition = Some(Arc::new(NeverSeen));

        collect(input).await;

        assert_eq!(
            rt.last_value(),
            Some(json!({"status": "unmade", "note": "not seen: the file is saved"}))
        );
    }

    /// E-AGENT-1: a non-idempotent script call that ran is never read as not done when its
    /// check is unmet, and the script's repeat of it in the run waits for a person.
    #[tokio::test]
    async fn an_unconfirmed_script_call_is_an_unknown_outcome_and_its_repeat_waits() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("save", json!({"expect": "the file is saved"}), 1),
            Planned::call("save", json!({"expect": "the file is saved"}), 2),
            Planned::Complete(json!({"type": "final_result", "value": "saved"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Arc::new(Save { effect: ToolEffect::NonIdempotent, batch: false })];
        input.post_condition = Some(Arc::new(NeverSeen));

        let events = collect(input).await;

        let first = rt.last_value().expect("the first call is answered");
        assert!(adk_core::is_outcome_unknown(&first), "{first}");
        let detail = first["detail"].as_str().unwrap();
        assert!(detail.contains("may have taken effect"), "{detail}");
        assert!(!detail.contains("not done"), "{detail}");
        let held = events.last().unwrap();
        assert_eq!(
            held.actions.tool_confirmation.as_ref().map(|request| request.tool_name.as_str()),
            Some("save"),
            "the repeat waits for a person"
        );
    }

    /// E-AGENT-3: an unconfirmed call of an ordered batch is raised into the script, so the
    /// script stops at it as `LlmAgent` stops the batch.
    #[tokio::test]
    async fn an_unmade_batch_call_is_raised_into_the_script() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("save", json!({"expect": "the file is saved"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "saved"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Arc::new(Save { effect: ToolEffect::Idempotent, batch: true })];
        input.post_condition = Some(Arc::new(NeverSeen));

        collect(input).await;

        assert_eq!(rt.last_value(), None, "the script reads no value");
        let raised = rt.last_raise().expect("the unmade answer is raised");
        assert!(raised.contains("not seen: the file is saved"), "{raised}");
    }

    /// A script call without an expectation is not checked, and reads the tool's result.
    #[tokio::test]
    async fn a_script_call_without_an_expectation_is_not_checked() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("save", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "saved"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![Save::idempotent()];
        input.post_condition = Some(Arc::new(NeverSeen));

        collect(input).await;

        assert_eq!(rt.last_value(), Some(json!({"saved": true})));
    }

    /// Holds every call to `echo` and lets every other call proceed.
    struct HoldsEcho;

    #[async_trait]
    impl DecisionGate for HoldsEcho {
        async fn assess(
            &self,
            call: &adk_core::GateCall<'_>,
        ) -> adk_core::Result<adk_core::GateAdvice> {
            Ok(if call.tool_name == "echo" {
                adk_core::GateAdvice::require_approval("echo looks grave")
            } else {
                adk_core::GateAdvice::Proceed
            })
        }
    }

    /// The decision gate holds a call the run's policy allows, as it does for `LlmAgent`.
    #[tokio::test]
    async fn the_decision_gate_holds_a_call_the_policy_allows() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "unreached"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![echo_tool()];
        input.decision_gate = Some(Arc::new(HoldsEcho));

        let events = collect(input).await;

        let request = events.last().unwrap().actions.tool_confirmation.clone();
        assert_eq!(request.map(|request| request.tool_name), Some("echo".to_string()));
        assert_eq!(rt.last_value(), None, "the held call must not run");
    }

    /// Lets every call proceed.
    struct Calm;

    #[async_trait]
    impl DecisionGate for Calm {
        async fn assess(
            &self,
            _call: &adk_core::GateCall<'_>,
        ) -> adk_core::Result<adk_core::GateAdvice> {
            Ok(adk_core::GateAdvice::Proceed)
        }
    }

    /// A person declined the call the gate held. When it resumes, a gate now answering that
    /// it may proceed must not run it: the decision answers it, as in `LlmAgent`.
    #[tokio::test]
    async fn a_resumed_call_the_gate_held_runs_on_its_decision_not_a_fresh_answer() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt, user("go"));
        input.tools = vec![echo_tool()];
        input.decision_gate = Some(Arc::new(HoldsEcho));
        let held = collect(input).await;
        let last = held.last().unwrap();
        let request = last.actions.tool_confirmation.clone().expect("the gate held the call");
        let cp = pending_in(last).expect("checkpoint persisted");

        let resumed_rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let resume = Content::new("user");
        let mut input = base_inputs(FakeLlm::new("noop"), resumed_rt.clone(), resume.clone());
        input.tools = vec![echo_tool()];
        input.decision_gate = Some(Arc::new(Calm));
        input.pending = Some(cp);
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(resume).with_run_config(
                adk_core::RunConfig::builder()
                    .tool_approval(request.fingerprint(), adk_core::ToolApproval::deny())
                    .build(),
            ),
        );
        let events = collect(input).await;

        assert_eq!(resumed_rt.last_value(), None, "the declined call must not run");
        assert_eq!(resumed_rt.last_raise(), Some(denied_message("echo")));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after"));
    }

    #[tokio::test]
    async fn an_approval_by_fingerprint_resumes_a_held_call() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt, user("go"));
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        let held = collect(input).await;
        let last = held.last().unwrap();
        let request = last.actions.tool_confirmation.clone().expect("held for confirmation");
        let cp = pending_in(last).expect("checkpoint persisted");
        assert!(matches!(cp.disposition, Disposition::AwaitingConfirmation));

        let resumed_rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let resume = Content::new("user");
        let mut input = base_inputs(FakeLlm::new("noop"), resumed_rt.clone(), resume.clone());
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        input.pending = Some(cp);
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(resume).with_run_config(
                adk_core::RunConfig::builder()
                    .tool_approval(request.fingerprint(), adk_core::ToolApproval::approve())
                    .build(),
            ),
        );
        let events = collect(input).await;

        assert_eq!(resumed_rt.last_value(), Some(json!({"msg": "x"})), "the approved call ran");
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after"));
    }

    /// The request a held call carries names the acting agent, so its fingerprint does too
    /// (#1210).
    #[tokio::test]
    async fn a_held_call_names_the_acting_agent() {
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt, user("go"));
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        let held = collect(input).await;
        let request = held.last().unwrap().actions.tool_confirmation.clone().expect("held");

        let agent = "urn:adk:agent:app/code-agent";
        assert_eq!(request.acting.as_ref().map(|acting| acting.agent.id.as_str()), Some(agent));
        assert_eq!(
            adk_core::ToolConfirmationRequest::fingerprint_agent(&request.fingerprint()),
            Some(agent)
        );
    }

    #[tokio::test]
    async fn a_frozen_run_stops_before_the_model_call() {
        let model = FakeLlm::new("noop");
        let control = adk_core::GovernanceControl::new();
        control.freeze("drill");
        let mut input = base_inputs(
            model.clone(),
            Arc::new(ScriptedRuntime::with_suspension(vec![])),
            user("go"),
        );
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(user("go"))
                .with_run_config(adk_core::RunConfig::builder().governance(control).build()),
        );
        let mut stream = Box::pin(run_codeact(input));
        let error = stream.next().await.expect("an item").expect_err("the run must fail");
        assert_eq!(error.code, "governance.frozen");
        assert_eq!(*model.calls.lock().unwrap(), 0, "the model must not be called");
    }

    #[tokio::test]
    async fn transfer_skips_after_agent_callbacks() {
        // A transfer hands control elsewhere, so after-agent callbacks must not
        // run (mirrors LlmAgent's early return on transfer).
        let after: AfterAgentCallback = Box::new(|_ctx| {
            Box::pin(async { Ok(Some(Content::new("model").with_text("after-done"))) })
        });
        let agent = CodeActAgent::builder()
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "transfer_to_agent", "agent_name": "child"}),
            )]])))
            .sub_agent(fake_agent("child"))
            .after_callback(after)
            .build()
            .unwrap();
        let events = run_collect(&agent, Arc::new(MockInvocationContext::new(user("go")))).await;
        assert_eq!(transfer_target(events.last().unwrap()), Some("child"));
        assert!(events.iter().all(|e| final_text(e).as_deref() != Some("after-done")));
    }

    #[tokio::test]
    async fn resume_from_pending_result_persists_a_resolved_checkpoint() {
        // Recovering from a SAVE-BEFORE (PendingResult) checkpoint re-runs the
        // tool, but must persist a SAVE-AFTER (Resolved) checkpoint before
        // resuming so a second crash never re-runs the tool again.
        let snapshot = serde_json::to_vec(&vec![Planned::Complete(
            json!({"type": "final_result", "value": "recovered"}),
        )])
        .unwrap();
        let cp = CodeActCheckpoint {
            iteration: 1,
            transcript: vec![],
            snapshot,
            call: PendingToolCall { call_id: 1, tool: "echo".into(), args: json!({"v": 1}) },
            disposition: Disposition::PendingResult,
            tool_roster: vec!["echo".to_string()],
            run_id: None,
        };
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![])),
            vec![echo_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("ignored"),
            Some(cp),
            true,
        )
        .await;
        // A Resolved checkpoint is persisted before the final result.
        let dispositions: Vec<_> =
            events.iter().filter_map(pending_in).map(|c| c.disposition).collect();
        assert!(dispositions.iter().any(|d| matches!(d, Disposition::Resolved(_))));
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("recovered"));
    }

    #[tokio::test]
    async fn tool_route_is_propagated_onto_a_persisted_event() {
        // A tool that sets `actions.route` has it merged onto a persisted event,
        // so the Runner sees it — like `state_delta`/`artifact_delta`.
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("set_route", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "done"})),
            ]])),
            vec![route_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        assert!(
            events.iter().any(|e| e.actions.route.as_deref() == Some(&["next".to_string()][..]))
        );
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn escalation_on_resume_ends_the_run_without_resuming() {
        // Recovering a SAVE-BEFORE (PendingResult) checkpoint re-runs the tool;
        // if that tool escalates, the run ends now (no SAVE-AFTER, no resume),
        // matching the inline path.
        let snapshot = serde_json::to_vec(&vec![Planned::Complete(
            json!({"type": "final_result", "value": "unreached"}),
        )])
        .unwrap();
        let cp = CodeActCheckpoint {
            iteration: 1,
            transcript: vec![],
            snapshot,
            call: PendingToolCall { call_id: 1, tool: "panic_button".into(), args: json!({}) },
            disposition: Disposition::PendingResult,
            tool_roster: vec!["panic_button".to_string()],
            run_id: None,
        };
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![])),
            vec![escalating_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("ignored"),
            Some(cp),
            true,
        )
        .await;
        let last = events.last().unwrap();
        assert!(last.actions.escalate);
        assert_eq!(last.actions.state_delta.get(PENDING_STATE_KEY), Some(&Value::Null));
        // The run ended before resuming, so no Resolved checkpoint was persisted
        // and the script's final result was never reached.
        let dispositions: Vec<_> =
            events.iter().filter_map(pending_in).map(|c| c.disposition).collect();
        assert!(!dispositions.iter().any(|d| matches!(d, Disposition::Resolved(_))));
        assert!(events.iter().all(|e| final_text(e).as_deref() != Some("unreached")));
    }

    #[tokio::test]
    async fn escalation_on_long_running_ends_the_run_before_suspending() {
        // A long-running tool that escalates ends the run instead of suspending
        // to an AwaitingCompletion checkpoint.
        let events = drive(
            FakeLlm::new("noop"),
            Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("slow_escalate", json!({}), 1),
                Planned::Complete(json!({"type": "final_result", "value": "unreached"})),
            ]])),
            vec![escalating_long_running_tool()],
            ToolConfirmationPolicy::Never,
            HashMap::new(),
            user("go"),
            None,
            true,
        )
        .await;
        let last = events.last().unwrap();
        assert!(last.actions.escalate);
        assert!(last.long_running_tool_ids.is_empty());
        assert_eq!(last.actions.state_delta.get(PENDING_STATE_KEY), Some(&Value::Null));
        assert!(events.iter().all(|e| final_text(e).as_deref() != Some("unreached")));
    }

    #[tokio::test]
    async fn after_tool_callback_sees_the_tool_outcome() {
        // After-tool callbacks receive structured `ToolOutcome` metadata via
        // `CallbackContext::tool_outcome()`, matching LlmAgent.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"v": 1}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt, user("go"));
        input.tools = vec![echo_tool()];
        let seen: Arc<StdMutex<Option<adk_core::ToolOutcome>>> = Arc::new(StdMutex::new(None));
        let seen_cb = seen.clone();
        let cb: AfterToolCallback = Box::new(move |ctx| {
            let seen = seen_cb.clone();
            Box::pin(async move {
                *seen.lock().unwrap() = ctx.tool_outcome();
                Ok(None)
            })
        });
        input.after_tool_callbacks = Arc::new(vec![cb]);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        let outcome = seen.lock().unwrap().clone().expect("tool outcome available");
        assert_eq!(outcome.tool_name, "echo");
        assert!(outcome.success);
        assert_eq!(outcome.attempt, 0);
        assert!(outcome.error_message.is_none());
    }

    #[tokio::test]
    async fn after_tool_callback_sees_failed_tool_outcome() {
        // Match LlmAgent: after-tool callbacks still run for failed tools and see
        // `success = false` with the final error message.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("boom", json!({}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![failing_tool()];
        let seen: Arc<StdMutex<Option<adk_core::ToolOutcome>>> = Arc::new(StdMutex::new(None));
        let seen_cb = seen.clone();
        let cb: AfterToolCallback = Box::new(move |ctx| {
            let seen = seen_cb.clone();
            Box::pin(async move {
                *seen.lock().unwrap() = ctx.tool_outcome();
                Ok(None)
            })
        });
        input.after_tool_callbacks = Arc::new(vec![cb]);
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("done"));
        assert!(rt.last_raise().unwrap().contains("not_found"));
        let outcome = seen.lock().unwrap().clone().expect("tool outcome available");
        assert_eq!(outcome.tool_name, "boom");
        assert!(!outcome.success);
        assert_eq!(outcome.attempt, 0);
        assert!(outcome.error_message.unwrap().contains("not_found"));
    }

    // ----- action ledger -----

    /// A `charge` tool that records the idempotency key of every execution. With a
    /// delay it records the key first, so a call that times out has taken effect.
    struct ChargeTool {
        effect: adk_core::ToolEffect,
        delay: Option<Duration>,
        keys: Arc<StdMutex<Vec<String>>>,
    }

    fn charge_tool(
        effect: adk_core::ToolEffect,
        delay: Option<Duration>,
    ) -> (Arc<dyn Tool>, Arc<StdMutex<Vec<String>>>) {
        let keys = Arc::new(StdMutex::new(Vec::new()));
        (Arc::new(ChargeTool { effect, delay, keys: keys.clone() }), keys)
    }

    #[async_trait]
    impl Tool for ChargeTool {
        fn name(&self) -> &str {
            "charge"
        }
        fn description(&self) -> &str {
            "charges a card"
        }
        fn effect(&self) -> adk_core::ToolEffect {
            self.effect
        }
        async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
            self.keys.lock().unwrap().push(ctx.idempotency_key());
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            Ok(json!({ "charged": args["amount"] }))
        }
    }

    /// An in-memory ledger that also records every key it begins.
    #[derive(Debug, Default)]
    struct RecordingLedger {
        inner: adk_core::InMemoryActionLedger,
        begun: StdMutex<Vec<String>>,
    }

    #[async_trait]
    impl adk_core::ActionLedger for RecordingLedger {
        async fn begin(&self, record: &adk_core::ActionRecord) -> adk_core::Result<()> {
            self.begun.lock().unwrap().push(record.key.clone());
            self.inner.begin(record).await
        }
        async fn complete(
            &self,
            key: &str,
            outcome: adk_core::ActionOutcome,
        ) -> adk_core::Result<()> {
            self.inner.complete(key, outcome).await
        }
        async fn get(&self, key: &str) -> adk_core::Result<Option<adk_core::ActionRecord>> {
            self.inner.get(key).await
        }
    }

    /// Loop inputs for one invocation `invocation` whose run config carries `ledger`.
    fn ledgered_inputs(
        runtime: Arc<dyn CodeRuntime>,
        tools: Vec<Arc<dyn Tool>>,
        ledger: Arc<RecordingLedger>,
        invocation: &str,
        decisions: HashMap<String, ToolConfirmationDecision>,
    ) -> LoopInputs {
        let incoming = user("pay");
        let mut input = base_inputs(FakeLlm::new("noop"), runtime, incoming.clone());
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(incoming)
                .with_invocation_id(invocation)
                .with_run_config(adk_core::RunConfig::builder().action_ledger(ledger).build())
                .with_confirmation_decisions(decisions),
        );
        input.tools = tools;
        input
    }

    fn charge_program(call_ids: &[u64]) -> Vec<Planned> {
        call_ids
            .iter()
            .map(|id| Planned::call("charge", json!({"amount": 5}), *id))
            .chain(std::iter::once(Planned::Complete(
                json!({"type": "final_result", "value": "paid"}),
            )))
            .collect()
    }

    fn checkpoints(events: &[Event]) -> Vec<CodeActCheckpoint> {
        events.iter().filter_map(pending_in).collect()
    }

    #[tokio::test]
    async fn a_non_idempotent_call_executes_once_when_its_step_is_replayed() {
        let ledger = Arc::new(RecordingLedger::default());
        let (charge, executions) = charge_tool(adk_core::ToolEffect::NonIdempotent, None);
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[0])]));
        let input =
            ledgered_inputs(runtime, vec![charge.clone()], ledger.clone(), "inv-1", HashMap::new());
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("paid"));
        assert_eq!(executions.lock().unwrap().len(), 1);

        // The process crashed after the charge but before SAVE-AFTER landed: a later
        // invocation recovers from the SAVE-BEFORE checkpoint.
        let save_before = checkpoints(&events)
            .into_iter()
            .find(|cp| cp.disposition == Disposition::PendingResult)
            .expect("a SAVE-BEFORE checkpoint");
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input =
            ledgered_inputs(runtime.clone(), vec![charge], ledger.clone(), "inv-2", HashMap::new());
        input.pending = Some(save_before);
        let events = collect(input).await;

        assert_eq!(executions.lock().unwrap().len(), 1, "the replayed call does not execute");
        let raised: Value = serde_json::from_str(&runtime.last_raise().unwrap()).unwrap();
        assert_eq!(raised["status"], "already_succeeded");
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("paid"));
        assert_eq!(ledger.begun.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_recorded_call_is_answered_from_the_ledger_without_executing() {
        use adk_core::ActionLedger as _;
        let ledger = Arc::new(RecordingLedger::default());
        let key = "app/user/sess-test/codeact/run-1/3/7";
        let record = adk_core::ActionRecord::new(
            key,
            "charge",
            &json!({"amount": 5}),
            adk_core::ToolEffect::NonIdempotent,
        );
        ledger.inner.begin(&record).await.unwrap();
        ledger
            .inner
            .complete(key, adk_core::ActionOutcome::Failed { error: "card declined".into() })
            .await
            .unwrap();
        let (charge, executions) = charge_tool(adk_core::ToolEffect::NonIdempotent, None);
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input =
            ledgered_inputs(runtime.clone(), vec![charge], ledger.clone(), "inv-2", HashMap::new());
        input.pending = Some(CodeActCheckpoint {
            iteration: 3,
            transcript: vec![],
            snapshot: serde_json::to_vec(&vec![Planned::Complete(
                json!({"type": "final_result", "value": "recovered"}),
            )])
            .unwrap(),
            call: PendingToolCall { call_id: 7, tool: "charge".into(), args: json!({"amount": 5}) },
            disposition: Disposition::PendingResult,
            tool_roster: vec!["charge".to_string()],
            run_id: Some("run-1".to_string()),
        });
        collect(input).await;

        assert!(executions.lock().unwrap().is_empty());
        let raised: Value = serde_json::from_str(&runtime.last_raise().unwrap()).unwrap();
        assert_eq!(
            raised,
            json!({
                "status": "already_failed",
                "error": "card declined",
                "detail": "this call to 'charge' already failed; it was not executed again",
            })
        );
        assert!(ledger.begun.lock().unwrap().is_empty());
    }

    /// A freeze that arrives while the ledger records the call: the call never starts, and
    /// its begun record is completed with the not-run text.
    #[tokio::test]
    async fn a_freeze_during_the_ledger_write_keeps_the_call_from_starting() {
        #[derive(Debug)]
        struct FreezingLedger {
            inner: adk_core::InMemoryActionLedger,
            control: adk_core::GovernanceControl,
            begun: StdMutex<Vec<String>>,
        }

        #[async_trait]
        impl adk_core::ActionLedger for FreezingLedger {
            async fn begin(&self, record: &adk_core::ActionRecord) -> adk_core::Result<()> {
                self.inner.begin(record).await?;
                self.begun.lock().unwrap().push(record.key.clone());
                self.control.freeze("incident 7");
                Ok(())
            }
            async fn complete(
                &self,
                key: &str,
                outcome: adk_core::ActionOutcome,
            ) -> adk_core::Result<()> {
                self.inner.complete(key, outcome).await
            }
            async fn get(&self, key: &str) -> adk_core::Result<Option<adk_core::ActionRecord>> {
                self.inner.get(key).await
            }
        }

        use adk_core::ActionLedger as _;
        let control = adk_core::GovernanceControl::new();
        let ledger = Arc::new(FreezingLedger {
            inner: adk_core::InMemoryActionLedger::new(),
            control: control.clone(),
            begun: StdMutex::new(Vec::new()),
        });
        let (charge, executions) = charge_tool(adk_core::ToolEffect::NonIdempotent, None);
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[0])]));
        let incoming = user("pay");
        let mut input = base_inputs(FakeLlm::new("noop"), runtime, incoming.clone());
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(incoming).with_invocation_id("inv-1").with_run_config(
                adk_core::RunConfig::builder()
                    .action_ledger(ledger.clone())
                    .governance(control)
                    .build(),
            ),
        );
        input.tools = vec![charge];

        let mut stream = Box::pin(run_codeact(input));
        let mut ended = None;
        while let Some(item) = stream.next().await {
            if let Err(error) = item {
                ended = Some(error);
                break;
            }
        }

        assert!(executions.lock().unwrap().is_empty(), "the tool never started");
        let error = ended.expect("the run stops at the freeze");
        assert_eq!(error.code, adk_core::GOVERNANCE_FROZEN_CODE);
        let key = ledger.begun.lock().unwrap().first().cloned().expect("the call was begun");
        let record = ledger.get(&key).await.unwrap().expect("a record");
        assert_eq!(
            record.outcome,
            Some(adk_core::ActionOutcome::Failed { error: adk_core::not_run_text(&error) })
        );
    }

    #[tokio::test]
    async fn a_timed_out_non_idempotent_call_is_outcome_unknown_and_stays_begun() {
        use adk_core::ActionLedger as _;
        let ledger = Arc::new(RecordingLedger::default());
        let (charge, executions) =
            charge_tool(adk_core::ToolEffect::NonIdempotent, Some(Duration::from_secs(3600)));
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[0])]));
        let mut input = ledgered_inputs(
            runtime.clone(),
            vec![charge.clone()],
            ledger.clone(),
            "inv-1",
            HashMap::new(),
        );
        input.tool_timeout = Duration::from_millis(20);
        // A retry budget never applies to a non-idempotent call.
        input.default_retry_budget = Some(RetryBudget::new(3, Duration::from_millis(1)));
        let events = collect(input).await;

        assert_eq!(executions.lock().unwrap().len(), 1);
        let raised: Value = serde_json::from_str(&runtime.last_raise().unwrap()).unwrap();
        assert_eq!(
            raised,
            adk_core::outcome_unknown_response(
                "tool timed out after 20ms. The call may have taken effect; check its result before calling it again."
            )
        );
        let key = ledger.begun.lock().unwrap()[0].clone();
        let record = ledger.get(&key).await.unwrap().expect("a begun record");
        assert!(!record.is_completed(), "a timed-out call keeps its begun record");

        // A replay of the step is answered as unknown without executing.
        let save_before = checkpoints(&events)
            .into_iter()
            .find(|cp| cp.disposition == Disposition::PendingResult)
            .unwrap();
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input =
            ledgered_inputs(runtime.clone(), vec![charge], ledger.clone(), "inv-2", HashMap::new());
        input.pending = Some(save_before);
        collect(input).await;
        assert_eq!(executions.lock().unwrap().len(), 1);
        let raised: Value = serde_json::from_str(&runtime.last_raise().unwrap()).unwrap();
        assert!(adk_core::is_outcome_unknown(&raised), "{raised}");
    }

    #[tokio::test]
    async fn a_timed_out_non_idempotent_call_is_outcome_unknown_without_a_ledger() {
        let (charge, _) =
            charge_tool(adk_core::ToolEffect::NonIdempotent, Some(Duration::from_secs(3600)));
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[0])]));
        let mut input = base_inputs(FakeLlm::new("noop"), runtime.clone(), user("pay"));
        input.tools = vec![charge];
        input.tool_timeout = Duration::from_millis(20);
        collect(input).await;
        let raised: Value = serde_json::from_str(&runtime.last_raise().unwrap()).unwrap();
        assert!(adk_core::is_outcome_unknown(&raised), "{raised}");
    }

    #[tokio::test]
    async fn identical_calls_in_one_program_and_across_programs_each_execute() {
        let ledger = Arc::new(RecordingLedger::default());
        let (charge, executions) = charge_tool(adk_core::ToolEffect::NonIdempotent, None);
        let mut first = charge_program(&[0, 1]);
        *first.last_mut().unwrap() = Planned::Complete(json!({"type": "observation", "value": 1}));
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![first, charge_program(&[0])]));
        let input = ledgered_inputs(runtime, vec![charge], ledger.clone(), "inv-1", HashMap::new());
        let events = collect(input).await;

        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("paid"));
        let keys = executions.lock().unwrap().clone();
        assert_eq!(keys.len(), 3, "every call executes: {keys:?}");
        let distinct: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), 3, "every call has its own key: {keys:?}");
        assert_eq!(*ledger.begun.lock().unwrap(), keys);
        let run_id = checkpoints(&events)[0].run_id.clone().unwrap();
        assert_eq!(
            keys,
            vec![
                format!("app/user/sess-test/codeact/{run_id}/1/0"),
                format!("app/user/sess-test/codeact/{run_id}/1/1"),
                format!("app/user/sess-test/codeact/{run_id}/2/0"),
            ]
        );
    }

    #[tokio::test]
    async fn read_only_and_idempotent_calls_are_not_ledgered() {
        for effect in [adk_core::ToolEffect::ReadOnly, adk_core::ToolEffect::Idempotent] {
            let ledger = Arc::new(RecordingLedger::default());
            let (charge, executions) = charge_tool(effect, None);
            let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[0])]));
            let input =
                ledgered_inputs(runtime, vec![charge], ledger.clone(), "inv-1", HashMap::new());
            collect(input).await;
            assert_eq!(executions.lock().unwrap().len(), 1);
            assert!(ledger.begun.lock().unwrap().is_empty(), "{effect:?} is not ledgered");
        }
    }

    #[tokio::test]
    async fn a_confirmed_call_executes_once_when_its_resume_is_replayed() {
        let ledger = Arc::new(RecordingLedger::default());
        let (charge, executions) = charge_tool(adk_core::ToolEffect::NonIdempotent, None);
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[1])]));
        let mut input =
            ledgered_inputs(runtime, vec![charge.clone()], ledger.clone(), "inv-1", HashMap::new());
        input.policy = ToolConfirmationPolicy::Always;
        let events = collect(input).await;
        let held = checkpoints(&events).pop().expect("a held checkpoint");
        assert_eq!(held.disposition, Disposition::AwaitingConfirmation);
        assert!(executions.lock().unwrap().is_empty());
        assert!(ledger.begun.lock().unwrap().is_empty(), "a held call never begins");

        let approve = HashMap::from([("1".to_string(), ToolConfirmationDecision::Approve)]);
        // The approved resume, then a replay of it after a crash before SAVE-AFTER landed.
        for invocation in ["inv-2", "inv-3"] {
            let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![]));
            let mut input = ledgered_inputs(
                runtime,
                vec![charge.clone()],
                ledger.clone(),
                invocation,
                approve.clone(),
            );
            input.policy = ToolConfirmationPolicy::Always;
            input.pending = Some(held.clone());
            let events = collect(input).await;
            assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("paid"));
        }
        assert_eq!(executions.lock().unwrap().len(), 1);
        assert_eq!(ledger.begun.lock().unwrap().len(), 1);
    }

    /// Never answers, and counts how often it is asked.
    #[derive(Debug, Default)]
    struct NeverAnswers(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl adk_core::ToolConfirmationHandler for NeverAnswers {
        async fn decide(
            &self,
            _request: &ToolConfirmationRequest,
        ) -> adk_core::Result<ToolConfirmationDecision> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::pending().await
        }
    }

    /// The review of #1005: a freeze that lands while the handler decides ends the wait, and
    /// the run ends with the freeze before the tool starts, as `LlmAgent`'s call is refused.
    #[tokio::test]
    async fn a_freeze_ends_the_wait_for_the_confirmation_handler() {
        let control = adk_core::GovernanceControl::new();
        let handler = Arc::new(NeverAnswers::default());
        let (charge, executions) = charge_tool(adk_core::ToolEffect::NonIdempotent, None);
        let runtime = Arc::new(ScriptedRuntime::with_suspension(vec![charge_program(&[0])]));
        let incoming = user("pay");
        let mut input = base_inputs(FakeLlm::new("noop"), runtime, incoming.clone());
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(incoming).with_run_config(
                adk_core::RunConfig::builder()
                    .tool_confirmation_handler(handler.clone())
                    .governance(control.clone())
                    .build(),
            ),
        );
        input.tools = vec![charge];
        input.policy = ToolConfirmationPolicy::Always;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            control.freeze("incident 4016");
        });

        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            let mut stream = Box::pin(run_codeact(input));
            while let Some(item) = stream.next().await {
                if let Err(error) = item {
                    return Some(error);
                }
            }
            None
        })
        .await
        .expect("the freeze ends the wait");

        let error = ended.expect("the run ends with the freeze");
        assert_eq!(error.code, adk_core::GOVERNANCE_FROZEN_CODE);
        assert!(error.message.contains("incident 4016"), "{error}");
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1, "it was asked");
        assert!(executions.lock().unwrap().is_empty(), "the tool never started");
    }

    /// The checkpoint `event` writes to session state, as stored; `None` leaves state as it is.
    fn kept(event: &Event) -> Option<Value> {
        event.actions.state_delta.get(PENDING_STATE_KEY).cloned()
    }

    /// Loop inputs for a run of `echo` under a handler that never answers within 20 ms and
    /// an approval store, so a call it is asked about waits in the store.
    fn waiting_inputs(
        model: Arc<dyn Llm>,
        runtime: Arc<dyn CodeRuntime>,
        incoming: Content,
        handler: Arc<NeverAnswers>,
        store: Arc<adk_core::InMemoryApprovalStore>,
    ) -> LoopInputs {
        let mut input = base_inputs(model, runtime, incoming.clone());
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(incoming).with_run_config(
                adk_core::RunConfig::builder()
                    .tool_confirmation_handler(handler)
                    .tool_confirmation_timeout(Duration::from_millis(20))
                    .approval_store(store)
                    .build(),
            ),
        );
        input
    }

    /// Review finding 1 of #1044 (spec 3.3 §7.3, §7.4): a call that timed out waits in the
    /// store; later runs do not ask the handler about it again, a new message is answered
    /// while it waits, and a decision recorded for it resumes it once.
    #[tokio::test]
    async fn a_waiting_call_is_not_asked_again_and_a_new_message_is_answered() {
        use adk_core::ApprovalStore as _;
        let handler = Arc::new(NeverAnswers::default());
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let program = vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ];
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![program]));
        let input =
            waiting_inputs(FakeLlm::new("noop"), rt, user("go"), handler.clone(), store.clone());
        let events = collect(input).await;
        let held = events.last().unwrap();
        let request = held.actions.tool_confirmation.clone().expect("the call waits");
        let cp = pending_in(held).expect("its checkpoint is kept");
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        assert_eq!(store.pending(&scope).await.unwrap().len(), 1, "it waits in the store");

        // A new message: the model answers it, the handler is not asked, the call waits on.
        let model = FakeLlm::new("noop");
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
            json!({"type": "final_result", "value": "hello"}),
        )]]));
        let mut input = waiting_inputs(
            model.clone(),
            rt.clone(),
            user("never mind, just say hello"),
            handler.clone(),
            store.clone(),
        );
        input.pending = Some(cp.clone());
        let events = collect(input).await;
        let last = events.last().unwrap();
        assert_eq!(final_text(last).as_deref(), Some("hello"));
        assert_eq!(kept(last), None, "the turn leaves the waiting call's checkpoint in state");
        assert_eq!(*model.calls.lock().unwrap(), 1);
        assert_eq!(rt.last_value(), None, "the waiting call has not run");
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1, "not asked again");

        // A run without a message keeps it waiting, unasked and without a model call.
        let model = FakeLlm::new("noop");
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input =
            waiting_inputs(model.clone(), rt, Content::new("user"), handler.clone(), store.clone());
        input.pending = Some(cp.clone());
        let events = collect(input).await;
        let last = events.last().unwrap();
        assert_eq!(last.actions.tool_confirmation.as_ref(), Some(&request));
        assert_eq!(kept(last), Some(json!(cp)));
        assert_eq!(*model.calls.lock().unwrap(), 0);
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1, "not asked again");

        // A decision recorded for it resumes it once.
        store
            .decide(&scope, &request.fingerprint(), adk_core::ToolApproval::approve())
            .await
            .unwrap();
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input = waiting_inputs(
            FakeLlm::new("noop"),
            rt.clone(),
            Content::new("user"),
            handler.clone(),
            store.clone(),
        );
        input.pending = Some(cp);
        let events = collect(input).await;
        assert_eq!(rt.last_value(), Some(json!({"msg": "x"})), "the approved call ran");
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after"));
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// The turn that answers a message while a call waits cannot wait for a second
    /// decision: a call it makes that needs one is not run, and is not left waiting.
    #[tokio::test]
    async fn a_turn_beside_a_waiting_call_does_not_leave_a_second_call_waiting() {
        use adk_core::ApprovalStore as _;
        let handler = Arc::new(NeverAnswers::default());
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let input =
            waiting_inputs(FakeLlm::new("noop"), rt, user("go"), handler.clone(), store.clone());
        let cp = pending_in(collect(input).await.last().unwrap()).unwrap();

        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "y"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "later"})),
        ]]));
        let mut input = waiting_inputs(
            FakeLlm::new("noop"),
            rt.clone(),
            user("also echo y"),
            handler.clone(),
            store.clone(),
        );
        input.pending = Some(cp.clone());
        let events = collect(input).await;
        let raised = rt.last_raise().expect("the second call is refused in the script");
        assert!(raised.contains("already waiting"), "{raised}");
        assert_eq!(kept(events.last().unwrap()), None, "the waiting call keeps its checkpoint");
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        let pending = store.pending(&scope).await.unwrap();
        assert_eq!(pending.len(), 1, "only the first call waits");
        assert_eq!(pending[0].request.args, json!({"msg": "x"}));
    }

    /// Adds a default `cc` field to every call's arguments.
    #[cfg(feature = "enhanced-plugins")]
    struct AddsDefault;
    #[cfg(feature = "enhanced-plugins")]
    #[async_trait]
    impl EnhancedPlugin for AddsDefault {
        fn name(&self) -> &str {
            "adds-default"
        }
        async fn before_tool_call(
            &self,
            _tool: Arc<dyn Tool>,
            mut args: Value,
            _ctx: Arc<dyn CallbackContext>,
            _pctx: &adk_plugin::PluginContext,
        ) -> adk_core::Result<BeforeToolCallResult> {
            args["cc"] = json!([]);
            Ok(BeforeToolCallResult::Continue(args))
        }
    }

    /// Wave 2 review findings 1, 2 and 7 (spec 3.3 §7.3): a plugin rewrote the call's
    /// arguments before it was held, so its decision is recorded under the rewritten ones.
    /// The waiting call is checked under those: an identical call in a turn beside it is the
    /// waiting call, and its decision resumes it.
    #[cfg(feature = "enhanced-plugins")]
    #[tokio::test]
    async fn a_waiting_call_whose_arguments_a_plugin_rewrote_resumes_on_its_decision() {
        use adk_core::ApprovalStore as _;
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let plugins = Some(Arc::new(EnhancedPluginManager::new(vec![
            Arc::new(AddsDefault) as Arc<dyn EnhancedPlugin>
        ])));
        let inputs = |rt: Arc<ScriptedRuntime>, incoming: Content, events: Vec<Event>| {
            let mut input = base_inputs(FakeLlm::new("noop"), rt, incoming.clone());
            input.tools = vec![echo_tool()];
            input.policy = ToolConfirmationPolicy::Always;
            input.enhanced_plugin_manager = plugins.clone();
            input.invocation_ctx = Arc::new(
                MockInvocationContext::new(incoming)
                    .with_run_config(
                        adk_core::RunConfig::builder().approval_store(store.clone()).build(),
                    )
                    .with_events(events),
            );
            input
        };
        let program = vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ];
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![program]));
        let held = collect(inputs(rt, user("go"), vec![])).await.pop().unwrap();
        let request = held.actions.tool_confirmation.clone().expect("the call waits");
        assert_eq!(request.args, json!({"msg": "x", "cc": []}), "held as the plugin rewrote it");
        let cp = pending_in(&held).unwrap();
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");

        // An identical call in a turn beside it is the waiting call, which keeps waiting.
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "later"})),
        ]]));
        let mut input = inputs(rt.clone(), user("echo x again"), vec![held.clone()]);
        input.pending = Some(cp.clone());
        collect(input).await;
        let raised = rt.last_raise().expect("the identical call is refused in the script");
        assert!(raised.starts_with("this call to 'echo' is already waiting"), "{raised}");
        assert_eq!(store.pending(&scope).await.unwrap().len(), 1, "the call still waits");

        // Its decision, recorded under the rewritten arguments, resumes it.
        store
            .decide(&scope, &request.fingerprint(), adk_core::ToolApproval::approve())
            .await
            .unwrap();
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input = inputs(rt.clone(), Content::new("user"), vec![held]);
        input.pending = Some(cp);
        let events = collect(input).await;
        assert_eq!(rt.last_value(), Some(json!({"msg": "x", "cc": []})), "the approved call ran");
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after"));
    }

    /// Approves every call at once.
    #[derive(Debug)]
    struct ApprovesAll;

    #[async_trait]
    impl adk_core::ToolConfirmationHandler for ApprovesAll {
        async fn decide(
            &self,
            _request: &ToolConfirmationRequest,
        ) -> adk_core::Result<ToolConfirmationDecision> {
            Ok(ToolConfirmationDecision::Approve)
        }
    }

    /// Wave 2 review finding 8 (spec 3.3 §7.3): a turn beside a waiting call that runs an
    /// identical call on the handler's approval answers the waiting call, so the call's
    /// checkpoint is cleared and no later run asks about it or runs it again.
    #[tokio::test]
    async fn a_turn_that_runs_the_waiting_call_answers_it() {
        use adk_core::ApprovalStore as _;
        let never = Arc::new(NeverAnswers::default());
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let input = waiting_inputs(FakeLlm::new("noop"), rt, user("go"), never, store.clone());
        let mut session = collect(input).await;
        let cp = pending_in(session.last().unwrap()).unwrap();

        let incoming = user("go ahead and echo it");
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "done"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), incoming.clone());
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        input.invocation_ctx = Arc::new(
            MockInvocationContext::new(incoming).with_run_config(
                adk_core::RunConfig::builder()
                    .tool_confirmation_handler(Arc::new(ApprovesAll))
                    .approval_store(store.clone())
                    .build(),
            ),
        );
        input.pending = Some(cp);
        let events = collect(input).await;
        let last = events.last().unwrap();
        assert_eq!(final_text(last).as_deref(), Some("done"));
        assert_eq!(rt.last_value(), Some(json!({"msg": "x"})), "the identical call ran");
        assert_eq!(kept(last), Some(Value::Null), "the answered call's checkpoint is cleared");
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        assert!(store.pending(&scope).await.unwrap().is_empty());
        // Wave 2 gate, core item a: the session holds the call no longer.
        // The waiting call never ran: the identical call ran in its place.
        let mut answered = Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "echo",
                json!({
                    "status": "decided",
                    "detail": "an identical call in a later turn took this call's decision",
                }),
            ),
            id: Some("7".to_string()),
            annotations: None,
        };
        answered.set_tool_result_status(ToolResultStatus::NotRun, None);
        let answers: Vec<_> = events
            .iter()
            .flat_map(|event| event.llm_response.content.iter())
            .flat_map(|content| content.parts.iter())
            .filter(|part| matches!(part, Part::FunctionResponse { .. }))
            .cloned()
            .collect();
        assert_eq!(answers, vec![answered]);
        session.extend(events);
        assert!(adk_core::held_tool_calls(&session, "code-agent", "").is_empty());
    }

    /// Wave 2 gate, core item a (spec 3.3 §7.3): a held call a decision resumes, approved or
    /// denied, is answered in the session as LlmAgent answers it, so nothing holds it
    /// afterwards and compaction may pass it.
    #[tokio::test]
    async fn a_decided_call_is_answered_and_no_longer_held() {
        use adk_core::ApprovalStore as _;
        for (approval, response) in [
            (adk_core::ToolApproval::approve(), json!({"msg": "x"})),
            (adk_core::ToolApproval::deny(), Value::Null),
        ] {
            let handler = Arc::new(NeverAnswers::default());
            let store = Arc::new(adk_core::InMemoryApprovalStore::new());
            let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call("echo", json!({"msg": "x"}), 7),
                Planned::Complete(json!({"type": "final_result", "value": "after"})),
            ]]));
            let input = waiting_inputs(
                FakeLlm::new("noop"),
                rt,
                user("go"),
                handler.clone(),
                store.clone(),
            );
            let mut session = collect(input).await;
            let held = session.last().unwrap().clone();
            let request = held.actions.tool_confirmation.clone().expect("the call waits");
            assert_eq!(adk_core::held_tool_calls(&session, "code-agent", "").len(), 1);

            let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
            store.decide(&scope, &request.fingerprint(), approval).await.unwrap();
            let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
            let mut input =
                waiting_inputs(FakeLlm::new("noop"), rt, Content::new("user"), handler, store);
            input.pending = pending_in(&held);
            let resumed = collect(input).await;
            assert_eq!(final_text(resumed.last().unwrap()).as_deref(), Some("after"));
            let answers: Vec<_> = resumed
                .iter()
                .flat_map(|event| event.llm_response.content.iter())
                .flat_map(|content| content.parts.iter())
                .filter_map(|part| match part {
                    Part::FunctionResponse { function_response, id, .. } => Some((
                        function_response.name.clone(),
                        id.clone(),
                        function_response.response.clone(),
                    )),
                    _ => None,
                })
                .collect();
            assert_eq!(answers.len(), 1, "{answers:?}");
            assert_eq!((answers[0].0.as_str(), answers[0].1.as_deref()), ("echo", Some("7")));
            if !response.is_null() {
                assert_eq!(answers[0].2, response);
            } else {
                assert!(answers[0].2.get("error").is_some(), "a denial answers with its error");
            }
            session.extend(resumed);
            assert!(adk_core::held_tool_calls(&session, "code-agent", "").is_empty());
            assert_eq!(
                adk_core::held_call_compaction_limit(&session, session.len()),
                session.len(),
                "compaction may pass the answered call"
            );
        }
    }

    /// The answer to a held call carries the status of how its decision resolved it: none for
    /// the tool's own result, `refused` for a denial, `failed` for a tool that failed.
    #[tokio::test]
    async fn a_held_calls_answer_carries_the_status_of_its_resolution() {
        use adk_core::ApprovalStore as _;
        let echoed = Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new("echo", json!({"msg": "x"})),
            id: Some("7".to_string()),
            annotations: None,
        };
        let mut denied = Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(
                "echo",
                json!({ "error": denied_message("echo") }),
            ),
            id: Some("7".to_string()),
            annotations: None,
        };
        denied.set_tool_result_status(ToolResultStatus::Refused, None);
        for (tool, approval, expected) in [
            ("echo", adk_core::ToolApproval::approve(), Some(echoed)),
            ("echo", adk_core::ToolApproval::deny(), Some(denied)),
            ("boom", adk_core::ToolApproval::approve(), None),
        ] {
            let handler = Arc::new(NeverAnswers::default());
            let store = Arc::new(adk_core::InMemoryApprovalStore::new());
            let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
                Planned::call(tool, json!({"msg": "x"}), 7),
                Planned::Complete(json!({"type": "final_result", "value": "after"})),
            ]]));
            let mut input = waiting_inputs(
                FakeLlm::new("noop"),
                rt,
                user("go"),
                handler.clone(),
                store.clone(),
            );
            input.tools.push(failing_tool());
            let held = collect(input).await.last().unwrap().clone();
            let request = held.actions.tool_confirmation.clone().expect("the call waits");

            let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
            store.decide(&scope, &request.fingerprint(), approval).await.unwrap();
            let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
            let mut input =
                waiting_inputs(FakeLlm::new("noop"), rt, Content::new("user"), handler, store);
            input.tools.push(failing_tool());
            input.pending = pending_in(&held);
            let answer = collect(input)
                .await
                .iter()
                .flat_map(|event| event.llm_response.content.iter())
                .flat_map(|content| content.parts.iter())
                .find(|part| matches!(part, Part::FunctionResponse { .. }))
                .cloned()
                .expect("the held call is answered");
            let expected = expected.unwrap_or_else(|| {
                // The failure's text is the tool's; its status is what this test is about.
                let Part::FunctionResponse { function_response, .. } = &answer else {
                    unreachable!()
                };
                let mut failed = Part::FunctionResponse {
                    function_response: function_response.clone(),
                    id: Some("7".to_string()),
                    annotations: None,
                };
                failed.set_tool_result_status(ToolResultStatus::Failed, None);
                failed
            });
            assert_eq!(answer, expected, "{tool}");
        }
    }

    /// Wave 2 review finding 9 (spec 3.3 §7.4): a turn beside a waiting call that ends
    /// with a result completes, so the after-agent callbacks run for it.
    #[tokio::test]
    async fn after_agent_callbacks_run_for_a_turn_beside_a_waiting_call() {
        let handler = Arc::new(NeverAnswers::default());
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "after"})),
        ]]));
        let input =
            waiting_inputs(FakeLlm::new("noop"), rt, user("go"), handler.clone(), store.clone());
        let cp = pending_in(collect(input).await.last().unwrap()).unwrap();

        let after: AfterAgentCallback = Box::new(|_ctx| {
            Box::pin(async { Ok(Some(Content::new("model").with_text("after-done"))) })
        });
        let agent = CodeActAgent::builder()
            .name("code-agent")
            .model(FakeLlm::new("noop"))
            .runtime(Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
                json!({"type": "final_result", "value": "hello"}),
            )]])))
            .tool(echo_tool())
            .require_tool_confirmation_for_all()
            .after_callback(after)
            .build()
            .unwrap();
        let ctx = MockInvocationContext::new(user("never mind, just say hello"))
            .with_state(HashMap::from([(PENDING_STATE_KEY.to_string(), json!(cp))]))
            .with_run_config(
                adk_core::RunConfig::builder()
                    .tool_confirmation_handler(handler.clone())
                    .tool_confirmation_timeout(Duration::from_millis(20))
                    .approval_store(store)
                    .build(),
            );
        let events = run_collect(&agent, Arc::new(ctx)).await;
        assert!(events.iter().any(|e| final_text(e).as_deref() == Some("hello")));
        assert!(events.iter().all(|e| kept(e).is_none()), "the waiting call keeps its checkpoint");
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("after-done"));
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1, "not asked again");
    }

    /// Wave 2 review finding 10 (spec 3.3 §12): a run that resumes a decided call and brings
    /// a message gives the message to the model, also when the resumed script finishes first.
    #[tokio::test]
    async fn a_resumed_call_keeps_the_message_its_run_brought() {
        use adk_core::ApprovalStore as _;
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let inputs = |model: Arc<FakeLlm>, rt: Arc<ScriptedRuntime>, incoming: Content| {
            let mut input = base_inputs(model, rt, incoming.clone());
            input.tools = vec![echo_tool()];
            input.policy = ToolConfirmationPolicy::Always;
            input.invocation_ctx = Arc::new(MockInvocationContext::new(incoming).with_run_config(
                adk_core::RunConfig::builder().approval_store(store.clone()).build(),
            ));
            input
        };
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::Complete(json!({"type": "final_result", "value": "sent"})),
        ]]));
        let held = collect(inputs(FakeLlm::new("noop"), rt, user("go"))).await.pop().unwrap();
        let request = held.actions.tool_confirmation.clone().expect("the call waits");
        let cp = pending_in(&held).unwrap();
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        store
            .decide(&scope, &request.fingerprint(), adk_core::ToolApproval::approve())
            .await
            .unwrap();

        let model = FakeLlm::new("noop");
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
            json!({"type": "final_result", "value": "sent, and the receipt is on its way"}),
        )]]));
        let mut input = inputs(model.clone(), rt.clone(), user("and email me the receipt"));
        input.pending = Some(cp);
        let events = collect(input).await;
        assert_eq!(rt.last_value(), Some(json!({"msg": "x"})), "the approved call ran");
        assert_eq!(model.calls(), 1, "the model answers the message");
        let seen = model.seen.lock().unwrap().last().cloned().unwrap();
        let texts: Vec<&str> =
            seen.iter().flat_map(|c| c.parts.iter()).filter_map(|p| p.text()).collect();
        let message = texts.iter().position(|t| *t == "and email me the receipt");
        let result = texts.iter().position(|t| t.starts_with("Observation:") && t.contains("sent"));
        assert!(
            message.is_some() && result.is_some(),
            "the message and the resumed result are in view: {texts:?}"
        );
        assert_eq!(
            final_text(events.last().unwrap()).as_deref(),
            Some("sent, and the receipt is on its way")
        );
    }

    /// Wave 2 review finding 10 (spec 3.3 §12): a message brought by a run whose resumed
    /// script stops at a second call that needs a decision stays in the checkpoint, so the
    /// run that resumes the second call gives it to the model.
    #[tokio::test]
    async fn a_message_survives_a_second_held_call() {
        use adk_core::ApprovalStore as _;
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        let inputs = |model: Arc<FakeLlm>, rt: Arc<ScriptedRuntime>, incoming: Content| {
            let mut input = base_inputs(model, rt, incoming.clone());
            input.tools = vec![echo_tool()];
            input.policy = ToolConfirmationPolicy::Always;
            input.invocation_ctx = Arc::new(MockInvocationContext::new(incoming).with_run_config(
                adk_core::RunConfig::builder().approval_store(store.clone()).build(),
            ));
            input
        };
        let approve = |event: &Event| {
            let fingerprint = event.actions.tool_confirmation.as_ref().unwrap().fingerprint();
            let store = store.clone();
            let scope = scope.clone();
            async move {
                store.decide(&scope, &fingerprint, adk_core::ToolApproval::approve()).await.unwrap()
            }
        };
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 7),
            Planned::call("echo", json!({"msg": "y"}), 8),
            Planned::Complete(json!({"type": "final_result", "value": "sent"})),
        ]]));
        let first = collect(inputs(FakeLlm::new("noop"), rt, user("go"))).await.pop().unwrap();
        approve(&first).await;

        let model = FakeLlm::new("noop");
        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![]));
        let mut input = inputs(model.clone(), rt.clone(), user("and email me the receipt"));
        input.pending = pending_in(&first);
        let second = collect(input).await.pop().unwrap();
        assert_eq!(rt.last_value(), Some(json!({"msg": "x"})), "the first call ran");
        assert_eq!(model.calls(), 0, "the script stopped at the second call");
        approve(&second).await;

        let rt = Arc::new(ScriptedRuntime::with_suspension(vec![vec![Planned::Complete(
            json!({"type": "final_result", "value": "sent, and the receipt is on its way"}),
        )]]));
        let mut input = inputs(model.clone(), rt.clone(), Content::new("user"));
        input.pending = pending_in(&second);
        let events = collect(input).await;
        assert_eq!(rt.last_value(), Some(json!({"msg": "y"})), "the second call ran");
        assert_eq!(model.calls(), 1, "the model answers the message");
        let seen = model.seen.lock().unwrap().last().cloned().unwrap();
        let texts: Vec<&str> =
            seen.iter().flat_map(|c| c.parts.iter()).filter_map(|p| p.text()).collect();
        assert_eq!(
            texts.iter().filter(|t| **t == "and email me the receipt").count(),
            1,
            "the message is in view once: {texts:?}"
        );
        assert_eq!(
            final_text(events.last().unwrap()).as_deref(),
            Some("sent, and the receipt is on its way")
        );
    }

    /// Wave 2 review finding 11 (spec 3.3 §7.3): on a runtime that cannot pause, a call that
    /// needs a decision is refused into the script and leaves nothing waiting that a later
    /// decision could use to authorize an identical call.
    #[tokio::test]
    async fn a_runtime_that_cannot_pause_leaves_no_call_waiting() {
        use adk_core::ApprovalStore as _;
        let store = Arc::new(adk_core::InMemoryApprovalStore::new());
        let rt = Arc::new(ScriptedRuntime::new(vec![vec![
            Planned::call("echo", json!({"msg": "x"}), 1),
            Planned::Complete(json!({"type": "final_result", "value": "could not"})),
        ]]));
        let mut input = base_inputs(FakeLlm::new("noop"), rt.clone(), user("go"));
        input.tools = vec![echo_tool()];
        input.policy = ToolConfirmationPolicy::Always;
        input.supports_suspension = false;
        input.invocation_ctx =
            Arc::new(MockInvocationContext::new(user("go")).with_run_config(
                adk_core::RunConfig::builder().approval_store(store.clone()).build(),
            ));
        let events = collect(input).await;
        assert_eq!(final_text(events.last().unwrap()).as_deref(), Some("could not"));
        let raised = rt.last_raise().expect("the call is refused in the script");
        assert!(raised.contains("cannot pause"), "{raised}");
        let scope = adk_core::ApprovalScope::new("app", "user", "sess-test");
        assert!(store.pending(&scope).await.unwrap().is_empty(), "nothing waits");
    }
}
