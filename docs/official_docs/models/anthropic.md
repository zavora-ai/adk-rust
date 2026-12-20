# Anthropic (adk-anthropic)

The `adk-anthropic` crate is a dedicated Anthropic API client for ADK-Rust. It provides direct access to the full Anthropic Messages API surface, including streaming, extended thinking, prompt caching, citations, vision, PDF processing, and token pricing.

## Architecture

`adk-anthropic` is a standalone client crate that `adk-model` wraps via its Anthropic adapter. You can use it directly for low-level API access, or through `adk-model` for the unified `Llm` trait.

```
┌─────────────┐     ┌───────────────┐     ┌──────────────┐
│  Your Code  │────▶│   adk-model   │────▶│adk-anthropic │────▶ Anthropic API
│             │     │ (Llm trait)   │     │ (HTTP client)│
└─────────────┘     └───────────────┘     └──────────────┘
```

## Supported Models

| Model | API ID | `Model` constructor | Catalog role |
|-------|--------|---------------------|--------------|
| Claude Sonnet 5.5 | `claude-sonnet-5-5` | `Model::claude_sonnet_5_5()` | Default, balanced |
| Claude Fable 5.2 | `claude-fable-5-2` | `Model::claude_fable_5_2()` | Flagship |
| Claude Mythos 5.2 | `claude-mythos-5-2` | `Model::claude_mythos_5_2()` | Flagship (verified organizations only) |
| Claude Opus 5.5 | `claude-opus-5-5` | `Model::claude_opus_5_5()` | Flagship |
| Claude Haiku 5.5 | `claude-haiku-5-5` | `Model::claude_haiku_5_5()` | Economy |
| Claude Fable 5.1 | `claude-fable-5-1` | `Model::claude_fable_5_1()` | Flagship |
| Claude Opus 5 | `claude-opus-5` | `Model::claude_opus_5()` | Flagship |
| Claude Sonnet 5 | `claude-sonnet-5` | `Model::claude_sonnet_5()` | Balanced |
| Claude Fable 5 | `claude-fable-5` | `Model::claude_fable_5()` | Flagship |
| Claude Haiku 4.5 | `claude-haiku-4-5` | `KnownModel::ClaudeHaiku45` | Economy |

Claude Fable 5.2 and Mythos 5.2 cost $8 / $40 per million input and output tokens, with cache
reads at $0.20; Opus 5.5 $4 / $20; Sonnet 5.5 $2 / $10; Haiku 5.5 $0.10 / $0.50 for prompts up
to 100,000 tokens. `claude-opus-4-5` is deprecated and retires on 2027-01-22, and
`warn_if_obsolete` logs a warning when a client is built on it. `claude-sonnet-4-5` retired on
2026-11-30, and `validate_model_selection` rejects it in favour of `claude-sonnet-5-5`.

`KnownModel` also names earlier models, such as `KnownModel::ClaudeOpus47` and
`KnownModel::ClaudeSonnet46`, and `Model::Custom` takes any other ID.

## Setup

Set your API key:

```bash
export ANTHROPIC_API_KEY=sk-ant-...
```

## Direct Client Usage

```rust
use adk_anthropic::{Anthropic, MessageCreateParams, Model};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Anthropic::new(None)?; // reads ANTHROPIC_API_KEY
    let params = MessageCreateParams::simple("Hello!", Model::claude_sonnet_5_5());
    let response = client.send(params).await?;
    for block in &response.content {
        if let Some(text) = block.as_text() {
            println!("{}", text.text);
        }
    }
    Ok(())
}
```

## Through adk-model

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn build() -> Result<AnthropicClient, Box<dyn std::error::Error>> {
    let api_key = std::env::var("ANTHROPIC_API_KEY")?;
    Ok(AnthropicClient::new(AnthropicConfig::new(api_key, "claude-sonnet-5-5"))?)
}
```

`AnthropicClient` sends an agent's instructions (`system` contents) in the `system` parameter
of every request, and leaves the conversation's first user message a user message. See
[Model Providers](./providers.md#anthropic) for the request defaults and a complete agent.

### Credentials

| Source | Method | Sends |
|--------|--------|-------|
| API key | `AnthropicConfig::new(api_key, model)` | `x-api-key` |
| Fixed bearer token | `AnthropicClient::with_auth_token(token)` | `Authorization: Bearer <token>`, no `x-api-key` |
| Environment | `AnthropicClient::from_env(model)` | `ANTHROPIC_API_KEY` when set, otherwise `ANTHROPIC_AUTH_TOKEN` as a bearer token; neither fails with `model.anthropic.missing_credentials` |
| Expiring token | `AnthropicClient::with_token_provider(provider)` | The token an `AnthropicTokenProvider` returns before every attempt, retries included; the provider's error fails the request before sending |

```rust
use std::sync::Arc;

use adk_core::AdkError;
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, AnthropicTokenProvider};
use async_trait::async_trait;
use tokio::sync::RwLock;

struct Refreshing {
    current: RwLock<String>,
}

#[async_trait]
impl AnthropicTokenProvider for Refreshing {
    async fn token(&self) -> Result<String, AdkError> {
        // Refresh here when the cached token nears expiry.
        Ok(self.current.read().await.clone())
    }
}

fn build(token: String) -> Result<AnthropicClient, AdkError> {
    let provider = Refreshing { current: RwLock::new(token) };
    Ok(AnthropicClient::new(AnthropicConfig::new("", "claude-sonnet-5-5"))?
        .with_token_provider(Arc::new(provider)))
}
```

## Custom base URL (gateways, proxies, compatible endpoints)

Point the client at a different endpoint to route through a corporate proxy or a
Messages-API-compatible gateway. Provide the root URL **without** the `/v1/`
suffix — it is appended automatically. `AnthropicConfig::with_base_url` flows
through `adk-model` to the underlying client:

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn build(api_key: String) -> Result<AnthropicClient, adk_core::AdkError> {
    AnthropicClient::new(
        AnthropicConfig::new(api_key, "claude-sonnet-5-5")
            .with_base_url("https://gateway.internal/anthropic"),
    )
}
```

Or set it directly on the low-level client, and read back the effective endpoint
with `base_url()`:

```rust
use adk_anthropic::Anthropic;

fn build(api_key: String) -> adk_anthropic::Result<Anthropic> {
    let client = Anthropic::new(Some(api_key))?
        .with_base_url("https://api.minimax.io/anthropic".to_string())?;
    assert_eq!(client.base_url(), "https://api.minimax.io/anthropic");
    Ok(client)
}
```

When unset, the client uses Anthropic's public API (`https://api.anthropic.com`).

`with_base_url` returns `Result` because the client attaches the Anthropic API key
to every request. Only `https://`, or `http://` with a loopback host
(`localhost`, `127.0.0.1`, `[::1]`) for local development, is accepted — anything
else is rejected as a validation error rather than silently sending the key in
cleartext, unless plain HTTP is acknowledged as described in
[Internal gateways over HTTP](#internal-gateways-over-http). The same rule applies
to `AnthropicConfig::with_base_url`, which is validated when `AnthropicClient::new`
builds the underlying client.

### Explicit key and endpoint

`Anthropic::new_with_base_url` builds a client from a key and an endpoint without
reading `ANTHROPIC_API_KEY` or `ANTHROPIC_BASE_URL`. A `file://` key is read from
that file, as with `Anthropic::new`. `AnthropicClient::new` uses this constructor
whenever `AnthropicConfig::with_base_url` is set:

```rust
use adk_anthropic::Anthropic;

fn build(api_key: String) -> adk_anthropic::Result<Anthropic> {
    Anthropic::new_with_base_url(api_key, "https://gateway.internal/anthropic")
}
```

### Internal gateways over HTTP

An internal LLM gateway that is reachable only over plain HTTP needs an explicit
opt-in. The API key then crosses the network unencrypted, so the opt-in belongs
where the base URL is configured and applies to that client only.

| Base URL source | Opt-in | Order |
|-----------------|--------|-------|
| `Anthropic::with_base_url`, `Anthropic::with_base_url_and_timeout` | `Anthropic::allow_insecure_http()` | Before the base URL — both methods validate when called |
| `AnthropicConfig::with_base_url` | `AnthropicConfig::allow_insecure_http()` | Either — validation runs in `AnthropicClient::new` |
| `ANTHROPIC_BASE_URL` (read by `Anthropic::new`, and by `AnthropicClient` when no base URL is configured) | `ANTHROPIC_ALLOW_INSECURE_HTTP` set to `1` or `true` | — |

```rust
use adk_anthropic::Anthropic;
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn build(api_key: String) -> Result<(Anthropic, AnthropicClient), Box<dyn std::error::Error>> {
    // adk-anthropic: the opt-in precedes the base URL.
    let client = Anthropic::new(Some(api_key.clone()))?
        .allow_insecure_http()
        .with_base_url("http://10.60.1.20:8080/api/v1/llm/anthropic".to_string())?;

    // adk-model: the opt-in and the base URL can come in either order.
    let model = AnthropicClient::new(
        AnthropicConfig::new(api_key, "claude-sonnet-5-5")
            .allow_insecure_http()
            .with_base_url("http://10.60.1.20:8080/api/v1/llm/anthropic"),
    )?;
    Ok((client, model))
}
```

For a base URL taken from the environment, the acknowledgement comes from the
environment as well:

```bash
export ANTHROPIC_BASE_URL=http://10.60.1.20:8080/api/v1/llm/anthropic
export ANTHROPIC_ALLOW_INSECURE_HTTP=1
```

| Behaviour | Rule |
|-----------|------|
| Loopback `http://` and `https://` | Accepted without the opt-in |
| Non-loopback `http://` with the opt-in | Accepted; a `warn`-level log names the host, never the URL path or the key |
| Non-loopback `http://` without the opt-in | Validation error naming the opt-in for the URL's source |
| Other schemes (`ftp://`, `ws://`) | Rejected, opt-in or not |
| `ANTHROPIC_ALLOW_INSECURE_HTTP` | Applies to `ANTHROPIC_BASE_URL` only; ignored for URLs given in code |
| `FilesClient`, `ManagedAgentsClient` | No opt-in; plain HTTP stays loopback-only |

### Request adapter

`AnthropicClient::with_request_adapter` edits the JSON body and headers of each
Messages request before it is sent, for gateways that need per-request bearer tokens,
routing headers, or metadata:

```rust
use adk_anthropic::HeaderValue;
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, RequestAdapter};
use std::sync::{Arc, RwLock};

fn build(token: Arc<RwLock<String>>) -> Result<AnthropicClient, adk_core::AdkError> {
    let adapter: RequestAdapter = Arc::new(move |body, headers| {
        body["metadata"] = serde_json::json!({"user_id": "session-1"});
        let bearer = format!("Bearer {}", token.read().expect("token lock").as_str());
        headers.remove("x-api-key");
        headers.insert(
            "authorization",
            HeaderValue::from_str(&bearer).expect("token is a valid header value"),
        );
        Ok(())
    });
    Ok(AnthropicClient::new(AnthropicConfig::new("unused", "claude-sonnet-5-5"))?
        .with_request_adapter(adapter))
}
```

| Behaviour | Rule |
|-----------|------|
| Input | The serialized `MessageCreateParams` and the headers the SDK would send, including feature-derived `anthropic-beta` values |
| Frequency | Once per HTTP attempt, retries included |
| Prompt cache | `cache_control` breakpoints are already placed; edits to `system`, `tools`, or cached blocks can miss the cache |
| I/O | None — the closure is synchronous; refresh tokens out of band and read them here |
| Rejected | Changing `stream`, or a body whose modelled part is not valid `MessageCreateParams` (`model.anthropic.request_adapter`, nothing sent) |
| Fields `MessageCreateParams` does not model | Kept: the body is sent as it stands through the raw path below; a top-level key set to `null` is removed |
| Without an adapter | The client sends the same requests through the SDK's normal send and stream methods |

On the `adk-anthropic` client, `Anthropic::message_headers_for_request` returns the headers
`send` or `stream` would send for given parameters, feature-derived `anthropic-beta` values
included, as a starting map for `send_with_headers` and `stream_with_headers`.

### Raw requests and new tools

`Anthropic::send_raw` and `Anthropic::stream_raw` send a `serde_json::Value` body to
`POST /v1/messages` and return the typed `Message` and stream events, for request fields and
tools `MessageCreateParams` does not model yet. `send_raw_with_headers` and
`stream_raw_with_headers` take an exact header map, as `send_with_headers` does.

```rust
use adk_anthropic::Anthropic;
use serde_json::json;

async fn ask(client: &Anthropic) -> adk_anthropic::Result<()> {
    let message = client
        .send_raw(json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "What changed in Rust 1.95?"}],
            "tools": [{"type": "web_search_20260318", "name": "web_search"}],
        }))
        .await?;
    println!("{:?}", message.stop_reason);
    Ok(())
}
```

| Behaviour | Rule |
|-----------|------|
| Body | Sent unchanged except `stream`, which the method sets |
| Limit | The serialized body is held to the endpoint's request limit (128 MB first-party, 32 MB elsewhere) before sending |
| Headers | The client defaults, plus `accept: text/event-stream` when streaming; beta headers are not derived from the body |
| Not applied | The typed validation and the thinking `temperature` fix of `send` |
| Retries | The client's retry settings, as for `send` |

Through `adk-model`, an entry of `extensions["anthropic"]["built_in_tools"]` that
`ToolUnionParam` cannot hold is sent as given, after the modelled tools, through the raw
path; an entry with neither a string `type` nor a string `name` still fails with
`model.anthropic.invalid_tool`. Token counting leaves such a tool out.

`adk_anthropic::tools` returns the JSON definitions of the tool versions `ToolUnionParam` does
not model; set options as keys on the returned value.

| Function | Type | Name |
|----------|------|------|
| `tools::web_search_20260318()` | `web_search_20260318` | `web_search` |
| `tools::web_fetch_20260318()` | `web_fetch_20260318` | `web_fetch` |
| `tools::wait_20261101()` | `wait_20261101` | `wait` |
| `tools::code_execution_20260521()` | `code_execution_20260521` | `code_execution` |
| `tools::memory_20250818()` | `memory_20250818` | `memory` |

## Retries and Streaming

| Behaviour | Rule |
|-----------|------|
| Retries | `AnthropicClient` sets the SDK's own retries to zero; `RetryConfig` on the `adk-model` client is the only retry policy. On the `adk-anthropic` client, an error response's `x-should-retry` header overrides the status, and `with_max_retry_after` (default 60 seconds) is the longest `retry-after` a retry waits for |
| Redirects | The client returns a 3xx response as an error instead of following it |
| Stream end | A stream must end with `message_stop` and a stop reason; otherwise it fails |
| Final snapshot | The last streamed response carries the complete message with `provider_metadata.content_complete` set to `true`; replace the earlier text and thinking deltas with it |
| Server tool blocks | Each `server_tool_use` block and each server tool result (`web_search_tool_result`, `web_fetch_tool_result`, code execution results) streams as a partial response at its `content_block_stop`, as a `Part::ServerToolCall` or `Part::ServerToolResponse`, so a search shows before the answer it informs; the final snapshot carries the same blocks again, and the `id` (calls) or `tool_use_id` (results) matches the two copies |
| Server tools and citations | Web search calls, results and citations are kept with the assistant turn and replayed natively on the next request; if the turn's text was edited afterwards, the turn is converted from its ADK parts instead |
| Thinking replay | Signed `thinking` blocks, including the empty blocks returned under `display: "omitted"`, and `redacted_thinking` blocks are replayed unchanged; thinking without a signature is not sent |
| Blank text and empty turns | Text that is empty or whitespace is left out, since the API rejects it; a turn left with no blocks (a whitespace-only answer, or reasoning from another provider that cannot be verified) is left out and the turns around it merge, so it cannot fail every later request |
| Values newer than the client | A content block, delta, stream event, or stop reason the client does not know is kept as `Unknown` instead of failing the response; `adk-model` skips an unknown block with a `warn` log and replays it unchanged from the native copy of the turn, and an unknown stop reason maps to `FinishReason::Other` |
| Tool images | Images a tool returns (`FunctionResponseData::inline_data` and image `file_data`) go inside the `tool_result` block, after the JSON response |
| Tool errors | A `tool_result` is sent with `is_error: true` when the agent answered the call as `refused`, `not_run` or `failed` ([tool result status](../tools/function-tools.md#tool-result-status)); a tool's own result, including one with an `error` field, is sent without it |
| Generation config | `stop_sequences` is sent; `seed`, `frequency_penalty`, `presence_penalty`, and `top_logprobs` fail with `model.unsupported_config` |
| Claude 5 and Opus 4.7/4.8 sampling | For `claude-opus-5*`, `claude-sonnet-5*`, `claude-haiku-5*`, `claude-fable-5*`, `claude-mythos-5*`, `claude-mythos-preview`, `claude-opus-4-8`, and `claude-opus-4-7`, a request with `temperature`, `top_p`, or `top_k` fails with `model.anthropic.claude5_sampling_unsupported`, and `ThinkingMode::Enabled` with `model.anthropic.claude5_manual_thinking_unsupported`, before anything is sent |
| API version `2026-10-21` and later | `AnthropicConfig::with_api_version`, or an `anthropic-version` header given to `with_default_headers`, sets the version; from `2026-10-21` a request with `temperature`, `top_p`, or `top_k` fails on every model with `model.anthropic.sampling_unsupported` before anything is sent, and budget thinking is sent without `temperature`. The default version stays `2023-06-01` |
| Platform model IDs | A platform-prefixed ID such as `anthropic.claude-sonnet-5-5` or `us.anthropic.claude-opus-4-7-v1` follows the sampling and fast-mode rules of the first-party model it names |
| Refusals | A classifier refusal (`stop_reason: "refusal"`) ends the turn with `FinishReason::Refusal`, `error_code` `"refusal"`, an `error_message` naming the `stop_details` category and explanation, and `provider_metadata.stop_details` as sent; `LlmAgent` reports it as a failed turn, never as an answer |
| Fast mode | `with_fast_mode(true)` is accepted for `claude-opus-5-5`, `claude-fable-5-2`, `claude-mythos-5-2`, and `claude-opus-5` (research preview); other models, `claude-opus-4-8` among them since 2026-11-30, fail with `model.anthropic.fast_mode_unsupported` before anything is sent |
| Forced tool choice | Requests never send a forced `tool_choice` (`any` or `tool`), which Claude Fable 5.1 and later, Mythos 5.1 and later, Opus 5.5, and Sonnet 5.5 reject; tools and `output_schema` leave the choice to the model |

## Errors

`AnthropicClient` turns on `Anthropic::with_detailed_errors`, so an HTTP error response
becomes an `AdkError` with code `model.anthropic.api_error` (`model.anthropic.timeout` for a
408), the category its status implies, `details.upstream_status_code`, `details.request_id`
from the `request-id` header or the body's `request_id`, and the API's `error.type` in
`details.metadata["provider_error_code"]` — for every status, 400 to 529. A failure without
an HTTP response keeps its own message under its own category and code:

| `adk_anthropic::Error` | Category | Code | Retried |
|------------------------|----------|------|---------|
| `Timeout` | `Timeout` | `model.anthropic.timeout` | Yes |
| `Connection` | `Unavailable` | `model.anthropic.connection` | Yes |
| `Io`, `HttpClient` | `Unavailable` | `model.anthropic.transport` | Yes |
| `Streaming` | `Unavailable` | `model.anthropic.stream` | Yes |
| `Serialization`, `Encoding` | `Internal` | `model.anthropic.decode` | No |
| `Validation` | `InvalidInput` | `model.anthropic.validation` | No |
| `Url` | `InvalidInput` | `model.anthropic.invalid_url` | No |
| `Abort` | `Cancelled` | `model.anthropic.aborted` | No |
| `Unknown` | `Internal` | `model.anthropic.unknown` | No |
| `ToDo` | `Internal` | `model.anthropic.unimplemented` | No |

None of them records an upstream status, except a 408 `Timeout`. A stream `error` event of a
type `adk-anthropic` does not model is a `Streaming` failure whose type is kept as
`provider_error_code`. A streamed turn that a transport or decode failure ends after the
response started carries the code as its `error_code`.

> **Note:** before 3.1 every failure without an HTTP response was `InvalidInput` with code
> `model.anthropic.api_error` and provider code `client_error`, and was never retried. For
> one minor release, `details.metadata["previous_code"]` holds `model.anthropic.api_error`
> on the failures whose code changed.

## Key Features

### Adaptive Thinking

Claude 4.6 and later models think adaptively, with the depth set by an effort level; the
Claude 5 models and Opus 4.7 reject budget-based thinking (`budget_tokens`).

```rust
use adk_anthropic::{EffortLevel, MessageCreateParams, Model, OutputConfig, ThinkingConfig};

fn params() -> MessageCreateParams {
    let mut params = MessageCreateParams::simple("Solve this...", Model::claude_sonnet_5_5())
        .with_thinking(ThinkingConfig::adaptive());
    params.output_config = Some(OutputConfig::with_effort(EffortLevel::High));
    params
}
```

Opus 4.7 and later, Sonnet 5 and later, and Haiku 5.5 omit the thinking text by default and
return only its signature; Opus 4.6 and Sonnet 4.6 return a summary. Through `adk-model`,
`AnthropicConfig::with_thinking_display` sets `thinking.display` for the configured thinking
mode, so `Part::Thinking` carries readable text:

```rust
use adk_model::anthropic::{
    AnthropicClient, AnthropicConfig, Effort, ThinkingDisplay, ThinkingMode,
};

fn build() -> Result<AnthropicClient, Box<dyn std::error::Error>> {
    let api_key = std::env::var("ANTHROPIC_API_KEY")?;
    Ok(AnthropicClient::new(
        AnthropicConfig::new(api_key, "claude-opus-5-5")
            .with_thinking_mode(ThinkingMode::Adaptive)
            .with_thinking_display(ThinkingDisplay::Summarized)
            .with_effort(Effort::High),
    )?)
}
```

### Turning Thinking Off

Claude Fable 5.x, Mythos 5.x, and Opus 5.5 always think; lower the effort instead.
Claude Sonnet 5.5 rejects `{"type": "disabled"}` and turns thinking off with
`ThinkingMode::BetweenTools` (`{"type": "between_tools"}`): the model does not think before
answering, and the short updates it writes between tool calls come back as thinking blocks. The
API accepts it at effort `high` or below, and takes no `display` with it.

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, Effort, ThinkingMode};

fn build() -> Result<AnthropicClient, Box<dyn std::error::Error>> {
    let api_key = std::env::var("ANTHROPIC_API_KEY")?;
    Ok(AnthropicClient::new(
        AnthropicConfig::new(api_key, "claude-sonnet-5-5")
            .with_thinking_mode(ThinkingMode::BetweenTools)
            .with_effort(Effort::Low),
    )?)
}
```

`adk-anthropic` sends the same setting with `ThinkingConfig::between_tools()`.

### Prompt Caching

```rust
use adk_anthropic::{CacheControlEphemeral, CacheTtl, MessageCreateParams, Model};

fn params() -> MessageCreateParams {
    let mut params = MessageCreateParams::simple("Question", Model::claude_sonnet_5_5())
        .with_system("Large system prompt...");
    // A 5-minute entry (the API default) is `CacheControlEphemeral::new()`.
    params.cache_control = Some(CacheControlEphemeral::new().with_ttl(CacheTtl::one_hour()));
    params
}
```

Through `adk-model`, `AnthropicClient` caches by default: it places one breakpoint on the
system prompt and one on the conversation tail. `with_prompt_cache_ttl` sets the lifetime of
both breakpoints, and `with_prompt_caching(false)` turns them off.

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, CacheTtl};

fn build(api_key: String) -> Result<AnthropicClient, adk_core::AdkError> {
    let config = AnthropicConfig::new(api_key, "claude-sonnet-5-5")
        .with_prompt_cache_ttl(CacheTtl::one_hour());
    AnthropicClient::new(config)
}
```

| TTL | Write price | Use when |
|-----|-------------|----------|
| `CacheTtl::five_minutes()` (default; also `CacheTtl::standard()`) | 1.25× base input | Requests sharing a prefix arrive within five minutes |
| `CacheTtl::one_hour()` (also `CacheTtl::long()`) | 2× base input | Requests sharing a prefix are more than five minutes apart, such as a conversation waiting on a person |

#### Tools Added Mid-Conversation

The `tools` array opens the cached prefix, so a request whose tools differ from the previous
request's — an MCP server that lists a new tool, a toolset that offers more after sign-in —
misses the whole cache and, on models with preserved thinking, invalidates earlier thinking.
`with_inline_tool_changes(true)` keeps each conversation's `tools` array as first sent and sends a
tool added, redefined or removed later as a `tool_addition` or `tool_removal` block in a
`role: "system"` message after the user turn where the change happened (beta
`inline-tools-2026-09-15`, added by the client).

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn build(api_key: String) -> Result<AnthropicClient, adk_core::AdkError> {
    AnthropicClient::new(
        AnthropicConfig::new(api_key, "claude-sonnet-5-5").with_inline_tool_changes(true),
    )
}
```

| Request after a tool is added (Claude Haiku 5.5, 5,800-token prefix) | Cache read | Cache written |
|---|---|---|
| Tools array changed (default) | 0 | 5,950 |
| Inline tool change | 5,787 | 300 |

| Rule | Behaviour |
|------|-----------|
| Models | Claude API models with mid-conversation tool changes: Fable 5.x, Mythos 5.x, Opus 5.5 / 5 / 4.8, Sonnet 5.5, Haiku 5.5; others send the tools array as it is |
| Conversation | Told apart by model, system prompt and first block, and remembered in memory for an hour; a conversation the client does not remember starts with its tools as they are |
| History edits | A change is tied to the exact messages before it; a request whose history no longer starts with them sends its tools as they are |
| Placement | A change follows a user turn; a change that cannot starts the conversation over |
| Compaction | A provider-native compaction request carries the changes before the messages it summarizes, so the summary records them, and the conversation that continues from it keeps the same `tools` array; thinking in kept turns that followed a change the summary does not record is left out |

`pricing::estimate_cost` bills the 1-hour share of `usage.cache_creation_input_tokens`,
reported as `usage.cache_creation_input_tokens_1h`, at the 1-hour rate and the remainder at
the 5-minute rate.

### Message Threads

With `with_message_threads(true)`, the API keeps each conversation for a short time (beta
`message-threads-2026-08-12`, added by the client), so a request sends only the messages since
the previous response. Requests stay small and time to first token steadier as a tool loop grows,
at the same price.

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn build(api_key: String) -> Result<AnthropicClient, adk_core::AdkError> {
    AnthropicClient::new(
        AnthropicConfig::new(api_key, "claude-sonnet-5-5").with_message_threads(true),
    )
}
```

| Rule | Behaviour |
|------|-----------|
| Source of truth | The agent's session. A request continues its thread only when the conversation it sends starts with exactly what the thread holds — the messages it was sent and the reply as the client renders it from the agent's history — and its `system`, `tools`, thinking, output config, cache control and beta set are unchanged; otherwise it creates a new thread with the whole conversation |
| Refused thread | A continue or create request the API refuses (an expired thread, one continued elsewhere, a request a thread cannot hold) is sent again without a thread; a conversation whose create request is refused is sent without one from then on |
| Compaction | A compaction request, and a conversation that carries a compaction block, are sent without a thread: threads cannot hold one |
| Lifetime | A thread not used for five minutes is replaced by a new one |
| Data retention | Message threads are not ZDR eligible |

| Ledger audit with Claude Haiku 5.5 (9 requests over two turns) | Messages sent | Body |
|---|---|---|
| First request (creates the thread) | 1 | 978 bytes |
| Later tool-loop requests (continue) | 1 each | about 2,100 bytes each |
| First request of the second turn (continue) | 1 | 327 bytes; 13,463 bytes without a thread |

### On-Demand Compaction

Claude summarizes a conversation when a request sets `compaction`, and returns one signed
`compaction` block in place of a reply, with `stop_reason` `"compaction"`. Every later request
sends the block first in `messages`, exactly as returned, in place of the turns it summarizes.
The client adds the `compact-2026-09-04` beta header to both
(`MessageCreateParams::requires_compaction_beta`).

```rust
use adk_anthropic::{CompactionParam, MessageCreateParams, MessageParam, Model};

fn compaction_request(conversation: Vec<MessageParam>) -> MessageCreateParams {
    let mut params = MessageCreateParams::new(4_096, conversation, Model::claude_sonnet_5_5());
    params.compaction = Some(
        CompactionParam::summarize()
            .with_instructions("Keep every file name. Do not call tools; reply with the summary only."),
    );
    params
}
```

Through `adk-model`, `AnthropicClient` reports `Llm::native_compaction` for the models that
compact on demand on the Claude API, so the runner's auto-compaction has Claude write the summary
and keeps the signed block in the agent's history; see
[Provider-Native Compaction](../sessions/context-compaction.md#provider-native-compaction).
The summarization call's usage comes from `usage.iterations`.

### Async Tools

A long-running tool call can answer with a pending result
([`PendingToolResult`](../core/core.md)) and deliver its final result later under the same call
ID. `AnthropicClient` sends that conversation in the async tool shape of the Messages API:

| History holds | The request sends |
|---------------|-------------------|
| A call's pending result | A `tool_result` with `status: "running"` whose content is the text `The call is still running as <handle>.` followed by the tool's own pending answer, such as a status URL |
| Any pending result | The `wait_20261101` tool, beside the declared tools |
| The call's later result | The result as written: final, with no `status` |
| A pending and a final result in one message | The final result alone |
| A `wait` call from the model | The call, and its answer first in the next message |

A `wait` call ends the model's turn without running a tool: the client keeps it in the response
as an opaque item, so the agent stops, and the next message answers it. The answer says
`A result arrived.` when that message holds a late result, `The wait ended without news.` while
a call still runs, and `No call is running.` otherwise; when the user writes while a call still
runs, the answer asks the model to reply without calling `wait`. A response that holds only a
`wait` call ends the run with no visible text. These answer texts are ADK's own wording; the
Messages API documents only the `wait_20261101` tool and `status: "running"`.

| Model's capability row (`adk_model::catalog::capabilities`) | Default | `with_async_tools(true)` | `with_async_tools(false)` |
|------|---------|------|------|
| `async_tools` supported | On once the history holds a pending result | On from the first request | Off |
| `async_tools` unknown, or no row | Off | On from the first request | Off |
| `async_tools` unsupported | Off | Off, with a warning | Off |

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};

fn async_client(api_key: &str) -> Result<AnthropicClient, adk_core::AdkError> {
    Ok(AnthropicClient::new(AnthropicConfig::new(api_key, "claude-sonnet-5-5"))?
        .with_async_tools(true))
}
```

- **Tool named `wait`**: it conflicts with the wait tool. With `with_async_tools(true)` the first
  request fails with `model.anthropic.wait_tool_conflict`; where async tools follow the
  capability row, they stay off for the request, with a warning, before any long-running tool
  runs.
- **On-demand compaction**: refused with `model.anthropic.async_tools_compaction` while a call
  that ran async has no final result in the history. Once the wait tool is declared it stays
  declared for the conversation, since a changed tool list breaks the prompt cache and the
  preserved-thinking prefix check.
- **Message Batches**: async tools are not available there.
- **Delivering the late result**: `LlmAgent` records a pending result only when the tool answers
  `PendingToolResult::running_answer(handle)`; any other answer of a long-running tool is final
  and is sent as written. `Runner::deliver_tool_result` delivers the final one, which takes the
  pending result's place in every later request, so the call keeps one `tool_result`. The
  adapter never holds a request open for a `wait` call.

### Structured Output

```rust
use adk_anthropic::{MessageCreateParams, Model, OutputConfig, OutputFormat};
use serde_json::json;

fn params() -> MessageCreateParams {
    let schema = json!({
        "type": "object",
        "properties": { "name": { "type": "string" } },
        "required": ["name"],
        "additionalProperties": false
    });
    let mut params = MessageCreateParams::simple("Extract data", Model::claude_sonnet_5_5());
    params.output_config = Some(OutputConfig::new(OutputFormat::json_schema(schema)));
    params
}
```

`AnthropicClient` sends a request's `response_schema` (from `LlmAgentBuilder::output_schema`,
the `adk-eval` judges, or `adk_core::decide`) as `output_config.format`, beside any
`output_config.effort`. The schema is closed with `additionalProperties: false` on every
object, and `minimum`, `maximum`, `minLength`, `maxLength` and the other bounds structured
outputs reject are dropped, so the caller checks them on the reply. A schema whose object
leaves `additionalProperties` open, a map type, is not sent. The client never forces a
`tool_choice`, which Claude Fable 5.1 and later, Mythos 5.1 and later, Opus 5.5 and Sonnet 5.5
reject.

### Computer Use and Browser Use

Claude's client toolsets declare a fixed set of member tools in one `tools` entry, and the
application runs every call. `adk-anthropic` has the toolsets, the earlier computer use
versions, and the `browser_state` result block:

| Entry | `ToolUnionParam` variant | Beta header | Models |
|-------|--------------------------|-------------|--------|
| `computer_toolset_20260801` | `ComputerToolset20260801` | none | Fable and Mythos, Opus 4.8 and later, Sonnet 5 and later, Haiku 5.5 |
| `computer_20251124` | `Computer20251124` | `computer-use-2025-11-24` | Opus 4.5–4.7, Sonnet 4.6 |
| `computer_20250124` | `Computer20250124` | `computer-use-2025-01-24` | Haiku 4.5, Sonnet 4.5, Sonnet 4, Opus 4.1 |
| `browser_toolset_20260801` | `BrowserToolset20260801` | none | Fable and Mythos, Opus 4.8 and later, Sonnet 5 and later, Haiku 5.5 |

On the Claude API, Claude Opus 5.5, Sonnet 5.5, Haiku 5.5 and Fable 5.2 reject
`computer_20251124` with `does not support tool types`. `ComputerToolVersion::for_model` names
the version a model accepts, and `supports_browser_toolset` says whether it takes the browser
toolset. The client adds the beta header an earlier version needs.

A member call is a `tool_use` block whose `name` is the member and whose `toolset_name` is
`computer` or `browser`; several in one turn form a batch that runs in order and stops at the
first failure. Each result echoes `toolset_name`:

```rust
use adk_anthropic::{
    COMPUTER_BATCH_HALT_TEXT, ComputerMember, ComputerToolset20260801, ContentBlock, Message,
    ToolResultBlock, ToolUnionParam,
};

fn tools() -> Vec<ToolUnionParam> {
    // An environment that cannot produce zoom images withholds the member.
    vec![ToolUnionParam::ComputerToolset20260801(
        ComputerToolset20260801::new().with_member(ComputerMember::Zoom, false),
    )]
}

fn answer(response: &Message) -> Vec<ToolResultBlock> {
    let mut failed = false;
    let mut results = Vec::new();
    for block in &response.content {
        let ContentBlock::ToolUse(call) = block else { continue };
        let Some(toolset) = call.toolset_name.as_deref() else { continue };
        let result = ToolResultBlock::new(call.id.clone()).with_toolset_name(toolset);
        results.push(if failed {
            result.with_string_content(COMPUTER_BATCH_HALT_TEXT.into()).with_error(true)
        } else {
            match ComputerMember::from_name(&call.name) {
                // Run the member here; a failure sets `failed`.
                Some(_) => result.with_string_content("OK".into()),
                None => {
                    failed = true;
                    result.with_string_content(format!("Error: {} is not implemented", call.name))
                        .with_error(true)
                }
            }
        });
    }
    results
}
```

Through `adk-model`, `AnthropicClient` puts every computer use entry in the form the model
accepts: a declared `computer_20251124` becomes the toolset for Claude Sonnet 5.5, and a toolset
built from member tools becomes `computer_20251124` for Claude Opus 4.7. Member calls reach the
agent as function calls named `computer.<member>` and `browser.<member>` (`computer.left_click`,
`browser.navigate`) with the member's input as arguments, whichever version the model used, and
the history goes back in the declared version's form.

An ADK tool implements a member by naming it in its declaration under
`x-adk-anthropic-toolset-member`. The client collapses the members of each toolset into one
entry that offers exactly the members declared:

```json
{
  "name": "computer.left_click",
  "description": "Click at a coordinate",
  "x-adk-anthropic-toolset-member": {
    "toolset": "computer",
    "member": "left_click",
    "display_width_px": 1280,
    "display_height_px": 800
  }
}
```

The display size is needed only for a model that takes an earlier computer use version; without
it that request fails with guidance, as does a browser toolset for a model without one. A member
tool answers with a string, or with `{"text": ..., "browser_state": {...}}`, and returns a
screenshot as inline image data; a tab-management result is the `browser_state` alone, and an
error result drops it.

### Advisor Tool

Claude's advisor tool (`advisor_20260301`, beta) lets the executor model consult a stronger
Claude model in the middle of a request. Declare it as a built-in tool on an agent whose model
is an `AnthropicClient`:

```rust
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};
use adk_tool::AnthropicAdvisorTool;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("ANTHROPIC_API_KEY")?;
    let executor = AnthropicClient::new(AnthropicConfig::new(key, "claude-haiku-5-5"))?;
    let _agent = LlmAgentBuilder::new("worker")
        .instruction("Consult the advisor before you commit to a plan.")
        .model(Arc::new(executor))
        .tool(Arc::new(
            AnthropicAdvisorTool::new("claude-sonnet-5-5").with_max_uses(2).with_max_tokens(2_048),
        ))
        .build()?;
    Ok(())
}
```

| Behaviour | Detail |
|-----------|--------|
| Beta header | `advisor-tool-2026-03-01` is sent while the request declares the tool or replays an `advisor_tool_result` block |
| History | The `server_tool_use` and `advisor_tool_result` blocks are replayed verbatim on later turns |
| Cost | Each `advisor_message` entry of `usage.iterations` is priced at the advisor model's rates and added to `UsageMetadata::cost`, so the run budget and the spend ledger count it; an unpriced advisor model makes the cost unknown |
| Bound | `max_cost_micro_usd` adds `max_uses` advisor calls, each reading the whole request and writing `max_tokens`; an advisor without `max_uses` cannot be bounded, so a run under a spend or cost cap refuses the request |
| Governance | A built-in tool: the run's tool policy decides before the request whether it is sent |
| Pairing | The advisor must be at least as capable as the executor; current advisor models return their advice encrypted |

The run budget's token count covers the executor's tokens; the advisor's tokens reach the
budget and the ledger through the cost. To read the advice yourself, or to consult a model of
another provider, use the provider-neutral `AdvisorTool`
([Advisor tool](../tools/advisor.md)).

### Files and Skills

The generally available Files and Skills endpoints answer lists as `{data, next_page}`: pass
`next_page` back as the next request's page token. `Page<T>` holds a page; `FilePage`,
`SkillPage` and `SkillVersionPage` name its uses.

| Method | Endpoint | Returns |
|--------|----------|---------|
| `list_files_page(&FileListParams)` | `GET /v1/files` with `page` and `limit`, or up to 100 `ids[]` | `FilePage` |
| `get_file_metadata(id)` | `GET /v1/files/{id}` | `FileMetadata`, with `expires_at` |
| `upload_file_with_expiry(data, mime_type, filename, expires_in_seconds)` | `POST /v1/files`, expiry 3,600 to 7,776,000 seconds | `FileMetadata` |
| `create_skill_files(files, display_name)` | `POST /v1/skills`, multipart `files[]` | `Skill` |
| `create_skill_version(skill_id, files)` | `POST /v1/skills/{id}/versions` | `SkillVersion` |
| `retrieve_skill`, `list_skills_page`, `list_skill_versions`, `retrieve_skill_version`, `delete_skill_version` | The matching `GET` and `DELETE` endpoints | `Skill`, `SkillPage`, `SkillVersionPage`, `SkillVersion`, `()` |

```rust
use adk_anthropic::{Anthropic, FileListParams, SkillFile};

async fn tour(client: &Anthropic) -> adk_anthropic::Result<()> {
    let page = client.list_files_page(&FileListParams::new().with_limit(100)).await?;
    println!("{} files, more: {}", page.data.len(), page.next_page.is_some());

    let skill = client
        .create_skill_files(
            vec![SkillFile::new(
                "report-writer/SKILL.md",
                "---\nname: report-writer\ndescription: Writes weekly reports\n---\n",
            )],
            Some("Report writer"),
        )
        .await?;
    println!("{} at version {}", skill.id, skill.latest_version_id);
    Ok(())
}
```

`create_skill`, `get_skill`, `update_skill` and `list_skills` send the beta Skills shapes and
are deprecated in 3.1. `list_files` is deprecated too: the generally available answer has no
`has_more`, so it reads only the first page; page with `list_files_page`. `get_file` keeps
`FileObject`, which also reads the generally available shape. `FilesClient` (`files` feature)
stays on the `files-api-2025-04-14` beta header in 3.x, under which the API keeps the beta
shapes it reads.

> **Note:** upload, download and Skill creation requests are sent once, never retried: these
> endpoints take no idempotency key, so a retry can create a second file or Skill.

### Managed Agents: updates, deployments and the work queue

With the `managed-agents` feature, `ManagedAgentsClient` updates agents, sessions and
environments, runs deployments, and serves a self-hosted environment's work queue. Update
bodies send only the fields set; `with_field(key, Value::Null)` clears a nullable field.

| Area | Methods |
|------|---------|
| Agents | `update_agent(id, UpdateAgentParams)` (`if_version` refuses a stale update), `list_agent_versions(id, page, limit)` |
| Sessions | `update_session(id, UpdateSessionParams)`: title, metadata patch, budget, the agent's tools and MCP servers |
| Environments | `list_environments(page, limit, include_archived)`, `update_environment(id, UpdateEnvironmentParams)` |
| Deployments | `create_deployment`, `update_deployment` (`DeploymentParams`), `get_deployment`, `list_deployments`, `pause_deployment`, `unpause_deployment`, `archive_deployment`, `run_deployment` |
| Deployment runs | `list_deployment_runs(ListDeploymentRunsParams)`, `get_deployment_run(id)`; a run carries `session_id` or `error` |
| Work queue | `poll_work` (`None` when the queue is empty), `ack_work`, `heartbeat_work` (`NO_HEARTBEAT` claims the lease), `get_work` |

`ManagedAgentsClient::from_bearer_token` authenticates with `Authorization: Bearer`, as a worker
holding the environment key does. Non-streaming calls give up after 600 seconds
(`with_request_timeout`) and every call after 60 seconds without a connection; event streams are
bounded per read by `with_sse_timeout`.

> **Note:** the update, deployment, deployment run and work queue paths and fields — budgets,
> schedules, `async_tools`, `include_archived`, `trigger_type`, the work item fields,
> `Anthropic-Worker-ID` and `NO_HEARTBEAT` — follow ADK's reading of the API reference and have
> not been verified against the live API. A budget is sent as US cents in a string; check it in
> the Console before relying on it as a spend ceiling. So are the Files `ids[]` and
> `expires_in_seconds` parameters and the Skills version paths; the client leaves their limits
> to the API.

```rust
use adk_anthropic::managed_agents::{DeploymentParams, DeploymentSchedule, ManagedAgentsClient};

async fn schedule(client: &ManagedAgentsClient) -> adk_anthropic::Result<()> {
    let deployment = client
        .create_deployment(
            &DeploymentParams::new(
                "Daily order report",
                "agent_011CZkYpogX7uDKUyvBTophP",
                "env_011CZkZ9X2dpNyB7HsEFoRfW",
                "Compile yesterday's orders into report.md.",
            )
            .with_schedule(DeploymentSchedule::cron("0 9 * * 1-5", "America/Los_Angeles"))
            .with_budget_usd_cents(2_500),
        )
        .await?;
    let run = client.run_deployment(&deployment.id).await?;
    println!("{:?} {:?}", run.session_id, run.error);
    Ok(())
}
```

### Token Pricing

```rust
use adk_anthropic::Message;
use adk_anthropic::pricing::{ModelPricing, estimate_cost};

fn cost_usd(response: &Message) -> f64 {
    estimate_cost(ModelPricing::SONNET_5, &response.usage).total()
}
```

`ModelPricing::for_model_id` resolves a model ID to its rates, including the Claude 5.5 and
Fable 5.1 constants (`OPUS_55`, `SONNET_55`, `HAIKU_55`, `FABLE_51`). Through `adk-model`,
every response's `UsageMetadata::cost` is filled from `PricingCatalog`; see
[Usage Attribution and Cost](./providers.md#usage-attribution-and-cost).

## Examples

Run with `cargo run -p adk-anthropic --example <name>`:

| Example | Shows |
|---------|-------|
| `basic` | Non-streaming chat |
| `anthropic_streaming` | SSE streaming |
| `thinking` | Adaptive and budget thinking |
| `anthropic_tools` | Tool calling |
| `structured_output` | JSON schema output |
| `caching` | Multi-turn caching with costs |
| `context_editing` | Tool and thinking clearing (beta) |
| `compaction` | On-demand compaction: a signed summary in place of a reply, then the conversation continued from it (beta) |
| `token_counting` | Token counting before sending |
| `stop_reasons` | Every stop reason |
| `fast_mode` | Fast mode (beta) |
| `citations` | Document citations |
| `pdf_processing` | PDF analysis |
| `vision` | Image understanding |
| `anthropic_custom_base_url` | A custom base URL |
| `request_customization` | Per-request beta headers and bearer authentication |
| `server_fallback` | Server-side safety-refusal fallback |

The `managed_agents_hello`, `managed_agents_custom_tools`, `managed_agents_files`,
`managed_agents_memory`, and `managed_agents_multiagent` examples need
`--features managed-agents`.
