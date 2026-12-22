# ADK-Rust

**Rust Agent Development Kit (ADK-Rust)** — build AI agents in Rust, including autonomous agents that work on their own inside limits you set, with modular components for models, tools, memory, RAG, security, realtime voice, graph workflows, and more.

[![Crates.io](https://img.shields.io/crates/v/adk-rust.svg)](https://crates.io/crates/adk-rust)
[![Documentation](https://docs.rs/adk-rust/badge.svg)](https://docs.rs/adk-rust)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](../LICENSE)

> **Stability:** Stable — for its own API; each crate it re-exports keeps its own tier. See
> [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

`adk-rust` is the umbrella crate: it re-exports the ADK-Rust crates behind feature flags, grouped into four tiers. It is model-agnostic and deployment-agnostic.

## Autonomous Agents

3.0 builds agents that pursue a goal over many steps, wake themselves, and keep working while
nobody watches:

| Property | What you get |
|----------|--------------|
| **Autonomous** | Goals that iterate until a check passes and park on a decision; wake-ups on a schedule, a file change, a webhook, a queue message, an approval or a finished run |
| **Governed** | One tool path for every agent: tool policies, approvals that hold a call across runs, run budgets and spend caps, a kill switch across replicas, an OS sandbox, a signed audit log |
| **Durable** | Runs that resume after a crash, held calls that survive a restart, and an action ledger that keeps a non-idempotent call from running twice |
| **Observable and steerable** | OpenTelemetry spans, the spend ledger, the kernel's process table, and messages sent to a running turn |

| Module | Feature | What it holds |
|--------|---------|---------------|
| `adk_rust::harness` | `harness` (in `enterprise` and `full`) | The governed harness agent: modes, standing approvals, a sandboxed shell, plans and durable goals |
| `adk_rust::kernel` | `harness-kernel` (in `enterprise` and `full`) | The agent kernel `adk-rust up` runs: processes, wake sources, the event bus and the control plane |
| `adk_rust::surface` | `surface` (in no tier) | The surface engine and the web home, over a harness or a kernel |
| `adk_rust::vision` | `vision` (in `full`); `vision-local` adds the on-device backends | Local-first perception: regions in source pixels, verified weights, the egress gate, cloud describers and `sam-3.1`; with `harness`, the vision pack |

The `autonomy` feature (in `enterprise` and `full`) enables the harness and the kernel together
with durable and background runs, cron and webhook wake-ups, the approvals service, SQLite
stores and the signed audit log. [Build an autonomous agent](../docs/official_docs/autonomy/index.md)
takes one agent from a scaffold to running on its own.

## Supported Providers

| Provider | Feature | Catalog default model |
|----------|---------|-----------------------|
| Gemini | `gemini` (in every tier) | `gemini-helium` |
| OpenAI | `openai` | `gpt-6.2-sol` |
| Anthropic | `anthropic` | `claude-sonnet-5-5` |
| DeepSeek | `deepseek` | `deepseek-flash` |
| Groq | `groq` | `openai/gpt-oss-120b` |
| Ollama | `ollama` | `qwen3.5` |
| OpenRouter | `openrouter` | `qwen/qwen3.7-max` |
| OpenCode Go and Zen | `opencode` | `deepseek-v4.1-flash` |
| Meta Muse | `muse` | `muse-spark-1.3` |
| Amazon Bedrock | `bedrock` | account- and region-specific |
| Azure AI Inference | `azure-ai` | endpoint-specific |
| mistral.rs, in process | `mistralrs` (in no tier) | the local model you load |
| Fireworks, Together, Mistral, Perplexity, Cerebras, SambaNova, xAI, OrcaRouter, API Route, and other OpenAI-compatible APIs | `openai` (`OpenAICompatibleConfig` presets) | per preset |

The catalog defaults are `adk_rust::model::catalog` constants; every client takes any model ID.

Decision models (`adk_rust::DecisionModel`) answer keyed yes-or-no, choice and score questions
with a confidence per answer:

| Decision model | Feature | Default model |
|----------------|---------|---------------|
| `OpenAIDecisionModel` (OpenAI Decisions) | `openai` | `gpt-6-luna` |
| `GeminiDecisionModel` (Gemini Decisions on AI Studio; on Google Cloud with `gemini-vertex`) | `decisions` (in `full`) | `gemini-decision-2` |
| `SystemOneDecisionModel` (System One servers, vLLM `/v1/decisions`) | `decisions` (in `full`) | the model you name |
| `LogprobDecisionModel` (a label-token readout over any OpenAI-compatible chat endpoint) | `decisions` (in `full`) | the model you name |

`decisions` forwards `adk-model`'s `systemone` and `gemini-decisions`. `RoutedLlm`, which picks a
model per request with any of them, needs only `models`.

## Quick Start

**1. Create a new project:**

```bash
cargo new my_agent && cd my_agent
```

**2. Add dependencies:**

```toml
[dependencies]
adk-rust = "3.1.0"
tokio = { version = "1", features = ["full"] }
dotenvy = "0.15"
```

**3. Set your API key:**

```bash
echo 'GOOGLE_API_KEY=your-key' > .env
```

**4. Write `src/main.rs`:**

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;

#[tokio::main]
async fn main() -> AnyhowResult<()> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    let agent = LlmAgentBuilder::new("assistant")
        .instruction("You are a helpful assistant.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

**5. Run:**

```bash
cargo run
```

With the default `minimal` tier, `Launcher` is `adk_runner::Launcher`, a console loop. With the `cli` feature it is `adk_cli::Launcher`, which also serves the REST API (`cargo run -- serve --port 8080`, on `127.0.0.1`); the [web home](../docs/official_docs/surfaces/web-home.md) is served by `adk-rust serve` and `adk-rust up`.

### One Call — `adk_rust::run()`

```rust
use adk_rust::prelude::*;

#[tokio::main]
async fn main() -> AnyhowResult<()> {
    dotenvy::dotenv().ok();
    let response = run("You are a helpful assistant.", "What is Rust?").await?;
    println!("{response}");
    Ok(())
}
```

`run()` checks the Vertex opt-in flags `GOOGLE_GENAI_USE_ENTERPRISE` / `GOOGLE_GENAI_USE_VERTEXAI` (with `gemini-vertex`), then `ANTHROPIC_API_KEY` → `OPENAI_API_KEY` → `GOOGLE_API_KEY` or `GEMINI_API_KEY`, and builds the agent on the catalog default model of the first provider whose feature is compiled. `provider_from_env()` returns that model on its own. The default `minimal` tier compiles only Gemini; add `openai` or `anthropic` to widen detection. When only the key of a provider left out of the build is set, both fail with the feature to enable.

## Adding Tools

```rust
use adk_rust::prelude::*;
use adk_rust::tool::GoogleSearchTool;

fn researcher(model: Arc<dyn Llm>) -> Result<LlmAgent> {
    LlmAgentBuilder::new("researcher")
        .instruction("Search the web and summarize findings.")
        .model(model)
        .tool(Arc::new(GoogleSearchTool::new()))
        .build()
}
```

`tools` is in the `standard` tier and above. Tool calls run through the governed path — tool policy, guardrails, and confirmation — before `execute()`; see [Tool Authorization](../docs/official_docs/security/tool-authorization.md).

## Workflow and Multi-Agent Systems

```rust
use adk_rust::prelude::*;

fn workflows(model: Arc<dyn Llm>, a: Arc<dyn Agent>, b: Arc<dyn Agent>) -> Result<()> {
    // Sequential, parallel, and loop workflows
    let _pipeline = SequentialAgent::new("pipeline", vec![a.clone(), b.clone()]);
    let _parallel = ParallelAgent::new("analysis", vec![a.clone(), b.clone()]);
    let _refiner = LoopAgent::new("refiner", vec![a.clone()]).with_max_iterations(5);

    // A coordinator that transfers to specialists
    let _coordinator = LlmAgentBuilder::new("coordinator")
        .instruction("Delegate tasks to specialists.")
        .model(model)
        .sub_agent(a)
        .sub_agent(b)
        .build()?;
    Ok(())
}
```

## Graph Workflows

```rust
use adk_rust::graph::prelude::*;
use serde_json::json;

fn graph() -> Result<GraphAgent> {
    GraphAgent::builder("processor")
        .node_fn("fetch", |_ctx| async move { Ok(NodeOutput::new().with_update("data", json!("raw"))) })
        .node_fn("transform", |ctx| async move {
            let data = ctx.get("data").cloned().unwrap_or_default();
            Ok(NodeOutput::new().with_update("result", data))
        })
        .edge(START, "fetch")
        .edge("fetch", "transform")
        .edge("transform", END)
        .checkpointer(MemoryCheckpointer::new())
        .build()
}
```

`adk-graph` has no default features, so each capability is forwarded from this crate:

| Feature | Enables | In `full` |
|---------|---------|-----------|
| `graph-functional` | `#[entrypoint]`/`#[task]` functional API | yes |
| `graph-node-cache` | node result caching with content keys | yes |
| `graph-delta` | delta checkpoints | yes |
| `graph-time-travel` | step, fork, and state history | yes |
| `graph-yaml` | workflows from YAML or JSON files (`graph::definition`) | yes |
| `graph-sqlite` | the SQLite checkpointer | no — needs a database |
| `graph-redis-cache` | Redis-backed node cache | no — needs a server |
| `graph-postgres`, `graph-redis`, `graph-mongodb`, `graph-neo4j`, `graph-firestore` | shared-database checkpointers | no — need a server |

## Realtime Voice Agents

This example needs the `openai-realtime` feature, which no tier includes:

```rust
use adk_rust::prelude::*;
use adk_rust::realtime::openai::OpenAIRealtimeModel;
use adk_rust::realtime::{RealtimeAgent, RealtimeModel};

fn voice(api_key: &str) -> Result<RealtimeAgent> {
    let model: Arc<dyn RealtimeModel> =
        Arc::new(OpenAIRealtimeModel::new(api_key, "gpt-realtime-2.1"));

    RealtimeAgent::builder("voice_assistant")
        .model(model)
        .instruction("You are a helpful voice assistant.")
        .voice("alloy")
        .server_vad()
        .build()
}
```

`realtime` is in the `enterprise` tier and enables `adk-realtime` without a provider transport. Each transport is its own feature: `openai-realtime` (OpenAI WebSocket), `gemini-live` (Gemini Live WebSocket), `vertex-live`, `livekit`, `openai-webrtc`, `openai-live` (OpenAI GPT-Live, Experimental, in no tier; `adk_rust::realtime::openai::live`), `muse-voice` (Meta Muse Realtime Voice, Experimental, in no tier; `adk_rust::realtime::muse`), and `gemini-live-interactions` (`gemini-live-1` over the Gemini Live Interactions API, Experimental, in no tier; `adk_rust::realtime::gemini::interactions`):

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["openai-realtime"] }
```

`realtime-recovery` (Experimental, in no tier; `adk_rust::realtime::recovery`) adds opt-in recovery of long-lived sessions: a supervisor reconnects a Gemini Live session or a GPT-Live sideband when its transport drops, within bounded retries.

See the [adk-realtime README](../adk-realtime/README.md).

## Declarative Security

```rust
use adk_rust::auth::{ContextScopeResolver, ScopeGuard};
use adk_rust::prelude::*;
use adk_rust::tool::FunctionTool;
use serde_json::{Value, json};

async fn transfer_funds(_ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
    Ok(json!({ "transferred": args["amount"] }))
}

fn protected_transfer() -> impl Tool {
    // The tool declares the scopes it needs
    let transfer = FunctionTool::new("transfer", "Transfer funds", transfer_funds)
        .with_scopes(&["finance:write", "verified"]);

    // The guard enforces them before execution
    ScopeGuard::new(ContextScopeResolver).protect(transfer)
}
```

`adk-auth` also provides role-based access control, SSO/OIDC token validation, audit sinks, and a signed audit log; the runtime adds tool policies, a kill switch, run budgets, a spend ledger, and an action ledger in `adk-core`.

## Feature Tiers

```toml
# Minimal (default) — agents, models, Gemini, runner, sessions
adk-rust = "3.1.0"

# Standard — minimal + OpenAI, Anthropic (and the adk-anthropic client), skills, graph,
# auth, server, eval, guardrail, plugin, artifacts, tools, memory, telemetry, computer-use
adk-rust = { version = "3.1.0", features = ["standard"] }

# Enterprise — standard + realtime, browser, rag, payments, awp, and autonomy: the
# harness, its kernel, durable and background runs, approvals and signed audit
adk-rust = { version = "3.1.0", features = ["enterprise"] }

# Autonomy alone — an agent that runs unattended, on any tier
adk-rust = { version = "3.1.0", features = ["minimal", "anthropic", "autonomy", "cli"] }

# Full — enterprise + audio, code, sandbox, code-tools, the AWP website, vision, decision
# models, and the graph-functional, graph-node-cache, graph-delta, graph-time-travel, and
# graph-yaml capabilities
adk-rust = { version = "3.1.0", features = ["full"] }

# Gemini Enterprise Agent Platform — every Vertex/EAP integration except realtime
# transports; composable with any tier. Deploy-time tooling is host-side and not included.
adk-rust = { version = "3.1.0", features = ["standard", "gemini-agent-platform"] }

# gemini-agent-platform + the Vertex AI Live API (pulls in the realtime stack)
adk-rust = { version = "3.1.0", features = ["standard", "gemini-agent-platform-full"] }

# Custom selection
adk-rust = { version = "3.1.0", default-features = false, features = ["agents", "gemini", "runner", "sessions", "tools"] }
```

Features outside the tiers, composable with any of them:

| Group | Features |
|-------|----------|
| Providers | `deepseek`, `groq`, `muse`, `ollama`, `openrouter`, `opencode`, `bedrock`, `azure-ai`, `gemini-vertex`, `gemini-interactions`, `mistralrs` |
| CLI | `cli` (with DeepSeek and Groq), `cli-openai`, `cli-anthropic`, `cli-ollama`, `cli-mistralrs`, `cli-all-providers`, `cli-telemetry-otlp`, `optimize` |
| Production backends (need infrastructure) | `postgres-session`, `redis-session`, `mongodb-session`, `firestore-session`, `neo4j-session`, `vertex-session`, `sqlite-memory`, `database-memory`, `redis-memory`, `mongodb-memory`, `neo4j-memory`, `vertex-memory`, `auth-bridge` |
| Managed agents | `managed-runtime` (with the `gemini`, `openai`, `anthropic`, and `ollama` features for its model resolver), `enterprise-client` |
| Server | `yaml-agent`, `agent-engine`, `vertex-remote-engine`; `server` (in `standard`) includes A2A and the agent registry |
| Tools | `mcp`, `mcp-http`, `mcp-sampling`, `memory-tools`, `slack`, `bigquery`, `spanner`, `example-store`, `vertex-agent-registry`, `code-tools`, `code-embedded-js`, `code-embedded-python`, `code-docker`, `codeact`, `codeact-monty` |
| Telemetry | `telemetry-otlp`, `telemetry-sqlite`, `gcp-telemetry`, `record-payloads` |
| Realtime and audio | `openai-realtime`, `gemini-live`, `vertex-live`, `livekit`, `openai-webrtc`, `video-avatar`, `audio-*` (`audio-onnx` covers Whisper, Distil-Whisper, Moonshine and Chatterbox), `kokoro`, `qwen3-tts`, `all-onnx` |
| Harness packs | `harness-browser`, `harness-computer-use`, `harness-payments`, `harness-voice`, `harness-managed`, `harness-web`, `harness-mcp`, `harness-hooks`, `harness-encrypted`, `harness-memory-local` |
| Surfaces | `surface` — the surface engine and the web home |
| Vision | `vision` — `adk-vision` with the fetcher, cloud describers, `sam-3.1` and the privacy guardrail (in `full`); `vision-local` — the on-device backends on ONNX Runtime and Candle (in no tier) |
| Graph actions | `action`, `action-http` (with RSS), `action-trigger`, `action-full` |
| Other | `acp`, `skills-progressive-disclosure`, `sandbox-workspace`, `sandbox-docker`, `aws-secrets`, `azure-keyvault`, `gcp-secrets`, `gcp-model-armor`, `gcs-artifacts`, `vertex-sandbox`, `vertex-eval`, `vertex-rag`, `agent-retrieval`, `vertex-skill-registry`, `gcp-deploy` |

`adk-rust/Cargo.toml` is the authoritative list.

## Modules

Each enabled crate is re-exported as a module: `agent`, `model`, `tool`, `skill`, `session`, `artifact`, `memory`, `runner`, `server`, `telemetry`, `graph`, `realtime`, `browser`, `eval`, `guardrail`, `auth`, `payment`, `plugin`, `audio`, `rag`, `code`, `sandbox`, `computer_use`, `managed`, `harness`, `kernel`, `surface`, `awp`, `acp`, `website`, `site`, `vision`, `anthropic_client`, `deploy`, and others. `adk_core` is re-exported at the crate root, and `adk_rust::prelude` brings the common types into scope.

## Changes in 3.1

Every change to a Stable crate is additive. One Beta type changes shape: `adk_kernel::drivers::EffectClass`; see [What's new in 3.1](https://github.com/zavora-ai/adk-rust/blob/main/docs/official_docs/whats-new-3.1.md).

- Decision models: `DecisionModel`, typed decision turns, the decision gate, and the `decisions` feature (in `full`) for the Gemini Decisions, System One and logprob backends.
- A `Receipt` for every metered model call and rate cards for every current-generation model. `BudgetLedger`, a budget tree your code reserves in, and `TurnJournal`, which makes a `DecisionTurn` exactly once; agent runs use neither.
- `RequestOptions`: effort, tool choice, service tier, cache policy, end-user identity and compaction in one provider-neutral form.
- Realtime: `openai-live` (GPT-Live 1.2), `muse-voice` (Muse Realtime Voice), `gemini-live-interactions` and `realtime-recovery`, each Experimental.
- Defaults: `gemini-helium` for Gemini, `gpt-6.2-sol` for OpenAI and `gemini-live-1` for Gemini Live.

See [What's new in 3.1](../docs/official_docs/whats-new-3.1.md) and the [changelog](../CHANGELOG.md).

## Changes in 3.0

- The server binds `127.0.0.1` and refuses unlisted hosts and cross-origin requests by default.
- Tool calls run through one governed path: tool policy, guardrails, and confirmation bound to the acting agent and the tool's origin.
- Run budgets, a spend ledger, an action ledger, durable runs, approvals, and audit records are part of the runtime, with stores on every session backend.
- `standard` includes `computer-use`; provider features also enable `adk-managed`'s model resolver when `managed-runtime` is on.
- `autonomy` (in `enterprise` and `full`) turns on everything an agent needs to run unattended: the harness and its kernel, durable and background runs with cron and webhook wake-ups, the approvals service, SQLite stores, and the signed audit log.
- The 19 features that only aliased a sibling are removed: `cerebras`, `fireworks`, `mistral`, `perplexity`, `sambanova` and `together` (use `openai`); `whisper-onnx`, `distil-whisper`, `moonshine` and `chatterbox` (use `audio-onnx`); `action-code`, `action-db` and `action-email` (use `action`); `action-rss` (use `action-http`); `a2a` and `agent-registry` (use `server`); `cli-deepseek` and `cli-groq` (use `cli`); and `personas` (use `eval`).
- New crates: `adk-harness` (the governed harness agent), `adk-kernel` (the agent kernel behind `adk-rust up`), `adk-surface` (the web home, terminal, phone and chat surfaces), `adk-site`, `adk-drivers` and `adk-website` (the AWP website product), and `adk-vision` (local-first perception, `vision` and `vision-local`). `enterprise` and `full` include the harness and the kernel through `autonomy`, `full` also the website and vision; `surface` and `vision-local` are opt-in.

See [What's new in 3.0](../docs/official_docs/whats-new-3.0.md), the [2.x to 3.0 migration guide](../docs/official_docs/migration/2.x-to-3.0.md) and the [changelog](../CHANGELOG.md).

## Documentation

- [API Reference](https://docs.rs/adk-rust)
- [Official Guides](../docs/official_docs/index.md)
- [Examples](https://github.com/zavora-ai/adk-playground) — the adk-playground repository

## License

Apache-2.0
