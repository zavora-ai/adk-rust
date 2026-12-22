# Core Types

Fundamental types and traits from `adk-core` that every other ADK-Rust crate builds on.

## Content and Part

Every message in ADK flows through `Content` and `Part`.

### Content

`Content` is one message: a `role` and one or more `parts`.

| Role | Sent by |
|------|---------|
| `"user"` | The user |
| `"model"` | The model |
| `"system"` | Agent instructions; `LlmAgent` sends its instruction, global instruction, and output-schema directive with this role, and providers with a system parameter receive them there |
| `"function"` | Tool results that `LlmAgent` records |

```rust
use adk_core::Content;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A text message from the user.
    let user_msg = Content::new("user").with_text("What's the weather like?");

    // Several text parts in one message.
    let detailed = Content::new("user")
        .with_text("Here's my question:")
        .with_text("What is the capital of France?");

    // An image from bytes, and one by reference.
    let image_bytes = std::fs::read("photo.jpg")?;
    let image = Content::new("user")
        .with_text("What's in this image?")
        .with_inline_data("image/jpeg", image_bytes);
    let remote = Content::new("user")
        .with_text("Describe this chart")
        .with_file_uri("image/png", "https://example.com/chart.png");

    let _ = (user_msg, detailed, image, remote);
    Ok(())
}
```

`with_inline_data` panics when the data exceeds `MAX_INLINE_DATA_SIZE` (10 MB).

### Part

`Part` is an enum with one variant per kind of content:

| Variant | Fields | Carries |
|---------|--------|---------|
| `Text` | `text` | Plain text |
| `Thinking` | `thinking`, `signature` | A reasoning trace; the signature is replayed to providers that require it |
| `InlineData` | `mime_type`, `data`, `uri`, `annotations` | Binary data in the message |
| `FileData` | `mime_type`, `file_uri`, `annotations` | A reference to a file by URL or cloud storage path |
| `FunctionCall` | `name`, `args`, `id`, `thought_signature` | A tool call from the model |
| `FunctionResponse` | `function_response` (`FunctionResponseData`), `id`, `annotations` | A tool result |
| `ServerToolCall` | `server_tool_call` | A provider-executed tool call (Gemini code execution, OpenAI hosted tools, ...) |
| `ServerToolResponse` | `server_tool_response` | Its result |
| `EmbeddedResource` | `resource` | A source URI plus inline text or binary contents, as in an MCP or ACP embedded-resource block |

`Part` is not `#[non_exhaustive]`, but a `match` that only reads some variants needs a
`_ => {}` arm:

```rust
use adk_core::{Content, Part};

fn describe(content: &Content) {
    for part in &content.parts {
        match part {
            Part::Text { text } => tracing::info!(%text, "text"),
            Part::InlineData { mime_type, data, .. } => {
                tracing::info!(%mime_type, bytes = data.len(), "binary data")
            }
            Part::FileData { mime_type, file_uri, .. } => tracing::info!(%mime_type, %file_uri, "file"),
            Part::FunctionCall { name, args, .. } => tracing::info!(%name, %args, "tool call"),
            Part::FunctionResponse { function_response, .. } => {
                tracing::info!(name = %function_response.name, "tool result")
            }
            Part::EmbeddedResource { resource } => tracing::info!(uri = resource.uri(), "resource"),
            _ => {}
        }
    }
}
```

| Constructor or accessor | Returns |
|-------------------------|---------|
| `Part::text_part(text)`, `Part::inline_data(mime, bytes)`, `Part::file_data(mime, uri)` | A part of that kind |
| `part.text()` | `Some(&str)` for a text part |
| `part.thinking_text()`, `part.is_thinking()` | The reasoning trace of a thinking part |
| `part.mime_type()`, `part.file_uri()`, `part.uri()` | Media details for inline and file data |
| `part.is_media()` | `true` for inline and file data |
| `part.embedded_resource()` | The resource of an embedded-resource part |

### Provider-native items

`Thinking`, `ServerToolCall`, `ServerToolResponse` and a `FunctionCall`'s `thought_signature`
are provider-native items: reasoning, signatures, encrypted reasoning, server-side tool calls and
results, and preserved provider messages. They are meaningful only to the provider and model that
produced them, and private to the agent whose model produced them.

| Who | Receives native items |
|-----|-----------------------|
| The provider and model that produced them | Yes, in the agent's own model turns |
| Another provider, or another model of the same provider | No |
| Another agent's context (`history::other_agent_context`) | No |
| A compaction summary (`intra_compaction::render_part_for_summary`) | No |
| An A2A peer | No |
| `AgentTool`'s caller | Provider tool results only, never a replay-only copy (`history::is_replay_only`) |
| Any model, from a user turn, a tool result or A2A input | No |

Ownership is recorded where a peer cannot write it:

1. Every `adk-model` client records its `history::ProviderOrigin` — its client family and the
   requested model — in each response's `provider_metadata` under `adk_replay_origin`, and
   `LlmAgent` keeps it on the event.
2. The runner and `LlmAgent` mark each of the agent's own model turns with that origin
   (`history::mark_origin`), replacing any marker stored in or sent with the content, and remove
   native items from every other turn (`history::strip_native`).
3. Each client keeps native items only in turns its own origin marks
   (`history::retain_replayable`). An unmarked model turn — history built outside the runner, or
   a session written before origins were recorded — keeps them.

```rust
use adk_core::history::{ProviderOrigin, mark_origin, retain_replayable};
use adk_core::{Content, Part};

let anthropic = ProviderOrigin::new("anthropic", "claude-sonnet-5-5");
let mut turn = Content {
    role: "model".into(),
    parts: vec![Part::Thinking { thinking: "plan".into(), signature: Some("sig".into()) }],
};
mark_origin(&mut turn, Some(&anthropic));

let mut for_gemini = vec![turn];
retain_replayable(&mut for_gemini, &ProviderOrigin::new("gemini", "gemini-3.8-flash"));
assert!(for_gemini.is_empty());
```

### History items

History carries three items `Part` has no variant for. Each travels inside an existing variant,
so a session stores and reloads it like any other part.

| Item | Holds | Carried as |
|------|-------|------------|
| `ConfigChange` | A mid-conversation change to the tools (`ToolSetChange::Replace` or `ToolSetChange::Incremental`), the effort (`EffortLevel`) or the output format (a JSON Schema) | `Part::ServerToolCall` whose payload is `{"x-adk-config-change": change}` alone |
| `OpaqueItem` | A provider item the framework does not model: the `provider` that decoded it, its `item_type`, and its `payload` as the provider sent it | `Part::ServerToolCall` whose payload is `{"x-adk-opaque": item}` alone |
| `PendingToolResult` | The immediate answer to an async tool call: its `call_id`, the tool's `name`, and the `handle` the runtime gives the running call | `Part::FunctionResponse` with the call's ID, the response `{"status": "pending"}` and the annotations `{"adk": {"pending": true, "handle": handle}}` |

Each type builds its part with `to_part` and reads it back with `from_part`, which returns `None`
for any other part. `PendingToolResult::complete(result)` builds the function response that
delivers the call's result later, under the same call ID and tool name.

| Rule | Behaviour |
|------|-----------|
| Native | A `ConfigChange` or `OpaqueItem` part is a provider-native item: it reaches a model only from the agent's own model turns, so a user, a peer or another agent cannot write one, and no compaction summary or other agent's context shows it |
| Owner only | `history::retain_replayable` leaves an `OpaqueItem` out of every request to a provider other than its `provider`, whatever turn holds it, and logs the removal at debug level |
| Unchanged | A history cut keeps or drops a turn whole and never edits an item; a history processor or compactor keeps each item it keeps as it is |
| Pending | A pending part is an ordinary function response to a provider without async tools: a tool result saying the call is still running |

```rust
use adk_core::history::{ProviderOrigin, retain_replayable};
use adk_core::{
    ConfigChange, Content, EffortLevel, OpaqueItem, PendingToolResult, ToolSetChange,
};
use serde_json::json;

fn main() {
    let compaction =
        OpaqueItem::new("openai", "compaction", json!({ "type": "compaction", "id": "cmp_1" }));
    let change = ConfigChange::new()
        .with_tools(ToolSetChange::Incremental {
            add: vec![json!({ "name": "refund", "description": "Refund an order." })],
            remove: vec![],
        })
        .with_effort(EffortLevel::High);
    let turn = Content { role: "model".into(), parts: vec![compaction.to_part(), change.to_part()] };
    assert_eq!(OpaqueItem::from_part(&turn.parts[0]), Some(compaction));

    // Another provider receives the configuration change, not the opaque item.
    let mut for_anthropic = vec![turn];
    retain_replayable(&mut for_anthropic, &ProviderOrigin::new("anthropic", "claude-sonnet-5-5"));
    assert_eq!(for_anthropic[0].parts.len(), 1);
    assert_eq!(ConfigChange::from_part(&for_anthropic[0].parts[0]), Some(change));

    // An async call is answered at once; its result arrives later under the same call ID.
    let pending = PendingToolResult::new("call_7", "render_video", "task-42");
    assert_eq!(PendingToolResult::from_part(&pending.to_part()), Some(pending.clone()));
    let result = pending.complete(json!({ "url": "https://example.com/video.mp4" }));
    assert_eq!(PendingToolResult::from_part(&result), None);
}
```

### Embedded resources

```rust
use adk_core::{BlobResourceContents, Content, EmbeddedResource, TextResourceContents};

fn main() -> adk_core::Result<()> {
    // A text resource: the UTF-8 payload is kept verbatim, never base64-encoded.
    let text = EmbeddedResource::Text(TextResourceContents::new(
        "file:///src/main.rs",
        Some("text/x-rust".to_string()),
        "fn main() {}",
    ));

    // A binary resource: the checked constructor rejects payloads over MAX_INLINE_DATA_SIZE.
    let blob = EmbeddedResource::Blob(BlobResourceContents::new(
        "file:///logo.png",
        Some("image/png".to_string()),
        vec![0x89, 0x50, 0x4E, 0x47],
    )?);

    let content = Content::new("user")
        .with_text("Here is the entry point and the logo:")
        .with_embedded_resource(text)
        .with_embedded_resource(blob);
    assert_eq!(content.parts.len(), 3);
    Ok(())
}
```

`EmbeddedResource` is an untagged enum with `Text(TextResourceContents)` and
`Blob(BlobResourceContents)` variants, each with a required `uri` and an optional `mime_type`.

---

## Agent Trait

Every agent type — LLM agents, workflow agents, custom agents — implements `Agent`. The table
lists the methods most agents use; [Implementing the Core Traits](traits.md#agent) lists every
method, and how a custom agent takes steering messages.

| Method | Required | Purpose |
|--------|----------|---------|
| `name()` | Yes | Identifies the agent in logs, transfers, and its default identity; unique within one agent tree |
| `description()` | Yes | Shown to models when the agent is a transfer target or a tool |
| `sub_agents()` | Yes | Child agents; `&[]` for a leaf agent |
| `run(ctx)` | Yes | Runs the agent and returns an `EventStream` |
| `close()` | No | Releases what the agent holds; the default closes each sub-agent. `Runner::close` calls it on the root agent |
| `allows_transfer_to_parent()`, `allows_transfer_to_peers()` | No | Transfer restrictions the runner enforces (default `true`) |
| `screen_user_input(content)` | No | Screens a user message with the input guardrails of the agent and every agent below it; the runner calls it on the root agent and saves only what it returns, [except in graphs](../agents/graph-agents.md#which-guardrails-see-the-users-message), whose nodes may screen it only when they run |

```rust
use adk_core::{Agent, Content, Event, EventStream, InvocationContext, Result};
use async_trait::async_trait;
use std::sync::Arc;

struct EchoAgent;

#[async_trait]
impl Agent for EchoAgent {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Repeats the user's message"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let mut event = Event::new(ctx.invocation_id());
        event.author = self.name().to_string();
        let text = ctx.user_content().parts.iter().filter_map(|part| part.text()).collect::<String>();
        event.set_content(Content::new("model").with_text(text));
        Ok(Box::pin(futures::stream::iter([Ok(event)])))
    }
}
```

Agents return an `EventStream` — `Pin<Box<dyn Stream<Item = Result<Event>> + Send>>` — rather
than one response, because a turn streams text, runs tool calls, changes state, and signals
transfers as it goes.

---

## Tool Trait

The methods most tools use; [Implementing the Core Traits](traits.md#tool) lists every method,
including `batch_group`, `egress` and `approval_evidence`, and what a wrapper forwards.

| Method | Default | Purpose |
|--------|---------|---------|
| `name()`, `description()` | Required | The function name and description the model sees |
| `parameters_schema()` | `None` | JSON Schema of the arguments; without one the model has no parameters to fill |
| `response_schema()` | `None` | JSON Schema of the result |
| `execute(ctx, args)` | Required | Runs the tool |
| `effect()` | `ReadOnly` when `is_read_only()`, otherwise `NonIdempotent` | The side effect class (`ToolEffect`); decides retries, the action ledger, and `DeclarativePolicy::allow_read_only` |
| `is_read_only()`, `is_concurrency_safe()` | `false` | Parallel dispatch under `ToolExecutionStrategy::Auto` |
| `is_long_running()` | `false` | The tool starts work and returns before it finishes |
| `origin()` | `"static"` | Where the tool came from (an MCP server's tools report `mcp:{name}`); part of an approval's binding |
| `required_scopes()` | `&[]` | Scopes the caller must hold |
| `timeout_override()` | `None` | A per-tool timeout instead of the agent's |

```rust
use adk_core::{Result, Tool, ToolContext, ToolEffect};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

struct WeatherTool;

#[async_trait]
impl Tool for WeatherTool {
    fn name(&self) -> &str {
        "get_weather"
    }

    fn description(&self) -> &str {
        "Get current weather for a city. Use this when the user asks about weather conditions."
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "city": { "type": "string", "description": "City name (e.g., 'London')" },
                "units": { "type": "string", "enum": ["celsius", "fahrenheit"] }
            },
            "required": ["city"]
        }))
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let city = args["city"].as_str().unwrap_or("Unknown");
        let units = args["units"].as_str().unwrap_or("celsius");
        Ok(json!({ "city": city, "temperature": 22, "units": units, "condition": "sunny" }))
    }
}
```

A tool that fails with `Err(AdkError)` is answered to the model with the error's component,
category, and code, not its message; see [Function Tools](../tools/function-tools.md) for what
the model receives and for `FunctionTool` and `#[tool]`.

---

## Toolset Trait

A `Toolset` provides tools per context — by user, from an MCP server, or changing during a run.
See also [Implementing the Core Traits](traits.md#toolset).

| Method | Default | Purpose |
|--------|---------|---------|
| `name()` | Required | Identifies the toolset |
| `tools(ctx)` | Required | The tools for this context |
| `process_llm_request(...)` | Nothing | Adjusts the model request |
| `close()` | Nothing | Releases what the toolset holds; `Agent::close` calls it |

```rust
use adk_core::{ReadonlyContext, Result, Tool, Toolset};
use async_trait::async_trait;
use std::sync::Arc;

struct AdminToolset {
    admin_tools: Vec<Arc<dyn Tool>>,
    user_tools: Vec<Arc<dyn Tool>>,
}

#[async_trait]
impl Toolset for AdminToolset {
    fn name(&self) -> &str {
        "admin_toolset"
    }

    async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        if ctx.user_id().starts_with("admin_") {
            Ok(self.admin_tools.clone())
        } else {
            Ok(self.user_tools.clone())
        }
    }
}
```

---

## Context Traits

Contexts give agents, callbacks, and tools what they need while they run. Each trait extends
the one before it.

| Trait | Adds |
|-------|------|
| `ReadonlyContext` | `invocation_id`, `agent_name`, `user_id`, `app_name`, `session_id`, `branch`, `user_content`, `acting_context` (the acting agent; see [Identity](#identity)), `state`, and the typed `try_*` identity accessors |
| `CallbackContext` | `artifacts`, `shared_state`, and, in tool callbacks, `tool_name`, `tool_input`, `tool_outcome` |
| `ToolContext` | `function_call_id`, `idempotency_key`, `actions` / `set_actions`, `search_memory` |
| `InvocationContext` | `agent`, `memory`, `session`, `run_config`, `end_invocation` / `ended`, and capability methods with defaults: `is_cancelled`, `user_scopes`, `request_metadata`, `get_secret`, `get_secret_for`, delegation depth, and transfer details |

A context that wraps another — as workflow agents do to change the branch, the user content,
or the session — must forward every capability method and `acting_context()`; a method it
does not forward falls back to its default (`false`, empty, `None`, or the derived identity)
instead of failing to compile. Every wrapper in the workspace forwards them, and a conformance
suite pushes a context with non-default values through each wrapper.

---

## Session and State

| `Session` method | Returns |
|------------------|---------|
| `id()`, `app_name()`, `user_id()` | The session's address |
| `state()` | The session's `State` |
| `conversation_history()` | The session's contents, as the model sees them |

`State` reads with `get(key)` and `all()`. Agents and tools change state through event
actions, which the runner applies and persists:

```rust
use adk_core::{Result, ToolContext};
use serde_json::{Value, json};
use std::sync::Arc;

async fn remember_topic(ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
    let mut actions = ctx.actions();
    actions.state_delta.insert("current_topic".to_string(), json!("weather"));
    actions.state_delta.insert("user:theme".to_string(), json!("dark"));
    actions.state_delta.insert("temp:step_count".to_string(), json!(1));
    ctx.set_actions(actions);
    Ok(json!({ "saved": true }))
}
```

| Prefix | Constant | Scope |
|--------|----------|-------|
| `user:` | `KEY_PREFIX_USER` | Every session of the user |
| `app:` | `KEY_PREFIX_APP` | Every session of the application |
| `temp:` | `KEY_PREFIX_TEMP` | The current invocation; never persisted |
| (none) | — | This session |

See [Sessions](../sessions/sessions.md) and [State](../sessions/state.md).

---

## Error Handling

`AdkError` is the structured error every ADK operation returns:

```rust
use adk_core::{AdkError, ErrorCategory, ErrorComponent};

fn main() {
    let err = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::RateLimited,
        "model.openai.rate_limited",
        "Too many requests",
    );

    assert!(err.is_retryable()); // RateLimited, Unavailable, and Timeout are retryable
    assert_eq!(err.http_status_code(), 429);
    let _problem = err.to_problem_json(); // a JSON Problem Details body for HTTP responses

    // Shorthand constructors produce `*.legacy` codes.
    let _legacy = AdkError::model("something went wrong");
}
```

| Category | HTTP | Retryable by default |
|----------|------|----------------------|
| `InvalidInput` | 400 | No |
| `Unauthorized`, `Forbidden` | 401, 403 | No |
| `NotFound` | 404 | No |
| `Timeout` | 408 | Yes |
| `Conflict` | 409 | No |
| `RateLimited` | 429 | Yes |
| `ResourceExhausted` | 429 | No |
| `Cancelled` | 499 | No |
| `Internal` | 500 | No |
| `Unsupported` | 501 | No |
| `Unavailable` | 503 | Yes |

`ResourceExhausted` marks a used-up run, team, or spend budget, or a model provider account
out of quota or credit, and `Conflict` a write that
lost a race or used a stale version (`lease.stale_epoch`, `run_store.stale_epoch`,
`governance.conflict`, `approval.version_conflict`). `AdkError::diagnostics()` displays an
error by everything but its message, for log lines that must not carry request content.

See [Development Guidelines](../development/development-guidelines.md#error-handling) for the
full guide.

### Policy stops

A policy stop is the error for a request a provider stopped under its safety policy, such as
OpenAI's 403 `misalignment_policy_violation` or `cyber_policy`. It is final:

| Property | Value |
|----------|-------|
| Constructor | `AdkError::policy_stop(provider, policy, message)` |
| Category and code | `Forbidden`, `model.policy_stop` (`AdkError::POLICY_STOP_CODE`) |
| Provider's reason | `details.metadata["policy"]` (`AdkError::POLICY_METADATA_KEY`), e.g. `"cyber_policy"` |
| Check | `AdkError::is_policy_stop()`, true for any error with the code |
| Retry | `is_retryable()` is false even when the retry hint is overridden; `RetryConfig` never retries it |
| Fallback | Matches no `FallbackTrigger`, so `FallbackLlm` never sends the request to another model |

```rust
use adk_core::{AdkError, ErrorCategory};

fn main() {
    let err = AdkError::policy_stop(
        "openai",
        "misalignment_policy_violation",
        "OpenAI stopped the response under its misalignment policy; review the request with \
         an operator before sending it again",
    )
    .with_upstream_status(403);

    assert!(err.is_policy_stop());
    assert!(!err.is_retryable());
    assert_eq!(err.category, ErrorCategory::Forbidden);
    assert_eq!(err.details.metadata["policy"], "misalignment_policy_violation");
}
```

---

## Identity

ADK-Rust keeps four identities apart:

| Identity | Type | Answers |
|----------|------|---------|
| Auth | `RequestContext` | Who is authenticated and with which scopes (`user_id`, `scopes`, `metadata`); set at HTTP ingress |
| Session | `AdkIdentity` | Which conversation: `app_name`, `user_id`, `session_id` |
| Execution | `ExecutionIdentity` | Which invocation of the session, on which branch, by which agent |
| Agent | `ActingContext` | Which agent is acting, for which subject, through which delegation chain |

### Session and execution identity

```rust
use adk_core::{AdkIdentity, AppName, ExecutionIdentity, InvocationId, SessionId, UserId};

fn main() -> adk_core::Result<()> {
    let identity = AdkIdentity::new(
        AppName::try_from("weather-app")?,
        UserId::try_from("tenant:alice@example.com")?,
        SessionId::generate(),
    );
    assert_eq!(identity.app_name.as_ref(), "weather-app");

    let exec = ExecutionIdentity {
        adk: identity.clone(),
        invocation_id: InvocationId::generate(),
        branch: String::new(),
        agent_name: "planner".to_string(),
    };
    let _ = exec;
    Ok(())
}
```

`AppName`, `UserId`, `SessionId`, and `InvocationId` share one validation rule: not empty, no
null bytes, at most 512 bytes (`MAX_ID_LEN`). Characters such as `:`, `@`, and `/` are allowed.
All four serialize as plain strings (`#[serde(transparent)]`). `ReadonlyContext` and `Session`
parse them on demand with `try_identity()`, `try_execution_identity()`, `try_app_name()`,
`try_user_id()`, and the other `try_*` accessors, which return an error instead of panicking.

### Agent identity

Every run has an acting agent. `ReadonlyContext::acting_context()` returns an
`ActingContext` (`adk_core::principal`): the agent's `AgentPrincipal` (an `AgentId` with
tenant, class, instance, sponsor, and attributes), the `SubjectRef` it acts for, and the
delegation chain.

| Source of the agent's principal | Applies to |
|---------------------------------|------------|
| `RunConfig::acting` (`ActingConfig::principals` by agent name, `RunConfigBuilder::agent_principal`) | Any agent in the run |
| The runner's `identity_source(...)` (`IdentitySource::current` for the root agent, `principal_for` for any agent) | Any agent |
| `Runner::builder().agent_principal(...)` | The root agent |
| None of these | `urn:adk:agent:{app}/{agent}` (`AgentPrincipal::derived`) |

The subject is always the session's user, as `ActingConfig::subject_kind` (`Human` by
default, `Service` for runs a scheduler, webhook, or queue creates). A run configured to act
for anyone else fails at its start with `identity.subject_mismatch` (`Forbidden`) unless the
runner's `subject_delegation(...)` policy allows it. `AgentTool` delegation appends the
caller to the delegate's chain.

```rust
use adk_core::principal::{ActingContext, AgentId, AgentPrincipal, SubjectRef};
use adk_core::{RunConfig, SubjectKind};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let billing = AgentPrincipal::new(AgentId::new("urn:adk:agent:billing")?).with_tenant("acme");
    let config = RunConfig::builder()
        .agent_principal("billing_agent", billing.clone())
        .subject_kind(SubjectKind::Human)
        .build();
    let _ = config;

    let acting = ActingContext::new(billing).on_behalf_of(SubjectRef::human("bob@example.com"));
    assert_eq!(serde_json::to_value(&acting)?["onBehalfOf"]["kind"], "human");
    Ok(())
}
```

The acting context reaches `ToolPolicyRequest::acting`, `ToolConfirmationRequest::acting`,
`SpendKey::agent`, and audit records. See [Agent Identity](../security/agent-identity.md).

---

## Governance

The governed path and its stores live in `adk-core`, so every runtime — `LlmAgent`,
`CodeActAgent`, the realtime runtimes, the durable worker — enforces them the same way:

| Type | Role | Guide |
|------|------|-------|
| `GovernanceControl` | Kill switch: `freeze(reason)` fails new runs at their start and stops running ones before their next model or tool call; `GovernanceControl::mirrored` replicates it through a `GovernanceStateStore` | [Durable Runtime](durable-runtime.md#replicated-kill-switch) |
| `ToolPolicy`, `DeclarativePolicy` | Allow, deny, or require approval per tool call | [Tool Authorization](../security/tool-authorization.md) |
| `authorize_tool_call` | The governed path: kill switch, policy, guardrails, confirmation, on a call's final arguments | [Tool Authorization](../security/tool-authorization.md) |
| `ApprovalStore`, `ApprovalService` | Recorded decisions for held calls, bound to the call's fingerprint | [Approval Service](../security/approval-service.md) |
| `RunBudget`, `BudgetTracker` | Per-run limits on model calls, tokens, cost, tool calls, and wall time | [Run Budgets](runner.md#run-budgets) |
| `SpendLedger`, `ModelCallScope` | Hard spend caps across runs, reserved before each model call | [Spend Ledger](../security/spend-ledger.md) |
| `Receipt`, `ModalityUsage`, `ReceiptSink` | A record of each metered model call: requested and served model, tier, usage by modality, cost, request id, input digest, acting agent | [Receipts](../security/spend-ledger.md#receipts) |
| `ActionLedger` | Records non-idempotent calls so a resumed run never repeats one | [Durable Stores](../security/durable-stores.md) |

```rust
use adk_core::{GOVERNANCE_FROZEN_CODE, GovernanceControl};

fn main() {
    let control = GovernanceControl::new();
    control.freeze("incident 4521");
    let refused = control.check().expect_err("a frozen control refuses work");
    assert_eq!(refused.code, GOVERNANCE_FROZEN_CODE);
    control.unfreeze();
    assert!(control.check().is_ok());
}
```

A runner creates its own control when none is set; `Runner::governance()` returns it.

---

## Events

```rust
use adk_core::{Event, EventStream};
use futures::StreamExt;

async fn print_events(mut stream: EventStream) {
    while let Some(result) = stream.next().await {
        match result {
            Ok(event) => print_event(&event),
            Err(error) => {
                tracing::warn!(error = %error.diagnostics(), "run failed");
                break;
            }
        }
    }
}

fn print_event(event: &Event) {
    // Streamed deltas arrive as partial events; the final event carries the whole answer.
    if event.llm_response.partial {
        return;
    }
    if let Some(content) = event.content() {
        for part in &content.parts {
            if let Some(text) = part.text() {
                print!("{text}");
            }
        }
    }
    for (key, value) in &event.actions.state_delta {
        tracing::info!(%key, %value, "state changed");
    }
    if event.is_final_response() {
        println!();
    }
}
```

See [Events](../events/events.md).

---

## Llm Trait

Every model provider implements `Llm`. The methods a provider implements first; every method,
and what a model wrapper forwards, is in [Implementing the Core Traits](traits.md#llm):

| Method | Default | Purpose |
|--------|---------|---------|
| `name()` | Required | The model identifier |
| `generate_content(request, stream)` | Required | Returns an `LlmResponseStream` |
| `schema_adapter()` | `GenericSchemaAdapter` | Normalizes tool schemas for the provider |
| `max_cost_micro_usd(request)` | `None` | An upper bound on the call's cost, for spend reservations |

| `LlmRequest` field | Holds |
|--------------------|-------|
| `model` | The model identifier |
| `contents` | The conversation, instructions included as `system` contents |
| `config` | `Option<GenerateContentConfig>`: temperature, `top_p`, `top_k`, `max_output_tokens`, `stop_sequences`, `seed`, penalties, `top_logprobs`, `response_schema`, `cached_content`, and provider `extensions` |
| `tools` | Tool declarations by name |
| `previous_response_id` | A provider-side continuation id, used by the Gemini Interactions transport |

```rust
use adk_core::{Content, GenerateContentConfig, LlmRequest};
use serde_json::json;

fn main() {
    let request = LlmRequest::new("gemini-3.8-flash", vec![Content::new("user").with_text("Hello!")])
        .with_config(GenerateContentConfig {
            temperature: Some(0.7),
            max_output_tokens: Some(1024),
            ..Default::default()
        })
        .with_response_schema(json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"]
        }));
    assert!(request.config.and_then(|config| config.response_schema).is_some());
}
```

| `LlmResponse` field | Holds |
|---------------------|-------|
| `content` | The generated content |
| `usage_metadata` | Token counts, cost, built-in tool uses, and the provider's own usage object |
| `finish_reason` | Why generation stopped (`FinishReason`) |
| `partial`, `turn_complete` | Whether this is a streamed delta, and whether the turn is finished |
| `error_code`, `error_message` | A provider-reported failure, such as a blocked prompt |
| `provider_metadata` | Provider-specific details (grounding, log probabilities, response ids) |
| `model`, `provider` | Which model and provider produced the response |
| `interaction_id`, `citation_metadata`, `interrupted` | Interactions continuity, citations, and realtime interruption |

### Request Options

`RequestOptions` (module `request_options`) names the controls current models share once, for
every provider; each client sends the ones its provider has a field for. It travels in `GenerateContentConfig::extensions["adk"]`: `apply` writes it,
replacing any options there, and `from_config` or `from_request` reads it back.

| Option | Type | Holds |
|--------|------|-------|
| `effort` | `EffortLevel` | `None`, `Minimal`, `Low`, `Medium`, `High`, `XHigh` or `Max`; wins over `GenerateContentConfig::effort` (`effective_effort`) |
| `effort_policy` | `EffortPolicy` | `Clamp` (default) sends the nearest level the model accepts; `Refuse` fails the call with `model.<provider>.effort_unsupported` |
| `tool_choice` | `ToolChoice` | `Auto`, `None`, `Required`, or `Only(names)`: the model may call only the named tools, while every tool stays declared |
| `service_tier` | `ServiceTier` | `Auto`, `Standard`, `Priority`, `Ultrafast`, `Flex`, `Batch` or `Scale` |
| `cache` | `CachePolicy` | A cache routing `key`, a `ttl` (`CacheTtl::Short` or `Long`), `breakpoints` after content indexes, and `diagnostics` |
| `end_user` | `EndUser` | An opaque end-user identifier; `EndUser::hashed(salt, user_id)` makes one from a salted SHA-256 of the user ID, and `EndUserIdentity::hashed_session_user(salt).fill(&mut request, user_id)` sets that identifier unless the request already names an end user |
| `compaction` | `CompactionPolicy` | `Auto { threshold_tokens }`, `OnDemand`, or `Standalone` |
| `model` | `String` | The model for this call only; a wrapper holding several models, such as `RoutedLlm`, honours it across providers, and a single provider client ignores it and logs at debug level |

| Rule | Behaviour |
|------|-----------|
| Unset options | Every option is unset by default, and an unset option keeps the client's configuration |
| Precedence | A provider's own extension key for the same control, such as `extensions["openai"]["service_tier"]`, wins over the neutral option |
| Unmapped options | A client sends only the options it maps for its provider and model; [Model Providers](../models/providers.md) lists each client's mapping, and a client the page does not list ignores the options |
| Invalid entry | An `adk` entry that does not parse fails `from_config` with `InvalidInput` and code `request_options.invalid` |

```rust
use adk_core::{
    CachePolicy, CacheTtl, EffortLevel, EndUser, LlmRequest, RequestOptions, Result, ServiceTier,
    ToolChoice,
};

fn main() -> Result<()> {
    let mut request = LlmRequest::new("gpt-6.2-sol", vec![]);
    RequestOptions::new()
        .with_effort(EffortLevel::XHigh)
        .with_tool_choice(ToolChoice::Only(vec!["search".to_string()]))
        .with_service_tier(ServiceTier::Flex)
        .with_cache(CachePolicy::new().with_key("tenant-7").with_ttl(CacheTtl::Long))
        .with_end_user(EndUser::hashed(b"application salt", "user-42"))
        .apply_to_request(&mut request);

    let options = RequestOptions::from_request(&request)?;
    assert_eq!(options.effort, Some(EffortLevel::XHigh));
    Ok(())
}
```

## Typed Decision Turns

A `DecisionTurn<T>` (module `decision_turn`) asks any `Llm` for one structured value of type
`T` — a plan, a review, a verdict with a payload — and returns it as a `Receipted<T>`: the
value, one `Receipt` per call, how many repairs it took, and whether it was replayed.
`DecisionTurn::new` takes the model and the JSON Schema of `T` as anything that converts into a
`serde_json::Value`: `schemars::schema_for!(T)` for a type that derives `schemars::JsonSchema`
with schemars 1.x, whose `Schema` converts into a `Value`, or a `Value` written by hand. With
schemars 0.8, pass `serde_json::to_value(schemars::schema_for!(T))?`.

| Step | Behaviour |
|------|-----------|
| Request | The instruction (`with_instruction`) as a `system` content, the input parts as one `user` content, and the schema as `GenerateContentConfig::response_schema`; `with_config` sets the rest of the generation settings |
| Images | Input parts may be `Part::InlineData` images and documents; they reach the model unchanged and count in every receipt's `input_digest` |
| Tools | None are declared and `tool_choice` is never forced, which Claude 5.x models reject |
| Reading | The reply's text, or the JSON inside one Markdown code fence around it, deserialized into `T` |
| Validation | `with_validator` takes `Fn(&T) -> Result<(), String>`: `Ok(())` accepts the value, `Err(message)` rejects it |
| Repair | A reply the validator rejects is followed by a `user` message carrying the validator's message, and one that does not deserialize by a `user` message naming the kind and position of the error — never the reply's text, which can carry injected instructions — and the model is asked again, at most `with_repair_budget` times (`DEFAULT_REPAIR_BUDGET` is 1; 0 makes one call) |
| No repair | A refusal (`FinishReason::Refusal`) or a filtered reply (`FinishReason::Safety`) ends the turn with `model.refusal` (`Forbidden`), and a reply cut at the output limit (`FinishReason::MaxTokens`) that does not deserialize ends it with `decision_turn.truncated` |
| Metering | Every call runs in `with_scope` or the current `ModelCallScope`, so run budgets, the spend ledger and receipt sinks apply |
| Receipts | One per call, in call order: the scope's receipt when the call was metered, otherwise one built from the call's responses; `input_digest` is `Receipt::digest_request` of that call's request |

`DecisionTurn::input_digest` is the digest of the first request for an input — the model,
instruction, schema, settings and every part, images included. It equals the first receipt's
`input_digest` when the model sends the request unchanged; a wrapper that rewrites the request,
such as `RoutedLlm` or `FallbackLlm` under a metered scope, makes the receipt digest the rewritten
one, so key a record of the turn on `input_digest`, not on a receipt. An empty input is refused
with `decision_turn.invalid_input` before any call. A reply still rejected when the budget is
spent fails with `decision_turn.rejected`, naming the last reason. Every error after the first
call — a rejection, a refusal, a truncation, a failed or refused later call — carries the
receipt of each call made so far under `details.metadata["receipts"]`
(`DECISION_TURN_RECEIPTS_KEY`). A validator's message is sent with the user's authority, so it
must not quote the value or the input.

A `TurnJournal` or another store outside `adk-core` builds a `Receipted<T>` with
`Receipted::new(value, receipts)`, `with_repaired` and `with_replayed`.

### Exactly-once turns

`DecisionTurn::with_journal(journal, scope, turn)` records the turn in a `TurnJournal` (module
`turn_journal`) under a `TurnKey` — the scope, the turn name and `input_digest` — so a paid turn
is made once across retries, crashes and restarts. The turn claims its key before the first
call; `claim` is create-only, so of concurrent runs exactly one gets `TurnClaim::Fresh`.

| Journal answer | The run |
|----------------|---------|
| `Fresh` | Calls the model and records the outcome |
| `Completed` | Returns the recorded value, or the recorded error, with `replayed: true` and no call |
| `DigestMismatch` | Fails with `decision_turn.digest_mismatch` (`Conflict`): the turn was recorded for other input |
| `InFlight` | Fails with `decision_turn.in_flight`: `Unavailable` within `DEFAULT_TURN_LEASE` (15 minutes), `Conflict` past it |
| `Uncertain` | Fails with `decision_turn.uncertain` (`Conflict`) |

| Outcome of a claimed run | Recorded as |
|--------------------------|-------------|
| A value | `TurnOutcome::Answered`, with the receipts and repairs |
| `model.refusal`, `decision_turn.truncated`, `decision_turn.rejected`, `model.policy_stop` | `TurnOutcome::Failed`: repeating the turn would not change it |
| A request the provider refused before any response — invalid, unauthorized, forbidden, rate-limited, out of budget | Nothing: the claim is released, since the turn did not happen |
| Any other error | Uncertain: the provider may have answered |

A turn whose process stops between the claim and the record stays in flight. A turn is never
sent again silently: once the provider's records show what happened, the caller records the
turn with `TurnJournal::complete` or frees it with `TurnJournal::release`, which never removes a
completed record. The journal records model turns only — never an approval, a tool call or an
action-ledger entry. `InMemoryTurnJournal` is process-local; `adk_session::SqliteTurnJournal`
and `adk_session::PostgresTurnJournal` survive restarts, and every backend passes
`adk_core::turn_journal_conformance_tests!`.

```rust
use std::sync::Arc;

use adk_core::{
    Content, DecisionTurn, InMemoryTurnJournal, Llm, LlmRequest, LlmResponse, LlmResponseStream,
    Part, Result, TurnJournal, async_trait,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
struct Artwork {
    title: String,
}

/// Titles every artwork the same.
struct Titler;

#[async_trait]
impl Llm for Titler {
    fn name(&self) -> &str {
        "claude-sonnet-5-5"
    }

    async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        let response = LlmResponse {
            content: Some(Content::new("model").with_text(r#"{"title": "Harbour at Dusk"}"#)),
            turn_complete: true,
            ..Default::default()
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let journal: Arc<dyn TurnJournal> = Arc::new(InMemoryTurnJournal::new());
    let turn = DecisionTurn::<Artwork>::new(Arc::new(Titler), schemars::schema_for!(Artwork))
        .with_instruction("Title the artwork.")
        .with_journal(journal, "suave/series-1", "slot-03/title");
    let input = vec![Part::text_part("A harbour at dusk.")];

    let made = turn.run(input.clone()).await?;
    let replayed = turn.run(input).await?;
    assert!(!made.replayed && replayed.replayed);
    println!("{} (replayed without a call)", replayed.value.title);
    Ok(())
}
```

```rust
use std::sync::Arc;

use adk_core::{
    Content, DecisionTurn, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, Result,
    async_trait,
};
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct Review {
    finished: bool,
    notes: String,
}

/// Replies with one fixed review.
struct Critic;

#[async_trait]
impl Llm for Critic {
    fn name(&self) -> &str {
        "claude-sonnet-5-5"
    }

    async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        let reply = r#"{"finished": true, "notes": "The horizon is level."}"#;
        let response = LlmResponse {
            content: Some(Content::new("model").with_text(reply)),
            turn_complete: true,
            ..Default::default()
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let review = DecisionTurn::<Review>::new(Arc::new(Critic), schemars::schema_for!(Review))
        .with_instruction("Review the painting. Say whether it is finished.")
        .with_validator(|review: &Review| {
            if review.notes.is_empty() { Err("notes must not be empty".to_string()) } else { Ok(()) }
        })
        .with_repair_budget(2)
        .run(vec![
            Part::text_part("The third pass of the harbour study."),
            Part::inline_data("image/png", vec![0x89, 0x50, 0x4e, 0x47]),
        ])
        .await?;
    println!("{:?} after {} repairs, {} receipts", review.value, review.repaired, review.receipts.len());
    Ok(())
}
```

## Decision Models

A `DecisionModel` (module `decision_model`) answers named, bounded questions about a state:
binary, choice and score questions, each answered with a probability vector, a `Confidence`
that names its kind, and a `Readout` that says how the probabilities were produced. Native
decision APIs, logprob readouts over generative models and prompted models implement the same
trait, so a router or a gate reads the readout before applying a threshold.

| Type | Holds |
|------|-------|
| `DecisionRequest` | `model`, `state` and `instructions` as `Part`s (text, images, documents), `questions` in order, and `DecisionOptions` (cache key, `EndUser`, priority, provider `extensions`) |
| `NamedQuestion` | A `name` unique in the request, the whole question as `text`, and a `QuestionKind` |
| `QuestionKind` | `Binary` (optional true and false descriptions), `Choice` (two or more `ChoiceKey`s, text or boolean, with optional descriptions), `Score` (two or more `ScoreLevel`s, lowest first), or `Extension` sent verbatim to one provider |
| `DecisionResponse` | A `DecisionOutcome` (`Answered` or `Blocked`), one `NamedAnswer` per question in request order, and the call's `Receipt` |
| `AnswerStatus` | `Answered` or `Unsure` with an `Answer`, a `Confidence` and a `Readout`; `Refused` or `Unavailable` with a reason |
| `Answer` | `Binary { p_true }`, `Choice` or `Score` with one probability per option or level in request order, or `Extension` |
| `ConfidenceKind` | `MaxProbability`, `SpreadAware`, `NormalizedEntropy`, `Prompted`, `ProviderDefined` |
| `Readout` | `Native`, `LogprobReadout`, `Recalibrated`, `Sampled`, `Prompted` |
| `DecisionProfile` | Most questions, options and score levels, whether images are accepted, per-question refusal, batch-shape sensitivity, the readout, and caching |

| Rule | Behaviour |
|------|-----------|
| Checked before sending | `DecisionProfile::check` fails with `InvalidInput` and `decision.invalid_request` for a malformed request (no questions, a repeated or empty name, a choice with fewer than two options or with options that read alike, such as `true` and `"true"`, a score with fewer than two levels or a repeated level label), and `decision.profile` naming the first limit the request breaks |
| Probabilities | `Answer::choice` and `Answer::score` normalise non-negative weights to sum to 1 within `PROBABILITY_TOLERANCE` (1e-6); `Answer::binary` refuses a probability outside 0..=1; both fail with `decision.invalid_probabilities` (`normalize_probabilities` is the same rule on its own) |
| Deserialised answers | Deserialising skips the constructors; `Answer::is_normalized` says whether an answer meets their rule, and the decision gate holds, the model approver escalates and the `Decider` fails with `decision.invalid_choice` on one that does not |
| Block and refusal | A whole-request block is `DecisionOutcome::Blocked` with every question `Refused` (`DecisionResponse::blocked`); a refusal of one question is that answer's status |
| Receipt | `requested_model`, `input_digest` from `DecisionRequest::input_digest` ([SHA-256 over the canonical request](../security/spend-ledger.md#input-digest), media included), and the served model and request id the provider reports |
| Metering | A backend calls its provider inside the current `ModelCallScope` (`meter_usage`), so run budgets and the spend ledger apply |
| No authority | A probability or confidence authorizes nothing; thresholds belong to the caller and policy decides |

```rust
use adk_core::{
    DECISION_PROFILE_CODE, DecisionOptions, DecisionProfile, DecisionRequest, NamedQuestion, Part,
    QuestionKind, Readout,
};

fn main() {
    let request = DecisionRequest::new("gemini-decision-2")
        .with_state(Part::text_part("Customer: I was charged twice this month."))
        .with_question(NamedQuestion::new(
            "refund",
            "Does the customer ask for a refund?",
            QuestionKind::described_binary("Asks for money back", "Anything else"),
        ))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::described_choice([("billing", "Charges and refunds"), ("support", "")]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent is the ticket?",
            QuestionKind::score(["low", "medium", "high"]),
        ))
        .with_options(DecisionOptions::new().with_priority());

    let gemini =
        DecisionProfile::new(Readout::Native).with_max_questions(1_000).with_image_state(true);
    assert!(gemini.check(&request).is_ok());

    let live = DecisionProfile::new(Readout::Native).with_max_questions(2);
    assert_eq!(live.check(&request).unwrap_err().code, DECISION_PROFILE_CODE);
}
```

A backend proves the contract with the conformance suite: enable `adk-core`'s `conformance`
feature in `[dev-dependencies]`, implement `conformance::DecisionModelHarness` (open the backend,
return a request it answers, and optionally a blocked and a refused request and a count of
requests sent), and invoke `adk_core::decision_model_conformance_tests!(harness = ...)`. The
suite checks answer order, normalisation, refusal before sending, blocks against refusals, and
the receipt; `conformance::decision_model::assert_response_conforms` runs the per-response
checks on a recorded response.

### Prompted decision model

`PromptedDecisionModel` (module `decision`) answers decision requests with any `Llm`, the way
`Decider` asks: each question is one call whose JSON response schema enumerates the options,
with no tool declared and no `tool_choice` forced. The model states one answer, so the
probability vector puts all probability on the option it names; a reply that names no option
fails with `decision.invalid_choice`.

| Question | Asked as | Answer |
|----------|----------|--------|
| `Binary` | A choice between `true` and `false`, described by the question's descriptions | `Answer::Binary`, `p_true` 1.0 or 0.0 |
| `Choice` | A choice among the options and their descriptions | `Answer::Choice`, all probability on the option named |
| `Score` | A choice among the levels and their descriptions | `Answer::Score`, all probability on the level named |
| `Extension` | Not asked | `AnswerStatus::Unavailable` |

| Request or answer | Behaviour |
|-------------------|-----------|
| Calls | One per question, in request order, metered against `with_scope` or the current `ModelCallScope` |
| State and instructions | Text forms the prompt; images and documents follow it as parts. `with_image_state(false)` refuses a request carrying an image before sending, with `decision.profile` |
| Options | The cache key, `EndUser` and priority reach the model as `RequestOptions` in `extensions["adk"]`; provider `extensions` keep their keys |
| Confidence | The model's stated confidence, `ConfidenceKind::Prompted`; the readout is `Readout::Prompted` |
| Rationale | `NamedAnswer::rationale` |
| Receipt | The request's model, or the wrapped model's name when it names none, and `DecisionRequest::input_digest`; the served model, provider and request id of the last call; usage and cost added up over the calls |

`Decider` asks one choice question, named `decision`, of a `PromptedDecisionModel` over its
model, with the instruction as the question and the input as the state, and reads the
`Decision` from the answer; its request and its behaviour are those of earlier releases.
`Decider::with_decision_model` sends the same question to any `DecisionModel`, with the
explicit scope current: the decision is the most probable option (the first on a tie), its
confidence the answer's `Confidence` value and its rationale the answer's. A blocked or refused
question fails with `decision.blocked` or `decision.refused` (`Forbidden`), and an unavailable
one with `decision.unavailable`. A decision among one option makes no call to the backend.

```rust
use std::sync::Arc;

use adk_core::{
    Content, DecisionModel, DecisionRequest, Llm, LlmRequest, LlmResponse, LlmResponseStream,
    NamedQuestion, Part, PromptedDecisionModel, QuestionKind, Result, async_trait,
};

/// Answers every decision with `billing`.
struct Billing;

#[async_trait]
impl Llm for Billing {
    fn name(&self) -> &str {
        "claude-sonnet-5-5"
    }

    async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        let reply = r#"{"choice": "billing", "rationale": "A double charge.", "confidence": 0.9}"#;
        let response = LlmResponse {
            content: Some(Content::new("model").with_text(reply)),
            turn_complete: true,
            ..Default::default()
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let decisions = PromptedDecisionModel::new(Arc::new(Billing));
    let request = DecisionRequest::new("")
        .with_state(Part::text_part("I was charged twice this month."))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::described_choice([
                ("billing", "Charges and refunds"),
                ("support", "Product problems"),
            ]),
        ));
    let response = decisions.decide(request).await?;
    let team = &response.answers[0];
    println!("{:?} because {:?}", team.status.answer(), team.rationale);
    Ok(())
}
```

### Calibration thresholds

A threshold says how confident an answer must be to count as answered. Thresholds belong to the
caller: `adk_eval::CalibrationRun` chooses them from labelled examples, the caller stores them,
and nothing in the framework sets one (module `decision_threshold`).

| Item | Behaviour |
|------|-----------|
| `ThresholdKey` | `(provider, model_version, question_fingerprint, batch_fingerprint)`; `ThresholdKey::for_questions` builds one per question from a response's receipt |
| Provider | The receipt's `provider`, as the backend sets it (the table below), never the spend vendor |
| Question fingerprint | The digest (`Receipt::digest_json`) of the question: its name, text and kind |
| Batch fingerprint | The digest of the ordered question fingerprints, so a threshold tuned on one batch shape never applies to another; Gemini Decision 2 answers depend on the batch |
| Not in the key | The request's instructions, state and options: a threshold tuned under one set of instructions also applies under another, so calibrate again when they change |
| Model version | The receipt's served model, otherwise the requested model. Gemini Decisions reports no served model, so its key names the requested model; a provider that echoes an alias such as `gpt-6-luna` instead of a dated snapshot gives the same. Such a key survives a provider-side model update: pin a dated model ID where the provider offers one, and calibrate again when the model changes |
| `Threshold` | `min_confidence`, the `ConfidenceKind` and `Readout` it was tuned on, and its reliability curve (`ReliabilityBin`s) |
| `ThresholdStore` | `get` and `put` by key; `InMemoryThresholdStore` keeps thresholds in memory |
| `apply_thresholds`, `ThresholdedDecisionModel` | An `Answered` answer below its threshold becomes `Unsure` with the same probabilities; an answer with no stored threshold stays `Answered`; a threshold of another kind or readout is not applied and is logged at `warn` |

A stored key matches only when its provider and model version are the ones the backend's
receipts carry. Keys taken from a `CalibrationReport`, or from `ThresholdKey::for_questions` over
a real response's receipt, always do; a key built by hand uses the backend's provider string:

| Backend | `DecisionModel::name()` | `Receipt::provider` | Spend vendor |
|---------|-------------------------|---------------------|--------------|
| `OpenAIDecisionModel` | `openai-decisions` | `openai-decisions` (`OPENAI_DECISIONS_PROVIDER`) | `openai` |
| `GeminiDecisionModel` | `gemini-decisions` | `gemini-decisions` (`GEMINI_DECISIONS_PROVIDER`) | `gemini` |
| `SystemOneDecisionModel::new` | `systemone` | `systemone` | `systemone` |
| `SystemOneDecisionModel::vllm_decisions` | `vllm-decisions` | `vllm` | `vllm` |
| `LogprobDecisionModel` | `logprob` | `with_provider`, else `logprob` | the same as the provider |
| `PromptedDecisionModel` | the wrapped model's name | the provider the last call's receipt names | the wrapped model's |

An `Unsure` answer is never acted on as a confident one:

| Consumer | On `Unsure` |
|----------|-------------|
| `DecisionModelGate` | Holds the call for a person |
| `ModelApprover` | Escalates to a person |
| `RoutedLlm` | Escalates to the next route; no answer takes the no-answer route, the last by default |
| Decision judges | Fail the case |
| `Decider` | Returns the most probable option with `Decision::unsure` set |
| `DecisionNode`, `DecisionAgent` | Route to the fallback, as below `min_confidence`; without a fallback, fail; the state record carries `"unsure": true` |

```rust
use std::sync::Arc;

use adk_core::{
    ConfidenceKind, DecisionModel, InMemoryThresholdStore, NamedQuestion, QuestionKind, Readout,
    Receipt, Result, Threshold, ThresholdKey, ThresholdStore, ThresholdedDecisionModel,
};

async fn guarded(model: Arc<dyn DecisionModel>) -> Result<ThresholdedDecisionModel> {
    let questions = [
        NamedQuestion::new("is_command", "Is this a command?", QuestionKind::binary()),
        NamedQuestion::new("grave", "Is the action grave?", QuestionKind::binary()),
    ];
    // The provider and model version an `OpenAIDecisionModel` receipt carries: its provider
    // string, and the model the reply names as the served model.
    let tuned_on = Receipt::new("gpt-6-luna", "")
        .with_provider("openai-decisions")
        .with_served_model("gpt-6-luna");
    let keys = ThresholdKey::for_questions(&questions, &tuned_on);

    let store = Arc::new(InMemoryThresholdStore::new());
    let threshold = Threshold::new(0.92, ConfidenceKind::MaxProbability, Readout::Native);
    store.put(keys[0].clone(), threshold).await?;
    Ok(ThresholdedDecisionModel::new(model, store))
}
```

Clients for each provider are in `adk-model`; see [Model Providers](../models/providers.md).

---

**Previous**: [← Introduction](../introduction.md) | **Next**: [Runner →](runner.md)
