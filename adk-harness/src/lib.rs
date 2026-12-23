//! # adk-harness
//!
//! The governed, durable harness agent of ADK-Rust (spec 3.1,
//! `docs/design/spec-3.1-harness-agent.md`).
//!
//! A harness is the ready-made agent a developer runs first: file and shell tools, a
//! planning loop, skills, approvals and resumable sessions. `adk-harness` builds it as
//! configuration and policy over an `LlmAgent` (spec 3.1 §6 D-1): every tool call passes
//! the governed path, where [`HarnessPolicy`] applies the session's [`HarnessMode`] and the
//! subject's [`StandingRule`]s.
//!
//! | Item | Spec |
//! |---|---|
//! | [`HarnessAgentBuilder`], [`HarnessAgent`], [`Harness`] | §7.2, §7.3 |
//! | [`HarnessConfig`] (`.adk/harness.toml`) | §8.3 |
//! | [`HarnessMode`], [`ModeStore`], [`ExitPlanModeTool`] | §7.4 |
//! | [`StandingRule`], [`StandingRuleStore`], [`PromptingConfirmationHandler`] | §7.5 |
//! | [`HarnessPolicy`], [`ToolKind`], [`MODE_TABLE`] | §7.4, §9 |
//! | [`TodoList`], [`WriteTodosTool`], [`UpdateTodoTool`] | §7.6 |
//! | [`InstructionsConfig`], [`ProjectInstructions`], [`WorkspaceTrustStore`] | §7.7 |
//! | `SkillsConfig` (feature `skills`) | §7.8 |
//! | [`ShellIsolation`], [`HarnessBashTool`], [`ShellLedger`]; `ContainerBashTool`, `ContainerConfig` (feature `docker`); `RemoteShellConfig`, the remote sandbox shell over any `SandboxClient` (feature `remote-shell`) | §7.9 |
//! | `SpendReport`, `LoopGuard`, `harness.*` span attributes (feature `observe`) | §7.13 |
//! | `RbacMap`, `ShellCredential`, `EphemeralAuditLog` (feature `auth`) | §7.14 |
//! | `MemoryConfig`, `FileMemory`, `memory_*` tools (feature `memory`) | §7.15 |
//! | `MemberSpec`, `HarnessTeam` (feature `team`) | §7.10 |
//! | `PlanGraphs`, `compile_plan` (feature `graph`), [`GoalSpec`], [`GoalStore`], [`UntilCheckAgent`] | §7.11 |
//! | `MemoryFact`, `FactStore`, `FactIndex`, `LongTermMemoryConfig`, `memory_search`, `memory_remember` (feature `memory`) | §7.15.2 |
//! | `ConsolidationConfig`, `ConsolidationRequest`, `ConsolidationRecord`, `undo_consolidation`, `Harness::{distill_sessions, consolidate_memory}` (feature `memory`) | spec 3.2 §7.5, §10 HK2 |
//! | `hooks::HookSpec`, `hooks::HookSet`, `hooks::HookRunner` (feature `hooks`) | §7.22 |
//! | `packs::managed::{HarnessDef, HarnessResolver}` (feature `managed`) | §7.18 |
//! | [`coding::CodingAgent`] | §7.19 |
//! | [`Preset`], [`personal::PersonalAgent`], [`personal::PersonalWorkspace`], [`personal::PersonalSettings`] | spec 3.3 §10 H1 |
//! | [`take_over::TakeOver`], [`take_over::TakeOverRequest`], [`take_over::TakeOverAnswer`] | spec 3.3 §8.2, §10 H2 |
//! | [`WebConfig`], [`UrlProvenance`], [`SearchProvider`], [`ProviderWebTools`], [`WebSearchPath`], `web_fetch`, `web_search`, `SearxngSearch`, `DeepSeekSearch` (feature `web`) | §7.20 |
//! | [`McpInteractionConfig`], `HarnessElicitationHandler`, `HarnessSamplingHandler`, `mcp_*_resource` (feature `mcp`) | §7.21 |
//! | [`EffortPolicy`], [`Effort`] | §7.23 |
//! | `encrypted::{StoreKeySource, StoreKeyring, StoreEnvelope, StoreRotation}` (feature `encrypted`) | §7.12 |
//! | `packs::payments::{PaymentsPack, PaymentMandate}` (feature `payments`) | §7.16 |
//! | `packs::browser::BrowserPack` (feature `browser`) | §7.24 |
//! | `packs::computer_use::ComputerUsePack` (feature `computer-use`) | §7.24 |
//! | `packs::computer_use::PreviewedPlan`, `ScreenPlanPrompt`, `ScreenPlanAnswer` (feature `computer-use`) | spec 3.7 Q8 |
//! | `HeldScreenPlan`, `Harness::{held_screen_plan, decide_held_screen_plan}` (feature `computer-use`): a plan decided from a surface's card | spec 3.7 Q8 |
//! | `packs::voice::{VoiceSurface, VoiceConfig, VoiceEvent, SpokenDecision}` (feature `voice`) | §7.17 |
//! | `website::*`, `Preset::Website` (feature `website`) | spec 3.5 §7.1, §7.3, §7.10, §7.11, §7.18 |
//! | [`snapshot::Snapshots`], [`SnapshotConfig`], [`RewindTarget`], [`RewindPlan`], [`RewindReport`], `Harness::{rewind_plan, rewind, redo_plan, rewind_turns, snapshot_now}` | §7.27 |
//! | `VoiceSurface::with_parked_processes`, `ParkedProcess` (features `voice` and `kernel`) | spec 3.2 §7.11 |
//!
//! # Example
//!
//! ```rust,ignore
//! use std::sync::Arc;
//! use adk_harness::{HarnessAgent, HarnessMode, Workspace};
//!
//! let harness = HarnessAgent::builder("harness")
//!     .model(model)
//!     .workspace(Workspace::new(".").allow_bash(true))
//!     .mode(HarnessMode::Ask)
//!     .prompter(Arc::new(my_terminal_prompter))
//!     .build()?
//!     .into_harness("adk-rust", sessions)?;
//! let session = harness.open_session(&user, None).await?;
//! let events = harness.send(&user, &session, "make the failing test pass").await?;
//! ```
//!
//! ## Stability
//!
//! Beta — new in 3.0.0, and its team, plan-graph, goal and pack layers are still taking shape in
//! use. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

#![warn(missing_docs)]

#[cfg(feature = "acp-server")]
mod acp;
mod agent;
#[cfg(feature = "kernel")]
mod agents;
mod audit;
mod builder;
#[cfg(feature = "graph")]
mod checkpoint;
mod config;
mod edits;
#[cfg(feature = "encrypted")]
pub mod encrypted;
#[cfg(feature = "memory")]
mod facts;
mod fsutil;
mod goal;
mod goal_stall;
#[cfg(feature = "runner")]
mod harness;
#[cfg(feature = "auth")]
mod identity;
mod instructions;
#[cfg(feature = "kernel")]
mod kernel;
mod ledger;
mod manifest;
pub mod mcp;
#[cfg(feature = "memory")]
mod memory;
#[cfg(all(test, any(feature = "memory", feature = "mcp", feature = "web")))]
mod metered_wrappers;
mod mode;
#[cfg(feature = "observe")]
mod observe;
pub mod packs;
#[cfg(feature = "kernel")]
mod partition;
#[cfg(feature = "graph")]
mod plan_graph;
mod policy;
mod posture;
mod prompt;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "redis"))]
mod read_records;
mod run_context;
mod shell;
#[cfg(feature = "skills")]
mod skills;
pub mod snapshot;
pub mod take_over;
#[cfg(feature = "team")]
mod team;
mod tools;
mod toolset;
pub mod web;
#[cfg(feature = "website")]
pub mod website;
#[cfg(test)]
mod wrapper_conformance;

pub mod approvals;
#[path = "presets/coding.rs"]
pub mod coding;
pub mod conformance;
#[cfg(feature = "hooks")]
pub mod hooks;
#[path = "presets/personal.rs"]
pub mod personal;
#[path = "presets/preset.rs"]
mod preset;

/// The directory the harness works in, re-exported so a harness needs no direct
/// `adk-devtools` dependency.
pub use adk_devtools::Workspace;
pub use agent::{HARNESS_UNGOVERNED_CODE, HarnessAgent, HarnessInfo, HarnessLayer, HarnessRuntime};
#[cfg(all(feature = "kernel", feature = "web"))]
pub use agents::screen_agent_definition;
#[cfg(feature = "kernel")]
pub use agents::{
    AGENT_SESSION_CODE, AGENT_STATE_KEY, AddedAgent, PRIMARY_AGENT_STAMP, PROPOSE_AGENT,
    PinnedOnlyRules, assess_agent, copy_rule_to, suggester_ceiling,
};
#[cfg(feature = "postgres")]
pub use approvals::PostgresStandingRuleStore;
#[cfg(feature = "redis")]
pub use approvals::RedisStandingRuleStore;
#[cfg(feature = "sqlite")]
pub use approvals::SqliteStandingRuleStore;
pub use approvals::{
    ApprovalPrompt, ApprovalPrompter, ArgSpec, DEFAULT_PROMPTS_PER_TURN, FileStandingRuleStore,
    InMemoryStandingRuleStore, OriginPin, PromptAnswer, PromptingConfirmationHandler,
    RENDERED_CALL_MAX_BYTES, RenderedCall, RuleHit, RuleOwner, RulePredicate, RuleScope,
    RuleSuggestion, SHELL_PREFIX_SUGGESTION_DENYLIST, StandingDecision, StandingRule,
    StandingRuleStore, SuggestedScope, escape_control,
};
pub use approvals::{
    CHANGE_SET_MAX_BYTES, ChangeSet, ChangeSetAnswer, ChangeSetCall, ChangeSetFile,
    ChangeSetPrompt, RenderedChangeSet,
};
#[cfg(all(feature = "computer-use", feature = "runner"))]
pub use approvals::{HeldPlanState, HeldScreenPlan};
#[cfg(feature = "computer-use")]
pub use approvals::{
    RenderedScreenPlan, SCREEN_PLAN_MAX_BYTES, ScreenPlanAnswer, ScreenPlanPrompt,
};
#[cfg(feature = "observe")]
pub use builder::LoopGuard;
pub use builder::{HarnessAgentBuilder, Pack};
#[cfg(all(feature = "graph", feature = "encrypted"))]
pub use checkpoint::SealedCheckpointer;
#[cfg(feature = "graph")]
pub use checkpoint::checkpointer_from_url;
pub use config::{HARNESS_CONFIG_FILE, HarnessConfig};
pub use edits::PREFERRED_MULTI_FILE_EDIT;
#[cfg(all(feature = "memory", feature = "postgres"))]
pub use facts::PostgresFactStore;
#[cfg(any(feature = "memory-embeddings", feature = "memory-embeddings-local"))]
pub use facts::RagEmbedder;
#[cfg(all(feature = "memory", feature = "sqlite"))]
pub use facts::SqliteFactStore;
#[cfg(feature = "memory")]
pub use facts::{
    BesideKnown, CONSOLIDATION_CLUSTER_SCORE, ChangeReason, ConsolidationConfig,
    ConsolidationRecord, ConsolidationRequest, ConsolidationUndo, FactChange, SessionDistillation,
    find_consolidation, undo_consolidation,
};
#[cfg(feature = "memory")]
pub use facts::{
    FACT_AUTHOR_PREFIX, FACT_TEXT_MAX_CHARS, FactEmbedding, FactFilter, FactIndex, FactKind,
    FactProjects, FactScope, FactSource, FactStatus, FactStore, FileFactStore, InMemoryFactStore,
    LocalFactIndex, LongTermMemoryConfig, MemoryFact, MemoryServiceIndex, Provenance, fact_digest,
    redact_fact_text,
};
#[cfg(all(feature = "memory", feature = "kernel"))]
pub use facts::{HarnessConsolidator, HarnessObservations, SessionStateFilter};
pub use fsutil::redact_store_url;
#[cfg(feature = "graph")]
pub use goal::GoalEngine;
#[cfg(feature = "sqlite")]
pub use goal::SqliteGoalStore;
pub use goal::{
    DEFAULT_CHECK_TIMEOUT, DEFAULT_GOAL_ITERATIONS, GOAL_QUEUE, GOAL_STALL_WINDOW, GOAL_STATE_KEY,
    GOAL_TARGET, GoalRecord, GoalRubric, GoalSpec, GoalState, GoalStatus, GoalStore,
    InMemoryGoalStore, UNTIL_CHECK_AGENT, UntilCheckAgent,
};
#[cfg(feature = "runner")]
pub use harness::{CANCELLED_BY_MODE_CHANGE_STATUS, CloseReport, Harness, HarnessDecision};
#[cfg(feature = "auth")]
pub use identity::{EphemeralAuditLog, HARNESS_AUDIT_REQUIRED_CODE, RbacMap, ShellCredential};
pub use instructions::{
    FALLBACK_INSTRUCTION_FILES, FileWorkspaceTrustStore, InMemoryWorkspaceTrustStore,
    InstructionFile, InstructionScope, InstructionsConfig, ProjectInstructions, TrustDecision,
    WorkspaceTrust, WorkspaceTrustStore,
};
#[cfg(feature = "kernel")]
pub use kernel::{DriverClasses, HarnessRulePins, driver_tool_kind};
pub use manifest::{
    ClassEntry, CommandEntry, CommandKind, HARNESS_BLOCK_MAX_BYTES, HARNESS_HELP_MAX_BYTES,
    HarnessManifest, KernelEntry, LanguageEntry, MemberEntry, MemoryEntry, ModeDecision, PackEntry,
    PackState, SafetyEntry, SurfaceManifest,
};
pub use mcp::McpInteractionConfig;
#[cfg(feature = "mcp")]
pub use mcp::{
    HarnessElicitationHandler, HarnessSamplingHandler, McpInteractionRuntime, McpServerSet,
    RESOURCE_TEXT_MAX, defaults_of, render_form, validate_answer,
};
#[cfg(feature = "memory")]
pub use memory::{
    FileMemory, MEMORY_INDEX_FILE, MEMORY_INDEX_MARKER, MemoryChange, MemoryConfig, MemoryLayout,
    MemoryLimits, MemoryTopic, MemoryWritePolicy, project_slug,
};
#[cfg(feature = "postgres")]
pub use mode::PostgresModeStore;
#[cfg(feature = "redis")]
pub use mode::RedisModeStore;
#[cfg(feature = "sqlite")]
pub use mode::SqliteModeStore;
pub use mode::{
    FileModeStore, HarnessMode, InMemoryModeStore, MODE_STATE_KEY, ModeChange, ModeRecord,
    ModeSource, ModeStore,
};
#[cfg(feature = "observe")]
pub use observe::{
    ATTR_GOAL_ITERATION, ATTR_ISOLATION, ATTR_MEMBER, ATTR_MODE, ATTR_RULE_ID, ATTR_TOOL_KIND,
    LOOP_DETECTED_CODE, SpendEntry, SpendReport, TurnTokens, goal_iteration_span, isolation_label,
    member_span, run_span, tool_kind_label,
};
#[cfg(feature = "browser")]
pub use packs::browser::{
    BROWSER_ACTION_TOOLS, BROWSER_HISTORY_TOOLS, BROWSER_NAVIGATION_TOOLS, BROWSER_READ_TOOLS,
    BrowserPack,
};
#[cfg(feature = "computer-use")]
pub use packs::computer_use::{COMPUTER_USE_TOOL_NAMES, ComputerUsePack};
#[cfg(feature = "payments")]
pub use packs::payments::{PAYMENT_AUDIT_ACTION, PAYMENT_TOOL_NAMES, PaymentMandate, PaymentsPack};
#[cfg(all(feature = "voice", feature = "kernel"))]
pub use packs::voice::ParkedProcess;
#[cfg(feature = "voice")]
pub use packs::voice::{
    DecisionSource, SpokenDecision, VOICE_AUDIT_DECIDED, VOICE_AUDIT_HELD, VOICE_AUDIT_REFUSED,
    VOICE_AUDIT_RESUMED, VOICE_FROZEN_CODE, VOICE_NOT_PARKED_CODE, VoiceConfig, VoiceEvent,
    VoiceSurface, parse_spoken_decision,
};
#[cfg(feature = "kernel")]
pub use partition::{
    CrossingAnswer, CrossingPrompt, PARTITION_MEMORY_REMEMBER, PARTITION_MEMORY_SEARCH,
    PARTITION_SESSION_CODE, PARTITION_STATE_KEY, partition_target,
};
#[cfg(feature = "graph")]
pub use plan_graph::{
    ActivePlan, PLAN_GATE_TOOL, PlanGraphShape, PlanGraphs, PlanRunStatus, compile_plan,
    plan_review_node, plan_step_node,
};
pub use policy::{CallClasses, OriginClasses};
pub use policy::{
    HARNESS_POLICY_REF, HarnessPolicy, Isolation, MODE_TABLE, ModeCell, PolicySwitches,
    TableDecision, TableRow, ToolClassRegistry, ToolKind, apply_rule, decision_cell,
    has_harness_layer,
};
pub use posture::{Effort, EffortPolicy};
pub use preset::Preset;
pub use prompt::HARNESS_SYSTEM_PROMPT;
#[cfg(feature = "postgres")]
pub use read_records::PostgresReadRecords;
#[cfg(feature = "redis")]
pub use read_records::RedisReadRecords;
#[cfg(feature = "sqlite")]
pub use read_records::SqliteReadRecords;
#[cfg(any(feature = "docker", feature = "remote-shell"))]
pub use shell::ContainerBashTool;
#[cfg(feature = "remote-shell")]
pub use shell::RemoteShellConfig;
#[cfg(feature = "sqlite")]
pub use shell::SqliteShellLedger;
#[cfg(feature = "sqlite")]
pub use shell::SqliteShellPidRegistry;
pub use shell::{AUTO_ALLOW_UNAVAILABLE_CODE, SANDBOX_PROTECTED_PATHS};
pub use shell::{
    BackgroundShellConfig, InMemoryShellPidRegistry, MAX_UNATTENDED_SHELL_LIFETIME, SHELL_KILL,
    SHELL_OUTPUT, ShellInfo, ShellKillCause, ShellKillTool, ShellOutputTool, ShellOutputs,
    ShellPidRecord, ShellPidRegistry, ShellStatus, ShellSupervisor, reap_orphaned_shells,
};
#[cfg(feature = "docker")]
pub use shell::{ContainerConfig, DEFAULT_CONTAINER_IMAGE};
pub use shell::{
    InMemoryShellLedger, IsolationStatus, SANDBOX_UNAVAILABLE_CODE, ShellConfig, ShellIsolation,
    ShellLedger, ShellLedgerEntry,
};
#[cfg(feature = "sandbox")]
pub use shell::{OsSandboxConfig, SandboxAccess, SandboxLauncher};
#[cfg(feature = "skills")]
pub use skills::{SkillsConfig, SkillsMode};
pub use snapshot::{RewindPlan, RewindReport, RewindTarget, SnapshotConfig};
#[cfg(feature = "team")]
pub use team::{
    HarnessTeam, MEMBER_CIRCUIT_BREAKER, MEMBER_MAX_ITERATIONS, MEMBER_TIMEOUT, MemberKind,
    MemberSpec, MemberTools, harness_team_policy,
};
pub use tools::{
    ExitPlanModeTool, GOVERNANCE_POLL_INTERVAL, HARNESS_HELP, HarnessBashTool, HarnessHelpTool,
    MAX_TODO_CHARS, MAX_TODO_ITEMS, PLAN_STATE_KEY, PlanGate, PlanStep, TODOS_STATE_KEY, TodoItem,
    TodoList, TodoStatus, UpdateTodoTool, WriteTodosTool,
};
#[cfg(feature = "mcp")]
pub use tools::{McpListResourcesTool, McpReadResourceTool};
#[cfg(feature = "memory")]
pub use tools::{MemoryDeleteTool, MemoryReadTool, MemoryWriteTool};
#[cfg(feature = "memory")]
pub use tools::{MemoryRememberTool, MemorySearchTool};
#[cfg(feature = "web")]
pub use tools::{WEB_TURN_CAP_CODE, WebFetchTool, WebSearchTool};
pub use toolset::HarnessToolset;
pub use web::WebSearchPath;
#[cfg(feature = "web")]
pub use web::{DeepSeekSearch, SearxngSearch};
pub use web::{
    ProviderWebTools, SearchDomains, SearchHit, SearchProvider, UrlProvenance, WebConfig,
};
