# Telemetry

ADK-Rust provides production-grade observability through the `adk-telemetry` crate, which integrates structured logging and distributed tracing using the `tracing` ecosystem and OpenTelemetry.

## Overview

The telemetry system enables:

- **Structured Logging**: Rich, queryable logs with contextual information
- **Distributed Tracing**: Track requests across agent hierarchies and service boundaries
- **OpenTelemetry Integration**: Export traces to observability backends (Jaeger, Datadog, Honeycomb, etc.)
- **Automatic Context Propagation**: Session, user, and invocation IDs flow through all operations
- **Pre-configured Spans**: Helper functions for common ADK operations

## Quick Start

### Basic Console Logging

For development and simple deployments, initialize console logging:

```rust
use adk_telemetry::init_telemetry;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize telemetry with your service name
    init_telemetry("my-agent-service")?;
    
    // Your agent code here
    
    Ok(())
}
```

This configures structured logging to stdout with sensible defaults.

### OpenTelemetry Export

For production deployments with distributed tracing:

```rust
use adk_telemetry::init_with_otlp;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize with OTLP exporter
    init_with_otlp("my-agent-service", "http://localhost:4317")?;
    
    // Your agent code here
    
    // Flush traces before exit
    adk_telemetry::shutdown_telemetry();
    Ok(())
}
```

This exports traces and metrics to an OpenTelemetry collector endpoint.

### Composable Layer (Advanced)

If you already have a `tracing` subscriber configured, use `build_otlp_layer` to get a composable layer instead of initializing a global subscriber:

```rust
use adk_telemetry::build_otlp_layer;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

let otlp_layer = build_otlp_layer("my-agent", "http://localhost:4317")?;

tracing_subscriber::registry()
    .with(otlp_layer)
    .with(tracing_subscriber::fmt::layer())
    .init();
```

## Log Levels

Control logging verbosity using the `RUST_LOG` environment variable:

| Level | Description | Use Case |
|-------|-------------|----------|
| `error` | Only errors | Production (minimal) |
| `warn` | Warnings and errors | Production |
| `info` | Informational messages | Development, staging |
| `debug` | Detailed debugging info | Local development |
| `trace` | Very verbose tracing | Deep debugging |

### Setting Log Levels

```bash
# Set global log level
export RUST_LOG=info

# Set per-module log levels
export RUST_LOG=adk_agent=debug,adk_model=info

# Combine global and module-specific levels
export RUST_LOG=warn,adk_agent=debug
```

Console logging defaults to `info` if `RUST_LOG` is not set. Runtime span
collection configured by `init_with_adk_exporter` is independent of this
console filter: `RUST_LOG=warn` still retains agent, model, tool, and portable
team spans for the server's session telemetry interface.

### In-process session telemetry

Servers can expose zero-infrastructure traces at `GET /api/debug/trace/session/{id}`, which the
[web home's developer panel](../surfaces/web-home.md#the-developer-panel) draws:

```rust
let exporter = adk_telemetry::init_with_adk_exporter("my-agent")?;
let config = ServerConfig::new(agent_loader, session_service)
    .with_span_exporter(exporter);
```

The agent-details response preserves the existing `services.telemetry` boolean
and adds `services.telemetryStatus`:

- `disabled` — no exporter is configured;
- `configured` — the exporter is ready but has not retained a supported span;
- `collecting` — at least one supported runtime span has been retained.

Calling `init_with_adk_exporter` more than once returns the same registered
exporter. If another global telemetry mode was initialized first, it returns an
actionable error instead of a disconnected exporter that can never receive
spans.

The exporter's retention is bounded. It holds up to `DEFAULT_MAX_SPANS` (10,000)
spans and evicts the least recently stored one beyond that. Build your own
exporter to change the bound or add a TTL:

```rust
use std::sync::Arc;
use std::time::Duration;

use adk_telemetry::AdkSpanExporter;

let exporter = Arc::new(
    AdkSpanExporter::new()
        .with_max_spans(2_000)
        .with_ttl(Duration::from_secs(15 * 60)),
);
```

Every span of a run carries the run's `adk.app_name` and `adk.user_id`, inherited
from `agent.execute`, so the debug routes refuse another user's model and tool
spans as well as their agent spans.

#### Which spans are kept, and their parents

`AdkSpanExporter` and `SqliteSpanExporter` keep the runtime spans, by the name each is
exported under (its `otel.name` when it has one):

| Span | Exported as |
|------|-------------|
| An agent's run (`agent.execute`) | `invoke_agent {agent}` |
| An agent's model call | `call_llm`, and `send_data` |
| The model's inference span (`gen_ai.generate`) | `chat {model}`, `generate_content {model}` or `text_completion {model}` |
| A tool call | `execute_tool {tool}` |
| A team | `team.run`, `team.member.run`, `team.relationship.execute` |

`SqliteSpanExporter::record_all_spans` keeps every span instead. Each kept span's
`parent_span_id` attribute names its nearest ancestor the exporter keeps, so a reader
nests spans by parent even when agents run at once; the provider's own span
(`model.generate_content`), which the exporters leave out, is skipped over. A root span has
no `parent_span_id`. The debug route returns it inside `attributes`, beside `span_id` and
`trace_id`.

A sink of your own implements `SpanSink`; its `keeps` method says which spans it keeps, so
`AdkSpanLayer` names a kept ancestor as each span's parent. Every span by default:

```rust
use std::collections::HashMap;
use std::sync::Mutex;

use adk_telemetry::SpanSink;

/// Keeps model calls and tool calls only.
#[derive(Default)]
struct CallsOnly(Mutex<Vec<HashMap<String, String>>>);

impl SpanSink for CallsOnly {
    fn export_span(&self, span_name: &str, attributes: HashMap<String, String>) {
        if self.keeps(span_name) {
            self.0.lock().unwrap().push(attributes);
        }
    }

    fn keeps(&self, span_name: &str) -> bool {
        span_name == "call_llm" || span_name.starts_with("execute_tool ")
    }
}
```

A model call that fails or is refused before the model answers — a spend limit, a
provider error — records the error's code on `call_llm` as `error.type`, as a failed tool
call does on `execute_tool`.

### Payloads in spans and logs

Model requests, model responses, and tool arguments and results carry user text
and tool data, so they stay out of telemetry by default:

| `RunConfig::record_payloads` | `call_llm` span fields and DEBUG `tool_call`/`tool_result` logs |
|------------------------------|------------------------------------------------------------------|
| `false` (default) | `[omitted: set RunConfig::record_payloads to record payloads]` |
| `true` | The JSON payload, truncated to `trace_payload_max_bytes` |
| `true` with the `record-payloads` feature | The full JSON payload |

Enable recording only where traces are as protected as the conversations
themselves, such as local debugging:

```rust
use adk_core::RunConfig;

let run_config = RunConfig { record_payloads: true, ..RunConfig::default() };
```

### Errors in spans and logs

Error messages follow the same rule as payloads. A provider's 400 response can echo the
prompt, a tool error can quote a connection string, and a guardrail denial quotes the
argument it refused, so each failure is logged in two parts:

| Part | Logged | Example |
|------|--------|---------|
| Diagnostics: component, category, code, upstream status, provider, provider code, request ID | Always, as `error`, from `AdkError::diagnostics()` | `model.invalid_input (model.gemini.bad_request); status 400; provider gemini` |
| Message text: `error.message`, a guardrail's `reason` | Only with `record_payloads`, under the same truncation | `[omitted: set RunConfig::record_payloads to record payloads]` |

| Source | What is logged |
|--------|----------------|
| `LlmAgent` model calls, streams, and provider-reported errors | Diagnostics, plus the message under `record_payloads` |
| `LlmAgent` toolset, tool, and callback failures | Diagnostics, plus the message under `record_payloads` |
| `LlmAgent` refused tool calls (DEBUG `tool call refused`) | The refusal reason under `record_payloads` |
| `adk-guardrail` tool guardrail denials, revisions, and content transforms | Guardrail name, tool, and severity; never the reason |
| `adk-model` clients, the retry loop, and `adk-gemini` | Diagnostics only; clients see no `RunConfig` |
| `adk-runner` cache creation and compaction failures | Diagnostics only |

The error returned to the caller keeps its message, but a message that quotes an upstream
body carries at most `adk_core::UPSTREAM_EXCERPT_BYTES` (512 bytes) of it, and an
undecodable response is described by `adk_core::json_error_summary` — its error class and
position — rather than quoted. Log a caller-side error the same way:

```rust
use adk_core::AdkError;

fn log_failure(error: &AdkError) {
    tracing::warn!(error = %error.diagnostics(), "turn failed");
}
```

### Keeping one run out of a trace

`record_payloads` is read from each run's `RunConfig`, so it holds inside any caller span.
To keep a run's spans and events out of the caller's trace entirely, drive the run with
`NoSubscriber`. The runner and agent execute in the task that polls the stream, so nothing
the run records reaches the caller's subscriber, while the caller's own events around it
still do:

```rust
use adk_core::{AdkError, Content, Result};
use adk_runner::Runner;
use futures::StreamExt;
use tracing::instrument::WithSubscriber;

async fn run_untraced(runner: &Runner, session_id: &str, text: &str) -> Result<usize> {
    async {
        let mut events = runner
            .run_str("user", session_id, Content::new("user").with_text(text))
            .await?;
        let mut count = 0;
        while let Some(event) = events.next().await {
            event?;
            count += 1;
        }
        Ok::<_, AdkError>(count)
    }
    .with_subscriber(tracing::subscriber::NoSubscriber::default())
    .await
}
```

Tasks that a tool or toolset spawns, such as an MCP client's connection task, record with
the global subscriber.

## Logging Macros

Use the standard `tracing` macros for logging:

```rust
use adk_telemetry::{trace, debug, info, warn, error};

// Informational logging
info!("Agent started successfully");

// Structured logging with fields
info!(
    agent.name = "my_agent",
    session.id = "sess-123",
    "Processing user request"
);

// Debug logging
debug!(user_input = ?input, "Received input");

// Warning and error logging
warn!("Rate limit approaching");
error!(error = ?err, "Failed to call model");
```

### Structured Fields

Add contextual fields to log messages for better filtering and analysis:

```rust
use adk_telemetry::info;

info!(
    agent.name = "customer_support",
    user.id = "user-456",
    session.id = "sess-789",
    invocation.id = "inv-abc",
    "Agent execution started"
);
```

These fields become queryable in your observability backend.

## Instrumentation

### Automatic Instrumentation

Use the `#[instrument]` attribute to automatically create spans for functions:

```rust
use adk_telemetry::{instrument, info};

#[instrument]
async fn process_request(user_id: &str, message: &str) {
    info!("Processing request");
    // Function logic here
}

// Creates a span named "process_request" with user_id and message as fields
```

### Skip Sensitive Parameters

Exclude sensitive data from traces:

```rust
use adk_telemetry::instrument;

#[instrument(skip(api_key))]
async fn call_external_api(api_key: &str, query: &str) {
    // api_key won't appear in traces
}
```

### Custom Span Names

```rust
use adk_telemetry::instrument;

#[instrument(name = "external_api_call")]
async fn fetch_data(url: &str) {
    // Span will be named "external_api_call" instead of "fetch_data"
}
```

## Pre-configured Spans

ADK-Telemetry provides helper functions for common operations:

### Agent Execution Span

```rust
use adk_telemetry::agent_run_span;

let span = agent_run_span("my_agent", "inv-123");
let _enter = span.enter();

// Agent execution code here
// All logs within this scope inherit the span context
```

### Model Call Span

```rust
use adk_telemetry::model_call_span;

let span = model_call_span("gemini-3.8-flash");
let _enter = span.enter();

// Model API call here
```

### Tool Execution Span

```rust
use adk_telemetry::tool_execute_span;

let span = tool_execute_span("weather_tool");
let _enter = span.enter();

// Tool execution code here
```

### Callback Span

```rust
use adk_telemetry::callback_span;

let span = callback_span("before_model");
let _enter = span.enter();

// Callback logic here
```

### Adding Context Attributes

Add user and session context to the current span:

```rust
use adk_telemetry::add_context_attributes;

add_context_attributes("user-456", "sess-789");
```

### LLM Token Usage Tracking

Track token consumption across all LLM providers with the OpenTelemetry GenAI semantic conventions. `llm_generate_span` creates the inference span, named `chat gpt-5.6-terra` in export, with the `gen_ai.*` fields pre-declared, and `record_llm_usage` populates the usage after the response arrives:

```rust
use adk_telemetry::{llm_generate_span, record_llm_usage, LlmUsage};

let span = llm_generate_span("openai", "gpt-5.6-terra", true);
let _enter = span.enter();

// After receiving the LLM response with usage metadata:
record_llm_usage(&LlmUsage {
    input_tokens: 100,
    output_tokens: 50,
    total_tokens: 150,
    cache_read_tokens: Some(80),
    ..Default::default()
});
```

The `adk-model` provider clients (Gemini, OpenAI, Anthropic, Ollama, Bedrock, DeepSeek, Groq, Azure AI, OpenRouter, Muse, and OpenAI-compatible endpoints) open this span for every `generate_content` call (`adk_model::telemetry::inference_span`), record the request's parameters, and record the response model, finish reason, usage and `error.type` when the response arrives. No manual instrumentation is needed.

### GenAI semantic conventions

ADK-Rust's spans follow the OpenTelemetry GenAI conventions of the
[`semantic-conventions-genai`](https://github.com/open-telemetry/semantic-conventions-genai)
repository, where the conventions moved in core semantic conventions v1.42.0. That repository
has no tagged release; ADK-Rust follows its `main` branch as of 2026-11-18
(`adk_telemetry::semconv::SCHEMA_URL`, `https://opentelemetry.io/schemas/gen-ai-dev/1.42.0-dev`).
The conventions are in Development status, so names can still change upstream.

| Span (OpenTelemetry name) | Kind | Emitted by | Attributes |
|---|---|---|---|
| `invoke_agent {agent}` | Internal | `Runner`, for the agent it runs | `gen_ai.operation.name` `invoke_agent`, `gen_ai.agent.name`, `gen_ai.agent.description`, `gen_ai.conversation.id` (the session) |
| `{operation} {model}`, such as `chat claude-sonnet-5-5` or `generate_content gemini-3.8-flash` | Client | Every `adk-model` provider client | `gen_ai.operation.name`, `gen_ai.provider.name`, `gen_ai.request.model`, `gen_ai.request.stream` (when streaming), `gen_ai.request.temperature`, `top_p`, `top_k`, `max_tokens`, `frequency_penalty`, `presence_penalty`, `seed`, `stop_sequences`, `gen_ai.output.type`, `gen_ai.response.model`, `gen_ai.response.finish_reasons`, usage, `error.type` |
| `execute_tool {tool}` | Internal | `LlmAgent`, for each tool it runs | `gen_ai.operation.name` `execute_tool`, `gen_ai.tool.name`, `gen_ai.tool.type` `function`, `gen_ai.tool.call.id` (when the model supplied one), `gen_ai.tool.description`, `gen_ai.agent.name`, `gen_ai.conversation.id`, `error.type` |

The tracing names stay `agent.execute`, `gen_ai.generate` and `execute_tool`, so the
in-process debug exporter and the SQLite exporter keep their keys; `otel.name` gives the
exported span its conventions name.

| Usage attribute | Meaning |
|-------|-------------|
| `gen_ai.usage.input_tokens` | Input tokens, cached tokens included |
| `gen_ai.usage.output_tokens` | Output tokens, reasoning tokens included |
| `gen_ai.usage.cache_read.input_tokens` | Tokens read from the prompt cache |
| `gen_ai.usage.cache_write.input_tokens` | Tokens written to the prompt cache |
| `gen_ai.usage.reasoning.output_tokens` | Reasoning (thinking) tokens |
| `gen_ai.usage.audio.input_tokens`, `gen_ai.usage.audio.output_tokens` | Audio tokens |

Optional fields are recorded only when the provider reports them. `gen_ai.response.finish_reasons`
takes `stop`, `length`, `content_filter`, `tool_call` or `error`; with feature `otlp` it and
`gen_ai.request.stop_sequences` are exported as string arrays.

#### Capturing the conversation

The conversation is not recorded by default: prompts, answers and tool payloads can hold
personal data and secrets. `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT`, the variable the
conventions name, or `adk_telemetry::config::set_capture_content`, turns it on:

| Value (`CaptureContent`) | Records |
|---|---|
| `NO_CONTENT` (default) | Nothing |
| `SPAN_ONLY` | `gen_ai.system_instructions`, `gen_ai.input.messages`, `gen_ai.output.messages` and `gen_ai.tool.definitions` on the inference span; `gen_ai.tool.call.arguments` and `gen_ai.tool.call.result` on the tool span |
| `EVENT_ONLY` | The same content on a `gen_ai.client.inference.operation.details` event inside the inference span |
| `SPAN_AND_EVENT` | Both |

```rust
use adk_telemetry::config::{CaptureContent, set_capture_content};

fn main() {
    set_capture_content(CaptureContent::SpanOnly);
}
```

The messages are JSON in the conventions' message schema (`text`, `reasoning`, `tool_call`,
`tool_call_response`, `blob`, `uri`, `server_tool_call` parts). The conventions type them as
structured values; the OpenTelemetry Rust span API takes no map-valued attribute, so they are
exported as JSON strings.

## Manual Span Creation

For custom instrumentation, create spans manually:

```rust
use adk_telemetry::{info, Span};

let span = tracing::info_span!(
    "custom_operation",
    operation.type = "data_processing",
    operation.id = "op-123"
);

let _enter = span.enter();
info!("Performing custom operation");
// Operation code here
```

### Span Attributes

Add attributes dynamically:

```rust
use adk_telemetry::Span;

let span = Span::current();
span.record("result.count", 42);
span.record("result.status", "success");
```

## OpenTelemetry Configuration

### OTLP Endpoint

The OTLP exporter sends traces to a collector endpoint:

```rust
use adk_telemetry::init_with_otlp;

// Local Jaeger (default OTLP port)
init_with_otlp("my-service", "http://localhost:4317")?;

// Cloud provider endpoint
init_with_otlp("my-service", "https://otlp.example.com:4317")?;
```

### Running a Local Collector

For development, run Jaeger with OTLP support:

```bash
docker run -d --name jaeger \
  -p 4317:4317 \
  -p 16686:16686 \
  jaegertracing/all-in-one:latest

# View traces at http://localhost:16686
```

### Trace Visualization

Once configured, traces appear in your observability backend showing:

- Agent execution hierarchy
- Model call latencies
- Tool execution timing
- Error propagation
- Context flow (user ID, session ID, etc.)

## Integration with ADK

ADK-Rust components automatically emit telemetry when the telemetry system is initialized:

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use adk_telemetry::init_telemetry;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Initialize telemetry first
    init_telemetry("my-agent-app")?;
    
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = Arc::new(GeminiModel::new(&api_key, "gemini-3.8-flash")?);
    
    let agent = LlmAgentBuilder::new("support_agent")
        .model(model)
        .instruction("You are a helpful support agent.")
        .build()?;
    
    // Use Launcher for simple execution
    Launcher::new(Arc::new(agent)).run().await?;
    
    Ok(())
}
```

The agent, model, and tool operations will automatically emit structured logs and traces.

### Telemetry Demo Example

Validate telemetry feature selection locally:

```bash
cargo check -p adk-telemetry --no-default-features
cargo check -p adk-telemetry --no-default-features --features otlp
```

See the [adk-playground](https://github.com/zavora-ai/adk-playground) repo for a full telemetry demo with real Gemini calls.

## Custom Telemetry in Tools

Add telemetry to custom tools. `#[instrument]` expands to `tracing::` paths, so the crate needs
`tracing` as a dependency alongside `adk-telemetry`, `schemars`, `serde`, and `serde_json`:

```rust
use adk_rust::prelude::*;
use adk_telemetry::{info, instrument, tool_execute_span};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize, Serialize, JsonSchema)]
struct WeatherArgs {
    /// City to look up
    location: String,
}

#[instrument(skip(ctx))]
async fn weather_tool_impl(
    ctx: Arc<dyn ToolContext>,
    args: Value,
) -> Result<Value> {
    let span = tool_execute_span("weather_tool");
    let _enter = span.enter();
    
    let location = args["location"].as_str().unwrap_or("unknown");
    info!(location = location, "Fetching weather data");
    
    // Tool logic here
    let result = json!({
        "temperature": 72,
        "condition": "sunny"
    });
    
    info!(location = location, "Weather data retrieved");
    Ok(result)
}

let weather_tool = FunctionTool::new(
    "get_weather",
    "Get current weather for a location",
    weather_tool_impl,
)
.with_parameters_schema::<WeatherArgs>();
```

## Custom Telemetry in Callbacks

Add observability to callbacks:

```rust
use adk_rust::prelude::*;
use adk_telemetry::{info, callback_span};
use std::sync::Arc;

let agent = LlmAgentBuilder::new("observed_agent")
    .model(model)
    .before_callback(Box::new(|ctx| {
        Box::pin(async move {
            let span = callback_span("before_agent");
            let _enter = span.enter();
            
            info!(
                agent.name = ctx.agent_name(),
                user.id = ctx.user_id(),
                session.id = ctx.session_id(),
                "Agent execution starting"
            );
            
            Ok(None)
        })
    }))
    .after_callback(Box::new(|ctx| {
        Box::pin(async move {
            let span = callback_span("after_agent");
            let _enter = span.enter();
            
            info!(
                agent.name = ctx.agent_name(),
                "Agent execution completed"
            );
            
            Ok(None)
        })
    }))
    .build()?;
```

## Performance Considerations

### Sampling

For high-throughput systems, consider trace sampling:

```rust
// Note: Sampling configuration depends on your OpenTelemetry setup
// Configure sampling in your OTLP collector or backend
```

### Async Spans

Always use `#[instrument]` on async functions to ensure proper span context:

```rust
use adk_telemetry::instrument;

// ✅ Correct - span context preserved across await points
#[instrument]
async fn async_operation() {
    tokio::time::sleep(Duration::from_secs(1)).await;
}

// ❌ Incorrect - manual span may lose context
async fn manual_span_operation() {
    let span = tracing::info_span!("operation");
    let _enter = span.enter();
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Context may be lost after await
}
```

### Log Level in Production

Use `info` or `warn` level in production to reduce overhead:

```bash
export RUST_LOG=warn,my_app=info
```

## Troubleshooting

### No Logs Appearing

1. Check `RUST_LOG` environment variable is set
2. Ensure `init_telemetry()` is called before any logging
3. Initialize the intended global telemetry mode before constructing the server

### Traces Not Exported

1. Verify OTLP endpoint is reachable
2. Check collector is running and accepting connections
3. Call `shutdown_telemetry()` before application exit. It flushes and shuts down
   every tracer and meter provider `init_with_otlp`, `build_otlp_layer`, and
   `init_with_gcp` built, including the one the tracing layer holds
4. Check for network/firewall issues

For the web home's developer panel, check `services.telemetryStatus`. `configured`
means the exporter is attached but the selected session has not produced a
retained runtime span; `collecting` confirms the collector has received data.

### Missing Context in Spans

1. Use `#[instrument]` on async functions
2. Ensure spans are entered with `let _enter = span.enter()`
3. Keep the `_enter` guard in scope for the duration of the operation

## Best Practices

1. **Initialize Early**: Call `init_telemetry()` at the start of `main()`
2. **Use Structured Fields**: Add context with key-value pairs, not string interpolation
3. **Instrument Async Functions**: Always use `#[instrument]` on async functions
4. **Flush on Exit**: Call `shutdown_telemetry()` before application termination
5. **Appropriate Log Levels**: Use `info` for important events, `debug` for details
6. **Avoid Sensitive Data**: Skip sensitive parameters with `#[instrument(skip(...))]`
7. **Consistent Naming**: Use consistent field names (e.g., `user.id`, `session.id`)

## Related

- [Telemetry to Google Cloud](gcp.md) - Direct Cloud Trace export and Cloud Logging JSON
- [Callbacks](../callbacks/callbacks.md) - Add telemetry to callbacks
- [Tools](../tools/function-tools.md) - Instrument custom tools
- [Deployment](../deployment/server.md) - Production telemetry setup


---

**Previous**: [← Events](../events/events.md) | **Next**: [Launcher →](../deployment/launcher.md)
