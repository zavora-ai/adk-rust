//! DeepSeek provider implementation for ADK.
//!
//! Supports DeepSeek V4 models and legacy models:
//!
//! | Model | Description | Thinking |
//! |-------|-------------|----------|
//! | `deepseek-flash` | Default; fast, cost-efficient, vision-capable | On by default; effort `none` turns it off |
//! | `deepseek-v4-pro` | Strongest reasoning, text only | On by default; effort `none` turns it off |
//!
//! # Features
//!
//! - **Thinking Mode**: Chain-of-thought reasoning with `reasoning_content`, streamed as it
//!   arrives
//! - **Reasoning Effort**: Control thinking depth (`none`, `low`, `high` or `max`), per client
//!   with [`DeepSeekClient::with_effort`] or per call with a request's effort
//! - **Tool Calling**: Full function/tool calling, including in thinking mode; on
//!   `deepseek-flash`, images a tool returns stay in its `tool` message
//! - **Strict Tool Mode** (beta): Model strictly follows JSON schema for tool args
//! - **Streaming**: Real-time streaming responses with reasoning chunks
//! - **Request options**: `safety_check` ([`DeepSeekClient::with_safety_check`] or
//!   `extensions["deepseek"]["safety_check"]`), `user_id` from `RequestOptions::end_user`,
//!   `tool_choice` from `RequestOptions::tool_choice` (a forced choice is refused in thinking
//!   mode, which DeepSeek answers with HTTP 400), and `title` through
//!   `extensions["deepseek"]["title"]`, returned in `provider_metadata["deepseek"]["title"]`
//! - **Prefix Caching**: Automatic disk-based KV cache (server-side, zero config)
//! - **JSON Output**: `GenerateContentConfig::response_schema` turns on DeepSeek's
//!   JSON Output (`response_format: {"type": "json_object"}`). Chat Completions has no
//!   `json_schema` mode, so the schema itself is enforced by the agent's validation; a reply
//!   DeepSeek blanked, which it sends in place of invalid JSON, fails with the retryable
//!   `model.deepseek.blank_json_output`. For schema enforcement by the provider, use
//!   `OpenAIResponsesClient` (feature `openai`) on `https://api.deepseek.com`, which sends the
//!   schema as `text.format: {"type": "json_schema"}`
//! - **Discovery**: [`DeepSeekClient::list_models`] reads `/models` (limits, modalities,
//!   effort levels) and [`DeepSeekClient::balance`] reads `/user/balance`
//! - **Files**: [`DeepSeekFiles`] uploads, lists, retrieves and deletes files; a
//!   `Part::FileData` whose `file_uri` is a file ID (`file-…`) is sent by reference
//! - **Anthropic API**: Compatible endpoint at `https://api.deepseek.com/anthropic`
//!
//! # V4 Quick Start
//!
//! ```rust,ignore
//! use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekEffort, ReasoningEffort};
//!
//! // V4 Pro with max reasoning effort
//! let pro = DeepSeekClient::new(
//!     DeepSeekConfig::v4_pro("api-key")
//!         .with_reasoning_effort(ReasoningEffort::Max)
//! )?;
//!
//! // Flash (fast, vision-capable; thinks at `high` by default)
//! let flash = DeepSeekClient::v4_flash("api-key")?;
//!
//! // Flash with light reasoning on every call
//! let light = DeepSeekClient::v4_flash("api-key")?.with_effort(DeepSeekEffort::Low);
//!
//! // V4 Pro with strict tool mode (beta)
//! let strict = DeepSeekClient::new(
//!     DeepSeekConfig::v4_pro("api-key")
//!         .with_strict_tools()
//! )?;
//! ```
//!
//! # Legacy (backward compatible)
//!
//! ```rust,ignore
//! let chat = DeepSeekClient::chat("api-key")?;
//! let reasoner = DeepSeekClient::reasoner("api-key")?;
//! ```
//!
//! # Thinking Mode
//!
//! V4 models default to thinking enabled. The model outputs chain-of-thought
//! reasoning (`reasoning_content`) before the final answer. Control it with:
//!
//! - `ThinkingMode::Enabled` / `ThinkingMode::Disabled` — explicit toggle
//! - `ReasoningEffort::High` / `ReasoningEffort::Max` — thinking depth
//! - [`DeepSeekEffort`] with [`DeepSeekClient::with_effort`] — every level, `None` turning
//!   thinking off
//!
//! A request's effort (`adk_core::RequestOptions::effort`, else
//! `GenerateContentConfig::effort`) wins for that call: `none` turns thinking off, `low`,
//! `high` and `max` are sent as they are, and `minimal`, `medium` and `xhigh` are sent as the
//! API aliases them (`low`, `high`, `high`), or refused with `model.deepseek.effort_unsupported`
//! under `EffortPolicy::Refuse`. A client that turned thinking off ignores it.
//!
//! `max_tokens` counts thinking tokens. With no cap the server allows 64K tokens with thinking
//! and 128K at `max`. In thinking mode, `temperature` and `top_p` are ignored by the API, and
//! the client never sends `presence_penalty` or `frequency_penalty`, which DeepSeek ignores in
//! every mode.
//!
//! # Failures after HTTP 200
//!
//! A generation that fails after the response starts fails the call with the usage DeepSeek
//! billed for it (`AdkError::usage_metadata`): a body or final stream chunk carrying `error`
//! as `model.deepseek.stream_error`, and `finish_reason: "insufficient_system_resource"` as
//! `model.deepseek.insufficient_system_resource`, both retryable `Unavailable` unless the error
//! names another category. `finish_reason: "aborted"` ends the response with
//! `interrupted: true`.
//!
//! # Web search
//!
//! The Chat Completions endpoint this client uses accepts function tools only, so
//! [`Llm::native_web_search`](adk_core::Llm::native_web_search) reports none. DeepSeek runs
//! web search on its Responses endpoint for `deepseek-v4-pro` (an
//! `OpenAIResponsesClient` with base URL [`DEEPSEEK_API_BASE`] and
//! `adk_tool::DeepSeekWebSearchTool`) and on its Anthropic-compatible endpoint (below, with
//! `adk_tool::WebSearchTool`); both clients report it. See
//! <https://api-docs.deepseek.com/guides/responses_api>.
//!
//! # Anthropic API Compatibility
//!
//! DeepSeek V4 also exposes an Anthropic-compatible endpoint. You can use
//! `adk_model::AnthropicClient` pointed at `https://api.deepseek.com/anthropic`
//! with a DeepSeek API key:
//!
//! ```rust,ignore
//! use adk_model::anthropic::{AnthropicClient, AnthropicConfig};
//!
//! let config = AnthropicConfig::new("deepseek-api-key", "deepseek-v4-pro")
//!     .with_base_url("https://api.deepseek.com/anthropic");
//! let client = AnthropicClient::new(config)?;
//! ```

mod client;
mod config;
mod convert;
mod discovery;
mod files;

pub use client::DeepSeekClient;
pub use config::{
    DEEPSEEK_ANTHROPIC_API_BASE, DEEPSEEK_API_BASE, DEEPSEEK_BETA_API_BASE, DeepSeekConfig,
    DeepSeekEffort, DeepSeekSafety, ReasoningEffort, ThinkingMode,
};
pub use discovery::{
    DeepSeekApiCapabilities, DeepSeekBalance, DeepSeekBalanceInfo, DeepSeekEffortInfo,
    DeepSeekMessagesCapabilities, DeepSeekModelInfo,
};
pub use files::{DeepSeekFile, DeepSeekFilePurpose, DeepSeekFiles};
