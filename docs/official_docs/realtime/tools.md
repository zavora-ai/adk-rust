# Tools in Realtime Sessions

A realtime agent can take actions mid-conversation — look something up, process a refund,
hand off to a human — and then speak the result. Tools run server-side, so business logic
and credentials stay off the client.

## How a tool turn flows

1. The model decides it needs a tool and emits `FunctionCallDone { name, arguments, call_id }`.
2. The runner looks up the handler for `name`, checks the call against the
   [governed path](#the-governed-path), and runs it beside the event stream: audio,
   transcripts and interruptions go on while it works.
3. The handler's JSON result is sent back to the model as the output of its `call_id`.
4. Once every tool of the turn has answered, the runner triggers **one** follow-up response;
   the model speaks the answer, grounded in the results.

The runner handles the round-trip when `auto_respond_tools` is on (the default), so no
`create_response()` call is needed.

## Native tools: `ToolDefinition` + `FnToolHandler`

A `ToolDefinition` is the JSON schema the model sees; an `FnToolHandler` wraps a synchronous
closure that runs when it is called. A handler that awaits implements the async
`ToolHandler` trait instead.

```rust
use adk_realtime::config::{RealtimeConfig, ToolDefinition};
use adk_realtime::events::ToolCall;
use adk_realtime::integration::IntegratedRealtimeRunner;
use adk_realtime::model::BoxedModel;
use adk_realtime::runner::FnToolHandler;
use adk_session::SessionService;
use serde_json::json;
use std::sync::Arc;

fn process_refund_def() -> ToolDefinition {
    ToolDefinition {
        name: "process_refund".into(),
        description: Some("Issue a refund for an order. Only when clearly warranted.".into()),
        parameters: Some(json!({
            "type": "object",
            "properties": {
                "order_id": { "type": "string", "description": "e.g. 'A-10293'" },
                "reason":   { "type": "string", "description": "Short reason" }
            },
            "required": ["order_id", "reason"]
        })),
        behavior: None,
    }
}

fn process_refund_tool()
-> FnToolHandler<impl Fn(&ToolCall) -> adk_realtime::error::Result<serde_json::Value> + Send + Sync> {
    FnToolHandler::new(|call: &ToolCall| {
        let order = call.arguments.get("order_id").and_then(|v| v.as_str()).unwrap_or("unknown");
        // …do the work…
        Ok(json!({ "status": "approved", "order_id": order,
                   "message": format!("Refund approved for {order}.") }))
    })
}

// Register it on the builder with `.tool(definition, handler)`.
fn build(
    model: BoxedModel,
    config: RealtimeConfig,
    sessions: Arc<dyn SessionService>,
    session_id: &str,
) -> adk_realtime::Result<IntegratedRealtimeRunner> {
    IntegratedRealtimeRunner::builder()
        .model(model)
        .config(config)
        .identity("support", "customer", session_id)
        .session_service(sessions)
        .tool(process_refund_def(), process_refund_tool())
        .build()
}
```

The handler's `serde_json::Value` is what the model sees, so include a human-readable
`message` the agent can paraphrase. Two tools registered under one name fail `build` with a
configuration error.

> A handler that awaits does not hold up the session. One that blocks the thread does on
> `RealtimeRunner` (see [Tool concurrency](#tool-concurrency)).

## Waiting for a result: `ToolBehavior`

A Gemini Live function declaration can state whether the model waits for the tool's
result. `ToolDefinition::behavior` sets it, and `None` leaves the choice to the session:

| Model | `None` (default) | `Some(ToolBehavior::Blocking)` | `Some(ToolBehavior::NonBlocking)` |
|-------|------------------|--------------------------------|-----------------------------------|
| `gemini-3.8-live` (deprecated) | Declared `BLOCKING`: the turn waits for the result and answers with it | `BLOCKING` | `NON_BLOCKING`: the turn ends at the call, and the model takes the result when it arrives, usually in a later turn |
| `gemini-3.8-live-extended-thinking` (deprecated) | Declared `NON_BLOCKING`, the only behavior it accepts | Refused by the model (1007) | `NON_BLOCKING` |
| `gemini-live-1` without a thinking level | Declared `BLOCKING`: run non-blocking, the model says nothing after the result | `BLOCKING` | `NON_BLOCKING` |
| `gemini-live-1` with a thinking level | Declared `NON_BLOCKING` | Refused by the model (1007) | `NON_BLOCKING` |
| `gemini-3.1-flash-live-preview` and others | No behavior declared; the model's default applies (3.1 Flash Live waits for every result) | `BLOCKING` | `NON_BLOCKING`, where the model supports it |

Gemini 3.8 Live and `gemini-live-1` without a thinking level run a declaration without a
`behavior` as non-blocking, so the session states `BLOCKING` itself. The OpenAI Realtime API has no such setting and ignores the field.

```rust
use adk_realtime::config::{ToolBehavior, ToolDefinition};

/// The conversation continues while the note is posted.
fn notify_team_def() -> ToolDefinition {
    ToolDefinition::new("notify_team")
        .with_description("Post a note to the team channel.")
        .with_behavior(ToolBehavior::NonBlocking)
}
```

## Bridged tools: any `adk_core::Tool`

`adk-core` tools (your own `FunctionTool`s, or `adk-tool` built-ins such as the
knowledge-graph `remember` and `relate`) attach with `.adk_tool(...)`. The integration layer
registers each tool's name, description, and parameter schema with the provider and runs it
with a `RealtimeToolContext` that carries the session's `app_name`, `user_id`, and
`session_id`, the call ID, and `search_memory` over the runner's memory service. It has no
artifact service, secrets, or user scopes.

```rust
use adk_memory::GraphMemoryService;
use adk_realtime::config::RealtimeConfig;
use adk_realtime::integration::IntegratedRealtimeRunner;
use adk_realtime::model::BoxedModel;
use adk_tool::{RelateTool, RememberTool};
use std::sync::Arc;

async fn build(
    model: BoxedModel,
    config: RealtimeConfig,
    session_id: &str,
) -> anyhow::Result<IntegratedRealtimeRunner> {
    let kg = Arc::new(GraphMemoryService::new("sqlite:memory.db").await?);
    kg.migrate().await?;
    Ok(IntegratedRealtimeRunner::builder()
        .model(model)
        .config(config)
        .identity("app", "user", session_id)
        .memory_service(kg.clone())
        .adk_tool(Arc::new(RememberTool::new(kg.clone()))) // adk_core::Tool
        .adk_tool(Arc::new(RelateTool::new(kg)))
        .build()?)
}
```

This is how the agent curates its own [memory](memory.md). `RememberTool` and `RelateTool`
need `adk-tool`'s `graph-memory-tools` feature.

## Parallel tool calls

A model can request several tools in one response (for example, "what's the weather and
the time in London?"). The runner sends each tool's output as it completes, then issues one
`response.create` once every tool has answered and the dispatch response has finished. While
the user is speaking it waits: the response to what they say answers the results too. A
response per tool would fail
on OpenAI with "conversation already has an active response in progress", so sending tool
output (`send_tool_output`) and triggering the response (`respond_after_tools`) are separate
steps. When reading events, a tool turn spans two responses (see
[Architecture](architecture.md#tool-turns-span-two-responses)).

## Reading tool events in a UI

To surface tool activity (for example a "Processing refund…" chip), watch for
`FunctionCallDone`:

```rust
use adk_realtime::events::ServerEvent;

fn tool_activity(event: &ServerEvent) -> Option<String> {
    match event {
        // `arguments` is the call's arguments as a JSON string.
        ServerEvent::FunctionCallDone { name, arguments, .. } => Some(format!("{name}({arguments})")),
        _ => None,
    }
}
```

The spoken confirmation arrives afterward as `TranscriptDelta` once the tool
result is folded into the follow-up response.

## See it work

The [`customer_service`](examples.md#customer_service--aria) example wires
`process_refund` and `connect_to_human`; the [`realtime_tools`](examples.md#realtime_tools)
example is a headless OpenAI probe with weather, calculator, and time tools.

## Which tools are governed

`IntegratedRealtimeRunner` routes tool calls by how the tool was registered:

| Registered as | Dispatch | Policy applied |
|---------------|----------|----------------|
| `adk_tool(...)` — an ADK `Tool` | The integration policy pipeline | Configured plugins, then the governed path on the rewritten arguments, transcript recording, tool-event persistence |
| A native realtime handler | `RealtimeRunner` dispatch | The governed path |

`ToolBridgeAdapter` remains available for wrapping an ADK `Tool` as a native handler; a tool
wrapped that way is dispatched like any native handler.

### Plugin failures fail closed

If the `before_tool_call` pipeline returns an error, the tool is **refused**:

```json
{ "error": "tool guarded was refused: its before-tool plugin pipeline failed with tool.internal (tool.legacy). Execution is refused rather than proceeding without policy." }
```

Authorization, redaction, and policy live in before-tool plugins, so a broken guard refuses
the call instead of letting it run unguarded.

If the `after_tool_call` pipeline returns an error, the tool has already run, but its result
is **withheld**, since result redaction and screening live in after-tool plugins. The model
receives:

```json
{
  "status": "result_withheld",
  "error": "tool 'guarded' ran, but its after-tool pipeline failed with tool.internal (tool.legacy), so its result is withheld; do not call it again for this request."
}
```

The message states that the tool ran, so the model does not repeat a side effect. Both
messages name the plugin error's component, category, and code; its message is sent only with
`expose_tool_error_messages(true)`.

### The governed path

Every realtime dispatch runs the same governed path as `LlmAgent`
(`adk_core::authorize_tool_call`): the kill switch, the `ToolPolicy`, and confirmation, on the
call's final arguments. There is no ungoverned mode: a runner built without `tool_governance`
governs its calls under `RunConfig::default()`, as an agent under a default `Runner` is governed.

| Runtime | Where the governance comes from | Without configuration |
|---------|---------------------------------|-----------------------|
| `RealtimeAgent` under a `Runner` | The run's `RunConfig`: `tool_policy`, `governance`, confirmation handler, approvals, approval store | The runner's defaults |
| `RealtimeRunner` | `RealtimeRunnerBuilder::tool_governance(run_config, approval_scope)` | `RunConfig::default()`, scoped to app `realtime`, user `anonymous` |
| `IntegratedRealtimeRunner` | `IntegratedRealtimeRunnerBuilder::tool_governance(run_config)`, scoped to the runner's identity | `RunConfig::default()`, scoped to the runner's identity |

Each part of the governed path applies with or without `tool_governance`:

| Control | Set with | Default |
|---------|----------|---------|
| Kill switch | `governance(control)` on either runner builder, or the controls of the `tool_governance` config | The runner creates its own; `governance()` on the runner returns it |
| `ToolPolicy` | The `tool_governance` config's `tool_policy` | None: every call is allowed |
| Confirmation | `require_tool_confirmation(name)`, `require_tool_confirmation_for_all()`, or `tool_confirmation_policy(policy)` on `RealtimeAgentBuilder` and both runner builders; a policy's `RequireApproval` | No tool needs confirmation |
| Acting identity | The `tool_governance` config's `acting` settings and the builder's `agent_name` | `urn:adk:agent:{app}/{agent_name}` |

A freeze reaches a session that is already open: the next call the model makes is not run, and
`RealtimeRunner::run` ends with the `governance.frozen` error.

```rust
use adk_realtime::RealtimeRunner;
use adk_realtime::config::ToolDefinition;
use adk_realtime::model::BoxedModel;

fn build(model: BoxedModel) -> adk_realtime::Result<RealtimeRunner> {
    let runner = RealtimeRunner::builder()
        .model(model)
        .tool_fn(ToolDefinition::new("refund"), |_call| Ok(serde_json::json!({ "ok": true })))
        .require_tool_confirmation("refund")
        .build()?;
    // An operator stops every tool call of the open session.
    runner.governance().freeze("incident 4012");
    Ok(runner)
}
```

#### Confirmation in a live session

A live audio session cannot pause for a person to click approve. A call that needs confirmation
is decided by whatever the governance config provides, and is never run without a decision:

| The governance config has | What happens to the call |
|---------------------------|--------------------------|
| A `ToolConfirmationHandler` | The handler decides while the session keeps running; an approval runs the call, a denial answers it as not run |
| A `ToolApproval` in `tool_approvals` for the call's fingerprint | The approval decides it |
| An `ApprovalStore` or `ApprovalService` | The call is held: answered `{"error": "Tool '<name>' requires confirmation: ...", "status": "confirmation_pending"}`, with `expiresAt` when the policy set an approval window, recorded for an approver, and run when the model issues it again after the decision (`IntegratedRealtimeRunner` resumes it itself with `resume_held_calls`) |
| None of these, on an `IntegratedRealtimeRunner` with a `session_service` | The call is held in the session and surfaced as `ToolConfirmationRequested`; a later runner whose config holds a decision resumes it with `resume_held_calls` |
| None of these | The call is refused with an answer the model can speak — `"Tool '<name>' requires confirmation: <reason>. Nobody can approve it in this session, so it was not run. Tell the user it needs a person's approval and do not call it again."` — and a `warn` event names the tool. Configure a handler or an approval store through `tool_governance` to approve such calls |

`RealtimeAgent` holds a call that needs confirmation in the session, as `LlmAgent` does, and
resumes it at the start of a later run that has a decision. The resumed call keeps the approval
window recorded when it was held: an approval after it closed declines the call.

```rust
use adk_core::{ApprovalScope, DeclarativePolicy, RunConfig};
use adk_realtime::RealtimeRunner;
use adk_realtime::model::BoxedModel;
use std::sync::Arc;
use std::time::Duration;

fn build(model: BoxedModel) -> adk_realtime::Result<RealtimeRunner> {
    RealtimeRunner::builder()
        .model(model)
        .tool_governance(
            RunConfig::builder()
                .tool_policy(Arc::new(DeclarativePolicy::builder().allow("get_weather").build()))
                .build(),
            ApprovalScope::new("voice", "user-1", "call-42"),
        )
        .tool_timeout(Duration::from_secs(30))
        .build()
}
```

| Situation | What the provider receives |
|-----------|----------------------------|
| Arguments are not a JSON object | `{"error": "Tool '<name>' was not run: its arguments are not valid JSON (...)"}` — the tool does not run with `{}` |
| The policy denies the call | `{"error": "Tool '<name>' denied by policy: <reason>"}` |
| The call needs confirmation and no decision exists | `{"error": "Tool '<name>' requires confirmation"}`; `RealtimeAgent` also emits an event carrying the `ToolConfirmationRequest`, and the request is recorded in the approval store. With nothing that could decide it, a runner refuses it instead (see [Confirmation in a live session](#confirmation-in-a-live-session)) |
| The tool runs past its timeout (default five minutes) | `{"error": "Tool '<name>' timed out after ..."}`; a `NonIdempotent` ADK tool under `RealtimeAgent` is answered `{"status": "outcome_unknown", "detail": "Tool '<name>' timed out after .... The call may have taken effect; ..."}`, as `LlmAgent` answers it |
| The run's action ledger already holds the call (`RealtimeAgent`) | `{"status": "already_succeeded", ...}`, `{"status": "already_failed", ...}`, or `outcome_unknown` — the tool does not run again |
| The run's tool-call budget is spent (`RealtimeAgent`) | `{"error": "not run: <budget error>"}`; the session ends with the `budget.*` error |
| An ADK tool fails | `{"error": "tool '<name>' failed: <component>.<category> (<code>)"}` — the message stays out unless `expose_tool_error_messages(true)` is set |
| A native handler fails | `{"error": "tool '<name>' failed"}` — the message stays out unless `expose_tool_error_messages(true)` is set |
| The result screen withholds the result | `{"status": "result_withheld", "error": "tool '<name>' ran, but its result was withheld: <reason>; ..."}` |
| The kill switch is frozen | Nothing — the session ends with a `governance.frozen` error |

`RealtimeAgent` brackets a `ToolEffect::NonIdempotent` call with the run's action ledger
(`RunConfig::action_ledger`), as `LlmAgent` does: the call is begun under its
`ToolContext::idempotency_key()` after authorization, the kill switch is checked again after the
ledger write, and the outcome is recorded when the tool returns. A call the provider issues twice
under the same call ID runs once, and a call that timed out keeps its begun record, so a replay
is answered `outcome_unknown` instead of running again. Each call also counts against the run's
`RunBudget::max_tool_calls`. `IntegratedRealtimeRunner` does the same for its ADK tools under
the governance configuration (`action_ledger`, `budget_tracker`). A `RealtimeRunner`
native handler is neither ledgered nor counted against a budget.

`RealtimeAgent` and `IntegratedRealtimeRunner` record each answer in the session with the
[tool result status](../tools/function-tools.md#tool-result-status) `LlmAgent` gives it: `not_run`, `refused`, `held`,
`failed`, `withheld`, or `outcome_unknown` for a `NonIdempotent` tool that ran past its timeout
(a `ReadOnly` or `Idempotent` one is `failed`). A `NonIdempotent` call that times out after its
delegate held a call is not held: the delegate's request is withdrawn, as in `LlmAgent`. A native
handler's result goes to the provider session only and carries no status.

A held call's request names the runner's acting agent (`urn:adk:agent:{app}/{agent_name}`
unless the run configures a principal) and the tool's origin. An ADK tool carries its own
`Tool::origin()`; a native handler carries `REALTIME_HANDLER_ORIGIN` (`realtime`) and a digest
of its `ToolDefinition`, so an approval of a handler's call never authorizes a `Tool` of the
same name and stops applying when the handler's description or parameters change. Build a
pre-approval for a handler's call with `ToolDefinition::handler_origin`:

```rust
use adk_core::{RunConfig, ToolApproval, ToolConfirmationRequest};
use adk_realtime::config::ToolDefinition;
use serde_json::json;

/// Approves `refund` of order A-1 for the runner whose `agent_name` is "voice" in app "shop".
fn preapprove(refund: &ToolDefinition) -> RunConfig {
    let acting = RunConfig::default().acting_context_for("shop", "voice", "alice");
    let key = ToolConfirmationRequest::new(refund.name.clone(), json!({ "order": "A-1" }))
        .with_origin(refund.handler_origin())
        .with_acting_context(acting)
        .fingerprint();
    RunConfig::builder().tool_approval(key, ToolApproval::approve()).build()
}
```

An error message can quote credentials, internal hosts, or upstream bodies, and the provider
can speak it to the user and the session stores it, so by default it reaches neither.
`expose_tool_error_messages(true)` on `RealtimeAgentBuilder`, `RealtimeRunnerBuilder`, or
`IntegratedRealtimeRunnerBuilder` sends it. Exposing a message to the model and logging it are
separate: every failure is logged by its content-free part (an `AdkError`'s
`diagnostics()`, a native handler error's kind), and the message is added only under the payload
rule — the run's `RunConfig::record_payloads` for `RealtimeAgent`, and the `record_payloads` of the
`tool_governance` config for `RealtimeRunner` and `IntegratedRealtimeRunner`. A runner built
without `tool_governance` never logs the message.

## Screening tool results

Each runtime takes a `ToolResultScreen` (`adk_core`) that sees every tool result before the
model and the session do, and can rewrite it or withhold it:

| Runtime | Builder method | Where the screen runs |
|---------|----------------|-----------------------|
| `RealtimeAgent` | `tool_result_screen(screen)` | After the after-tool hooks and callbacks, before the tool event is yielded and the result is sent |
| `RealtimeRunner` | `tool_result_screen(screen)` | On each native handler's result or error response, before `function_call_output` is sent |
| `IntegratedRealtimeRunner` | `tool_result_screen(screen)` | After the plugin pipeline, before the transcript records the call, the tool event is persisted, and the result is sent; native handlers as `RealtimeRunner` |

A screen that withholds a result, or returns `Err` because it cannot decide — its redaction
service is down, for example — replaces the result with a `result_withheld` response, so the
runtime fails closed. `adk-guardrail`'s `ToolGuardrailSet` is a screen, so the tool-result
guardrails `LlmAgent` runs through `tool_guardrails` apply here unchanged:

```rust
use adk_core::Tool;
use adk_guardrail::{PiiRedactor, ResultTextGuardrail, ToolGuardrailSet};
use adk_realtime::RealtimeAgent;
use adk_realtime::model::BoxedModel;
use std::sync::Arc;

fn build(model: BoxedModel, lookup_order: Arc<dyn Tool>) -> adk_core::Result<RealtimeAgent> {
    RealtimeAgent::builder("voice")
        .model(model)
        .tool(lookup_order)
        .tool_result_screen(Arc::new(
            ToolGuardrailSet::new().with(ResultTextGuardrail::new(PiiRedactor::new())),
        ))
        .build()
}
```

A hand-written screen implements `ToolResultScreen::screen_result(tool_name, args, result)`,
returning `Ok(result)` to deliver, possibly rewritten, or `Err(reason)` to withhold.

The session keeps running while a call is held, so a decision recorded in the approval store
authorizes the call when the model issues it again.

## Screening the model's output

With the `guardrails` feature, `output_guardrails` screens each completed model turn with an
`adk-guardrail` `GuardrailSet`, as `LlmAgent` screens final text:

```toml
[dependencies]
adk-realtime = { version = "3.1.0", features = ["openai", "integration", "guardrails"] }
adk-guardrail = "3.1.0"
```

| Runtime | What is screened | A transform | A block |
|---------|------------------|-------------|---------|
| `RealtimeAgent` | The model's completed text and transcripts, before the final event reaches the client or the session | Rewrites the text | Interrupts the response, ends the run with the guardrail's error and closes the session |
| `IntegratedRealtimeRunner` | Each completed turn's text, or its audio transcript when it produced no text, before it reaches the session and memory | Replaces the persisted text | Interrupts the response, persists nothing of the turn, and `next_event` returns `RealtimeError::OutputBlocked { guardrail, reason }` |

The screen runs on the completed turn: the text and transcript deltas streamed before it have
already reached the client, and a block replaces the turn's closing event with the error.

```rust
use adk_guardrail::{GuardrailSet, PiiRedactor};
use adk_realtime::model::BoxedModel;
use adk_realtime::{IntegratedRealtimeRunner, RealtimeAgent};

fn agent(model: BoxedModel) -> adk_core::Result<RealtimeAgent> {
    RealtimeAgent::builder("voice")
        .model(model)
        .output_guardrails(GuardrailSet::new().with(PiiRedactor::new()))
        .build()
}

fn runner(model: BoxedModel) -> adk_realtime::Result<IntegratedRealtimeRunner> {
    IntegratedRealtimeRunner::builder()
        .model(model)
        .identity("voice", "user-1", "session-1")
        .output_guardrails(GuardrailSet::new().with(PiiRedactor::new()))
        .build()
}
```

`RealtimeRunner` has no output guardrails.

## Tool callbacks on the direct agent

`RealtimeAgent` applies before- and after-tool callbacks with the same contract as the
standard agent loop. A runner's plugin `before_tool`, `after_tool`, `before_agent`, and
`after_agent` callbacks run ahead of the agent's own:

| Callback returns | Effect |
|------------------|--------|
| `Ok(None)` | The tool runs |
| `Ok(Some(content))` from a *before* callback | The content becomes the result; **the tool does not run** |
| `Err(e)` from a *before* callback | The tool does not run, after-callbacks are skipped, and the result is `{"error": "tool '<name>' was not run: a before-tool callback failed with <component>.<category> (<code>)"}` |
| `Ok(Some(content))` from an *after* callback | The content replaces the tool's result |
| `Err(e)` from an *after* callback | The result is withheld: a `result_withheld` response telling the model the tool ran |

A callback that refuses on purpose returns its reason as `Ok(Some(content))`; an `Err` is a
failure, and its message reaches the model only with `expose_tool_error_messages(true)`.

A callback's `Content` is converted to the JSON result the provider expects: a
`FunctionResponse` part contributes its payload, anything else contributes its text under a
`result` key.

## Realtime tool context

A tool invoked from `RealtimeAgent` sees the same capabilities it sees under a `Runner`:

| Capability | Source |
|------------|--------|
| `user_scopes()` | The parent invocation context |
| `get_secret(name)` | The parent invocation context |
| `shared_state()` | The parent invocation context |
| `search_memory(query)` | The parent's memory service |
| Identity (`app_name`, `user_id`, `session_id`, `branch`) | The parent invocation context |

A tool bridged through `IntegratedRealtimeRunner` runs with a `RealtimeToolContext` instead
(see [Bridged tools](#bridged-tools-any-adk_coretool)).

## Tool concurrency

Tools run beside the event stream on every runner. Which of them run beside each other
depends on the tool:

| Call | Runs |
|------|------|
| An `adk_core::Tool` that is read-only (`is_read_only`), concurrency-safe (`is_concurrency_safe`) and in no batch (`batch_group`) — the rule `LlmAgent` uses, `adk_core::tool_may_overlap` | Beside other such calls, up to `max_concurrent_tools` (default 4) |
| Any other `adk_core::Tool` | Alone, in the order the model made the calls. A tool declares nothing by default, so it runs alone |
| A tool that names a `resource_lane` | Once it has the lane, which it takes after its approval and before its timeout starts |
| A native handler on `RealtimeRunner` | Beside other calls, up to `max_concurrent_tools`. Set it to 1 when handlers must not overlap |
| A native handler on `IntegratedRealtimeRunner` | Alone |

| Runtime | Bound set with | Where a tool runs |
|---------|----------------|-------------------|
| `RealtimeAgent` | `max_concurrent_tools(n)` on the builder | On the agent's event loop |
| `RealtimeRunner` | `RunnerConfig::max_concurrent_tools` | On the runner's event loop |
| `IntegratedRealtimeRunner` | `RunnerConfig::max_concurrent_tools` | On a task of its own; `concurrent_tool_dispatch(false)` runs it inside `next_event`, which then returns no event until it ends |

```rust
use adk_realtime::RealtimeRunner;
use adk_realtime::model::BoxedModel;
use adk_realtime::runner::RunnerConfig;

fn build(model: BoxedModel) -> adk_realtime::Result<RealtimeRunner> {
    RealtimeRunner::builder()
        .model(model)
        .runner_config(RunnerConfig {
            auto_execute_tools: true,
            auto_respond_tools: true,
            max_concurrent_tools: 3,
        })
        .build()
}
```

These properties follow:

- **Event intake continues during tool execution.** Audio deltas, transcripts, and
  interruptions are handled while tools run, so a handler that waits on something arriving
  later in the session does not deadlock it.
- **One follow-up response, after the last output.** When tool output is sent
  automatically, the model is owed a single `create_response`. It is issued once both the
  dispatching response has closed and every dispatched tool has reported — in either
  order, since a response can close while tools are still running.
- **A repeated call waits for the first.** A call ID the provider delivers again while its
  tool runs is taken up after that run, so an action ledger answers it from the record.
- **An interruption does not cancel a tool.** A tool that is running when the user interrupts
  continues, and its result is sent under its call ID. No response is requested while the user
  has the floor.
- **A panic is an answer.** A tool that panics is answered with an error, and the session goes
  on. A non-idempotent one is recorded as an unknown outcome, as one that times out is.
- **A tool outlives its session's end.** One that is running when the session closes finishes
  and is recorded; its result is not sent, as nothing is there to take it. The same holds when
  the run fails, on a provider error, a guardrail block or a spend refusal: the error is
  reported after the running tools are recorded, and a call that has not started does not
  start. The wait is bounded by the tool timeout. A call that still waits for an approval by
  then is given up, and a later approval starts nothing.
- **A result survives a reconnect.** With [session recovery](recovery.md), a result that
  arrives while the session reconnects is delivered to the session that takes over.

> **Important:** the bound governs concurrency, not parallelism. On `RealtimeAgent` and
> `RealtimeRunner` handlers share the event loop's task, so a handler that blocks the thread —
> synchronous file or network I/O, heavy computation — still stalls the loop. Use
> `tokio::task::spawn_blocking` for those.

## Disconnect policy

The runner does not reconnect automatically. On transport loss it lets dispatched tools
finish, calls `EventHandler::on_disconnect`, and returns from `run`:

```rust
use adk_realtime::Result;
use adk_realtime::runner::EventHandler;

struct Reconnecting;

#[async_trait::async_trait]
impl EventHandler for Reconnecting {
    async fn on_disconnect(&self) -> Result<()> {
        tracing::warn!("realtime transport ended");
        Ok(())
    }
}
```

Register it with `RealtimeRunner::builder().event_handler(Reconnecting)`. A caller that pulls
events with `next_event` does not get `on_disconnect`; once `next_event` returns `None`,
`RealtimeRunner::disconnect_reason()` reports why the provider ended the stream.

Reconnection stays with the caller because it requires deciding what context to replay
and, on Gemini, whether a stored resumption token is still valid. The `on_disconnect` hook
exists so transport loss can be told apart from a graceful `close` — `run` returns
`Ok(())` for both.

Next: [Multimodal →](multimodal.md)
