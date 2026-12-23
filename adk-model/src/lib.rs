//! # adk-model
//!
//! LLM provider clients for ADK-Rust. Every client implements [`adk_core::Llm`], so agents and
//! runners accept any of them.
//!
//! ## Providers
//!
//! | Client | Provider | Feature |
//! |--------|----------|---------|
//! | [`GeminiModel`] | Google Gemini (AI Studio, Vertex AI with `gemini-vertex`) | `gemini` (default) |
//! | `OpenAIClient` | OpenAI Chat Completions | `openai` |
//! | `openai::OpenAIResponsesClient` | OpenAI Responses API | `openai` |
//! | `AzureOpenAIClient` | Azure OpenAI | `openai` |
//! | `OpenAIDecisionModel` | OpenAI Decisions on `gpt-6-luna`: an [`adk_core::DecisionModel`], not an `Llm` | `openai` |
//! | `OpenAICompatible` | Any OpenAI-compatible endpoint, with presets for xAI, Fireworks AI, Together AI, Mistral AI, Perplexity, Cerebras, SambaNova, OrcaRouter, Vultr Serverless Inference, API Route, MiniMax, Zhipu AI, Baidu, Cohere, ByteDance, and Gemini | `openai` |
//! | `AnthropicClient` | Anthropic Claude | `anthropic` |
//! | `DeepSeekClient` | DeepSeek | `deepseek` |
//! | `GroqClient` | Groq | `groq` |
//! | `MuseClient` | Meta Muse Spark | `muse` |
//! | `OllamaModel` | Ollama (local) | `ollama` |
//! | `OpenRouterClient` | OpenRouter, with its native chat, responses, routing, discovery, and credits APIs | `openrouter` |
//! | `OpenCodeClient` | OpenCode Go and Zen | `opencode` |
//! | `BedrockClient` | Amazon Bedrock | `bedrock` |
//! | `AzureAIClient` | Azure AI Inference | `azure-ai` |
//! | [`FallbackLlm`] | An ordered chain of any of the above, each tried when the one before it fails | always |
//! | [`RoutedLlm`] | Several of the above, one per request: chosen by a decision model or named in `RequestOptions::model`, escalating when unsure or failed | always |
//! | [`ScriptedLlm`] | Test double that answers each call with the next scripted reply and records every request | always |
//! | [`MockLlm`] | Test double that replays the same responses on every call | always |
//!
//! Transport and option features add to a provider:
//!
//! | Feature | Enables |
//! |---------|---------|
//! | `gemini-interactions` | `GeminiModel::use_interactions_api`, the Gemini Interactions API transport (Beta) |
//! | `openai-ws` | The Responses API WebSocket transport (`WsTransport`) |
//! | `openai-conversations` | The Conversations API client (`ConversationsClient`) |
//! | `openai-responses-full` | `openai-ws` and `openai-conversations` |
//! | `muse-responses` | `MuseApi::Responses` through the Open Responses engine; implies `muse` and `openai` |
//! | `muse-realtime` | `MuseRealtimeAsrClient`, live transcription over Meta's realtime WebSocket; implies `muse` |
//! | `all-providers` | `gemini`, `openai`, `anthropic`, `deepseek`, `ollama`, `groq`, `muse`, `openrouter`, `opencode`, `bedrock` and `azure-ai` |
//!
//! The `systemone` feature adds decision backends ([`adk_core::DecisionModel`]):
//! `SystemOneDecisionModel` for System One servers and vLLM's `/v1/decisions`, and
//! `LogprobDecisionModel`, a label-token readout over any OpenAI-compatible chat endpoint.
//! The `gemini-decisions` feature adds `GeminiDecisionModel`, over Gemini Decisions on AI Studio
//! and Google Cloud; it implies `gemini`.
//!
//! [`catalog`] holds the recommended model per provider and the lifecycle of known model IDs;
//! [`pricing::PricingCatalog`] prices usage for every provider.
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use adk_core::{Content, Llm, LlmRequest};
//! use adk_model::GeminiModel;
//! use futures::StreamExt;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let model = GeminiModel::new(std::env::var("GOOGLE_API_KEY")?, "gemini-helium")?;
//! let request = LlmRequest::new(
//!     "gemini-helium",
//!     vec![Content::new("user").with_text("Name one planet in a short sentence.")],
//! );
//!
//! let mut responses = model.generate_content(request, false).await?;
//! while let Some(response) = responses.next().await {
//!     if let Some(content) = response?.content {
//!         for part in &content.parts {
//!             if let Some(text) = part.text() {
//!                 print!("{text}");
//!             }
//!         }
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Other providers
//!
//! Each client is built from its config and used the same way:
//!
//! ```rust,no_run
//! # #[cfg(all(feature = "openai", feature = "anthropic", feature = "deepseek"))]
//! # fn main() -> Result<(), adk_core::AdkError> {
//! use adk_model::anthropic::{AnthropicClient, AnthropicConfig};
//! use adk_model::deepseek::DeepSeekClient;
//! use adk_model::openai::{OpenAIClient, OpenAIConfig, OpenAIResponsesClient, OpenAIResponsesConfig};
//! use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
//!
//! let chat = OpenAIClient::new(OpenAIConfig::new("sk-...", "gpt-6.1-sol"))?;
//! let responses = OpenAIResponsesClient::new(OpenAIResponsesConfig::new("sk-...", "gpt-6.1-sol"))?;
//! let claude = AnthropicClient::new(AnthropicConfig::new("sk-ant-...", "claude-sonnet-5-5"))?;
//! let deepseek = DeepSeekClient::v4_flash("sk-...")?;
//! let grok = OpenAICompatible::new(OpenAICompatibleConfig::xai("xai-...", "grok-4.7"))?;
//! # let _ = (chat, responses, claude, deepseek, grok);
//! # Ok(())
//! # }
//! # #[cfg(not(all(feature = "openai", feature = "anthropic", feature = "deepseek")))]
//! # fn main() {}
//! ```
//!
//! ## Test doubles
//!
//! ```rust
//! use adk_core::{Content, Llm, LlmRequest};
//! use adk_model::{ScriptedLlm, ScriptedResponse};
//! use futures::StreamExt;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let model = ScriptedLlm::new("scripted", vec![ScriptedResponse::text("Mars.")]);
//! let request = LlmRequest::new("scripted", vec![Content::new("user").with_text("Name a planet.")]);
//!
//! let response = model.generate_content(request, false).await?.next().await.ok_or("no response")??;
//! assert_eq!(response.content.unwrap().parts[0].text(), Some("Mars."));
//! assert_eq!(model.requests().len(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! ## OpenRouter scope boundary
//!
//! `OpenRouterClient`'s native methods cover model discovery and credits, exact chat and
//! responses payloads, routing and fallback, plugins, and built-in tools. Its [`adk_core::Llm`]
//! adapter covers streaming, reasoning parts, tool calling, and multimodal requests, takes
//! OpenRouter tuning through `openrouter::OpenRouterRequestOptions`, and maps responses into
//! the generic [`adk_core::LlmResponse`] shape.

#![allow(clippy::result_large_err)]
#![deny(missing_docs)]

#[cfg(feature = "anthropic")]
pub mod anthropic;
pub(crate) mod attachment;
#[cfg(feature = "azure-ai")]
pub mod azure_ai;
#[cfg(feature = "bedrock")]
pub mod bedrock;
/// Curated provider model catalog, lifecycle metadata, and recommended defaults.
pub mod catalog;
#[cfg(any(feature = "openai", feature = "gemini-decisions", feature = "systemone"))]
mod decision_answers;
#[cfg(feature = "deepseek")]
pub mod deepseek;
#[cfg(any(
    feature = "anthropic",
    feature = "azure-ai",
    feature = "deepseek",
    feature = "gemini",
    feature = "groq",
    feature = "muse",
    feature = "ollama",
    feature = "openai",
    feature = "openrouter"
))]
mod error_metadata;
pub mod fallback;
/// Gemini model provider (Google AI Studio and Vertex AI).
#[cfg(feature = "gemini")]
pub mod gemini;
#[cfg(any(
    feature = "openai",
    feature = "anthropic",
    feature = "bedrock",
    feature = "groq",
    feature = "muse",
    feature = "deepseek",
    feature = "azure-ai",
    feature = "gemini-interactions",
    feature = "openrouter",
    feature = "ollama"
))]
mod generation_config;
#[cfg(feature = "groq")]
pub mod groq;
/// Connect and idle timeouts for the HTTP transport of model clients.
pub mod http_timeouts;
/// Mock LLM for testing without real API calls.
pub mod mock;
#[cfg(feature = "muse")]
pub mod muse;
#[cfg(feature = "ollama")]
pub mod ollama;
#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "openai")]
pub mod openai_compatible;
#[cfg(feature = "openai")]
pub mod openai_decisions;
#[cfg(feature = "opencode")]
pub mod opencode;
#[cfg(feature = "openrouter")]
pub mod openrouter;
/// Conversion outcomes for content parts sent to a provider.
pub mod part_conversion;
pub mod pricing;

/// Canonical provider identifiers and metadata.
pub mod provider;
/// Retry logic with exponential backoff for transient provider errors.
pub mod retry;
/// Decision routing across several models, with per-request override and escalation.
pub mod routed;
/// Scripted LLM test double with per-call replies and request capture.
pub mod scripted;
#[cfg(any(
    feature = "openai",
    feature = "deepseek",
    feature = "azure-ai",
    feature = "groq",
    feature = "muse",
    feature = "ollama"
))]
mod sse;
#[cfg(any(
    feature = "openai",
    feature = "deepseek",
    feature = "azure-ai",
    feature = "groq",
    feature = "muse",
    feature = "ollama",
    feature = "openrouter"
))]
mod stream_error;
#[cfg(feature = "systemone")]
pub mod systemone;
pub mod telemetry;
#[cfg(any(
    feature = "openai",
    feature = "anthropic",
    feature = "deepseek",
    feature = "gemini-interactions",
    feature = "groq",
    feature = "muse",
    feature = "bedrock",
    feature = "azure-ai",
    feature = "openrouter"
))]
pub(crate) mod tool_args;
pub mod tool_call_parser;
#[cfg(any(
    feature = "openai",
    feature = "ollama",
    feature = "deepseek",
    feature = "groq",
    feature = "muse",
    feature = "bedrock",
    feature = "azure-ai",
    feature = "openrouter"
))]
pub(crate) mod tool_result;
#[cfg(any(
    feature = "openai",
    feature = "ollama",
    feature = "deepseek",
    feature = "groq",
    feature = "muse"
))]
pub(crate) mod usage_json;
pub mod usage_tracking;

#[cfg(feature = "anthropic")]
pub use anthropic::AnthropicClient;
#[cfg(feature = "azure-ai")]
pub use azure_ai::{AzureAIClient, AzureAIConfig};
#[cfg(feature = "bedrock")]
pub use bedrock::{BedrockClient, BedrockConfig};
#[cfg(feature = "deepseek")]
pub use deepseek::{DeepSeekClient, DeepSeekConfig};
pub use fallback::{FallbackLlm, FallbackLlmBuilder, FallbackTrigger};
#[cfg(feature = "gemini")]
pub use gemini::GeminiModel;
#[cfg(feature = "gemini-decisions")]
pub use gemini::{GEMINI_DECISIONS_PROVIDER, GeminiDecisionModel};
#[cfg(feature = "groq")]
pub use groq::{GroqClient, GroqConfig};
pub use http_timeouts::HttpTimeouts;
pub use mock::MockLlm;
#[cfg(feature = "muse")]
pub use muse::{
    FileObject, ImageData, ImageOptions, ImagesResponse, MuseApi, MuseAsrClient, MuseClient,
    MuseConfig, MuseFilesClient, MuseImagesClient, MuseResponsesClient, ResponseObject,
    ResponseRequest, TranscribeOptions, Transcript, TranscriptSegment,
};
#[cfg(feature = "ollama")]
pub use ollama::{OllamaConfig, OllamaModel};
#[cfg(feature = "openai")]
pub use openai::{
    AzureConfig, AzureOpenAIClient, OpenAIClient, OpenAIConfig, OpenAIResponsesClient,
    OpenAIResponsesConfig, ReasoningEffort,
};
#[cfg(feature = "openai")]
pub use openai_compatible::{OpenAICompatible, OpenAICompatibleConfig, ReasoningReplayField};
#[cfg(feature = "openai")]
pub use openai_decisions::{OPENAI_DECISIONS_PROVIDER, OpenAIDecisionModel};
#[cfg(feature = "opencode")]
pub use opencode::{OpenCodeApi, OpenCodeClient, OpenCodeConfig, OpenCodeService};
#[cfg(feature = "openrouter")]
pub use openrouter::{OpenRouterApiMode, OpenRouterClient, OpenRouterConfig};
pub use pricing::PricingCatalog;
pub use provider::ModelProvider;
pub use retry::RetryConfig;
pub use retry::ServerRetryHint;
pub use routed::{DecisionRouter, Route, RouteReason, RoutedLlm, RoutedLlmBuilder};
pub use scripted::{SCRIPT_EXHAUSTED_CODE, ScriptedLlm, ScriptedResponse};
#[cfg(feature = "systemone")]
pub use systemone::{
    LOGPROB_LABEL_TOKENS_CODE, LabelStyle, LogprobDecisionModel, SystemOneDecisionModel,
    SystemOneEndpoint,
};
