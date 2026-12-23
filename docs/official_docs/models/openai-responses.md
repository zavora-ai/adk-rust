# OpenAI Responses API

ADK-Rust provides a dedicated client for OpenAI's [Responses API](https://platform.openai.com/docs/api-reference/responses) (`/v1/responses` endpoint) — the successor to the Chat Completions API. The Responses API is the recommended way to use current GPT-5.6 models, including their full reasoning-effort range.

> **Note:** Chat Completions rejects function tools on GPT-5.6 and later while reasoning is on, so `OpenAIClient` sends those tool-carrying requests through the Responses API automatically. See [Tool Calls on GPT-5.6 and Later](./providers.md#tool-calls-on-gpt-56-and-later).

## Overview

| Item | Value |
|------|-------|
| Endpoint | `POST /v1/responses` |
| Client | `OpenAIResponsesClient` (implements `Llm`) |
| Config | `OpenAIResponsesConfig` |
| Feature | `openai` on `adk-model` or `adk-rust`; `openai-ws` adds the WebSocket transport |
| Capabilities | Streaming and non-streaming, reasoning summaries, function tools, OpenAI-hosted tools, `previous_response_id` continuation, structured output through `text.format`, background polling and cancellation |

## When to Use Which Client

| Feature | `OpenAIClient` (Chat Completions) | `OpenAIResponsesClient` (Responses) |
|---------|-----------------------------------|--------------------------------------|
| Endpoint | `/v1/chat/completions` | `/v1/responses` |
| Models | Chat-compatible models | Current GPT and reasoning models |
| Reasoning summaries | Not available | Native support |
| Built-in tools | Not available | Web search, file search, code interpreter, and the other hosted tools |
| Server-side state | Session history | Session history, or `previous_response_id` |
| Structured output | `response_format` | `text.format` |
| Reasoning effort `max` | Rejected | Supported |

Use `OpenAIResponsesClient` for reasoning summaries, hosted tools, server-side state, or
reasoning effort `max`. `OpenAIClient` already sends tool-carrying requests for GPT-5.6 and
later through the Responses API.

---

## Installation

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["openai"] }
adk-model = { version = "3.1.0", features = ["openai"] }
adk-tool = "3.1.0"
anyhow = "1"
dotenvy = "0.15"
schemars = "1"   # tool parameter schemas
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["full"] }
```

Or with `adk-model` directly:

```toml
[dependencies]
adk-model = { version = "3.1.0", features = ["openai"] }
```

> **Note:** the `openai` feature enables the `byot` feature of `async-openai` 0.41, and
> Cargo enables a feature for every user of a crate in the build. If your application also
> calls `async-openai` directly, set `stream` on each request yourself: with `byot`,
> `create_stream` no longer sets `stream: true` for you.

Set your API key:

```bash
export OPENAI_API_KEY="sk-..."
```

---

## Quick Start

```rust
use adk_rust::prelude::*;
use adk_rust::session::{CreateRequest, SessionService};
use adk_rust::futures::StreamExt;
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use std::collections::HashMap;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("OPENAI_API_KEY")?;

    // 1. Create the Responses API client
    let config = OpenAIResponsesConfig::new(&api_key, "gpt-5.6-terra");
    let model = Arc::new(OpenAIResponsesClient::new(config)?);

    // 2. Build an agent
    let agent = Arc::new(
        LlmAgentBuilder::new("assistant")
            .instruction("You are a helpful assistant. Be concise.")
            .model(model)
            .build()?,
    );

    // 3. Create a session
    let sessions: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
    sessions.create(CreateRequest {
        app_name: "my_app".into(),
        user_id: "user".into(),
        session_id: Some("s1".into()),
        state: HashMap::new(),
    }).await?;

    // 4. Run through the Runner
    let runner = Runner::builder()
        .app_name("my_app")
        .agent(agent)
        .session_service(sessions)
        .build()?;

    let message = Content::new("user").with_text("What is the capital of France?");
    let mut stream = runner.run(
        adk_rust::UserId::new("user")?,
        adk_rust::SessionId::new("s1")?,
        message,
    ).await?;

    while let Some(event) = stream.next().await {
        let event = event?;
        // Streamed deltas arrive as partial events; the final event carries the whole answer.
        if event.llm_response.partial {
            continue;
        }
        if let Some(content) = &event.llm_response.content {
            for part in &content.parts {
                if let Some(text) = part.text() {
                    print!("{text}");
                }
            }
        }
    }
    println!();
    Ok(())
}
```

---

## Configuration

### Basic Configuration

```rust
use adk_model::openai::OpenAIResponsesConfig;

fn configs() -> [OpenAIResponsesConfig; 3] {
    [
        // API key and model.
        OpenAIResponsesConfig::new("sk-...", "gpt-5.6-luna"),
        // With organization and project.
        OpenAIResponsesConfig::new("sk-...", "gpt-5.6-terra")
            .with_organization("org-...")
            .with_project("proj-..."),
        // Custom base URL, for proxies or compatible APIs.
        OpenAIResponsesConfig::new("sk-...", "gpt-5.6-terra")
            .with_base_url("https://my-proxy.example.com/v1"),
    ]
}
```

`with_service_tier` and `with_prompt_cache_retention` set the `service_tier` and
`prompt_cache_retention` every request sends; a request's `openai` extension that names its
own value wins. `with_open_responses_mode` (for Open Responses servers) is also available.

`OpenAIResponsesClient::with_provider_name` names the provider behind an Open Responses
endpoint: the name replaces `openai-responses` on the telemetry span, in the spend bound and
on errors, and replaces `openai` as the provider responses are priced under. `MuseClient` in
Responses mode uses it to bill at Meta's rates ([Meta Muse](providers.md#responses-mode)).

### Reasoning Models

For reasoning models, configure reasoning effort and summary. [OpenAI GPT-6](openai-gpt6.md)
lists the effort levels each GPT-6 model takes:

```rust
use adk_model::openai::{
    OpenAIReasoningEffort, OpenAIResponsesClient, OpenAIResponsesConfig, ReasoningSummary,
};

fn build() -> Result<OpenAIResponsesClient, adk_core::AdkError> {
    let config = OpenAIResponsesConfig::new("sk-...", "gpt-6.2-sol")
        .with_reasoning_summary(ReasoningSummary::Detailed);
    OpenAIResponsesClient::new_with_reasoning_effort(config, OpenAIReasoningEffort::Max)
}
```

| Reasoning Effort | Description |
|-----------------|-------------|
| `None` | Disable reasoning for the lowest latency |
| `Minimal` | Legacy minimal reasoning on models that support it |
| `Low` | Low reasoning effort |
| `Medium` | Balanced reasoning |
| `High` | High reasoning effort |
| `XHigh` | Extra-high reasoning effort |
| `Max` | Maximum reasoning on supported models |

Availability depends on the model. `OpenAIClient` (Chat Completions) rejects `Max`.

| Reasoning Summary | Description |
|------------------|-------------|
| `Auto` | Model decides whether to include a summary |
| `Concise` | Brief summary of reasoning |
| `Detailed` | Thorough summary of reasoning |

Reasoning summaries appear as `Part::Thinking` in the response stream, letting you show the model's thought process to users.
On the next request the reasoning goes back only as the reasoning item the history keeps
beside the summary, placed ahead of the output it produced; the summary text is never replayed
as an assistant message.

### Retry Configuration

```rust
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use adk_model::retry::RetryConfig;

fn build(config: OpenAIResponsesConfig) -> Result<OpenAIResponsesClient, adk_core::AdkError> {
    Ok(OpenAIResponsesClient::new(config)?.with_retry_config(RetryConfig::default().with_max_retries(5)))
}
```

Retries cover timeouts (408), rate limits (429), server errors (500, 502, 503, 504, 529), and
network failures, waiting at most `RetryConfig::max_delay` (5 seconds by default) or the
`Retry-After` delay up to that bound.
`RetryConfig` is the only retry policy: the client does not add async-openai's own retry
layer, so `RetryConfig::disabled()` sends each request once.

### Request Adapters

`with_request_adapter` edits the JSON body and headers of every generation request before
it is sent, including each retry attempt. The adapter must not perform I/O or change the
response mode:

```rust
use std::sync::Arc;

use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig, RequestAdapter};

fn build(api_key: String) -> Result<OpenAIResponsesClient, adk_core::AdkError> {
    let adapter: RequestAdapter = Arc::new(|body, headers| {
        body["metadata"] = serde_json::json!({"application": "support-bot"});
        headers.insert("x-request-source", "support-bot".parse().expect("valid header"));
        Ok(())
    });
    Ok(OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-5.6-terra"))?
        .with_request_adapter(adapter))
}
```

The client does not follow HTTP redirects on generation requests. A request sent over the
[WebSocket transport](#websocket-transport) runs the adapter once on the same body; the handshake
fixed the connection's headers, so header edits do not apply there.

### Request Shaping by Model

The client shapes each request by the model's row in the capability table
(`adk_model::catalog::capabilities`), so one agent configuration works across the GPT-6 line:

| Row field | Request |
|-----------|---------|
| `rejects` lists `Temperature` or `TopP` (`gpt-6.3-astra`, `gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6-astra`) | `temperature` and `top_p` are left out, logged at debug level |
| `cached_instructions` is `Unsupported` (`gpt-6.3-astra`, `gpt-6.2-astra`, `gpt-6.2-sol`) | System text goes first in `input` as a `developer` message, inside the cached prefix, instead of in `instructions`, which these models append after the input and bill uncached. A request chained with `previous_response_id` or `conversation_id` keeps `instructions` |
| `message_phases` is `Supported` (GPT-6 and GPT-5.6) | Assistant text replayed from history carries `"phase": "final_answer"`; commentary already replays as its own item with `"phase": "commentary"` |

A model without a row is sent the request unchanged.

### Response Header Observers

`with_response_observer` receives the raw response headers of every generation request,
for example to read rate-limit or request-id headers:

```rust
use std::sync::Arc;

use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig, ResponseObserver};

fn build(api_key: String) -> Result<OpenAIResponsesClient, adk_core::AdkError> {
    let observer: ResponseObserver = Arc::new(|headers| {
        if let Some(remaining) = headers.get("x-ratelimit-remaining-requests") {
            tracing::debug!(remaining = ?remaining, "responses rate limit");
        }
    });
    Ok(OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-5.6-terra"))?
        .with_response_observer(observer))
}
```

| Behaviour | Detail |
|-----------|--------|
| **Frequency** | Once per HTTP attempt — a request retried `N` times calls it `N + 1` times |
| **Timing** | Before status handling or body consumption, so failed attempts are observed too |
| **Scope** | `POST /responses` generation requests only; not background polling, cancellation, or compaction |
| **Contract** | Must not panic or block; headers may include cookies, so do not log the whole map |

---

## Available Models

| Model | Catalog role |
|-------|--------------|
| `gpt-6.2-sol` | Default, balanced |
| `gpt-6.3-astra` | Flagship |
| `gpt-6.2-astra` | Flagship |
| `gpt-6.1-sol` | Balanced |
| `gpt-6-astra` | Flagship |
| `gpt-6.1-terra` | Balanced |
| `gpt-6-luna` | Economy |
| `gpt-5.6-terra` | Balanced |
| `gpt-5.6-sol` | Flagship |
| `gpt-5.6-luna` | Economy |

The client sends any other model ID as given, such as `gpt-4.1-mini` in
`examples/openai_responses`. [OpenAI GPT-6](openai-gpt6.md) compares the GPT-6 models and
lists what changes when moving from GPT-5.6.

---

## Features

### Tool Calling

Function tools work the same way as with `OpenAIClient` — define tools on the agent and the
runner handles the tool call loop. Give each tool a parameter schema
(`with_parameters_schema`), or the model has no parameters to fill:

```rust
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use adk_rust::prelude::*;
use adk_tool::FunctionTool;
use schemars::JsonSchema;
use serde::Serialize;
use std::sync::Arc;

#[derive(Serialize, JsonSchema)]
struct WeatherArgs {
    /// City name, such as "Paris".
    city: String,
}

async fn get_weather(
    _ctx: Arc<dyn ToolContext>,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    let city = args["city"].as_str().unwrap_or("unknown");
    Ok(serde_json::json!({
        "city": city,
        "temperature_f": 72,
        "conditions": "Sunny"
    }))
}

fn build(api_key: &str) -> anyhow::Result<LlmAgent> {
    let weather_tool = FunctionTool::new("get_weather", "Get current weather for a city.", get_weather)
        .with_parameters_schema::<WeatherArgs>();
    let model = OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-5.6-terra"))?;

    Ok(LlmAgentBuilder::new("weather_agent")
        .instruction("Use the get_weather tool to answer weather questions.")
        .model(Arc::new(model))
        .tool(Arc::new(weather_tool))
        .build()?)
}
```

Converted function declarations are sent with `strict: false`, so optional parameters stay
optional. An agent's `output_schema` is sent as a strict `text.format` `json_schema`.

### Multi-Turn Conversations

The Runner automatically manages conversation history through sessions. Each turn's context is preserved:

```rust
use adk_rust::futures::StreamExt;
use adk_rust::prelude::*;
use adk_rust::{SessionId, UserId};

async fn two_turns(runner: &Runner, uid: UserId, sid: SessionId) -> anyhow::Result<()> {
    for text in ["My name is Alice.", "What is my name?"] {
        let message = Content::new("user").with_text(text);
        let mut stream = runner.run(uid.clone(), sid.clone(), message).await?;
        while let Some(event) = stream.next().await {
            event?;
        }
    }
    Ok(())
}
```

### Per-Request Reasoning Override

Override reasoning settings per-request using LlmRequest extensions:

```rust
use adk_rust::GenerateContentConfig;
use adk_rust::prelude::*;
use std::sync::Arc;

fn build(model: Arc<dyn Llm>) -> anyhow::Result<LlmAgent> {
    let mut config = GenerateContentConfig::default();
    config.extensions.insert(
        "openai".to_string(),
        serde_json::json!({ "reasoning": { "effort": "high", "summary": "detailed" } }),
    );
    Ok(LlmAgentBuilder::new("flexible_reasoner")
        .model(model)
        .generate_content_config(config)
        .build()?)
}
```

The `openai` extension also takes `previous_response_id`, `store`, `include`,
`max_tool_calls`, `background`, `conversation_id`, `prompt_id`, `prompt_cache_retention`,
`parallel_tool_calls`, `built_in_tools`, `webhook_url` (sent as `metadata.webhook_url`, a tag
the response echoes), and the [server-side compaction](#compaction) keys `auto_compaction` and
`compact_threshold`. Its `tool_choice`, `service_tier`, `prompt_cache_key`,
`prompt_cache_options` and `safety_identifier` win over their
[request options](#request-options) and pass the same checks.

### Request Options

The provider-neutral `adk_core::RequestOptions`, stored in the request's `adk` extension, map
to Responses fields. The model's capability row (`adk_model::catalog::capabilities`) decides
what is refused before sending. A key of the `openai` extension wins over its neutral
counterpart and is checked as the value sent: a `tool_choice` of `none`, `required` or a named
tool against the row, a `service_tier` string against the tiers below, `prompt_cache_key` and
`safety_identifier` against their lengths. `prompt_cache_options` must be an object, and its
keys win one by one over those the neutral `cache` sets.

| `RequestOptions` | Sent as | Checks |
|------------------|---------|--------|
| `effort` | `reasoning.effort`, `max` included; wins over `GenerateContentConfig::effort` | A level the row does not list is clamped, or under `EffortPolicy::Refuse` fails with `model.openai.effort_unsupported`; a model that takes no effort ignores it |
| `tool_choice` | `auto`, `none`, `required`; `Only(names)` as `{"type": "allowed_tools", "mode": "auto", "tools": [...]}`, each declared function or custom tool referenced by type and name, an MCP tool by `server_label`; `Only([])` as `none` | A name the request does not declare fails with `model.openai_responses.unknown_tool_choice`; a hosted tool in `Only`, a choice the row rejects, and `Only` on a request that needs a tool ADK adds (`clock` for persistent reasoning, `video_read` for a video reference) fail with `model.openai_responses.tool_choice_unsupported` |
| `service_tier` | `auto`, `default` (`Standard`), `priority`, `ultrafast`, `flex`, `scale`; wins over the client's tier | A tier the row does not list, `Batch`, and an extension string outside these (or `fast`) fail with `model.openai_responses.service_tier_unsupported` |
| `cache.key` | `prompt_cache_key` | More than 64 characters fails with `model.openai_responses.invalid_prompt_cache_key` |
| `cache.ttl` | `prompt_cache_options: {"mode": "implicit", "ttl": "30m"}` (`Short`) or `"12h"` (`Long`) | — |
| `cache.diagnostics` | `prompt_cache_options.comparison_response_id`: the request's `previous_response_id`; the response's `prompt_cache_diagnostics` (`cache_hit`, `cache_miss` with its reason, ...) is in `provider_metadata["openai"]` and the receipt's `cache_diagnostics` | Without a `previous_response_id`, nothing is asked |
| `cache.breakpoints` | `prompt_cache_breakpoint: {"mode": "explicit", "ttl"?}` on the last input block of each indexed content: a user message, a tool result, or system text sent as a leading `developer` message | An index past the request's contents fails with `model.openai_responses.invalid_cache_breakpoint`; an assistant turn, and system text sent as `instructions`, take none |
| `end_user` | `safety_identifier` | More than 128 characters fails with `model.openai_responses.invalid_safety_identifier`; `EndUser::hashed` derives a short, stable one |
| `model` | Not sent; logged at debug level | — |

```rust
use adk_core::{
    CachePolicy, CacheTtl, Content, EffortLevel, EndUser, LlmRequest, RequestOptions,
    ServiceTier, ToolChoice,
};

fn request(history: Vec<Content>) -> LlmRequest {
    let mut request = LlmRequest::new("gpt-6.3-astra", history);
    RequestOptions::new()
        .with_effort(EffortLevel::Max)
        .with_tool_choice(ToolChoice::Only(vec!["lookup".to_string()]))
        .with_service_tier(ServiceTier::Priority)
        .with_cache(
            CachePolicy::new().with_key("tenant-7").with_ttl(CacheTtl::Long).with_breakpoint(0),
        )
        .with_end_user(EndUser::hashed(b"salt", "ana@example.com"))
        .apply_to_request(&mut request);
    request
}
```

### Built-In Tools

The Responses API supports OpenAI-hosted tools. Prefer the typed wrappers from `adk-tool`:

```rust
use adk_rust::prelude::*;
use adk_tool::OpenAIWebSearchTool;
use std::sync::Arc;

fn build(model: Arc<dyn Llm>) -> anyhow::Result<LlmAgent> {
    Ok(LlmAgentBuilder::new("researcher")
        .model(model)
        .tool(Arc::new(OpenAIWebSearchTool::new()))
        .build()?)
}
```

The wrappers are `OpenAIWebSearchTool` (`.preview()` selects `web_search_preview`),
`OpenAIFileSearchTool`, `OpenAICodeInterpreterTool`, `OpenAIImageGenerationTool`,
`OpenAIComputerUseTool`, `OpenAIMcpTool`, `OpenAILocalShellTool`, `OpenAIShellTool`, and
`OpenAIApplyPatchTool`. A run with a `ToolPolicy` or a tool-call budget evaluates them before
each request and leaves out the ones it denies; see
[Tool Authorization](../security/tool-authorization.md).

A tool declaration's `x-adk-openai-tool` object is sent as declared, on HTTP and WebSocket
alike. A type the SDK does not model, such as a newer hosted tool, and a known type carrying
fields the SDK does not hold, reach the API with every field; neither becomes a function tool.

### Media Inputs

`Part::InlineData` and `Part::FileData` in a message map to Responses input content, or the
request fails before it is sent:

| Part | Sent as |
|------|---------|
| Image, inline | `input_image` with a data URL |
| Image, `FileData` | `input_image` with `file_id` for a Files API ID (`file-...`), otherwise `image_url` |
| Document of a `file_input::SUPPORTED_FILE_MIME_TYPES` type, inline | `input_file` with a data URL and a file name: the last segment of the part's URI, or `document.<extension>` |
| Document, `FileData` | `input_file` with `file_id` (`file-...`), `file_data` (`data:` URL) or `file_url` (HTTP(S)) |
| Audio, inline or a `data:` URL | `input_audio` with `audio_url` and its `format` (GPT-6.3 Astra) |
| Audio, `FileData` with a Files API ID (`file-...`) | `input_audio` with `file_id` and its `format` |
| Video, `FileData` with a Files API ID (`file-...`) | `input_video_reference` with `execution: "server"` and the `file_id`; the request gains the hosted `{"type": "video_read", "execution": "server"}` tool unless it declares one (GPT-6.3 Astra) |
| Video, inline or by URL | Refused: `model.openai_responses.video_upload_required`, `InvalidInput`; upload it with purpose `user_data` |
| Any other type | Refused: `model.openai_responses.unsupported_file_type`, `InvalidInput` |
| `FileData` with another URI, such as `gs://`, `s3://` or a path | Refused: `model.openai_responses.unsupported_file_uri`, `InvalidInput` |

Images a tool returns go to the model in a user message after the tool results. Documents a
tool returns go in its `function_call_output` as `input_file` blocks, after the result's text,
under the same rules as the table above. A tool's video is refused with
`model.openai_responses.unsupported_media`: tool output takes no video.

The hosted `video_read` tool reads the referenced video during the response; its
`video_metadata_call`, `video_read_call` and output items become
[opaque items](#output-items-and-replay) and replay in order. Video in a model turn is refused
with `model.openai_responses.unsupported_media`.

Audio goes in user messages and tool results only: a tool's audio is sent in its
`function_call_output`, after the result's text. The format comes from the MIME type —
`audio/wav`, `audio/mpeg`, `audio/mp4`, `audio/webm`, `audio/ogg`, or PCM (mono 16-bit) with
its rate, as `audio/pcm;rate=16000`. A request is refused before sending when:

| Condition | Code |
|-----------|------|
| Another audio type, or PCM without a rate from 8,000 to 48,000 Hz | `model.openai_responses.unsupported_audio_format` |
| An HTTP(S) or other audio URI, which the API does not fetch | `model.openai_responses.unsupported_file_uri` |
| Audio in a model turn | `model.openai_responses.unsupported_media` |
| A data URL over 50 MiB, or more than 64 MiB of audio in the request — inline bytes and decoded `data:` URLs, history and tool results included | `model.openai_responses.audio_too_large` |
| Audio on a model whose capability row has `audio_input: Unsupported` (every GPT-6 model but 6.3 Astra) | `model.openai_responses.audio_input_unsupported` |
| Video on a model whose capability row has `video_input: Unsupported` | `model.openai_responses.video_input_unsupported` |

Audio is billed as input tokens, 1,200 a minute on GPT-6.3 Astra, inside `input_tokens`. For
inline PCM and WAV, whose length the bytes state, the response's
`UsageMetadata::audio_input_token_count` holds those tokens, so a `Receipt` counts them as
`input_audio`; the cost is unchanged.

```rust
use adk_core::{Content, LlmRequest, Part};

fn transcribe(pcm_16khz: Vec<u8>) -> LlmRequest {
    LlmRequest::new(
        "gpt-6.3-astra",
        vec![Content {
            role: "user".to_string(),
            parts: vec![
                Part::inline_data("audio/pcm;rate=16000", pcm_16khz),
                Part::Text { text: "Transcribe the call.".to_string() },
            ],
        }],
    )
}
```

### Output Items and Replay

Each output item is read on its own. A message, function call, custom tool call or reasoning
item that does not match its schema fails the turn with `model.openai_responses.parse`. A hosted
or client tool call the client maps (web and file search, computer, image generation, code
interpreter, local shell, shell, apply patch and MCP items) becomes a `Part::ServerToolCall` or
`Part::ServerToolResponse`; one that does not read, such as an MCP call carrying a typed error
object, is kept opaque instead.

Every other item — a type this release does not know, and `compaction`, `tool_search_call`,
`tool_search_output` and the `*_output` items — becomes an `adk_core::OpaqueItem` part: the
provider `openai` (or the client's `with_provider_name`), the item's `type`, and the item as
received. Sent back in a model turn, an opaque item reaches the API unchanged and in its place;
an opaque `message` goes back only in the assistant's role. `history::retain_replayable` keeps
opaque items away from every other provider; see [History items](../core/core.md#history-items).

```rust
use adk_core::{LlmResponse, OpaqueItem};

fn opaque_types(response: &LlmResponse) -> Vec<String> {
    response
        .content
        .iter()
        .flat_map(|content| &content.parts)
        .filter_map(OpaqueItem::from_part)
        .map(|item| item.item_type)
        .collect()
}
```

Every final response names the model that served it (`LlmResponse::model`, a dated snapshot
such as `gpt-6.3-astra-2026-12-11`) and records it, the tier served (`service_tier`) and the
response ID as the request ID in an `adk_core::ProviderEcho`, with the
`prompt_cache_diagnostics` the request asked for. A metered call's `Receipt` carries them as
`served_model`, `tier_served`, `request_id` and `cache_diagnostics`, and its cost is priced at
the served tier's rates: a `priority` response costs the Priority rate card.

### Client-Executed Calls

Some output items ask the application to act: run a shell command, apply a patch, act on a
computer, call a custom tool, search its own tools, or approve a call to a remote MCP server.
Each becomes a `Part::FunctionCall` to the declared tool that runs it, placed after the item, so
`LlmAgent` runs it on the governed tool path — policy, guardrails, confirmation and the action
ledger — like any function call. The answer goes back as the matching item, and the item
replays in place of the function call.

| Item | Declared tool (`x-adk-openai-tool`) | Call arguments | Answer |
|------|-------------------------------------|----------------|--------|
| `shell_call` | `{"type": "shell"}` | the item's `action` | `shell_call_output` |
| `apply_patch_call` | `{"type": "apply_patch"}` | the item's `operation` | `apply_patch_call_output` |
| `computer_call` | `{"type": "computer"}` or `computer_use_preview` | `actions`, and `pending_safety_checks` when there are any | `computer_call_output` |
| `custom_tool_call` | `{"type": "custom", "name": name}` | `{"input": input}` | `custom_tool_call_output` |
| `tool_search_call` with `execution: "client"` | `{"type": "tool_search", "execution": "client"}` | the item's `arguments` | `tool_search_output` |
| `mcp_approval_request` | `OpenAIMcpTool` with the request's `server_label` | `server_label`, `name`, `arguments` | `mcp_approval_response` |

A call is left as the item alone when the same response carries its answer (a hosted shell),
when it is not `completed`, or when no declared tool runs it. A call names the tool by its
`Tool::name`, so a tool that runs calls declares itself with `is_builtin()` false; the `adk-tool`
wrappers (`OpenAIShellTool`, `OpenAIApplyPatchTool`, ...) are built-in declarations and run
nothing.

When the request also declares the members of the computer tool — tools whose declaration
carries `x-adk-openai-computer-member`, as `adk_computer_use::OpenAIComputerTool` (feature
`openai-computer`) offers them — a `computer_call` `C` becomes several calls, so each action
takes the governed path on its own. The members are not sent to the API; the computer tool's
declaration stands for them. See
[OpenAI's computer tool](../computer-use/toolsets.md#openais-computer-tool).

| Call ID | Tool | Arguments |
|---------|------|-----------|
| `C` | the declared computer tool | `actions`, and `pending_safety_checks` when there are any |
| `C/0`, `C/1`, ... | the member whose `actions` name the action: `type/button`, else `type`, else `*` | the action |
| `C/screen` | the member marked `{"screen": true}` | `{}` |

Their answers fold into the one `computer_call_output` the call takes, sent at the last of
them; the others are left out of the request.

| Answer | Read from the tool's result |
|--------|-----------------------------|
| `shell_call_output` | an `output` array as given; else `stdout`, `stderr`, `exit_code` and `timed_out`; else the result as `stdout` (as `stderr` with exit code 1 for a refused, unmade or failed call). `max_output_length` is echoed from the call |
| `apply_patch_call_output` | `status` (`completed` or `failed`, else from the call's outcome; `failed` for a refused or unmade call) and `output` (else the result text) |
| `computer_call_output` | an `output` screenshot object as given; else the first image in `inline_data` (as a data URL) or `file_data` (a `file-` ID or URL) — of the latest answer of the call and its actions that carries one, else of the previous computer call's answer. `acknowledged_safety_checks` is sent only when the answer to the call itself carries it and ran — not refused, not run, failed, unmade or held — limited to the IDs in the call's `pending_safety_checks` |
| `custom_tool_call_output` | the result text |
| `tool_search_output` | `tools` |
| `mcp_approval_response` | `approve: true` when the call was authorized; `approve: false` with the refusal as `reason` otherwise, and when the request's `arguments` are not valid JSON |

A `caller` on the call item is echoed on its answer. A call held for a decision — a computer
call when the call or any of its actions is held — is left unanswered until a later run
decides it. A computer call whose answers carry no screenshot, with no earlier computer call
answered with one, is refused before sending with
`model.openai_responses.computer_screenshot_required`.

```rust
use adk_core::{Result, Tool, ToolContext};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

/// Runs the model's `apply_patch_call` items in the application.
struct ApplyPatch;

#[async_trait]
impl Tool for ApplyPatch {
    fn name(&self) -> &str {
        "apply_patch"
    }
    fn description(&self) -> &str {
        "Applies the model's file patches"
    }
    fn declaration(&self) -> Value {
        json!({
            "name": self.name(),
            "description": self.description(),
            "x-adk-openai-tool": { "type": "apply_patch" },
        })
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, operation: Value) -> Result<Value> {
        // `operation` is `{"type": "update_file", "path": ..., "diff": ...}`.
        let path = operation["path"].as_str().unwrap_or_default();
        Ok(json!({ "status": "completed", "output": format!("patched {path}") }))
    }
}
```

An `mcp_approval_request` is a call to the `OpenAIMcpTool` with the request's server label. The
agent authorizes it like any call and, once authorized, answers it without running the
built-in tool, so the provider makes the approved MCP call. A request is approved only by a
run policy that allows it or by a confirmation decision (a call-ID decision, a stored approval,
the confirmation handler or a person). With no policy the agent requires confirmation for every
request, so it waits for a person; a policy that denies it answers `approve: false`.
See [Tool Authorization](../security/tool-authorization.md#provider-client-calls).

### Configuration Changes

An `adk_core::ConfigChange` in a model turn of the history — recorded with
`ConfigChange::to_part` where the agent changed its tools, effort or output format — is sent
in its place as a `configuration_update` item, so the cached prefix before it stays valid:

| `ConfigChange` | `configuration_update` |
|----------------|------------------------|
| `effort` | `reasoning.effort`, clamped to the model's capability row |
| `output_format` | `text.format`, a strict `json_schema` |
| `tools: Replace(declarations)` | `tools.replace`, each declaration as a `definition` |
| `tools: Incremental { add, remove }` | `tools.add` definitions; `tools.remove` references, each tool the request still declares by its type (an MCP tool by `server_label`) and any other as a function |

A model whose row takes no updates (GPT-5.6), and a request with `truncation: "auto"` (the
computer-use preview tool), leave every change out, logged at debug level. A change in a user
turn is never sent. An added declaration with no `name` and no `x-adk-openai-tool` fails with
`model.openai_responses.invalid_config_change`.

```rust
use adk_core::{ConfigChange, Content, EffortLevel, ToolSetChange};
use serde_json::json;

fn raise_effort_and_add_refunds(history: &mut Vec<Content>) {
    let change = ConfigChange::new().with_effort(EffortLevel::High).with_tools(
        ToolSetChange::Incremental {
            add: vec![json!({"name": "refund", "description": "Refund an order."})],
            remove: vec![],
        },
    );
    history.push(Content { role: "model".to_string(), parts: vec![change.to_part()] });
}
```

### Async Tools

On a model whose capability row offers async tools (GPT-6 Astra and later), a long-running
tool — `Tool::is_long_running()` true — can run asynchronously: the model goes on while the
tool runs, and the result arrives in a later request on the call's original `call_id`.

| Step | Sent |
|------|------|
| Declaration | The function tool with `async: true`; a hosted tool is never async |
| The call in the history | A `function_call` with `async: true` |
| The tool answers `PendingToolResult::running_answer(handle)` | Nothing, while the call runs |
| The tool answers anything else | A `function_call_output` with that answer: it is final |
| The result, from `Runner::deliver_tool_result` | A `function_call_output` on the original `call_id`, in that request and every later one |

The Responses API has no place for an immediate answer: an output on the call's ID is its
result. The model therefore never reads the pending answer or its handle. A tool the model
should check on or wait for takes a handle in its arguments — OpenAI's pattern is a
conversation-unique `task_handle` parameter the model chooses — and a synchronous status or
wait tool takes the same handle.

`LlmAgent` records a pending answer — `{"status": "pending", "handle": ...}`, as
`PendingToolResult::running_answer` builds it — as an `adk_core::PendingToolResult`, and the
turn goes on. Any other answer of a long-running tool is its final result, as in 3.0, so a tool
that finishes at once (an MCP task tool, a sandbox) answers with its result. A run leaves at most
`LlmAgentBuilder::max_pending_tool_calls` calls pending (4 by default); a further long-running
call is answered `not_run`.

When the work finishes, `Runner::deliver_tool_result` sends the result under the call's ID as
the session's next message and runs the agent that made the call on it:

| Delivery | Behaviour |
|----------|-----------|
| The call's latest answer is not pending | Fails with `agent.deliver_tool_result.not_pending` |
| A turn runs on the session — the run that made the call, another delivery, any other run | Fails with `agent.deliver_tool_result.session_busy`; of two concurrent deliveries exactly one goes on |
| The agent that made the call is not in the runner's tree | Fails with `agent.deliver_tool_result.no_agent` |
| The agent does not implement `Agent::screen_late_tool_result`, such as a custom wrapper that does not delegate it | Fails with `agent.deliver_tool_result.not_screened`; the call stays pending |
| The issuing agent's tool guardrails withhold or revise the result | The screened result is saved and sent, as for a result received in a run |

A model without async tools receives the long-running tool as an ordinary function tool, the
pending answer as its output while the call runs, and the delivered result in its place
afterwards.

```rust
use adk_core::{SessionId, UserId};
use adk_runner::Runner;
use futures::StreamExt;
use serde_json::json;

async fn render_finished(runner: &Runner, call_id: &str, url: &str) -> adk_core::Result<()> {
    let mut events = runner
        .deliver_tool_result(
            UserId::try_from("alice")?,
            SessionId::try_from("session-1")?,
            call_id,
            json!({ "url": url }),
        )
        .await?;
    while let Some(event) = events.next().await {
        event?;
    }
    Ok(())
}
```

> **Note:** a delivery refused with `session_busy` can be sent again once the turn ends; the
> result is not saved until a delivery goes on.

### Persistent Reasoning

On GPT-6.3 Astra (beta), `persistent_reasoning: true` in the `openai` extension lets the model
manage its own time for up to 24 hours a turn instead of running at a fixed effort:

| Request | Sent as |
|---------|---------|
| `persistent_reasoning: true` | `reasoning.experimental.persistent.deadline: "24h"` with no `reasoning.effort`, and the hosted `{"type": "clock"}` tool unless the request declares it |
| `renew_reasoning_deadline: true` | The same, plus a trailing `configuration_update` carrying the persistent setting, after the request's tool results: the only way to renew the deadline |

A model whose capability row lists no persistent reasoning, a stored conversation
(`conversation_id`), and `truncation: "auto"` fail with
`model.openai_responses.persistent_reasoning_unsupported` before sending. Send the setting on
every request of the conversation.

The response's `reasoning_deadline`, `current_time_reminder`, `clock_call` and
`clock_call_output` items become [opaque items](#output-items-and-replay). Beside them, each
reasoning item also becomes an opaque item after its thinking text, so a history replayed
without storage sends every item in its original order; a streamed turn then ends with the
complete content (`provider_metadata.content_complete`). The latest deadline, an RFC 3339 time,
is in `provider_metadata["openai"]["reasoning_deadline"]`. A turn the deadline cuts off
finishes with `FinishReason::DeadlineExceeded`.

```rust
use adk_core::{GenerateContentConfig, LlmRequest, LlmResponse};
use serde_json::json;

fn persistent(request: &mut LlmRequest, renew: bool) {
    let config = request.config.get_or_insert_with(GenerateContentConfig::default);
    config.extensions.insert(
        "openai".to_string(),
        json!({"persistent_reasoning": true, "renew_reasoning_deadline": renew}),
    );
}

fn deadline(response: &LlmResponse) -> Option<&str> {
    response.provider_metadata.as_ref()?["openai"]["reasoning_deadline"].as_str()
}
```

### Previous Response ID

For server-side conversation state (bypassing local session history), pass `previous_response_id`:

```rust
use adk_rust::GenerateContentConfig;
use adk_rust::prelude::*;
use std::sync::Arc;

fn build(model: Arc<dyn Llm>) -> anyhow::Result<LlmAgent> {
    let mut config = GenerateContentConfig::default();
    config
        .extensions
        .insert("openai".to_string(), serde_json::json!({ "previous_response_id": "resp_abc123" }));
    Ok(LlmAgentBuilder::new("stateful").model(model).generate_content_config(config).build()?)
}
```

---

## Streaming Behavior

| Output | How it arrives |
|--------|----------------|
| Text | `Part::Text` deltas with `partial: true`; text that arrives only in a done event or the terminal response is added once |
| Reasoning summaries and raw reasoning (`response.reasoning_text.*`) | `Part::Thinking` deltas |
| Refusals | The response text, streamed or not |
| Function calls | In the final response, from the terminal event or, when the terminal response leaves them out, from the `response.output_item.done` events |
| Opaque items | In the final response, the same way as function calls |
| Final response | `turn_complete: true`, usage, and finish reason |
| Unknown event types | Skipped; a known event with missing fields fails the turn |

When the stream needed correcting, carried hosted tools, or held commentary (phase-tagged
progress messages, sent as `Part::ServerToolCall` messages with `"phase": "commentary"`), the
final response sets `provider_metadata.content_complete` to `true`: it carries the complete
output, so replace the earlier deltas with it. Requests with hosted tools stream like any other.

---

## Provider Metadata

Every response includes provider metadata with the `response_id`:

```rust
use adk_core::LlmResponse;

fn response_id(response: &LlmResponse) -> Option<&str> {
    response.provider_metadata.as_ref()?["openai"]["response_id"].as_str()
}
```

The `openai` object also carries `status`, `service_tier` when the response names one,
`reasoning_deadline` under [persistent reasoning](#persistent-reasoning),
`prompt_cache_diagnostics` when the request asked for [cache diagnostics](#request-options),
`encrypted_content` from reasoning items, `built_in_tool_outputs`, and `logprobs` when the
request set `top_logprobs`.

---

## Error Handling

Errors are mapped to structured `AdkError` with appropriate categories:

| HTTP Status | Error Category | Retryable |
|-------------|---------------|-----------|
| 401 | `Unauthorized` | No |
| 403 | `Forbidden` | No |
| 404 | `NotFound` | No |
| 408 | `Timeout` | Yes |
| 429 | `RateLimited` | Yes |
| 402, or a `code` or `type` of `insufficient_quota`, `credit_balance_exhausted`, `billing_hard_limit_reached` or a spend limit, at any status | `ResourceExhausted` (`model.openai_responses.quota_exhausted`) | No |
| 500, 502, 503, 504, 529 | `Unavailable` | Yes |
| Other 4xx | `InvalidInput` | No |
| Other | `Internal` | No |

OpenAI answers HTTP 429 both for a rate limit and for an account with no credit; only the body
tells them apart. A `response.failed` event or WebSocket `error` event with one of those codes is
`ResourceExhausted` too.

HTTP errors carry the upstream status in `details.upstream_status_code` and an
identifier-like `x-request-id` in `details.request_id`. A `Retry-After` header, in
seconds or as an HTTP-date, sets the retry delay, capped at `RetryConfig::max_delay`.
An error body that is not a JSON error object is quoted, up to 512 bytes, in the message.
`details.metadata["provider_error_code"]` holds the error object's identifier-like `code`, then
its `type`, then its `status`. A request whose response headers or body stall past the idle
timeout fails with `ErrorCategory::Timeout` (`model.openai_responses.request`), and a stalled
stream with `model.openai_responses.stream`, also `Timeout`.

A body or stream event that does not decode fails with `model.openai_responses.parse` and the
message `OpenAI Responses API parse error`; `details.metadata["openai_responses_parse"]`
describes the failure by layer (`stream_setup`, `stream_event`, `response_body`), serde
category, line, and column, without quoting the response.

The generation config fields the API has no place for (`stop_sequences`, `seed`,
`frequency_penalty`, `presence_penalty`) fail with `model.unsupported_config` before the
request is sent; see [Generation Config Fields](./providers.md#generation-config-fields).

### Policy stops

A request OpenAI stops under a safety policy — `misalignment_policy_violation` (HTTP 403,
possibly mid-stream) or `cyber_policy` — fails with `AdkError::policy_stop`: code
`model.policy_stop`, `Forbidden`, never retried, the policy's code in
`details.metadata["policy"]` and `details.metadata["provider_error_code"]`. The same error
comes from an HTTP error, a `response.failed` event or `failed` body, and an `error` event on
SSE or WebSocket. The provider's message and `misalignment` details are not kept. OpenAI
may not resume a conversation stopped this way.

### Refusals

A completed response whose message carries a `refusal` content part returns the refusal as
the response's text and finishes with `FinishReason::Refusal`, streamed or not. `LlmAgent`
emits that event and then ends the run with `model.refusal`; see
[finish reasons](../events/events.md).

### Failed and unfinished responses

A response that does not complete successfully ends the turn with an error, in streaming
and non-streaming mode alike:

| Outcome | Error code | Category |
|---------|------------|----------|
| `failed` status, `response.failed`, or an `error` event | `model.openai_responses.response_failed` | From the provider code, below |
| `cancelled` status or `response.cancelled` | `model.openai_responses.cancelled` | `Cancelled` |
| `incomplete` for a reason not in the table below | `model.openai_responses.incomplete` | `Internal` |
| Stream ends without a terminal event | `model.openai_responses.unfinished_stream` | `Unavailable` (retryable) |
| Terminal response that lacks a tool call the stream announced | `model.openai_responses.unfinished_stream` | `Internal` |
| Unfinished, duplicate, or unnamed tool call | `model.openai_responses.invalid_terminal` or `invalid_identity` | `Internal` |

An `incomplete` response for these reasons ends the turn with a finish reason instead. Tool
calls the model finished before the stop stand; an unfinished one is still
`invalid_terminal`.

| `incomplete_details.reason` | `FinishReason` |
|-----------------------------|----------------|
| `max_output_tokens` | `MaxTokens` |
| `content_filter` | `Safety` |
| `steered` | `Steered` |
| `reasoning_deadline_exceeded` | `DeadlineExceeded` |
| `max_messages` | `Other` |

A failure whose code is one of OpenAI's documented `response.error.code` values keeps it
in `details.metadata["provider_error_code"]` and in the message, and sets the category:

| Provider code | Category | Retryable |
|---------------|----------|-----------|
| `rate_limit_exceeded` | `RateLimited` | Yes |
| `server_error` | `Unavailable` | Yes |
| `vector_store_timeout` | `Timeout` | Yes |
| `invalid_prompt`, `invalid_image*`, `image_*`, and the other image input codes | `InvalidInput` | No |

Any other code, and every provider message, is dropped: a compatible provider's error
text can echo request content.

```rust
use adk_core::AdkError;

fn describe(error: &AdkError) -> &'static str {
    if error.is_retryable() {
        "transient: send again"
    } else if error.is_unauthorized() {
        "check the API key"
    } else {
        "fix the request"
    }
}
```

---

## WebSocket Transport

With the `openai-ws` feature, `WsTransport` sends Responses requests over a pool of persistent
WebSocket connections ([WebSocket mode](https://developers.openai.com/api/docs/guides/websocket-mode))
instead of one HTTP request each. It is used directly, or behind `OpenAIResponsesClient` (below),
and yields the same `LlmResponse` chunks as the HTTP stream: partial deltas, then one final
chunk with the rest of the response.

```toml
[dependencies]
adk-model = { version = "3.1.0", features = ["openai-ws"] }
anyhow = "1"
async-openai = { version = "0.41", default-features = false, features = ["rustls", "responses"] }
futures = "0.3"
tokio = { version = "1", features = ["full"] }
```

```rust
use adk_model::openai::{OpenAIResponsesConfig, WsTransport};
use async_openai::types::responses::{CreateResponseArgs, InputParam};
use futures::StreamExt;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = OpenAIResponsesConfig::new(std::env::var("OPENAI_API_KEY")?, "gpt-5.6-terra");
    let transport = WsTransport::connect(&config).await?;
    let request = CreateResponseArgs::default()
        .model("gpt-5.6-terra")
        .input(InputParam::Text("What is the capital of France?".into()))
        .build()?;
    let mut stream = transport.send_request(request).await?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        // A final chunk marked `content_complete` holds the whole answer, which replaces the
        // deltas already printed.
        if chunk.provider_metadata.as_ref().is_some_and(|meta| meta["content_complete"] == true) {
            continue;
        }
        for part in chunk.content.iter().flat_map(|content| &content.parts) {
            if let Some(text) = part.text() {
                print!("{text}");
            }
        }
    }
    Ok(())
}
```

| Situation | Behaviour |
|-----------|-----------|
| Request frame | Sent as a `response.create` event; `stream` and `background` are HTTP fields and are not sent |
| Requests on one transport | Each response holds its own connection; up to `with_max_connections` (default 4) run at once, and a request beyond that waits up to `with_acquire_timeout` (default 30 s), then fails with `model.openai_responses.ws_pool_timeout`, `Unavailable`, having sent nothing |
| Request with `previous_response_id` | Takes the idle connection that carried that response, which an unstored (`store = false`) response needs |
| Terminal event | The connection returns to the pool before the final chunk is yielded |
| Stream dropped before its terminal event | The connection is discarded, so no frame of the abandoned response reaches another request |
| Connection the server closed while idle | Replaced before anything is written |
| A failure after the request frame was written | `model.openai_responses.ws_send`, `Unavailable`, not retryable: the server may be generating it, so it is never resent |
| No event within `with_read_timeout` (default 600 s) | `model.openai_responses.ws_timeout`, `Timeout`, not retryable; the connection is discarded |
| Close or end of the connection before a terminal event | `model.openai_responses.unfinished_stream`, `Unavailable` |
| `response.incomplete` for a reason in [Failed and unfinished responses](#failed-and-unfinished-responses) | A final chunk with that finish reason |
| Other `incomplete`, `response.cancelled`, or `response.failed` | The errors in [Failed and unfinished responses](#failed-and-unfinished-responses) |
| An event, including a completed response, that does not match the Responses schema | `model.openai_responses.parse` |
| `error` event | `model.openai_responses.ws_error`, categorized by the event's documented code or its `status`; a policy stop is `model.policy_stop` ([Policy stops](#policy-stops)) |
| Event type this version does not know, carrying a terminal `response.status` | Ends the response by that status |
| Handshake | Sends the API key, and the organization and project when set; retried under `RetryConfig` for network errors, 408, 429, and 5xx, each attempt bounded by `with_connect_timeout` (default 30 s); any other 4xx (for example 401) and an invalid URL fail at once with the status's category |

`WsTransport::new` opens no connection until the first request; `WsTransport::connect` opens
one now and retries handshakes under `RetryConfig::default()`;
`WsTransport::connect_with_retry_config` takes the policy, which also governs later
connections. A response continued with `previous_response_id` on another connection needs
`store = true`: the connection-local cache of an unstored response is lost with its
connection.

### WebSocket mode in `OpenAIResponsesClient`

`OpenAIResponsesClient::with_websocket` streams generations over a `WsTransport` built from
the same config; non-streaming and `background` requests stay on HTTP.
`with_websocket_fallback(true)` sends a generation over HTTP only when the WebSocket failed
before any of it was written — a refused or failed handshake, a connect timeout, or a full
pool. A failure after the request was written is returned as it is: a second request would
generate, run hosted tools and bill twice. Fallback is off by default.

```rust,ignore
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig, WsTransport};

let config = OpenAIResponsesConfig::new(std::env::var("OPENAI_API_KEY")?, "gpt-5.6-terra");
let model = OpenAIResponsesClient::new(config.clone())?
    .with_websocket(WsTransport::new(&config)?.with_max_connections(8))
    .with_websocket_fallback(true);
```

`examples/gemini_ws_outcomes` runs each WebSocket case against a scripted local server and,
when `OPENAI_API_KEY` is set, against the live endpoint:

```bash
cargo run --manifest-path examples/gemini_ws_outcomes/Cargo.toml
```

---

## Background Mode & Cancellation

A request with `"background": true` in its `openai` extension is submitted with
`background: true`; a model whose ID contains `deep-research` (`o3-deep-research`,
`o4-mini-deep-research`) always is. A non-streaming background submission returns as soon as
the API accepts it: the response carries `response_id` and `status` (`queued` or
`in_progress`) in `provider_metadata["openai"]`, no content, and `turn_complete: false`. A
submission the API has already finished is converted like any other response. A foreground
request, and any streamed request, still fails with `model.openai_responses.invalid_terminal`
or `model.openai_responses.unfinished_stream` when it ends without a terminal status.

```rust
use adk_core::{Content, GenerateContentConfig, Llm, LlmRequest};
use adk_model::openai::OpenAIResponsesClient;
use futures::StreamExt;

async fn submit(client: &OpenAIResponsesClient, text: &str) -> anyhow::Result<String> {
    let mut config = GenerateContentConfig::default();
    config.extensions.insert("openai".into(), serde_json::json!({ "background": true }));
    let mut request = LlmRequest::new(client.name(), vec![Content::new("user").with_text(text)]);
    request.config = Some(config);

    let submitted = client
        .generate_content(request, false)
        .await?
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("no response"))??;
    submitted
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata["openai"]["response_id"].as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("no response id"))
}
```

The client polls and cancels a background response by ID:

```rust
use adk_model::openai::OpenAIResponsesClient;

async fn wait(client: &OpenAIResponsesClient, response_id: &str) -> anyhow::Result<()> {
    loop {
        let response = client.poll_response(response_id).await?;
        let status = response
            .provider_metadata
            .as_ref()
            .and_then(|metadata| metadata["openai"]["status"].as_str())
            .unwrap_or_default()
            .to_string();
        if status != "queued" && status != "in_progress" {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn stop(client: &OpenAIResponsesClient, response_id: &str) -> anyhow::Result<()> {
    client.cancel_response(response_id).await?;
    Ok(())
}
```

| Method | Request | Returns |
|--------|---------|---------|
| `poll_response` | `GET /responses/{id}` | A completed or incomplete response converted like any other; for `queued` and `in_progress`, a response with `response_id` and `status` in `provider_metadata["openai"]` and no content; for `failed`, `error_code` and `error_message` set |
| `cancel_response` | `POST /responses/{id}/cancel` | A response with `status: "cancelled"` in `provider_metadata`; an error when the response is not a background response or already finished |

---

## Compaction

([Compaction guide](https://developers.openai.com/api/docs/guides/compaction))

**Server-side.** `auto_compaction: true` in the `openai` extension sends
`context_management: [{"type": "compaction"}]`, and the server compacts the context once it
crosses the threshold. `compact_threshold` sets that threshold in tokens (at least 1,000;
anything else fails with `model.openai_responses.invalid_compact_threshold`) and, on its own,
also turns compaction on. `auto_compaction: false` turns it off whatever the threshold.

`RequestOptions::compaction` chooses the mode without the extension, which wins when set:

| `CompactionPolicy` | Sent as |
|--------------------|---------|
| `Auto { threshold_tokens }` | `context_management: [{"type": "compaction", "compact_threshold"?}]` |
| `OnDemand` | `{"type": "compaction_trigger"}` as the last input item; the response carries the `compaction` item |
| `Standalone` | Nothing; call `compact_history` |

A model whose capability row lists no compaction refuses a policy with
`model.openai_responses.compaction_unsupported`. After an on-demand compaction the API drops
the configuration changes made before it: record a new `ConfigChange` restating them.

**Standalone.** `compact_history` sends a conversation to `POST /responses/compact` and returns
a `CompactedHistory`: the shorter window that replaces it. The request is built as the
generation request would be — history, system text, tools, reasoning, service tier, cache
retention and safety identifier — keeping the fields the endpoint accepts and leaving out
configuration updates and the compaction trigger, which it refuses. The window's user messages come back as
user turns and every other item, the encrypted `compaction` item among them, as
[opaque items](#output-items-and-replay) of a model turn, which replay as received. The next
request sends the window unpruned, without `previous_response_id`: the compaction ID is not a
response ID.

```rust
use adk_core::{Content, LlmRequest};
use adk_model::openai::OpenAIResponsesClient;

async fn compact(
    client: &OpenAIResponsesClient,
    history: Vec<Content>,
) -> anyhow::Result<Vec<Content>> {
    let window = client.compact_history(&LlmRequest::new("gpt-6.3-astra", history)).await?;
    let mut next = window.contents;
    next.push(Content::new("user").with_text("Now write the announcement."));
    Ok(next)
}
```

`compact_response(response_id)` compacts a stored conversation the same way, by
`previous_response_id`. Its response holds the window's model turn, the compaction ID in
`provider_metadata["openai"]["compaction_id"]`, and the pass's usage.

> **Note:** porting from 3.0 — `compact_response` put an ID in
> `provider_metadata["openai"]["response_id"]`, and 3.1 leaves that key unset. The compaction
> ID is not a response ID, so code that chained the next request's `previous_response_id` from
> `response_id` sends the returned window as the next request's history instead, as
> `compact_history` callers do.

| Outcome | Result |
|---------|--------|
| The stored conversation does not exist | `model.openai_responses.compaction_not_found`, `NotFound` |
| Any other refusal | `model.openai_responses.compaction_failed`, categorized by the HTTP status |
| A body that is not a compaction object | `model.openai_responses.parse`, `Internal` |

Compaction is billed. Neither method runs inside an agent run, so neither is metered by a run
budget or spend ledger ([Spend Ledger](../security/spend-ledger.md)).

---

## Example

`examples/openai_responses` runs seven scenarios:

```bash
export OPENAI_API_KEY=sk-...
cargo run --manifest-path examples/openai_responses/Cargo.toml
```

| Scenario | Model |
|----------|-------|
| 1. Non-streaming chat | `gpt-5.6-luna` |
| 2. Streaming chat | `gpt-5.6-luna` |
| 3. Reasoning with a summary | `gpt-5.6-terra` |
| 4. Function tool calling | `gpt-5.6-luna` |
| 5. Multi-turn conversation | `gpt-5.6-luna` |
| 6. System instruction | `gpt-5.6-luna` |
| 7. Temperature and `top_p` | `gpt-4.1-mini` (a non-reasoning model; served until 2027-01-14) |

### Additional Examples

These examples live in [adk-playground](https://github.com/zavora-ai/adk-playground):

| Example | Crate | Feature |
|---------|-------|---------|
| WebSocket transport | `openai_ws_minimal` | Persistent connection |
| Background mode | `openai_background` | Submit and poll |
| Conversations API | `openai_conversations` | Server-managed multi-turn |
| Built-in tools | `openai_builtin_tools` | Image generation, web search |
| Deep research | `openai_deep_research` | Background research |
| Open Responses | `openai_open_responses` | Provider-agnostic endpoints |

---

## Related

- [OpenAI GPT-6](./openai-gpt6.md) — Model selection and migration from GPT-5.6
- [Cloud Model Providers](./providers.md) — All supported LLM providers
- [Ollama (Local)](./ollama.md) — Run models locally
- [LlmAgent](../agents/llm-agent.md) — Using models with agents
- [Function Tools](../tools/function-tools.md) — Adding tools to agents

---

**Previous**: [← Cloud Providers](./providers.md) | **Next**: [Ollama (Local) →](./ollama.md)
