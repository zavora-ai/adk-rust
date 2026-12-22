# Model Providers (Cloud)

The `adk-model` crate provides a client for each cloud LLM provider. Every client implements
the `adk_core::Llm` trait, so an agent takes any of them without other changes.

## Providers

| Provider | Client | `adk-model` feature | Key the samples read | Catalog default |
|----------|--------|---------------------|----------------------|-----------------|
| Gemini | `GeminiModel` | `gemini` (default) | `GOOGLE_API_KEY` | `gemini-helium` |
| OpenAI | `OpenAIClient`, [`OpenAIResponsesClient`](./openai-responses.md) | `openai` | `OPENAI_API_KEY` | `gpt-6.2-sol` |
| Anthropic | `AnthropicClient` ([details](./anthropic.md)) | `anthropic` | `ANTHROPIC_API_KEY` | `claude-sonnet-5-5` |
| DeepSeek | `DeepSeekClient` | `deepseek` | `DEEPSEEK_API_KEY` | `deepseek-flash` |
| Groq | `GroqClient` | `groq` | `GROQ_API_KEY` | `openai/gpt-oss-120b` |
| Meta Muse | `MuseClient` | `muse` | `META_API_KEY` | `muse-spark-1.3` |
| OpenRouter | `OpenRouterClient` | `openrouter` | `OPENROUTER_API_KEY` | `qwen/qwen3.7-max` |
| OpenAI-compatible endpoints | `OpenAICompatible` with a preset | `openai` | Per endpoint | Per preset |
| Azure OpenAI | `AzureOpenAIClient` | `openai` | — | Deployment-scoped |
| Azure AI Inference | `AzureAIClient` | `azure-ai` | — | Deployment-scoped |
| Amazon Bedrock | `BedrockClient` | `bedrock` | — | Deployment-scoped |
| OpenCode Go and Zen | `OpenCodeClient` ([details](./opencode.md)) | `opencode` | `OPENCODE_API_KEY` | `deepseek-v4.1-flash` |

The catalog defaults are the constants in `adk_model::catalog` (`GEMINI_DEFAULT`,
`OPENAI_DEFAULT`, ...); `catalog::recommended_model(provider)` returns them. Role constants name
the other picks for the three first-party providers:

| Role | Gemini | OpenAI | Anthropic |
|------|--------|--------|-----------|
| Default (`*_DEFAULT`) | `gemini-helium` | `gpt-6.2-sol` | `claude-sonnet-5-5` |
| Flagship (`*_FLAGSHIP`) | `gemini-4-carbon` | `gpt-6.3-astra` | `claude-fable-5-2` |
| Fast (`OPENAI_FAST`) | — | `gpt-6.1-terra` | — |
| Reasoning (`ANTHROPIC_REASONING`) | — | — | `claude-opus-5-5` |
| Economy (`*_ECONOMY`) | `gemini-3.5-flash-lite` | `gpt-6-luna` | `claude-haiku-5-5` |

For local models, see [Ollama](./ollama.md) and [mistral.rs](./mistralrs.md).

### Provider identifiers

`adk_model::ModelProvider` names each provider with its own client, with the identifier CLIs
and configs use. `adk-rust --provider` takes the same identifiers.

| Identifier | Variant | `feature()` | `env_var()` | `default_model()` |
|------------|---------|-------------|-------------|-------------------|
| `gemini` | `Gemini` | `gemini` | `GOOGLE_API_KEY` (`alt_env_var()`: `GEMINI_API_KEY`) | `Some("gemini-helium")` |
| `openai` | `Openai` | `openai` | `OPENAI_API_KEY` | `Some("gpt-6.2-sol")` |
| `anthropic` | `Anthropic` | `anthropic` | `ANTHROPIC_API_KEY` | `Some("claude-sonnet-5-5")` |
| `deepseek` | `Deepseek` | `deepseek` | `DEEPSEEK_API_KEY` | `Some("deepseek-flash")` |
| `groq` | `Groq` | `groq` | `GROQ_API_KEY` | `Some("openai/gpt-oss-120b")` |
| `ollama` | `Ollama` | `ollama` | empty, no key | `Some("qwen3.5")` |
| `muse` | `Muse` | `muse` | `META_API_KEY` (`alt_env_var()`: `MODEL_API_KEY`) | `Some("muse-spark-1.3")` |
| `openrouter` | `Openrouter` | `openrouter` | `OPENROUTER_API_KEY` | `Some("qwen/qwen3.7-max")` |
| `opencode` | `Opencode` (Zen) | `opencode` | `OPENCODE_API_KEY` | `Some("deepseek-v4.1-flash")` |
| `opencode-go` | `OpencodeGo` (Go) | `opencode` | `OPENCODE_API_KEY` | `Some("deepseek-v4.1-flash")` |
| `bedrock` | `Bedrock` | `bedrock` | `AWS_BEARER_TOKEN_BEDROCK`; `requires_key()` is false, since the AWS credential chain applies without it | `None` |
| `azure-ai` | `AzureAi` | `azure-ai` | `AZURE_AI_API_KEY` | `None` |

`ModelProvider::ALL` covers every feature `all-providers` enables. The OpenAI-compatible presets
and Azure OpenAI run on the `openai` feature's clients and are not variants.

```rust
use adk_model::ModelProvider;

fn main() -> Result<(), String> {
    let provider: ModelProvider = "bedrock".parse()?;
    assert_eq!(provider.feature(), "bedrock");
    assert_eq!(provider.default_model(), None);
    assert!(!provider.requires_key());
    Ok(())
}
```

## Installation

The complete examples on this page use the `adk-rust` umbrella crate. Its default `minimal`
tier includes Gemini; add the feature of each other provider you use:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["openai", "anthropic", "deepseek", "groq", "muse", "openrouter"] }
anyhow = "1"
dotenvy = "0.15"
tokio = { version = "1", features = ["full"] }
```

To depend on the clients alone, use `adk-model` with the same feature names:

```toml
[dependencies]
adk-model = { version = "3.1.0", features = ["openai", "anthropic"] }
# Every provider at once: gemini, openai, anthropic, deepseek, ollama, groq,
# muse, openrouter, opencode, bedrock and azure-ai.
# adk-model = { version = "3.1.0", features = ["all-providers"] }
```

Put the keys in `.env` or the environment:

```bash
export GOOGLE_API_KEY="your-key"      # Gemini
export OPENAI_API_KEY="your-key"      # OpenAI
export ANTHROPIC_API_KEY="your-key"   # Anthropic
export DEEPSEEK_API_KEY="your-key"    # DeepSeek
export GROQ_API_KEY="your-key"        # Groq
export META_API_KEY="your-key"        # Meta Muse (or MODEL_API_KEY)
export OPENROUTER_API_KEY="your-key"  # OpenRouter
```

## Schema Normalization

Each client normalizes every tool's parameter schema for its provider before the request is
sent, through the `SchemaAdapter` its `Llm::schema_adapter()` returns:

| Client | Adapter |
|--------|---------|
| `GeminiModel` | `GeminiSchemaAdapter::new()` |
| `OpenAIClient`, `AzureOpenAIClient` | `OpenAiSchemaAdapter` |
| `AnthropicClient` | `AnthropicSchemaAdapter` |
| `OllamaModel`, `DeepSeekClient`, and clients that do not override `schema_adapter()` | `GenericSchemaAdapter` |

```rust
use adk_core::{Llm, SchemaAdapter};
use serde_json::{Value, json};

fn normalized(model: &dyn Llm) -> Value {
    let raw = json!({"type": "object", "properties": {"city": {"type": "string"}}});
    model.schema_adapter().normalize_schema(raw)
}
```

See [Schema Normalization](../tools/schema-normalization.md) for what each adapter changes.

### Structured output by provider

`GenerateContentConfig::response_schema`, which `LlmAgentBuilder::output_schema`, the
`adk-eval` judges and `adk_core::decide` set, reaches each provider as its own structured-output
control. No client turns it into a forced tool call.

| Client | Sent as |
|--------|---------|
| `GeminiModel` | `responseSchema` with `responseMimeType: application/json`, normalized by `GeminiSchemaAdapter` |
| `OpenAIClient`, `AzureOpenAIClient`, `OpenAICompatible` | strict `response_format` (`json_schema`) on Chat Completions; `text.format` on the Responses API |
| `AnthropicClient` | `output_config.format` (`json_schema`): every object closed with `additionalProperties: false`, numeric and length bounds dropped; a schema with an open map is not sent |
| `GroqClient`, `AzureAIClient` | `response_format` (`json_schema`) |
| `OpenRouterClient` | `response_format` (`json_schema`) |
| `MuseClient` | `response_format` (`json_schema`) on Chat Completions; `text.format` in Responses mode. Every object is closed with `additionalProperties: false`; `strict` is `true` only when every object lists all its properties in `required`, and `false` otherwise, which Meta still constrains the output to |
| `DeepSeekClient` | `response_format` `json_object`; the schema joins the prompt as a system message unless the prompt already mentions JSON |
| `OllamaModel` | `format` |
| `BedrockClient`, `MistralRsModel` | not sent; the prompt asks for the format and the caller validates the reply |

### Data locality

`Llm::data_locality()` says where a call's request data goes, so a guardrail can tell which
model calls leave the machine — the image privacy guardrail gates every image a remote model
would receive:

| `DataLocality` | Request data | Clients |
|----------------|--------------|---------|
| `InProcess` | Stays in this process | `MistralRsModel`, `MistralRsVisionModel`, `MistralRsMultiModel`, `MistralRsAdapterModel` |
| `Loopback` | Leaves the process for a server on this machine | `OpenAICompatible`, `OpenAIClient` and `OpenAIResponsesClient` whose base URL is `localhost` or a loopback address; `OllamaModel` at such a host, except cloud models (`…-cloud`), which the server forwards to ollama.com |
| `Remote` (default) | Leaves the machine | Every hosted provider, and any model that does not say |

Wrappers report the model they wrap: `MeteredLlm`, `OpenCodeClient`, and the harness's model
wrappers forward it, and `FallbackLlm` reports the least local model of its chain, since a call
may reach any of them. `DataLocality::of_url` classifies a base URL for a client of your own.

```rust
use adk_core::{DataLocality, Llm};

fn leaves_the_machine(model: &dyn Llm) -> bool {
    model.data_locality().leaves_machine()
}

assert_eq!(DataLocality::of_url("http://127.0.0.1:8000/v1"), DataLocality::Loopback);
```

---

## Gemini

`GeminiModel` calls the Gemini API (`generateContent` and `streamGenerateContent`). The
`gemini-vertex` feature adds Vertex AI constructors, and `gemini-interactions` adds the
[Interactions API](./gemini-interactions.md) transport.

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    let agent = LlmAgentBuilder::new("gemini_assistant")
        .description("Gemini-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    // Reads each message from stdin and streams the answer; `exit` quits.
    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

### Models

| Model | Catalog role |
|-------|--------------|
| `gemini-helium` | Default, balanced |
| `gemini-4-hydrogen` | Balanced, for coding and agentic work; Google names `gemini-helium` as its successor |
| `gemini-3.8-flash` | Balanced, previous generation; Google names `gemini-4-hydrogen` as its successor |
| `gemini-4-neon` | Flagship |
| `gemini-4-carbon` | Flagship |
| `gemini-3.6-flash` | Balanced; Google names `gemini-4-hydrogen` as its successor |
| `gemini-3.5-flash-lite` | Economy |
| `gemini-3.1-pro-preview` | Flagship (preview); Google names `gemini-4-neon` as its successor |

`gemini-4-argon` is deprecated: since 2026-12-15 the Gemini API routes it to `gemini-4-carbon`,
billed at Carbon's rates, and new projects cannot call it. `gemini-3.7-flash` and
`gemini-3.5-flash` are deprecated (the Gemini API routes them to `gemini-3.8-flash` and
`gemini-3.6-flash`), and from 2026-12-01 the Gemini API routes `gemini-2.5-pro` to
`gemini-3.8-flash` and `gemini-2.5-flash` to `gemini-3.5-flash-lite`, billed at those models'
rates ([deprecations](https://aistudio.google.com/docs/deprecations)).

Gemini 4 Neon sits between Hydrogen and Carbon for frequent complex tasks. The four Gemini 4
models share these rules, which `GeminiModel` applies before anything is sent:

| Rule | Result |
|------|--------|
| `minimal` thinking level | `model.gemini.thinking_level_unsupported` (`InvalidInput`) |
| `xhigh` thinking level on `gemini-4-carbon` or `gemini-4-argon` | `model.gemini.thinking_level_unsupported`; Neon and Hydrogen accept it |
| `cached_content` on a request | `model.gemini.explicit_cache_unsupported` (`Unsupported`); the models cache prompts of at least 4,096 tokens implicitly |
| `GeminiModel::create_cached_content` | `model.gemini.explicit_cache_unsupported`; `supports_explicit_cache()` reports `false` |
| `temperature`, `top_p` or `top_k` | `model.gemini.sampling_unsupported` (`InvalidInput`) |
| `max_output_tokens` above 32,768 on a non-streaming `generateContent` call to Carbon or Argon | `model.gemini.output_cap_exceeded` (`InvalidInput`); stream the request or lower the cap |

A `thinking_budget` still works on Gemini 4: the API maps it to the nearest thinking level.

Gemini Helium, the default, has its own rules
([model page](https://aistudio.google.com/docs/models/gemini-helium)), which `GeminiModel`
applies the same way:

| Rule | Result |
|------|--------|
| `minimal` to `xhigh` thinking level | Accepted; the model thinks at `high` unless a request sets a level |
| `cached_content` on a request, `GeminiModel::create_cached_content` | `model.gemini.explicit_cache_unsupported` (`Unsupported`); prompts of at least 4,096 tokens are cached implicitly, and `supports_explicit_cache()` reports `false` |
| `temperature`, `top_p` or `top_k` | `model.gemini.sampling_unsupported` (`InvalidInput`) |
| `max_output_tokens` | Up to the model's 65,536 output tokens on every call; no 32,768-token cap |

Helium returns text only; its context window of 1,048,576 tokens is shared by input, thinking
and output.

`GeminiModel::new` logs a warning when the model is deprecated or retired in the catalog, naming
its replacement.

### Thinking

Gemini 3 models take a thinking level. `GeminiModel::with_thinking_config` applies a
`ThinkingConfig` to every request:

```rust
use adk_gemini::{ThinkingConfig, ThinkingLevel};
use adk_model::GeminiModel;

fn build(api_key: &str) -> adk_core::Result<GeminiModel> {
    Ok(GeminiModel::new(api_key, "gemini-3.8-flash")?.with_thinking_config(
        ThinkingConfig::new().with_thinking_level(ThinkingLevel::High).with_thoughts_included(true),
    ))
}
```

| Rule | Behaviour |
|------|-----------|
| Thought summaries | With `with_thoughts_included(true)`, they arrive as `Part::Thinking` |
| Thought signatures | `thoughtSignature` values are kept on the parts that carry them and sent back on later turns |
| `thinking_budget` | The token-budget control of earlier models; `ThinkingConfig::validate` rejects a config that sets it together with `thinking_level` |
| `gemini-3.6-flash`, `gemini-3.7-flash`, `gemini-3.8-flash` | A request with `temperature`, `top_p`, or `top_k` fails with `model.gemini.sampling_unsupported`, and a `thinking_budget` with `model.gemini.thinking_budget_unsupported` (`InvalidInput`), before anything is sent |
| `ThinkingLevel::XHigh` | The deepest level, for `gemini-helium`, `gemini-4-neon` and `gemini-4-hydrogen`; `adk_core::Effort` has no level above `High`, so it is set through `ThinkingConfig::with_thinking_level` |

### Request options

`GeminiModel` reads `RequestOptions` from `extensions["adk"]` on the `generateContent` and
Interactions transports. A `function_calling_config` that a tool declares through
`x-adk-gemini-tool-config` wins over the request's tool choice.

| `RequestOptions` | `generateContent` | Interactions |
|------------------|-------------------|--------------|
| `effort` | `thinkingLevel`, in place of `GenerateContentConfig::effort`; checked against the model's [capability row](#model-capabilities): the nearest level under `EffortPolicy::Clamp`, `model.gemini.effort_unsupported` under `EffortPolicy::Refuse` | `thinking_level`, under the same rule |
| `tool_choice` | `toolConfig.function_calling_config.mode`: `Auto` → `AUTO`, `None` and an empty `Only` → `NONE`, `Required` → `ANY`; `Only` with names fails with `model.gemini.tool_choice_unsupported`, since `ANY` with `allowed_function_names` forces a call on every turn — declare only the tools the model may call | `generation_config.tool_choice`: `Auto`, `None` and an empty `Only`, `Required` → `any`; `Only` with names fails with `model.gemini.tool_choice_unsupported` |
| `service_tier` | Not sent: `Auto` and `Standard` run at the standard tier, and any other tier fails with `model.gemini.service_tier_unsupported` before sending | `service_tier`: `Standard`, `Flex` or `Priority`; `Auto` sends none; any other tier fails with `model.gemini.service_tier_unsupported`. The tier served is not read back, so the receipt prices the standard tier |
| `cache`, `end_user`, `compaction` | Not sent, with a `debug` log; Gemini has no end-user field, and caches implicitly (`GenerateContentConfig::cached_content` names an explicit cache) | Not sent, with a `debug` log |

### Failed, Blocked, and Unfinished Responses

`GeminiModel` reports every Gemini response that does not end normally, on the
`generateContent` and `streamGenerateContent` paths alike:

| Response | Result |
|----------|--------|
| An `error` object in a successful body or stream event | An `AdkError` categorized by the object's `code` or `status` (`UNAVAILABLE` → `Unavailable`, `RESOURCE_EXHAUSTED` → `RateLimited`); `details.metadata["provider_error_code"]` holds the code, and `details.upstream_status_code` stays unset because the HTTP status was a success |
| A stream that ends before any chunk carries `finishReason` | `model.gemini.unfinished_stream`, `Unavailable` (retryable) |
| A prompt blocked through `promptFeedback.blockReason` | A final response with `FinishReason::Safety`, `error_code` set to the block reason (for example `PROHIBITED_CONTENT`), and no content; `LlmAgent` ends the run with `model.provider_error` |
| `finishReason` `SAFETY`, `BLOCKLIST`, `PROHIBITED_CONTENT`, `SPII`, `IMAGE_SAFETY`, or `MODEL_ARMOR` | `FinishReason::Safety` |
| `finishReason` `RECITATION` | `FinishReason::Recitation` |
| `finishReason` `MALFORMED_FUNCTION_CALL` or `UNEXPECTED_TOOL_CALL` | `FinishReason::MalformedToolCall`; `LlmAgent` ends the run with `model.malformed_tool_call` |
| `finishReason` `CONTINUATION` (a long-decode hop reached the per-request cap; ADK sends no continuation request) | `FinishReason::MaxTokens` |
| `finishReason` `LANGUAGE`, `TOO_MANY_TOOL_CALLS`, `MISSING_THOUGHT_SIGNATURE`, `MALFORMED_RESPONSE`, `OTHER`, or a value this version does not know | `FinishReason::Other` |

HTTP failures take their category from the status: 500, 502, and the other 5xx statuses are
`Unavailable` and 504 is `Timeout`, all retried; 403 is `Forbidden`.

`examples/gemini_ws_outcomes` runs each case against a scripted local upstream:

```bash
cargo run --manifest-path examples/gemini_ws_outcomes/Cargo.toml
```

---

## OpenAI

`OpenAIClient` calls Chat Completions. [`OpenAIResponsesClient`](./openai-responses.md) calls
the Responses API directly, for reasoning summaries, built-in tools, and server-side state.
[OpenAI GPT-6](./openai-gpt6.md) compares the GPT-6 models and covers migration from GPT-5.6.

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("OPENAI_API_KEY")?;
    let model = OpenAIClient::new(OpenAIConfig::new(&api_key, "gpt-6.2-sol"))?;

    let agent = LlmAgentBuilder::new("openai_assistant")
        .description("OpenAI-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

### Tool Calls on GPT-5.6 and Later

OpenAI's Chat Completions endpoint rejects function tools on GPT-5.6 and later models
(`gpt-5.6-terra`, `gpt-5.6-luna`, `gpt-5.6-sol`, `gpt-6-*`) unless reasoning is disabled,
with HTTP 400 `Function tools with reasoning_effort are not supported`. `OpenAIClient`
handles this per request:

| Request | Endpoint |
|---------|----------|
| Declares tools, model GPT-5.6 or later, reasoning not `none` | Responses API (`/responses`) with the same key, organization, project, base URL, reasoning effort, retry policy, and timeouts; `store: false` |
| No tools | Chat Completions |
| Model before GPT-5.6, reasoning effort `None` on the client and no `effort` on the request, or `"reasoning_effort": "none"` in the request's `openai` extension | Chat Completions |
| Client built with `OpenAIClient::compatible` | Chat Completions |

### Structured Output (JSON Schema)

`output_schema` on an agent becomes a strict JSON schema: `response_format` on Chat
Completions, and `text.format` on the Responses API, which also carries every tool-carrying
GPT-5.6 request from `OpenAIClient`:

```rust
use adk_rust::prelude::*;
use serde_json::json;
use std::sync::Arc;

fn build(api_key: &str) -> anyhow::Result<LlmAgent> {
    let model = OpenAIClient::new(OpenAIConfig::new(api_key, "gpt-6.1-sol"))?;

    Ok(LlmAgentBuilder::new("data_extractor")
        .model(Arc::new(model))
        .instruction("Extract person information from the text.")
        .output_schema(json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "age": { "type": "number" },
                "metadata": {
                    "type": "object",
                    "properties": { "source": { "type": "string" } },
                    "required": ["source"],
                    "additionalProperties": false
                }
            },
            "required": ["name", "age", "metadata"],
            "additionalProperties": false
        }))
        .build()?)
}
```

Strict mode requires `additionalProperties: false` on every object, nested objects included.

When the model declines a request, Chat Completions sends the refusal in `message.refusal`
(streamed as `delta.refusal`) with `content: null`. `OpenAIClient`, `OpenAICompatible` and
its presets, `AzureOpenAIClient`, OpenCode Chat, and `OpenRouterClient` return the refusal as
the response's text and finish it with `FinishReason::Refusal`, without an `error_code`.
`LlmAgent` emits that event, so the session keeps the refusal, and then ends the run with
`model.refusal` (`ErrorCategory::Forbidden`), the same outcome as an Anthropic refusal; see
[finish reasons](../events/events.md).

### Reasoning Effort

```rust
use adk_model::openai::{OpenAIClient, OpenAIConfig, OpenAIReasoningEffort};

fn build(api_key: &str) -> Result<OpenAIClient, adk_core::AdkError> {
    OpenAIClient::new_with_reasoning_effort(
        OpenAIConfig::new(api_key, "gpt-6.1-sol"),
        OpenAIReasoningEffort::XHigh,
    )
}
```

`OpenAIReasoningEffort` has `None`, `Minimal`, `Low`, `Medium`, `High`, `XHigh`, and `Max`;
availability depends on the model. Chat Completions has no `max`:
`OpenAIClient::new_with_reasoning_effort` rejects `Max` with
`model.openai.reasoning_effort_unsupported`, so use `OpenAIResponsesClient` for it. The
three-value `ReasoningEffort` (`Low`, `Medium`, `High`), set with
`OpenAIConfig::with_reasoning_effort`, remains for compatibility.

### OpenAI-Compatible Endpoints

`OpenAIConfig::compatible` points `OpenAIClient` at another Chat Completions server, such as
Ollama's `/v1`, vLLM, or LM Studio:

```rust
use adk_model::openai::{OpenAIClient, OpenAIConfig};

fn build() -> Result<OpenAIClient, adk_core::AdkError> {
    // Ollama ignores the API key.
    OpenAIClient::new(OpenAIConfig::compatible("not-needed", "http://localhost:11434/v1", "qwen3.5"))
}
```

`OpenAICompatible` with an `OpenAICompatibleConfig` preset (`fireworks`, `together`,
`mistral`, `perplexity`, `cerebras`, `sambanova`, `xai`, `minimax`, `gemini`,
`orcarouter`, `api_route`, and others) sets the base URL and provider name. Structured output needs
support on the server.

#### Reasoning History

Reasoning replay is disabled by default, except for provider `mistral` (see
[Mistral AI](#mistral-ai)). `Part::Thinking` stays separate from visible message text regardless
of the replay setting.

| Client setting | Assistant history field |
|---|---|
| Default or `with_reasoning_replay(false)` | None |
| `with_reasoning_replay(true)` | `reasoning_content` |
| `with_reasoning_replay_field(ReasoningReplayField::Reasoning)` | `reasoning` |
| `with_reasoning_replay_field(ReasoningReplayField::ContentChunks)`, the default for provider `mistral` | `content`, as a list of `thinking` chunks, each with its signature, followed by a `text` chunk |

```rust
use adk_model::{OpenAICompatible, OpenAICompatibleConfig, ReasoningReplayField};

fn build() -> Result<OpenAICompatible, adk_core::AdkError> {
    let config = OpenAICompatibleConfig::new("key", "model").with_base_url("http://localhost:8000/v1");
    // For vLLM endpoints that accept `reasoning`.
    Ok(OpenAICompatible::new(config)?
        .with_reasoning_replay(true)
        .with_reasoning_replay_field(ReasoningReplayField::Reasoning))
}
```

The last reasoning-replay builder call determines the setting. Enable replay only for
endpoints that accept the chosen field. This setting controls history serialization, not
thinking generation. Standard OpenAI and Azure Chat Completions omit both fields by default.

#### Gemini Through the OpenAI-Compatible Endpoint

`OpenAICompatibleConfig::gemini` targets
`https://generativelanguage.googleapis.com/v1beta/openai` with a Gemini API key:

```rust
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

fn build() -> anyhow::Result<OpenAICompatible> {
    let api_key = std::env::var("GEMINI_API_KEY")?;
    Ok(OpenAICompatible::new(OpenAICompatibleConfig::gemini(api_key, "gemini-helium"))?)
}
```

As on `GeminiModel`, a request to `gemini-3.6-flash`, `gemini-3.7-flash`, `gemini-3.8-flash`,
`gemini-helium` or a Gemini 4 model that sets `temperature`, `top_p` or `top_k` fails with
`model.gemini.sampling_unsupported` before it is sent.

Every key of a request's `extensions["openai"]` object is written into the request body as is,
so Gemini-specific options such as `{"extra_body": {"google": {"thinking_config": {...}}}}`
reach the endpoint. Use [`GeminiModel`](#gemini) for server-side tools, the Interactions API,
and native `ThinkingConfig`.

```bash
# Chat, reasoning effort, extra_body thinking, streaming, function calling, structured output.
cargo run -p adk-model --features openai --example gemini_openai_compat

# The same client driving an LlmAgent in a Runner.
cargo run -p adk-agent --example gemini_openai_compat_agent
```

#### OrcaRouter

`OpenAICompatibleConfig::orcarouter` targets `https://api.orcarouter.ai/v1`. Model IDs carry a
vendor prefix (`openai/gpt-5.6-terra`, `anthropic/claude-sonnet-5-5`), so changing the model
string switches the upstream vendor:

```rust
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

fn build() -> anyhow::Result<OpenAICompatible> {
    let api_key = std::env::var("ORCAROUTER_API_KEY")?;
    Ok(OpenAICompatible::new(OpenAICompatibleConfig::orcarouter(api_key, "openai/gpt-5.6-terra"))?)
}
```

```bash
# Chat, tool calling, and a second vendor on the same client (requires ORCAROUTER_API_KEY).
cargo run --manifest-path examples/orcarouter/Cargo.toml
```

#### API Route

`OpenAICompatibleConfig::api_route` targets `https://global.api-route.com/v1`, a gateway that
serves several vendors' models behind one key. `GET /v1/models` lists the model IDs the key can
use; tool calling, streaming and image input depend on the model chosen:

```rust
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

fn build() -> anyhow::Result<OpenAICompatible> {
    let api_key = std::env::var("API_ROUTE_API_KEY")?;
    Ok(OpenAICompatible::new(OpenAICompatibleConfig::api_route(api_key, "gpt-6.1-sol"))?)
}
```

#### Mistral AI

`OpenAICompatibleConfig::mistral` targets Mistral's native Chat Completions endpoint,
`https://api.mistral.ai/v1`, whose request schema refuses fields it does not define. A client
whose provider name is `mistral` follows that schema:

| Request or reply | Provider `mistral` | Other compatible providers |
|---|---|---|
| `max_output_tokens` | `max_tokens` | `max_completion_tokens` |
| `seed` | `random_seed` | `seed` |
| Streamed request | No `stream_options`; usage arrives on the final chunk | `stream_options: {"include_usage": true}` |
| Reasoning in history | `thinking` chunks in the assistant `content`, replayed by default | Not replayed unless enabled |

While a model reasons, Mistral returns `content` as a list of `thinking` and `text` chunks, in a
reply and in stream deltas. Each `thinking` chunk becomes a `Part::Thinking` with its signature,
and `text` chunks become the reply text, in the order they arrive. Every compatible provider
reads list-shaped `content` this way; a provider that returns a string is read as before.

Mistral Large 4 (`mistral-large-4`, `mistral-large-4-0`, `mistral-large-latest`,
`mistral-large`) always reasons and takes reasoning effort `low`, `medium` or `high`, and
answers `none`, `minimal`, `xhigh` and `max` with HTTP 400: the client sends the nearest of its
levels (`low` for `none` and `minimal`, `high` for `xhigh` and `max`), or under
`EffortPolicy::Refuse` fails before sending with `model.mistral.effort_unsupported`. Mistral Small 4 (`mistral-small-2603`,
`mistral-small-latest`) and Medium 3.5 take `none` and `high`. A request's effort
(`RequestOptions::effort`, else `GenerateContentConfig::effort`) reaches each of them without a
client-level setting, checked against the model's [capability row](#model-capabilities) under the
request's `EffortPolicy`. Mistral 5 documents no levels, so a request's effort is not sent to it.

The neutral request options map onto Mistral's fields; `extensions["openai"]` is merged last
and still wins:

| Request option | Mistral field |
|----------------|---------------|
| `ServiceTier::Auto`, `Standard`, `Priority` | `service_tier`: `auto`, `standard_only`, `priority`; other tiers fail with `model.mistral.service_tier_unsupported`. Mistral's `fast` tier has no neutral tier: `ServiceTier::Ultrafast` is refused, and `extensions["openai"]["service_tier"] = "fast"` sends it |
| `CachePolicy::key` | `prompt_cache_key` |
| Tier served, `usage.service_tier` | The response's `ProviderEcho`, so the receipt's `tier_served` and the price follow it: Priority Tier at 1.75× on the Mistral rate card |

Priority Tier needs an account entitlement. Mistral's other request fields, such as
`watermarking: true`, `guardrails` and `safe_prompt`, are sent through
`extensions["openai"]`. Mistral's Responses endpoint (Public Preview) is reachable through
`OpenAIResponsesClient` with `with_base_url("https://api.mistral.ai/v1")` and
`with_open_responses_mode(true)`; no Mistral key was available to test that path.

| Model | Catalog | Price per million tokens (cached) |
|-------|---------|-----------------------------------|
| `mistral-large-latest` (`MISTRAL_DEFAULT`), `mistral-large-4`, `mistral-large-4-0`, `mistral-large` | Active, flagship | $0.70 / $2.10 ($0.07) |
| `mistral-small-latest`, `mistral-small-2603` | Active, economy | $0.15 / $0.60 ($0.015) |
| `mistral-5-flash`, `mistral-5-0-flash` | Preview, balanced; 1M context, 256K output | $0.21 / $0.60 ($0.025) |
| `mistral-5-nano`, `mistral-5-0-nano` | Preview, economy; 1M context, 256K output | $0.105 / $0.30 ($0.0125) |
| `codestral-2508`, `codestral-latest` | Retired; Mistral shuts Codestral 25.08 down on 2026-12-31; replacement `mistral-small-latest` | Unpriced |

A client whose provider name is `mistral` refuses a retired ID before sending, with
`model.catalog.retired_model` and the catalog's replacement in the message:
`codestral-latest` fails with "use 'mistral-small-latest' instead". Deprecated IDs, such as
`mistral-medium-3-5`, are still sent.

```rust
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

fn build() -> anyhow::Result<OpenAICompatible> {
    let api_key = std::env::var("MISTRAL_API_KEY")?;
    let config = OpenAICompatibleConfig::mistral(api_key, "mistral-large-latest");
    // Thinking is replayed by default, as Mistral asks; this sends answer text only.
    Ok(OpenAICompatible::new(config)?.with_reasoning_replay(false))
}
```

### Models

| Model | Catalog role |
|-------|--------------|
| `gpt-6.2-sol` | Default, balanced |
| `gpt-6.3-astra` | Flagship |
| `gpt-6.2-astra` | Flagship |
| `gpt-6.1-sol` | Balanced |
| `gpt-6-astra` | Flagship |
| `gpt-6.1-terra` | Balanced |
| `gpt-6-sol` | Balanced |
| `gpt-6-luna` | Economy |
| `gpt-6-cyber` | Flagship; Daybreak programme only, with `access_programs.cyber` |
| `gpt-5.6-terra` | Balanced |
| `gpt-5.6-sol` | Flagship |
| `gpt-5.6-luna` | Economy |

`gpt-5`, `gpt-5-mini`, `gpt-5-nano`, `gpt-5-pro`, `o3` and `o3-pro` shut down on 2026-12-11 and
are retired; `gpt-4.1`, `gpt-4.1-mini`, `gpt-4o` and `gpt-4o-mini` shut down on 2027-01-14;
`gpt-4.1-nano`, `o4-mini`, `o3-mini` and `o1` were retired on 2026-10-23. `adk_model::catalog`
lists the replacement for each.

The catalog keys OpenAI's other endpoints as providers of their own:

| Provider | Default | Other entries |
|----------|---------|---------------|
| `openai-realtime` | `gpt-realtime-2.1` | `gpt-realtime-2.1-mini`; `gpt-realtime-2` deprecated to 2027-06-01, `gpt-realtime` and `gpt-realtime-mini` to 2027-01-20 |
| `openai-live` | `gpt-live-1.2` | `gpt-live-1.1`, the model with documented US and EU data residency; `gpt-live-1` deprecated to 2027-06-01 |
| `openai-decisions` | `gpt-6-luna` | — |

### OpenAI Decisions

`OpenAIDecisionModel` (feature `openai`) is a [`DecisionModel`](../core/core.md#decision-models)
over OpenAI's Decisions API, `POST /v1/decisions`, whose one model is `gpt-6-luna`. It answers
up to 400 questions about one input in a single call that bills input tokens only.

```rust
use adk_core::{
    AnswerStatus, DecisionModel, DecisionOptions, DecisionRequest, EndUser, NamedQuestion, Part,
    QuestionKind,
};
use adk_model::OpenAIDecisionModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = OpenAIDecisionModel::new(std::env::var("OPENAI_API_KEY")?)?;
    let request = DecisionRequest::new("gpt-6-luna")
        .with_instruction(Part::text_part("Answer about the support ticket."))
        .with_state(Part::text_part("The package arrived with a broken screen."))
        .with_question(NamedQuestion::new(
            "damaged",
            "Does the customer report a damaged item?",
            QuestionKind::binary(),
        ))
        .with_question(NamedQuestion::new(
            "route",
            "Which queue?",
            QuestionKind::described_choice([
                ("billing", ""),
                ("technical", "device faults"),
                ("other", ""),
            ]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent?",
            QuestionKind::score(["low", "medium", "high"]),
        ))
        .with_options(
            DecisionOptions::new()
                .with_cache_key("ticket-triage")
                .with_end_user(EndUser::hashed(b"application salt", "user-42")),
        );

    let response = model.decide(request).await?;
    for answer in &response.answers {
        match &answer.status {
            AnswerStatus::Refused { reason, .. } => println!("{}: refused ({reason})", answer.name),
            status => println!("{}: {:?}", answer.name, status.answer()),
        }
    }
    println!("{:?} micro-USD, request {:?}", response.receipt.cost_micro_usd, response.receipt.request_id);
    Ok(())
}
```

| Neutral request | Sent as |
|-----------------|---------|
| `instructions` | a `developer` message of `input_text` parts |
| `state` | a `user` message of `input_text` and `input_image` parts; text alone, with no instructions, is the `input` string |
| `Binary` | a `predicate` question; the true and false descriptions are appended to its `instructions` |
| `Choice` | a `choice` question with `choices` of `{value, description?}`, text or boolean |
| `Score` | a `score` question with `levels` of `{label, description?}`, lowest first |
| `Extension` for `openai` or `openai-decisions` | the body as given, with `name` set; an extension question for another provider is not sent and is answered `Unavailable` |
| `cache_key`, `end_user` | `prompt_cache_key` (at most 64 characters), `safety_identifier` (at most 128) |
| `extensions["openai"]`, `extensions["openai-decisions"]` | merged into the body after the neutral options, so they win; they may not set `model`, `input` or `questions` (`model.openai_decisions.invalid_extension`) |
| `priority` | not sent: the Decisions API documents no priority tier |

| Response | Read as |
|----------|---------|
| `predicate` answer | `Answer::Binary`, confidence `max(p, 1 - p)` (`MaxProbability`) |
| `choice`, `score` answers | `Answer::Choice` and `Answer::Score` in request order, matched by `value` (a score by `label`, else its level index); the provider's `confidence` as `ProviderDefined` |
| `refusal` answer | `AnswerStatus::Refused`; the other questions keep their answers |
| `model`, `usage`, `x-request-id` | the receipt's served model, usage (cache reads, and cache writes from `cache_write_tokens`) and request id; its cost comes from the `openai-decisions` rate card |

| Rule | Behaviour |
|------|-----------|
| Profile | 400 questions, 255 options, 10 score levels, images, per-question refusal, `Readout::Native`, caches |
| Input checked before sending | audio, video, documents, files, function calls and thinking fail with `decision.profile`; an image is sent inline as a base64 data URL or by its `http`, `https` or `data` URL, never by file id |
| Metering | the call runs under the current `ModelCallScope`: the spend hold covers the request's input-token bound at the card's highest input rate (an image sent by URL leaves the call unpriced), and the cost is committed |
| A billed response that cannot be read | fails with `model.openai_decisions.parse` and the call's `UsageMetadata` attached; its cost is still committed |
| HTTP errors | `model.openai_decisions.api_error` with the upstream status, request id, provider code and `Retry-After`; an account out of credit is `model.openai_decisions.quota_exhausted` and is not retried |

### Gemini Decisions

`GeminiDecisionModel` (feature `gemini-decisions`) is the same `DecisionModel` over Gemini
Decisions on AI Studio and Google Cloud: 1,000 questions about text, images, audio, video and
documents, whole-request blocks as `DecisionOutcome::Blocked`, and Decision 2's spread-aware score
confidence. [Gemini Decisions](./gemini-decisions.md#as-a-decisionmodel) lists its mapping.

---

## Anthropic

See [Anthropic](./anthropic.md) for the `adk-anthropic` client, thinking, caching, and
gateways.

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("ANTHROPIC_API_KEY")?;
    let model = AnthropicClient::new(AnthropicConfig::new(&api_key, "claude-sonnet-5-5"))?;

    let agent = LlmAgentBuilder::new("anthropic_assistant")
        .description("Anthropic-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

### Request Defaults

| Setting | Default | Override |
|---------|---------|----------|
| `max_tokens` | 64,000 (`ANTHROPIC_DEFAULT_MAX_TOKENS`) for Claude 5, Opus 4.6 to 4.8 and Sonnet 4.6, raised to 128,000 at `xhigh` or `max` effort because thinking counts toward the cap; 32,000 for earlier Claude 4 model IDs; 4,096 for others (`adk_model::catalog::anthropic_default_max_tokens`) | `AnthropicConfig::with_max_tokens`, or `max_output_tokens` per request |
| Task budget | None, except at `Effort::XHigh` and `Effort::Max`, where the client sends half of `max_tokens` as `output_config.task_budget` (beta `task-budgets-2026-03-13`) on Opus 4.7 and later Opus models, Sonnet 5.5, Haiku 5.5, and Fable and Mythos 5 | `AnthropicConfig::with_task_budget`, `without_automatic_task_budget` |
| Request timeout | 10 minutes for a whole non-streaming request, such as an agent called through `AgentTool`, and for the response headers of a stream; connecting is capped at 60 seconds | `AnthropicConfig::with_request_timeout` |
| Streamed body | Fails after 10 minutes without data, so a model that thinks before it answers is not cut off | `AnthropicClient::with_timeouts` |
| Largest stream event | 8 MiB: a server tool's result, such as a fetched page, arrives whole in one event. A larger one fails the turn | `AnthropicClient::with_max_stream_event_bytes` |

Thinking counts toward `max_tokens`, and Claude 5 models think on every turn, so a small cap
ends turns with `max_tokens` before the answer.

#### Effort, the output cap and task budgets

`max_tokens` bounds thinking and the answer together, and the model cannot see it. A task
budget is the ceiling it can see: a countdown of its thinking, tool calls and output that it
paces itself against.

| Effort | Use it for | What the client sends when you set no cap or budget |
|--------|------------|------------------------------------------------------|
| `Low`, `Medium`, `High` | Most work; `High` is the level to start from on a hard task | `max_tokens` 64,000 |
| `XHigh` | The hardest long-running work, where a gain over `High` is measured | `max_tokens` 128,000 and a 64,000-token task budget |
| `Max` | Measuring a model's ceiling, or a task where time and tokens do not matter | `max_tokens` 128,000 and a 64,000-token task budget |

Neither level stops thinking for the cap's sake. One request to Claude Sonnet 5.5 on
2026-11-29, with `max_tokens` 128,000:

| Effort | Task budget | Duration | Output tokens (thinking) | Outcome |
|--------|-------------|----------|--------------------------|---------|
| `Max` | none | 17 min | 128,000 (128,000) | Stopped with `max_tokens`, no answer |
| `XHigh` | none | 18 min | 128,000 (121,527) | Answer cut off by `max_tokens` |
| `Max` | 64,000 | under 4 min | 27,640 (21,050) | Complete answer |

A run that still exhausts its cap before answering fails with `model.empty_response` and
finish reason `MaxTokens`.

> **Note:** a non-streaming request is bounded by the 10-minute request timeout, which a `Max`
> turn can exceed. Stream at `XHigh` and `Max`.

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, Effort, ThinkingMode};

fn main() -> Result<(), adk_core::AdkError> {
    let api_key = std::env::var("ANTHROPIC_API_KEY").unwrap_or_default();
    // A budget of your own replaces the automatic one, at any effort level.
    let config = AnthropicConfig::new(api_key, "claude-opus-5-5")
        .with_thinking_mode(ThinkingMode::Adaptive)
        .with_effort(Effort::XHigh)
        .with_task_budget(48_000);
    let _client = AnthropicClient::new(config)?;
    Ok(())
}
```

```rust
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};
use std::time::Duration;

fn build() -> Result<AnthropicClient, adk_core::AdkError> {
    let config = AnthropicConfig::new("sk-ant-xxx", "claude-opus-5-5")
        .with_max_tokens(64_000)
        .with_request_timeout(Duration::from_secs(1_800));
    AnthropicClient::new(config)
}
```

### Models

| Model | Catalog role |
|-------|--------------|
| `claude-sonnet-5-5` | Default, balanced |
| `claude-fable-5-2` | Flagship |
| `claude-mythos-5-2` | Flagship (verified organizations only) |
| `claude-opus-5-5` | Flagship |
| `claude-haiku-5-5` | Economy |
| `claude-fable-5-1`, `claude-mythos-5-1`, `claude-fable-5`, `claude-mythos-5` | Flagship |
| `claude-opus-5`, `claude-opus-4-8`, `claude-opus-4-7`, `claude-opus-4-6` | Flagship |
| `claude-sonnet-5`, `claude-sonnet-4-6` | Balanced |
| `claude-haiku-4-5` | Economy |

`claude-opus-4-5` is deprecated and retires on 2027-01-22; Claude Sonnet 4.5, Opus 4.1, Opus 4,
Sonnet 4 and the Claude 3 models are retired.

### Request options

`AnthropicClient` reads `RequestOptions` from `extensions["adk"]` on every Messages request and
token count. A request option wins over the client's `AnthropicConfig`; a request adapter runs
after both and can still change the body.

| `RequestOptions` | Messages field | Checks |
|------------------|----------------|--------|
| `effort` | `output_config.effort`, `low` to `max`, in place of `GenerateContentConfig::effort` and `AnthropicConfig::effort`; `xhigh` and `max` raise the default output cap and the automatic task budget as a configured effort does | Checked against the model's [capability row](#model-capabilities): the nearest level under `EffortPolicy::Clamp`, `model.anthropic.effort_unsupported` under `EffortPolicy::Refuse`. A model with no effort control (Claude Sonnet 4.5, Haiku 4.5 and earlier) ignores it with a debug log, or refuses it under `Refuse` |
| `tool_choice` | `Auto` sends nothing (the API's default); `None` and an empty `Only` send `{"type": "none"}`; `Required` sends `{"type": "any"}` | `Required` fails with `model.anthropic.tool_choice_unsupported` on `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-fable-5-2` and `claude-fable-5-1`, which return 400 for a forced choice, and on a request with no tool; `Only(names)` always fails, since the Messages API has no allowed-tools list |
| `service_tier` | `Priority` sends `speed: "fast"`; `Standard` sends no `speed`, whatever `AnthropicConfig::fast_mode` says; `Auto` keeps the client's setting | `Priority` fails with `model.anthropic.service_tier_unsupported` on a model without fast mode; `Batch` (use Message Batches), `Flex`, `Ultrafast` and `Scale` always fail |
| `cache.ttl` | `cache_control: {"type": "ephemeral", "ttl": "5m"}` for `Short` or `"1h"` for `Long`, at the top level and on every breakpoint, in place of `AnthropicConfig::prompt_cache_ttl` | Turns on automatic caching when `AnthropicConfig::prompt_caching` is off |
| `cache.breakpoints` | `cache_control` on the last block of the message a content became, or on the system prompt for a `system` content | An index past the contents fails with `model.anthropic.invalid_cache_breakpoint`; a content left out of the request takes none. Anthropic accepts at most four breakpoints per request |
| `cache.key`, `cache.diagnostics` | Not sent | Debug log |
| `end_user` | `metadata.user_id` | — |
| `compaction`, `model` | Not sent | Debug log; on-demand compaction is [native compaction](anthropic.md#on-demand-compaction) |

---

## DeepSeek

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    // `deepseek-flash`; `DeepSeekClient::reasoner` selects `deepseek-v4-pro` with thinking.
    let model = DeepSeekClient::chat(&api_key)?;

    let agent = LlmAgentBuilder::new("deepseek_assistant")
        .description("DeepSeek-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

### Models

| Model | Constructors |
|-------|--------------|
| `deepseek-flash` (default) | `DeepSeekClient::chat`, `DeepSeekClient::v4_flash` |
| `deepseek-v4-pro` | `DeepSeekClient::reasoner` (thinking on), `DeepSeekClient::v4_pro` (thinking on, effort `High`) |

DeepSeek retired `deepseek-chat` and `deepseek-reasoner` on 2026-07-24. The
`deepseek-v4-flash` model was retired on 2026-09-10; its name is still accepted and served by
`deepseek-flash`, and the catalog marks it deprecated.

### Thinking and effort

Both models think unless a request turns thinking off; the reasoning streams as
`Part::Thinking` as it arrives. DeepSeek's effort levels are `none`, `low`, `high` and `max`.

| Setting | Sent |
|---------|------|
| `DeepSeekClient::with_effort(DeepSeekEffort::None)` | `thinking: {"type": "disabled"}` on every call |
| `DeepSeekClient::with_effort(DeepSeekEffort::Low)` (or `High`, `Max`) | `thinking: {"type": "enabled"}` and that `reasoning_effort`; replaces the config's thinking mode and effort |
| `RequestOptions::effort`, else `GenerateContentConfig::effort` | That level for the call: `none` turns thinking off, `minimal` is sent as `low`, `medium` and `xhigh` as `high`. Under `EffortPolicy::Refuse` those three fail with `model.deepseek.effort_unsupported` before sending |
| Client or config with thinking disabled | No effort; a request's effort is ignored |

`max_tokens` counts thinking tokens. `DeepSeekConfig::v4_pro` and `DeepSeekConfig::reasoner` set
no cap, so the server default applies; a small `with_max_tokens` cap can end a call in
`FinishReason::MaxTokens` before any answer. `presence_penalty` and `frequency_penalty`, which
DeepSeek ignores, are not sent.

```rust
use adk_rust::model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekEffort};
use adk_rust::prelude::*;
use std::sync::Arc;

fn build() -> anyhow::Result<LlmAgent> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    let model = DeepSeekClient::new(DeepSeekConfig::v4_flash(api_key))?
        .with_effort(DeepSeekEffort::Low);
    Ok(LlmAgentBuilder::new("quick").model(Arc::new(model)).build()?)
}
```

### Images

`deepseek-flash` reads images in user, system and tool messages, so the images a tool returns
stay in its `tool` message. `deepseek-v4-pro` receives them in a user message after the tool
messages. Neither model accepts images in an assistant message.

### Files

`DeepSeekFiles` uploads, lists, retrieves and deletes files through `/files`, on the account
base URL even when `beta` or `strict_tools` sends chat to `/beta`. A
`Part::FileData` whose `file_uri` is a file ID (`file-…`) is sent by reference in the messages
that take images; any other `file_uri` is described in text, as before.

| Part | Sent as |
|------|---------|
| `mime_type` `image/*` | `{"type": "file", "file": {"file_id": …}}`, read by `deepseek-flash` only |
| Any other `mime_type` | `{"type": "file", "file_id": …}`, a document DeepSeek parsed on upload |

| Upload setting | Behaviour |
|----------------|-----------|
| `DeepSeekFilePurpose` | `user_data`, `text_recognition` or `rich_layout_recognition`, sent before the file as DeepSeek requires |
| `expires_after` | `expires_after[anchor]=created_at` and `expires_after[seconds]`; a lifetime outside one hour to thirty days fails with `model.deepseek.invalid_file_expiry` before sending |
| Timeouts | 600 seconds in total for an upload, 60 seconds for a list, retrieve or delete |
| Answer size | An answer over 16 MiB fails with `model.deepseek.response_too_large` instead of being read whole |

```rust
use std::time::Duration;

use adk_core::Content;
use adk_model::deepseek::{DeepSeekConfig, DeepSeekFilePurpose, DeepSeekFiles};

async fn ask_about(pdf: Vec<u8>, api_key: &str) -> adk_core::Result<Content> {
    let files = DeepSeekFiles::new(DeepSeekConfig::v4_flash(api_key))?;
    let stored = files
        .upload(
            pdf,
            "report.pdf",
            "application/pdf",
            DeepSeekFilePurpose::UserData,
            Some(Duration::from_secs(86_400)),
        )
        .await?;
    Ok(Content::new("user")
        .with_text("Summarise the report.")
        .with_file_uri("application/pdf", stored.id))
}
```

Documents are billed per page on upload, at most 20 document references and 8 MiB of parsed
text go in one request, and neither originals nor parsed output can be downloaded.

### Discovery and balance

| Method | Endpoint | Returns |
|--------|----------|---------|
| `DeepSeekClient::list_models` | `GET /models` | `DeepSeekModelInfo` per model: `context_window`, `max_output_tokens`, input and output modalities, `effort.supported_levels` and `default_level`, and `api_capabilities.anthropic_messages` (`system_prompt_update`, `tool_update`) |
| `DeepSeekClient::balance` | `GET /user/balance` | `DeepSeekBalance`: `is_available` and `balance_infos` (`currency`, `total_balance`, `granted_balance`, `topped_up_balance`, kept as decimal text) |

Both use the configured base URL, else `https://api.deepseek.com` in beta mode too, with a
60-second total timeout. `adk-model/tests/deepseek_discovery_tests.rs` checks the catalog's
limits and effort rows against a recorded `/models` answer.

### Computer use

DeepSeek has no computer-use tool in its API: `deepseek-flash` (V4.1-Flash-1214 and later)
operates a desktop through function tools whose actions the client carries out, and
`deepseek-v4-pro` is not trained for it. DeepSeek's `dsh_cua` MCP server, started as
`dsh --profile cua-mcp`, provides those tools on macOS 14 and later and Windows 11 x64 (not WSL).

```rust
use std::sync::Arc;

use adk_agent::{LlmAgent, LlmAgentBuilder};
use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig};
use adk_tool::McpToolset;
use adk_tool::mcp::rmcp::{ServiceExt, transport::TokioChildProcess};
use tokio::process::Command;

async fn desktop_agent(api_key: &str) -> Result<LlmAgent, Box<dyn std::error::Error>> {
    let mut command = Command::new("dsh");
    // The application approves each action, so the server asks for no consent of its own.
    command.args(["--profile", "cua-mcp"]).env("DSH_CUA_CONSENT", "allow");
    let client = ().serve(TokioChildProcess::new(command)?).await?;
    let agent = LlmAgentBuilder::new("desktop")
        .model(Arc::new(DeepSeekClient::new(DeepSeekConfig::v4_flash(api_key))?))
        .toolset(Arc::new(McpToolset::new(client).with_name("dsh_cua")))
        .require_tool_confirmation_for_all()
        .build()?;
    Ok(agent)
}
```

| Concern | Behaviour |
|---------|-----------|
| Consent | `DSH_CUA_CONSENT=elicit`, the server's default, asks per application through MCP elicitation, which needs an `AdkClientHandler` with an elicitation handler that answers it; `allow` runs unattended, so `require_tool_confirmation_for_all` (a `ToolConfirmationPolicy`) puts every action behind the application's approval |
| Screenshots | A tool result's images stay in its `tool` message, which `deepseek-flash` reads ([Images](#images)) |
| Parallel calls | `deepseek-flash` may return several calls in one turn; no API setting turns that off |
| Coordinates and actions | DeepSeek publishes no action schema, coordinate system or screenshot format; the MCP server's tool schemas define them |

### Failures after HTTP 200

| DeepSeek sends | `DeepSeekClient` returns |
|----------------|--------------------------|
| A body, or a stream's final chunk, carrying `error` | `model.deepseek.stream_error`; retryable `Unavailable` unless the error object's status, `code` or `type` names another category |
| `finish_reason: "insufficient_system_resource"` | `model.deepseek.insufficient_system_resource`, retryable `Unavailable` |
| `finish_reason: "aborted"` | The response with `FinishReason::Other` and `interrupted: true` |

Both errors carry the usage DeepSeek reported for the call (`AdkError::usage_metadata`), priced
from the catalog, so the run budget and the spend ledger count it.

### Structured output

`GenerateContentConfig::response_schema` turns on DeepSeek's JSON Output on Chat Completions:
`response_format: {"type": "json_object"}`, with the schema in a system message when the prompt
does not mention JSON. Chat Completions guarantees valid JSON, not the schema; when DeepSeek
cannot complete valid JSON it returns spaces with `finish_reason: "stop"`, and
`DeepSeekClient` fails that reply with `model.deepseek.blank_json_output`, a retryable
`Unavailable` that carries the billed usage.

DeepSeek's Responses endpoint enforces the schema itself. `OpenAIResponsesClient` (feature
`openai`) sends `response_schema` there as `text.format: {"type": "json_schema", "strict": true}`:

```rust
use adk_rust::model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};

fn build() -> anyhow::Result<OpenAIResponsesClient> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    Ok(OpenAIResponsesClient::new(
        OpenAIResponsesConfig::new(api_key, "deepseek-flash").with_base_url("https://api.deepseek.com"),
    )?)
}
```

### Request options

| Option | Set with | Sent |
|--------|----------|------|
| Safety check | `DeepSeekClient::with_safety_check(DeepSeekSafety::High)`, or `extensions["deepseek"]["safety_check"]` (`"low"`, `"high"` or the wire object) for one call | `safety_check: {"level": "high"}` |
| End user | `RequestOptions::end_user`, set by the application | `user_id`, 1 to 512 ASCII bytes; another identifier fails with `model.deepseek.invalid_user_id` |
| Tool choice | `RequestOptions::tool_choice`, or the wire form in `extensions["deepseek"]["tool_choice"]` | `auto`, `none`, `required`; `ToolChoice::Only` declares only the named tools and sends `auto`, since DeepSeek has no allowed-tools list, and an empty `Only` sends `none` with the tools kept |
| Service tier, cache policy, compaction | — | Not sent, with a `debug` log: DeepSeek serves one tier, caches prompt prefixes on its own, and has no compaction |
| Title | `extensions["deepseek"]["title"] = true` | `title: {"enabled": true}`; the title returns in `provider_metadata["deepseek"]["title"]` on non-streaming calls |

DeepSeek answers a forced tool choice — `required` or a named function — with HTTP 400 in
thinking mode, so the client refuses one before sending with
`model.deepseek.tool_choice_in_thinking_mode` unless the call turns thinking off (effort `none`).
`required` beside a hosted web tool acts as `auto`, so it is sent.
A reply the safety check blocks finishes with `FinishReason::Safety`, its `refusal` text in
`LlmResponse::error_message`; `completion_tokens_details.safety_tokens` stays in
`UsageMetadata::provider_usage`. An input the safety check rejects (HTTP 400
`Content Exists Risk`, billed at the cache-hit price) fails with a policy stop
(`AdkError::is_policy_stop`), carrying the usage when DeepSeek reports it, so neither a retry
nor `FallbackLlm` sends it again. With a safety check or a title, DeepSeek ignores `temperature`
and `top_p`, and a title adds up to five seconds.

```rust
use adk_rust::model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekSafety};
use adk_rust::prelude::*;
use std::sync::Arc;

fn build() -> anyhow::Result<LlmAgent> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    let model = DeepSeekClient::new(DeepSeekConfig::v4_flash(api_key))?
        .with_safety_check(DeepSeekSafety::High);
    Ok(LlmAgentBuilder::new("public_assistant").model(Arc::new(model)).build()?)
}
```

### Web search

On `deepseek-flash`, `DeepSeekClient` declares DeepSeek's hosted web tools on Chat Completions
([guide](https://api-docs.deepseek.com/guides/web_tools)): `DeepSeekHostedWebTool::web_search()`
sends `{"type": "deepseek_web_search"}`, and `DeepSeekHostedWebTool::read_url()` sends
`{"type": "deepseek_read_url"}`, which reads the first ten distinct URLs of the last user
message. DeepSeek runs both on its side.

| Response field | What the client returns |
|---|---|
| `message.server_tool_calls` | An `OpaqueItem` part (`provider` `deepseek`, `item_type` `server_tool_calls`), sent back unchanged on the assistant message of the next request, so each read page's `signature` restores it |
| `message.annotations` of type `url_citation` | `LlmResponse::citation_metadata`, offsets in characters |
| `usage.server_tool_use` | `UsageMetadata::builtin_tool_uses`: `web_search`, `web_fetch`, `image_search`; DeepSeek bills the tokens, not the calls |

The client refuses before sending what DeepSeek answers with HTTP 400, and a hosted tool on a
model that does not serve it:

| Code | Refused |
|---|---|
| `model.deepseek.duplicate_hosted_tool` | The same hosted tool declared twice |
| `model.deepseek.hosted_tool_option` | A hosted tool declared with any option, such as `allowed_domains`, `blocked_domains` or `user_location` |
| `model.deepseek.tool_choice_unsupported` | An `extensions["deepseek"]["tool_choice"]` naming a hosted tool |
| `model.deepseek.hosted_tool_unsupported` | A hosted tool on a model other than `deepseek-flash`, or a hosted type other than these two |

> **Note:** a streamed response carries no `server_tool_calls` or citations yet: DeepSeek
> documents them as arriving in the last chunk without the field they arrive in. Run with
> `StreamingMode::None` in `RunConfig` to keep the read pages in history.

```rust
use adk_rust::prelude::*;
use adk_rust::model::deepseek::{DeepSeekClient, DeepSeekConfig};
use adk_tool::DeepSeekHostedWebTool;
use std::sync::Arc;

fn build() -> anyhow::Result<LlmAgent> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    let model = DeepSeekClient::new(DeepSeekConfig::v4_flash(api_key))?;
    Ok(LlmAgentBuilder::new("researcher")
        .model(Arc::new(model))
        .tool(Arc::new(DeepSeekHostedWebTool::web_search()))
        .tool(Arc::new(DeepSeekHostedWebTool::read_url()))
        .build()?)
}
```

`DeepSeekClient` reports no search from `Llm::native_web_search()`, so the harness does not
attach the hosted tools. DeepSeek also runs web search on its other endpoints:

| Endpoint | Client | Tool | Models |
|---|---|---|---|
| Responses, `https://api.deepseek.com` ([guide](https://api-docs.deepseek.com/guides/responses_api)) | `OpenAIResponsesClient` (feature `openai`) | `DeepSeekWebSearchTool`, `{"type": "web_search"}` | `deepseek-v4-pro`; `deepseek-flash` ignores the tool |
| Anthropic-compatible, `https://api.deepseek.com/anthropic` ([guide](https://api-docs.deepseek.com/guides/anthropic_api)) | `AnthropicClient` (feature `anthropic`) | `WebSearchTool`, `web_search_20250305` | Both |
| Search API, `https://api.deepseek.com/v1/tools/search` ([guide](https://api-docs.deepseek.com/guides/search)) | `adk_harness::DeepSeekSearch` | The harness's governed `web_search` | Any model |

Neither endpoint documents a domain allowlist for the tool. Both clients report the search
from `Llm::native_web_search()`, which the harness reads to attach it by default.
`DeepSeekWebSearchTool` is a different tool from `DeepSeekHostedWebTool::web_search()`,
although both are named `deepseek_web_search`.

```rust
use adk_rust::prelude::*;
use adk_rust::model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use adk_tool::DeepSeekWebSearchTool;
use std::sync::Arc;

fn build() -> anyhow::Result<LlmAgent> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    let model = OpenAIResponsesClient::new(
        OpenAIResponsesConfig::new(api_key, "deepseek-v4-pro").with_base_url("https://api.deepseek.com"),
    )?;
    Ok(LlmAgentBuilder::new("researcher")
        .model(Arc::new(model))
        .tool(Arc::new(DeepSeekWebSearchTool::new()))
        .build()?)
}
```

---

## Groq

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("GROQ_API_KEY")?;
    let model = GroqClient::new(GroqConfig::gpt_oss_120b(&api_key))?;

    let agent = LlmAgentBuilder::new("groq_assistant")
        .description("Groq-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

### Models

| Model | Config |
|-------|--------|
| `openai/gpt-oss-120b` (default) | `GroqConfig::gpt_oss_120b(key)` |
| `openai/gpt-oss-20b` (faster, lower cost) | `GroqConfig::gpt_oss_20b(key)` |
| Any model Groq serves | `GroqConfig::new(key, model)` |

---

## Meta Muse

`MuseClient` calls the Meta Model API (`https://api.meta.ai/v1`) Chat Completions
endpoint, which is drop-in OpenAI-compatible. The key is read from `META_API_KEY`
(Meta also documents `MODEL_API_KEY`).

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("META_API_KEY")?;
    let model = MuseClient::new(MuseConfig::spark_1_3(&api_key))?;

    let agent = LlmAgentBuilder::new("muse_assistant")
        .description("Muse-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

### Models

| Model | Config |
|-------|--------|
| `muse-spark-1.3` (default, recommended for new work) | `MuseConfig::spark_1_3(key)` |
| `muse-spark-1.2` (previous version) | `MuseConfig::spark_1_2(key)` |
| `muse-spark-1.1` (original version) | `MuseConfig::spark_1_1(key)` |
| `muse-ember-1.1` (`MUSE_ECONOMY`, $0.07 / $0.35 per million tokens, 524,288 output tokens) | `MuseConfig::ember_1_1(key)` |
| Any model the API serves | `MuseConfig::new(key, model)` |

The catalog also lists `muse-image-2.0` ($0.01 per image), `muse-video-2.0`
(`MUSE_VIDEO_DEFAULT`, $0.08 per second of video generated or read) and
`muse-realtime-voice-1.0` (`MUSE_REALTIME_DEFAULT`, $0.02 per session minute), so a cost cap
prices them. Meta removed the `-contributor` checkpoints (`muse-spark-1.3-contributor`,
`muse-spark-1.2-contributor`) on 2026-12-16: the catalog marks them retired, so
`validate_model_selection` names `muse-spark-1.3` and `muse-spark-1.2` instead, and they carry
no price. Rate limits are 3,000 requests and 4,000,000 tokens per minute per team.
Spark reasoning counts toward `max_tokens`, so the client raises smaller output caps
to 1,024 (`MUSE_MIN_MAX_TOKENS`) instead of returning empty `length` responses, and
maps `GenerateContentConfig::effort` to the API's `reasoning_effort`.

Settings Meta's Chat Completions rejects fail with `model.unsupported_config` before any
request is sent: stop sequences, `frequency_penalty`, `presence_penalty`, `top_logprobs`, and
an `extensions["muse"]` `tool_choice` other than `"auto"`, and a built-in tool (web search, code
interpreter, computer use), which Meta offers on Responses only. `seed` is sent. A
`response_schema` with an optional property, at any depth, is sent with `strict: false`; its
`required` lists are sent as given.

### Beyond Chat Completions

| Client | Endpoint | Covers |
|--------|----------|--------|
| `MuseClient` | `/chat/completions` | Native image/audio/video/file parts, `response_format` from `response_schema`, `prompt_cache_key`, `prompt_cache_retention`, `parallel_tool_calls` and `tool_choice` (`"auto"` only) via `extensions["muse"]` |
| `MuseResponsesClient` | `/responses` (+get/delete/cancel/input_tokens) | Stateful turns: `previous_response_id`, `store`, `background` — the only cross-turn reasoning carrier |
| `MuseImagesClient` | `/images/generations`, `/images/edits` | `muse-image-1.0` and `muse-image-2.0` ($0.01/image) |
| `MuseVideosClient` | `/videos`, `/videos/{id}`, `/videos/{id}/content` | `muse-video-2.0` ($0.08 per second): create, poll, download |
| `MuseFilesClient` | `/files` CRUD + content | Uploads to 1GiB, referenced by `input_file` parts |
| `MuseAsrClient` | `/asr/transcribe` | `muse-voice-transcribe-1.0` ($0.18/hour, diarization) |
| `MuseRealtimeAsrClient` (`muse-realtime`) | `wss://…/asr/realtime` | Live `muse-voice-transcribe-1.0`: turns, partials, finals, speakers, progress |

`MuseImagesClient` and `MuseAsrClient` meter every call against the current run: the spend
hold covers the call before it is sent, and the images returned or the audio transcribed are
committed at the catalog's per-unit price. See
[Calls billed in units](../security/spend-ledger.md#calls-billed-in-units).

### Image 2 and Video 2

`MuseImagesClient::generate_image` and `edit_images` take an `ImageRequest` with Image 2's
fields; `generate` and `edit` keep taking `ImageOptions`. `MuseVideosClient` creates a Video 2
job, polls it and downloads the MP4.

| Request | Sent as | Refused before sending |
|---------|---------|------------------------|
| `ImageRequest::with_size(w, h)`, `with_auto_size` | `size`: `WxH` or `auto` | On `muse-image-2.0`, a size outside 1:4 to 4:1 or 262,144 to 4,608,000 pixels (`model.muse.invalid_image_size`) |
| `ImageRequest::with_n` | `n` | Outside 1 to 10 (`model.muse.invalid_image_request`) |
| `ImageRequest::with_output_format` | `output_format`: `webp`, `png`, `jpeg` | — |
| `ImageRequest::with_image` (edits) | `images: [{"image_url"} \| {"file_id"}]`, JSON | None, more than 10, or a video ID (`model.muse.invalid_image_request`) |
| `VideoRequest::with_reference_image`, `_video`, `_audio` | `reference_images` (up to 20), `reference_videos` (up to 5, also `{"video_id"}`), `reference_audios` (up to 5) | More, or a video ID outside the reference videos (`model.muse.invalid_video_request`) |
| `VideoRequest::with_duration` | `duration`: 4 to 30 seconds or `"auto"` | Outside 4 to 30 (`model.muse.invalid_video_request`) |
| `VideoRequest::with_ratio`, `with_moderation` | `ratio` (`16:9`, `4:3`, `1:1`, `3:4`, `9:16`, `21:9`, `auto`), `moderation` (`low`, `auto`) | — |
| `with_end_user` on either request | `safety_identifier` | Empty or over 64 characters (`model.muse.invalid_safety_identifier`) |

A video is billed on its requested duration: `create` holds and commits $0.08 per second (10
seconds when unset, 30 for `auto`); input video is billed by Meta at the same rate but is not
metered, since its length is not known before sending. `create` is sent once, never retried.
`wait` polls every 15 seconds (`with_poll_interval`; Meta asks for 10 to 20). A failed video
whose `error` carries `block_reasons` is a content-policy block: `MuseVideoError::to_adk_error`
returns `AdkError::policy_stop` (`model.policy_stop`, never retried) with the rules as its
policy and `details.metadata["blockReasons"]`; any other failure is `model.muse.video_failed`,
retryable when Meta says so. `generate` runs `create` and `wait`, and an error after the job
was accepted carries the creation's receipt in `details.metadata["receipts"]`, as does a
successful answer that cannot be read. Every Videos request has a 60-second total timeout,
ten minutes for a download; every Images request has a ten-minute total timeout.

```rust,ignore
use std::time::Duration;

use adk_model::catalog::MUSE_VIDEO_DEFAULT;
use adk_model::muse::{
    ImageRequest, MUSE_IMAGE_2_MODEL, MuseConfig, MuseImagesClient, MuseMediaReference,
    MuseVideosClient, VideoDuration, VideoRequest,
};

async fn storyboard(api_key: &str) -> adk_core::Result<Vec<u8>> {
    let images = MuseImagesClient::new(MuseConfig::new(api_key, MUSE_IMAGE_2_MODEL))?;
    let frame = images.generate_image(ImageRequest::new("a paper boat").with_size(1536, 1024)).await?;
    let _png = frame.data[0].bytes()?;

    let videos = MuseVideosClient::new(MuseConfig::new(api_key, MUSE_VIDEO_DEFAULT))?;
    let request = VideoRequest::new("@Image1 drifts down a rainy street")
        .with_reference_image(MuseMediaReference::file_id("file-boat"))
        .with_duration(VideoDuration::Seconds(4));
    let video = videos.generate(request, Duration::from_secs(600)).await?;
    videos.content(&video.id).await
}
```

Not covered yet: listing videos (`GET /v1/videos`, whose page shape the docs do not give),
`previous_video`, streamed image edits (`ImageEditStreamEvent`) and multipart multi-image edits.

### Realtime transcription

`MuseRealtimeAsrClient` (feature `muse-realtime`) transcribes live PCM16 mono audio over Meta's
realtime WebSocket; `adk_audio::MuseStt` (feature `muse` of `adk-audio`) wraps it and
`MuseAsrClient` as an `SttProvider`, with `TranscriptEvent`s (see
[Speech with adk-audio](../audio/speech.md)).

| Behaviour | Detail |
|-----------|--------|
| Handshake | One frame carries the key (`authorization.accessToken`), encoding, model, mode, partial mode, progress events, speaker-label emission when set, and hints; no audio is sent before the server's `sessionId` acknowledgement, within 10 s |
| Audio | Binary frames, held while more than the lead window (2 s by default; Meta allows 5 s) is ahead of the audio the server reports processed. Ogg Opus audio is measured by its pages' granule positions |
| No progress events | With `with_audio_progress(false)`, audio is held within the lead window of real time since the session started, and the session is billed for the larger of the audio reported processed and the audio sent |
| End | `endStream` when the audio ends; trailing events are read until close `1000` |
| Turns | A `transcript` belongs to the latest `speechStart`; `speechComplete` gives each turn's final text in `ENDPOINTING` and `DIARIZATION` mode |
| Close codes | `1008` → `InvalidInput`; `1011` → `Unavailable`, `model.muse.session_limit` when the 60-minute limit ended it; `1013` → `RateLimited`; no close frame → `model.muse.realtime_incomplete` |
| Reconnect | Never: Meta has no resume token, and a new session would bill the audio again |
| Spend | A full 60-minute session ($0.18) is held before the socket opens; the audio processed is committed in whole seconds when the session ends, and nothing when it ends before a transcript |
| Drop | Dropping the event stream stops sending, closes the socket and releases the audio |

| `RealtimeAsrOptions` | Handshake field | Values |
|----------------------|-----------------|--------|
| `with_encoding` | `audioEncoding` | `AsrEncoding::Pcm16Khz` (default), `Pcm24Khz`, `OggOpus` |
| `with_mode` | `mode` | `AsrMode::PushToTalk`, `Endpointing` (default), `Diarization` |
| `with_partial_mode` | `partialMode` | `AsrPartialMode::Cumulative` (default, each partial is the turn so far), `Delta` (each partial is the text added since the previous one) |
| `with_speaker_label_emission` | `speakerLabelEmissionMode` | `AsrSpeakerLabelEmission::Fast`, `Moderate`, `Slow`; not sent unless set |
| `with_audio_progress` | `emitAudioProgress` | `true` by default |
| `with_language_bias`, `with_keywords` | `languageBias`, `keywords` | BCP-47 languages; domain vocabulary |

```rust
use adk_model::muse::{AsrEvent, AsrMode, MuseConfig, MuseRealtimeAsrClient, RealtimeAsrOptions};
use futures::{Stream, StreamExt};

async fn live(
    api_key: &str,
    audio: impl Stream<Item = Vec<u8>> + Send + 'static,
) -> adk_core::Result<Vec<String>> {
    let asr = MuseRealtimeAsrClient::new(MuseConfig::new(api_key, "muse-voice-transcribe-1.0"))?
        .with_options(RealtimeAsrOptions::default().with_mode(AsrMode::Endpointing));
    let mut events = asr.transcribe(audio).await?;
    let mut turns = Vec::new();
    while let Some(event) = events.next().await {
        if let AsrEvent::SpeechComplete { text, .. } = event? {
            turns.push(text);
        }
    }
    Ok(turns)
}
```

### Responses mode

`MuseConfig::with_api(MuseApi::Responses)` drives `/responses` through the shared Open Responses
engine (`OpenAIResponsesClient` in open-responses mode at Meta's base URL), streamed or not, behind
the same `Llm` surface. Responses are attributed and priced as `muse`, and errors name `muse`.
Enable the `muse-responses` feature:

```toml
[dependencies]
adk-model = { version = "3.1.0", features = ["muse-responses"] }
```

```rust
use adk_core::GenerateContentConfig;
use adk_model::muse::{MuseApi, MuseClient, MuseConfig};
use serde_json::json;

fn responses_client(api_key: &str) -> adk_core::Result<(MuseClient, GenerateContentConfig)> {
    let client = MuseClient::new(MuseConfig::spark_1_3(api_key).with_api(MuseApi::Responses))?;
    let mut config = GenerateContentConfig::default();
    // Chain onto the previous turn so Spark's reasoning carries across turns.
    config.extensions.insert(
        "muse".to_string(),
        json!({ "previous_response_id": "resp_abc123", "store": true }),
    );
    Ok((client, config))
}
```

| `extensions["muse"]` key | Sent as |
|--------------------------|---------|
| `previous_response_id` | Chains onto a stored response |
| `store` | Persists the response server-side |
| `reasoning` | `effort` and `summary` |
| `include` | Extra output, such as `reasoning.encrypted_content` |
| `background` | Runs the response asynchronously (not streamed) |
| `prompt_cache_key`, `prompt_cache_retention` | Prompt-cache routing key, and retention `in_memory` or `24h` |
| `max_tool_calls`, `parallel_tool_calls` | Tool-call budget, and whether calls run in parallel |
| `safety_identifier` | A stable end-user identifier, at most 64 characters |

The neutral request options fill what `extensions["muse"]` leaves unset, on Chat Completions and
Responses alike:

| `RequestOptions` | Sent as |
|------------------|---------|
| `end_user` | `safety_identifier`; an identifier that is empty or over 64 characters fails with `model.muse.invalid_safety_identifier` before sending, and `EndUser::hashed` gives 64 hex characters |
| `cache.key` | `prompt_cache_key` |
| `cache.ttl` | `prompt_cache_retention`: `CacheTtl::Short` → `in_memory`, `CacheTtl::Long` → `24h` |
| `effort` | `reasoning_effort` on Chat Completions, `reasoning.effort` on Responses, checked against the model's capability row |
| `tool_choice` | `Auto` sends nothing; any other choice fails with `model.unsupported_config` before sending |
| `service_tier`, `compaction` | Not sent; Meta has no tier field and no compaction endpoint |

Settings the Meta Responses API rejects fail with `model.unsupported_config` before any request
is sent: `background` with streaming, `top_logprobs`, reasoning effort `none`,
`reasoning.encrypted_content` with `previous_response_id`, stop sequences, penalties, `seed`, and
a `tool_choice` other than `"auto"`. A `response_schema` reaches `text.format` under the same
strict rule as on Chat Completions.
Output caps under 1,024 tokens are raised to `MUSE_MIN_MAX_TOKENS`, as on Chat Completions. An
`extensions["openai"]` namespace is not sent to Meta.

A request's effort — `extensions["muse"]["reasoning"]["effort"]`, else `RequestOptions::effort`,
else `GenerateContentConfig::effort` — is checked against the model's
[capability row](#model-capabilities) under the request's `EffortPolicy`, on Chat Completions
and Responses alike. `max` reaches the Responses wire as `reasoning.effort: "max"` on Wonder,
Spark 1.3 and Ember; on Spark 1.2 and 1.1 it runs as `xhigh`, or fails with
`model.muse.effort_unsupported` under `EffortPolicy::Refuse`.

#### Built-in tools

Responses mode runs Meta's built-in tools; Chat Completions refuses them before sending. Each
tool is declared through its `x-adk-openai-tool` configuration, so the run's tool policy sees it.

| Tool | Declaration | Metered as | Fee in `PricingCatalog::standard()` |
|------|-------------|-----------|--------------------------------------|
| Web search | `{"type": "web_search"}` | `web_search`, one query per `web_search_call` item | $2.50 per 1,000 queries |
| Code interpreter | `{"type": "code_interpreter", "container": {"type": "auto"}}` | `code_execution`, one use per `code_interpreter_call` item | $0 until the pilot ends at 23:59 UTC on 2027-01-15 (`builtin_tool_fee_ends`), unpriced after it |
| Computer use | `adk_computer_use::OpenAIComputerTool` (`{"type": "computer"}`) | Tokens only; the client performs the actions | None |

Every Muse reasoning model's [capability row](#model-capabilities) marks `web_search`,
`code_execution` and `computer_use` as `Supported`. A spend hold covers web search only when the
request caps its built-in tool calls with `extensions["muse"]["max_tool_calls"]`; without the cap
the call cannot be bounded, so a cost cap refuses it. See
[Built-in tool uses and fees](#built-in-tool-uses-and-fees).

> **Note:** ADK has no client for Meta's Containers API yet; a file a `code_interpreter` call
> cites (`container_file_citation`) is fetched through that API directly.

`muse-wonder-1.0` (preview flagship, $4/$20/$0.20 cached per 1M) works through
`MuseConfig::wonder`. `sam-3.1` is catalogued for Responses-based segmentation;
there is no dedicated SAM client yet.

---

## OpenRouter

`OpenRouterClient` calls OpenRouter's native Chat Completions API by default, or its Responses
API with `OpenRouterApiMode::Responses`.

### Complete Example

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("OPENROUTER_API_KEY")?;
    let config = OpenRouterConfig::new(&api_key, "openai/gpt-5.6-luna")
        // Optional app attribution: `HTTP-Referer`, `X-OpenRouter-Title` and `X-Title`.
        .with_title("my-agent");
    let model = OpenRouterClient::new(config)?;

    let agent = LlmAgentBuilder::new("openrouter_assistant")
        .description("OpenRouter-powered assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

OpenRouter-specific request options — API mode, fallback `models`, `route`, provider
preferences, plugins, reasoning — travel in `GenerateContentConfig::extensions["openrouter"]`,
written with `OpenRouterRequestOptions::insert_into_config`:

```rust
use adk_core::GenerateContentConfig;
use adk_model::openrouter::{OpenRouterApiMode, OpenRouterRequestOptions};

fn config() -> adk_core::Result<GenerateContentConfig> {
    let mut config = GenerateContentConfig::default();
    OpenRouterRequestOptions::default()
        .with_api_mode(OpenRouterApiMode::Responses)
        .with_models(vec!["openai/gpt-5.6-luna".to_string(), "qwen/qwen3.7-max".to_string()])
        .insert_into_config(&mut config)?;
    Ok(config)
}
```

An error OpenRouter relays from an upstream provider carries the generic message "Provider
returned error"; the `AdkError` message appends the provider name and its explanation, cut
to 512 bytes. A response that ends in an unfinished or unnamed tool call fails the turn with
`model.openrouter.invalid_tool_call`, and a Responses API reply that is `failed`,
`cancelled`, or `incomplete` for a reason other than the output limit or a content filter
fails it too. Each such error carries the usage
and cost OpenRouter reported for the response (`AdkError::usage_metadata`), so run budgets
and the spend ledger count what OpenRouter billed. `adk-model/examples/openrouter_chat.rs`, `openrouter_responses.rs`,
`openrouter_discovery.rs`, and `openrouter_adapter.rs` cover each API.

---

## Usage Attribution and Cost

Every `adk-model` provider sets `LlmResponse::provider` and `LlmResponse::model`
— the model version the provider reports when it reports one, otherwise the
configured identifier — and fills `UsageMetadata::cost` in USD when the provider
did not report a cost itself. Rates come from `adk_model::pricing::PricingCatalog`,
which consolidates the Gemini, OpenAI and Anthropic pricing modules and adds
DeepSeek, Groq, xAI and Mistral list prices. Each vendor table cites the
published price page and the date it was read; `PricingCatalog::version()`
returns that verification date (`PRICING_EFFECTIVE_DATE`).

| Rule | Behaviour |
|------|-----------|
| Cached tokens | `prompt_token_count` includes cache reads and writes; each prompt token is billed once, at the uncached, cache-read or cache-write rate |
| Anthropic cache writes | The 1-hour share of `cache_creation_input_tokens` bills at the 1-hour rate, the rest at the 5-minute rate |
| OpenAI cache writes | `input_tokens_details.cache_write_tokens` bills at the write rate: the `ttl_12h_tokens` share at 2.5× input, the rest (30 minutes) at 1.25× input on the GPT-6 family |
| Long context | Gemini Pro models (over 200K), OpenAI GPT-6, GPT-5.6, GPT-5.5 and GPT-5.4 (over 272K), Claude Haiku 5.5 (over 100K) and Muse Ember (over 200K) switch the whole request to the long-context rates |
| Service tier | Models with a rate card are priced at the tier the provider reports serving (OpenAI `service_tier`, Anthropic `usage.speed`); see [Rate cards](#rate-cards) |
| Dated aliases | `gpt-4.1-2025-04-14`, `gpt-6.3-astra-2026-12-11`, `claude-sonnet-4-5-20250929`, `claude-sonnet-4-5@20250929` and `us.anthropic.claude-sonnet-4-5-20250929-v1:0` resolve to the listed model |
| Billing provider | A vendor's list price applies only to providers that bill it at that price; an OpenAI model name served by another gateway stays unpriced |
| Gemini | `gemini-3.7-flash` is deprecated and its requests are reported as `gemini-3.8-flash`; both are priced at the Gemini 3.8 Flash rates, which change on 2027-01-01. Gemini 4 Carbon and Argon rates change on 2026-12-01 |
| DeepSeek | `deepseek-flash` (and the legacy `deepseek-v4-flash` and `deepseek-v4-flash-vision-exp` names, billed at the Flash price) and `deepseek-v4-pro` at peak rates during 01:00–04:00 and 06:00–10:00 UTC on weekdays, half price otherwise; Chinese public holidays bill at peak; `deepseek-chat` and `deepseek-reasoner` are unpriced |
| Groq | GPT-OSS and Qwen models at Groq's published rates; models Groq prices only on request (Llama, MiniMax) stay unpriced |
| xAI | Grok models, with the whole request at the long-context rate once the prompt reaches 200K tokens |
| Mistral | Current models, Mistral 5 Flash and Nano in Public Preview, and the aliases the model pages list, with `mistral-large-latest` and `mistral-large` at the Mistral Large 4 rate; the GLM and DeepSeek models Mistral hosts at Mistral's rates; retired dated ids stay unpriced |
| Ollama | Local models cost zero; `*cloud*` models stay unpriced |
| OpenCode | Responses are attributed to `opencode` / `opencode-go` and stay unpriced |
| Unknown models | `cost` stays `None`, which means unknown, never free |

```rust
use adk_core::UsageMetadata;
use adk_model::pricing::{PRICING_EFFECTIVE_DATE, PricingCatalog};

fn main() {
    let usage = UsageMetadata {
        prompt_token_count: 1_000_000,
        candidates_token_count: 200_000,
        cache_read_input_token_count: Some(400_000),
        ..Default::default()
    };
    let catalog = PricingCatalog::standard();
    let cost = catalog.cost_usd(Some("gemini"), "gemini-3.5-flash-lite", &usage);
    // 600K × $0.30 + 400K × $0.03 + 200K × $2.50 per million tokens.
    assert!((cost.unwrap() - 0.692).abs() < 1e-9);
    assert_eq!(catalog.version(), PRICING_EFFECTIVE_DATE);
}
```

### Rate cards

A `RateCard` prices a model beyond its standard rates: service tiers as multipliers keyed by the
tier served, the long-context band, cache writes by TTL, background-window discounts, the
regional-processing uplift and per-minute session prices. `PricingCatalog::cost_usd_with` and
`PricingCatalog::receipt_cost_micro_usd` consult a model's card before its `ModelPrice`, and
`PricingCatalog::max_cost_micro_usd` bounds a request at the tier it asks for in
`extensions["openai"]["service_tier"]` or `extensions["adk"]["service_tier"]`. A tier, window or
uplift a card does not list leaves the cost `None`.

| Model | Tiers over standard | Other |
|-------|---------------------|-------|
| `gpt-6.3-astra` | priority (Fast) 2×, batch 0.5× | background `2h` 0.7×, `8h` 0.6×; regional 1.1×; audio at 1,200 tokens per minute |
| `gpt-6.2-astra`, `gpt-6.2-sol` | priority 2×, ultrafast 3× (6× from 2027-03-01), batch 0.5× | background `2h` 0.7×, `8h` 0.6×; regional 1.1× |
| `gpt-6-astra`, `gpt-6.1-sol` | priority 2×, ultrafast 6×, batch and flex 0.5× | regional 1.1× |
| `gpt-6-sol` | priority 2×, batch and flex 0.5× | regional 1.1× |
| `gpt-6.1-terra`, `gpt-6-luna` | priority 2×, batch and flex 0.5× | background `2h` 0.7×, `8h` 0.6×; regional 1.1× |
| `gpt-6-luna` on `openai-decisions` | — | input $0.10, cached $0.01, output free; regional 1.1× |
| `gpt-live-1.2`, `gpt-live-1.1`, `gpt-live-1` | — | $0.05 per active minute, $0.02 per standby minute; `gpt-live-1.2`'s $0.02 per minute of shared video is not modelled |
| `gemini-decision-2` | priority 1.8× | input $0.10, output free; regional (`us`, `eu`) 1.1× |
| `gemini-decision-1` | — | input $0.10, output free |
| `gemini-helium` | priority 1.8×, flex and batch 0.5× | — |
| `gemini-4-hydrogen`, `-neon`, `-carbon`, `-argon` | priority 1.8×, flex and batch 0.5× | cache writes at 1.25× input from 2027-01-12 |
| `claude-opus-5-5`, `claude-fable-5-2` | priority (`speed: "fast"`) 2×, batch 0.5× | — |
| `claude-sonnet-5-5`, `claude-haiku-5-5` | batch 0.5× | — |
| Mistral Large 4, Small 4, Medium 3.5 and Mistral 5 IDs | priority 1.75×, batch 0.5× | regional 1.1× |
| `muse-realtime-voice-1.0` | — | $0.02 per session minute, active or standby |

`gpt-6.3-astra` resolves to this card, published table included:

| Tier | Input | Cached | Output | Write 30 m | Write 12 h |
|------|-------|--------|--------|------------|------------|
| Standard ≤272K | 8.00 | 0.40 | 40.00 | 10.00 | 20.00 |
| Standard >272K | 16.00 | 0.80 | 60.00 | 20.00 | 40.00 |
| Fast ≤272K | 16.00 | 0.80 | 80.00 | 20.00 | 40.00 |
| Batch ≤272K | 4.00 | 0.20 | 20.00 | 5.00 | 10.00 |

```rust
use adk_core::{ModalityUsage, Receipt, UsageMetadata};
use adk_model::pricing::{BackgroundWindow, PriceContext, PricingCatalog};

fn main() {
    let catalog = PricingCatalog::standard();
    let usage = UsageMetadata {
        prompt_token_count: 100_000,
        candidates_token_count: 10_000,
        ..Default::default()
    };

    // Served at the Fast (`priority`) tier: 100K × $16 + 10K × $80.
    let fast = PriceContext::new().with_served_tier("priority");
    let cost = catalog.cost_usd_with(Some("openai"), "gpt-6.3-astra-2026-12-11", &usage, &fast);
    assert!((cost.unwrap() - 2.40).abs() < 1e-9);

    // The two-hour background window is 30% below standard: 0.7 × (100K × $8 + 10K × $40).
    let background = PriceContext::new().in_background(BackgroundWindow::TwoHours);
    let cost = catalog.cost_usd_with(Some("openai"), "gpt-6.3-astra", &usage, &background);
    assert!((cost.unwrap() - 0.84).abs() < 1e-9);

    // A GPT-Live session bills its active and standby minutes.
    let mut session = ModalityUsage::default();
    session.duration_active_ms = 60_000;
    session.duration_standby_ms = 60_000;
    let receipt = Receipt::new("gpt-live-1.1", "sha256:00")
        .with_provider("openai-live")
        .with_usage(session);
    assert_eq!(catalog.receipt_cost_micro_usd(&receipt), Some(70_000));
}
```

### Incomplete usage reports

Compatible endpoints report a token count they did not compute as `null` or leave it out.
A count like that is unknown, never a reason to fail the turn: the tool call in the same
response still runs, and the counts that were reported reach `UsageMetadata` and run budgets.

| Field | A `null` or missing count reads as |
|-------|------------------------------------|
| `prompt_token_count`, `candidates_token_count` | `0` |
| `total_token_count` | The sum of the reported prompt and output counts |
| `cache_read_input_token_count`, `thinking_token_count` and the other breakdowns | `None` |

`UsageMetadata::provider_usage` holds the provider's usage object exactly as received,
including fields `UsageMetadata` does not project:

| Provider | `provider_usage` |
|----------|------------------|
| OpenAI Chat and compatible presets, OpenAI Responses, DeepSeek, Azure AI | The response's `usage` object |
| Groq | `usage`, or `x_groq.usage` when only that is present, on the finish chunk |
| Anthropic | `usage`; for a stream, the `message_start` usage with the `message_delta` usage fields applied over it |
| Gemini | `usageMetadata`, including `toolUsePromptTokenCount`, `trafficType` and `serviceTier` |
| Gemini Interactions | The interaction's `usage` object |
| Ollama | The metric fields of the final line (`prompt_eval_count`, `eval_count` and the durations) that Ollama sent |
| OpenRouter | The usage detail objects (`prompt_tokens_details`, `completion_tokens_details`, `cost_details`) and unknown fields |
| Bedrock | The Converse SDK's token counts (`inputTokens`, `outputTokens`, `totalTokens`, cache reads and writes) |

> **Note:** Ollama leaves out a metric that is zero, such as `prompt_eval_count` when the
> whole prompt came from its cache. A final line without it, streamed or not, still reports
> `eval_count`.

### Built-in tool uses and fees

Providers report the built-in tools they ran in `UsageMetadata::builtin_tool_uses`, one
`BuiltinToolUse { kind, count }` per kind. `cost` adds the published per-use fee of every priced
kind to the token cost.

| Kind | Reported from | Fee in `PricingCatalog::standard()` |
|------|---------------|--------------------------------------|
| `web_search` | Anthropic `usage.server_tool_use.web_search_requests` | $10 per 1,000 searches |
| `web_fetch` | Anthropic `usage.server_tool_use.web_fetch_requests` | None — token cost only |
| `code_execution` | Anthropic `usage.server_tool_use.code_execution_requests` | Unpriced (billed per container hour) |
| `web_search` | OpenAI Responses `web_search_call` items | $10 per 1,000 calls |
| `file_search` | OpenAI Responses `file_search_call` items | $2.50 per 1,000 calls |
| `code_execution` | OpenAI Responses `code_interpreter_call` items | Unpriced (billed per container session) |
| `image_generation`, `mcp` | OpenAI Responses `image_generation_call`, `mcp_call` items | Unpriced |
| `web_search` | Muse Responses `web_search_call` items | $2.50 per 1,000 queries |
| `code_execution` | Muse Responses `code_interpreter_call` items | $0 until 23:59 UTC on 2027-01-15, the end of Meta's pilot; unpriced after it |
| `google_search` | Gemini `groundingMetadata.webSearchQueries`, one per distinct query | Gemini 3 and newer: $14 per 1,000 queries. Gemini 2.5 Pro and Flash: $35 per 1,000 grounded prompts |
| `google_maps` | Gemini grounding chunks with a Maps source, one per response | Gemini 2.5 Pro and Flash: $25 per 1,000 grounded prompts. Gemini 3: unpriced (billed per Maps query, which responses do not report) |
| `code_execution` | Gemini `executableCode` parts | None — token cost only |

- **Vendor API only**: fees apply when the provider is the vendor's own API (`gemini`, `openai`,
  `anthropic`, `muse`); Bedrock, Azure and other gateways keep the token cost only.
- **Fees with an end**: `PricingCatalog::with_builtin_tool_fee_until` records a pilot or
  promotional price; from its end the kind is unpriced, and `builtin_tool_fee_ends` returns the
  end as the date to read the price again.
- **Free allowances are not tracked**: Gemini's monthly search allowance and similar quotas are
  ignored, so a run inside an allowance is over-estimated.
- **Unpriced kinds add nothing**: the uses still count against the tool-call budget.
- **OpenAI `web_search_preview` on non-reasoning models** is billed at $25 per 1,000 calls; the
  response does not name the tool version, so the catalog charges the $10 rate.

Add fees for other kinds or contracts with `PricingCatalog::with_builtin_tool_fee`:

```rust
use adk_core::{BuiltinToolUse, UsageMetadata};
use adk_model::pricing::{BuiltinToolFee, ModelPrice, ModelRates, PriceVendor, PricingCatalog};

fn main() {
    let catalog = PricingCatalog::new("contract-2026")
        .with_price(ModelPrice::new(PriceVendor::Google, "gemini-3.8-flash", ModelRates::new(0.75, 3.75)))
        .with_builtin_tool_fee(
            BuiltinToolFee::per_use(PriceVendor::Google, "google_search", 0.010)
                .for_models(["gemini-3*"]),
        );
    let usage = UsageMetadata {
        builtin_tool_uses: vec![BuiltinToolUse::new("google_search", 3)],
        ..Default::default()
    };
    let cost = catalog.cost_usd(Some("gemini"), "gemini-3.8-flash", &usage).unwrap();
    assert!((cost - 0.03).abs() < 1e-9);
}
```

Run budgets read this cost to enforce a spend cap, and count each built-in tool use as a tool
call; see [Run Budgets](../core/runner.md#run-budgets).

---

## Retries, Tool Calls, and Credentials

These rules apply to every HTTP provider client in `adk-model` (OpenAI and
OpenAI-compatible, Azure OpenAI, Azure AI Inference, Anthropic, DeepSeek, Groq).

| Behaviour | Rule |
|-----------|------|
| Transient upstream errors | HTTP 500, 502, 503, 504, and 529 map to `ErrorCategory::Unavailable` with the upstream status recorded, so `RetryConfig` retries them |
| Quota and credit | An account out of quota or credit maps to `ErrorCategory::ResourceExhausted`, which is not retried, and the message says to add credit or raise the limit: HTTP 402 from any client, an error `code` or `type` of `insufficient_quota`, `credit_balance_exhausted`, `billing_hard_limit_reached`, `organization_spend_limit_exceeded` or `project_spend_limit_exceeded` (OpenAI sends these with HTTP 429), and Anthropic's `billing_error`. Gemini's `RESOURCE_EXHAUSTED` stays `RateLimited`: its quotas reset, and `retryDelay` says when |
| Policy stops | A policy stop (`AdkError::is_policy_stop`, code `model.policy_stop`) is never retried, whatever the retry classifier or the error's retry hint says, and `FallbackLlm` never sends the request to another model |
| `Retry-After` | A delay in seconds or an HTTP-date is attached to the error and used for the next retry. A delay above `RetryConfig::max_server_delay` (default 60 seconds) is not waited: the error is returned with the delay on `AdkError::retry` |
| Gemini `RetryInfo` | Without a `Retry-After` header, Gemini (AI Studio and Vertex AI) takes the delay from the `retryDelay` of a `google.rpc.RetryInfo` error detail (`"37s"`, `"1.5s"`), which is how the API reports the wait a 429 quota error needs, under the same bound |
| Mid-stream Anthropic `error` event | Fails the stream with the category of the equivalent HTTP error, so `overloaded_error` and `rate_limit_error` are retryable |
| Provider error codes | `AdkError::details.metadata["provider_error_code"]` holds the provider's own code as a string: the first Google `ErrorInfo.reason`, then the error object's string `code`, `type`, or `status`. Gemini (AI Studio and Vertex AI), OpenAI (Chat Completions and Responses), OpenAI-compatible, Azure OpenAI, Azure AI Inference, DeepSeek, Anthropic, and OpenRouter record it; codes over 128 bytes or outside `[A-Za-z0-9_.-]` are dropped |
| Malformed tool arguments | Arguments that are not a JSON object, streamed or not (truncated JSON, an array, a number), or an Anthropic call cut off by `max_tokens`, become `adk_core::invalid_tool_arguments(reason, raw)`; the turn continues and `LlmAgent` answers the call with an error without executing it, so the model can send it again. An empty payload is a zero-argument call with `{}` |
| Text-encoded tool calls | Recognised only when the request declares the named tool; a ` ```json ` fence also needs an `arguments` or `parameters` object. DeepSeek-V3 native tokens (`<｜tool▁call▁begin｜>function<｜tool▁sep｜>NAME` with a fenced arguments object, and the V3.1 `NAME<｜tool▁sep｜>{...}` form) become calls. The OpenAI-compatible clients and `OllamaModel` recognise them in streamed and complete responses |
| Several function responses in one content | The Chat Completions clients (OpenAI-compatible and its presets, OpenCode Chat, Azure OpenAI, Groq, DeepSeek, OpenRouter) send one `tool` message per response, in order, and the content's other parts as a user message after them; these clients and Azure AI Inference also send function responses in a user-role content as `tool` messages |
| Images a tool returns | Anthropic sends them inside the `tool_result` block, Bedrock inside the `toolResult` (Bedrock also carries supported documents), and DeepSeek on `deepseek-flash` inside the `tool` message; the OpenAI clients, Groq, DeepSeek on other models, Azure AI Inference, and Ollama, whose tool messages carry only text, send them in a user message after the tool messages |
| Tool order | Every provider sends tool definitions in the order the agent declares them (`LlmRequest.tools` is an ordered `ToolDeclarations`), as adk-python and adk-go do. The order is the same on every request, so the prompt-cache prefix is stable |
| API keys | Provider configs redact the key in `Debug` output and omit it when serialized |
| Error messages | Every client, Gemini, Ollama, and OpenRouter included, quotes an HTTP error body or a provider's error message up to `adk_core::UPSTREAM_EXCERPT_BYTES` (512 bytes), since it can echo the prompt or tool arguments. A response that cannot be decoded is described by its decoder error class and position (`adk_core::json_error_summary`), never quoted |
| Logs | Clients, the retry loop, and `adk-gemini` log a failure's diagnostics (`AdkError::diagnostics()`: category, code, upstream status, provider, provider code, request ID) and never its message, a response body, or a response; see [Errors in spans and logs](../observability/telemetry.md#errors-in-spans-and-logs) |
| Redirects | Anthropic, Gemini, OpenAI, OpenAI-compatible, Azure OpenAI, Azure AI Inference and DeepSeek clients return a 3xx response as an error instead of following it |
| Inline PDFs | OpenAI and Azure OpenAI receive a `file` part; other OpenAI-compatible providers receive the text fallback |

```rust
use std::time::Duration;

use adk_model::RetryConfig;
use adk_model::catalog::GROQ_DEFAULT;
use adk_model::groq::{GroqClient, GroqConfig};

fn build() -> Result<GroqClient, adk_core::AdkError> {
    let api_key = std::env::var("GROQ_API_KEY").unwrap_or_default();
    let retry = RetryConfig::default().with_max_delay(Duration::from_secs(30));
    Ok(GroqClient::new(GroqConfig::new(api_key, GROQ_DEFAULT))?.with_retry_config(retry))
}
```

### Generation Config Fields

Each client sends the `GenerateContentConfig` fields its API has a place for. A field the
client cannot honour fails the request before anything is sent, with
`model.unsupported_config` (`ErrorCategory::InvalidInput`) and a message naming the field,
instead of a generation that silently runs without it.

| Client | `stop_sequences` | `seed` | `frequency_penalty`, `presence_penalty` | `top_logprobs` |
|--------|------------------|--------|-----------------------------------------|----------------|
| Chat Completions (OpenAI, OpenAI-compatible, Azure OpenAI, OpenCode Chat) | `stop` | `seed` | sent | `logprobs` and `top_logprobs`; tokens in `provider_metadata["logprobs"]` |
| OpenAI Responses | rejected | rejected | rejected | `top_logprobs`; tokens in `provider_metadata["openai"]["logprobs"]` |
| Gemini (`generateContent`, AI Studio and Vertex AI) | `stopSequences` | `seed` | `frequencyPenalty`, `presencePenalty` | `responseLogprobs` and `logprobs`; Gemini's `logprobsResult` in `provider_metadata["logprobs"]` |
| Gemini Interactions | `stop_sequences` | `seed` | rejected | rejected |
| Anthropic | `stop_sequences` | rejected | rejected | rejected |
| Bedrock | `stopSequences` | rejected | rejected | rejected |
| Groq | `stop` | `seed` | sent | rejected |
| DeepSeek | `stop` | rejected | not sent (DeepSeek ignores them) | rejected |
| Azure AI Inference | `stop` | `seed` | sent | rejected |
| Ollama | `options.stop` | `options.seed` | `options.frequency_penalty`, `options.presence_penalty` | `logprobs` and `top_logprobs`; tokens in `provider_metadata["logprobs"]` |
| OpenRouter Chat Completions | `stop` | `seed` | sent | `top_logprobs`; tokens in `provider_metadata["logprobs"]` |
| OpenRouter Responses | `stop` | rejected | sent | `top_logprobs`; tokens in `provider_metadata["logprobs"]` |

Where the table says tokens are in `provider_metadata["logprobs"]` without naming another
shape, the value is `{"content": [...]}` with one entry per token, as Chat Completions
returns it; a streamed answer carries every token's entry on its final response.
`OpenAIClient` requests routed through the Responses API follow the OpenAI Responses row.

A model can still reject a field its API accepts: GPT-5 models answer `stop` with HTTP 400,
so stop sequences on OpenAI need a model such as `gpt-4.1-mini`, and current Gemini models
(`gemini-3.5-flash-lite`, `gemini-3.8-flash`) answer penalties and log probabilities with
`INVALID_ARGUMENT` ("Penalty is not enabled for this model"), which fails the request with
`ErrorCategory::InvalidInput`. `top_k` is not covered by this check, and `OllamaModel` does
not send `max_output_tokens`.

```rust
use adk_core::GenerateContentConfig;

// Stops at the first "7" on every client that sends `stop_sequences`.
fn config() -> GenerateContentConfig {
    GenerateContentConfig { stop_sequences: vec!["7".to_string()], ..Default::default() }
}
```

### Per-Call Reasoning Effort

`GenerateContentConfig::effort` sets the reasoning effort of one call (`Effort::Low`,
`Medium`, or `High`). A set value wins over the effort the client was built with; `None`
keeps the client's configuration. The harness sets it on every request from its
`EffortPolicy` (spec 3.1 §7.23).

| Client | Sent as | Models that take it |
|--------|---------|---------------------|
| `AnthropicClient` | `output_config.effort`, with `thinking: {type: "adaptive"}` when the client sets no thinking mode | Claude 4.6 and later; Claude Opus 4.5 takes the effort without adaptive thinking |
| `OpenAIClient`, `OpenAICompatible` and its presets, `AzureOpenAIClient`, OpenCode Chat | `reasoning_effort` | the o-series, GPT-OSS, GPT-5 and later except `-chat` models, and any model whose client was built with an effort |
| `OpenAIResponsesClient`, and `OpenAIClient` when it routes a tool call through Responses | `reasoning.effort` | the same |
| `GeminiModel`, both transports | `thinking_level`, replacing a configured token budget | Gemini 3 and later, and any model whose client sets a thinking level |
| `OpenRouterClient` | `reasoning.effort`, unless the request's `openrouter` options set an effort, a token budget, or `enabled: false` | every model |
| `DeepSeekClient` | `reasoning_effort` `low` or `high` (`medium` is sent as `high`); `RequestOptions::effort` also takes `max`, and `none` turns thinking off ([details](#thinking-and-effort)) | every model, unless the client disables thinking |
| `GroqClient` | `reasoning_effort` | GPT-OSS models |
| `OllamaModel`, `BedrockClient`, `AzureAIClient` | not sent | none |

A model that does not take the effort runs with its client's configuration, and the client
logs the ignored value at debug level. A request's `openai` extension still overrides the
Chat Completions body, and its `reasoning` object the Responses one. A request that sets an
effort on an `OpenAIClient` built with reasoning effort `None` turns reasoning on for that
call, so a GPT-5.6 tool call goes through the Responses API.

```rust
use adk_core::{Effort, GenerateContentConfig};

// Every call made with this config runs at high effort, whatever the client's default.
fn config() -> GenerateContentConfig {
    GenerateContentConfig { effort: Some(Effort::High), ..Default::default() }
}
```

### Model Capabilities

`adk_model::catalog::capabilities(provider, model)` returns the capability row of a known
model, or `None` for a model without one. A dated snapshot (`gpt-6.3-astra-2026-12-11`,
`claude-opus-5-5-20261101`) resolves to its model, and Gemini's `models/` prefix is ignored.

| Field | Holds |
|-------|-------|
| `effort_levels`, `default_effort` | The `EffortLevel`s the model accepts, least reasoning first, and the level it runs at when a request sets none |
| `rejects`, `ignores` | The `RequestParameter`s the provider refuses with an error, and those it accepts without effect |
| `tiers` | The `ServiceTier`s the model is served at; `Priority` stands for OpenAI Fast and Anthropic `speed: "fast"` |
| `async_tools`, `persistent_reasoning`, `config_change`, `compaction` | A `CapabilitySupport`: `Supported`, `Beta`, `Unsupported` or `Unknown` |
| `cached_instructions` | Whether top-level instructions are part of the cached prompt prefix; `Unsupported` on OpenAI 6.2 and later, which append them after the input, so `OpenAIResponsesClient` sends system text as a leading `developer` message |
| `message_phases` | Whether assistant messages sent back carry a phase (OpenAI `commentary` or `final_answer`) |
| `web_search`, `code_execution`, `computer_use` | Built-in tools on the API that carries them (Responses for OpenAI and Muse); recorded for Muse, `Unknown` elsewhere |
| `audio_input`, `video_input` | Whether the model takes audio and video parts; `Supported` on `gpt-6.3-astra`, `Unsupported` on the other GPT-6 models, so `OpenAIResponsesClient` refuses the part before sending |
| `context_window_tokens`, `max_output_tokens` | The model's limits, read from `PricingCatalog::standard()` |

An empty list or `None` means the provider documents nothing ADK uses. The rows cover:

| Provider | Models | Effort levels (default) |
|----------|--------|-------------------------|
| `openai` | `gpt-6.3-astra` | `low` to `max` (`medium`) |
| `openai` | `gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6-astra`, `gpt-6.1-sol` | `low` to `max` |
| `openai` | `gpt-6-sol`, `gpt-6.1-terra`, `gpt-6-luna`, GPT-5.6 | `none`, then `low` to `max` |
| `anthropic` | `claude-fable-5-2`, `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5` | `low` to `max` (`high`, `medium`, `high`, `medium`) |
| `gemini` | `gemini-helium` | `minimal` to `xhigh` (`high`) |
| `gemini` | `gemini-4-hydrogen`, `gemini-4-neon` | `low` to `xhigh` (`high`) |
| `gemini` | `gemini-4-carbon`, `gemini-4-argon`, `gemini-3.8-flash` | `low` to `high` (`medium` on Carbon and 3.8 Flash) |
| `gemini` | `gemini-3.5-flash-lite` | `minimal` to `high` (`minimal`) |
| `deepseek` | `deepseek-flash`, `deepseek-v4-pro` | `none`, `low`, `high`, `max` (`high`) |
| `muse` | `muse-wonder-1.0`, `muse-spark-1.3`, `muse-ember-1.1`, `muse-ember-1.0` | `minimal` to `max` (`max`; `high` on Spark) |
| `muse` | `muse-spark-1.2`, `muse-spark-1.1` | `minimal` to `xhigh` (`high`) |
| `mistral` | `mistral-large-4`, `mistral-large-4-0`, `mistral-large-latest`, `mistral-large` | `low` to `high` (`high`) |
| `mistral` | `mistral-small-2603`, `mistral-small-latest`, `mistral-medium-3-5` | `none`, `high` |

`catalog::validate_effort(provider, model, effort, policy)` checks an effort against the row and
returns the level to send:

| Row | `EffortPolicy::Clamp` (default) | `EffortPolicy::Refuse` |
|-----|---------------------------------|------------------------|
| No row, or no levels listed | The level asked for | The level asked for |
| The level is listed | The level asked for | The level asked for |
| The level is not listed | The nearest listed level, logged at debug level | `InvalidInput`, code `model.<provider>.effort_unsupported` |

Of two listed levels equally near, the one nearer the model's default wins, then the higher, so
DeepSeek runs `minimal` as `low` and `medium` and `xhigh` as `high`, as its API does.

```rust
use adk_core::{EffortLevel, EffortPolicy, RequestOptions, Result, ServiceTier};
use adk_model::catalog::{RequestParameter, capabilities, validate_effort};

fn effort_for(
    provider: &str,
    model: &str,
    options: &RequestOptions,
) -> Result<Option<EffortLevel>> {
    options
        .effort
        .map(|effort| validate_effort(provider, model, effort, options.effort_policy))
        .transpose()
}

fn main() -> Result<()> {
    let options = RequestOptions::new().with_effort(EffortLevel::Max);
    // Gemini 4 Carbon stops at high.
    assert_eq!(effort_for("gemini", "gemini-4-carbon", &options)?, Some(EffortLevel::High));

    let refusing = options.with_effort_policy(EffortPolicy::Refuse);
    let error = effort_for("gemini", "gemini-4-carbon", &refusing).unwrap_err();
    assert_eq!(error.code, "model.gemini.effort_unsupported");

    let opus = capabilities("anthropic", "claude-opus-5-5").expect("a catalogued model");
    assert!(opus.rejects.contains(&RequestParameter::ForcedToolChoice));
    assert!(opus.tiers.contains(&ServiceTier::Priority));
    Ok(())
}
```

`OpenAICompatible` with provider `mistral` checks a request's effort against these rows under
its policy, so `mistral-small-latest` runs `medium` as `high`. Mistral Large 4 follows the same
rule for a level outside its row, whether the request or the client set it, since the API
answers such a level with HTTP 400: the nearest level under `Clamp`,
`model.mistral.effort_unsupported` under `Refuse`.

`OpenAIClient` Chat Completions, `OpenAICompatible` and its presets other than `mistral`,
`GroqClient`, `OllamaModel`, `BedrockClient`, `AzureAIClient` and `OpenRouterClient` read no
`RequestOptions`. The call runs as if they were unset, and the client logs at debug level the
controls the request set and any `RequestOptions::model` override, which a provider client
ignores.

### Stream Termination

A streamed response is complete only when the provider sends its terminal event. A stream
that ends without one, ends while a tool call is still arriving, or reports an error fails
with an `AdkError` instead of returning the text received so far as a successful answer.
`LlmAgent` then fails the run: the session stores no answer for the turn, `output_key`
state is not written, and no tool from the turn runs.

| Client | Complete when the stream sends | Ends early | Error inside the stream |
|--------|--------------------------------|------------|-------------------------|
| `OpenAIClient` Chat Completions, `OpenAICompatible` and its presets, OpenCode Chat | a `finish_reason`, or `data: [DONE]` with no tool call still arriving | `model.openai_compat.incomplete_stream` | `model.openai_compat.stream_error` |
| `AzureOpenAIClient` | the same | `model.azure_openai.incomplete_stream` | `model.azure_openai.stream_error` |
| `GroqClient` | the same | `model.groq.incomplete_stream` | `model.groq.stream_error` |
| `OllamaModel` | a line with `"done": true` | `model.ollama.incomplete_stream` | `model.ollama.stream_error` |
| `OpenRouterClient`, Chat Completions | a `finish_reason`, or `data: [DONE]` with no tool call still arriving | `model.openrouter.chat_stream_incomplete` | From the error's HTTP code, else `model.openrouter.stream_error` |
| `OpenRouterClient`, Responses | `response.completed` or `response.incomplete` | `model.openrouter.responses_stream_incomplete` | `response.failed`: from the error's HTTP code, else `model.openrouter.response_failed` |

- **Ends early** errors, and a connection that fails mid-stream, are
  `ErrorCategory::Unavailable`, and a stream that sends nothing for the idle timeout (see
  [Timeouts](#timeouts)) is `ErrorCategory::Timeout`; both are retryable.
- **Error inside the stream** covers a chunk with a top-level `error` object (an Ollama
  `{"error": "..."}` line included) and a chunk that finishes with `finish_reason: "error"`.
  For the OpenAI-compatible, Azure OpenAI, Groq, and Ollama clients, and an OpenRouter
  chunk that only finishes with `error`, the category follows a numeric `code` in the HTTP
  error range, else the provider code (`rate_limit_exceeded` is `RateLimited`,
  `invalid_request_error` is `InvalidInput`), else `Unavailable`. The provider's message is
  quoted up to 512 bytes and its code is kept in `details.metadata["provider_error_code"]`.
  A Chat Completions body with an `error` object and HTTP 200 fails the same way without
  streaming. OpenRouter error objects, in Chat Completions chunks and in `response.failed`,
  take the status-specific code and category of a numeric `code` (502 is
  `model.openrouter.bad_gateway`, `Unavailable`), else `Internal`.
- **Undecodable chunks** fail with `model.openai_compat.parse`, `model.azure_openai.parse`,
  `model.groq.invalid_chunk`, or `model.ollama.stream_chunk` (`Internal`). The message names
  only the decoder's error class and position, never the chunk. A chunk that cannot be decoded
  after the response finished, such as a cut-off usage trailer, is ignored.
- **Unknown finish reasons** map to `FinishReason::Other`, not `Stop`, on the Chat Completions,
  Azure OpenAI, Groq, and OpenRouter clients and on `DeepSeekClient` and `AzureAIClient`,
  streamed or not. `OllamaModel` maps the final line's `done_reason`: `stop` to
  `FinishReason::Stop`, `length` (the `max_output_tokens` cap, sent as `options.num_predict`)
  to `FinishReason::MaxTokens`, and any other value to `FinishReason::Other`.
- **Reasoning in the final chunk**: `reasoning_content` or `reasoning` sent in the chunk that
  carries `finish_reason` is emitted as a `Part::Thinking` delta before the final text or tool
  calls.
- **SSE framing**: `data:` fields are read with or without the space after the colon, a
  last line without a line ending is read, and a UTF-8 character split across network
  chunks is decoded whole.
- **OpenRouter refusals and malformed tool calls**: OpenRouter normalizes `finish_reason` and
  keeps the provider's own value in `native_finish_reason`. A `native_finish_reason` of
  `refusal` finishes with `FinishReason::Refusal`, and `MALFORMED_FUNCTION_CALL`,
  `UNEXPECTED_TOOL_CALL`, or `malformed_tool_use` with `FinishReason::MalformedToolCall`. A chat
  `refusal` or a Responses `refusal` content part is the response's text and finishes with
  `FinishReason::Refusal`.
- **Bedrock** streams requests that declare tools as it streams any other: text and thinking
  arrive as partial deltas, and the tool calls arrive once, complete, with the finish reason. A
  stream that ends without a stop reason fails with `model.bedrock.incomplete_stream`, and an
  exception event with `model.bedrock.api_error` in the category of the table under
  [Bedrock errors](#bedrock-errors). Some models take tools only when the reply is not streamed,
  and some roles may not stream (see [Bedrock permissions](#bedrock-permissions)); the first
  refusal makes the client send that request, and later ones with tools, without streaming.
- **Bedrock stop reasons**: `malformed_tool_use` finishes with `FinishReason::MalformedToolCall`,
  `model_context_window_exceeded` with `FinishReason::MaxTokens`, `content_filtered` and
  `guardrail_intervened` with `FinishReason::Safety`, and `malformed_model_output` with
  `FinishReason::Other`.
- **OpenRouter Responses**: `response.incomplete` for `max_output_tokens` finishes with
  `FinishReason::MaxTokens` and for `content_filter` with `FinishReason::Safety`; any other
  reason fails with `model.openrouter.response_incomplete`, and a `cancelled` status with
  `model.openrouter.response_cancelled`. A non-streaming response with status `failed`
  fails with `model.openrouter.response_failed`. Text and reasoning stream as partial
  deltas; tool calls arrive in the terminal response, whose content is complete and
  replaces the deltas. A tool call that is unfinished or unnamed fails the turn instead of
  being dropped, and arguments that are not a JSON object are marked as described under
  "Malformed tool arguments", in Chat Completions and Responses.

`DeepSeekClient` and `AzureAIClient` streams are complete when a chunk carries a
`finish_reason`. Their failures take the categories above (a stream idle past the timeout
is `Timeout`), and an error object's message and code are kept the same way:

| Client | Ends early | Error inside the stream | Undecodable chunk |
|--------|------------|-------------------------|-------------------|
| `DeepSeekClient` | `model.deepseek.incomplete_stream` | `model.deepseek.stream_error`, also for a non-streaming body carrying `error`; `model.deepseek.insufficient_system_resource` for that finish reason ([details](#failures-after-http-200)) | `model.deepseek.invalid_chunk` |
| `AzureAIClient` | `model.azure_ai.incomplete_stream` | `model.azure_ai.stream_error` | `model.azure_ai.invalid_chunk` |

[OpenAI Responses](./openai-responses.md#failed-and-unfinished-responses),
[Gemini](#failed-blocked-and-unfinished-responses), and
[Anthropic](./anthropic.md#retries-and-streaming) apply the same rule with their own codes.

```rust
use adk_core::{AdkError, Llm, LlmRequest};
use adk_model::groq::GroqClient;
use futures::StreamExt;

/// Returns the complete streamed text, sending the request again once when the stream
/// ends early.
async fn answer(client: &GroqClient, request: LlmRequest) -> Result<String, AdkError> {
    match stream_text(client, request.clone()).await {
        Err(error) if error.is_retryable() => stream_text(client, request).await,
        result => result,
    }
}

async fn stream_text(client: &GroqClient, request: LlmRequest) -> Result<String, AdkError> {
    let mut stream = client.generate_content(request, true).await?;
    let mut text = String::new();
    while let Some(response) = stream.next().await {
        // A truncated stream ends here with an error, never with a partial answer.
        let response = response?;
        // Groq sends each piece of text once, in deltas or in the finishing chunk.
        for part in response.content.iter().flat_map(|content| &content.parts) {
            text.push_str(part.text().unwrap_or_default());
        }
    }
    Ok(text)
}
```

### Bedrock permissions

`BedrockClient` calls the Converse API, whose two operations need different IAM actions:

| Request | Operation | IAM action |
|---------|-----------|------------|
| Streamed, with or without tools | `ConverseStream` | `bedrock:InvokeModelWithResponseStream` |
| Not streamed | `Converse` | `bedrock:InvokeModel` |

A role that allows only `bedrock:InvokeModel` still runs an agent with tools. AWS denies the first
streamed request, the client sends it to `Converse`, and once that is answered it sends every
later request with tools there too, so the text arrives whole. Allow
`bedrock:InvokeModelWithResponseStream` and create the client again to stream. A streamed request
without tools fails with `Forbidden` until the role has that action.

### Bedrock errors

`BedrockClient` reports a failure under `model.bedrock.api_error`, with the AWS exception and its
message, the HTTP status, and any `x-amz-retry-after` or `retry-after` delay. The category
decides whether the client retries and whether `FallbackLlm` moves to the next model:

| AWS exception | Category | Retried |
|---------------|----------|---------|
| `ThrottlingException` | `RateLimited` | Yes |
| `ServiceUnavailableException`, `InternalServerException`, `ModelNotReadyException`, `ModelErrorException`, `ModelStreamErrorException` | `Unavailable` | Yes |
| `ModelTimeoutException` | `Timeout` | Yes |
| `ServiceQuotaExceededException` | `ResourceExhausted` | No |
| `ValidationException` | `InvalidInput` | No |
| `AccessDeniedException` | `Forbidden` | No |
| `ResourceNotFoundException` | `NotFound` | No |
| A missing, malformed or expired credential, such as `ExpiredTokenException` | `Unauthorized` | No |

A connection that fails is `Unavailable` under `model.bedrock.request`. Retries follow
`BedrockClient::with_retry_config`; the AWS SDK's own retries are off while they are on, so the
attempts do not multiply. A client passed to `BedrockClient::from_client` keeps the SDK's retries
until `with_retry_config` sets a policy with retries.

### Timeouts

Every client except `GeminiModel` takes an `HttpTimeouts` that bounds its
HTTP transport, so a stream that stops sending data fails the run instead of holding it.
Anthropic retains its request-timeout defaults unless `with_timeouts` selects byte-inactivity
bounds (see [Request Defaults](#request-defaults)).

| Bound | Default | Covers |
|-------|---------|--------|
| `connect` | 30 seconds | establishing the connection, TLS included |
| `idle` | 10 minutes | each wait for data: the response headers, then every gap between body chunks |

A request whose response headers do not arrive, a stream that stalls, and a complete
response whose body stalls all fail with `ErrorCategory::Timeout`, which is retryable; any
other transport failure is `ErrorCategory::Unavailable`. The error keeps the code of the step
that stalled:

| Stall | Code |
|-------|------|
| No response headers, or a complete response's body | the client's request code, such as `model.groq.request`, `model.openai_compat.request`, `model.openai_responses.request`, `model.openrouter.request_failed` or `model.openrouter.response_read_failed`, `model.ollama.timeout`, `model.bedrock.timeout` |
| A stream | the client's incomplete-stream code (`model.openai_compat.incomplete_stream` for the OpenAI-compatible clients), `model.openai_responses.stream`, `model.openrouter.chat_stream_read_failed`, `model.openrouter.responses_stream_read_failed`, `model.bedrock.stream_idle_timeout` |

A long stream that keeps sending data is never cut off, and a reasoning model that thinks for
minutes before its first chunk stays within the 10-minute default.

`with_timeouts` sets both bounds and returns `Result`, on `OpenAIClient` (Chat Completions and
its Responses route), `OpenAICompatible`, `AzureOpenAIClient`, `OpenAIResponsesClient`,
`AzureAIClient`, `GroqClient`, `DeepSeekClient`, `OpenRouterClient`, `OllamaModel`, `AnthropicClient`, and
`BedrockClient`. `BedrockClient` sets them as the AWS SDK's connect and read timeouts and
bounds each stream event by `idle`; an SDK client passed to `BedrockClient::from_client` keeps
its own connect and read timeouts until `with_timeouts` replaces them.

```rust
use std::time::Duration;

use adk_model::HttpTimeouts;
use adk_model::groq::{GroqClient, GroqConfig};

fn build(api_key: String) -> Result<GroqClient, adk_core::AdkError> {
    GroqClient::new(GroqConfig::new(api_key, "openai/gpt-oss-120b"))?
        .with_timeouts(HttpTimeouts::new(Duration::from_secs(10), Duration::from_secs(120)))
}
```

### Request Adapters and Explicit Endpoints

`OpenAICompatible` (and so every OpenAI-compatible preset) and `OpenAIResponsesClient`
accept a `RequestAdapter` that edits the JSON body and headers of each generation
request, retries included; `AnthropicClient` has its own
([Request adapter](./anthropic.md#request-adapter)). Constructors that take the endpoint
explicitly avoid ambient configuration when the application owns authentication:

| Constructor | Provider | Reads environment |
|-------------|----------|-------------------|
| `Anthropic::new_with_base_url` | Anthropic | No |
| `GeminiModel::new_with_base_url` | Gemini API | No |
| `GeminiModel::new_google_cloud_endpoint` | Vertex AI (`gemini-vertex`) | Only ADC when no key is given |
| `BedrockClient::new_with_api_key`, `BedrockClient::from_client` | Amazon Bedrock | No |

```rust
use std::sync::Arc;

use adk_model::openai::RequestAdapter;
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};

fn build(api_key: String) -> Result<OpenAICompatible, adk_core::AdkError> {
    let adapter: RequestAdapter = Arc::new(|body, headers| {
        body["metadata"] = serde_json::json!({"application": "support-bot"});
        headers.insert("x-request-source", "support-bot".parse().expect("valid header"));
        Ok(())
    });
    Ok(OpenAICompatible::new(OpenAICompatibleConfig::new(api_key, "gpt-5.6-luna"))?
        .with_request_adapter(adapter))
}
```

---

## Switching Providers

All providers implement the same `Llm` trait, so an agent takes any of them as
`Arc<dyn Llm>`:

```rust
use adk_rust::prelude::*;
use std::sync::Arc;

fn model_for(provider: &str, api_key: &str) -> anyhow::Result<Arc<dyn Llm>> {
    Ok(match provider {
        "openai" => Arc::new(OpenAIClient::new(OpenAIConfig::new(api_key, "gpt-6.1-sol"))?),
        "anthropic" => Arc::new(AnthropicClient::new(AnthropicConfig::new(api_key, "claude-sonnet-5-5"))?),
        "deepseek" => Arc::new(DeepSeekClient::chat(api_key)?),
        "groq" => Arc::new(GroqClient::new(GroqConfig::gpt_oss_120b(api_key))?),
        _ => Arc::new(GeminiModel::new(api_key, "gemini-3.8-flash")?),
    })
}

fn build(provider: &str, api_key: &str) -> anyhow::Result<LlmAgent> {
    Ok(LlmAgentBuilder::new("assistant")
        .instruction("You are a helpful assistant.")
        .model(model_for(provider, api_key)?)
        .build()?)
}
```

`adk_rust::provider_from_env()` returns the first compiled provider the environment
configures: Gemini on Vertex AI when `GOOGLE_GENAI_USE_ENTERPRISE` or
`GOOGLE_GENAI_USE_VERTEXAI` is `1` or `true` (needs `gemini-vertex`), then
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, and `GOOGLE_API_KEY` or `GEMINI_API_KEY`.

To move to another provider when one fails at run time, wrap the models in a `FallbackLlm`
([Model fallback](./fallback.md)).

---

## Content Bedrock Cannot Carry

`Content` can express more than Bedrock Converse accepts, so the Bedrock adapter records the
fate of every part:

| Disposition | Meaning |
|-------------|---------|
| `Converted` | Carried to the provider in an equivalent native form |
| `Downgraded` | Carried in a lossier form — a file reference rendered as descriptive text the model can read but not fetch |
| `Omitted` | Not carried at all |

Downgrades and omissions emit a `tracing` warning as they are recorded, naming the part
kind, MIME type, and reason. `report_for_contents` returns the outcome without sending a
request, and `ConversionReport::into_error` turns omissions into an error, so a request that
would reach the model incomplete can be refused:

```rust
use adk_core::{AdkError, Content, Part};
use adk_model::bedrock::convert::report_for_contents;

fn check(content: &Content) -> Result<(), AdkError> {
    let report = report_for_contents(std::slice::from_ref(content));
    for omission in report.omitted_parts() {
        tracing::warn!(part.kind = omission.kind, reason = %omission.detail, "part dropped");
    }
    match report.into_error() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn main() {
    let content = Content {
        role: "user".to_string(),
        parts: vec![Part::inline_data("video/mp4", vec![0u8; 16])],
    };
    assert!(check(&content).is_err());
}
```

`into_error` covers omissions only. A downgrade still reaches the model, and rejecting it
would refuse the documented textual fallback. A part that leaves the adapter without a
recorded fate is recorded as an omission ("dropped by the Bedrock adapter without a recorded
reason"), and `adk-model/tests/part_conversion_matrix_tests.rs` fails on it.

| Part | Disposition |
|------|-------------|
| Text, FunctionCall, FunctionResponse, Thinking | `Converted` |
| `InlineData` with JPEG, PNG, GIF, WebP | `Converted` as an image block |
| `InlineData` with a supported document type (PDF and similar) | `Converted` as a document block |
| `InlineData` with audio, video, or arbitrary binary | `Omitted` |
| `FileData` for an image or supported document | `Downgraded` to text — Converse takes S3 URIs, not arbitrary URLs |
| `FunctionResponse` inline data with an image or supported document type | `Converted` inside the tool result |
| `FunctionResponse` inline data of any other type | `Omitted`, recorded beside the converted response |
| `FileData` for any other type | `Omitted` |
| `ServerToolCall`, `ServerToolResponse` | `Omitted` — Gemini-specific |
| `EmbeddedResource` text, or a blob of a supported type | `Converted` |
| `EmbeddedResource` blob of an unsupported type | `Omitted` |

---

## Project Templates

`cargo adk new` generates a project for a provider:

```bash
cargo adk new gemini_agent --provider gemini
cargo adk new openai_agent --template openai
cargo adk new anthropic_agent --provider anthropic
```

`scripts/check-cargo-adk-templates.sh` compiles the generated projects in CI. More examples
are in the [adk-playground](https://github.com/zavora-ai/adk-playground) repository.

## Related

- [OpenAI Responses API](./openai-responses.md) - The dedicated Responses client
- [OpenAI GPT-6](./openai-gpt6.md) - Model selection and migration from GPT-5.6
- [Anthropic](./anthropic.md) - The `adk-anthropic` client
- [Gemini Interactions API](./gemini-interactions.md) - Stateful Gemini transport
- [Gemini Decisions](./gemini-decisions.md) - Calibrated decision questions on AI Studio and Google Cloud
- [OpenCode Go and Zen](./opencode.md) - Per-model routing for OpenCode services
- [Model Fallback](./fallback.md) - An ordered chain of models across providers
- [Ollama (Local)](./ollama.md) - Run models locally with Ollama
- [Local Models (mistral.rs)](./mistralrs.md) - Native Rust inference
- [LlmAgent](../agents/llm-agent.md) - Using models with agents
- [Function Tools](../tools/function-tools.md) - Adding tools to agents

---

**Previous**: [← Realtime Agents](../agents/realtime-agents.md) | **Next**: [Ollama (Local) →](./ollama.md)
