# adk-model

LLM provider clients for the Rust Agent Development Kit ([ADK-Rust](https://github.com/zavora-ai/adk-rust)).
Every client implements the `adk_core::Llm` trait, so agents and runners accept any of them.

[![Crates.io](https://img.shields.io/crates/v/adk-model.svg)](https://crates.io/crates/adk-model)
[![Documentation](https://docs.rs/adk-model/badge.svg)](https://docs.rs/adk-model)
[![License](https://img.shields.io/crates/l/adk-model.svg)](../LICENSE)

> **Stability:** Stable — follows semantic versioning, so breaking changes wait for the next major
> release. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

## Providers

| Provider | Client | Feature | Catalog default model |
|----------|--------|---------|-----------------------|
| Google Gemini (AI Studio, Vertex AI) | `GeminiModel` | `gemini` (default) | `gemini-helium` |
| OpenAI Chat Completions | `openai::OpenAIClient` | `openai` | `gpt-6.2-sol` |
| OpenAI Responses API | `openai::OpenAIResponsesClient` | `openai` | `gpt-6.2-sol` |
| OpenAI Decisions (a `DecisionModel`, not an `Llm`) | `OpenAIDecisionModel` | `openai` | `gpt-6-luna` |
| Gemini Decisions (a `DecisionModel`, not an `Llm`) | `GeminiDecisionModel` | `gemini-decisions` | `gemini-decision-2` |
| Azure OpenAI | `openai::AzureOpenAIClient` | `openai` | deployment-specific |
| OpenAI-compatible endpoints | `OpenAICompatible` | `openai` | per preset, see [OpenAI-compatible providers](#openai-compatible-providers) |
| Anthropic Claude | `anthropic::AnthropicClient` | `anthropic` | `claude-sonnet-5-5` |
| DeepSeek | `deepseek::DeepSeekClient` | `deepseek` | `deepseek-flash` |
| Groq | `groq::GroqClient` | `groq` | `openai/gpt-oss-120b` |
| Meta Muse | `muse::MuseClient` | `muse` | `muse-spark-1.3` |
| Ollama (local) | `ollama::OllamaModel` | `ollama` | `qwen3.5` |
| OpenRouter | `openrouter::OpenRouterClient` | `openrouter` | `qwen/qwen3.7-max` |
| OpenCode Go and Zen | `opencode::OpenCodeClient` | `opencode` | `deepseek-v4.1-flash` |
| Amazon Bedrock | `bedrock::BedrockClient` | `bedrock` | account- and region-specific |
| Azure AI Inference | `azure_ai::AzureAIClient` | `azure-ai` | endpoint-specific |
| Fallback chain over any of the above | `FallbackLlm` | always available | none |
| Decision routing over any of the above | `RoutedLlm` | always available | none |
| Test doubles | `ScriptedLlm`, `MockLlm` | always available | none |

The catalog default is what `adk_model::catalog::recommended_model(provider)` returns. Role
constants name the other picks for Gemini, OpenAI and Anthropic:

| Role | Gemini | OpenAI | Anthropic |
|------|--------|--------|-----------|
| Default (`*_DEFAULT`) | `gemini-helium` | `gpt-6.2-sol` | `claude-sonnet-5-5` |
| Flagship (`*_FLAGSHIP`) | `gemini-4-carbon` | `gpt-6.3-astra` | `claude-fable-5-2` |
| Fast (`OPENAI_FAST`) | — | `gpt-6.1-terra` | — |
| Reasoning (`ANTHROPIC_REASONING`) | — | — | `claude-opus-5-5` |
| Economy (`*_ECONOMY`) | `gemini-3.5-flash-lite` | `gpt-6-luna` | `claude-haiku-5-5` |

The catalog also records lifecycle: `catalog::validate_model_selection` rejects model IDs
known to be retired, such as `gemini-2.0-flash` or `deepseek-chat`, and accepts unknown IDs so
new, private, and fine-tuned models stay usable.

`catalog::capabilities(provider, model)` returns a model's capability row: the reasoning effort
levels it accepts and its default, the request parameters it refuses or ignores, its service
tiers, whether it offers async tools, persistent reasoning, configuration changes and
compaction, whether its top-level instructions are cached and its assistant messages carry
phases, and its context and output limits from the pricing catalog. `OpenAIResponsesClient`
shapes each request by the row: it leaves out the sampling parameters a model refuses, sends
system text as a leading `developer` message where `instructions` are uncached, and labels
replayed assistant text with its phase. `catalog::validate_effort`
checks an `EffortLevel` against the row: it sends the nearest accepted level, or refuses with
`model.<provider>.effort_unsupported` under `EffortPolicy::Refuse`. See
[Model capabilities](../docs/official_docs/models/providers.md#model-capabilities).

### Provider identifiers

`ModelProvider` is the canonical list of these providers: one variant for each provider with
its own client, with the identifier CLIs and configs use, the feature that compiles its client,
its key variable, and its default model. `adk-rust --provider` takes the same identifiers.

| Identifier | Variant | Feature | Key variable | `default_model()` |
|------------|---------|---------|--------------|-------------------|
| `gemini` | `Gemini` | `gemini` | `GOOGLE_API_KEY` or `GEMINI_API_KEY` | `gemini-helium` |
| `openai` | `Openai` | `openai` | `OPENAI_API_KEY` | `gpt-6.2-sol` |
| `anthropic` | `Anthropic` | `anthropic` | `ANTHROPIC_API_KEY` | `claude-sonnet-5-5` |
| `deepseek` | `Deepseek` | `deepseek` | `DEEPSEEK_API_KEY` | `deepseek-flash` |
| `groq` | `Groq` | `groq` | `GROQ_API_KEY` | `openai/gpt-oss-120b` |
| `ollama` | `Ollama` | `ollama` | none | `qwen3.5` |
| `muse` | `Muse` | `muse` | `META_API_KEY` or `MODEL_API_KEY` | `muse-spark-1.3` |
| `openrouter` | `Openrouter` | `openrouter` | `OPENROUTER_API_KEY` | `qwen/qwen3.7-max` |
| `opencode` | `Opencode` (Zen) | `opencode` | `OPENCODE_API_KEY` | `deepseek-v4.1-flash` |
| `opencode-go` | `OpencodeGo` (Go) | `opencode` | `OPENCODE_API_KEY` | `deepseek-v4.1-flash` |
| `bedrock` | `Bedrock` | `bedrock` | `AWS_BEARER_TOKEN_BEDROCK`, optional; else the AWS credential chain | `None` |
| `azure-ai` | `AzureAi` | `azure-ai` | `AZURE_AI_API_KEY` | `None` |

The OpenAI-compatible presets (`xai`, `fireworks`, `together`, ...) run on `OpenAICompatible`
and are not variants. `ModelProvider::ALL` covers every feature in `all-providers`, which a
unit test checks against `Cargo.toml`.

```rust
use adk_model::ModelProvider;

fn main() -> Result<(), String> {
    let provider: ModelProvider = "opencode-go".parse()?;
    assert_eq!(provider.feature(), "opencode");
    assert_eq!(provider.env_var(), "OPENCODE_API_KEY");
    assert_eq!(ModelProvider::AzureAi.default_model(), None);
    Ok(())
}
```

## Installation

```toml
[dependencies]
adk-model = "3.1.0"
```

The default build includes only Gemini. Enable other providers with features:

```toml
[dependencies]
adk-model = { version = "3.1.0", features = ["openai", "anthropic"] }
```

Or use the umbrella crate:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["models"] }
```

## Quick Start

The program sends one request to Gemini and prints the answer.

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::GeminiModel;
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(api_key, "gemini-3.8-flash")?;

    let request = LlmRequest::new(
        "gemini-3.8-flash",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

Pass `true` as the second argument of `generate_content` to stream partial responses. To use a
model in an agent, hand it to `adk_agent::LlmAgentBuilder`:

```rust
use adk_agent::LlmAgentBuilder;
use adk_model::GeminiModel;
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = GeminiModel::new(std::env::var("GOOGLE_API_KEY")?, "gemini-3.8-flash")?;
    let agent = LlmAgentBuilder::new("assistant")
        .instruction("Answer in one sentence.")
        .model(Arc::new(model))
        .build()?;
    println!("built agent {}", adk_core::Agent::name(&agent));
    Ok(())
}
```

## Provider setup

Each section below builds a client and sends the same request as the Quick Start.

### Gemini

`GeminiModel::new` uses the Gemini API (AI Studio). `GeminiModel::from_env(model)` reads the
environment instead: when `GOOGLE_GENAI_USE_ENTERPRISE` (or, if that is unset, the deprecated
`GOOGLE_GENAI_USE_VERTEXAI`) is `1` or a case-insensitive `true`, it builds a Vertex AI client
from Application Default Credentials with `GOOGLE_CLOUD_PROJECT` and `GOOGLE_CLOUD_LOCATION`,
which needs the `gemini-vertex` feature; otherwise it uses `GOOGLE_API_KEY` or `GEMINI_API_KEY`.

| Feature | Adds |
|---------|------|
| `gemini-vertex` | Vertex AI constructors: `new_google_cloud`, `new_google_cloud_adc`, `new_google_cloud_service_account`, `new_google_cloud_wif`, `new_google_cloud_endpoint` |
| `gemini-interactions` | `GeminiModel::use_interactions_api(true)`, which drives the same `Llm` calls through the Interactions API (Beta); see [Gemini Interactions](../docs/official_docs/models/gemini-interactions.md) |

A Gemini error object inside a successful response fails the call, a stream that ends without a
`finishReason` fails with `model.gemini.unfinished_stream`, and a blocked prompt ends the turn
with `FinishReason::Safety`, instead of reading as an empty answer. `MALFORMED_FUNCTION_CALL` and
`UNEXPECTED_TOOL_CALL` finish with `FinishReason::MalformedToolCall`, and `CONTINUATION` with
`FinishReason::MaxTokens`.

The Gemini 4 models (`gemini-4-carbon`, `gemini-4-argon`, `gemini-4-neon`, `gemini-4-hydrogen`)
refuse the `minimal` thinking level, explicit caching and sampling parameters, Carbon and Argon
also refuse `xhigh` and, on a non-streaming `generateContent` call, a `max_output_tokens` above
32,768. `gemini-helium`, the default, takes every thinking level from `minimal` to `xhigh` and
has no such cap, and refuses explicit caching and sampling parameters. `GeminiModel` fails such
a request before sending it, and `supports_explicit_cache()` tells whether the model takes a
cache (see [Gemini](../docs/official_docs/models/providers.md#gemini)).

Every adapter reports a model that declined — an Anthropic `refusal` stop reason, an OpenAI or
OpenRouter `refusal` — as `FinishReason::Refusal`, with the refusal as the response's text, and a
tool call the provider reports as invalid as `FinishReason::MalformedToolCall`. `LlmAgent` and
`CodeActAgent` end the run on either, with `model.refusal` or `model.malformed_tool_call`.

### OpenAI

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::openai::{OpenAIClient, OpenAIConfig};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("OPENAI_API_KEY")?;
    let model = OpenAIClient::new(OpenAIConfig::new(api_key, "gpt-6.1-sol"))?;

    let request = LlmRequest::new(
        "gpt-6.1-sol",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

Chat Completions rejects function tools on GPT-5.6 and later models while reasoning is on, so
`OpenAIClient` sends requests that declare tools for those models through the Responses API,
with `store: false`. Other requests stay on Chat Completions.

`AzureOpenAIClient::new(AzureConfig::new(api_key, api_base, api_version, deployment_id))`
targets an Azure OpenAI deployment through the same Chat Completions path.

### OpenAI Responses API

`OpenAIResponsesClient` calls `/v1/responses`, which carries reasoning summaries, built-in tools,
background mode, and conversation state.

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::openai::{
    OpenAIReasoningEffort, OpenAIResponsesClient, OpenAIResponsesConfig, ReasoningSummary,
};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("OPENAI_API_KEY")?;
    let config = OpenAIResponsesConfig::new(api_key, "gpt-6.1-sol")
        .with_reasoning_summary(ReasoningSummary::Auto);
    let model = OpenAIResponsesClient::new_with_reasoning_effort(config, OpenAIReasoningEffort::Low)?;

    let request = LlmRequest::new(
        "gpt-6.1-sol",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

`OpenAIReasoningEffort` has the values `None`, `Minimal`, `Low`, `Medium`, `High`, `XHigh`, and
`Max`. GPT-5.6 accepts every value except `Minimal` through the Responses API; Chat Completions
accepts up to `XHigh`. `OpenAIResponsesConfig::with_reasoning_effort` takes the original
three-value `ReasoningEffort` (`Low`, `Medium`, `High`).

`OpenAIResponsesClient` uses HTTP unless `with_websocket` (feature `openai-ws`) gives it a
pooled `openai::WsTransport` for streamed generations; `with_websocket_fallback(true)` sends over
HTTP only when the WebSocket failed before writing the request. `ResponsesTransport` and
`OpenAIResponsesConfig::with_transport` were removed in 3.0: the option was never read.

| Responses behaviour | Result |
|---------------------|--------|
| Output item the client does not model (a new type, `compaction`, `tool_search_*`, `*_output`) | An `adk_core::OpaqueItem` part, sent back unchanged when the model turn is replayed |
| `x-adk-openai-tool` declaration | Sent as declared, never rewritten as a function tool |
| `shell_call`, `apply_patch_call`, `computer_call`, `custom_tool_call`, client `tool_search_call`, `mcp_approval_request` | A `Part::FunctionCall` to the declared tool that runs it, after the item; its function response goes back as the matching `*_output` item or `mcp_approval_response` |
| Long-running tool on a model with async tools | `async: true` on its declaration and its replayed `function_call`; its `adk_core::PendingToolResult` answer is left out until the late result goes on the same `call_id` |
| `adk_core::ConfigChange` in a model turn | A `configuration_update` item in its place; left out for a model without updates or a truncating request |
| `RequestOptions::compaction` | `context_management` (`Auto`), a trailing `compaction_trigger` (`OnDemand`), or nothing (`Standalone`, use `compact_history`) |
| `persistent_reasoning` / `renew_reasoning_deadline` in the `openai` extension | `reasoning.experimental.persistent` with the `clock` tool and no effort; a renewing `configuration_update`; timing and reasoning items replay in order, and the latest deadline is in `provider_metadata` |
| Final response | `LlmResponse::model` is the served model; a `ProviderEcho` gives the receipt the served model, the served tier (priced at its rates), the response ID and the `prompt_cache_diagnostics`, which are also in `provider_metadata["openai"]` |
| `adk_core::RequestOptions` | `reasoning.effort` (`max` included), `tool_choice` (`allowed_tools` for `Only`), `service_tier`, `prompt_cache_key`, `prompt_cache_options`, `prompt_cache_breakpoint`, `safety_identifier`; an effort, tool choice or tier the model's capability row lacks is clamped or refused before sending |
| `misalignment_policy_violation` or `cyber_policy` | `model.policy_stop`, never retried |
| `incomplete` for `steered`, `reasoning_deadline_exceeded` or `max_messages` | `FinishReason::Steered`, `DeadlineExceeded` or `Other` |
| Image, document, audio and video parts | `input_image`, `input_file`, `input_audio` (also in tool results) and, for a video Files API ID, `input_video_reference` with the hosted `video_read` tool; inline video, other files and unfetchable URIs are refused before sending |

#### Background mode

`extensions["openai"]["background"] = true` submits the response in the background.
`poll_response` and `cancel_response` take the response ID from
`provider_metadata["openai"]["response_id"]`.

```rust
use adk_core::{Content, GenerateContentConfig, Llm, LlmRequest};
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("OPENAI_API_KEY")?;
    let client = OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-5.6-luna"))?;

    let mut config = GenerateContentConfig::default();
    config.extensions.insert("openai".into(), serde_json::json!({ "background": true }));
    let request = LlmRequest::new(
        "gpt-5.6-luna",
        vec![Content::new("user").with_text("Summarize the history of Rust in one paragraph.")],
    )
    .with_config(config);

    let submitted = client.generate_content(request, false).await?.next().await.ok_or("no response")??;
    let response_id = submitted
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata["openai"]["response_id"].as_str())
        .ok_or("no response_id")?
        .to_string();

    let polled = client.poll_response(&response_id).await?;
    let status = polled.provider_metadata.as_ref().and_then(|metadata| metadata["openai"]["status"].as_str());
    println!("{response_id}: {status:?}");

    if status != Some("completed") {
        client.cancel_response(&response_id).await?;
    }
    Ok(())
}
```

#### Responses API examples

| Example | Shows |
|---------|-------|
| [`examples/openai_responses/`](../examples/openai_responses/) | `OpenAIResponsesClient` through `Runner` and `LlmAgent`, with multi-turn sessions |
| [`examples/gemini_ws_outcomes/`](../examples/gemini_ws_outcomes/) | Gemini and Responses WebSocket stream outcomes: abandoned, incomplete, closed, and failed responses, handshake retry |

These examples live in [adk-playground](https://github.com/zavora-ai/adk-playground):

| Example | Shows |
|---------|-------|
| `openai_ws_minimal` | WebSocket transport (`openai-ws`) |
| `openai_background` | Background mode, submit and poll |
| `openai_conversations` | Conversations API lifecycle (`openai-conversations`) |
| `openai_builtin_tools` | Built-in tools such as image generation and web search |
| `openai_deep_research` | Deep research models |
| `openai_open_responses` | Open Responses mode for other Responses-compatible servers |

See the [Responses API guide](../docs/official_docs/models/openai-responses.md).
`OpenAIResponsesClient::with_provider_name` attributes, prices and labels errors for another
provider's Open Responses endpoint; `MuseClient` in `MuseApi::Responses` mode uses it.

### OpenAI Decisions

`OpenAIDecisionModel` implements `adk_core::DecisionModel` over `POST /v1/decisions` on
`gpt-6-luna`: up to 400 predicate, choice and score questions about one text-and-image input,
answered with probabilities in one call that bills input tokens only.

```rust
use adk_core::{AnswerStatus, DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
use adk_model::OpenAIDecisionModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = OpenAIDecisionModel::new(std::env::var("OPENAI_API_KEY")?)?;
    let request = DecisionRequest::new("gpt-6-luna")
        .with_state(Part::text_part("The package arrived with a broken screen."))
        .with_question(NamedQuestion::new("damaged", "Is the item damaged?", QuestionKind::binary()))
        .with_question(NamedQuestion::new(
            "route",
            "Which queue?",
            QuestionKind::choice(["billing", "technical", "other"]),
        ));

    let response = model.decide(request).await?;
    let route = response.answer("route").and_then(AnswerStatus::answer);
    println!("route: {route:?}, request id: {:?}", response.receipt.request_id);
    println!("cost: {:?} micro-USD", response.receipt.cost_micro_usd);
    Ok(())
}
```

| Behaviour | Detail |
|-----------|--------|
| Limits | 400 questions, 255 options, 10 score levels; text and images (inline or by `https` URL); checked before sending |
| Answers | `Readout::Native`; a refused question is `AnswerStatus::Refused` and leaves the others answered |
| Options | `cache_key` → `prompt_cache_key`, `end_user` → `safety_identifier`; `extensions["openai"]` and `["openai-decisions"]` merge into the body and win |
| Receipt | served model, `x-request-id`, usage with cache reads and writes, cost from the `openai-decisions` rate card |
| Metering | runs under the current `ModelCallScope`: held at the request's input-token bound, committed at its cost |

### Gemini Decisions

`GeminiDecisionModel` (feature `gemini-decisions`) implements `adk_core::DecisionModel` over
Gemini Decisions on AI Studio, or on Google Cloud through `from_google_cloud_client`: up to 1,000
yes-or-no, choice and score questions about one input of text, images, audio, video or documents.
See [Gemini Decisions](../docs/official_docs/models/gemini-decisions.md#as-a-decisionmodel).

```rust
use adk_core::{AnswerStatus, DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
use adk_model::GeminiDecisionModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = GeminiDecisionModel::new(std::env::var("GEMINI_API_KEY")?)?;
    let request = DecisionRequest::new("gemini-decision-2")
        .with_state(Part::text_part("Ticket: checkout returns HTTP 500 for every customer."))
        .with_question(NamedQuestion::new("is_outage", "Is a production service down?", QuestionKind::binary()))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent is the ticket?",
            QuestionKind::score(["routine", "same day", "escalate now"]),
        ));

    let response = model.decide(request).await?;
    println!("outcome: {:?}", response.outcome);
    println!("urgency: {:?}", response.answer("urgency").and_then(AnswerStatus::answer));
    println!("cost: {:?} micro-USD", response.receipt.cost_micro_usd);
    Ok(())
}
```

| Behaviour | Detail |
|-----------|--------|
| Limits | 1,000 questions, 255 options, 255 score levels; text, images, audio, video and documents; text option ids only; checked before sending |
| Answers | `Readout::Native`; Decision 2 score confidence is `SpreadAware`; the API blocks whole requests, which is `DecisionOutcome::Blocked` with every question refused |
| Instructions | the API takes none per request, so their text opens every question's instructions |
| Options | `priority` → Priority PayGo on Google Cloud only; `extensions["gemini-decisions"]` sets `user_project` and `api_version` on Google Cloud |
| Receipt | usage by modality, cost from the `gemini-decisions` rate card with the priority and `us`/`eu` regional rates; no served model or request id, which the API does not report |
| Metering | runs under the current `ModelCallScope`: held at the request's input-token bound, committed at its cost |

### Anthropic

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::anthropic::{AnthropicClient, AnthropicConfig};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("ANTHROPIC_API_KEY")?;
    let model = AnthropicClient::new(AnthropicConfig::new(api_key, "claude-sonnet-5-5"))?;

    let request = LlmRequest::new(
        "claude-sonnet-5-5",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

`AnthropicConfig` options:

| Option | Effect |
|--------|--------|
| `with_max_tokens(n)` | Output-token cap. Without it the client requests 64,000 tokens from Claude 5, Opus 4.6 to 4.8 and Sonnet 4.6 (128,000 at `xhigh` or `max` effort), 32,000 from earlier Claude 4 models and 4,096 from older or unrecognized ones (`catalog::anthropic_default_max_tokens`) |
| `with_task_budget(n)` | Tokens the model paces a task against (`output_config.task_budget`, at least 20,000). `max_tokens` is invisible to the model; a task budget is a countdown it sees. Without it the client sends half of `max_tokens` at `Effort::XHigh` and `Effort::Max`, where a turn otherwise thinks through the cap; `without_automatic_task_budget()` turns that off |
| `with_prompt_caching(bool)` | Automatic cache breakpoints on the system prompt and the conversation tail; on by default |
| `with_prompt_cache_ttl(CacheTtl::one_hour())` | Lifetime of both breakpoints, for prefixes reused more than five minutes apart |
| `with_thinking_mode(ThinkingMode::Adaptive)` | Adaptive thinking, the thinking mode of Claude 4.6 and later models |
| `with_thinking_display(ThinkingDisplay::Summarized)` | Returns summarized thinking text; current models omit it by default |
| `with_effort(Effort)`, `with_fast_mode(bool)`, `with_citations(bool)` | Effort level, fast mode, and citations |
| `with_request_timeout(Duration)` | Bound on a request, 10 minutes by default |
| `with_base_url(url)` | Another Messages-compatible endpoint, such as DeepSeek's `https://api.deepseek.com/anthropic` |

`AnthropicClient` also has `count_tokens(&request)`, `list_models()`, `get_model(id)`, and
`latest_rate_limit_info()`. An unknown content block or stop reason from a newer API version no
longer fails the turn: the block is skipped with a `warn` log and replayed unchanged on the next
request, and an unknown stop reason maps to `FinishReason::Other`.

A pending tool result (`adk_core::PendingToolResult`) goes out as a running async tool result
beside the `wait_20261101` tool on the models whose `async_tools` capability row is supported;
`with_async_tools(true)` turns async tools on for a model whose row is unknown, and
`with_async_tools(false)` turns them off. See
[Async Tools](../docs/official_docs/models/anthropic.md#async-tools).

### DeepSeek

The snippet needs the `deepseek` feature.

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::deepseek::DeepSeekClient;
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    // `deepseek-flash`; `DeepSeekClient::v4_pro` selects `deepseek-v4-pro` with thinking on.
    let model = DeepSeekClient::v4_flash(api_key)?;

    let request = LlmRequest::new(
        "deepseek-flash",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

Thinking output streams as `Part::Thinking` from DeepSeek's `reasoning_content`.
`DeepSeekConfig` sets the thinking mode, `ReasoningEffort::High` or `Max`, and strict tool mode
(`with_strict_tools`, beta); `DeepSeekClient::with_effort` sets any of DeepSeek's levels
(`DeepSeekEffort::None`, `Low`, `High`, `Max`), `None` turning thinking off. On `deepseek-flash`
the images a tool returns stay in its `tool` message. A generation that fails after HTTP 200
(an `error` body, `finish_reason: "insufficient_system_resource"`) fails the call with the usage
DeepSeek billed. `DeepSeekClient::chat` and `reasoner` select `deepseek-flash` and
`deepseek-v4-pro`: DeepSeek retired `deepseek-chat` and `deepseek-reasoner` on 2026-07-24.

### Groq

The snippet needs the `groq` feature.

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::groq::{GroqClient, GroqConfig};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GROQ_API_KEY")?;
    let model = GroqClient::new(GroqConfig::gpt_oss_120b(api_key))?;

    let request = LlmRequest::new(
        "openai/gpt-oss-120b",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

`GroqConfig::new(api_key, model)` selects any other Groq model, such as `openai/gpt-oss-20b`.

### Ollama

The snippet needs the `ollama` feature.

```rust
use adk_model::ollama::{OllamaConfig, OllamaModel};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Requires `ollama serve` and `ollama pull qwen3.5`.
    let model = OllamaModel::new(OllamaConfig::new("qwen3.5"))?;
    let _ = model;
    Ok(())
}
```

`OllamaConfig::new` targets `http://localhost:11434`; `OllamaConfig::with_host(host, model)`
targets another server. Streaming works with tool calls. Inline PNG, JPEG and GIF images go out
as the message's native `images`, so a vision model such as `qwen3-vl:4b` sees them. Ollama runs
locally, so its responses cost zero.

### OpenRouter

`OpenRouterClient` implements `Llm` for agents and also exposes OpenRouter's native APIs. The
snippet needs the `openrouter` feature.

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::openrouter::{OpenRouterClient, OpenRouterConfig};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("OPENROUTER_API_KEY")?;
    let client = OpenRouterClient::new(
        OpenRouterConfig::new(api_key, "qwen/qwen3.7-max")
            .with_http_referer("https://github.com/zavora-ai/adk-rust")
            .with_title("ADK-Rust"),
    )?;

    let request = LlmRequest::new(
        "qwen/qwen3.7-max",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = client.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
            for part in &content.parts {
                if let Some(text) = part.text() {
                    print!("{text}");
                }
            }
        }
    }
    println!();

    let models = client.list_models().await?;
    let credits = client.get_credits().await?;
    println!("models: {}", models.len());
    println!("credits remaining: {}", credits.total_credits - credits.total_usage);
    Ok(())
}
```

Use the native `OpenRouterClient` methods for model discovery and credits, exact chat or
responses payloads, routing, fallback, provider preferences, plugins, and built-in tools such as
web search. The `Llm` adapter supports streaming, tool calling, reasoning parts, and multimodal
requests, takes OpenRouter-specific tuning through `OpenRouterRequestOptions`, and maps responses
into the generic `LlmResponse` shape. The `openrouter` example in
[adk-playground](https://github.com/zavora-ai/adk-playground) and the `adk-model` examples `openrouter_chat`, `openrouter_responses`, `openrouter_adapter`, and
`openrouter_discovery` call the live API.

### OpenCode

The `opencode` feature adds `OpenCodeClient`, which picks Chat Completions, Responses, Anthropic
Messages, or Gemini `generateContent` from the model ID and sends the application's
`User-Agent` and `x-opencode-session` headers with every request.

```rust
use adk_model::opencode::{OpenCodeClient, OpenCodeConfig, OpenCodeService};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("OPENCODE_API_KEY")?;
    let model = OpenCodeClient::new(
        OpenCodeConfig::new(OpenCodeService::Go, api_key, "deepseek-v4.1-flash")
            .with_user_agent("my-coding-agent/1.0")
            .with_session_id("conversation-42"),
    )?;
    println!("{:?}", model.api());
    Ok(())
}
```

See the [OpenCode guide](../docs/official_docs/models/opencode.md) for the routing table.

### OpenAI-compatible providers

`OpenAICompatible` serves any OpenAI-compatible Chat Completions endpoint. Presets on
`OpenAICompatibleConfig` set the base URL and provider name; all of them need only the `openai`
feature.

| Provider | Preset | Catalog default model |
|----------|--------|-----------------------|
| xAI | `OpenAICompatibleConfig::xai` | `grok-4.7` |
| Fireworks AI | `OpenAICompatibleConfig::fireworks` | `accounts/fireworks/models/kimi-k3` |
| Together AI | `OpenAICompatibleConfig::together` | `moonshotai/Kimi-K3.1-Pro` |
| Mistral AI | `OpenAICompatibleConfig::mistral` | `mistral-large-latest` |
| Perplexity | `OpenAICompatibleConfig::perplexity` | `sonar-pro` |
| Cerebras | `OpenAICompatibleConfig::cerebras` | `gpt-oss-120b` |
| SambaNova | `OpenAICompatibleConfig::sambanova` | `gpt-oss-120b` |
| OrcaRouter | `OpenAICompatibleConfig::orcarouter` | none; model IDs carry a vendor prefix such as `openai/gpt-5.6-terra` |
| Vultr Serverless Inference | `OpenAICompatibleConfig::vultr` | `qwen3.8-27b`; `GET /v1/models` lists the IDs a subscription can use |
| API Route | `OpenAICompatibleConfig::api_route` | none; `GET /v1/models` lists the IDs a key can use |
| MiniMax | `OpenAICompatibleConfig::minimax` | `MiniMax-M3` |
| Zhipu AI | `OpenAICompatibleConfig::zhipu` | `glm-5.3` |
| Baidu ERNIE (Qianfan) | `OpenAICompatibleConfig::baidu` | `ernie-5.1` |
| Cohere | `OpenAICompatibleConfig::cohere` | `command-a-plus-05-2026` |
| ByteDance Doubao (Volcano Engine Ark) | `OpenAICompatibleConfig::bytedance` | none; deployment-specific |
| Gemini (OpenAI-compatible endpoint) | `OpenAICompatibleConfig::gemini` | `gemini-helium` |

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("XAI_API_KEY")?;
    let model = OpenAICompatible::new(OpenAICompatibleConfig::xai(api_key, "grok-4.7"))?;

    let request = LlmRequest::new(
        "grok-4.7",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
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

`OpenAICompatibleConfig::new(api_key, model).with_base_url(url).with_provider_name(name)` targets
any other endpoint, such as vLLM. Reasoning history is not replayed by default:
`with_reasoning_replay(true)` replays `Part::Thinking` through `reasoning_content`, and
`with_reasoning_replay_field(ReasoningReplayField::Reasoning)` uses the `reasoning` field that
newer vLLM deployments read. Thinking stays separate from the visible message text either way.

Provider `mistral` follows Mistral's native schema: it sends `max_tokens` and `random_seed`, no
`stream_options`, and replays thinking as `thinking` chunks of the assistant `content`
(`ReasoningReplayField::ContentChunks`) by default. Replies whose `content` is a list of
`thinking` and `text` chunks, streamed or not, become `Part::Thinking` and the reply text. See
[Mistral AI](../docs/official_docs/models/providers.md#mistral-ai).

### Amazon Bedrock

The snippet needs the `bedrock` feature.

```rust
use adk_model::bedrock::{BedrockClient, BedrockConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Credentials come from the AWS credential chain. Model IDs are account- and region-specific.
    let model_id = std::env::var("BEDROCK_MODEL")?;
    let model = BedrockClient::new(BedrockConfig::new("us-east-1", model_id)).await?;
    let _ = model;
    Ok(())
}
```

`BedrockClient::new_with_api_key` uses a Bedrock bearer key instead of the credential chain, and
`BedrockClient::from_client` wraps an `aws_sdk_bedrockruntime::Client` the application built.

Requests with tools stream; a model that takes tools only without streaming is called that way
after its first refusal, and so is one the role may not stream. Streaming needs the
`bedrock:InvokeModelWithResponseStream` permission, see
[Bedrock permissions](../docs/official_docs/models/providers.md#bedrock-permissions). Throttling, service failures and timeouts are retried by
`with_retry_config` and trigger `FallbackLlm`. See
[Bedrock errors](../docs/official_docs/models/providers.md#bedrock-errors).

### Azure AI Inference

The snippet needs the `azure-ai` feature.

```rust
use adk_model::azure_ai::{AzureAIClient, AzureAIConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("AZURE_AI_API_KEY")?;
    let model = AzureAIClient::new(AzureAIConfig::new(
        "https://my-endpoint.eastus.inference.ai.azure.com",
        api_key,
        "meta-llama-3.1-8b-instruct",
    ))?;
    let _ = model;
    Ok(())
}
```

## Usage attribution and cost

Every provider sets `LlmResponse::provider` and `LlmResponse::model`, and fills
`UsageMetadata::cost` (USD) from `pricing::PricingCatalog` when the provider reports no cost.
Cached prompt tokens are billed once, Anthropic cache writes by TTL, and long-context tiers apply
where the vendor publishes them. The catalog carries Gemini, OpenAI, Anthropic, DeepSeek, Groq,
Meta Muse, xAI, and Mistral list prices, verified on `pricing::PRICING_EFFECTIVE_DATE`; local
Ollama models cost zero, and unpriced models keep `cost: None`. Built-in tool uses the provider reports (web
search, file search, Google Search grounding) land in `UsageMetadata::builtin_tool_uses`, and their
published per-use fees are added to `cost`: Muse web search at $2.50 per 1,000 queries, and Muse
`code_interpreter` at $0 until its pilot ends at 23:59 UTC on 2027-01-15
(`PricingCatalog::builtin_tool_fee_ends`).

A token count a provider reports as `null` or leaves out reads as zero (`None` for the
breakdowns), and a missing total is the sum of the reported counts. `UsageMetadata::provider_usage`
holds the provider's usage object as received.

```rust
use adk_core::UsageMetadata;
use adk_model::PricingCatalog;

fn main() {
    let usage = UsageMetadata { prompt_token_count: 1_000_000, ..Default::default() };
    let cost = PricingCatalog::standard().cost_usd(Some("openai"), "gpt-4.1-2025-04-14", &usage);
    assert_eq!(cost, Some(2.0));
}
```

`Llm::max_cost_micro_usd` gives an upper bound on a request's cost from the same catalog; a run
with a spend cap refuses a model call that has no bound.

`pricing::RateCard` prices the current-generation models beyond their standard rates: OpenAI's
GPT-6 family by service tier (Fast, Ultrafast, Flex, Batch), cache-write TTL (30 minutes and 12
hours), background window and regional uplift; the OpenAI and Gemini decision endpoints (input
only); GPT-Live sessions per active and standby minute; Gemini Helium and Gemini 4 priority, flex
and batch; and Claude 5 fast mode and batches. A response is priced at the tier its provider
reports serving, and `PricingCatalog::receipt_cost_micro_usd` prices an `adk_core::Receipt`. See
[Rate cards](../docs/official_docs/models/providers.md#rate-cards).

## Behaviour shared by all clients

| Area | Behaviour |
|------|-----------|
| Streaming | A stream that ends before its terminal event, ends mid tool call, or carries an error frame fails with an `AdkError` instead of returning a truncated answer. See "Stream Termination" in [providers.md](../docs/official_docs/models/providers.md#stream-termination) |
| Tool calls | Text-encoded tool calls (Qwen/Hermes, Llama, Mistral Nemo, DeepSeek, DeepSeek-V3 native tokens, Gemma 4, action tags) are recognized only for tools the request declares. Arguments that are not a JSON object are marked with `adk_core::invalid_tool_arguments` instead of becoming `{}`, so the agent answers the call with an error and the model can retry. Chat Completions clients send one `tool` message per function response, and images a tool returns reach every provider |
| Generation config | Temperature, `top_p`, `top_k`, max tokens, stop sequences, seed, penalties, and log probabilities reach the provider where it supports them. The Responses, Anthropic, Bedrock, Groq, Azure AI Inference, DeepSeek, and Muse clients fail with `model.unsupported_config`, naming the field, when a request sets one they cannot honour; the OpenAI-compatible Chat Completions clients send all of them |
| Structured output | `GenerateContentConfig::response_schema` reaches each provider as its own structured-output control: Gemini `responseSchema`, OpenAI strict `response_format` and Responses `text.format`, Anthropic `output_config.format` (objects closed, unsupported bounds dropped), Groq, Azure AI Inference, OpenRouter and Muse `json_schema` `response_format`, DeepSeek `json_object`, Ollama `format`. Bedrock and mistral.rs leave it to the prompt. No client forces a `tool_choice` for it. See [structured output by provider](../docs/official_docs/models/providers.md#structured-output-by-provider) |
| Reasoning effort | `GenerateContentConfig::effort` (`Low`, `Medium`, `High`) sets one call's effort over the client's: Anthropic `output_config.effort` with adaptive thinking, OpenAI `reasoning_effort` and Responses `reasoning.effort`, Gemini `thinking_level`, OpenRouter `reasoning.effort`, DeepSeek `reasoning_effort` at its own level, Groq GPT-OSS `reasoning_effort`. A model without the control, Ollama, Bedrock, and Azure AI Inference ignore it with a debug log. See "Per-Call Reasoning Effort" in [providers.md](../docs/official_docs/models/providers.md#per-call-reasoning-effort) |
| Timeouts | `HttpTimeouts` bounds connecting (30 seconds) and every wait for data (10 minutes) on the OpenAI, OpenAI-compatible, Azure OpenAI, Responses, Azure AI Inference, Groq, DeepSeek, Muse, OpenRouter, OpenCode, Ollama, and Bedrock clients; `with_timeouts` changes both. `GeminiModel::new` applies the same defaults. Anthropic requests are bounded at 10 minutes (`AnthropicConfig::with_request_timeout`) |
| Retry | Exponential backoff for 408, 429, 500, 502–504, 520–524, and 529 (`RetryConfig`); a `Retry-After` delay, or on Gemini a `google.rpc.RetryInfo` `retryDelay`, is honoured up to `RetryConfig::max_server_delay` |
| Quota and credit | An account out of quota or credit fails with `ErrorCategory::ResourceExhausted` and is not retried: OpenAI `insufficient_quota` and spend-limit errors (sent as HTTP 429), Anthropic `billing_error`, and any HTTP 402 |
| Policy stops | A provider's safety stop (`AdkError::policy_stop`, code `model.policy_stop`) is final: `RetryConfig` never retries it and `FallbackLlm` never sends the request to another model |
| Credentials | Provider configs redact the API key in `Debug` output and omit it when serialized |
| Error privacy | An error message quotes at most 512 bytes of an upstream error body, and clients log a failure's code, category, and status, never its message or a response body. See [Errors in spans and logs](../docs/official_docs/observability/telemetry.md#errors-in-spans-and-logs) |
| Telemetry | Token usage is recorded on `gen_ai.usage.*` span fields through `adk-telemetry` |
| Request adapters | `with_request_adapter` on the OpenAI-compatible, Responses, and Anthropic clients edits the JSON body and headers of each attempt, retries included |
| Response headers | `OpenAIResponsesClient::with_response_observer` receives the raw headers of each generation attempt, failed attempts and retries included, before the body is read; it does not run for background polling |

Provider adapters keep native search and reasoning history, citations, usage, and multimodal tool
results. A streaming snapshot with `provider_metadata.content_complete` set to `true` replaces the
deltas before it.

## Model fallback

`FallbackLlm` tries an ordered list of models of any provider, moving to the next one on a
configured `FallbackTrigger`: by default rate limits, timeouts, outages, unknown or retired model
ids and spent quotas; refusals, context overflow and auth failures on request. A model that has
streamed a response keeps the turn. Under a run, every attempt counts against the run budget and
is committed in the spend ledger under its own provider, and a fallback is marked in
`provider_metadata["fallback"]`. See [Model fallback](../docs/official_docs/models/fallback.md).

```rust
use std::sync::Arc;
use adk_model::{FallbackLlm, FallbackTrigger, ScriptedLlm, ScriptedResponse};

fn main() {
    let primary = Arc::new(ScriptedLlm::new("claude-sonnet-5-5", Vec::<ScriptedResponse>::new()));
    let backup = Arc::new(ScriptedLlm::new("gemini-3.7-flash", Vec::<ScriptedResponse>::new()));
    let model = FallbackLlm::builder(primary)
        .fallback(backup)
        .fall_back_on(FallbackTrigger::Refusal)
        .build();
    assert_eq!(model.models().len(), 2);
}
```

## Model routing

`RoutedLlm` holds one client per route, ordered from the cheapest model to the most capable,
and sends each request to one of them. See [Model routing](../docs/official_docs/models/routing.md).

| Signal | Route |
|--------|-------|
| `RequestOptions::model` names a route, or the model of exactly one route | That route alone; an unknown name fails with `model.routed.unknown_model`, a model several routes share with `model.routed.ambiguous_model` |
| The `DecisionRouter`'s decision model answers the `route` choice question | The most likely route; the router remembers its recent choices, so a tool loop pays for one decision |
| The answer is `Unsure`, or below `with_min_confidence` | The next route |
| No answer: refused, unavailable, blocked, failed, or not a choice over every route | The no-answer route, the last unless `no_answer_route` names another |
| No router | The default route, the first unless `default_route` names another |
| The serving route fails on an escalation trigger before its first response | The next route, as in `FallbackLlm` |

A policy stop (`model.policy_stop`) from a route or from the decision model is returned as is and
never reaches another route. Every complete response carries `provider_metadata["routed"]`
with the route, its model, the reason and the decision's confidence.

```rust
use std::sync::Arc;
use adk_core::PromptedDecisionModel;
use adk_model::{DecisionRouter, Route, RoutedLlm, ScriptedLlm, ScriptedResponse};

fn main() -> adk_core::Result<()> {
    let fast = Arc::new(ScriptedLlm::new("gemini-3.5-flash-lite", Vec::<ScriptedResponse>::new()));
    let deep = Arc::new(ScriptedLlm::new("gemini-4-carbon", Vec::<ScriptedResponse>::new()));
    let model = RoutedLlm::builder()
        .route(Route::new("fast", fast.clone()).with_description("Short factual questions"))
        .route(Route::new("deep", deep).with_description("Multi-step reasoning and code"))
        .router(DecisionRouter::new(Arc::new(PromptedDecisionModel::new(fast))).with_min_confidence(0.7))
        .build()?;
    assert_eq!(model.routes().len(), 2);
    Ok(())
}
```

## Decision backends

The `systemone` feature adds three `adk_core::DecisionModel` backends, each checked against its
`DecisionProfile` before sending and metered with a receipt. See
[System One, vLLM and Logprob Decision Backends](../docs/official_docs/models/systemone.md).

| Backend | Endpoint | Readout |
|---------|----------|---------|
| `SystemOneDecisionModel::new` | System One `POST /v1/systemone`: state, positional images, questions keyed by name | `Native`, normalised-entropy confidence |
| `SystemOneDecisionModel::vllm_decisions` | vLLM's text-only `POST /v1/decisions`; a `refusal` answer is `Refused`, HTTP 501 leaves every question `Unavailable` | `LogprobReadout`, normalised-entropy confidence |
| `LogprobDecisionModel` | Any OpenAI-compatible chat endpoint with `top_logprobs`, one call per question, 64 questions by default; labels sharing a first character (case-insensitive) fail with `LOGPROB_LABEL_TOKENS_CODE` | `LogprobReadout`, softmax over the option labels, provider-defined confidence |

```rust,no_run
use adk_core::{DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
use adk_model::SystemOneDecisionModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = SystemOneDecisionModel::new("http://localhost:8000/v1", "jev-1.16")?;
    let request = DecisionRequest::new("")
        .with_state(Part::text_part("The export button does nothing since the update."))
        .with_question(NamedQuestion::new("bug", "Is a bug reported?", QuestionKind::binary()))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::choice(["billing", "support"]),
        ));
    let response = model.decide(request).await?;
    assert_eq!(response.answers.len(), 2);
    Ok(())
}
```

## Test doubles

`ScriptedLlm` answers each call with the next `ScriptedResponse` (text, function calls, streamed
chunks, a stream error, a failed call, usage) and records every request; a call past the script
fails with `SCRIPT_EXHAUSTED_CODE`. `MockLlm` replays the same responses on every call.

```rust
use adk_core::{Content, Llm, LlmRequest};
use adk_model::{ScriptedLlm, ScriptedResponse};
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = ScriptedLlm::new("scripted", vec![ScriptedResponse::text("Mars.")]);
    let request = LlmRequest::new("scripted", vec![Content::new("user").with_text("Name a planet.")]);
    let response = model.generate_content(request, false).await?.next().await.ok_or("no response")??;
    assert_eq!(response.content.and_then(|c| c.parts[0].text().map(str::to_string)).as_deref(), Some("Mars."));
    assert_eq!(model.requests().len(), 1);
    Ok(())
}
```

## Feature flags

| Feature | Enables |
|---------|---------|
| `gemini` (default) | `GeminiModel` over `adk-gemini` |
| `gemini-vertex` | Gemini on Vertex AI |
| `gemini-interactions` | Gemini Interactions API transport (Beta) |
| `openai` | `OpenAIClient`, `OpenAIResponsesClient`, `AzureOpenAIClient`, `OpenAICompatible` |
| `openai-ws` | Responses API WebSocket transport (`WsTransport`) |
| `openai-conversations` | Conversations API client (`ConversationsClient`) |
| `openai-responses-full` | `openai-ws` and `openai-conversations` |
| `anthropic` | `AnthropicClient` over `adk-anthropic` |
| `deepseek` | `DeepSeekClient` |
| `muse` | `MuseClient` and the Muse media, files and Responses clients |
| `muse-responses` | `MuseApi::Responses` through the Open Responses engine (implies `muse`, `openai`) |
| `muse-realtime` | `MuseRealtimeAsrClient`, live transcription over Meta's realtime WebSocket (implies `muse`) |
| `groq` | `GroqClient` |
| `ollama` | `OllamaModel` |
| `openrouter` | `OpenRouterClient` |
| `opencode` | `OpenCodeClient` (implies `openai`, `anthropic`, `gemini`) |
| `bedrock` | `BedrockClient` |
| `azure-ai` | `AzureAIClient` |
| `systemone` | `SystemOneDecisionModel` (System One, vLLM `/v1/decisions`) and `LogprobDecisionModel`, decision backends |
| `gemini-decisions` | `GeminiDecisionModel`, Gemini Decisions as a decision backend (implies `gemini`) |
| `all-providers` | `gemini`, `openai`, `anthropic`, `deepseek`, `ollama`, `groq`, `muse`, `openrouter`, `opencode`, `bedrock`, `azure-ai` |

The `openai` feature turns on `async-openai`'s `byot` feature. An application that also calls
`async-openai` directly must set `stream` on its own streaming requests.

## Environment variables

The snippets above read their keys from these variables. Only `GeminiModel::from_env` reads the
environment itself; `BedrockClient::new` uses the AWS credential chain.

| Provider | Variable |
|----------|----------|
| Gemini | `GOOGLE_API_KEY` or `GEMINI_API_KEY` |
| OpenAI | `OPENAI_API_KEY` |
| Anthropic | `ANTHROPIC_API_KEY` |
| DeepSeek | `DEEPSEEK_API_KEY` |
| Groq | `GROQ_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| OpenCode | `OPENCODE_API_KEY` |
| xAI | `XAI_API_KEY` |
| Azure AI Inference | `AZURE_AI_API_KEY` |
| Amazon Bedrock | AWS credential chain, for example `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |

## Related crates

- [adk-rust](https://crates.io/crates/adk-rust) — umbrella crate
- [adk-core](https://crates.io/crates/adk-core) — the `Llm` trait
- [adk-agent](https://crates.io/crates/adk-agent) — `LlmAgent` and other agents
- [adk-gemini](https://crates.io/crates/adk-gemini) — the Gemini client behind `GeminiModel`
- [adk-anthropic](https://crates.io/crates/adk-anthropic) — the Anthropic client behind `AnthropicClient`

## License

Apache-2.0

## Part of ADK-Rust

This crate is part of the [ADK-Rust](https://adk-rust.com) framework for building AI agents in Rust.
