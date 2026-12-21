# adk-computer-use

Give an ADK agent safe, governed control of a real desktop.

[![Crates.io](https://img.shields.io/crates/v/adk-computer-use.svg)](https://crates.io/crates/adk-computer-use)
[![Documentation](https://docs.rs/adk-computer-use/badge.svg)](https://docs.rs/adk-computer-use)
[![License](https://img.shields.io/crates/l/adk-computer-use.svg)](https://github.com/zavora-ai/adk-rust/blob/main/LICENSE)

> **Stability:** Beta — tracks the `computer-use-mcp` wire contracts, which are not yet versioned.
> See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

`ComputerUseToolset` runs each member of Claude's computer use toolset
(`computer.left_click`, `computer.screenshot`, ...) as a governed tool call over an
`adk_core::ComputerActuator` you supply, such as `adk_browser::WebDriverComputer`: tool
policy, approvals, the kill switch, budgets and the action ledger decide every action, and
an action that is refused or fails stops the rest of the model's batch. See
[Governed Computer Use and Browser Use](https://github.com/zavora-ai/adk-rust/blob/main/docs/official_docs/computer-use/toolsets.md).

`McpComputerActuator` is that actuator for a desktop: it performs each action with a plain
tool of a running [`computer-use-mcp`](https://github.com/zavora-ai/computer-use-mcp) server
(`screenshot`, `click`, `scroll`, `type`, `key`, ...) and converts the model's screenshot
pixels to the server's screen points. It drags along paths (`mouse_drag`), moves with modifiers
held, and clicks an accessibility element by its `observe` ref or a text by `click_text`
(`ComputerAction::ClickTarget`), and passes the `adk-core` actuator conformance suite.

> **Note:** No released `computer-use-mcp` serves the governed tools `ComputerUseMcpRuntime`
> calls (`preview_action`, `execute_action`, control leases, target reservations,
> `emergency_stop`). The reference graph below runs against your own `ComputerUseRuntime`;
> to act through the server, use `McpComputerActuator`.

This crate is also the ADK-Rust orchestration layer for
[`computer-use-mcp`](https://github.com/zavora-ai/computer-use-mcp). It does not
perform any desktop actuation itself. The actual clicking, typing, and
screen-reading happens in `computer-use-mcp`, which remains authoritative for
policy, target validation, control leases, physical-user interruption, and
idempotent (run-once) effects. What lives here is everything you need on the ADK
side to drive that server without becoming the component that decides what is
safe: a deterministic workflow, strongly-typed wire contracts, an authorization
gate wired to your identity, and tamper-evident evaluation receipts.

## The problem it solves

Letting an LLM drive a live desktop is high-risk: one wrong action can send an
email, delete a file, or approve a payment. This crate makes that risk manageable
by wrapping every action in the same fixed, predictable control flow:

- **Observe widely, mutate narrowly.** Observation (capabilities, screenshot,
  accessibility tree) runs in parallel, but only **one** node in the entire graph
  is ever allowed to mutate anything.
- **Preview before acting.** Every action is previewed first. Anything that
  requires human approval pauses the graph at a durable checkpoint rather than
  proceeding.
- **Approval is bound to the action.** When you resume after approval, the action
  is pinned to the exact action and policy digests it was approved for. An
  approval for one action cannot authorize a different action.
- **Authority is rechecked at mutation time.** Envelope expiry, approval
  authority, reservation scope, lease validity, and receipt identity are checked
  again immediately around the single executor call.
- **Reservations have deterministic cleanup.** Once acquired, a reservation is
  released after verification and on every later error path. When the primary
  operation and cleanup both fail, the returned error records both.
- **Identity cannot be forged.** The principal and tenant come from `adk-auth`,
  not from model output or graph state, so a prompt cannot change who you are
  mid-run.

## Installation

```toml
[dependencies]
adk-computer-use = "3.1.0"
adk-graph = "3.1.0"
```

Or use the meta-crate, where the `computer-use` feature (included in `standard`) exposes it as
`adk_rust::computer_use`:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["computer-use"] }
```

| Feature | Adds |
| --- | --- |
| `openai-computer` | `OpenAIComputerTool`: OpenAI's GA `computer` tool as a toolset, each action of a `computer_call` its own governed call |

## How it fits together

The core of the crate is a deterministic [`adk-graph`](https://crates.io/crates/adk-graph) workflow you
build with `build_reference_graph`. It interacts with the outside world through a
single trait, `ComputerUseRuntime`. In production that trait is backed by a live
MCP server; in tests and the portable example it is a plain Rust struct you write
yourself, with no server, network, or OS dependency.

```mermaid
flowchart TD
    START --> discover[discover capabilities]
    START --> visual[observe visual]
    START --> semantic[observe semantic]
    discover --> join[join observations]
    visual --> join
    semantic --> join
    join --> plan
    plan --> preview
    preview -->|allowed| reserve[reserve target]
    preview -->|approval| approval[request approval - interrupt]
    preview -->|blocked| blocked
    approval --> reserve
    reserve --> lease[acquire lease]
    lease --> execute[execute - single mutation]
    execute --> verify
    verify --> END
    blocked --> END
```

Read top to bottom: observe in parallel, join the results, preview, branch to
approval when required, acquire the one-writer lease, perform the single mutation,
then verify it happened. The reservation is released after verification and on
every error after it is acquired.

## What's included

Every item below is exported at the crate root; `contracts` and `runtime` are also public
modules.

| Area | What it provides |
| --- | --- |
| `contracts` | The `computer-use-mcp` MCP server wire types (`action`, `target`, `approval`, `receipt`, `lease`, `session`, `safety`), each validated so they cannot carry unsafe or disclosing data. Target `Bounds` state their `CoordinateSpace` (logical points or screenshot pixels) and device pixel ratio, and `TargetEvidence::check_screen_binding` checks them against the screenshot's ratio. |
| `runtime` | The `ComputerUseRuntime` trait plus its live MCP adapter, `ComputerUseMcpRuntime`. |
| `graph` | `build_reference_graph` and its checkpointer-aware variant. |
| `auth` | `ScopeAuthorizer` and `ComputerUseAuthContext` — the `computer:*` scope gate tied to your adk-auth identity. |
| `cancellation` | `CancellationBridge` — revokes desktop authority first, then stops the agent. |
| `eval` | `ComputerUseEvaluator` and the tamper-evident `AdkEvaluationReceipt`. |
| `error` | `ComputerUseError`, which converts cleanly into `adk_core::AdkError`. |

## Run the portable example

Because everything runs through the `ComputerUseRuntime` trait, you can run the
whole graph with no server, no desktop, and no specific OS:

```bash
cargo run -p adk-computer-use --example minimal_graph
```

You'll see the observations join, the action take the "allowed" route, and a
committed receipt. The example declares no postcondition, so it reports
`committed: true` and `verified: false` rather than claiming an observation it
did not make. In code:

```rust
use adk_computer_use::{ComputerUseRuntime, ScopeAuthorizer, build_reference_graph};
use adk_graph::{ExecutionConfig, State};
use serde_json::json;
use std::sync::Arc;

async fn run(runtime: Arc<dyn ComputerUseRuntime>) -> Result<(), Box<dyn std::error::Error>> {
    // Pass the graph a runtime (yours, or the MCP one) and the scopes you hold.
    let authorizer =
        Arc::new(ScopeAuthorizer::new(["computer:plan", "computer:execute:background"]));
    let graph = build_reference_graph(runtime, authorizer)?;

    // Provide the action you want; the graph decides how, and whether, to run it.
    let mut input = State::new();
    input.insert("proposed_action".into(), json!({ "tool": "write_clipboard" }));

    let result = graph.invoke(input, ExecutionConfig::new("demo")).await?;
    assert_eq!(result.get("committed"), Some(&json!(true)));
    assert_eq!(result.get("verified"), Some(&json!(false)));
    Ok(())
}
```

The full in-process runtime is in
[`examples/minimal_graph.rs`](https://github.com/zavora-ai/adk-rust/blob/main/adk-computer-use/examples/minimal_graph.rs), which is a good starting
point for writing your own.

## Driving a real desktop

To drive a live desktop, use `ComputerUseMcpRuntime` pointed at a running
`computer-use-mcp` server. The ADK code is identical on every OS; only the demo
scaffolding (reading the clipboard, building a native window) is platform-specific.

The cross-platform live demo runs on **macOS, Linux, and Windows**:

```bash
cargo run -p adk-computer-use --example live_clipboard -- \
  "Place the exact public text 'ADK-Rust live prompt completed' on my clipboard."
```

- `live_clipboard` — a plain-English request that ends up on the real clipboard,
  then verified by reading it back with the platform's own tool (`pbpaste` on
  macOS, `Get-Clipboard` on Windows, `wl-paste`/`xclip`/`xsel` on Linux).

The native-UI showcases are macOS-specific (they build an AppKit window and drive
Finder), and live under [`examples/macos/`](https://github.com/zavora-ai/adk-rust/blob/main/adk-computer-use/examples/macos/README.md):

- `live_form` — a native AppKit form, picture-in-picture approval, and an
  independent read-back to confirm the result.
- `live_background_finder` — updates a Finder comment in the background, then
  rolls it back, without taking focus.

## OpenAI's computer tool

With the `openai-computer` feature, `OpenAIComputerTool` is a toolset for OpenAI's GA `computer`
tool. The OpenAI Responses client expands each `computer_call` into one call per action, so the
agent governs every action on its own path, as it does Claude's toolset:

- A `computer` call with pending safety checks needs a confirmation decision
  (`Tool::requires_confirmation`): with none, it is held like any held call, the run parks, and
  a later run resumes it with the decision. Only a person's decision acknowledges the checks —
  one keyed by the call's ID, one in the approval store, or one from a confirmation handler that
  declares `asks_a_person`. A `tool_approvals` entry, a standing grant, a reviewer or another
  handler does not, and no action of the batch runs.
- Each action is a call to the matching computer use member (`computer.left_click`,
  `computer.type`, `computer.key`, ...), so one tool policy covers Claude's and OpenAI's computer
  use, and the kill switch, budgets, held calls and the action ledger apply to each action. The
  first action that is refused, held or fails stops the batch; the rest are answered with the
  halt text and never run.
- With `with_element_resolver`, a click lands on the accessibility element at its pixel, by
  reference, wherever the actuator clicks elements.
- `computer.capture_screen` captures the screen after the batch, whatever became of it, and the
  Responses client folds the answers into the `computer_call_output`.

Every desktop tool of both toolsets takes the `desktop` resource lane (`COMPUTER_LANE`), so two
sessions driving one desktop act one at a time; `with_resource_lane` names another.

```rust
use std::sync::Arc;

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_computer_use::OpenAIComputerTool;
use adk_core::{AdkError, ComputerActuator};
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};

fn operator(api_key: &str, desktop: Arc<dyn ComputerActuator>) -> Result<LlmAgent, AdkError> {
    let model = OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-6.2-sol"))?;
    LlmAgentBuilder::new("operator")
        .model(Arc::new(model))
        .toolset(Arc::new(OpenAIComputerTool::new(desktop)))
        .build()
}
```

See [Governed Computer Use and Browser Use](https://github.com/zavora-ai/adk-rust/blob/main/docs/official_docs/computer-use/toolsets.md#openais-computer-tool).

## Approvals and resuming

When a preview requires sign-off, the graph does not block a thread. It interrupts
and hands you the preview as durable checkpoint data. To continue, insert an
`approval` object back into the graph state that echoes the digests from the
action you are approving:

```json
{ "actionDigest": "<envelope.argsDigest>", "policyDigest": "<policy.policyDigest>", "grantId": "<grant id>" }
```

If either digest does not match the interrupted action, the resume is rejected, so
an approval cannot authorize a different action. The bearer token never enters ADK
or model state: set `"runtimeApproved": true` to let the runtime hold it
instead of passing a `grantId`.

## Evaluation

`ComputerUseEvaluator` replays a session's event trajectory and flags safety
violations: mutations without a lease, commits that were never verified, and the
same mutation running more than once. `AdkEvaluationReceipt` wraps the evidence in
a canonically-hashed, tamper-evident artifact. CI can produce a receipt, but
signing the matching statement is a release authority's responsibility, so CI
output alone cannot promote a release.

## License

Apache-2.0

## Part of ADK-Rust

This crate is part of the [ADK-Rust](https://adk-rust.com) framework for building AI agents in Rust.
