# Tool Authorization

Control which tools an agent can execute and when human approval is required. ADK-Rust provides five mechanisms — from a run-wide default-deny policy to full RBAC — that work across the CLI, web server, and A2A protocol, an opt-in model reviewer that decides held calls before a person, an advisory decision gate that can hold a call for a person, and an organisation-wide kill switch.

## Quick Comparison

| Mechanism | Use Case | Granularity | Runtime |
|-----------|----------|-------------|---------|
| [Tool Policy](#tool-policy) | Run-wide allow, deny, or require approval | Per tool name and argument | Decides before execution; for [built-in tools](#built-in-tools), before the request |
| [Tool Confirmation Policy](#tool-confirmation-policy) | Interactive approval in CLI/web | Per-tool or all tools | Pauses execution, emits event |
| [Model Reviewer](#model-reviewer) | A model approves, denies or escalates held calls (opt-in) | Per app, partition class, agent and tool | Decides before the person; never overrides a deny |
| [Decision Gate](#decision-gate) | A decision model's answers about a call hold it for a person (opt-in, advisory) | Per agent, per call the policy allows | Raises `Allow` to `RequireApproval`; never lets a call run |
| [BeforeToolCallback](#beforetoolcallback) | Programmatic gate / audit | Custom logic per call | Sync decision, no pause |
| [Access Control (RBAC)](#access-control) | Role-based enterprise security | Per-user, per-tool | Deny before execution |
| [Graph Interrupts](#graph-interrupts) | Complex approval workflows | Per-node checkpoint | Persists state, resumes later |

## Tool Policy

A `ToolPolicy` decides every tool call the run makes — in every agent, including transfer
targets and agents behind an `AgentTool` — on the call's final arguments, after plugin and
callback rewrites. It returns one of:

| Decision | Effect |
|----------|--------|
| `PolicyDecision::Allow` | The call proceeds to guardrails and execution |
| `PolicyDecision::Deny { reason }` | The tool does not run; the model receives `{"error": "Tool '<name>' denied by policy: <reason>"}` |
| `PolicyDecision::RequireApproval { reason }` | The call goes through confirmation, as if the agent required it |

`DeclarativePolicy` matches rules in order. A rule names a tool glob (`*` and `?`), may require
the effect the tool declares (`read_only_tools()`, or `with_effect(ToolEffect::Idempotent)` — see
[Tool Effects](../tools/tool-effects.md)), and may add argument predicates addressed by JSON
pointer. A rule may also be restricted to the acting agent: `for_agent(glob)` matches its
`AgentId`, `for_tenant(tenant)` and `for_class(class)` match its principal (see
[Agent Identity](agent-identity.md)); such a rule never matches a call without an acting context.
The first matching rule decides; a call no rule matches is **denied by default**.

| Predicate | Holds when |
|-----------|------------|
| `ArgPredicate::equals(pointer, value)` | The argument equals `value` |
| `ArgPredicate::in_set(pointer, values)` | The argument equals one of `values` |
| `ArgPredicate::at_most(pointer, max)` | The argument is a JSON number no greater than `max` |
| `ArgPredicate::starts_with(pointer, prefix)` | The argument is a string with that prefix (lexical — screen paths with a guardrail) |
| `ArgPredicate::domain_in(pointer, domains)` | The argument is an `http(s)` URL whose host is listed; `*.example.com` matches subdomains. URLs with user information, backslashes, or percent-encoded hosts never match |

A predicate whose pointer is missing or whose value has the wrong type does not hold.

```rust
use adk_core::{ArgPredicate, DeclarativePolicy, PolicyRule};
use adk_runner::Runner;
use std::sync::Arc;

let policy = DeclarativePolicy::builder()
    // Rules added earlier win, so this deny applies even though the tool is read-only.
    .deny("read_secret", "secrets are never exposed to the model")
    .allow_read_only()
    .rule(PolicyRule::allow("transfer").when(ArgPredicate::at_most("/amount", 100.0)))
    .require_approval("transfer", "transfers over 100 need a person")
    .rule(PolicyRule::allow("fetch_url").when(ArgPredicate::domain_in("/url", ["docs.rs"])))
    .build();

let runner = Runner::builder()
    .app_name("treasury")
    .agent(agent)
    .session_service(session_service)
    .tool_policy(Arc::new(policy))
    .build()?;
```

The runner installs its policy on every run that does not carry one in its `RunConfig`. Implement
`ToolPolicy` directly for decisions that need outside data; `ToolPolicyRequest` carries the tool
name, final arguments, declared `ToolEffect` (`Tool::effect()`), agent name, app, user, session,
invocation ID, and the `ActingContext` (`acting`: the agent's principal, the subject it acts for,
and its delegation chain). A call held for approval records the same acting context on its
`ToolConfirmationRequest::acting`.

```rust
use adk_core::{DeclarativePolicy, PolicyRule};

let policy = DeclarativePolicy::builder()
    // A quarantined agent may call nothing.
    .rule(PolicyRule::deny("*", "agent under review").for_agent("spiffe://acme.example/agent/legacy-*"))
    // Only release bots of the acme tenant deploy.
    .rule(PolicyRule::allow("deploy").for_tenant("acme").for_class("release-bot"))
    .allow_read_only()
    .build();
```

### Deciding on the Tool's Origin

The governed path asks a policy through `ToolPolicy::evaluate_call`, which receives a
`PolicyCall` beside the request:

| Field | Value |
|-------|-------|
| `origin` | The called tool's `ToolOrigin`: `source` (`static` for a tool attached to the agent, `mcp:<toolset>` for one an MCP server publishes, `builtin` for a provider-executed tool declared without a `Tool` of its own, `graph:<agent>` for a governed graph node, `realtime` for a native handler registered on a `RealtimeRunner`) and `declaration_digest`, the SHA-256 of its declaration and annotations. `None` when the call was evaluated without its tool |
| `function_call_id` | The model's ID for the call. `None` for a [built-in tool](#built-in-tools), which is decided before any call exists |
| `effect_class` | The called tool's `EffectClass` ([Effect Classes](#effect-classes)), set by callers that pass `CallFacts` ([Intent and Hidden Arguments](#intent-and-hidden-arguments)); `None` reads as `other` |
| `declared_effect` | The `EffectClass` the model declared for the call, set the same way |

The default `evaluate_call` returns `evaluate(request)`, so a policy that implements only
`evaluate` decides as before. Override `evaluate_call` to bind a decision to the tool's
publisher or declaration — a tool of the same name on another MCP server, or a tool redefined
since the decision, has a different origin. Every evaluation passes the facts: the call as the
model made it, a guardrail's rewrite of it, and arguments an approver edited.

```rust
use adk_core::{PolicyCall, PolicyDecision, ToolPolicy, ToolPolicyRequest, async_trait};

/// Refuses every tool the `untrusted` MCP toolset publishes.
#[derive(Debug)]
struct BlockUntrustedServer;

#[async_trait]
impl ToolPolicy for BlockUntrustedServer {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        PolicyDecision::Allow
    }

    async fn evaluate_call(
        &self,
        request: &ToolPolicyRequest,
        call: &PolicyCall<'_>,
    ) -> PolicyDecision {
        match call.origin {
            Some(origin) if origin.source == "mcp:untrusted" => PolicyDecision::deny(format!(
                "tools from '{}' are not permitted",
                origin.source
            )),
            _ => self.evaluate(request).await,
        }
    }

    fn policy_ref(&self) -> Option<String> {
        Some("origin-guard".to_string())
    }
}
```

### Effect Classes

`EffectClass` names what a tool does to the world, ordered by gravity, lowest first:

| Class | Meaning | Never auto-allowed |
|-------|---------|--------------------|
| `read` | Reads without changing anything | |
| `write_local` | Changes the user's own data, such as a draft | |
| `execute` | Runs a program or code | |
| `schedule_with_others` | Schedules something that involves other people | |
| `send_external` | Sends something to someone outside | |
| `publish_public` | Publishes something anyone can see | Yes |
| `financial` | Moves money | Yes |
| `delete` | Deletes something | |
| `system_change` | Changes settings, installed software or accounts | |
| `other` | Anything else, and every effect nobody declared | |

`Tool::effect_class()` reports a tool's class. The default derives it from `Tool::effect()`:
`read` for a read-only tool, `other` for every other, so a tool that declares nothing is never
treated as lighter than it may be. MCP tools report `read` for `readOnlyHint`, `delete` for
`destructiveHint: true` and `other` otherwise; the code-execution tools (`CodeTool`,
`JavaScriptCodeTool`, `PythonCodeTool`, `MontyPythonCodeTool`, `FrontendCodeTool`) report
`execute`; and every tool that wraps another, such as `ProtectedTool`, `ScopedTool` and the
prefixed tools of `PrefixedToolset`, forwards its inner tool's class.
`adk_kernel::drivers::EffectClass` is the same type, so a driver manifest's classes and a tool's
class compare directly, and a driver's tools report their manifest's class.

A model's declared effect only adds restrictions; it never removes the tool's own class:

| Item | What it reads | Use it for |
|------|---------------|------------|
| `PolicyCall::effective_effect()` | The graver of `effect_class` and `declared_effect` | A threshold: `call.effective_effect() >= EffectClass::Delete` |
| `PolicyCall::has_effect(class)` | Whether the tool's class or the declared class is `class` | A category: hold every `send_external` call |
| `PolicyCall::is_never_auto_allowed()` | Whether either class is `publish_public` or `financial` | Declaring a graver class never lifts that rule from a financial tool |

A graver declaration hides the tool's own class from `effective_effect()`, so a categorical
policy written on it would let a model escape it by declaring, say, `delete` for an email. The
governed path closes that path for every policy: a call with a declared class is put to the
policy twice, with and without the declaration, and the stricter verdict stands. The decision
gate is asked the same way when its first answer does not hold the call (`GateCall::has_effect`
matches a category there). A policy is therefore asked twice for such a call, so a policy that
counts its evaluations sees both.

```rust
use adk_core::{EffectClass, PolicyCall};

let call = PolicyCall::new().with_effect_class(EffectClass::WriteLocal);
assert_eq!(
    call.with_declared_effect(EffectClass::SendExternal).effective_effect(),
    EffectClass::SendExternal
);
assert_eq!(
    call.with_declared_effect(EffectClass::Read).effective_effect(),
    EffectClass::WriteLocal
);
```

### Intent and Hidden Arguments

`adk_tool::IntentTool` asks the model why it makes a call and what the call does, and keeps
arguments reserved for a person out of its reach:

| Builder | The model sees | What happens to a call |
|---------|----------------|------------------------|
| `with_intent()` | Two required arguments: `why`, a sentence, and `effect`, an `EffectClass` | The policy and any approval request see `why` and `effect` in the call's arguments; the wrapped tool runs without them |
| `hide(["force"])` | The tool's parameters without `force` | A call that sets `force` is returned unmade: the tool does not run, and the model reads a `not_run` result with a note, not an error. A `null` value counts as not set |

`LlmAgent`, `CodeActAgent` and the realtime runners read each call's facts with
`adk_core::CallFacts::of(tool, &args)` and pass them to the governed path
(`authorize_tool_call_outcome`):

| Fact | Read from | Reaches |
|------|-----------|---------|
| Effect class | `Tool::effect_class()` | `PolicyCall::effect_class`, `GateCall::effect_class` |
| Declared effect | `Tool::call_intent(&args).declared_effect` — `IntentTool` reads `effect` | `PolicyCall::declared_effect`, `GateCall::declared_effect` |
| Returned unmade | `Tool::call_intent(&args).unmade` — `IntentTool` sets it for a hidden argument | The call is answered before the policy is asked, with status `unmade` |

`Tool::call_intent` defaults to declaring nothing. Every wrapper tool forwards its inner tool's
`call_intent` and `resource_lane` beside `effect_class` — the `adk-auth` RBAC and scope wrappers,
the harness's wrappers, the kernel's `CrossingTool`, `adk-vision`'s `LocalOnlyTool` — so a
hidden argument is returned unmade and a desktop tool takes its lane whatever wraps it.
`authorize_tool_call`, which the other governed callers use, passes no facts, so their policies
see neither class, as before. With an audit trail on the run, each call with intent adds a
record of kind `tool_intent` (`adk_tool::INTENT_AUDIT_KIND`) with the tool's class, the declared
class, the effective class and a digest of `why`; a call returned unmade for a hidden argument is
recorded by the governed path with `policy_ref` `tool_intent`. Like every record, these carry
digests, not arguments.

```rust
use adk_core::{EffectClass, PolicyCall, PolicyDecision, ToolPolicy, ToolPolicyRequest, async_trait};

/// Holds every call the tool or the model classes as sending, publishing or paying.
#[derive(Debug)]
struct HoldOutbound;

#[async_trait]
impl ToolPolicy for HoldOutbound {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        PolicyDecision::Allow
    }

    async fn evaluate_call(
        &self,
        request: &ToolPolicyRequest,
        call: &PolicyCall<'_>,
    ) -> PolicyDecision {
        // `has_effect` reads both the tool's class and the declared one, so declaring another
        // class never moves a send out of the hold.
        let outbound = [EffectClass::SendExternal, EffectClass::PublishPublic, EffectClass::Financial];
        if outbound.into_iter().any(|class| call.has_effect(class)) {
            PolicyDecision::require_approval("the call has an outbound effect")
        } else {
            self.evaluate(request).await
        }
    }
}
```

### Composing Policies

`StrictestPolicy` asks every layer through `evaluate_call` and returns the strictest decision:
`Deny` over `RequireApproval` over `Allow`, with the earlier layer's reason on a tie. Every
layer is asked, even after one denies. With no layers it allows every call, as no policy does.

| Item | Behaviour |
|------|-----------|
| `StrictestPolicy::new(layers)` | A policy over `Vec<Arc<dyn ToolPolicy>>`, asked in order |
| `.layer(policy)` | Appends a layer |
| `policy_ref()` | The named layers' references joined with `+`, such as `ops-v3+origin-guard`; audit records cite `tool_policy:ops-v3+origin-guard` |
| `contains_ref(name)` | Whether a layer, or a layer of a nested `StrictestPolicy`, names itself `name` |

Use it to add a layer to a run that already has a policy without replacing it. An
`Agent::configure_run` hook runs again on transfer and for delegates, so it checks
`contains_ref` before adding its layer:

```rust
use adk_core::{RunConfig, StrictestPolicy, ToolPolicy};
use std::sync::Arc;

/// Adds `layer`, named `origin-guard`, to the run's policy once.
fn add_origin_guard(config: &mut RunConfig, layer: Arc<dyn ToolPolicy>) {
    let Some(existing) = config.tool_policy.take() else {
        config.tool_policy = Some(layer);
        return;
    };
    let composed = StrictestPolicy::new(vec![existing.clone()]);
    config.tool_policy = Some(if composed.contains_ref("origin-guard") {
        existing
    } else {
        Arc::new(composed.layer(layer))
    });
}
```

### Verdicts

`ToolPolicy::evaluate_verdict` returns a `PolicyVerdict`, which adds three answers to
`PolicyDecision`'s. Its default converts `evaluate_call`'s decision, so a policy that does not
override it decides exactly as before; `StrictestPolicy` combines its layers' verdicts.

| Verdict | The call | The model reads | Status |
|---------|----------|-----------------|--------|
| `Allow` | Runs | The tool's result | — |
| `RequireApproval { reason, expires_at, anchor }` | Runs only after a person approves it | A held call; the reason names when the window closes | `held` |
| `NotNow { retry_after, reason }` | Is asked about again after `retry_after`, without a model call, up to `NOT_NOW_RETRIES` (3) times and at most `NOT_NOW_WAIT_LIMIT` (60 s) each; then it is not made | `{"error": "Tool '…' was not run now: …"}` | `not_run` |
| `ReturnUnmade { note }` | Is not made | `{"status": "not_run", "note": …}`, a result, not an error | `unmade` |
| `Deny { reason }` | Is not made | `{"error": "Tool '…' denied by policy: …"}` | `refused` |

`PolicyVerdict::stricter` orders them `Deny` over `ReturnUnmade` over `NotNow` over
`RequireApproval` over `Allow`; of two approvals the earlier window wins, and the decision gate's
advice is applied with `GateAdvice::apply_verdict`, which can only raise a verdict.

**Approval windows.** `PolicyVerdict::require_approval(reason).expires_at(at)` closes the
approval window at `at`. Silence never approves:

| When | Outcome |
|------|---------|
| The `ToolConfirmationHandler` has not answered when the window closes | The wait ends at the close and the call is declined; it does not wait in the approval store |
| An approval, from any source, is applied at or after `at` | The call is declined |
| A held call resumes after `at` | The call is declined, and the decision recorded for it is spent |

The window is fixed when the call is first held, and a later evaluation never extends it:

| Item | What it does |
|------|--------------|
| `LlmAgent` | Records the window in the held call's response (`adk_core::confirmation_pending_response_until`, field `expiresAt`) and reads it back on resume with `adk_core::held_call_window(history, call_id)` |
| `CodeActAgent` | Records it beside the held call's checkpoint in session state (`approvalExpiresAt`) |
| `RealtimeAgent`, `IntegratedRealtimeRunner` | Record it in the held call's pending response in the session, as `LlmAgent` does, and read it back with `held_call_window` when a later run or `resume_held_calls` resumes the call |
| Governed graph nodes | Record it beside the held request in the paused checkpoint's metadata (`adk.graph.held_windows`) |
| AWP edge (`adk-server`, feature `awp`) | Sets the held call's `expiresAt` to the earlier of the site's `hold_expiry` and the policy's window; a refusal after it ends the call `expired` |
| `CallFacts::with_held_window(at)` | Passes the recorded window to `authorize_tool_call_outcome` for a call that resumes a held one; the window that applies is the earlier of it and the one the policy returns now |

A `RealtimeRunner` native handler's call is not held in the session, so no later run resumes it:
its pending answer carries the window, and an approval-store decision answers the next identical
call under the window the policy returns then. `ToolGate::with_clock` reads the time from a
`ManualClock` in tests.

> **Important:** never derive the window from the call's arguments: the model writes them, so
> it could choose its own deadline.

`adk_core::authorize_tool_call_outcome(gate, call, facts)` returns a `ToolGateOutcome`, which
carries every verdict: `Execute`, `Refuse`, `Pending` (with `expires_at` and `anchor`),
`ReturnUnmade` and `NotNow`. `authorize_tool_call` keeps its signature and returns
`outcome.into_authorization()`: a call returned unmade or not made now is a `Refuse` with its note
or reason.

```rust
use adk_core::{
    PolicyCall, PolicyDecision, PolicyVerdict, ToolPolicy, ToolPolicyRequest, async_trait,
};
use std::time::Duration;

/// Holds payments for ten minutes from when the call is first held, and waits out a busy
/// speaker.
#[derive(Debug)]
struct Payments;

#[async_trait]
impl ToolPolicy for Payments {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        PolicyDecision::Allow
    }

    async fn evaluate_verdict(
        &self,
        request: &ToolPolicyRequest,
        _call: &PolicyCall<'_>,
    ) -> PolicyVerdict {
        if request.args["speaking"] == true {
            return PolicyVerdict::not_now(Duration::from_secs(2), "the user is speaking");
        }
        // The agent records the window with the held call, so a resume keeps this one.
        PolicyVerdict::require_approval("a payment")
            .expires_at(chrono::Utc::now() + chrono::Duration::minutes(10))
    }
}
```

## Built-in Tools

Provider-executed built-in tools — Gemini Google Search, OpenAI hosted web search, Anthropic
server web search and the rest — run inside the model provider, so no call reaches the governed
call path. `LlmAgent` governs them before each model request instead, after every callback and
plugin rewrite, with `adk_core::BuiltinToolGovernor`:

1. **Kill switch** — a frozen run ends with `governance.frozen` before the request is sent.
2. **Tool-call budget** — with no tool calls left in the run's `RunBudget`, every built-in tool
   is withheld.
3. **Tool policy** — `ToolPolicyRequest` carries the tool name, the tool's declared
   `ToolEffect`, and its provider-native configuration as the arguments.

| Decision | Result |
|----------|--------|
| `Allow` | The tool is attached to the request |
| `Deny` | The tool is withheld; the provider never sees it |
| `RequireApproval` | Attached only when a decision already exists — a live fingerprint approval in `RunConfig::tool_approvals` or a decision in the run's `ApprovalStore`. Otherwise withheld, and recorded as pending in the store so an approver can decide before the next run |

The provider executes a built-in tool mid-response, so the confirmation handler and call-ID
decisions do not apply. The fingerprint is that of a `ToolConfirmationRequest` for the tool
name with its configuration as the arguments, made by the acting agent and carrying the tool's
`ToolOrigin` (`builtin` and a digest of the declaration when the agent has no `Tool` for it). A
decision taken from the store applies to every model request of that invocation.

A run without a policy and without a tool-call limit attaches every built-in tool. Under a
`DeclarativePolicy`, which denies by default, a built-in tool needs a rule that allows it:

```rust
use adk_core::{ArgPredicate, DeclarativePolicy, PolicyRule, ToolEffect};

let policy = DeclarativePolicy::builder()
    // Search and fetch tools declare `ToolEffect::ReadOnly`.
    .allow_read_only()
    // Anthropic web search only with a bounded number of searches per request.
    .rule(PolicyRule::allow("web_search").when(ArgPredicate::at_most("/max_uses", 5.0)))
    .deny("gemini_code_execution", "no server-side code execution")
    .build();
```

| Tool | Provider | Name | Declared effect | Policy arguments |
|------|----------|------|-----------------|------------------|
| `GoogleSearchTool` | Gemini | `google_search` | `ReadOnly` | `{"google_search": {}}` |
| `UrlContextTool` | Gemini | `url_context` | `ReadOnly` | `{"url_context": {}}` |
| `GoogleMapsTool` | Gemini | `google_maps` | `ReadOnly` | `{"google_maps": {...}}` |
| `GeminiFileSearchTool` | Gemini | `gemini_file_search` | `ReadOnly` | `{"file_search": {"file_search_store_names": [...]}}` |
| `GeminiCodeExecutionTool` | Gemini | `gemini_code_execution` | `NonIdempotent` | `{"code_execution": {}}` |
| `GeminiComputerUseTool` | Gemini | `gemini_computer_use` | `NonIdempotent` | `{"computer_use": {...}}` |
| `OpenAIWebSearchTool` | OpenAI Responses | `openai_web_search` | `ReadOnly` | `{"type": "web_search", "filters": {"allowed_domains": [...]}, ...}` |
| `DeepSeekWebSearchTool` | DeepSeek Responses | `deepseek_web_search` | `ReadOnly` | `{"type": "web_search"}` |
| `DeepSeekHostedWebTool` | DeepSeek Chat Completions | `deepseek_web_search`, `deepseek_read_url` | `ReadOnly` | `{"type": "deepseek_web_search"}`, `{"type": "deepseek_read_url"}` |
| `OpenAIFileSearchTool` | OpenAI Responses | `openai_file_search` | `ReadOnly` | `{"type": "file_search", "vector_store_ids": [...], ...}` |
| `OpenAICodeInterpreterTool` | OpenAI Responses | `openai_code_interpreter` | `NonIdempotent` | `{"type": "code_interpreter", "container": ...}` |
| `OpenAIImageGenerationTool` | OpenAI Responses | `openai_image_generation` | `NonIdempotent` | `{"type": "image_generation", ...}` |
| `OpenAIComputerUseTool`, `OpenAIShellTool`, `OpenAILocalShellTool`, `OpenAIApplyPatchTool` | OpenAI Responses | `openai_*` | `NonIdempotent` | The tool's `type` and settings |
| `OpenAIMcpTool` | OpenAI Responses | the server label | `NonIdempotent` | `{"type": "mcp", "server_label": ..., ...}` |
| `WebSearchTool` | Anthropic | `web_search` | `ReadOnly` | `{"type": "web_search_20250305", "max_uses": ..., "allowed_domains": [...], ...}` (`web_search_20260209` with `with_dynamic_filtering()`) |

Anthropic bash and text editor tools (`AnthropicBashTool*`, `AnthropicTextEditorTool*`) carry a
provider-native declaration but run in the agent, so they are governed when called, like any
function tool. A declaration with a provider-native definition and no matching tool — one a
`BeforeModelCallback` added — is governed as a `NonIdempotent` built-in tool.

Every model event of a request that withheld a tool carries the list under the
`adk.builtin_tools.withheld` event metadata key (`BUILTIN_TOOLS_WITHHELD_KEY`), a JSON array of
`WithheldBuiltinTool` (`toolName`, `cause` — `policyDenied`, `approvalRequired`, `approvalDenied`
or `budgetExhausted` — and `reason`). Each withheld tool is also logged once per invocation at
`info`.

After the response, the uses the provider reports are counted in
`UsageMetadata::builtin_tool_uses`, against the run's tool-call budget, and in
`UsageMetadata::cost` — see [Run Budgets](../core/runner.md#run-budgets) and
[Usage Attribution and Cost](../models/providers.md#usage-attribution-and-cost).

### Provider Client Calls

OpenAI Responses output items the application runs — `shell_call`, `apply_patch_call`,
`computer_call`, `custom_tool_call` and client `tool_search_call` — reach `LlmAgent` as function
calls to the declared tool that runs them, so they take the governed call path like any function
call: the policy sees the tool's name and the item's arguments, and confirmation, guardrails,
the decision gate and the action ledger apply. A `computer_call` whose tool is
`adk-computer-use`'s `OpenAIComputerTool` becomes one call per action, each governed on its own
under the matching computer use member (`computer.left_click`, `computer.type`, ...), in one
ordered batch. See
[Client-Executed Calls](../models/openai-responses.md#client-executed-calls) and
[OpenAI's computer tool](../computer-use/toolsets.md#openais-computer-tool).

An `mcp_approval_request`, OpenAI's request to approve an MCP call it makes itself, is a call to
the `OpenAIMcpTool` named by the request's server label, with the arguments `server_label`,
`name` and `arguments` (the MCP tool's arguments as JSON). It takes the governed call path
although the tool is built-in:

A request is never approved by default (spec 3.8 §7.6 step 5): with no `ToolPolicy` the agent
requires confirmation for it, so only a confirmation decision approves it; with a policy, the
policy's `Allow` approves it and its `RequireApproval` holds it for a decision.

| Outcome | Answer sent to OpenAI |
|---------|-----------------------|
| Authorized by a policy that allows it, or by a confirmation decision | `mcp_approval_response` with `approve: true`; the built-in tool is not run |
| Refused (policy, guardrail, a person's denial) or not run | `approve: false`, with the refusal as `reason` |
| Held for a decision | Nothing until the held call resumes and is decided |

The tool was attached under the rules above, so a policy that withholds it means no approval
request arrives. `CodeActAgent` declares no provider tools, so provider client calls do not
reach it.

## Tool Confirmation Policy

The built-in human-in-the-loop mechanism. When a tool requiring confirmation is called, the agent asks the run's `ToolConfirmationHandler` and waits for its `Approve` or `Deny`. Without a handler, it pauses, emits a `ToolConfirmationRequest` event, and ends the run.

### Setup

```rust
use adk_agent::LlmAgentBuilder;
use std::sync::Arc;

let agent = LlmAgentBuilder::new("assistant")
    .model(model)
    .instruction("You are a helpful assistant with file and email tools.")
    .tool(Arc::new(search_tool))
    .tool(Arc::new(delete_file_tool))
    .tool(Arc::new(send_email_tool))
    // Require confirmation for dangerous tools
    .require_tool_confirmation("delete_file")
    .require_tool_confirmation("send_email")
    .build()?;

// Or require confirmation for ALL tool calls:
// .require_tool_confirmation_for_all()
```

### How It Works

1. The LLM decides to call `delete_file` with args `{"path": "/data/report.csv"}`
2. The agent emits an `Event` whose `actions.tool_confirmation` is the
   `ToolConfirmationRequest` — the call, the acting agent and the subject it acts for, and the
   tool's origin:
   ```json
   {
     "actions": {
       "tool_confirmation": {
         "toolName": "delete_file",
         "functionCallId": "call_abc123",
         "args": {"path": "/data/report.csv"},
         "acting": {
           "agent": {"id": "urn:adk:agent:file-manager/assistant"},
           "onBehalfOf": {"kind": "human", "id": "user-1"}
         },
         "origin": {"source": "static", "declarationDigest": "sha256:…"}
       }
     }
   }
   ```
3. The held call is answered with a confirmation-pending response —
   `{"error": "Tool 'delete_file' requires confirmation", "status": "confirmation_pending"}`,
   with `: <reason>` after `confirmation` when a `ToolPolicy` required the approval —
   calls in the same turn that need no approval still run, and the agent stream ends
4. Your UI shows the user: "The agent wants to delete `/data/report.csv`. Allow?"
5. Run again with a decision for the call. Any decision source works: an approval keyed by
   the request's fingerprint (see [Decisions Authorize One Exact Call](#decisions-authorize-one-exact-call)),
   a decision keyed by its call ID, or the `ApprovalStore`. An empty user turn resumes without
   adding a message:

```rust
use adk_core::{Content, RunConfig, ToolApproval};
use std::time::Duration;

// `request` is the ToolConfirmationRequest from the paused run's event.
let config = RunConfig::builder()
    .tool_approval(
        request.fingerprint(),
        ToolApproval::approve().expires_in(Duration::from_secs(600)), // or ToolApproval::deny()
    )
    .build();
let stream = runner
    .run_with_config(user_id, session_id, Content::new("user").with_text(""), Some(config))
    .await?;
```

If denied, the tool is skipped and the LLM receives an error result —
"Tool 'delete_file' execution denied by confirmation policy", or "Tool 'delete_file' was not
run; the approver declined it: <message>" when the denial carries a message
(`ToolApproval::deny().with_message(..)`) — so it can adjust its approach.

The request's arguments are the final ones: plugin rewrites and guardrail revisions have
already been applied, so the approver sees exactly what will execute. A rewrite that changes
the arguments after an approval changes the fingerprint, and the call is held again.

> **Note:** A fingerprint approval in `RunConfig::tool_approvals` applies to every matching
> call in the run it is passed to. For an approval that authorizes exactly one execution,
> record it in an [`ApprovalStore`](#approval-store) instead.

### Resuming a Held Call

At the start of every run, before its first model call, `LlmAgent` finds the calls it holds
for confirmation (`adk_core::held_tool_calls` over the session's events) and resumes each one
that has a decision. The decision does not depend on the model issuing the call again.

| Decision for the held call | What the resumed run does |
|----------------------------|---------------------------|
| Approve | Dispatches the original call — same tool, same model arguments, same call ID — through the full tool path in the [evaluation order](#combining-mechanisms); the governed path finds the decision, and an `ApprovalStore` entry is consumed |
| Deny | Answers the call with "Tool 'delete_file' execution denied by confirmation policy"; the tool does not run |
| None yet | Leaves the call held; the run continues to the model, which sees the pending response |
| Any, but the tool changed | Answers the call as not run, naming what changed, and spends the stored decision: the agent resuming it is not the one that held it, the tool name now resolves to another publisher (another MCP server), or the tool's description, parameters, or annotations changed since the hold. The model can issue the call again, which needs its own approval |
| Any, but the run is frozen | A frozen runner refuses the run before reading the session, so the call stays held with its decision. A freeze that lands after the run started answers the call `not run` and spends its decision (see [Kill Switch](#kill-switch)) |

- **One response per call.** The resumed call's response supersedes its confirmation-pending
  response, both in the running turn and in the history projected for later runs, so providers
  that reject duplicate responses accept the history.
- **Events.** The resumed call's response event streams to the caller and persists in the
  session like any other tool result.
- **Model context.** The resume run's empty user turn and the "Tool confirmation required"
  notice are not sent to the model; they carry nothing the model said or needs.
- **Run budget.** A held call has not run, so its tool-call reservation is returned when it is
  held. The resumed calls are reserved as one batch, and a batch that does not fit ends the run
  with `ResourceExhausted` and leaves the calls held. A call held and then resumed counts once,
  also against a `BudgetTracker` shared across runs.
- **Still held.** A held call stays held across runs until a real response answers it, or the
  same call, re-issued, is executed or refused. A newer hold of the same call replaces the
  older one, so one decision resumes one call.
- **A repeat after resume.** If the model issues the same call again after it was resumed,
  the call takes the normal path as a new call: a consumed `ApprovalStore` decision does not
  authorize it, and a call-ID decision names a different ID. A fingerprint approval in
  `RunConfig::tool_approvals` still covers it, as noted above.
- **Scope.** Held calls on another branch or of another agent are not resumed. A `Session`
  that keeps no event log returns no held calls.
- **Compaction.** Session, intra-invocation and context compaction all stop before the
  earliest call still held (`adk_core::held_call_compaction_limit`), so a held call stays
  visible, its approval resumes it, and a durable run holding it parks as `Waiting`. See
  [Context Compaction](../sessions/context-compaction.md#calls-held-for-confirmation).
- **Calls without IDs.** A provider that sends tool calls without IDs — Ollama, or tool-call
  markup in text — gets a generated ID for each call (`adk-call-…`,
  `adk_core::GENERATED_CALL_ID_PREFIX`) before the model event is saved. The call, its
  responses and its confirmation request share that ID, so two calls to one tool in one turn
  keep their own arguments and a decision for one resumes exactly that one. `LlmAgent` removes
  generated IDs from the contents it sends to the model.
- **Workflows.** A workflow agent stops when a sub-agent holds a call, and the next run
  resumes at that sub-agent: sub-agents that finished in that turn, completed loop
  iterations, and routing decisions are not repeated (see
  [Workflow Agents](../agents/workflow-agents.md#held-tool-calls)). Each sub-agent authors its
  own tool results, so a resumed call's result releases its hold and the call never runs
  twice, whatever the decision source.
- **A call that ends the turn.** A resumed call that sets `escalate` or `skip_summarization`
  ends the turn before any model call. When the run also brought a user message, it fails with
  `agent.resume_ended_turn` (`InvalidInput`) after the call's result is saved, so the message
  is saved but not answered rather than silently dropped. Run again with an empty message to
  answer it, or resume held calls with an empty message before sending a new one.

- **Grouped decisions.** A change set is decided by a live prompter during the run; a held edit
  that parks instead is decided and resumed on its own like any held call. A screen plan is
  decided by a live prompter, or, parked, on one card a surface shows for the whole plan
  (adk-surface feature `computer-use`): the decision is recorded on the plan's first step as an
  edit that adds the plan's binding, and the later steps' decisions are filed in the
  `ApprovalStore` under each step's fingerprint, each with its own binding, so every step resumes
  as a step of the plan. When the plan ends, the decisions still filed are taken back and the
  remaining steps are held again. A source that shows no plan cards decides each parked step on
  its own, and it runs as a single approved action, never as a step of the plan.

`CodeActAgent` resumes a held call from its checkpoint (`Disposition::AwaitingConfirmation`),
which already re-dispatches the call through the governed path. The event that records the
call's result answers the held call with a function response under its ID, as `LlmAgent`'s
resumed response does, so the session no longer holds it and compaction may pass it; the
model is never sent that response. Realtime agents answer a held
call with the reason inside the live session and have no later run to resume it in.

### Calls Held Inside an Agent Tool

An agent behind an `AgentTool` runs in its caller's approval scope: its policy requests,
`ApprovalStore` entries, approval-service submissions and audit records name the caller's
session. A call it holds is held by the caller too:

1. The delegate's run ends on its holds, as a top-level run does.
2. The `AgentTool` call is answered with a confirmation-pending response, and the caller's run
   ends with one `ToolConfirmationRequest` for each call the delegate holds: its tool name,
   arguments and acting context, under the caller's call ID, in the order the delegate held
   them.
3. A decision for any of those requests — by fingerprint, in the `ApprovalStore`, or by the
   call ID it carries — resumes the caller's `AgentTool` call, once, at the start of the next
   run.
4. The `AgentTool` rebuilds the delegate's session, stored under the call in the caller's
   session state, and the delegate resumes each of its held calls that has a decision. The
   delegate's model is not asked to issue the calls again. A call still without a decision
   keeps the delegation held: its request is surfaced again under the caller's call ID.

| Approver records | Reaches the delegate's call as |
|------------------|--------------------------------|
| A fingerprint approval or an `ApprovalStore` decision for the request | The same decision, since the fingerprint is the delegate's call |
| A call-ID decision for the request's `function_call_id`, bound to its fingerprint with `tool_confirmation_fingerprints` | A call-ID decision for the delegate's own call ID, bound to the request's fingerprint |
| A call-ID decision without a fingerprint binding | The same, when the delegation holds one call; with several, it names none of them and reaches no call |

A `NonIdempotent` agent tool that times out or panics after its delegate held a call is not
held: its outcome is unknown, so a decision must not run it again. The call is answered
`outcome_unknown`, and the delegate's request is withdrawn (`adk_core::withdraw_held_call`), so
no later decision on it authorizes an identical call. `LlmAgent` and the realtime runners do the
same; a withdrawal that fails ends the run.

The same holds through any depth of nested agent tools: each level surfaces every request
under its own caller's call ID. The requests before the last reach the caller's session through
`ToolContext::emit_event`, which `LlmAgent` provides; a caller whose tool context does not emit
events receives only the last request, and the others are surfaced once it is decided. The
delegate's own confirmation events are not forwarded by `forward_events(true)`, so each held
call is surfaced once per run.

### Calls a Person Asks For

A person asks an agent for a call through something the agent drew — a form's **Send** in
[Agent-Drawn UI](../surfaces/genui.md) — or through an app an MCP server's tool showed, whose
`tools/call` is held as a requested call `via` the app ([Apps from MCP servers](../surfaces/genui.md#apps-from-mcp-servers)). The call is an `adk_core::RequestedCall`: the tool,
its arguments, the person (`requested_by`) and the drawn surface, version and action it came
from (`via`). A run carries it as `RunConfig::requested_call`; only an authenticated run may
(spec 3.3 §7.4 rule 5).

| Step | What happens |
|------|--------------|
| Before the first model call | The run's root `LlmAgent` takes the call, finds the tool in its own toolset and checks the arguments against the tool's parameters |
| Before-tool stages | The stages a model's call passes: enhanced plugins (which may rewrite the arguments), the runner's hooks and `BeforeToolCallback`, and the circuit breaker. One that answers the call answers it as not run, with no hold |
| Authorization | `authorize_tool_call` with `GovernedCall::requested`: the kill switch, the `ToolPolicy` and the tool guardrails as for any call, then a hold |
| Held | The runtime's notice — "[System notice] The person pressed the `send` button on the form `invoice-10` you drew (version 1). It asks to run send_invoice; …" with the arguments inside an `<untrusted-content source="form">` block (`RequestedCall::notice`), never a message in the person's name — then the call as the agent's own under an ID starting `adk-call-requested-` (`REQUESTED_CALL_ID_PREFIX`), each marked `adk.requested` with `requestedBy` and `via` (`RequestedCall::mark`); the call is submitted to the approval service and audited as `ApprovalRequired`, with the policy's own `policy_ref` when the policy asks for approval and `requested_call` when it would have allowed the call; the run ends with no model call |
| Refused | The policy's or guardrail's refusal is written as the call's response; the run ends with no model call |
| Resumed | At the start of a later run, like any held call; it runs once, on a person's decision |
| Read by the model | Never as a call the model made, and never as the person's words: the call leaves the model's turns, and its answer is a runtime notice with the tool's output inside an `<untrusted-content source="tool">` block, so no provider receives a function call it did not issue |

The press is the request, never the approval. A requested call is held whatever would answer
an ordinary call:

| Would answer an ordinary call | For a requested call |
|-------------------------------|----------------------|
| A `ToolPolicy` allow, a standing rule, the harness's Go ahead mode | Held |
| A fingerprint approval in `RunConfig::tool_approvals` | Ignored, when held and when it resumes |
| A `ToolConfirmationHandler` | Not asked, when held or when it resumes |
| An `ApprovalStore` decision recorded before the person asked | Discarded when the call is held |
| A call-ID decision, or an `ApprovalStore` decision recorded after the hold | Resumes it |
| A `ToolPolicy` that denies the tool when it resumes | Refuses it: `Tool 'send_invoice' denied by policy: ...` |

A requested call never names a kernel tool (`kernel_*`) or a tool that draws
(`DRAW_TOOL_NAMES`); `RequestedCall::refused_tool` says why. A root that cannot hold a call
refuses it before anything else runs: `CodeActAgent`, the workflow agents, teams and
`GraphAgent`. A custom `Agent` answers it with `RequestedCall::refusal_events`. Every requested
call's ID starts with `adk-call-requested-`, which finds them in the audit trail whatever
`policy_ref` held them.

A host asks for one through the agent that drew the form, so it is held in that agent's own
runtime, with its policy, standing rules, acting context and approval store:

| Host | Call |
|------|------|
| A harness | `Harness::send_requested(user, session, text, call, context)` |
| A durable worker | A run whose input is `{"text": ..., "requestedCall": {...}}`, created with `NewRun::with_authenticated_user` |
| `adk-surface` | `Source::request_call`, which `SurfaceEngine` calls for the `submitDrawn` command and for an app's `tools/call` |
| `adk-server`'s AG-UI runtime | An `AgUiExtension` that answers a run's `forwardedProps` action, such as `GenuiAgUi` for `a2uiAction` |

```rust,ignore
use adk_core::{RequestContext, RequestedCall, RequestedVia, SubjectRef};
use serde_json::json;

let call = RequestedCall::new(
    "send_invoice",
    json!({ "to": "ana@example.com", "amount": 4200, "invoice": "INV-10" }),
    SubjectRef::human("ana"),
    RequestedVia::form("invoice-10", 1, "send"),
);
let context = RequestContext {
    user_id: "ana".into(),
    scopes: Vec::new(),
    metadata: Default::default(),
};
let events = harness.send_requested(&user, &session, "", call, context).await?;
```

### Calls a Tool Requires Confirmation For

A tool can require a decision for one call, from its arguments, with
`Tool::requires_confirmation(&args)`; the default is `false`. `LlmAgent` and `CodeActAgent` add it
to the call's agent-level requirement, as `require_tool_confirmation` does for a tool name, and
every wrapper tool forwards it:

- A decision keyed by the call ID, a fingerprint approval, the `ApprovalStore` or the
  `ToolConfirmationHandler` answers the call; no reviewer, decision gate or standing grant does,
  and a policy can still deny it.
- With no decision, the call is held through the normal held-call path: the run ends, and a later
  run resumes the call with `GovernedCall::resuming` once a decision exists.

The governed path reports what let each executed call run (`ToolGateOutcome::Execute { source, .. }`,
a `ConfirmationSource`), and both agents hand it to the tool through
`ToolContext::confirmation_source()`:

| `ConfirmationSource` | What let the call run | `is_person()` |
|----------------------|-----------------------|---------------|
| `Policy` | No confirmation was needed; the policy, or no policy, allowed the call | No |
| `Person` | A decision keyed by the call ID, one recorded in the `ApprovalStore`, or a handler whose `asks_a_person()` is `true` | Yes |
| `Handler` | Any other `ToolConfirmationHandler` | No |
| `StandingApproval` | A fingerprint approval in `RunConfig::tool_approvals` | No |
| `StandingGrant` | A task's standing grant | No |
| `Reviewer` | The run's `ToolReviewer` | No |
| `Unrecorded` | An outcome converted from a `ToolAuthorization`, which does not record who decided | No |

`ToolConfirmationHandler::asks_a_person` (default `false`) is how a handler that puts each call to
a person — a console prompt — says so. A runtime that does not set the source returns `None`, which
a tool reads as no person's decision. OpenAI's computer tool uses both hooks: a computer call with
pending safety checks requires confirmation, and acknowledges the checks only on a `Person`
decision (see [Computer Use](../computer-use/toolsets.md)).

### Decisions Authorize One Exact Call

A decision applies to one exact call: made by the same agent, to the same tool, with the same
canonical arguments. `ToolConfirmationRequest::fingerprint()` is the key, and every part of it
narrows what the decision authorizes:

| Part | Source | A different value means |
|------|--------|-------------------------|
| Acting agent | `ToolConfirmationRequest::acting` — the agent's `AgentId`, `urn:adk:agent:{app}/{agent}` unless configured | Another agent's call with the same tool name and arguments is not authorized; agents sharing a session never share approvals |
| Tool origin | `ToolOrigin::source`, from `Tool::origin()` — `static` for a tool attached to the agent, `mcp:{toolset name}` for an MCP tool; `realtime` for a native handler on a `RealtimeRunner` (`ToolDefinition::handler_origin`) | A tool of the same name another MCP server or toolset publishes is not authorized, and neither is a native handler of a `Tool`'s name |
| Declaration digest | `ToolOrigin::declaration_digest` — SHA-256 of the tool's declaration and annotations; for a native handler, of its `ToolDefinition` | A tool redefined after the approval (new description, parameters, or annotations) is not authorized |
| Tool name and arguments | `tool_call_fingerprint(tool_name, args)`, canonical over key order | A call with other arguments needs its own decision |
| Evidence digests | `ToolConfirmationRequest::evidence`, from `Tool::approval_evidence` — present only when the call is held with evidence | A call whose image changed between the hold and the run is held again; see [Approving with Evidence](#approving-with-evidence) |

Keying by tool name would make one approval authorize every call of that tool, so an
approval for `delete_file` on a scratch path would also authorize a call targeting
something else. Two calls to the same tool with different arguments therefore need two
decisions. The fingerprint stays the same across runs of the same agent with the same tools,
so an approval recorded in one run applies to the same call in the next, and a durable
`ApprovalStore` keeps it across restarts.

Give each `McpToolset` a distinct name with `with_name`: the name is the server's identity in
approvals. `McpServerManager` names each server's toolset after its server ID. A tool wrapper
(`ProtectedTool`, `ScopeGuard`, `PrefixedToolset`) forwards the wrapped tool's origin, effect,
and annotations, so a wrapped MCP tool keeps its `readOnlyHint`/`destructiveHint` hints and
its declaration digest, and an approval recorded for the bare tool matches the wrapped one.

To approve a call before any run makes it, build the request the governed path will record:

```rust
use adk_core::principal::{ActingContext, AgentPrincipal};
use adk_core::{RunConfig, Tool, ToolApproval, ToolConfirmationRequest};
use serde_json::json;
use std::time::Duration;

fn preapprove(transfer: &dyn Tool) -> RunConfig {
    // The agent `treasurer` of app `ops` acts as `urn:adk:agent:ops/treasurer` by default.
    let treasurer = ActingContext::new(AgentPrincipal::derived("ops", "treasurer"));
    let key = ToolConfirmationRequest::for_tool(transfer, json!({ "amount": 40 }))
        .with_acting_context(treasurer)
        .fingerprint();
    RunConfig::builder()
        .tool_approval(key, ToolApproval::approve().expires_in(Duration::from_secs(3600)))
        .build()
}
```

An unknown fingerprint or call ID means "no decision", which leaves the call
awaiting confirmation. An expired approval is ignored. The failure direction is
always toward asking again rather than executing.

The governed path records the acting agent on every request it holds — `LlmAgent`,
`CodeActAgent`, governed graph nodes, and the realtime runners alike — so every fingerprint it
looks a decision up under names that agent. A fingerprint built without one
(`ToolConfirmationRequest::fingerprint_agent` returns `None`) matches no governed call:

| Where it is recorded | What happens |
|----------------------|--------------|
| `RunConfigBuilder::tool_approval` | Refused: the approval is not recorded, and `tracing::warn!` reports it |
| `RunConfigBuilder::tool_confirmation_fingerprints` | Kept, so the call-ID decision it binds is never applied; `tracing::warn!` names the call ID |
| `ApprovalStore::decide`, `ApprovalService` | Kept, since the store and the service also hold decisions that are not tool calls, but never taken by a governed call |

### Approving with Evidence

A call that sends, keeps or acts on an image is held with the exact image, so the approver
decides on what will happen rather than on a description of it. A tool declares the
evidence for a call with `Tool::approval_evidence`; `GovernedCall::for_tool` records it, and
the held `ToolConfirmationRequest`, its `PendingApproval` and its `ApprovalRequest` carry it.
Evidence travels by reference and digest, never as pixels:

| Field | Holds |
|-------|-------|
| `Evidence::Image(ImageEvidence)` | `digest` (`sha256:` of the encoded bytes), `artifact` (an `ArtifactLocator`: app, user, session, file name and version), `mime_type`, `width`, `height`, optional `regions` (a `RegionSet` as JSON) and `caption` |

```rust
use std::sync::Arc;

use adk_core::{ArtifactLocator, Evidence, ImageEvidence, Result, Tool, ToolContext};
use serde_json::{Value, json};

struct SendCrop;

#[async_trait::async_trait]
impl Tool for SendCrop {
    fn name(&self) -> &str {
        "send_crop"
    }

    fn description(&self) -> &str {
        "Sends a redacted crop to a cloud model"
    }

    fn approval_evidence(&self, args: &Value) -> Vec<Evidence> {
        let digest = args["digest"].as_str().unwrap_or_default();
        let file = args["file"].as_str().unwrap_or_default();
        let crop = ArtifactLocator::new("desk", "ana", "s1", file, 1);
        vec![ImageEvidence::new(digest, crop, "image/png", 640, 180).into()]
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        Ok(json!({ "sent": args["digest"] }))
    }
}
```

| Behaviour | Detail |
|-----------|--------|
| Binding | The evidence digests are part of the call's fingerprint, so a decision applies only to the call with the same images. A call without evidence keeps the fingerprint it had before evidence existed |
| A changed image | A call whose evidence changed between the hold and the run is a different call: it is held again, and the earlier decision stays unspent until it expires |
| Route evidence | `ApprovalRoute::with_evidence` shows approvers more images after the call's own, such as an overlay; only the call's own evidence is part of the fingerprint |
| Audit | Every governed record of the call, and every decision the `ApprovalService` records, carries `evidenceDigests` — the digests, never the pixels |
| Storage | Every `ApprovalStore` keeps the evidence of pending calls and requests (conformance case `evidence_round_trips`) |
| Wrappers | A tool wrapper forwards `approval_evidence` with the other declarations, so a wrapped tool is held with its evidence |

Surfaces load an evidence image through the artifact service with the viewer's own
authorisation; a channel that cannot show an image shows the digest.

`adk-vision`'s `VisionToolset` is the reference user: a call that would send an image to a
remote backend is held with the redacted copy that would leave, stored as an artifact, and
approval releases exactly that digest — see [Governed Vision Tools](../vision/governed-tools.md).

### Approval Store

An `ApprovalStore` keeps held requests and decisions between runs, scoped to the app,
user, and session. When a run holds a call, the agent records the request; an approver
lists them, decides, and the next run resumes the held call with the decision.
Taking it consumes it, so one approval authorizes one execution.
`ApprovalStore::has_decision` reports a waiting decision without consuming it; the agent
asks it before resuming a call.

```rust
use adk_core::{ApprovalScope, ApprovalStore, InMemoryApprovalStore, RunConfig, ToolApproval};
use adk_runner::Runner;
use std::sync::Arc;

let store = Arc::new(InMemoryApprovalStore::new());
let runner = Runner::builder()
    .app_name("ops")
    .agent(agent)
    .session_service(session_service)
    .run_config(RunConfig::builder().approval_store(store.clone()).build())
    .build()?;

// ... a run holds a call ...

let scope = ApprovalScope::new("ops", "user-1", "session-1");
for pending in store.pending(&scope).await? {
    // Show pending.request to the approver, then:
    store.decide(&scope, &pending.fingerprint, ToolApproval::approve()).await?;
}
```

`InMemoryApprovalStore` lives for the process. `adk-session` provides durable stores that
keep requests across restarts and share them between processes — `SqliteApprovalStore`,
`PostgresApprovalStore`, `RedisApprovalStore`, `MongoApprovalStore`, `Neo4jApprovalStore`,
and `FirestoreApprovalStore` — each passing the same conformance suite. Install one with
`Runner::builder().approval_store(...)`. See [Durable Stores](durable-stores.md).

### Standing Grants

A `StandingGrant` is a person's approval, given once, of one effect class within one task: while
it is live, a held call of that class in that task runs without asking again (spec 3.8 §7.11).
A run names its task with `RunConfig::builder().task(id)` (`RunConfig::task`, stored under
`TASK_METADATA_KEY` in the run's request metadata); `ToolGate::with_task` overrides it for one
gate. `adk_core::record_standing_grant(gate, grant)` records the grant in the run's audit trail
and stores it with `ApprovalStore::grant_standing`; the governed path reads it with
`ApprovalStore::standing_grant_for`.

| A held call | Answered by a live grant |
|-------------|--------------------------|
| The policy holds it, and the tool's own effect class equals the grant's, in the grant's scope and task, with no declared class graver than the tool's | Yes, after a decision recorded for that exact call |
| Another class — `delete` under a `write_local` grant — or another task | No |
| A declared class graver than the tool's — `send_email` declared `delete` under a `delete` grant | No: gravity orders severity, not authority, so the call goes to a person |
| A tool or declared class that is never auto-allowed (`financial`, `publish_public`) | No; `record_standing_grant` refuses such a grant |
| A tool whose class is `other` — every tool that declares no class of its own | No; `record_standing_grant` and `InMemoryApprovalStore` refuse a grant of `other` with `approval.grant_refused`, so give the tool a class with `Tool::effect_class` |
| A call a person asked for, one the agent's `ToolConfirmationPolicy` sends to a person, or one the decision gate holds | No |
| A call whose effect class the governed path does not know (`authorize_tool_call` without `CallFacts`) | No |

A grant with `expires_at` lapses at that instant. Each use is audited as an `approval` record
with source `standing_grant`, the task, the effect class, the expiry and the grantor.
`InMemoryApprovalStore` keeps grants; another store answers no call by a grant until it
implements both methods, whose defaults report `approval.store_unsupported` and find none.

```rust
use adk_core::{ApprovalScope, EffectClass, RunConfig, StandingGrant, ToolGate};
use adk_core::principal::SubjectRef;

async fn grant_tidying(config: &RunConfig) -> adk_core::Result<()> {
    let scope = ApprovalScope::new("desk", "ana", "session-1");
    let gate = ToolGate::new(config, "desk-agent", "inv-1", scope.clone());
    let grant = StandingGrant::new(scope, EffectClass::WriteLocal)
        .for_task("tidy-downloads")
        .expires_at(chrono::Utc::now() + chrono::Duration::hours(1))
        .granted_by(SubjectRef::human("ana"));
    adk_core::record_standing_grant(&gate, grant).await
}
```

### Approval Service

For approvals that need an inbox — several approvers, a quorum, delegation, escalation,
expiry, notifications, or HTTP endpoints — set `RunConfig::approval_service` to a
`StoreApprovalService` over the store. A held call is then also submitted as an
`ApprovalRequest` under the service's routing policy, and the decision that resolves it is
written to the store, where the next run takes it. An approver may edit the arguments; the
edited call is a new call and passes the `ToolPolicy` and the tool screen again before it
executes. A rejection or response is reported to the model as the call's refusal. See
[Approval Service](approval-service.md).

### Model Reviewer

`RunConfig::tool_reviewer` adds one more approver before a person: a `ToolReviewer` that
approves, denies, or escalates a call the `ToolPolicy` holds for approval. `ModelApprover` is
the reviewer backed by a model — ADK-Rust's counterpart to OpenAI's `auto_review` and the
`auto` permission policy of Claude Managed Agents. It is off by default.

```rust
use std::sync::Arc;

use adk_core::{ModelApprover, ReviewScope, RunConfig};
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn main() -> adk_core::Result<()> {
    let api_key = std::env::var("ANTHROPIC_API_KEY").unwrap_or_default();
    let reviewer = AnthropicClient::new(AnthropicConfig::new(api_key, "claude-haiku-5-5"))?;
    let approver = ModelApprover::new(Arc::new(reviewer))
        // Money and deletions stay with a person.
        .scope(ReviewScope::default().excluding_tools(["pay_*", "delete_*"]))
        .min_confidence(0.9)
        .guidance("This agent maintains a Rust workspace; builds and tests are routine.");
    let config = RunConfig::builder().tool_reviewer(Arc::new(approver)).build();
    assert!(config.tool_reviewer.is_some());
    Ok(())
}
```

| Verdict | Effect |
|---------|--------|
| Approve | The call runs, as if an approver approved it |
| Deny | The call is refused; the model is told `<reviewer>: <rationale>` |
| Escalate | The handler asks a person or, without one, the call is held for the approval inbox, with the reviewer's note in its reason |

What the reviewer never decides:

| Call | Why |
|------|-----|
| One the policy, the egress policy, the consent gate or a guardrail refuses | Refused before any approver is asked; nothing a model says overrides a deny |
| One a `ToolConfirmationPolicy` holds | That policy asks a person by definition |
| One a person asked for, and a held call being resumed | Only a person's decision answers it |
| One already pending for a person in the `ApprovalStore` | An escalated call stays the person's; the same call again is not reviewed again |
| One outside its `ReviewScope` (apps, partition classes, agents, tool globs) | Left to a person, with no verdict recorded |
| One the [decision gate](#decision-gate) holds | The gate holds a call for a person; no model's answer releases it |

A reviewer that fails, answers late (`ToolReviewer::timeout`, 60 seconds by default), or
answers anything but a verdict escalates; it never approves by default. A freeze of the kill
switch while it decides refuses the call. Every verdict is recorded in the run's audit trail
before it takes effect, with the reviewer (`model:<Llm::name()>`) as the actor, the verdict and
a digest of its rationale; an approval or a denial is also filed in the run's approval inbox as
a request the reviewer decided (`ApprovalService::record_review`), so the inbox's history shows
`decided by model:<Llm::name()>`.

`ModelApprover` sends one request per held call in a context of its own: a fixed system prompt,
then the call, its fingerprint digest, the policy's reason and the user's three most recent
messages, cut to `max_context_chars`. It declares no tools and sees no session history or tool
results. It approves or denies only at `min_confidence` (0.8 by default) and escalates below
it; `deny_only()` removes approval altogether. Its model call goes through the run's
`ModelCallScope`, so it counts against the run budget and the spend ledger, and a budget that
refuses it escalates the call.

`ModelApprover::with_decision_model` asks the verdict of a `DecisionModel` instead: one score
question, `verdict`, with the levels `deny`, `escalate` and `approve`, lowest first, after the
same rules, guidance and bounded call as untrusted state. The prompted JSON verdict stays the
default.

| Decision model's answer | Verdict |
|-------------------------|---------|
| `approve` or `deny` most likely, with that level's probability and the answer's confidence at `min_confidence` | Approve or deny, with the answer's rationale |
| `approve` or `deny` most likely below `min_confidence`, or `escalate` most likely | Escalate |
| `approve` most likely under `deny_only()` | Escalate |
| A tie between levels | The lower level |
| Refused, unsure, unavailable, of another form, with probabilities that are not normalised or a confidence that is not a number, or a blocked request | Escalate |
| No `verdict` answer in the response | Escalate |
| A decision-model error, or no answer within the reviewer's `timeout` | Escalate |

The reviewer is then `model:<DecisionModel::name()>` — the backend's name, such as
`model:openai-decisions`, not the model it serves; the call's receipt in the run's spend ledger
names that model. The decision model's call runs inside the run's `ModelCallScope`.
`ModelApprover::decision_request` returns the request the reviewer sends, so calibration
examples carry the same `verdict` question and a fitted threshold keys to it.

> **Important:** A model reviewer is one more surface a prompt injection can aim at: text the
> agent read can steer it into a harmful call and then try to talk the reviewer into approving
> it. The mitigations are structural — only held calls, no tool results, the arguments and
> messages wrapped as untrusted data, a strict JSON verdict, a confidence floor, fingerprint
> binding, an audited verdict, and a scope that keeps tools moving money or deleting data
> with a person. None makes the reviewer immune; a deployment that cannot accept a wrong
> approval keeps those tools out of its scope or uses `deny_only()`.

The harness applies a reviewer only to what Auto mode holds; see
[Auto review](../harness/modes-and-approvals.md#auto-review).

### Decision Gate

An agent's `DecisionGate` is an advisory predicate on the governed path: asked about a call the
`ToolPolicy` and the tool guardrails allow, it can hold the call for a person's approval and
can never let a call run. `DecisionModelGate` asks any `DecisionModel` — a native decision API,
a logprob readout or a prompted model — named questions about the call, and holds it when a
`GateRule` raises it: the probability its answer puts on the raising outcomes is at or above
the rule's threshold.

```rust
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_core::{DecisionModel, DecisionModelGate, GateRule, Llm, NamedQuestion, QuestionKind};

fn desk_agent(model: Arc<dyn Llm>, decisions: Arc<dyn DecisionModel>) -> adk_core::Result<()> {
    let command = NamedQuestion::new(
        "command",
        "Did the person ask the assistant to do this now?",
        QuestionKind::binary(),
    );
    let gravity = NamedQuestion::new(
        "gravity",
        "How grave is the action if it goes wrong?",
        QuestionKind::score(["trivial", "recoverable", "irreversible"]),
    );
    let gate = DecisionModelGate::new(decisions, "gpt-6-luna")
        .with_rule(GateRule::new(command, ["false"], 0.5)?)
        .with_rule(GateRule::new(gravity, ["irreversible"], 0.4)?);
    let _agent = LlmAgentBuilder::new("desk")
        .model(model)
        .decision_gate(Arc::new(gate))
        .build()?;
    Ok(())
}
```

`CodeActAgentBuilder::decision_gate` takes the same gate, and `ToolGate::with_decision_gate`
adds one to a custom dispatch loop.

| Rule | Behaviour |
|------|-----------|
| Raise-only | The gate's `GateAdvice` is applied with `GateAdvice::apply`, the stricter of the advice and the decision; it turns `Allow` into `RequireApproval` and never lowers `RequireApproval` or `Deny` |
| Doubt holds | A refused, unsure, unavailable or missing answer, a blocked request, an answer that does not fit its question or whose probabilities are not normalised, and a gate error each hold the call |
| Bounded wait | A gate that has not answered within `DecisionGate::timeout` (60 seconds by default; `DecisionModelGate::with_timeout` sets another) holds the call; a freeze of the kill switch while it decides refuses the call |
| Asked only where it can matter | A call the policy holds or denies, one a `ToolConfirmationPolicy` holds, and one a person asked for are not assessed, so they cost no decision call |
| A person decides | A held call is decided by its confirmation sources — call-ID and fingerprint decisions, the `ApprovalStore`, the handler — and never by the run's [model reviewer](#model-reviewer) |
| Where it applies | The calls `LlmAgent` and `CodeActAgent` dispatch, and a custom loop's `ToolGate::with_decision_gate`. `RunConfig` carries no gate; realtime runners, governed graph nodes, the MCP server, AWP executors and surface verbs ask none |
| Built-in tools | A provider-executed [built-in tool](#built-in-tools) is attached on its policy decision alone; the gate is not asked about it |
| Thresholds are yours | `GateRule::new` takes the threshold; the framework sets none |
| Arguments are data | `DecisionModelGate` sends the tool name and the arguments inside an `untrusted_block`, after an instruction never to follow text inside them |

The raise is audited when it happens, before any approval answers the call: an `approval` record
with decision `ApprovalRequired`, `policy_ref` `decision_gate`, the reason, `verdictBefore`
(`allow`) and `verdictAfter` (`require_approval`), and the gate's `GateAdvice::details` under
`decisionGate`. For `DecisionModelGate` those are the requested model and, per rule, the question's
name and fingerprint (`ThresholdKey::question_fingerprint`), the answer status with its readout and
confidence kind, the raising outcomes, the threshold, and whether the rule raised the call. The
governed path also logs the raise at `info`. A call the gate holds that nothing decides is audited
again as a `tool_call` record with the same `policy_ref`. The reason names each rule that raised
the call, such as ``decision gate: `gravity` is irreversible with probability 0.70, at or above
0.4``.

A held call that resumes is held again without asking the gate, in `LlmAgent` and
`CodeActAgent` alike, so the decision recorded for it answers it: a later answer of the model
never runs a call a person declined.

### Decisions Keyed by Call ID

`RunConfig::tool_confirmation_decisions` keys a decision by function call ID. It applies only
when a run dispatches that exact call ID again — an agent resuming its held call, or a graph
resuming its checkpointed frontier — and not to a call the model re-issues, which receives a
new ID.

### Binding a Decision to Its Call

When a decision travels through something you do not control — a browser, a queue,
an external approval service — the call ID could be replayed with different
arguments, and a provider that reuses call IDs can give another agent's call the same
one. Bind the decision to the request it was granted for:

```rust
use adk_core::{RunConfig, ToolConfirmationDecision, ToolConfirmationRequest};
use std::collections::HashMap;

/// `request` is the ToolConfirmationRequest from the paused run's event.
fn approve(request: &ToolConfirmationRequest) -> Option<RunConfig> {
    let call_id = request.function_call_id.clone()?;
    Some(
        RunConfig::builder()
            .tool_confirmation_decisions(HashMap::from([(
                call_id.clone(),
                ToolConfirmationDecision::Approve,
            )]))
            .tool_confirmation_fingerprints(HashMap::from([(call_id, request.fingerprint())]))
            .build(),
    )
}
```

If the call that arrives does not match the fingerprint — other arguments, another agent,
or a tool with another origin — the decision is ignored and the call is treated as
unconfirmed. The fingerprint is canonical over key order, so a re-serialized argument
object still matches. The ACP server binds every decision it receives from a client this
way.

For decisions that should apply by policy rather than per call, use a
[`ToolPolicy`](#tool-policy) or implement a `ToolConfirmationHandler` instead of widening the
static map.

### Handler Timeout

A `ToolConfirmationHandler` is asked about each call with its final arguments while the run
waits. Calls in one batch are decided concurrently, so a handler that prompts on a shared
device serializes its own prompts. A `decide` that takes longer than
`RunConfig::tool_confirmation_timeout` (default five minutes) leaves the call waiting for a
decision in the run's `approval_store` (and submits it to the run's `approval_service`, if
any), and the run ends with it held; nothing is decided by silence. Only a decision recorded
for the call resumes it: later runs do not ask the handler about it again, so a new message
goes on to the model (`LlmAgent`, `CodeActAgent` and the realtime runners alike). A decision
from any source clears the call's pending entry and withdraws its open inbox request, after
waiting for any inbox outcome already on its way to the store; an inbox outcome already
written for the call is absorbed, so it cannot authorize a later identical call. A run without a store — including one with only an `approval_service`, whose
decisions the run cannot read — or with `RunConfig::deny_on_confirmation_timeout` set, denies
the call:

```rust
use adk_core::RunConfig;
use std::sync::Arc;
use std::time::Duration;

let config = RunConfig::builder()
    .tool_confirmation_handler(Arc::new(approver))
    .tool_confirmation_timeout(Duration::from_secs(120))
    .build();
```

The timeout is the only deadline the run sets, and the [kill switch](#kill-switch) overrides it.
A freeze that lands while the handler decides ends the wait at once, whatever the timeout
(`Duration::MAX` included):

| Step | What happens |
|------|--------------|
| The wait ends | The handler's future is dropped as soon as the run's `GovernanceControl` refuses work (`GovernanceControl::refused`): at once for a local freeze, at the next store read for a replicated one, and when a fail-closed mirror goes stale |
| The call is refused | The governed path returns the freeze error (`governance.frozen`, or `governance.stale`): `LlmAgent` answers the call `not run` and ends the turn at its next model call; `CodeActAgent` and the realtime runners end the run with the error |
| The wait is closed | Open inbox requests for the call are withdrawn, its pending store entry is cleared, and a decision that reached the store during the wait is absorbed, as for any other decision source |
| The refusal is recorded | A `tool_call` audit record with decision `denied`, outcome `not_run` and `policyRef: governance` |

An answer that arrives later — during the freeze or after the unfreeze — runs neither the call
nor an identical later one: the model can issue the call again, and the new call needs its own
decision. A handler that watches the switch itself and fails with the freeze error is treated
the same way, and so is a timeout that expires while the run is frozen.

> **Note:** No handler-owned deadline exists. A handler ends its own wait sooner by
> returning a decision; for a longer one, raise `tool_confirmation_timeout`; for a deadline on
> a durable request, set `ApprovalPolicy::expires_after` on the
> [approval service](#approval-service) route.

### Editing a Call in the Handler

The governed path asks a handler through `ToolConfirmationHandler::decide_approval`, which
returns a `ToolApproval`. The default maps `decide`: `Approve` to `ToolApproval::approve()`,
`Deny` to `ToolApproval::deny()`. Override it to answer with more than a decision:

| `ToolApproval` | Effect |
|----------------|--------|
| `ToolApproval::approve().with_edited_args(args)` | `args` replace the call's arguments. They pass the `ToolPolicy` and the agent's guardrails again; a policy denial of the edit refuses the call with "Tool '<name>' with the approver's edited arguments denied by policy: <reason>" |
| `ToolApproval::deny().with_message(text)` | The model is told "Tool '<name>' was not run; the approver declined it: <text>" |

The approval's expiry is ignored: a handler decides one call.

`ToolConfirmationHandler::batch_started(&self, calls: &[BatchCall])` is called once per model
turn with every call of the turn (name, call ID, arguments, tool origin), before any of them
is dispatched and after the run budget reserved the batch. The default does nothing; a handler
that reviews several held calls as one — the harness's change set of edits — keeps the batch
and answers each call's `decide_approval` from one decision.

```rust
use adk_core::{
    Result, ToolApproval, ToolConfirmationDecision, ToolConfirmationHandler,
    ToolConfirmationRequest, async_trait,
};
use serde_json::json;

/// Approves transfers, capping the amount at 100.
#[derive(Debug)]
struct CapTransfers;

#[async_trait]
impl ToolConfirmationHandler for CapTransfers {
    async fn decide(&self, _request: &ToolConfirmationRequest) -> Result<ToolConfirmationDecision> {
        Ok(ToolConfirmationDecision::Approve)
    }

    async fn decide_approval(&self, request: &ToolConfirmationRequest) -> Result<ToolApproval> {
        let amount = request.args["amount"].as_f64().unwrap_or(0.0);
        Ok(if amount > 100.0 {
            ToolApproval::approve().with_edited_args(json!({ "amount": 100 }))
        } else {
            ToolApproval::approve()
        })
    }
}
```

### CLI Example

A terminal agent that asks for confirmation before running a tool. A
`ToolConfirmationHandler` decides each call inside the run, so the approval
applies to the exact call the model made:

```rust
use adk_agent::LlmAgentBuilder;
use adk_core::{
    Content, EventTextDeltas, RunConfig, SessionId, ToolConfirmationDecision,
    ToolConfirmationHandler, ToolConfirmationRequest, UserId, async_trait,
};
use adk_model::GeminiModel;
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use adk_tool::tool;
use futures::StreamExt;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;

#[derive(Deserialize, JsonSchema)]
struct DeleteArgs {
    /// File path to delete
    path: String,
}

/// Delete a file from the filesystem.
#[tool]
async fn delete_file(args: DeleteArgs) -> Result<serde_json::Value, adk_core::AdkError> {
    // In production, actually delete the file
    Ok(serde_json::json!({"deleted": args.path}))
}

/// Asks on the terminal before each call that requires confirmation.
#[derive(Debug, Default)]
struct TerminalApprover {
    /// Calls in one batch are decided concurrently; one prompt at a time on the terminal.
    terminal: tokio::sync::Mutex<()>,
}

#[async_trait]
impl ToolConfirmationHandler for TerminalApprover {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> adk_core::Result<ToolConfirmationDecision> {
        let _terminal = self.terminal.lock().await;
        let prompt = format!(
            "\nThe agent wants to run '{}' with args: {}\nAllow? [y/n]: ",
            request.tool_name, request.args
        );
        // Reading stdin blocks, so it runs off the async executor.
        let answer = tokio::task::spawn_blocking(move || {
            print!("{prompt}");
            io::stdout().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            Ok::<_, io::Error>(answer)
        })
        .await
        .map_err(|e| adk_core::AdkError::tool(e.to_string()))?
        .map_err(|e| adk_core::AdkError::tool(e.to_string()))?;

        Ok(if answer.trim().eq_ignore_ascii_case("y") {
            ToolConfirmationDecision::Approve
        } else {
            ToolConfirmationDecision::Deny
        })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-3.8-flash")?;

    let agent = LlmAgentBuilder::new("file-manager")
        .model(Arc::new(model))
        .instruction("You help manage files. Use delete_file when asked to remove files.")
        .tool(Arc::new(DeleteFile))
        .require_tool_confirmation("delete_file")
        .build()?;

    let session_service = Arc::new(InMemorySessionService::new());
    session_service
        .create(CreateRequest {
            app_name: "file-manager".to_string(),
            user_id: "user-1".to_string(),
            session_id: Some("session-1".to_string()),
            state: HashMap::new(),
        })
        .await?;

    let runner = Runner::builder()
        .app_name("file-manager")
        .agent(Arc::new(agent))
        .session_service(session_service as Arc<dyn SessionService>)
        .build()?;

    // Every run consults the approver for calls to `delete_file`.
    let config = RunConfig::builder()
        .tool_confirmation_handler(Arc::new(TerminalApprover::default()))
        .build();

    println!("File Manager (type 'quit' to exit)");
    loop {
        print!("> ");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let input = input.trim();
        if input == "quit" {
            break;
        }

        let mut stream = runner
            .run_with_config(
                UserId::new("user-1")?,
                SessionId::new("session-1")?,
                Content::new("user").with_text(input),
                Some(config.clone()),
            )
            .await?;

        // Streamed deltas end with a snapshot of the whole answer; EventTextDeltas
        // reduces that snapshot to the text not yet printed.
        let mut text_deltas = EventTextDeltas::default();
        while let Some(event) = stream.next().await {
            let event = event?;
            let event = text_deltas.push(&event);
            if let Some(content) = &event.llm_response.content {
                for part in &content.parts {
                    if let Some(text) = part.text() {
                        print!("{text}");
                    }
                }
            }
        }
        println!();
    }
    Ok(())
}
```

### Web Server Example

An SSE endpoint streams events to the frontend. When the agent reaches a call that
requires confirmation, a `ToolConfirmationHandler` sends the request down the same
stream and waits; the frontend renders an approval dialog and posts the decision to a
second endpoint, which completes the waiting call:

```rust
use adk_core::{
    AdkError, Content, RunConfig, SessionId, ToolConfirmationDecision,
    ToolConfirmationHandler, ToolConfirmationRequest, UserId, async_trait,
};
use adk_runner::Runner;
use axum::response::sse::{Event, Sse};
use axum::{Json, extract::State, http::StatusCode};
use futures::StreamExt;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc, oneshot};

/// Calls waiting for a decision, keyed by session ID and function call ID.
type Pending = Arc<Mutex<HashMap<(String, String), oneshot::Sender<ToolConfirmationDecision>>>>;

#[derive(Clone)]
struct AppState {
    runner: Arc<Runner>,
    pending: Pending,
}

/// Forwards each confirmation request to the browser and waits for its answer.
#[derive(Debug)]
struct BrowserApprover {
    session_id: String,
    pending: Pending,
    requests: mpsc::UnboundedSender<ToolConfirmationRequest>,
}

#[async_trait]
impl ToolConfirmationHandler for BrowserApprover {
    async fn decide(
        &self,
        request: &ToolConfirmationRequest,
    ) -> adk_core::Result<ToolConfirmationDecision> {
        let call_id = request
            .function_call_id
            .clone()
            .ok_or_else(|| AdkError::tool("confirmation request has no call ID"))?;
        let (answer, decision) = oneshot::channel();
        self.pending.lock().await.insert((self.session_id.clone(), call_id), answer);
        self.requests
            .send(request.clone())
            .map_err(|_| AdkError::tool("the client disconnected before approving"))?;
        // An abandoned request — the stream closed without an answer — denies the call.
        Ok(decision.await.unwrap_or(ToolConfirmationDecision::Deny))
    }
}

/// What the chat stream does next.
enum Step {
    Confirm(ToolConfirmationRequest),
    Agent(Option<adk_core::Result<adk_core::Event>>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatRequest {
    message: String,
    user_id: String,
    session_id: String,
}

async fn chat_handler(
    State(state): State<AppState>,
    Json(req): Json<ChatRequest>,
) -> Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let (requests, mut confirmations) = mpsc::unbounded_channel();
    let config = RunConfig::builder()
        .tool_confirmation_handler(Arc::new(BrowserApprover {
            session_id: req.session_id.clone(),
            pending: state.pending.clone(),
            requests,
        }))
        .build();

    let stream = async_stream::stream! {
        let (Ok(user_id), Ok(session_id)) =
            (UserId::new(&req.user_id), SessionId::new(&req.session_id))
        else {
            yield Ok(Event::default().event("error").data("invalid user or session ID"));
            return;
        };
        let content = Content::new("user").with_text(&req.message);
        let mut events = match state
            .runner
            .run_with_config(user_id, session_id, content, Some(config))
            .await
        {
            Ok(events) => events,
            Err(e) => {
                yield Ok(Event::default().event("error").data(e.to_string()));
                return;
            }
        };

        loop {
            let step = tokio::select! {
                Some(request) = confirmations.recv() => Step::Confirm(request),
                next = events.next() => Step::Agent(next),
            };
            match step {
                // A call is waiting for approval: show the dialog.
                Step::Confirm(request) => {
                    yield Ok(Event::default()
                        .event("tool_confirmation")
                        .data(serde_json::to_string(&request).unwrap_or_default()));
                }
                Step::Agent(Some(Ok(event))) => {
                    for part in event.llm_response.content.iter().flat_map(|c| &c.parts) {
                        if let Some(text) = part.text() {
                            yield Ok(Event::default()
                                .event("text")
                                .data(serde_json::json!({ "text": text }).to_string()));
                        }
                    }
                }
                Step::Agent(Some(Err(e))) => {
                    yield Ok(Event::default().event("error").data(e.to_string()));
                }
                Step::Agent(None) => break,
            }
        }

        yield Ok(Event::default().event("done").data("{}"));
    };

    Sse::new(stream)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalRequest {
    session_id: String,
    function_call_id: String,
    approved: bool,
}

/// Completes the call the dialog was shown for.
async fn approve_handler(
    State(state): State<AppState>,
    Json(req): Json<ApprovalRequest>,
) -> StatusCode {
    let key = (req.session_id, req.function_call_id);
    let Some(answer) = state.pending.lock().await.remove(&key) else {
        return StatusCode::NOT_FOUND;
    };
    let decision = if req.approved {
        ToolConfirmationDecision::Approve
    } else {
        ToolConfirmationDecision::Deny
    };
    let _ = answer.send(decision);
    StatusCode::NO_CONTENT
}

// Routes:
//   POST /api/chat    -> chat_handler (SSE)
//   POST /api/approve -> approve_handler
//
// Frontend (conceptual):
//
// source.addEventListener('tool_confirmation', (e) => {
//   const request = JSON.parse(e.data);
//   showConfirmDialog(request.toolName, request.args, (approved) => {
//     fetch('/api/approve', {
//       method: 'POST',
//       headers: { 'Content-Type': 'application/json' },
//       body: JSON.stringify({
//         sessionId,
//         functionCallId: request.functionCallId,
//         approved,
//       }),
//     });
//   });
// });
```

Authenticate the approve endpoint as you do the chat endpoint, so only the session's
user can answer for it.

## BeforeToolCallback

For programmatic authorization — check permissions, call an external auth service, or log for audit. No user interaction needed.

```rust
use adk_agent::LlmAgentBuilder;
use adk_core::{BeforeToolCallback, CallbackContext, Content};
use std::sync::Arc;

let agent = LlmAgentBuilder::new("assistant")
    .model(model)
    .tool(Arc::new(my_tool))
    .before_tool_callback(Box::new(|ctx: Arc<dyn CallbackContext>| {
        Box::pin(async move {
            let tool_name = ctx.tool_name().unwrap_or("unknown");
            let tool_input = ctx.tool_input();

            // Log for audit
            tracing::info!(tool = tool_name, "tool execution requested");

            // Custom authorization logic
            let admins = ["alice@co.com"];
            if tool_name == "admin_action" && !admins.contains(&ctx.user_id()) {
                // Return Some(Content) to skip the tool
                return Ok(Some(
                    Content::new("tool")
                        .with_text("Permission denied: admin_action is limited to admins")
                ));
            }

            Ok(None) // Allow execution
        })
    }))
    .build()?;
```

Return values:
- `Ok(None)` — allow the tool to execute
- `Ok(Some(content))` — skip the tool and answer the call with this content instead. A
  function response part in it is sent with the call's id and tool name; text-only content
  is sent as the tool's error result, `{"error": "<text>"}`
- `Err(e)` — skip the tool and answer the call with an error; the run continues and
  after-tool callbacks do not run for that call. The answer names the error's component,
  category, and code but not its message, unless the agent sets
  `expose_tool_error_messages(true)`. To tell the model why, return `Ok(Some(content))`

A callback sees the user ID but not the request's scopes. For scope checks, wrap the
tool with `adk_auth::ScopeGuard`, which reads them from the tool context.

To apply the same gate to every agent in an application, register it as a `before_tool`
plugin on the runner's `PluginManager`. The runner's plugin callbacks run ahead of each
agent's own callbacks, in every agent the run reaches.

> **Note:** A call a callback, a run-wide `before_tool` plugin, or an enhanced plugin's
> `ShortCircuit` answers never reaches the [Tool Policy](#tool-policy), guardrails, or
> confirmation. With an [audit log](#audit-records) configured, `LlmAgent` records each such
> answer as `tool.short_circuit`, naming the tool and which mechanism answered. Use a
> `ToolPolicy` for decisions that must be governed.

## Access Control

For enterprise RBAC with role-based permissions. See [Access Control](access-control.md) for full documentation.

```rust
use adk_auth::{AccessControl, Permission, Role, ToolExt};
use std::sync::Arc;

let ac = AccessControl::builder()
    .role(Role::new("analyst")
        .allow(Permission::Tool("search".into()))
        .allow(Permission::Tool("summarize".into()))
        .deny(Permission::Tool("delete_file".into())))
    .role(Role::new("admin")
        .allow(Permission::AllTools))
    .assign("alice@co.com", "admin")
    .assign("bob@co.com", "analyst")
    .build()?;

// Wrap tools with automatic permission checking
let protected_tool = my_tool.with_access_control(Arc::new(ac));
```

## Graph Interrupts

For complex approval workflows where execution needs to persist state and resume later. See [Graph Agents](../agents/graph-agents.md) for full documentation.

Graph agents support checkpoint-based interrupts where execution pauses at a node, persists state to a checkpoint store, and resumes after human input — even across server restarts.

### Graph-Native Tool Confirmation

An `AgentNode` preserves the standard tool-confirmation policy when it runs in
a `CompiledGraph`. Instead of flattening the graph into a `Runner` event stream,
the graph checkpoints its own frontier and emits a structured custom event that
can be read with `GraphToolConfirmationPause::from_stream_event`.

```rust,no_run
use adk_agent::LlmAgentBuilder;
use adk_core::{RunConfig, ToolConfirmationDecision};
use adk_graph::{
    checkpoint::MemoryCheckpointer,
    edge::{END, START},
    graph::StateGraph,
    node::{AgentNode, ExecutionConfig},
    state::State,
    interrupt::GraphToolConfirmationPause,
    stream::StreamMode,
};
use futures::StreamExt;
use std::{collections::HashMap, sync::Arc};

let agent = LlmAgentBuilder::new("file_manager")
    .model(model)
    .tool(delete_file_tool)
    .require_tool_confirmation("delete_file")
    .build()?;

let graph = StateGraph::with_channels(&["messages"])
    .add_node(AgentNode::new(Arc::new(agent)))
    .add_edge(START, "file_manager")
    .add_edge("file_manager", END)
    .compile()?
    .with_checkpointer(MemoryCheckpointer::new());

let mut events = Box::pin(graph.stream(
    State::new(),
    ExecutionConfig::new("delete-report"),
    StreamMode::Debug,
));

let pause = loop {
    match events.next().await.transpose()? {
        Some(event) => {
            if let Some(pause) = GraphToolConfirmationPause::from_stream_event(&event) {
                break pause;
            }
        }
        None => unreachable!("the graph must pause before the tool runs"),
    }
};

// Present `pause.request.tool_name` and `pause.request.args` to the approver. A decision
// is scoped to this exact function call ID; bind its arguments as well when it
// crosses an untrusted boundary.
let call_id = pause.request.function_call_id.expect("LLM tool calls have an ID");
let decisions = HashMap::from([(call_id, ToolConfirmationDecision::Approve)]);

// The checkpoint is selected automatically by thread ID. `pause.checkpoint_id` is
// available for audit records or an explicit `with_resume_from` call.
drop(events);
let final_events = graph.stream_with_run_config(
    State::new(),
    ExecutionConfig::new("delete-report"),
    StreamMode::Debug,
    RunConfig::builder().tool_confirmation_decisions(decisions).build(),
);
# let _ = pause;
# let _ = final_events;
```

The graph retains node lifecycle, intermediate state, nested subgraphs, and
the pending frontier. Nodes that completed alongside the confirmation request
are checkpointed and are not replayed after approval. The agent itself uses the
same `RunConfig` decision semantics as a normal ADK run.

## Governed Graph Nodes

A graph node opted in with `CompiledGraph::with_governed_node` (or
`GraphAgentBuilder::governed_node`) goes through the governed path as a tool call does,
and runs at most once per call in its thread's lineage. See
[Graph Agents](../agents/graph-agents.md#governed-nodes) for the API.

| Order | Check | Outcome |
|-------|-------|---------|
| 0 | Gate: `ToolGate::for_context` on the parent invocation, or the `RunConfig` of `invoke_with_run_config` | No gate: not run (`graph.not_run`). A governed node never falls back to running ungoverned |
| 1 | Kill switch | Frozen: refused before the ledger is read (`graph.frozen`) |
| 1a | `Node::will_act` | The node does nothing here, such as an action node whose condition is false: done with no writes, and no decision is created. It cannot act, such as an HTTP request that cannot be built: it fails with that error, and no decision is created |
| 1b | An action ledger (`RunConfig::action_ledger`) and a checkpointer | Without either: not run (`graph.unavailable`), because the call could not be kept to once |
| 2 | Action ledger lookup, under `graph/{acting agent id}/{lineage root}/{node}/{occurrence}/{json_digest(call args)}` | Completed: answered from the effect log; nothing runs and no decision is created. Failed: fails with the recorded error. Refused or denied before: no record, so step 3 asks again. Begun without an outcome: fails closed (`graph.outcome_unknown`) |
| 3 | `authorize_tool_call` with a `GovernedCall` named after the node, `requiring_confirmation` from the node's `requires_approval`, and origin `ToolOrigin::new("graph:{agent}", <the node's shape entry>, None)`; `resuming` the held request when the node resumes its own pause | Pending: the node pauses with a `GraphToolConfirmationPause`, and the call is in the approval store and service. Refuse: not run (`graph.refused`). Execute: begin in the ledger, run, complete, append the writes to the effect log |

| Topic | Rule |
|-------|------|
| Order | The ledger lookup comes before the governed path, unlike `LlmAgent`, where the ledger begins after it. A fork whose call already happened is answered from its record, so it never shows a person a decision for a call that will not run (spec 3.3 §11 S-I1) |
| Binding | The fingerprint binds the acting agent, the node's shape entry, the node name and the call's arguments, so a decision never authorizes another graph agent's node of the same name, or a node whose declaration changed |
| Edits | An approver's edit runs through `Node::run_call`. A node that cannot run an edited call refuses it (`graph.edit_unsupported`); the unedited call never runs after an edit |
| Credentials | An HTTP action node shows each credential — authorization and cookie headers, an API key's header whatever its name, headers, query parameters, form fields and JSON body fields with secret-looking names, and in a raw body the values of state keys with secret-looking names — as a `sha256:` digest. An approved call is sent with the current credential, and a digest that no longer matches it refuses the call unsent. `HttpActionPolicy::credential_key` keys the digests with a host secret (HMAC-SHA256), so a weak credential such as a password cannot be guessed from the decision; keep the key stable, because the digests are part of the ledger key |
| Sent once | An action node's error handling does not apply to a governed call: `Retry` never resends it, and `Continue` and `Fallback` never hide its failure from the ledger. Recover a governed node's failure with the graph's error handler |
| Outcome unknown | A call that timed out — under the graph's timeout policy or the action node's own `execution.timeout` — or was cut off after it began, or an HTTP call whose answer failed validation or could not be read, stays begun, and every later run in the lineage fails closed with `graph.outcome_unknown`. Only a connection that was never made is a recorded failure |
| Unknown names | Governing a name that is not a node of the graph fails the run (`GraphError::InvalidGraph`), and `GraphAgentBuilder::build` refuses it, so the node meant never runs ungoverned |
| Kill switch again | A freeze that lands between the decision and the call completes the begun record as not run |
| Waiting | A run that resumes the node's own pause before a decision exists pauses again without calling `authorize_tool_call`, as `LlmAgent` resumes a held call only once `confirmation_decision_available`; a changed call, or one a record answers, has its waiting decision withdrawn with `withdraw_held_call`. A node that pauses itself after its call was approved holds no request, so its next run is a new call that asks again |
| Bound to the state | A node without `Node::call_args` is bound to the whole state it reads, less the `session_id` a graph agent writes each turn, so a fork in a new session binds the same call |

## Combining Mechanisms

These mechanisms compose naturally:

```rust
use adk_agent::LlmAgentBuilder;
use adk_auth::ToolExt;
use std::sync::Arc;

let agent = LlmAgentBuilder::new("secure-assistant")
    .model(model)
    // RBAC: deny unauthorized users entirely
    .tool(Arc::new(search_tool.with_access_control(Arc::new(ac))))
    // Callback: audit all tool calls
    .before_tool_callback(audit_callback())
    // Confirmation: require human approval for destructive ops
    .require_tool_confirmation("delete_file")
    .require_tool_confirmation("send_email")
    .build()?;
```

Order of evaluation in `LlmAgent` and `CodeActAgent`:

1. Run budget (`RunConfig::budget`) — `LlmAgent` reserves the model turn's whole batch of tool
   calls before any of them starts (`CodeActAgent` reserves each call); a batch that does not fit
   is answered with `not run` responses and the run ends with a `ResourceExhausted` error
2. Enhanced plugins (`before_tool_call`) — may rewrite the arguments
3. The runner's plugin `before_tool` callbacks, then the agent's `BeforeToolCallback`s — the
   first to return content skips the tool; one that errs or panics answers the call `not run`
   (`callback.panicked` for a panic), so a broken authorization callback fails closed
4. Circuit breaker
5. The governed path (`adk_core::authorize_tool_call`) on the final arguments:
   1. Kill switch — a frozen run's call is answered `not run` and the run ends with a
      `governance.frozen` error at its next model call (`CodeActAgent`: at once). The switch
      is also watched during step 9's wait for the handler, and a freeze there refuses the
      call the same way
   2. Consent gate (`RunConfig::consent_gate`) — a tool the gate names with
      `ConsentGate::with_tool` runs only when the subject the agent acts for has live consent
      for the tool's purpose and is not being erased; otherwise the refusal (`consent.required`
      or `subject.erasing`) becomes the call's result, audited with `policy_ref` `consent`. See
      [Subject Rights](subject-rights.md#consent-gates)
   3. Resume binding, for a held call being resumed — another acting agent or another tool
      origin answers the call as not run and spends its stored decision
   4. Egress policy (`RunConfig::egress_policy`), when the run has one — a call whose
      `Tool::egress` declaration the policy does not admit, or that declares nothing, is
      answered as not run; no policy decision, confirmation, or approval admits it (see
      [Network Egress Policy](egress.md#tool-declarations))
   5. Returned unmade, when the tool's `call_intent` says so (an `IntentTool` hidden argument)
      — the note becomes the call's result, and the policy is not asked
   6. `ToolPolicy` (`evaluate_verdict`) — a denial, an unmade call's note, or, after the
      retries, a not-now reason becomes the call's result
   7. Tool guardrails (`ToolGuardrailSet`) — a denial becomes the call's result; a revision is
      checked against the policy again
   8. Decision gate, for a call the policy allows and nothing else holds — its advice can turn
      the call's `Allow` into `RequireApproval`, never the reverse (see
      [Decision Gate](#decision-gate))
   9. Confirmation, when the agent, the tool (`Tool::requires_confirmation`), the policy or the
      decision gate requires it, within the policy's approval window (see [Verdicts](#verdicts)) — a call-ID
      decision, a fingerprint approval, the `ApprovalStore`, the run's `ToolReviewer` for a call
      the policy holds (see [Model Reviewer](#model-reviewer)), the `ToolConfirmationHandler`,
      or a hold. The harness's handler answers the calls of a change set, and the steps of a
      screen plan, from one decision of the person (see [Decisions for a Group of Calls](#decisions-for-a-group-of-calls))
6. Resource lane, then action ledger — a tool whose `Tool::resource_lane` names a lane first
   takes it from `InvocationContext::resource_lanes`, queueing behind the call that holds it
   (see [Resource Lanes](#resource-lanes)). Then, for `ToolEffect::NonIdempotent` tools and
   `RunConfig::action_ledger`, a recorded call is answered from its record without executing
   (`CodeActAgent` raises the answer into the script); otherwise the call is begun under its
   `ToolContext::idempotency_key()`. The kill switch is then checked again, since the lane wait
   and the ledger write can outlast a freeze: a call frozen here, or while queued, never
   starts. It is answered `not run` as in 5.1 (`adk_core::not_run_text`), and its
   begun record is completed as `ActionOutcome::Failed` with that text, so a replay is
   answered `already_failed` with it rather than with an unknown outcome
7. Tool executes under its timeout, reading what let it run from
   `ToolContext::confirmation_source` (see [Calls a Tool Requires Confirmation For](#calls-a-tool-requires-confirmation-for)) — the RBAC (`ProtectedTool`) and scope (`ScopeGuard`) wrappers
   check here, inside `execute()`, so a denial is a tool error: component `Tool`, category
   `Forbidden`, code `tool.permission_denied` (`adk_core::TOOL_PERMISSION_DENIED_CODE`), with
   the missing scopes (`missingScopes`, `requiredScopes`) or the RBAC permission (`permission`)
   in its details. The model is told the call was refused and which permission was missing,
   since `tool_error_response` always shows that code's message. Only `ReadOnly` and `Idempotent`
   tools are retried, after a retryable error or a timeout, with backoff; no retry starts once
   a freeze is observed, and the last attempt's failure stands
8. Post-condition check, then action ledger completion — when the agent has a
   `PostCondition` and the call ran and names the state it should leave
   (`CallIntent::expectation`), a check that does not confirm it answers the call by whether a
   repeat is safe, and steps 9 and 10 do not run (see [Post-Condition Checks](#post-condition-checks)).
   The outcome is then recorded: a call that ran as succeeded, also when its check was unmet; a
   non-idempotent call that timed out or panicked, or whose check could not be made, keeps its
   begun record and is answered with an `outcome_unknown` response
9. `on_tool_error` callbacks (plugins first) — when the tool failed, including an RBAC denial
10. The runner's plugin `after_tool` callbacks, then `AfterToolCallback`,
    `AfterToolCallbackFull`, and enhanced plugins (`after_tool_call`). The first one that fails
    ends the pipeline and withholds the result, since a redaction or screening stage did not
    finish; the call is answered with a `result_withheld` response telling the model the tool
    ran and must not be called again, and its action-ledger record stays completed
11. Tool guardrails' `validate_result` (`LlmAgent`), on the result the model is about to be
    sent — a revision replaces it; a withheld result is answered with a `result_withheld`
    response. A held call's pending response is not screened. A result that ends the turn
    (`skip_summarization` or `escalate`) is then screened by the output guardrails

> **Note:** An `on_tool_error` callback that returns a fallback value replaces the error,
> including an access denial. Keep fallbacks to tools whose failures are safe to paper over.

### Resource Lanes

A tool that drives something only one caller can use at once — a desktop, a browser profile, a
serial device — names it with `Tool::resource_lane`. Calls of tools that name the same lane run
one at a time across every session that shares the lanes (spec 3.8 §7.11):

| Step | The lane |
|------|----------|
| The governed path, approval waits included | Not held, so a call waiting for a person never blocks another session |
| The lane is busy | The call queues, first come first served, and the agent emits a `LaneState::Queued` event |
| The run's task is paused when the call takes the lane | Released until the task is resumed ([Pausing a Task](#pausing-a-task)) |
| The lane is taken | The agent emits `LaneState::Acquired`; the tool's timeout starts after it, so time queued is not counted |
| The call's attempts and retries | Held |
| A call made inside the call — a delegated agent's tool that names the same lane | Takes the lane from the call that holds it, one nested call at a time, instead of waiting for it |
| The call ends | Released |

`Event::tool_lane_event` reads a lane event: the lane, its state, the tool, and the call ID.
Lane events are partial, like tool progress, and are never persisted. `LlmAgent` and
`CodeActAgent` take lanes the same way, through `adk_core::take_resource_lane`.

| Lanes | Shared by |
|-------|-----------|
| `LaneRegistry::shared` (the default) | Every runner and context of the same app in the process |
| `RunnerConfigBuilder::resource_lanes(lanes)` or `Runner::with_resource_lanes` | The runners of the same app given the same `Arc` |
| An implementation of `ResourceLanes` | Whatever it spans, such as several processes |

Lane names are scoped by app: `take_resource_lane` asks the registry for `"{app}/{lane}"`, so two
apps one process hosts never queue behind each other's `desktop`. Two apps that drive one
physical resource name the same lane under one app name, or share a `ResourceLanes` that maps
both names to one permit.

A context wrapper forwards `InvocationContext::resource_lanes` — a graph node's agent and an
`AgentTool` sub-agent take their caller's lanes; one that does not falls back to the process's
registry. A tool wrapper forwards `Tool::resource_lane`, or the wrapped tool's
calls take no lane. A tool that runs a delegated agent on a task of its own wraps the task's
future with `adk_core::carry_held_lanes`, so the delegate's calls take the lane from it;
`LlmAgent` does this for agent-delegation tools. A tool reads its invocation's lanes with
`ToolContext::resource_lanes` (`LaneRegistry::shared` for a context that does not forward them).
The desktop tools of `adk-computer-use` take the `desktop` lane (`COMPUTER_LANE`). Realtime
runners do not take lanes.

```rust
use adk_core::{LaneRegistry, Result, Tool, ToolContext};
use adk_runner::Runner;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

struct Click;

#[async_trait]
impl Tool for Click {
    fn name(&self) -> &str {
        "click"
    }
    fn description(&self) -> &str {
        "Clicks a point on the desktop"
    }
    fn resource_lane(&self) -> Option<&str> {
        Some("desktop")
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Ok(Value::Null)
    }
}

let runner = Runner::builder()
    .app_name("desk")
    .agent(agent)
    .session_service(sessions)
    .resource_lanes(Arc::new(LaneRegistry::new()))
    .build()?;
```

### Post-Condition Checks

A tool whose action can succeed without taking effect — a click that missed, a dialog that
stayed open — states what each call should leave with `CallIntent::expecting` in
`Tool::call_intent`. An agent given a `PostCondition` (`LlmAgentBuilder::post_condition`,
`CodeActAgentBuilder::post_condition`) checks it after the call runs (spec 3.8 §7.11):

The call ran, so a check that does not confirm it never tells the model the step was not done
when repeating it could repeat its effect. `adk_core::verify_post_condition` reports a
`PostConditionCheck`, and `PostConditionCheck::unconfirmed` gives the answer both agents send:

| The check | `ReadOnly` or `Idempotent` tool | `NonIdempotent` tool |
|-----------|---------------------------------|----------------------|
| `Met` | The tool's result | The tool's result |
| `Unmet`: the check ran and did not see the state | `{"status": "unmade", "note": ...}`, `unmade` | An `outcome_unknown` response: the call ran, the state was not seen, check before calling it again. The action-ledger record is completed as succeeded |
| `Unchecked`: the check failed, ran past `PostCondition::timeout`, or the kill switch stopped it | As unmet | The interrupted-call response ("may have taken effect; check its result before calling it again"), `outcome_unknown`. The action-ledger record stays begun, so a replay is answered with an unknown outcome |
| No expectation, or the call failed | The answer as without a check; nothing is checked | The same |

An unconfirmed answer is the step's answer: the `on_tool_error` and after-tool stages do not
replace it, and an ordered batch (`Tool::batch_group`) stops — `LlmAgent` answers its later
calls with the halt text, and `CodeActAgent` raises the answer into the script. A
`NonIdempotent` call that was not confirmed is audited as `outcome_unknown` (cause
`post_condition_unmet` or `post_condition_unchecked`), and a later call with the same tool and
arguments in the same run requires confirmation, so a person decides whether to repeat it.

The check runs while the call still holds its [resource lane](#resource-lanes), so another
session's action cannot change the screen first. It is bounded by `PostCondition::timeout`
(`DEFAULT_POST_CONDITION_TIMEOUT`, 30 s; `DecisionPostCondition::with_timeout` sets it) and
stops as soon as the kill switch refuses work, so a stalled checker never holds the lane past
either.

| Check | Does |
|-------|------|
| `DecisionPostCondition` | Takes a screenshot from a `ComputerActuator` and asks a `DecisionModel` a binary question about it; met when the probability of yes reaches `with_min_probability` (0.5 by default), unmet below it. A refused, unsure or unavailable answer, or no screenshot, is a check that could not be made |
| An implementation of `PostCondition` | `capture` takes the screenshot, none by default; `check` reads it and returns an error when it cannot tell; `timeout` bounds both |
| `adk_core::perform_checked` | Performs a batch of computer actions, each with an optional expectation, and stops at the first action that fails or check that is not met; its `BatchActuation::failure` is `post_condition.unmet` |

```rust
use adk_core::{CallIntent, Result, Tool, ToolContext};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

struct Save;

#[async_trait]
impl Tool for Save {
    fn name(&self) -> &str {
        "save"
    }
    fn description(&self) -> &str {
        "Saves the open document"
    }
    fn call_intent(&self, _args: &Value) -> CallIntent {
        CallIntent::default().expecting("the title bar no longer shows unsaved changes")
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Ok(Value::Null)
    }
}
```

### Decisions for a Group of Calls

Two harness mechanisms let a person decide several held calls at once. Both live in the
`ToolConfirmationHandler` at step 5.9, so `LlmAgent`, `CodeActAgent` and the realtime runners
reach them through the same governed path, and both answer each call with its own arguments
plus a binding to what the person saw, which the governed path checks against the policy again.

| Mechanism | Group | Binding added to each call | Checked again when the call runs |
|-----------|-------|----------------------------|----------------------------------|
| Change set (spec 3.1 §7.26) | Two or more held edits of one model turn | `expect_sha256`: the file's hash at that point of the reviewed diff | The write refuses a file whose content differs (`devtools.stale`) |
| Screen plan (spec 3.7 Q8) | Up to N previewed desktop actions in one window | `plan: { digest, step }`: the plan's fingerprint over its window, steps and targets, and the step number | The step is previewed again on a fresh observation; a target that moved, changed label or left the window runs nothing, ends the plan, and is held for a fresh approval |

A surface without a live prompter shows a screen plan as one card and decides it through
`Harness::decide_held_screen_plan`, with the same bindings and the same
`harness.computer_use.plan_decided` record (see
[Screen plans](../surfaces/index.md#screen-plans)).

Neither is a standing rule: each decision answers only the exact calls it showed, each once.
A call whose arguments differ from the shown ones, a step out of order, and a call of another
plan, window or target are asked about on their own. `computer_use_execute` stays outside every
standing rule, `tool_approvals` entry and hook decision. See
[Screen plans](../harness/packs.md#screen-plans-one-approval-per-plan).

## Answer Status

Every answer the agent writes in place of a tool's result carries an `adk_core::ToolResultStatus`
in the function response's annotations (`adk.tool_result.status`), with the code and category of
the error behind it when there is one (`adk.tool_result.error_code`,
`adk.tool_result.error_category`). The payload the model reads is unchanged; see
[Tool Result Status](../tools/function-tools.md#tool-result-status) for the reading API and the
provider flags.

| Answer, in the [evaluation order](#combining-mechanisms) | Status | Cause annotated |
|---------------------------------------------------------|--------|-----------------|
| 1. Run budget: the batch does not fit | `not_run` | `budget.*` |
| 2–3. A before-tool plugin or callback fails | `not_run` | The callback's error |
| 3. A before-tool callback answers with text | `not_run` | — |
| 3. A before-tool callback answers with a function response, or an enhanced plugin with a result | The callback's own | — |
| 4. Circuit breaker open | `not_run` | — |
| 5.1 Kill switch, including a freeze that ends step 5.9's wait for the handler or refuses a resumed held call | `not_run` | `governance.frozen` or `governance.stale` |
| 5.3 Resume binding mismatch | `refused` | — |
| 5.4 Egress policy refusal | `refused` | — |
| 5.5 Returned unmade by the tool's `call_intent` | `unmade` | — |
| 5.6 `ToolPolicy` denial | `refused` | — |
| 5.6 `ToolPolicy` returns the call unmade | `unmade` | — |
| 5.6 `ToolPolicy` answers not now, after the retries | `not_run` | — |
| 5.7 Tool guardrail denial | `refused` | — |
| 5.9 A declined or timed-out confirmation, or an approval past its window | `refused` | — |
| 5.9 Held for confirmation, including a call the decision gate holds | `held` | — |
| 6. Action ledger record: succeeded / failed / failed with a `not run` text / begun without an outcome | `succeeded` / `failed` / `not_run` / `outcome_unknown` | — |
| 6. Action ledger cannot be read or written | `not_run` | The ledger's error |
| 6. Kill switch after the ledger write | `not_run` | `governance.frozen` or `governance.stale` |
| 7. RBAC or scope denial inside `execute()` (`tool.permission_denied`) | `refused` | `tool.permission_denied` |
| 7. Tool error; timeout or panic of a `ReadOnly` or `Idempotent` tool | `failed` | The tool's error, `tool.timeout`, or `tool.panicked` |
| 7–8. Timeout or panic of a `NonIdempotent` tool | `outcome_unknown` | `tool.timeout` or `tool.panicked` |
| 8. Post-condition not confirmed: `ReadOnly` or `Idempotent` tool | `unmade` | — |
| 8. Post-condition unmet or not made: `NonIdempotent` tool | `outcome_unknown` | — |
| 7. An agent tool whose delegate holds a call | `held` | — |
| 9. `on_tool_error` fallback | None; `outcome_unknown` is kept | — |
| 10. After-tool replacement | None; `outcome_unknown` is kept | — |
| 10. After-tool pipeline fails | `withheld` when the tool ran, else `not_run` | The stage's error |
| 11. Tool guardrails withhold the result | `withheld` when the call ran (now or in the attempt a ledger replay reports); `refused`, `not_run` and `outcome_unknown` stand | — |

Outside the per-call path: a call to an unknown tool, a transfer to an unknown agent, and the
other calls of a turn that transfers are `not_run`; a person's requested call the agent does not
take is `refused`; the runner answers the calls a cancelled run left in flight `outcome_unknown`,
and the calls a stopped process left unanswered from their ledger record, as step 6 does.

## Kill Switch

`GovernanceControl` stops agent execution everywhere it is attached. Every runner has one,
reachable through `Runner::governance()`; share one control across runners with
`Runner::builder().governance(control)`. While it is frozen:

| Point | Effect |
|-------|--------|
| Run start | The run's stream yields a `governance.frozen` error before the session is read |
| Before each model call | The agent ends the run with the error; no request, and so no built-in tool, reaches the provider |
| Before each tool call | The tool does not execute. `LlmAgent` answers the call, and each later call of the same batch, `{"error": "not run: ..."}` and ends the run with the error at its next model call, so the session holds a response for every call; `CodeActAgent` ends the run with the error |
| While a call waits for a decision | The `ToolConfirmationHandler`'s wait ends at once and the call is refused as above; what the wait left open in the approval inbox and store is closed, so no later answer runs it (see [Handler Timeout](#handler-timeout)) |
| A held call | Held calls stay held with their decisions: a run refused at its start never reads them, and a resume refused before its decision is read leaves the decision in the store, so the call resumes after the unfreeze under the policy in force then. `LlmAgent`, which answers a refused resumed call `not run`, withdraws it instead, so its decision is spent |

```rust
use adk_core::GovernanceControl;
use adk_runner::Runner;

let control = GovernanceControl::new();
let runner = Runner::builder()
    .app_name("ops")
    .agent(agent)
    .session_service(session_service)
    .governance(control.clone())
    .build()?;

control.freeze("incident 4012: unexpected payouts");
// ... investigate ...
control.unfreeze();
```

The error is `ErrorCategory::Forbidden` and not retryable, so a caller's retry loop does not
spin against a frozen runner.

### Pausing a Task

`GovernanceControl::pause_task(task, reason)` pauses one task instead of freezing everything:
each run whose `RunConfig::task` is `task` holds at its next tool call, where the governed path
reaches it, and goes on when `resume_task(task)` lifts the pause. Runs of other tasks proceed,
and the paused run is not ended (spec 3.8 §7.11).

| While a task is paused | Effect |
|------------------------|--------|
| A tool call of the task | Waits before the kill-switch check; nothing is recorded until it goes on |
| A call already authorized — past its approval wait, or queued for its resource lane | Waits again before it starts (`adk_core::wait_while_task_paused`); a call that names a lane releases it while it waits and takes it again once the task is resumed (`take_resource_lane`) |
| A freeze | Ends the wait, and the call meets the kill switch |
| The batch's approval fails | Ends the wait with an error, as for a confirmation wait |
| Another task's call | Proceeds |

`LlmAgent` and `CodeActAgent` hold a call at both points; a call that has started runs to its
end.

A mirrored control pauses a task whose `GovernanceScope::Task(id)` state is frozen in its
`GovernanceStateStore`, when the scope is among `GovernanceMirrorConfig::with_scopes`; a task's
state never freezes execution. Pauses and resumes are recorded as `governance.task_pause` and
`governance.task_resume` with an attached audit trail.

```rust
use adk_core::{Content, RunConfig, SessionId, UserId};

runner.governance().pause_task("tidy-downloads", "the user stepped in");
let held = runner
    .run_with_config(
        UserId::new("ana")?,
        SessionId::new("session-1")?,
        Content::new("user").with_text("carry on"),
        Some(RunConfig::builder().task("tidy-downloads").build()),
    )
    .await?;
// ... the run holds at its next tool call ...
runner.governance().resume_task("tidy-downloads");
```

`adk-server` shares one control across every runner it builds (`ServerConfig::governance`) and
exposes `POST /api/admin/freeze` and `POST /api/admin/unfreeze` to administrators — callers with
`SecurityConfig::admin_scope`, `"admin"` by default — through
`ServerBuilder::enable_governance_endpoints`; freezing also pauses background-run and cron
scheduling, and a durable run the switch refuses after it made a call parks at its next
model-call boundary — the refused calls of its batch answered `not run` — and resumes on
unfreeze. See [Server](../deployment/server.md#kill-switch).

The managed runtime (`adk-managed`) builds a `Runner` for every turn of every session, and
each one shares the runtime's control: the operator's from
`DefaultManagedAgentRuntime::with_governance(control)`, or the runtime's own,
`runtime.governance()`. A frozen runtime refuses a turn at its start and stops a running turn
before its next tool or model call, and the session reports the reason as an `error` event.
The runtime's `with_tool_policy` and `with_action_ledger` reach every turn the same way. See
[Managed Agent Runtime](../managed-agents/runtime.md#governance).

| Where the switch is attached | How |
|------------------------------|-----|
| A `Runner` | `Runner::builder().governance(control)`, or the runner's own |
| One run | `RunConfig::builder().governance(control)` |
| `adk-server` | `ServerConfig::governance`, shared by every runner it builds |
| `adk-managed` | `DefaultManagedAgentRuntime::with_governance(control)`, shared by every turn's runner |

`adk-acp` attaches a control on both ACP paths:

| Path | Control |
|------|---------|
| ACP server — an editor prompts an ADK-Rust agent | Every turn's `Runner` shares `AcpServerConfig::governance`; `AcpServerConfigBuilder::governance` shares the operator's. See [ACP server](../acp/server.md#kill-switch) |
| ACP tool server — an external ACP agent calls ADK-Rust tools over MCP over ACP | Each call runs through `authorize_tool_call` and the action ledger under `AcpToolServer::run_config`, which carries the server's own control, `AcpToolServer::governance`. A frozen control answers the call `not run`; a held call with no approver is refused. See [ACP client](../acp/client.md#govern-the-agents-calls) |

Realtime tool calls go through the same governed path, configured or not — see
[Realtime Tools](../realtime/tools.md#the-governed-path). `RealtimeRunner` and
`IntegratedRealtimeRunner` each have a kill switch too, reachable through `governance()` on the
runner and shared with `governance(control)` on its builder; a freeze stops the next call of a
session that is already open, and `RealtimeRunner::run` ends with the error.

Calls that `adk-tool`'s MCP server (`McpServer`) serves go through the same governed path by
default: its `GovernedExecutor` runs each one under the `RunConfig` passed to
`McpServerBuilder::tool_governance`, whose `governance(control)` attaches the switch. A frozen
control refuses the call with `governance.frozen`, a server with no config or no `tool_policy`
refuses every call, and an approval-required call with no approval store or handler is refused
with `mcp.server.no_approver`, since the MCP client never decides a confirmation.
`UngovernedExecutor` is the explicit opt-out — see
[Publish an MCP server](../mcp/server.md#governed-calls).

## Realtime Sessions

A realtime runner built without `tool_governance` governs every call under `RunConfig::default()`
with its own kill switch: no `ToolPolicy`, so a call runs unless the switch is frozen or the call
needs confirmation (`require_tool_confirmation` on `RealtimeAgentBuilder`,
`RealtimeRunnerBuilder` and `IntegratedRealtimeRunnerBuilder`, or a policy's
`RequireApproval`). A live session cannot pause for a person, so such a call is decided by the
config's `ToolConfirmationHandler`, `tool_approvals`, or approval store — or, on an
`IntegratedRealtimeRunner` with a session service, held in the session for `resume_held_calls`.
With none of them the runner refuses the call, answering the model with a reason it can speak
and logging a `warn` event that names the tool. See
[Confirmation in a live session](../realtime/tools.md#confirmation-in-a-live-session).

A held call is answered with a confirmation-pending response that records its approval window
(see [Verdicts](#verdicts)), so the hold stays in the session until a decision resumes it. A
verdict of `ReturnUnmade` or `NotNow` is answered as a refusal with its note or reason: a live
session has no later turn of its own to retry the call in. `Tool::requires_confirmation` holds a
call in `RealtimeAgent` and `IntegratedRealtimeRunner` as it does in `LlmAgent`; the realtime tool
contexts report no `ToolContext::confirmation_source`.

## Audit Records

`Runner::builder().audit_log(recorder)` makes the governed path record each decision before
it takes effect: a call allowed, denied (by the policy, a guardrail, a confirmation, or the
kill switch), or held for approval, and each approval decision with its source. A call whose
record cannot be written is not executed under the default `AuditFailureMode::Block`.
`freeze_recorded` and `unfreeze_recorded` record kill-switch changes with the acting
administrator. Each governed record carries the tool's `toolSource` and `declarationDigest`
when the call's tool is known, and `evidenceDigests` when the call is held with
[evidence](#approving-with-evidence), and a call a callback or plugin answered before the governed
path is recorded as `tool.short_circuit`. See
[Audit Log](audit-log.md#what-the-runtime-records).

## Related

- [Audit Log](audit-log.md) — Signed records of every governed decision

- [Access Control](access-control.md) — RBAC, SSO, audit logging
- [Agent Identity](agent-identity.md) — the acting agent behind every decision
- [Callbacks](../callbacks/callbacks.md) — All callback types and lifecycle
- [Graph Agents](../agents/graph-agents.md) — Checkpoint-based interrupts
- [Guardrails](guardrails.md) — Input/output validation

---

**Previous**: [← Access Control](access-control.md) | **Next**: [Guardrails →](guardrails.md)
