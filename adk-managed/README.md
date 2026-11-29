# adk-managed

Managed agent runtime for ADK-Rust — a provider-neutral agent execution engine with
checkpointing, event replay, durable runs, and a supervised session loop.

> **Note:** sessions survive process loss when the runtime is given durable stores:
> a `ManagedStateStore` that reports `CrashDurable`, and durable run and approval stores. The
> defaults are in memory and say so: `DefaultManagedAgentRuntime::durability()` reports
> `ProcessLocal`.

[![Crates.io](https://img.shields.io/crates/v/adk-managed.svg)](https://crates.io/crates/adk-managed)
[![Documentation](https://docs.rs/adk-managed/badge.svg)](https://docs.rs/adk-managed)
[![License](https://img.shields.io/crates/l/adk-managed.svg)](../LICENSE)

> **Stability:** Experimental — its API may change in any release, so pin an exact version. See
> [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

## Overview

`adk-managed` provides the `ManagedAgentRuntime` trait and its default implementation. It takes a declarative `ManagedAgentDef`, builds a runnable agent, and operates it as a resumable, event-streaming background session. Every turn runs under a run in a `DurableRunStore`; a turn that waits on the client parks its run, and the answer resumes it on any runtime instance over the same stores. The runtime composes existing shipping components behind a unified lifecycle trait.

This is the execution engine inside a managed agent service. It is a **library**, not a service — the platform hosts it.

## Key Capabilities

- **Provider-neutral**: Identical event sequences regardless of LLM provider (Gemini, OpenAI, Anthropic, Ollama, OpenAI-compatible)
- **Checkpointed sessions**: Every event is written to the `ManagedStateStore` before it is broadcast
- **Resumable across processes**: A runtime instance rebuilds a stored session — agent definition, owner, events, sequence, pending calls — the first time it is named
- **Event streaming**: Uniform `SessionEvent` stream with monotonic sequence numbers and SSE replay support
- **Parked tool calls**: Custom tool calls and tool confirmations end the turn with `requires_action` and park its durable run until answered or expired
- **Model resolution**: `DefaultModelResolver` builds Gemini, OpenAI, Anthropic, Ollama, and OpenAI-compatible models under provider features
- **Agent resolution**: an `AgentResolver` set with `with_agent_resolver` builds definitions before `build_agent`, on `create` and on every rebuild; `adk-harness`'s `HarnessResolver` builds a harness from a `HarnessDef` this way
- **Confined built-in tools**: `bash` and `code_execution` run under the platform's OS sandbox in a workspace of the session's own, and are refused where no sandbox runs; `filesystem` stays inside that workspace
- **Governed turns**: every turn's `Runner` shares the operator's `GovernanceControl`, `ToolPolicy` and action ledger, so a freeze stops managed turns
- **Composable**: Injected services (sessions, sandbox, memory) — no platform dependencies
- **Additive**: Feature-gated; existing `Runner`/`LlmAgent` unchanged when feature is off

## Architecture

```text
┌─────────────────────────────────────────────────────────────┐
│              Platform layer (the hosting service)            │
│    HTTP Routes │ Auth │ Billing │ Multi-tenancy              │
└──────────────────────────┬──────────────────────────────────┘
                           │ Rust trait calls (in-process)
                           ▼
┌─────────────────────────────────────────────────────────────┐
│            Runtime Layer (adk-managed — this crate)          │
│                                                             │
│  ManagedAgentRuntime trait + DefaultManagedAgentRuntime      │
│  ───────────────────────────────────────────────────        │
│  • Builds runnable agents from ManagedAgentDef              │
│  • Runs supervised session loop on durable runs             │
│  • Emits provider-neutral SessionEvent stream               │
│  • Parks custom tool calls and confirmations, interrupts   │
│  • Resolves ModelRef → Arc<dyn Llm>                         │
│                                                             │
│  Composes existing crates:                                  │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐ ┌────────────┐    │
│  │adk-runner│ │adk-session│ │adk-model │ │adk-tool    │    │
│  └──────────┘ └──────────┘ └──────────┘ └────────────┘    │
└─────────────────────────────────────────────────────────────┘
```

## Quick Start

Add to your `Cargo.toml`:

```toml
[dependencies]
adk-managed = "3.0.0"
adk-session = "3.0.0"
adk-core = "3.0.0"
tokio = { version = "1", features = ["full"] }
futures = "0.3"
async-trait = "0.1"
```

Or via the umbrella crate:

```toml
[dependencies]
adk-rust = { version = "3.0.0", features = ["managed-runtime"] }
```

### Minimal Example

```rust
use std::sync::Arc;

use adk_managed::{
    DefaultManagedAgentRuntime, ManagedAgentRuntime, ManagedOwner, ModelResolver,
    ScriptedLlm, ScriptedTurn,
    resolver::ResolverResult,
    types::{ContentBlock, ManagedAgentDef, ModelRef, SessionEvent, UserEvent},
};
use adk_session::InMemorySessionService;
use async_trait::async_trait;
use futures::StreamExt;

// A resolver that returns a scripted LLM (no API key needed)
struct MockResolver { llm: Arc<dyn adk_core::Llm> }

#[async_trait]
impl ModelResolver for MockResolver {
    async fn resolve(&self, _: &ModelRef) -> ResolverResult<Arc<dyn adk_core::Llm>> {
        Ok(self.llm.clone())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Create a scripted LLM (deterministic, offline, $0)
    let llm = Arc::new(ScriptedLlm::new("test-model", vec![
        ScriptedTurn { text: Some("Hello!".into()), tool_calls: vec![] },
    ]));

    // 2. Build the runtime
    let runtime = DefaultManagedAgentRuntime::new(
        Arc::new(MockResolver { llm }),
        Arc::new(InMemorySessionService::new()),
    );

    // 3. Create an agent from a declarative definition
    let def = ManagedAgentDef::new("my-agent", ModelRef::Shorthand("test-model".into()))
        .with_system("You are helpful.");
    let agent = runtime.create(def).await?;

    // 4. Start a session for its owner (initial status: Queued)
    let owner = ManagedOwner::new("my-app", "user-1")?;
    let session = runtime.start_session(&agent, &owner, None).await?;

    // 5. Subscribe to events and send a message
    let mut stream = runtime.stream_events(&session, None).await?;
    runtime.send_event(&session, UserEvent::Message {
        content: vec![ContentBlock::Text { text: "Hi!".into() }],
    }).await?;

    // 6. Collect events: status.running → agent.message → status.idle
    while let Some(event) = stream.next().await {
        println!("{event:?}");
        if matches!(event, SessionEvent::StatusIdle { .. }) {
            break;
        }
    }
    Ok(())
}
```

## Core Types

### ManagedAgentRuntime Trait

The central async trait defining the full agent lifecycle:

| Method | Description |
|--------|-------------|
| `create(def)` | Register an agent definition → `AgentHandle` |
| `start_session(agent, owner, env?)` | Start a new session (initial status: `Queued`) |
| `send_event(session, event)` | Send a `UserEvent` to the session loop |
| `stream_events(session, from_seq?)` | Subscribe to `SessionEvent` stream |
| `interrupt(session)` | Stop at next boundary, emit `status.idle` |
| `pause(session)` | Checkpoint and pause processing |
| `resume(session)` | Resume from pause or process restart |
| `status(session)` | Query current `SessionStatus` |
| `archive(session)` | Terminal state (data retained for read) |
| `delete_session(session)` | Remove session and its data |

### ManagedAgentDef

Declarative agent definition with a builder API:

```rust
use adk_managed::types::{ManagedAgentDef, ModelRef, ToolConfig};

fn main() {
    let def = ManagedAgentDef::new("my-agent", ModelRef::Shorthand("gemini-3.8-flash".into()))
        .with_system("You are a helpful assistant.")
        .with_description("Research agent with web search")
        .with_tools(vec![ToolConfig::WebSearch {}]);
    assert_eq!(def.name, "my-agent");
}
```

### SessionEvent (Agent → Client)

Provider-neutral event stream with monotonic `seq`:

| Type | Description |
|------|-------------|
| `agent.message` | Assistant text content |
| `agent.tool_use` | Built-in tool invocation (server-side) |
| `agent.custom_tool_use` | Client-executed custom tool; the turn ends with `requires_action` |
| `agent.mcp_tool_use` | MCP tool invocation |
| `status.running` | Turn started |
| `status.idle` | Turn complete (includes `stop_reason`) |
| `error` | Execution error |

### UserEvent (Client → Agent)

| Type | Description |
|------|-------------|
| `user.message` | Send content to the agent |
| `user.interrupt` | Stop the current turn |
| `user.tool_confirmation` | Allow/deny tool execution |
| `user.custom_tool_result` | Return custom tool results |
| `user.tool_result` | Built-in tool result (self-hosted only) |
| `user.define_outcome` | Set success criteria |

### ModelRef

Provider-neutral model reference:

```rust
use adk_managed::types::{ModelConfig, ModelRef, Provider};

fn main() {
    // Shorthand: the provider is inferred from the name prefix
    let _gemini = ModelRef::Shorthand("gemini-3.8-flash".into()); // → Gemini
    let _openai = ModelRef::Shorthand("gpt-5.6-terra".into()); // → OpenAI
    let _anthropic = ModelRef::Shorthand("claude-sonnet-5-5".into()); // → Anthropic

    // Structured: an explicit provider
    let _compatible = ModelRef::Structured {
        provider: Provider::OpenaiCompatible,
        model: ModelConfig::Compatible {
            model: "deepseek-flash".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk-...".into(),
        },
        speed: None,
    };
}
```

| Shorthand prefix | Provider |
|------------------|----------|
| `gemini` | Gemini |
| `gpt` | OpenAI |
| `claude` | Anthropic |
| `llama`, `mistral`, `deepseek` | Ollama |

Any other shorthand fails with `ResolverError::UnknownProvider`; use the structured form.

### SessionStatus

Lifecycle state machine:

```text
Queued → Running → Idle (per turn) → Running (next turn)
                 → Rescheduling → Running (retry success) | Failed (exhaust)
                 → Paused → Running (on resume)
                 → Completed / Failed / Archived
```

## Features

### Durable Sessions and Parked Calls

| Store | Holds | In-memory default |
|-------|-------|-------------------|
| `ManagedStateStore` | Event log, sequence, status, pending calls, agent definition | `InMemoryManagedStateStore` |
| `DurableRunStore` | One run per turn: lease, wait until expiry, wake | `InMemoryRunStore` |
| `ApprovalStore` | Custom tool results and confirmation decisions | `InMemoryApprovalStore` |

`FileManagedStateStore` (one host) and `SessionServiceStateStore` (any `SessionService`
backend) are the durable state stores; the run and approval stores ship for SQLite,
PostgreSQL, Redis, MongoDB, Neo4j, and Firestore in `adk-session`.

```rust
use std::sync::Arc;
use std::time::Duration;

use adk_core::{ApprovalStore, DurableRunStore};
use adk_managed::{
    DefaultManagedAgentRuntime, DurableConfig, Durability, ManagedStores, ModelResolver,
    SessionServiceStateStore,
};
use adk_session::SessionService;

async fn durable_runtime(
    resolver: Arc<dyn ModelResolver>,
    sessions: Arc<dyn SessionService>,
    run_store: Arc<dyn DurableRunStore>,
    approval_store: Arc<dyn ApprovalStore>,
) -> Result<DefaultManagedAgentRuntime, Box<dyn std::error::Error>> {
    let runtime = DefaultManagedAgentRuntime::new(resolver, sessions.clone())
        .with_stores(ManagedStores::new(
            Arc::new(SessionServiceStateStore::new(sessions, Durability::CrashDurable)),
            run_store,
            approval_store,
        ))
        .with_durable_config(
            DurableConfig::default().with_pending_expiry(Some(Duration::from_secs(600))),
        );
    runtime.recover().await?; // host stored sessions that have a run in progress
    Ok(runtime)
}
```

When the model calls a custom tool, the turn emits `agent.custom_tool_use` and ends with
`status.idle` carrying `requires_action`; its run parks until the call expires (five
minutes by default). `user.custom_tool_result`, sent to any runtime instance over the same
stores, records the result and wakes the run; the resumed turn shows the model the result
in place of the call's pending response. Confirmations work the same way through
`user.tool_confirmation`, or through an approval service set with
`ManagedStores::with_approval_service`. An expired call is answered with an expiry error.

### Built-in Tools

`bash`, `code_execution` and `filesystem` run in a workspace of the session's own,
`<workspace root>/<session id>/workspace`. `BuiltinTools`, set with `with_builtin_tools`,
decides what confines the commands:

| `BuiltinTools` | `bash`, `code_execution` | `filesystem` |
|----------------|--------------------------|--------------|
| `os_sandbox()` (default) | Seatbelt on macOS, bubblewrap on Linux: writes only to the workspace and a scratch home, reads only those and the system runtime, no network. Refused with `managed.builtin.sandbox_unavailable` where no enforcer runs, Windows included | The session workspace |
| `sandbox_backend(backend)`, or `with_sandbox(backend)` on the runtime | The `SandboxBackend`, with its own isolation | The session workspace |
| `unsafe_unconfined_host()` | On the host as the runtime's user; nothing confines them | The session workspace |

`filesystem` refuses a path that escapes the workspace, lexically or through a symbolic link.
Commands get an allowlist of environment variables, never the runtime's own environment, and
a timeout (`with_timeout`, 120 s by default) that a call can shorten but not extend.
`BuiltinTools::probe` reports at startup whether the configured isolation can run.

```rust
use std::sync::Arc;

use adk_managed::DefaultManagedAgentRuntime;
use adk_managed::builtin::BuiltinTools;
use adk_managed::resolver::DefaultModelResolver;
use adk_session::InMemorySessionService;

let tools = BuiltinTools::os_sandbox().with_workspace_root("/srv/adk/workspaces");
if let Err(error) = tools.probe() {
    eprintln!("built-in commands will be refused: {error}");
}
let runtime = DefaultManagedAgentRuntime::new(
    Arc::new(DefaultModelResolver::new()),
    Arc::new(InMemorySessionService::new()),
)
.with_builtin_tools(tools);
```

### Governance

Every turn runs on a `Runner` built with the runtime's kill switch, tool policy and action
ledger:

| Setting | Effect on every turn |
|---------|----------------------|
| `with_governance(control)` | Freezing `control` refuses new turns, stops a running turn before its next model or tool call, and refuses a call waiting on a decision. Without it the runtime has its own control, `runtime.governance()` |
| `with_tool_policy(policy)` | Each tool call is allowed, denied, or held for approval by `policy` |
| `with_action_ledger(ledger)` | Each non-idempotent tool call is recorded, so a recovered turn answers a call that already ran instead of repeating it |

```rust
use std::sync::Arc;

use adk_core::{GovernanceControl, InMemoryActionLedger};
use adk_managed::DefaultManagedAgentRuntime;
use adk_managed::resolver::DefaultModelResolver;
use adk_session::InMemorySessionService;

let control = GovernanceControl::new();
let runtime = DefaultManagedAgentRuntime::new(
    Arc::new(DefaultModelResolver::new()),
    Arc::new(InMemorySessionService::new()),
)
.with_governance(control.clone())
.with_action_ledger(Arc::new(InMemoryActionLedger::new()));

control.freeze("incident 4012");
assert!(runtime.governance().is_frozen());
```

### Event Replay (SSE Reconnection)

```rust
use adk_managed::{DefaultManagedAgentRuntime, ManagedAgentRuntime, SessionHandle};

async fn reconnect(
    runtime: &DefaultManagedAgentRuntime,
    session: &SessionHandle,
) -> Result<(), adk_managed::types::RuntimeError> {
    // Reconnect from seq 42 — replays events 43, 44, ... then the live tail
    let _stream = runtime.stream_events(session, Some(42)).await?;
    Ok(())
}
```

### Provider Parity

An identical `ManagedAgentDef` run against all five providers produces byte-identical event type sequences (verified by golden fixture F-8).

## Testing with ScriptedLlm

`ScriptedLlm` is a deterministic LLM test double that exercises the full runtime pipeline. Only the provider API call is replaced. It is `adk_model::ScriptedLlm`, re-exported: each model call gets the next scripted turn, `requests()` returns what the runtime sent on every call, and a call past the last turn fails with `model.scripted.exhausted`:

```rust
use adk_managed::testing::{ScriptedLlm, ScriptedToolCall, ScriptedTurn};
use serde_json::json;

fn main() {
    let _llm = ScriptedLlm::new("test", vec![
        ScriptedTurn {
            text: Some("I'll search for that.".into()),
            tool_calls: vec![ScriptedToolCall {
                name: "web_search".into(),
                input: json!({"query": "rust agents"}),
                id: Some("tc_1".into()),
            }],
        },
        ScriptedTurn {
            text: Some("Here are the results...".into()),
            tool_calls: vec![],
        },
    ]);
}
```

This is NOT a mock — it implements the real `Llm` trait and exercises the full runtime (durable runs, checkpoints, replay, event mapping). Per-commit gate, $0 cost.

## Golden Fixture Tests

Eight fixture JSON files (F-1 through F-8) define conformance scenarios:

| Fixture | Tests |
|---------|-------|
| F-1 Hello | Basic message → response → idle |
| F-2 MCP Tool | MCP tool call flow |
| F-3 Custom Tool | `requires_action` → result → resumed turn |
| F-4 Confirmation | Held call → approve → resumed turn executes it |
| F-5 Resume | Crash → resume from checkpoint |
| F-6 Replay | Historical event replay |
| F-7 Interrupt | Interrupt stops at boundary |
| F-8 Provider Parity | Identical sequences across providers |

Run conformance tests:

```bash
cargo test -p adk-managed --test fixture_conformance_tests
```

## Module Structure

```text
adk-managed/src/
├── lib.rs                  # Feature gate, exports
├── runtime.rs              # ManagedAgentRuntime trait
├── default_runtime.rs      # DefaultManagedAgentRuntime implementation
├── types/
│   ├── mod.rs              # Re-exports
│   ├── agent_def.rs        # ManagedAgentDef, builder
│   ├── content.rs          # ContentBlock
│   ├── model_ref.rs        # ModelRef, Provider, ModelConfig
│   ├── tools.rs            # ToolConfig, McpServerConfig, SkillRef, PermissionPolicy
│   ├── events.rs           # UserEvent, SessionEvent, StopReason
│   ├── session.rs          # SessionStatus
│   └── error.rs            # RuntimeError
├── resolver.rs             # ModelRef → Arc<dyn Llm>
├── agent_builder.rs        # ManagedAgentDef → runnable agent
├── builtin.rs              # BuiltinTools: confinement and session workspaces of the built-in tools
├── session_loop.rs         # Supervised loop: run turns on durable runs, park, checkpoint
├── durable.rs              # ManagedStores, DurableConfig
├── state_store.rs          # ManagedStateStore and its backends
├── checkpoint.rs           # Atomic event+state persistence
├── sequence.rs             # Monotonic seq counter per session
├── replay.rs               # Event replay with from_seq
├── event_mapping.rs        # Provider-neutral Runner → SessionEvent mapping
├── schema_normalization.rs # Cross-provider MCP schema normalization
├── usage.rs                # Uniform usage reporting
└── testing.rs              # ScriptedTurn, ScriptedToolCall; re-exports adk_model::ScriptedLlm
```

## Feature Flags

| Flag | Description |
|------|-------------|
| `memory` | Cross-session memory through an `adk_core::Memory` service (`with_memory`); links no extra crate |
| `full` | `memory` |
| `gemini`, `openai`, `anthropic`, `ollama` | Let `DefaultModelResolver` build that provider's models |
| `all-providers` | Every provider feature |

No feature is enabled by default. On the umbrella crate, `managed-runtime` enables this crate, and
its `gemini`, `openai`, `anthropic` and `ollama` features also enable the matching provider here.

## Smoke Test Example

A standalone example crate is provided:

```bash
cargo run --manifest-path examples/managed_runtime_hello/Cargo.toml
```

Runs fixture F-1 end-to-end with `ScriptedLlm` (no API key required). Platform teams can clone this to smoke-test integration.

## Changes in 3.0

| Change | Migration |
|--------|-----------|
| Every turn runs under a `DurableRunStore` run; custom tool calls and confirmations end the turn with `requires_action` and park the run | Answer with `user.custom_tool_result` or `user.tool_confirmation` |
| `ToolParkingLot` and the `parking` module are removed; `SessionLoop::new` no longer takes a parking lot | — |
| `ManagedSessionState` gains `record`, `pending`, and `durable_run_id` | Build it with `ManagedSessionState::new` |
| `ScriptedLlm` is `adk_model::ScriptedLlm`; a call past the last turn fails with `model.scripted.exhausted`; `requests()` and `remaining()` replace `turns_consumed()` and `total_turns()` | — |
| `DefaultModelResolver` is no longer a unit struct | Build it with `DefaultModelResolver::new()` |
| `ManagedStores`, `DurableConfig`, `SessionServiceStateStore`, and provider features for `DefaultModelResolver` are new | — |
| Built-in `bash` and `code_execution` run under the OS sandbox and are refused where none runs; `filesystem` keeps to the session workspace | To run them on the host unconfined, `with_builtin_tools(BuiltinTools::unsafe_unconfined_host())` |
| The `sandbox` feature is removed; `adk-sandbox` always links, and `with_sandbox` takes effect without a feature | Drop `sandbox` from the dependency's features |
| `build_agent` takes `&BuiltinTools` in place of an optional sandbox backend; `ManagedBuiltinTool::new` takes a `BuiltinTools`; `DefaultManagedAgentRuntime::sandbox()` is `builtin_tools()` | Pass `&BuiltinTools::default()` |
| Every turn shares the runtime's `GovernanceControl`, `ToolPolicy` and action ledger | Set them with `with_governance`, `with_tool_policy` and `with_action_ledger` |

See the [2.x to 3.0 migration guide](../docs/official_docs/migration/2.x-to-3.0.md) and the [changelog](../CHANGELOG.md) for the full list.

## Stability

> **EXPERIMENTAL** — This crate is additive and feature-gated behind `managed-runtime` on the umbrella crate. It does not affect existing `Runner`/`LlmAgent` APIs when disabled. The API surface may change in future releases.

## License

Apache-2.0

## Part of ADK-Rust

This crate is part of the [ADK-Rust](https://adk-rust.com) framework for building AI agents in Rust.
