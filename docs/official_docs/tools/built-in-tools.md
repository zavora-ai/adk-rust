# Built-in Tools

ADK-Rust provides several built-in tools that extend agent capabilities without requiring custom implementation. These tools are ready to use out of the box and integrate seamlessly with the agent framework.

Provider-native tools are declared through the normal `Tool` API, so you can mix native tools such as Gemini Google Search, Anthropic Web Search, or OpenAI Responses web search with ordinary `FunctionTool` instances in the same agent.

## Overview

| Tool | Purpose | Use Case |
|------|---------|----------|
| `#[tool]` macro | Zero-boilerplate custom tools | Any custom function — [see Function Tools](function-tools.md) |
| `FunctionTool` | Manual custom tool registration | Dynamic tools, closures |
| `GoogleSearchTool` | Web search via Gemini | Real-time information retrieval |
| `UrlContextTool` | Gemini URL grounding | Summarize or reason over live URLs |
| `GoogleMapsTool` | Gemini Google Maps grounding | Places, routes, and local context |
| `GeminiCodeExecutionTool` | Gemini native code execution | Server-side Python execution |
| `AnthropicAdvisorTool` | Claude's advisor tool (`advisor_20260301`, beta) | The executor consults a stronger Claude model inside the request; see [Anthropic](../models/anthropic.md#advisor-tool) |
| `WebSearchTool` | Anthropic native web search | Claude server-side web search; `with_dynamic_filtering()` declares `web_search_20260209`, and `with_allowed_callers(["direct"])` turns its dynamic filtering off |
| `OpenAIWebSearchTool` | OpenAI Responses web search | OpenAI-hosted retrieval |
| `DeepSeekWebSearchTool` | DeepSeek Responses web search | DeepSeek server-side search with `deepseek-v4-pro` on `OpenAIResponsesClient` at `https://api.deepseek.com` |
| `DeepSeekHostedWebTool` | DeepSeek hosted `deepseek_web_search` and `deepseek_read_url` | Search and URL reading on `deepseek-flash` with `DeepSeekClient`; steps replayed with their signatures, citations returned |
| `AgentTool` | Wrap agents as callable tools | Agent composition and delegation |
| `ExitLoopTool` | Loop termination | Controlling LoopAgent iterations |
| `LoadArtifactsTool` | Artifact loading | Accessing stored binary data |

## GoogleSearchTool

`GoogleSearchTool` enables agents to search the web using Google Search. This tool is handled internally by Gemini models through the grounding feature, meaning the search is performed server-side by the model itself.

### Basic Usage

```rust
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-3.8-flash")?;

    // Create the GoogleSearchTool
    let search_tool = GoogleSearchTool;

    // Add to agent
    let agent = LlmAgentBuilder::new("research_assistant")
        .description("An assistant that can search the web for information")
        .instruction(
            "You are a research assistant. When asked about current events, \
             recent news, or factual information, use the google_search tool \
             to find accurate, up-to-date information."
        )
        .model(Arc::new(model))
        .tool(Arc::new(search_tool))
        .build()?;

    println!("Agent created with Google Search capability!");
    Ok(())
}
```

### How It Works

Unlike regular function tools, `GoogleSearchTool` operates differently:

1. **Server-side execution**: The search is performed by Gemini's grounding feature, not locally
2. **Automatic invocation**: The model decides when to search based on the query
3. **Integrated results**: Search results are incorporated directly into the model's response

> **Note:** The answer text contains only what the model wrote. The search queries,
> sources and supports are in the response's `provider_metadata` (`webSearchQueries`,
> `groundingChunks`, `groundingSupports`); display them as your application's grounding
> requirements specify.

The tool implementation returns an error if called directly because the actual search happens within the Gemini API:

```rust
// This is handled internally - you don't call it directly
async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
    Err(AdkError::tool("GoogleSearch is handled internally by Gemini"))
}
```

### Tool Details

| Property | Value |
|----------|-------|
| Name | `google_search` |
| Description | "Performs a Google search to retrieve information from the web." |
| Parameters | Determined by Gemini model |
| Execution | Server-side (Gemini grounding) |
| Effect | `ToolEffect::ReadOnly` |

> **Important:** a run's `ToolPolicy` decides whether the tool is attached to each request, and
> every search the response reports counts against the run's tool-call budget and cost. A
> default-deny `DeclarativePolicy` withholds it unless a rule allows it, such as
> `allow_read_only()`. See [Built-in Tools](../security/tool-authorization.md#built-in-tools).

### Use Cases

- **Current events**: "What happened in the news today?"
- **Factual queries**: "What is the population of Tokyo?"
- **Recent information**: "What are the latest developments in AI?"
- **Research tasks**: "Find information about renewable energy trends"

### Example Queries

```rust
// The agent will automatically use Google Search for queries like:
// - "What's the weather forecast for New York this week?"
// - "Who won the latest championship game?"
// - "What are the current stock prices for tech companies?"
```

## AgentTool

`AgentTool` wraps any agent as a callable tool, enabling delegate-and-return
composition: the caller invokes a child, receives its result, and then resumes.
State and artifact deltas emitted by the child are merged into the parent tool
event. The child session also applies each event immediately, so later steps in
a delegated workflow see earlier state/history changes.

Legacy defaults remain isolated and backward compatible. Portable teams opt in
to parent history/state snapshots, memory forwarding, propagated failures,
finite delegation depth, exact state/history projections, and internal execution
of registered child handoffs. A consumed child handoff remains visible as an
event but its transfer action is cleared before forwarding, so the parent Runner
cannot execute it twice. Request
metadata, cancellation, scopes, secrets, artifacts, and parallel shared state
follow the configured forwarding policy. `AgentTool` itself does not run the
Runner's global handoff loop; a compiled `TeamSpec` supplies the exact nested
handoff registry for mixed topologies. Compiled teams also opt in to nested event forwarding so
delegated activity remains visible on the parent event stream; standalone
`AgentTool` keeps legacy event output unless `forward_events(true)` is selected.

For controlled write-back, use `output_state_keys` independently from the input
`state_keys` projection. `state_merge_policy(RejectConflicts)` compares the
current parent value with the snapshot taken when delegation began and rejects
conflicting writes atomically. `artifact_prefixes` applies the same allowlist
principle to artifact names. Standalone defaults remain last-writer-wins with
unrestricted output for backward compatibility; compiled teams opt into their
exact edge policy.

### Basic Usage

```rust
use adk_rust::prelude::*;
use adk_tool::AgentTool;
use std::sync::Arc;

let sub_agent = LlmAgentBuilder::new("summarizer")
    .description("Summarizes text content")
    .instruction("Summarize the provided text concisely.")
    .model(model.clone())
    .build()?;

let agent_tool = AgentTool::new(Arc::new(sub_agent));

let coordinator = LlmAgentBuilder::new("coordinator")
    .instruction("Use the summarizer tool when asked to summarize content.")
    .model(model.clone())
    .tool(Arc::new(agent_tool))
    .build()?;
```

### How It Works

1. The parent agent decides to call the wrapped agent as a tool
2. `AgentTool` creates an invocation context with `StreamingMode::None`, in the parent's
   session scope, and a run config derived from the parent's (see below)
3. The sub-agent runs to completion and accumulates its full response
4. The response is returned to the parent agent
5. State deltas and artifact deltas are forwarded to the parent context

### What the Delegate Inherits

The delegate's run config is built from the caller's field by field:

| Fields | Delegate gets |
|--------|---------------|
| `budget`, `budget_tracker`, `governance`, `tool_policy`, `tool_approvals`, `approval_store`, `approval_service`, `durable_run_id`, `action_ledger`, `spend_ledger`, `llm_spend_estimate`, `audit`, `invocation_hooks`, `tool_confirmation_handler`, `tool_confirmation_timeout`, `deny_on_confirmation_timeout`, `tool_concurrency`, `max_transfer_depth`, `auto_cache`, `record_payloads`, `trace_payload_max_bytes`, `history_max_events` | The caller's, shared for the whole invocation |
| `acting` | The caller's, with the delegate's principal and the caller appended to the delegation chain |
| `transfer_targets`, `parent_agent` | The delegate's own topology (`Agent::configure_run`, `Agent::transfer_targets_for`), never the caller's handoff targets |
| `cached_content` | None; a context cache is built for one agent's instructions and tools |
| `runtime_toolsets` | None; invocation toolsets are attached for the caller's agent |
| `tool_confirmation_decisions`, `tool_confirmation_fingerprints` | None, except a decision for the delegate's held call on resume (see [Calls Held Inside an Agent Tool](../security/tool-authorization.md#calls-held-inside-an-agent-tool)) |
| `streaming_mode` | `StreamingMode::None` |

### Tool Details

| Property | Value |
|----------|-------|
| Name | Same as the wrapped agent's name |
| Description | Same as the wrapped agent's description |
| Parameters | `request`: string (the input to send to the sub-agent) |
| Effect | `ToolEffect::NonIdempotent` (the default) |
| Returns | `{"response": "..."}` with the sub-agent's text output, plus `"server_tool_responses": [...]` with the payloads of its provider-side tool results (such as Gemini code execution's `codeExecutionResult`) when it ran any, never a provider's replay-only copy of its turn; the tool result the sub-agent ended on when it ended on one (a tool that skips summarization, or a nested `AgentTool` with `skip_summarization(true)`), or `{"responses": [{"name", "response"}, ...]}` for several |

### Failures and Timeouts

| Outcome | `ReturnErrorObject` (default) | `Propagate` |
|---------|-------------------------------|-------------|
| The sub-agent fails | `{"error": "agent execution failed: <component>.<category> (<code>)", "agent": "<name>"}` result, without the sub-agent's error message unless the tool sets `expose_error_messages(true)` | The sub-agent's error, with its category and code; `LlmAgent` sends the model only those, not the message |
| A write breaks the state merge policy | `{"error": "...", "agent": "...", "code": "tool.agent.state_policy_violation"}` result | A `tool.agent.state_policy_violation` error |
| The delegation runs past `timeout` | `Timeout` tool error | `Timeout` tool error |
| The sub-agent holds a call for confirmation | The call is held by the parent | The call is held by the parent |

The sub-agent's error message can quote credentials, internal hosts, or upstream response
bodies, and the result is sent to the calling agent's model provider and stored in its session,
so `ReturnErrorObject` redacts it as `LlmAgent` redacts tool errors. An error with code
`tool.invalid_arguments` keeps its message.

A timeout is a failed call in both modes, so `on_tool_error`, the circuit breaker, retries and
the action ledger see it. The calling agent enforces the limit itself and reports
`tool.timeout`; a `NonIdempotent` delegation cut mid-flight is answered with an unknown outcome.
Executed directly, the tool returns `tool.agent.timeout`.

### Forwarded Events

With `forward_events(true)`, the sub-agent's events are emitted on the parent's event stream.
A complete event waits for the client like a tool result does, so it always reaches the
session. A partial event that cannot be delivered within 100 ms is dropped; the first drop is
logged at `warn`, the total at the end of the call, and one `[adk: forwarded events dropped]`
progress event on the `events` stream precedes the next delivered partial event.

Forwarded events carry the tool's own branch, `{caller branch}.{tool}@{call id}`
(`adk_core::history::tool_branch`). The caller's history leaves events on that branch out, so
the caller's model receives the sub-agent's answer once, as the tool's response, and never its
turns as the caller's own.

### Key Behavior

- Sub-agents run in non-streaming mode internally for reliable response capture
- State changes (`output_key`) from the sub-agent propagate to the parent session
- Artifacts saved by the sub-agent are forwarded to the parent context
- See [Multi-Agent Systems](../agents/multi-agent.md) for more on agent composition patterns

## ExitLoopTool

`ExitLoopTool` is a control tool used with `LoopAgent` to signal when an iterative process should terminate. When called, it sets the `escalate` flag, causing the loop to exit.

### Basic Usage

```rust
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-3.8-flash")?;

    // Create an agent with ExitLoopTool for iterative refinement
    let refiner = LlmAgentBuilder::new("content_refiner")
        .description("Iteratively improves content quality")
        .instruction(
            "Review the content and improve it. Check for:\n\
             1. Clarity and readability\n\
             2. Grammar and spelling\n\
             3. Logical flow\n\n\
             If the content meets all quality standards, call the exit_loop tool.\n\
             Otherwise, provide an improved version."
        )
        .model(Arc::new(model))
        .tool(Arc::new(ExitLoopTool::new()))
        .build()?;

    // Use in a LoopAgent
    let loop_agent = LoopAgent::new(
        "iterative_refiner",
        vec![Arc::new(refiner)],
    ).with_max_iterations(5);

    println!("Loop agent created with exit capability!");
    Ok(())
}
```

### How It Works

1. The agent evaluates whether to continue or exit
2. When ready to exit, the agent calls `exit_loop`
3. The tool sets `actions.escalate = true` and `actions.skip_summarization = true`
4. The `LoopAgent` detects the escalate flag and stops iterating

### Tool Details

| Property | Value |
|----------|-------|
| Name | `exit_loop` |
| Description | `"Exits the loop.\nCall this function only when you are instructed to do so."` |
| Parameters | None |
| Returns | Empty object `{}` |
| Effect | `ToolEffect::NonIdempotent` (the default) |

> **Note:** `ExitLoopTool`, `LoadArtifactsTool`, and `AgentTool` keep the default
> `NonIdempotent` effect, so a default-deny `DeclarativePolicy` withholds them, and
> `allow_read_only()` does not admit them; allow them by name.

### Best Practices

1. **Clear exit criteria**: Define specific conditions in the agent's instruction
2. **Always set max_iterations**: Prevent infinite loops as a safety measure
3. **Meaningful instructions**: Help the agent understand when to exit

```rust
// Good: Clear exit criteria
.instruction(
    "Improve the text until it:\n\
     - Has no grammatical errors\n\
     - Is under 100 words\n\
     - Uses active voice\n\
     When all criteria are met, call exit_loop."
)

// Avoid: Vague criteria
.instruction("Improve the text. Exit when done.")
```

## LoadArtifactsTool

`LoadArtifactsTool` allows agents to retrieve stored artifacts by name. This is useful when agents need to access files, images, or other binary data that was previously saved.

### Basic Usage

```rust
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-3.8-flash")?;

    // Create agent with artifact loading capability
    let agent = LlmAgentBuilder::new("document_analyzer")
        .description("Analyzes stored documents")
        .instruction(
            "You can load and analyze stored artifacts. \
             Use the load_artifacts tool to retrieve documents by name. \
             The tool accepts an array of artifact names."
        )
        .model(Arc::new(model))
        .tool(Arc::new(LoadArtifactsTool::new()))
        .build()?;

    println!("Agent created with artifact loading capability!");
    Ok(())
}
```

### Tool Details

| Property | Value |
|----------|-------|
| Name | `load_artifacts` |
| Description | "Loads artifacts by name and returns their content. Accepts an array of artifact names." |
| Parameters | `artifact_names`: Array of strings (required) |
| Returns | Object with `artifacts` array |
| Effect | `ToolEffect::NonIdempotent` (the default) |

### Parameters

The tool expects a JSON object with an `artifact_names` array:

```json
{
  "artifact_names": ["document.txt", "image.png", "data.json"]
}
```

### Response Format

The tool returns an object containing the loaded artifacts:

```json
{
  "artifacts": [
    {
      "name": "document.txt",
      "content": { "type": "text", "text": "The text content of the document..." }
    },
    {
      "name": "image.png",
      "content": {
        "type": "inline_data",
        "mime_type": "image/png",
        "data_base64": "iVBORw0KGgo...",
        "size_bytes": 20480
      }
    },
    {
      "name": "missing.txt",
      "error": "Artifact not found"
    }
  ]
}
```

An artifact whose part is neither text nor inline data is returned as
`{"type": "unknown"}`. Without an artifact service the call fails with the tool error
`ArtifactService not available`.

### Requirements

For `LoadArtifactsTool` to work, you need:

1. An `ArtifactService` configured in the runner
2. Artifacts previously saved to the service
3. The tool added to the agent

```rust
use adk_rust::prelude::*;
use std::sync::Arc;

// Set up artifact service
let artifact_service = Arc::new(InMemoryArtifactService::new());

// Configure runner with artifact service
let runner = Runner::builder()
    .app_name("document_app")
    .agent(agent)
    .session_service(Arc::new(InMemorySessionService::new()))
    .artifact_service(artifact_service)
    .build()?;
```

## Combining Built-in Tools

You can use multiple built-in tools together:

```rust
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-3.8-flash")?;

    // Create agent with multiple built-in tools
    let agent = LlmAgentBuilder::new("research_agent")
        .description("Research agent with search and artifact capabilities")
        .instruction(
            "You are a research agent. You can:\n\
             - Search the web using google_search for current information\n\
             - Load stored documents using load_artifacts\n\
             Use these tools to help answer questions comprehensively."
        )
        .model(Arc::new(model))
        .tool(Arc::new(GoogleSearchTool))
        .tool(Arc::new(LoadArtifactsTool::new()))
        .build()?;

    println!("Multi-tool agent created!");
    Ok(())
}
```

## Creating Custom Built-in Tools

You can create your own tools following the same pattern as built-in tools by implementing the `Tool` trait:

```rust
use adk_rust::prelude::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

pub struct MyCustomTool;

impl MyCustomTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for MyCustomTool {
    fn name(&self) -> &str {
        "my_custom_tool"
    }

    fn description(&self) -> &str {
        "Description of what this tool does"
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        // Your tool logic here
        Ok(json!({ "result": "success" }))
    }
}
```

## API Reference

### GoogleSearchTool

```rust
impl GoogleSearchTool {
    /// Create a new GoogleSearchTool instance
    pub fn new() -> Self;
}
```

### ExitLoopTool

```rust
impl ExitLoopTool {
    /// Create a new ExitLoopTool instance
    pub fn new() -> Self;
}
```

### LoadArtifactsTool

```rust
impl LoadArtifactsTool {
    /// Create a new LoadArtifactsTool instance
    pub fn new() -> Self;
}

impl Default for LoadArtifactsTool {
    fn default() -> Self;
}
```

## Related

- [Function Tools](function-tools.md) - Creating custom function tools
- [MCP Tools](mcp-tools.md) - Using MCP servers as tool providers
- [Workflow Agents](../agents/workflow-agents.md) - Using ExitLoopTool with LoopAgent
- [Artifacts](../artifacts/artifacts.md) - Managing binary data with artifacts

---

**Previous**: [← Function Tools](function-tools.md) | **Next**: [Browser Tools →](browser-tools.md)
