# OpenAI GPT-6

The GPT-6 line runs on `OpenAIResponsesClient` (`/v1/responses`, feature `openai`). This guide
covers which model to choose, what the client changes in a request for each model, the GPT-6
features ADK-Rust supports, and what to change when moving an application from GPT-5.6.
[OpenAI Responses API](openai-responses.md) is the reference for every option named here.

## Model Selection

| Model | Catalog role | Effort levels | Tiers | Choose it for |
|-------|--------------|---------------|-------|---------------|
| `gpt-6.2-sol` | Default (`catalog::OPENAI_DEFAULT`) | `low` to `max` | Standard, Fast, Ultrafast, Batch | General agent work at `medium` effort; computer use |
| `gpt-6.3-astra` | Flagship (`catalog::OPENAI_FLAGSHIP`) | `low` to `max` | Standard, Fast, Batch | Cross-service debugging, mockups and research; audio and video input; async tools; persistent reasoning |
| `gpt-6.2-astra` | Flagship | `low` to `max` | Standard, Fast, Ultrafast, Batch | Flagship work with Ultrafast serving; async tools |
| `gpt-6-astra` | Flagship | `low` to `max` | Standard, Fast, Ultrafast, Flex, Batch | Flagship work at Flex rates; async tools |
| `gpt-6.1-sol` | Balanced | `low` to `max` | Standard, Fast, Ultrafast, Flex, Batch | Balanced work at Flex rates |
| `gpt-6.1-terra` | Balanced (`catalog::OPENAI_FAST`) | `none`, `low` to `max` | Standard, Fast, Flex, Batch | Fast turns that may skip reasoning; computer use |
| `gpt-6-sol` | Balanced | `none`, `low` to `max` | Standard, Fast, Flex, Batch | Balanced work that may skip reasoning |
| `gpt-6-luna` | Economy (`catalog::OPENAI_ECONOMY`) | `none`, `low` to `max` | Standard, Fast, Flex, Batch | High-volume work; the default decision model (`catalog::OPENAI_DECISION_DEFAULT`) |

Fast is `ServiceTier::Priority`. No GPT-6 model takes `minimal`. `Batch` is priced in the
rate cards for OpenAI's Batch API; as a request's `service_tier` it fails with
`model.openai_responses.service_tier_unsupported`.

`adk_model::catalog::capabilities` returns each model's row, with its context and output
limits from the pricing catalog:

```rust
use adk_model::catalog::{CapabilitySupport, capabilities};

fn runs_async_tools(model: &str) -> bool {
    capabilities("openai", model).is_some_and(|row| {
        matches!(row.async_tools, CapabilitySupport::Supported | CapabilitySupport::Beta)
    })
}
```

## Request Shaping by Model

The client reads the model's row before sending, so one agent configuration runs across the
line:

| Model | `temperature`, `top_p` | System text | Async tools | Persistent reasoning |
|-------|------------------------|-------------|-------------|----------------------|
| `gpt-6.3-astra` | Left out | Leading `developer` message | Yes | Beta |
| `gpt-6.2-astra` | Left out | Leading `developer` message | Yes | No |
| `gpt-6.2-sol` | Left out | Leading `developer` message | No | No |
| `gpt-6-astra` | Left out | `instructions` | Yes | No |
| `gpt-6.1-sol`, `gpt-6-sol`, `gpt-6.1-terra`, `gpt-6-luna` | Sent | `instructions` | No | No |

Every GPT-6 model takes `configuration_update` items, the three compaction modes and message
phases. GPT-6.2 and later append `instructions` after the input and bill them uncached, so the
client sends system text as a leading `developer` message inside the cached prefix; a request
chained with `previous_response_id` keeps `instructions`. An effort the row does not list is
clamped, or refused under `EffortPolicy::Refuse`.

## GPT-6 Features

| Feature | How to use it | Reference |
|---------|---------------|-----------|
| Neutral request options | `adk_core::RequestOptions`: effort (`max` included), tool choice, service tier, prompt cache, end user | [Request Options](openai-responses.md#request-options) |
| Mid-conversation changes | An `adk_core::ConfigChange` in a model turn becomes a `configuration_update` item | [Configuration Changes](openai-responses.md#configuration-changes) |
| Compaction | `CompactionPolicy::Auto`, `OnDemand` or `Standalone` | [Compaction](openai-responses.md#compaction) |
| Persistent reasoning | `persistent_reasoning: true` in the `openai` extension (`gpt-6.3-astra`) | [Persistent Reasoning](openai-responses.md#persistent-reasoning) |
| Async tools | A long-running tool; `Runner::deliver_tool_result` delivers its result | [Async Tools](openai-responses.md#async-tools) |
| Client-executed calls | A tool declared with `x-adk-openai-tool` (`shell`, `apply_patch`, `computer`, `custom`, client `tool_search`, MCP approvals) runs through the governed tool path | [Client-Executed Calls](openai-responses.md#client-executed-calls) |
| Audio and video input | Audio parts become `input_audio`; a video Files API ID becomes `input_video_reference` with `video_read` | [Media Inputs](openai-responses.md#media-inputs) |
| New item types | Items the client does not model replay unchanged as `adk_core::OpaqueItem` parts | [Output Items and Replay](openai-responses.md#output-items-and-replay) |
| Terminal states | `steered` and `reasoning_deadline_exceeded` finish with `FinishReason::Steered` and `FinishReason::DeadlineExceeded`; misalignment and cyber stops fail with `model.policy_stop`, never retried | [Error Handling](openai-responses.md#error-handling) |
| Served model and tier | `LlmResponse::model` and the receipt name the model and tier that served the call | [Provider Metadata](openai-responses.md#provider-metadata) |

```rust
use adk_core::{EffortLevel, LlmRequest, RequestOptions, ServiceTier};
use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};

fn client(api_key: &str) -> Result<OpenAIResponsesClient, adk_core::AdkError> {
    OpenAIResponsesClient::new(OpenAIResponsesConfig::new(api_key, "gpt-6.3-astra"))
}

fn options(request: &mut LlmRequest) {
    RequestOptions::new()
        .with_effort(EffortLevel::High)
        .with_service_tier(ServiceTier::Priority)
        .apply_to_request(request);
}
```

## Migrating from GPT-5.6

| GPT-5.6 practice | GPT-6 |
|------------------|-------|
| `temperature` and `top_p` set on the agent | Left out on `gpt-6-astra`, `gpt-6.2-*` and `gpt-6.3-astra`, logged at debug level; remove them from shared configurations |
| `none` or `minimal` effort | The Astra models, `gpt-6.2-sol` and `gpt-6.1-sol` take `low` at least; start at `medium` and use `low` where you used `none` |
| System instruction in `instructions` | Sent as a leading `developer` message on 6.2 and later, so it stays in the cached prefix |
| Changing tools or effort by starting a new conversation | Record an `adk_core::ConfigChange`; the cached prefix stays valid |
| Polling a status tool for long work | Mark the tool long-running and deliver its result with `Runner::deliver_tool_result`; Astra models run it asynchronously |
| `computer-use-preview` | Shut down on 2026-07-23; declare the GA `computer` tool |
| `OpenAIClient` (Chat Completions) | `OpenAIResponsesClient`, which carries every feature in this guide; Chat Completions rejects `Max` effort |

> **Note:** a response can end `incomplete` with no visible text when it reaches
> `max_output_tokens` during reasoning. Leave at least 25,000 output tokens for reasoning
> models.

## Related

- [OpenAI Responses API](openai-responses.md) — the client reference
- [Model Providers](providers.md) — every provider and its feature flag
- [Tool Authorization](../security/tool-authorization.md) — the governed tool path client-executed calls run through
