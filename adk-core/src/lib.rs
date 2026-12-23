//! # adk-core
//!
//! Core traits and types for ADK agents, tools, sessions, and events.
//!
//! ## Overview
//!
//! This crate provides the foundational abstractions for the Agent Development Kit:
//!
//! - [`Agent`] - The fundamental trait for all agents
//! - [`Tool`] / [`Toolset`] - For extending agents with custom capabilities
//! - [`Llm`] - The interface every model provider implements
//! - [`RequestOptions`] - Provider-neutral per-request options: effort, tool choice, service
//!   tier, caching, end-user identity, compaction, and a per-request model
//! - [`ConfigChange`] / [`OpaqueItem`] / [`PendingToolResult`] - History items: a mid-conversation
//!   configuration change, a provider item replayed unchanged, and an async tool call's
//!   immediate answer
//! - [`Session`] / [`State`] - For managing conversation context
//! - [`Event`] - For streaming agent responses
//! - [`AdkError`] / [`Result`] - Unified error handling
//! - [`SharedState`] / [`SharedStateError`] - Thread-safe key-value store for parallel agent coordination
//! - [`ToolConfirmationPolicy`] / [`ToolConfirmationRequest`] - Human-in-the-loop tool authorization
//! - [`ToolPolicy`] / [`DeclarativePolicy`] / [`authorize_tool_call`] - The governed tool execution path
//! - [`GovernanceControl`] - Organisation-wide kill switch
//! - [`RunBudget`] / [`SpendLedger`] / [`ActionLedger`] - Run limits, spend caps, and at-most-once tool calls
//! - [`BudgetLedger`] / [`BudgetPath`] - Programme → batch → slot ceilings across processes, with
//!   worst-case holds, create-only claims, held uncertain charges and reconciliation
//! - [`Receipt`] / [`ReceiptSink`] - A record of every metered model call: models, tier, usage, cost
//! - [`DecisionModel`] / [`DecisionRequest`] / [`DecisionResponse`] / [`DecisionProfile`] -
//!   Named, bounded questions answered with probabilities, a typed confidence, a readout
//!   provenance and a receipt; [`PromptedDecisionModel`] answers them with any [`Llm`], and
//!   [`Decider`] asks its typed decisions through it
//! - [`ThresholdStore`] / [`ThresholdedDecisionModel`] - The caller's calibration thresholds,
//!   keyed by model version and question-batch fingerprint, that mark low-confidence answers unsure
//! - [`DecisionTurn`] / [`Receipted`] - One typed turn of structured output over any [`Llm`],
//!   images in, repaired by the caller's validator within a budget, with a receipt per call
//! - [`TurnJournal`] / [`TurnKey`] / [`TurnClaim`] - The model-turn journal: a journaled
//!   [`DecisionTurn`] is claimed before its first call and replayed from its record, never re-sent
//! - [`AgentId`] / [`AgentPrincipal`] / [`ActingContext`] / [`ActingConfig`] - Agent identity
//! - [`LeaseStore`] / [`DurableRunStore`] / [`ScheduleStore`] / [`GovernanceStateStore`] -
//!   Durable runtime contracts: fenced leases, the run queue, schedules, and freeze state
//! - [`subject::SubjectRights`] / [`subject::ConsentStore`] / [`subject::SubjectRegistry`] -
//!   Visitor ids, consent, and a subject's export, erasure, and links across stores
//!
//! ## Feature Flags
//!
//! | Feature | Enables |
//! |---------|---------|
//! | `rustls` | [`ensure_crypto_provider`] installs the `aws-lc-rs` rustls provider |
//! | `conformance` | The `conformance` module: suites for durable store backends |
//! | `cron` | Cron schedules in IANA time zones |
//! | `webhooks` | The `webhook` module: Standard Webhooks signing and verification |
//! | `egress-dns` | `egress::SystemResolver`: the operating system resolver for egress checks |
//! | `egress-client` | `egress::GuardedClient`: an HTTP client that enforces an `EgressPolicy` |
//! | `webhook-delivery` | The `webhook_delivery` module: signed outbound delivery |
//! | `auth-bridge` | The `request_context` module: `RequestContextExtractor`, the trait an HTTP server authenticates requests through |
//!
//! ## Quick Start
//!
//! ```rust
//! use std::sync::Arc;
//!
//! use adk_core::{Result, Tool, ToolContext, ToolEffect};
//! use async_trait::async_trait;
//! use serde_json::{Value, json};
//!
//! struct Echo;
//!
//! #[async_trait]
//! impl Tool for Echo {
//!     fn name(&self) -> &str {
//!         "echo"
//!     }
//!
//!     fn description(&self) -> &str {
//!         "Returns its arguments"
//!     }
//!
//!     fn effect(&self) -> ToolEffect {
//!         ToolEffect::ReadOnly
//!     }
//!
//!     async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
//!         Ok(json!({ "echo": args }))
//!     }
//! }
//!
//! assert_eq!(Echo.effect(), ToolEffect::ReadOnly);
//! ```
//!
//! ## Core Traits
//!
//! ### Agent
//!
//! The [`Agent`] trait defines the interface for all agents. `name`, `description`, `sub_agents`,
//! and `run` are required; `description` returns `&str`, and a leaf agent returns `&[]` from
//! `sub_agents`.
//!
//! ```rust
//! use std::sync::Arc;
//!
//! use adk_core::{Agent, EventStream, InvocationContext, Result};
//! use async_trait::async_trait;
//!
//! struct Silent;
//!
//! #[async_trait]
//! impl Agent for Silent {
//!     fn name(&self) -> &str {
//!         "silent"
//!     }
//!
//!     fn description(&self) -> &str {
//!         "Produces no events"
//!     }
//!
//!     fn sub_agents(&self) -> &[Arc<dyn Agent>] {
//!         &[]
//!     }
//!
//!     async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
//!         Ok(Box::pin(futures::stream::empty()))
//!     }
//! }
//! ```
//!
//! ### Tool
//!
//! The [`Tool`] trait defines custom capabilities. [`Tool::effect`] declares whether a call is
//! read-only, idempotent, or non-idempotent, which governs retries and the action ledger.
//!
//! ## State Management
//!
//! State uses typed prefixes for organization:
//!
//! - `user:` - User preferences (persists across sessions)
//! - `app:` - Application state (application-wide)
//! - `temp:` - Visible for the rest of the invocation; session services do not persist it
#![allow(clippy::result_large_err)]
#![deny(missing_docs)]

/// How a run's agents act: the identity model, the run-level acting configuration,
/// delegation, and subject delegation policies.
pub mod acting;
/// Durable record of non-idempotent tool calls.
pub mod action_ledger;
/// Core agent trait and event stream type.
pub mod agent;
/// Starting an agent turn without owning the runner's construction.
pub mod agent_invoker;
/// Dynamic agent loading by name.
pub mod agent_loader;
/// Approval service: an inbox of approval requests with quorum, delegation, escalation,
/// and expiry over an approval store.
pub mod approval;
/// Append-only audit log records and the store that holds them.
pub mod audit_log;
/// Run budgets: limits on model calls, tokens, cost, wall time, and tool calls.
pub mod budget;
/// The budget tree: programme → batch → slot ceilings with create-only claims, held uncertain
/// charges and reconciliation.
pub mod budget_tree;
/// Callback type aliases for agent, model, and tool lifecycle hooks.
pub mod callbacks;
/// Time sources for stores whose behaviour depends on the current time.
pub mod clock;
/// Provider-neutral computer actuation: actions, screenshots, and the actuator trait.
pub mod computer;
/// Conformance suites that every durable store backend runs against its implementation.
#[cfg(feature = "conformance")]
pub mod conformance;
/// Invocation context traits: state, session, artifacts, memory, and run configuration.
pub mod context;
/// Agent credentials, identity sources, and resource-scoped token brokers.
pub mod credential;
/// Typed decisions: a model picks one of a fixed set of options, with a rationale and a
/// confidence.
pub mod decision;
/// The advisory decision gate: a decision model's answers about a tool call can hold it for
/// approval, never let it run.
pub mod decision_gate;
/// Decision models: named, bounded questions answered with probability vectors, a typed
/// confidence, a readout provenance, and a receipt.
pub mod decision_model;
/// Calibration thresholds for decision models: keys by model version and question batch,
/// stores, and the wrapper that marks answers below a stored threshold unsure.
pub mod decision_threshold;
/// Typed decision turns: structured output over any model, images in, validator-driven
/// repair, and a receipt for every call.
pub mod decision_turn;
/// Effect classes: what a tool does to the world, ordered by gravity.
pub mod effect;
pub mod egress;
/// Unified structured error type and result alias.
pub mod error;
/// Event types representing agent interactions in a conversation.
pub mod event;
mod event_stream;
/// The LLM summarizer that session and in-run compaction share.
pub mod event_summarizer;
/// Evidence an approver sees with a held call: images by digest and artifact.
pub mod evidence;
/// Governed tool execution: kill switch, durable approvals, and the authorization path.
pub mod governance;
/// Durable freeze state for the kill switch, shared by every replica.
pub mod governance_state;
/// Sources a run retrieved, and the citations an answer makes to them.
pub mod grounding;
/// Building model history from session events: other agents' turns as context, tool
/// branches, balanced history cuts, and the configuration changes, opaque provider items and
/// pending tool results history carries.
pub mod history;
/// Typed identity primitives for app, user, session, and invocation.
pub mod identity;
mod input_digest;
/// Template-based instruction injection with session state interpolation.
pub mod instruction_template;
/// Auto-compaction during a run: its threshold, the token estimate, and the agents' hook.
pub mod intra_compaction;
/// Exclusive resource lanes: one tool call at a time on a resource every session shares.
pub mod lane;
/// Leases with fencing epochs: one owner of a named resource at a time.
pub mod lease;
/// Metering for every model call made on behalf of a run.
pub mod metering;
/// LLM trait, request/response types, and caching configuration.
pub mod model;
/// The process's one ONNX Runtime environment, shared by every crate that runs ONNX models.
#[cfg(feature = "ort")]
pub mod onnx;
mod own_task;
/// Tool execution policy: allow, deny, or require approval per call.
pub mod policy;
/// Post-condition checks: whether a governed action left the state its call expected.
pub mod post_condition;
/// Agent identity: agent identifiers, principals, and acting contexts.
pub mod principal;
pub mod queue_source;
/// Receipts: what each metered model call asked for, was served, used and cost, and where
/// receipts are stored.
pub mod receipt;
/// HTTP request context extracted by auth middleware.
pub mod request_context;
/// Provider-neutral per-request options: effort, tool choice, service tier, caching, end-user
/// identity, compaction, and a per-request model.
pub mod request_options;
/// Model-evaluated tool approval: a reviewer that decides held calls before a person.
pub mod review;
/// Durable runs: a queue of runs that workers claim under fenced leases.
pub mod run_store;
/// Schedules that enqueue durable runs, and the firing rule.
pub mod schedule;
/// Provider-aware JSON Schema normalization for tool declarations.
pub mod schema_adapter;
/// Thread-safe schema cache for tool parameter schemas.
pub mod schema_cache;
/// JSON Schema utility functions.
pub mod schema_utils;
/// Thread-safe shared state for parallel agent coordination.
pub mod shared_state;
/// One spend ledger for model calls and payments: reservations, limits, and committed spend.
pub mod spend;
/// User messages that reach a run while it runs: the run's inbox, the receipt and the
/// event marker.
pub mod steering;
/// Background sub-agents: the host contract, their status, the budget slice and tool
/// ceiling they run under, and the notice a parent receives.
pub mod subagent;
pub mod subject;
/// Tool trait, toolset, execution strategy, and registry.
pub mod tool;
/// Semaphore-based tool concurrency management.
pub mod tool_concurrency;
/// Function responses for tool calls that fail, are withheld, or carry undecodable arguments.
pub mod tool_response;
/// The model-turn journal: a paid model turn happens once, across retries and restarts.
pub mod turn_journal;
/// Content, Part, and multimodal data types.
pub mod types;
/// Vendor-neutral usage units and per-unit prices.
pub mod usage;
#[cfg(feature = "webhooks")]
pub mod webhook;
#[cfg(feature = "webhook-delivery")]
pub mod webhook_delivery;

pub use acting::{
    ActingConfig, PRINCIPAL_NOT_ALLOWED_CODE, SUBJECT_MISMATCH_CODE, StaticSubjectDelegation,
    SubjectDelegationPolicy, SubjectDelegationRequest, subject_mismatch_error,
};
pub use action_ledger::{
    ActionLedger, ActionOutcome, ActionRecord, InMemoryActionLedger, LedgerAnswer, LedgeredCall,
    NOT_RUN_PREFIX, OUTCOME_UNKNOWN_STATUS, begin_ledgered_call, held_call_ledger_key,
    interrupted_call_response, is_not_run, is_outcome_unknown, json_digest, not_run_text,
    outcome_unknown_response, record_outcome_unknown,
};
pub use agent::{
    Agent, AgentCapabilities, AgentInteractionMode, AgentKind, AgentProfile, AgentRelationshipKind,
    AgentTopology, AgentTopologyMember, AgentTopologyRelationship, AgentTransferDecision,
    AgentTransferRequest, EventStream, LATE_RESULT_NOT_SCREENED_CODE, ResolvedContext, ToolProfile,
    screen_user_input_with,
};
pub use agent_invoker::AgentInvoker;
pub use agent_loader::{AgentLoader, MultiAgentLoader, SingleAgentLoader};
pub use approval::{
    APPROVAL_REAPPLY_GRACE, ApprovalAction, ApprovalCall, ApprovalCursor, ApprovalDecision,
    ApprovalDelegation, ApprovalEventKind, ApprovalNotification, ApprovalNotifier, ApprovalPolicy,
    ApprovalRequest, ApprovalRequestQuery, ApprovalResolution, ApprovalRisk, ApprovalRoute,
    ApprovalRouter, ApprovalService, ApprovalState, ApprovalTick, ApproverDirectory,
    ApproverSelector, DEFAULT_APPROVAL_PAGE, DelegationScope, DelegationWindow, EscalationStep,
    ExpiryAction, InboxPage, InboxQuery, StoreApprovalService,
};
pub use budget::{
    BUDGET_LIMIT_KEY, BUDGET_RECORDED_KEY, BudgetExceeded, BudgetLimit, BudgetTracker, BudgetUsage,
    ModelCallMeter, RUN_SPEND_KEY, RunBudget, RunSpend, budget_exceeded_event,
    generate_with_budget, meter_stream,
};
pub use budget_tree::{
    BUDGET_CEILING_EXCEEDED_CODE, BudgetCeiling, BudgetCeilings, BudgetError, BudgetHold,
    BudgetHoldState, BudgetLedger, BudgetPath, BudgetWindow, Charge, InMemoryBudgetLedger,
    NodeUsage, ReconcileReport, SettledHold, SpendMirroredBudgetLedger, Statement, StatementLine,
    UnexplainedLine, next_hold_state, reconcile_holds, worst_case_micro_usd,
};
pub use callbacks::{
    AfterAgentCallback, AfterModelCallback, AfterToolCallback, AfterToolCallbackFull,
    BaseEventsSummarizer, BeforeAgentCallback, BeforeModelCallback, BeforeModelResult,
    BeforeToolCallback, CALLBACK_PANICKED_CODE, EventsCompactionConfig, GlobalInstructionProvider,
    HistoryProcessor, InstructionProvider, InvocationHooks, OnToolErrorCallback, guard_callback,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use computer::{
    ActuationOutput, BatchActuation, ComputerAction, ComputerActionKind, ComputerActuator,
    ExtraMouseButton, MouseButton, ScreenPoint, ScreenTarget, Screenshot, ScrollDirection,
};
pub use context::{
    Artifacts, BUILTIN_TOOL_ORIGIN, BackpressurePolicy, BatchCall, CallbackContext,
    IncludeContents, InvocationContext, MAX_STATE_KEY_LEN, Memory, MemoryEntry, ReadonlyContext,
    ReadonlyState, RunConfig, RunConfigBuilder, RuntimeToolset, STATIC_TOOL_ORIGIN, SecretRequest,
    SecretService, Session, State, StreamingMode, TASK_METADATA_KEY, ToolCallbackContext,
    ToolConcurrencyConfig, ToolConfirmationDecision, ToolConfirmationHandler,
    ToolConfirmationPolicy, ToolConfirmationRequest, ToolOrigin, ToolOutcome,
    tool_call_fingerprint, validate_state_key,
};
pub use credential::{
    AgentCredential, CredentialBroker, CredentialKind, CredentialSecret, IdentitySource,
    RevocationScope, ScopedToken, StaticIdentitySource, resource_indicator,
};
pub use decision::{Choice, ChoiceOption, Decider, Decision, PromptedDecisionModel, decide};
pub use decision_gate::{
    DECISION_GATE_INVALID_RULE_CODE, DEFAULT_DECISION_GATE_TIMEOUT, DecisionGate,
    DecisionModelGate, GateAdvice, GateCall, GateRule,
};
pub use decision_model::{
    Answer, AnswerStatus, ChoiceKey, Confidence, ConfidenceKind,
    DECISION_INVALID_PROBABILITIES_CODE, DECISION_INVALID_REQUEST_CODE, DECISION_PROFILE_CODE,
    DecisionModel, DecisionOptions, DecisionOutcome, DecisionProfile, DecisionRequest,
    DecisionResponse, NamedAnswer, NamedQuestion, PROBABILITY_TOLERANCE, QuestionKind, Readout,
    ScoreLevel, normalize_probabilities,
};
pub use decision_threshold::{
    InMemoryThresholdStore, ReliabilityBin, Threshold, ThresholdKey, ThresholdStore,
    ThresholdedDecisionModel, apply_thresholds,
};
pub use decision_turn::{
    DECISION_TURN_DIGEST_MISMATCH_CODE, DECISION_TURN_IN_FLIGHT_CODE,
    DECISION_TURN_INVALID_INPUT_CODE, DECISION_TURN_RECEIPTS_KEY, DECISION_TURN_REJECTED_CODE,
    DECISION_TURN_REPLAY_UNREADABLE_CODE, DECISION_TURN_TRUNCATED_CODE,
    DECISION_TURN_UNCERTAIN_CODE, DEFAULT_REPAIR_BUDGET, DecisionTurn, Receipted,
};
pub use effect::{EffectClass, UnknownEffectClass};
pub use error::{
    AdkError, ErrorCategory, ErrorComponent, ErrorDetails, ErrorDiagnostics, Result, RetryHint,
    UPSTREAM_EXCERPT_BYTES, json_error_summary, upstream_excerpt,
};
pub use event::{
    Event, EventActions, EventCompaction, KEY_PREFIX_APP, KEY_PREFIX_TEMP, KEY_PREFIX_USER,
    TOOL_PROGRESS_CALL_ID_KEY, TOOL_PROGRESS_STREAM_KEY, ToolCallView, ToolResultView,
    WorkflowPosition, event_belongs_to_branch,
};
pub use event_stream::EventTextDeltas;
pub use event_summarizer::LlmEventSummarizer;
pub use evidence::{ArtifactLocator, Evidence, ImageEvidence};
pub use governance::{
    ApprovalScope, ApprovalStore, BUILTIN_TOOLS_WITHHELD_KEY, BuiltinToolGovernor,
    BuiltinToolWithholding, CONFIRMATION_PENDING_STATUS, CallFacts, ConfirmationSource,
    DEFAULT_TOOL_CONFIRMATION_TIMEOUT, DRAW_TOOL_NAMES, GOVERNANCE_FROZEN_CODE,
    GOVERNANCE_STALE_CODE, GovernanceControl, GovernanceMirrorConfig, GovernanceWatch,
    GovernedCall, HELD_WINDOW_FIELD, HeldToolCall, InMemoryApprovalStore, NOT_NOW_RETRIES,
    NOT_NOW_WAIT_LIMIT, PendingApproval, REQUESTED_CALL_ID_PREFIX, REQUESTED_CALL_METADATA_KEY,
    RequestedCall, RequestedCallSeal, RequestedVia, RequestedViaKind, SealedCall, StandingGrant,
    ToolApproval, ToolAuthorization, ToolCallScreen, ToolGate, ToolGateOutcome,
    WithheldBuiltinTool, authorize_tool_call, authorize_tool_call_outcome,
    builtin_tool_configuration, confirm_tool_call, confirmation_decision_available,
    confirmation_pending_response, confirmation_pending_response_until, escape_closing_tag,
    held_call_compaction_limit, held_call_window, held_tool_calls, is_confirmation_pending,
    record_standing_grant, supersede_pending_responses, untrusted_block, withdraw_held_call,
    workflow_resume_positions,
};
pub use governance_state::{
    GovernanceScope, GovernanceState, GovernanceStateStore, InMemoryGovernanceStateStore,
};
pub use grounding::{GroundingSource, bind_markdown_citations, record_grounding_sources};
pub use history::{ConfigChange, OpaqueItem, PendingToolResult, ToolSetChange};
pub use identity::{
    AdkIdentity, AppName, ExecutionIdentity, IdentityError, InvocationId, SessionId, UserId,
};
pub use instruction_template::inject_session_state;
pub use intra_compaction::{
    CompactedHistory, CompactionTrigger, HistoryCompactionRequest, HistoryCompactor,
    IntraCompactionConfig, NativeCompactionRequest,
};
pub use lane::{
    LaneEvent, LanePermit, LaneRegistry, LaneState, ResourceLanes, TOOL_LANE_KEY, carry_held_lanes,
    take_resource_lane, wait_while_task_paused,
};
pub use lease::{InMemoryLeaseStore, Lease, LeaseStore};
pub use metering::{
    LlmSpendEstimate, MeteredLlm, MeteredUsage, ModelCallScope, ModelSpendHold,
    UNBOUNDED_HOLD_MICRO_USD, UsageCall, UsageHold, generate_metered, meter_usage,
    vendor_for_model,
};
pub use model::{
    BuiltinToolUse, CacheCapable, CitationMetadata, CitationSource, ContextCacheConfig, Effort,
    FinishReason, GenerateContentConfig, Llm, LlmRequest, LlmResponse, LlmResponseStream,
    ToolDeclarations, ToolDeclarationsIter, ToolDeclarationsKeys, ToolDeclarationsValues,
    UsageMetadata, nullable_count,
};
pub use model::{
    DataDestination, DataLocality, NativeCompaction, NativeWebSearch, NativeWebSearchTool,
};
#[doc(hidden)]
pub use own_task::run_on_own_task;
pub use policy::{
    ArgPredicate, DeclarativePolicy, DeclarativePolicyBuilder, PolicyCall, PolicyDecision,
    PolicyRule, PolicyVerdict, StrictestPolicy, ToolPolicy, ToolPolicyRequest,
};
pub use post_condition::{
    DEFAULT_POST_CONDITION_TIMEOUT, DecisionPostCondition, POST_CONDITION_UNMET_CODE,
    PostCondition, PostConditionCheck, PostConditionOutcome, UnconfirmedCall, perform_checked,
    verify_post_condition,
};
pub use principal::{
    ActingContext, AgentId, AgentPrincipal, PrincipalError, SubjectKind, SubjectRef,
};
pub use queue_source::{
    InMemoryQueueSource, IngressReport, QueueIngress, QueueMessage, QueueSource,
};
pub use receipt::{InMemoryReceiptSink, ModalityUsage, ProviderEcho, Receipt, ReceiptSink};
pub use request_context::RequestContext;
pub use request_options::{
    CachePolicy, CacheTtl, CompactionPolicy, EffortLevel, EffortPolicy, EndUser, EndUserIdentity,
    REQUEST_OPTIONS_INVALID_CODE, RequestOptions, ServiceTier, ToolChoice,
};
pub use review::{
    DEFAULT_REVIEW_TIMEOUT, MODEL_REVIEWER_PREFIX, ModelApprover, REVIEW_SOURCE, ReviewScope,
    ReviewVerdict, ToolReview, ToolReviewer,
};
pub use run_store::{
    ClaimedRun, DurableRunStore, Enqueued, InMemoryRunStore, NewRun, OnConflict, RetryBackoff,
    RunCheckpointRef, RunFilter, RunOutcome, RunRecord, RunState,
};
pub use schedule::{
    FirePlan, InMemoryScheduleStore, Jitter, MissedFirePolicy, Schedule, ScheduleSpec,
    ScheduleStore, firing_idempotency_key, manual_idempotency_key, plan_fires,
};
pub use schema_adapter::{GenericSchemaAdapter, SchemaAdapter};
pub use schema_cache::SchemaCache;
pub use shared_state::{SharedState, SharedStateError};
pub use spend::{
    DEFAULT_RESERVATION_TTL, InMemorySpendLedger, ReservationId, SPEND_LIMIT_EXCEEDED_CODE,
    SpendError, SpendKey, SpendLedger, SpendLimit, SpendLimits, SpendPeriod, usd_to_micro_usd,
};
pub use steering::{
    STEER_INVALID_MESSAGE_CODE, STEER_NO_ACTIVE_RUN_CODE, SteerOutcome, SteerReceipt,
    SteeringInbox, SteeringMarker, SteeringMessage, validate_steering_message,
};
pub use subagent::{
    FollowUp, RunLimits, SubagentHost, SubagentLaunch, SubagentMode, SubagentParent,
    SubagentRecord, SubagentRequest, SubagentScope, SubagentStart, SubagentStatus, SubagentTarget,
    ToolCeiling,
};
pub use tool::{
    BatchGroup, CallIntent, DUPLICATE_TOOL_NAME_CODE, RetryBudget, Tool, ToolContext, ToolEffect,
    ToolExecutionStrategy, ToolPredicate, ToolRegistry, Toolset, ValidationMode,
    ensure_unique_tool_names, tool_may_overlap,
};
pub use tool_concurrency::{ConcurrencyPermit, ToolConcurrencyManager};
pub use tool_response::{
    INVALID_TOOL_ARGUMENTS_KEY, RESULT_WITHHELD_STATUS, TOOL_ERROR_MESSAGE_LIMIT,
    TOOL_INVALID_ARGUMENTS_CODE, TOOL_PERMISSION_DENIED_CODE, TOOL_RESULT_ERROR_CATEGORY_KEY,
    TOOL_RESULT_ERROR_CODE_KEY, TOOL_RESULT_STATUS_KEY, ToolResultScreen, ToolResultStatus,
    invalid_tool_arguments, invalid_tool_arguments_reason, result_blocked_response,
    result_withheld_response, screen_tool_result, tool_error_response,
};
pub use turn_journal::{
    DEFAULT_TURN_LEASE, InMemoryTurnJournal, TurnClaim, TurnJournal, TurnKey, TurnOutcome,
    TurnRecord,
};
pub use types::{
    BlobResourceContents, Content, EmbeddedResource, FileDataPart, FunctionResponseData,
    GENERATED_CALL_ID_PREFIX, InlineDataPart, MAX_INLINE_DATA_SIZE, Part, TextResourceContents,
};
pub use url::Url;
pub use usage::{UnitRate, UsageUnit, UsageVector};

// Re-export async_trait so the #[tool] macro's generated code can reference it
// via adk_tool::async_trait (adk_tool re-exports from adk_core).
pub use async_trait::async_trait;

/// Enforces the explicit cryptographic provider process-wide.
/// This bypasses any inert 'ring' code lingering in deep dependencies.
///
/// Because we lack a monolithic main() function, we use lazy evaluation
/// to guarantee that aws-lc-rs is installed globally the millisecond
/// an adk-rust consumer attempts to use the network.
pub fn ensure_crypto_provider() {
    #[cfg(feature = "rustls")]
    {
        static CRYPTO_INIT: std::sync::Once = std::sync::Once::new();
        CRYPTO_INIT.call_once(|| {
            // We ignore the Result. If the parent application has already
            // deliberately installed a provider, we respect their sovereign choice.
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        });
    }
}
