//! Shared OpenAI-compatible provider implementation.

use crate::openai::{OpenAIReasoningEffort, convert};
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};
use crate::sse::take_line;
use adk_core::{
    AdkError, Content, EffortLevel, ErrorCategory, ErrorComponent, FinishReason,
    GenericSchemaAdapter, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, SchemaAdapter,
    SchemaCache, UsageMetadata,
};
use async_openai::types::chat::{
    CreateChatCompletionRequestArgs, ReasoningEffort as OaiReasoningEffort, ResponseFormat,
};
use async_stream::try_stream;
use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Assistant-message field accepted by an OpenAI-compatible provider for reasoning replay.
///
/// Reasoning replay is disabled by default, except for provider `mistral`, which replays
/// [`ContentChunks`](Self::ContentChunks). Enabling it selects `reasoning_content`; an
/// explicit field overrides that choice for endpoints such as newer vLLM servers.
///
/// # Example
///
/// ```
/// use adk_model::ReasoningReplayField;
///
/// let field = ReasoningReplayField::ReasoningContent;
/// assert_eq!(field, ReasoningReplayField::ReasoningContent);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReasoningReplayField {
    /// Use the `reasoning_content` assistant-message field.
    ReasoningContent,
    /// Use the `reasoning` assistant-message field, as used by newer vLLM servers.
    Reasoning,
    /// Send each `Part::Thinking` as a `thinking` chunk, with its signature, ahead of the
    /// answer text in the assistant `content` list, the shape Mistral returns and asks to get
    /// back (<https://docs.mistral.ai/inference/conversations/reasoning>).
    ContentChunks,
}

/// Configuration for OpenAI-compatible providers.
///
/// The API key is redacted from `Debug` output and omitted when serializing.
#[derive(Clone, Serialize, Deserialize)]
pub struct OpenAICompatibleConfig {
    /// Provider display name used in error messages.
    pub provider_name: String,
    /// API key. Never serialized; deserializing a config without it yields an empty key.
    #[serde(skip_serializing, default)]
    pub api_key: String,
    /// Model name.
    pub model: String,
    /// Optional API base URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional organization ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
    /// Optional project ID for providers that support it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional reasoning effort for OpenAI reasoning models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<OaiReasoningEffort>,
    /// Whether to allow the model to call multiple tools in a single turn.
    pub parallel_tool_calls: bool,
}

impl std::fmt::Debug for OpenAICompatibleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAICompatibleConfig")
            .field("provider_name", &self.provider_name)
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("organization_id", &self.organization_id)
            .field("project_id", &self.project_id)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("parallel_tool_calls", &self.parallel_tool_calls)
            .finish()
    }
}

impl OpenAICompatibleConfig {
    /// Create config for an OpenAI-compatible provider.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_name: "openai-compatible".to_string(),
            api_key: api_key.into(),
            model: model.into(),
            base_url: None,
            organization_id: None,
            project_id: None,
            reasoning_effort: None,
            parallel_tool_calls: true,
        }
    }

    /// Set provider display name used in errors.
    pub fn with_provider_name(mut self, provider_name: impl Into<String>) -> Self {
        self.provider_name = provider_name.into();
        self
    }

    /// Set a custom API base URL.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set organization ID.
    pub fn with_organization(mut self, organization_id: impl Into<String>) -> Self {
        self.organization_id = Some(organization_id.into());
        self
    }

    /// Set project ID.
    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    /// Set reasoning effort for reasoning models.
    pub fn with_reasoning_effort(mut self, effort: OaiReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Set whether parallel tool calls are allowed.
    pub fn with_parallel_tool_calls(mut self, parallel_tool_calls: bool) -> Self {
        self.parallel_tool_calls = parallel_tool_calls;
        self
    }

    // ── Provider presets ─────────────────────────────────────────

    /// Fireworks AI preset.
    ///
    /// Default model: `accounts/fireworks/models/kimi-k3`
    pub fn fireworks(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("fireworks")
            .with_base_url("https://api.fireworks.ai/inference/v1")
    }

    /// Together AI preset.
    ///
    /// Default model: `moonshotai/Kimi-K3.1-Pro`
    pub fn together(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("together")
            .with_base_url("https://api.together.xyz/v1")
    }

    /// Mistral AI preset.
    ///
    /// Default model: `mistral-large-latest`
    pub fn mistral(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("mistral")
            .with_base_url("https://api.mistral.ai/v1")
    }

    /// Perplexity preset.
    ///
    /// Default model: `sonar-pro`
    pub fn perplexity(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("perplexity")
            .with_base_url("https://api.perplexity.ai")
    }

    /// Cerebras preset.
    ///
    /// Default model: `gpt-oss-120b`
    pub fn cerebras(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("cerebras")
            .with_base_url("https://api.cerebras.ai/v1")
    }

    /// SambaNova preset.
    ///
    /// Default model: `gpt-oss-120b`
    pub fn sambanova(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("sambanova")
            .with_base_url("https://api.sambanova.ai/v1")
    }

    /// xAI (Grok) preset.
    ///
    /// Default model: `grok-4.7`
    pub fn xai(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model).with_provider_name("xai").with_base_url("https://api.x.ai/v1")
    }

    /// OrcaRouter preset.
    ///
    /// OrcaRouter routes one OpenAI-compatible endpoint to models from several
    /// vendors; model IDs carry a vendor prefix such as `openai/` or `anthropic/`.
    ///
    /// Default model suggestion: `openai/gpt-5.6-terra`
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
    ///
    /// let config = OpenAICompatibleConfig::orcarouter("sk-orca-...", "openai/gpt-5.6-terra");
    /// assert_eq!(config.base_url.as_deref(), Some("https://api.orcarouter.ai/v1"));
    ///
    /// let model = OpenAICompatible::new(config)?;
    /// # let _ = model;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn orcarouter(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("orcarouter")
            .with_base_url("https://api.orcarouter.ai/v1")
    }

    /// Vultr Serverless Inference preset.
    ///
    /// Vultr serves open models (GLM, Qwen, DeepSeek, MiniMax, Nemotron and others) behind
    /// one OpenAI-compatible endpoint with Bearer auth; `GET /v1/models` lists the IDs a
    /// subscription can use, with each model's modalities and supported parameters. Rate
    /// limits apply per subscription and per model.
    ///
    /// Default model suggestion: `qwen3.8-27b` (tool calling and vision)
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
    ///
    /// let config = OpenAICompatibleConfig::vultr("vultr-inference-key", "qwen3.8-27b");
    /// assert_eq!(config.base_url.as_deref(), Some("https://api.vultrinference.com/v1"));
    ///
    /// let model = OpenAICompatible::new(config)?;
    /// # let _ = model;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn vultr(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("vultr")
            .with_base_url("https://api.vultrinference.com/v1")
    }

    /// API Route preset.
    ///
    /// API Route serves models from several vendors behind one OpenAI-compatible
    /// endpoint; `GET /v1/models` lists the model IDs a key can use.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
    ///
    /// let config = OpenAICompatibleConfig::api_route("sk-...", "gpt-6.1-sol");
    /// assert_eq!(config.base_url.as_deref(), Some("https://global.api-route.com/v1"));
    ///
    /// let model = OpenAICompatible::new(config)?;
    /// # let _ = model;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn api_route(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("api-route")
            .with_base_url("https://global.api-route.com/v1")
    }

    /// Google Gemini (OpenAI-compatible) preset.
    ///
    /// Targets Gemini's OpenAI-compatibility endpoint, letting you use a Gemini
    /// API key and a Gemini model (e.g. `gemini-helium`) through the OpenAI
    /// Chat Completions wire format. Use a `GEMINI_API_KEY` for the `api_key`.
    ///
    /// For native Gemini features (thinking levels, server-side tools, the
    /// Interactions API), prefer [`GeminiModel`](crate::gemini::GeminiModel).
    /// This preset is for callers who want a single OpenAI-compatible code path
    /// across providers.
    ///
    /// Default model suggestion: [`GEMINI_DEFAULT`](crate::catalog::GEMINI_DEFAULT)
    /// (`gemini-helium`).
    pub fn gemini(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("gemini")
            .with_base_url("https://generativelanguage.googleapis.com/v1beta/openai")
    }

    /// MiniMax preset.
    ///
    /// Default model: `MiniMax-M3` (case-sensitive)
    pub fn minimax(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("minimax")
            .with_base_url("https://api.minimax.chat/v1")
    }

    /// ByteDance Doubao (Volcano Engine Ark) preset.
    ///
    /// Default model: `doubao-1-5-pro-256k`
    pub fn bytedance(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("bytedance")
            .with_base_url("https://ark.cn-beijing.volces.com/api/v3")
    }

    /// Zhipu AI (GLM) preset.
    ///
    /// Default model: `glm-5.3`
    pub fn zhipu(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("zhipu")
            .with_base_url("https://open.bigmodel.cn/api/paas/v4")
    }

    /// Baidu ERNIE (Qianfan) preset via OpenAI-compatible endpoint.
    ///
    /// Default model: `ernie-5.1`
    ///
    /// Note: Uses the Qianfan OpenAI-compatible endpoint. For the native
    /// Qianfan API with OAuth2 token exchange, use a dedicated client.
    pub fn baidu(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("baidu")
            .with_base_url("https://qianfan.baidubce.com/v2")
    }

    /// Cohere preset via OpenAI-compatible endpoint.
    ///
    /// Default model: `command-a-plus-05-2026`
    ///
    /// Note: For full Cohere features (citations, connectors, RAG), use
    /// the native Cohere API. This preset provides basic chat completions.
    pub fn cohere(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self::new(api_key, model)
            .with_provider_name("cohere")
            .with_base_url("https://api.cohere.com/compatibility/v1")
    }
}

/// Error codes a compatible client reports.
///
/// Native services routed through [`OpenAICompatible`] keep the codes their
/// dedicated clients reported, because error codes are part of the public contract.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ErrorCodes {
    /// Transport failure: no response arrived, or its body stopped arriving.
    pub(crate) request: &'static str,
    /// Non-success HTTP status without a status-specific code.
    pub(crate) api_error: &'static str,
    /// Response body that is not valid JSON.
    pub(crate) parse: &'static str,
    /// Stream that ended, or whose connection failed, before the response finished.
    pub(crate) incomplete_stream: &'static str,
    /// Error the provider reported inside a response or stream.
    pub(crate) stream_error: &'static str,
    /// Status-specific codes that take precedence over `api_error`.
    pub(crate) status: &'static [(u16, &'static str)],
    /// Non-success HTTP status whose body says the account is out of quota or credit,
    /// whatever the status.
    pub(crate) quota_exhausted: &'static str,
}

impl ErrorCodes {
    /// Codes for providers reached through the generic compatible client.
    pub(crate) const COMPATIBLE: Self = Self {
        request: "model.openai_compat.request",
        api_error: "model.openai_compat.api_error",
        parse: "model.openai_compat.parse",
        incomplete_stream: "model.openai_compat.incomplete_stream",
        stream_error: "model.openai_compat.stream_error",
        status: &[],
        quota_exhausted: "model.openai_compat.quota_exhausted",
    };

    fn for_status(&self, status: u16) -> &'static str {
        self.status
            .iter()
            .find_map(|(candidate, code)| (*candidate == status).then_some(*code))
            .unwrap_or(self.api_error)
    }
}

/// Shared OpenAI-compatible client implementation.
pub struct OpenAICompatible {
    completion_url: Option<String>,
    http: reqwest::Client,
    /// Headers added to every request, kept so later calls extend rather than replace them.
    default_headers: http::HeaderMap,
    request_adapter: Option<crate::openai::RequestAdapter>,
    api_key: String,
    base_url: String,
    model: String,
    provider_name: String,
    retry_config: RetryConfig,
    reasoning_effort: Option<OpenAIReasoningEffort>,
    organization_id: Option<String>,
    parallel_tool_calls: bool,
    reasoning_replay_field: Option<ReasoningReplayField>,
    dialect: ChatDialect,
    error_codes: ErrorCodes,
}

/// Builds the redirect-free HTTP client; adapters receive defaults on each request.
fn compatible_http_client(
    timeouts: crate::HttpTimeouts,
    provider_name: &str,
) -> Result<reqwest::Client, AdkError> {
    timeouts
        .apply(reqwest::Client::builder())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| {
            AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::Internal,
                "model.openai.http_client_init",
                format!("failed to initialize the {provider_name} HTTP client: {err}"),
            )
            .with_provider(provider_name)
            .with_source(err)
        })
}

impl OpenAICompatible {
    /// Create a new OpenAI-compatible client.
    pub fn new(config: OpenAICompatibleConfig) -> Result<Self, AdkError> {
        let reasoning_effort = config.reasoning_effort.clone().map(|effort| match effort {
            OaiReasoningEffort::None => OpenAIReasoningEffort::None,
            OaiReasoningEffort::Minimal => OpenAIReasoningEffort::Minimal,
            OaiReasoningEffort::Low => OpenAIReasoningEffort::Low,
            OaiReasoningEffort::Medium => OpenAIReasoningEffort::Medium,
            OaiReasoningEffort::High => OpenAIReasoningEffort::High,
            OaiReasoningEffort::Xhigh => OpenAIReasoningEffort::XHigh,
        });
        Self::new_with_reasoning_effort(config, reasoning_effort)
    }

    /// Create an OpenAI-compatible client with the complete OpenAI reasoning vocabulary.
    ///
    /// This supports newer values such as `none`, `xhigh`, and `max` without changing
    /// the backward-compatible [`OpenAICompatibleConfig::reasoning_effort`] field type.
    pub fn new_with_reasoning_effort(
        config: OpenAICompatibleConfig,
        reasoning_effort: Option<OpenAIReasoningEffort>,
    ) -> Result<Self, AdkError> {
        crate::catalog::warn_if_obsolete(&config.provider_name, &config.model);
        let base_url = config.base_url.unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        let dialect = match config.provider_name.as_str() {
            "mistral" => ChatDialect::Mistral,
            _ => ChatDialect::OpenAi,
        };

        let mut default_headers = http::HeaderMap::new();
        if reqwest::Url::parse(&base_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.eq_ignore_ascii_case("api.perplexity.ai")))
            .unwrap_or(false)
        {
            default_headers.insert(
                http::header::HeaderName::from_static("x-pplx-integration"),
                http::HeaderValue::from_static("adk-rust"),
            );
        }

        let timeouts = crate::HttpTimeouts::default();
        Ok(Self {
            completion_url: None,
            http: compatible_http_client(timeouts, &config.provider_name)?,
            default_headers,
            request_adapter: None,
            api_key: config.api_key,
            base_url,
            model: config.model,
            provider_name: config.provider_name,
            retry_config: RetryConfig::default(),
            reasoning_effort,
            organization_id: config.organization_id,
            parallel_tool_calls: config.parallel_tool_calls,
            // Mistral asks for every assistant message back with its thinking chunks.
            reasoning_replay_field: match dialect {
                ChatDialect::Mistral => Some(ReasoningReplayField::ContentChunks),
                ChatDialect::OpenAi => None,
            },
            dialect,
            error_codes: ErrorCodes::COMPATIBLE,
        })
    }

    /// Adds default HTTP headers to every request, replacing earlier defaults with the same name.
    ///
    /// The bearer token and organization headers set per request take precedence.
    /// Headers are applied per request without replacing the HTTP transport or its
    /// timeout settings; redirects stay disabled.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
    /// use http::header::{HeaderMap, HeaderValue};
    ///
    /// let mut headers = HeaderMap::new();
    /// headers.insert("x-session-id", HeaderValue::from_static("conversation-1"));
    /// let client = OpenAICompatible::new(OpenAICompatibleConfig::new("api-key", "model"))?
    ///     .with_default_headers(headers)?;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn with_default_headers(mut self, headers: http::HeaderMap) -> Result<Self, AdkError> {
        self.default_headers.extend(headers);
        Ok(self)
    }

    /// Sets the connect and idle timeouts of the HTTP transport.
    ///
    /// The idle timeout bounds each wait for data, so a stream that stalls fails with a
    /// `Timeout` error instead of holding the run; see [`HttpTimeouts`](crate::HttpTimeouts)
    /// for the defaults. This rebuilds the `reqwest` client, so it returns `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use adk_model::{HttpTimeouts, OpenAICompatible, OpenAICompatibleConfig};
    ///
    /// let client = OpenAICompatible::new(OpenAICompatibleConfig::new("api-key", "model"))?
    ///     .with_timeouts(HttpTimeouts::new(Duration::from_secs(10), Duration::from_secs(120)))?;
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an `Internal` error with code `model.openai.http_client_init` when the
    /// HTTP client cannot be built.
    pub fn with_timeouts(mut self, timeouts: crate::HttpTimeouts) -> Result<Self, AdkError> {
        self.http = compatible_http_client(timeouts, &self.provider_name)?;
        Ok(self)
    }

    /// Set the retry configuration (builder pattern).
    #[must_use]
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// Customize generation request fields and headers before each HTTP attempt.
    ///
    /// The adapter runs under this client's [`RetryConfig`]; see
    /// [`RequestAdapter`](crate::openai::RequestAdapter) for an example.
    #[must_use]
    pub fn with_request_adapter(mut self, adapter: crate::openai::RequestAdapter) -> Self {
        self.request_adapter = Some(adapter);
        self
    }

    /// Use a native service's fully qualified Chat Completions route.
    pub(crate) fn with_completion_url(mut self, url: String) -> Self {
        self.completion_url = Some(url);
        self
    }

    pub(crate) fn with_reasoning_effort(mut self, effort: Option<OpenAIReasoningEffort>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    /// Report a native service's error codes instead of the compatible ones.
    pub(crate) fn with_error_codes(mut self, error_codes: ErrorCodes) -> Self {
        self.error_codes = error_codes;
        self
    }

    /// Set the retry configuration (mutable reference).
    pub fn set_retry_config(&mut self, retry_config: RetryConfig) {
        self.retry_config = retry_config;
    }

    /// Returns the current retry configuration.
    pub fn retry_config(&self) -> &RetryConfig {
        &self.retry_config
    }

    /// Enables or disables assistant reasoning replay through `reasoning_content`.
    ///
    /// Disabled by default, except for provider `mistral`, which replays
    /// [`ReasoningReplayField::ContentChunks`]. Passing `true` selects `reasoning_content`,
    /// replacing any previous field selection; passing `false` clears the selection.
    /// This controls history serialization, not whether the model thinks.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::{OpenAICompatible, OpenAICompatibleConfig};
    ///
    /// let client = OpenAICompatible::new(OpenAICompatibleConfig::new("key", "model"))?
    ///     .with_reasoning_replay(true);
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_reasoning_replay(mut self, enabled: bool) -> Self {
        self.reasoning_replay_field = enabled.then_some(ReasoningReplayField::ReasoningContent);
        self
    }

    /// Enables assistant reasoning replay with an explicit provider field.
    ///
    /// Newer vLLM servers use `ReasoningReplayField::Reasoning`. Older deployments
    /// may still require `reasoning_content`; select the field the endpoint accepts.
    /// Mistral takes `ReasoningReplayField::ContentChunks`, its default.
    /// The last call to either reasoning-replay builder determines the selection.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::{
    ///     OpenAICompatible, OpenAICompatibleConfig, ReasoningReplayField,
    /// };
    ///
    /// let client = OpenAICompatible::new(OpenAICompatibleConfig::new("key", "model"))?
    ///     .with_reasoning_replay_field(ReasoningReplayField::Reasoning);
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_reasoning_replay_field(mut self, field: ReasoningReplayField) -> Self {
        self.reasoning_replay_field = Some(field);
        self
    }
}

/// Adds the reasoning of each assistant content to the message it became; `owners[i]` is the
/// index in `contents` of the content that produced message `i`.
fn inject_assistant_reasoning(
    body: &mut serde_json::Value,
    contents: &[Content],
    owners: &[usize],
    field: Option<ReasoningReplayField>,
) {
    let Some(field) = field else {
        return;
    };
    let Some(messages) = body.get_mut("messages").and_then(serde_json::Value::as_array_mut) else {
        return;
    };

    for (message, content) in messages.iter_mut().zip(owners.iter().map(|owner| &contents[*owner]))
    {
        if !matches!(content.role.as_str(), "model" | "assistant") {
            continue;
        }
        let Some(message) = message.as_object_mut() else {
            continue;
        };
        let field_name = match field {
            ReasoningReplayField::ReasoningContent => "reasoning_content",
            ReasoningReplayField::Reasoning => "reasoning",
            ReasoningReplayField::ContentChunks => {
                let mut chunks: Vec<serde_json::Value> = content
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Thinking { thinking, signature } if !thinking.trim().is_empty() => {
                            let mut chunk = serde_json::json!({
                                "type": "thinking",
                                "thinking": [{"type": "text", "text": thinking}]
                            });
                            if let Some(signature) = signature {
                                chunk["signature"] = serde_json::Value::String(signature.clone());
                            }
                            Some(chunk)
                        }
                        _ => None,
                    })
                    .collect();
                if chunks.is_empty() {
                    continue;
                }
                // The single-space placeholder of an otherwise empty message is not answer text.
                if let Some(text) = message
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                {
                    chunks.push(serde_json::json!({"type": "text", "text": text}));
                }
                message.insert("content".to_string(), serde_json::Value::Array(chunks));
                continue;
            }
        };
        let Some(reasoning) = convert::extract_reasoning_content(&content.parts) else {
            continue;
        };

        message.insert(field_name.to_string(), serde_json::Value::String(reasoning));
    }
}

/// Request field names and response shapes of a Chat Completions endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatDialect {
    /// OpenAI's schema, which most compatible servers follow.
    OpenAi,
    /// Mistral's native schema (<https://docs.mistral.ai/api/endpoint/chat>), which refuses
    /// fields it does not define: `max_tokens` and `random_seed` stand for
    /// `max_completion_tokens` and `seed`, and there is no `stream_options`.
    Mistral,
}

/// Provider capabilities that shape a Chat Completions request body.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ChatCapabilities {
    /// Value of `parallel_tool_calls` sent with tool declarations.
    pub(crate) parallel_tool_calls: bool,
    /// Send inline PDFs as `file` parts. Only OpenAI and Azure OpenAI accept them,
    /// so every other compatible provider keeps the text fallback.
    pub(crate) native_pdf: bool,
    /// The schema whose field names the request uses.
    pub(crate) dialect: ChatDialect,
}

/// Build the serialized JSON request body from an `LlmRequest`.
///
/// This is shared between the streaming and non-streaming paths so that
/// request parameter construction is identical regardless of mode.
pub(crate) fn build_request_json(
    model: &str,
    request: &LlmRequest,
    reasoning_effort: &Option<OpenAIReasoningEffort>,
    capabilities: ChatCapabilities,
    reasoning_replay_field: Option<ReasoningReplayField>,
    adapter: &dyn SchemaAdapter,
    cache: &SchemaCache,
) -> Result<serde_json::Value, AdkError> {
    // Mistral answers a retired ID only with an error after the round trip; the catalog's
    // refusal names the replacement before anything is sent.
    if capabilities.dialect == ChatDialect::Mistral {
        crate::catalog::validate_model_selection("mistral", model)?;
    }
    let bare_model = model.strip_prefix("models/").unwrap_or(model);
    // Gemini 4 and Gemini Helium ignore in-range sampling parameters rather than rejecting
    // them; refusing them here matches `GeminiModel`, so a request behaves the same on either
    // path.
    if matches!(
        bare_model,
        "gemini-3.6-flash"
            | "gemini-3.7-flash"
            | "gemini-3.8-flash"
            | "gemini-4-hydrogen"
            | "gemini-4-neon"
            | "gemini-4-carbon"
            | "gemini-4-argon"
            | "gemini-helium"
    ) && request.config.as_ref().is_some_and(|config| {
        config.temperature.is_some() || config.top_p.is_some() || config.top_k.is_some()
    }) {
        return Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.gemini.sampling_unsupported",
            format!(
                "{bare_model} does not accept temperature, top_p, or top_k; remove explicit sampling parameters"
            ),
        )
        .with_provider("gemini"));
    }
    let contents = crate::tool_result::with_images(&request.contents);
    let mut messages = Vec::with_capacity(contents.len());
    let mut owners = Vec::with_capacity(contents.len());
    for (index, content) in contents.iter().enumerate() {
        for message in convert::content_to_messages(content, capabilities.native_pdf) {
            messages.push(message);
            owners.push(index);
        }
    }

    let mut request_builder = CreateChatCompletionRequestArgs::default();
    request_builder.model(model).messages(messages);

    if !request.tools.is_empty() {
        let tools = convert::convert_tools(&request.tools, adapter, cache);
        request_builder.tools(tools);
        // OpenAI defaults parallel_tool_calls to true.
        request_builder.parallel_tool_calls(capabilities.parallel_tool_calls);
    }

    // Mistral reads the neutral request options; other dialects keep their own paths.
    let mistral_options = (capabilities.dialect == ChatDialect::Mistral)
        .then(|| adk_core::RequestOptions::from_request(request))
        .transpose()?;
    let reasoning_effort = match &mistral_options {
        Some(options) => mistral_reasoning_effort(bare_model, *reasoning_effort, request, options)?,
        None => crate::openai::request_reasoning_effort(model, *reasoning_effort, request),
    };
    if let Some(effort) = reasoning_effort.and_then(to_oai_reasoning_effort) {
        request_builder.reasoning_effort(effort);
    }

    crate::generation_config::reject_unsupported(
        "openai-compatible",
        request.config.as_ref(),
        crate::generation_config::Supports {
            stop_sequences: true,
            seed: true,
            penalties: true,
            top_logprobs: true,
        },
    )?;

    if let Some(config) = &request.config {
        if let Some(temp) = config.temperature {
            request_builder.temperature(temp);
        }
        if let Some(top_p) = config.top_p {
            request_builder.top_p(top_p);
        }
        if let Some(max_tokens) = config.max_output_tokens
            && capabilities.dialect == ChatDialect::OpenAi
        {
            request_builder.max_completion_tokens(max_tokens as u32);
        }

        if let Some(schema) = &config.response_schema {
            let json_schema = convert::json_schema_format(&request.model, schema);
            request_builder.response_format(ResponseFormat::JsonSchema { json_schema });
        }
    }

    let openai_request = request_builder
        .build()
        .map_err(|e| AdkError::model(format!("failed to build request: {e}")))?;

    let mut body = serde_json::to_value(&openai_request)
        .map_err(|e| AdkError::model(format!("failed to serialize request: {e}")))?;

    if matches!(reasoning_effort, Some(OpenAIReasoningEffort::Max)) {
        body["reasoning_effort"] = serde_json::Value::String("max".to_string());
    }

    // Written into the body: the typed request marks `seed` deprecated, and Mistral names the
    // output cap and the seed differently.
    if let Some(config) = &request.config
        && let Some(fields) = body.as_object_mut()
    {
        if let Some(max_tokens) = config.max_output_tokens
            && capabilities.dialect == ChatDialect::Mistral
        {
            fields.insert("max_tokens".to_string(), serde_json::json!(max_tokens as u32));
        }
        if !config.stop_sequences.is_empty() {
            fields.insert("stop".to_string(), serde_json::json!(config.stop_sequences));
        }
        if let Some(seed) = config.seed {
            let field = match capabilities.dialect {
                ChatDialect::OpenAi => "seed",
                ChatDialect::Mistral => "random_seed",
            };
            fields.insert(field.to_string(), serde_json::json!(seed));
        }
        if let Some(penalty) = config.frequency_penalty {
            fields.insert("frequency_penalty".to_string(), serde_json::json!(penalty));
        }
        if let Some(penalty) = config.presence_penalty {
            fields.insert("presence_penalty".to_string(), serde_json::json!(penalty));
        }
        if let Some(top_logprobs) = config.top_logprobs {
            fields.insert("logprobs".to_string(), serde_json::Value::Bool(true));
            fields.insert("top_logprobs".to_string(), serde_json::json!(top_logprobs));
        }
    }

    if let Some(options) = &mistral_options
        && let Some(fields) = body.as_object_mut()
    {
        mistral_service_options(options, fields)?;
    }
    if let Some(route) = mistral_options.as_ref().and_then(|options| options.model.as_ref()) {
        tracing::debug!(
            model.name = model,
            request.model_override = %route,
            "a provider client serves its own model; the per-request model override is ignored"
        );
    }

    inject_assistant_reasoning(&mut body, &contents, &owners, reasoning_replay_field);

    // Merge provider-specific extensions from config.extensions["openai"] into
    // the request body.  This allows users to pass provider-specific fields
    // that the typed builder doesn't cover (e.g. provider-specific parameters
    // for OpenAI-compatible APIs like DeepSeek, Together, etc.).
    if let Some(config) = &request.config
        && let Some(openai_ext) = config.extensions.get("openai")
        && let (Some(body_obj), Some(ext_obj)) = (body.as_object_mut(), openai_ext.as_object())
    {
        for (key, value) in ext_obj {
            body_obj.insert(key.clone(), value.clone());
        }
    }

    Ok(body)
}

/// The `reasoning_effort` a Mistral request sends.
///
/// The request's level (`RequestOptions::effort`, else `GenerateContentConfig::effort`) reaches
/// a model with a capability row, checked against it under the request's `EffortPolicy`; a
/// model without a row ignores it. The client's configured effort applies when the request
/// sets none. Mistral Large 4 always reasons and answers a level outside its row with HTTP
/// 400, so such a level is clamped to the row, or refused under `EffortPolicy::Refuse`,
/// whatever its source.
fn mistral_reasoning_effort(
    model: &str,
    configured: Option<OpenAIReasoningEffort>,
    request: &LlmRequest,
    options: &adk_core::RequestOptions,
) -> Result<Option<OpenAIReasoningEffort>, AdkError> {
    use crate::catalog::capability_table::{MISTRAL_LARGE_4, MISTRAL_LARGE_4_MODELS};
    let requested = options.effective_effort(request.config.as_ref().and_then(|c| c.effort));
    let level = requested.or(configured.map(|effort| match effort {
        OpenAIReasoningEffort::None => EffortLevel::None,
        OpenAIReasoningEffort::Minimal => EffortLevel::Minimal,
        OpenAIReasoningEffort::Low => EffortLevel::Low,
        OpenAIReasoningEffort::Medium => EffortLevel::Medium,
        OpenAIReasoningEffort::High => EffortLevel::High,
        OpenAIReasoningEffort::XHigh => EffortLevel::XHigh,
        OpenAIReasoningEffort::Max => EffortLevel::Max,
    }));
    let Some(level) = level else {
        return Ok(None);
    };
    let level = if MISTRAL_LARGE_4_MODELS.contains(&model) && !MISTRAL_LARGE_4.accepts_effort(level)
    {
        crate::catalog::validate_effort("mistral", model, level, options.effort_policy)?
    } else {
        level
    };
    let level = match requested {
        None => level,
        // A model whose row documents no levels (Mistral 5) is sent none.
        Some(_)
            if crate::catalog::capabilities("mistral", model)
                .is_none_or(|row| row.effort_levels.is_empty()) =>
        {
            tracing::debug!(
                model.name = model,
                effort = %level,
                "mistral model documents no effort levels; the request's effort is ignored"
            );
            return Ok(configured);
        }
        Some(_) => crate::catalog::validate_effort("mistral", model, level, options.effort_policy)?,
    };
    Ok(Some(match level {
        EffortLevel::None => OpenAIReasoningEffort::None,
        EffortLevel::Minimal => OpenAIReasoningEffort::Minimal,
        EffortLevel::Low => OpenAIReasoningEffort::Low,
        EffortLevel::Medium => OpenAIReasoningEffort::Medium,
        EffortLevel::High => OpenAIReasoningEffort::High,
        EffortLevel::XHigh => OpenAIReasoningEffort::XHigh,
        EffortLevel::Max => OpenAIReasoningEffort::Max,
        // A level added after this client: the model's own default.
        _ => return Ok(configured),
    }))
}

/// Writes the Mistral fields of the neutral request options into `fields`: the service tier
/// (<https://docs.mistral.ai/inference/priority-tier>) and the prompt cache key
/// (<https://docs.mistral.ai/inference/conversations/advanced/prompt-caching>).
///
/// # Errors
///
/// Returns `model.mistral.service_tier_unsupported` for a tier Mistral's Chat Completions does
/// not serve.
fn mistral_service_options(
    options: &adk_core::RequestOptions,
    fields: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<(), AdkError> {
    use adk_core::ServiceTier;
    if let Some(tier) = options.service_tier {
        let wire = match tier {
            ServiceTier::Auto => "auto",
            ServiceTier::Standard => "standard_only",
            ServiceTier::Priority => "priority",
            other => {
                return Err(AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::InvalidInput,
                    "model.mistral.service_tier_unsupported",
                    format!(
                        "Mistral Chat Completions serves the auto, standard and priority tiers, \
                         not {other:?}; batch work runs through Mistral's Batch API"
                    ),
                )
                .with_provider("mistral"));
            }
        };
        fields.insert("service_tier".to_string(), serde_json::Value::from(wire));
    }
    if let Some(key) = options.cache.as_ref().and_then(|cache| cache.key.as_deref()) {
        fields.insert("prompt_cache_key".to_string(), serde_json::Value::from(key));
    }
    Ok(())
}

/// What a Chat Completions body or stream chunk reports about the call: its `id`, which the
/// receipt keeps as the request id, and on OpenAI's own API the `service_tier` it served.
/// Other servers name their tiers outside the rate cards (Mistral reports its tier in `usage`,
/// read by [`echo_mistral_tier`]), so their top-level tier is not echoed.
fn chat_echo(provider_name: &str, body: &serde_json::Value) -> (Option<String>, Option<String>) {
    let text = |key: &str| body.get(key).and_then(serde_json::Value::as_str).map(str::to_string);
    let tier = (provider_name == "openai").then(|| text("service_tier")).flatten();
    (text("id"), tier)
}

/// Records the tier Mistral reports serving, `usage.service_tier`, as the response's
/// [`adk_core::ProviderEcho`], so the receipt and the price follow the tier served.
fn echo_mistral_tier(mut response: LlmResponse) -> LlmResponse {
    let served = response
        .usage_metadata
        .as_ref()
        .and_then(|usage| usage.provider_usage.as_ref())
        .and_then(|usage| usage.get("service_tier"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    if let Some(served) = served {
        adk_core::ProviderEcho::of_response(response.provider_metadata.as_ref())
            .unwrap_or_default()
            .with_service_tier(served)
            .attach(&mut response.provider_metadata);
    }
    response
}

fn to_oai_reasoning_effort(effort: OpenAIReasoningEffort) -> Option<OaiReasoningEffort> {
    match effort {
        OpenAIReasoningEffort::None => Some(OaiReasoningEffort::None),
        OpenAIReasoningEffort::Minimal => Some(OaiReasoningEffort::Minimal),
        OpenAIReasoningEffort::Low => Some(OaiReasoningEffort::Low),
        OpenAIReasoningEffort::Medium => Some(OaiReasoningEffort::Medium),
        OpenAIReasoningEffort::High => Some(OaiReasoningEffort::High),
        OpenAIReasoningEffort::XHigh => Some(OaiReasoningEffort::Xhigh),
        OpenAIReasoningEffort::Max => None,
    }
}

/// Destination, credentials and error codes of one generation request.
#[derive(Clone)]
struct RequestTarget {
    url: String,
    headers: http::HeaderMap,
    api_key: String,
    organization_id: Option<String>,
    provider_name: String,
    adapter: Option<crate::openai::RequestAdapter>,
    error_codes: ErrorCodes,
}

/// Send an HTTP POST and handle error status codes.
///
/// Returns the raw `reqwest::Response` on success so the caller can decide
/// whether to parse it as JSON (non-streaming) or consume it as an SSE byte
/// stream (streaming).
async fn send_request(
    http: &reqwest::Client,
    target: &RequestTarget,
    body: &serde_json::Value,
) -> Result<reqwest::Response, AdkError> {
    let RequestTarget {
        url,
        headers,
        api_key,
        organization_id,
        provider_name,
        adapter,
        error_codes,
    } = target;
    let request_error = |error: reqwest::Error| {
        AdkError::new(
            ErrorComponent::Model,
            crate::http_timeouts::transport_category(&error),
            error_codes.request,
            format!("{provider_name} request error: {error}"),
        )
        .with_provider(provider_name)
    };
    let mut builder = http.post(url).json(body);
    if !api_key.is_empty() {
        builder = builder.bearer_auth(api_key);
    }
    if let Some(org_id) = organization_id {
        builder = builder.header("OpenAI-Organization", org_id);
    }
    let mut request = builder.build().map_err(&request_error)?;
    for (name, value) in headers {
        request.headers_mut().entry(name).or_insert_with(|| value.clone());
    }
    if let Some(adapter) = adapter {
        let mut body = body.clone();
        adapter(&mut body, request.headers_mut())?;
        *request.body_mut() = Some(body.to_string().into());
        request.headers_mut().remove(reqwest::header::CONTENT_LENGTH);
    }
    let http_resp = http.execute(request).await.map_err(request_error)?;

    if !http_resp.status().is_success() {
        let status = http_resp.status();
        let status_code = status.as_u16();
        let retry_after = http_resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(crate::retry::parse_retry_after);
        let body = http_resp.text().await.unwrap_or_default();
        // OpenAI answers HTTP 429 both for a rate limit and for an account with no credit.
        let quota_exhausted = crate::error_metadata::body_reports_exhausted_quota(&body);
        let error = AdkError::new(
            ErrorComponent::Model,
            crate::retry::category_for_status_code(status_code),
            if quota_exhausted {
                error_codes.quota_exhausted
            } else {
                error_codes.for_status(status_code)
            },
            format!(
                "{provider_name} API error (HTTP {status}): {}",
                adk_core::upstream_excerpt(&body)
            ),
        )
        .with_upstream_status(status_code)
        .with_provider(provider_name);
        let error = crate::error_metadata::classify_quota(error, quota_exhausted);
        return Err(crate::retry::with_retry_after(
            crate::error_metadata::from_body(error, &body),
            retry_after,
        ));
    }

    Ok(http_resp)
}

/// Parse a finish_reason string into an ADK `FinishReason`.
///
/// `"error"` is not a finish reason but a failure, and callers reject it first.
fn parse_finish_reason(fr: &str) -> FinishReason {
    match fr {
        "stop" | "tool_calls" | "function_call" => FinishReason::Stop,
        "length" => FinishReason::MaxTokens,
        "content_filter" => FinishReason::Safety,
        _ => FinishReason::Other,
    }
}

/// Accumulate string deltas while treating structured values as complete snapshots.
fn append_tool_call_arguments(accumulator: &mut String, arguments: &serde_json::Value) {
    match arguments {
        serde_json::Value::String(fragment) => accumulator.push_str(fragment),
        serde_json::Value::Null => {}
        structured => {
            let empty_snapshot = matches!(structured, serde_json::Value::Object(fields) if fields.is_empty())
                || matches!(structured, serde_json::Value::Array(items) if items.is_empty());
            if !empty_snapshot {
                accumulator.clear();
                accumulator.push_str(&structured.to_string());
            }
        }
    }
}

/// Parse usage metadata from a raw SSE chunk JSON value.
fn parse_usage_from_chunk(chunk: &serde_json::Value) -> Option<UsageMetadata> {
    chunk.get("usage").and_then(convert::usage_metadata_from_raw)
}

#[async_trait]
impl Llm for OpenAICompatible {
    // The request's `max_completion_tokens`, reasoning included, or the model's output limit.
    fn max_cost_micro_usd(&self, request: &adk_core::LlmRequest) -> Option<u64> {
        crate::pricing::PricingCatalog::standard().max_cost_micro_usd(
            Some(&self.provider_name),
            self.name(),
            request,
            crate::pricing::request_output_cap(request),
        )
    }

    fn context_window(&self) -> Option<u64> {
        crate::pricing::PricingCatalog::standard()
            .context_window(Some(&self.provider_name), self.name())
    }

    // A server at a loopback address, such as vLLM or LM Studio on this machine, keeps the
    // request on it.
    fn data_locality(&self) -> adk_core::DataLocality {
        adk_core::DataLocality::of_url(self.completion_url.as_deref().unwrap_or(&self.base_url))
    }

    fn data_destinations(&self) -> Vec<adk_core::DataDestination> {
        vec![adk_core::DataDestination::of_url(
            &self.provider_name,
            self.completion_url.as_deref().unwrap_or(&self.base_url),
        )]
    }

    fn name(&self) -> &str {
        &self.model
    }

    #[tracing::instrument(
        name = "model.generate_content",
        skip_all,
        fields(
            model.name = %self.name(),
            stream = %stream,
            request.contents_count = %request.contents.len(),
            request.tools_count = %request.tools.len()
        )
    )]
    async fn generate_content(
        &self,
        mut request: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream, AdkError> {
        // Native items reach this provider only from the turns its own origin marks.
        adk_core::history::retain_replayable(
            &mut request.contents,
            &adk_core::history::ProviderOrigin::new(&self.provider_name, &self.model),
        );
        let model = self.model.clone();
        let provider_name = self.provider_name.clone();
        // Mistral reads the request options in `build_request_json`; other dialects read none.
        if self.dialect != ChatDialect::Mistral {
            crate::generation_config::log_unread_request_options(
                &provider_name,
                &model,
                request.config.as_ref(),
            );
        }
        let attribution = (self.provider_name.clone(), self.model.clone());
        let http = self.http.clone();
        let retry_config = self.retry_config.clone();
        let reasoning_effort = self.reasoning_effort;
        let reasoning_replay_field = self.reasoning_replay_field;
        let dialect = self.dialect;
        let error_codes = self.error_codes;
        let target = RequestTarget {
            headers: self.default_headers.clone(),
            url: self
                .completion_url
                .clone()
                .unwrap_or_else(|| format!("{}/chat/completions", self.base_url)),
            api_key: self.api_key.clone(),
            organization_id: self.organization_id.clone(),
            provider_name: provider_name.clone(),
            adapter: self.request_adapter.clone(),
            error_codes,
        };
        // Text-encoded tool calls are honoured only for tools this request declared.
        let declared_tools: std::collections::HashSet<String> =
            request.tools.keys().cloned().collect();

        // Normalize tool schemas at request time using the schema adapter.
        let adapter = self.schema_adapter();
        use std::sync::LazyLock;
        static SCHEMA_CACHE: LazyLock<SchemaCache> =
            LazyLock::new(|| SchemaCache::for_adapter(std::sync::Arc::new(GenericSchemaAdapter)));
        let request_body = build_request_json(
            &model,
            &request,
            &reasoning_effort,
            ChatCapabilities {
                parallel_tool_calls: self.parallel_tool_calls,
                native_pdf: matches!(provider_name.as_str(), "openai" | "azure-openai"),
                dialect,
            },
            reasoning_replay_field,
            adapter,
            &SCHEMA_CACHE,
        )?;

        let usage_span = crate::telemetry::inference_span(&provider_name, &model, stream, &request);

        if stream {
            // ── Streaming path ──────────────────────────────────────
            let response_stream = try_stream! {
                // Inject streaming fields into the pre-built request body.
                let mut body = request_body.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("stream".to_string(), serde_json::json!(true));
                    // Mistral has no `stream_options` and reports usage on the final chunk unasked.
                    if dialect == ChatDialect::OpenAi {
                        obj.insert(
                            "stream_options".to_string(),
                            serde_json::json!({"include_usage": true}),
                        );
                    }
                }

                // Retry covers only the initial HTTP request, not stream consumption.
                let response = execute_with_retry(&retry_config, is_retryable_model_error, || {
                    let http = http.clone();
                    let target = target.clone();
                    let body = body.clone();
                    async move { send_request(&http, &target, &body).await }
                })
                .await?;

                // Process SSE byte stream (following DeepSeekClient pattern).
                let mut byte_stream = response.bytes_stream();
                let mut buffer = Vec::new();
                let mut tool_call_accumulators: HashMap<u32, (String, String, String)> =
                    HashMap::new();
                let mut text_tool_buffer =
                    crate::tool_call_parser::ToolCallBuffer::for_declared_tools(declared_tools);
                // Token log probabilities from every chunk, reported on the final response.
                let mut logprobs: Vec<serde_json::Value> = Vec::new();
                // A finish reason or `[DONE]` marks a complete response; without one the
                // answer or a tool call may be truncated.
                let mut finished = false;
                // The model declined in `delta.refusal`, so the turn finishes with `Refusal`.
                let mut refused = false;
                let mut ended = false;
                // The response id and served tier the chunks report, echoed on the final response.
                let mut echoed: (Option<String>, Option<String>) = (None, None);

                'body: while !ended {
                    match byte_stream.next().await {
                        Some(Ok(chunk)) => buffer.extend_from_slice(&chunk),
                        Some(Err(_)) if finished => break,
                        Some(Err(error)) => Err(crate::stream_error::interrupted(
                            &provider_name, error_codes.incomplete_stream, &error,
                        ))?,
                        None => {
                            ended = true;
                            // The last line may arrive without its line ending.
                            buffer.push(b'\n');
                        }
                    }

                    // Process complete SSE lines.
                    while let Some(line) = match take_line(&mut buffer) {
                        Ok(line) => line,
                        Err(_) if finished => break 'body,
                        Err(error) => Err(error)?,
                    } {
                        let Some(data) = crate::sse::data(&line) else {
                            continue;
                        };

                        if data == "[DONE]" {
                            if !tool_call_accumulators.is_empty() {
                                Err(crate::stream_error::incomplete(
                                    &provider_name,
                                    error_codes.incomplete_stream,
                                    "its tool calls finished",
                                ))?;
                            }
                            finished = true;
                            ended = true;
                            break;
                        }

                        {
                            let parsed = serde_json::from_str::<serde_json::Value>(data);
                            // A cut-off trailer after a finished response loses nothing.
                            if parsed.is_err() && finished {
                                continue;
                            }
                            let chunk_json = parsed.map_err(|error| {
                                crate::stream_error::undecodable(
                                    &provider_name,
                                    error_codes.parse,
                                    &error,
                                )
                            })?;
                            if let Some(error) =
                                chunk_json.get("error").filter(|error| !error.is_null())
                            {
                                Err(crate::stream_error::reported(
                                    &provider_name,
                                    error_codes.stream_error,
                                    error,
                                ))?;
                            }
                            let usage_metadata = parse_usage_from_chunk(&chunk_json);
                            let (chunk_id, chunk_tier) = chat_echo(&provider_name, &chunk_json);
                            echoed = (chunk_id.or(echoed.0), chunk_tier.or(echoed.1));

                            let choice = match chunk_json.get("choices").and_then(|c| c.get(0)) {
                                Some(c) => c,
                                None => {
                                    if let Some(usage_metadata) = usage_metadata {
                                        let mut response = LlmResponse {
                                            usage_metadata: Some(usage_metadata),
                                            partial: true,
                                            ..Default::default()
                                        };
                                        crate::usage_tracking::record_echo(
                                            &mut response,
                                            echoed.0.as_deref(),
                                            echoed.1.as_deref(),
                                        );
                                        yield response;
                                    }
                                    continue;
                                }
                            };
                            if let Some(tokens) =
                                choice.pointer("/logprobs/content").and_then(|v| v.as_array())
                            {
                                logprobs.extend(tokens.iter().cloned());
                            }
                            let delta = match choice.get("delta") {
                                Some(d) => d,
                                None => continue,
                            };
                            // While a Mistral model reasons, `content` is a list of `thinking`
                            // and `text` chunks; the transition chunk carries both.
                            let (delta_thinking, delta_text) =
                                convert::content_chunks(delta.get("content"));

                            let finish_reason_str = choice
                                .get("finish_reason")
                                .and_then(|v| v.as_str())
                                .map(String::from);

                            // Accumulate tool calls by index.
                            if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                                for tc in tool_calls {
                                    let index = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                    let entry = tool_call_accumulators
                                        .entry(index)
                                        .or_insert_with(|| {
                                            let call_id = tc
                                                .get("id")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("")
                                                .to_string();
                                            (call_id, String::new(), String::new())
                                        });

                                    if let Some(id) = tc.get("id").and_then(|v| v.as_str())
                                        && !id.is_empty() {
                                            entry.0 = id.to_string();
                                        }

                                    if let Some(func) = tc.get("function") {
                                        if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                            entry.1 = name.to_string();
                                        }
                                        if let Some(arguments) = func.get("arguments") {
                                            append_tool_call_arguments(&mut entry.2, arguments);
                                        }
                                    }
                                }
                            }

                            // A terminal chunk may still carry reasoning. Emit it before
                            // the final response so neither stop nor tool calls drop it.
                            // Some compatible providers use "reasoning" instead.
                            let reasoning = delta.get("reasoning_content")
                                .or_else(|| delta.get("reasoning"))
                                .and_then(|v| v.as_str());
                            if let Some(reasoning) = reasoning
                                && !reasoning.is_empty() {
                                    yield LlmResponse {
                                        content: Some(Content {
                                            role: "model".to_string(),
                                            parts: vec![Part::Thinking {
                                                thinking: reasoning.to_string(),
                                                signature: None,
                                            }],
                                        }),
                                        usage_metadata: None,
                                        finish_reason: None,
                                        citation_metadata: None,
                                        partial: true,
                                        turn_complete: false,
                                        interrupted: false,
                                        error_code: None,
                                        error_message: None,
                                        provider_metadata: None,
                                        interaction_id: None,
                                        model: None,
                                        provider: None,
                                    };
                                }
                            for part in delta_thinking {
                                yield LlmResponse {
                                    content: Some(Content {
                                        role: "model".to_string(),
                                        parts: vec![part],
                                    }),
                                    partial: true,
                                    turn_complete: false,
                                    ..Default::default()
                                };
                            }

                            // A refusal is the turn's answer text; it never encodes a tool call.
                            if let Some(refusal) = delta.get("refusal").and_then(|v| v.as_str())
                                && !refusal.is_empty() {
                                    refused = true;
                                    yield LlmResponse {
                                        content: Some(Content {
                                            role: "model".to_string(),
                                            parts: vec![Part::Text { text: refusal.to_string() }],
                                        }),
                                        partial: true,
                                        turn_complete: false,
                                        ..Default::default()
                                    };
                                }

                            // Check for finish_reason → emit final response.
                            if let Some(ref fr) = finish_reason_str {
                                if fr == "error" {
                                    Err(crate::stream_error::reported(
                                        &provider_name,
                                        error_codes.stream_error,
                                        &serde_json::Value::Null,
                                    ))?;
                                }
                                finished = true;
                                let finish_reason = Some(if refused {
                                    FinishReason::Refusal
                                } else {
                                    parse_finish_reason(fr)
                                });
                                let provider_metadata = (!logprobs.is_empty()).then(|| {
                                    serde_json::json!({
                                        "logprobs": {"content": std::mem::take(&mut logprobs)}
                                    })
                                });

                                // Emit accumulated tool calls if any.
                                if !tool_call_accumulators.is_empty() {
                                    let mut sorted_calls: Vec<_> =
                                        tool_call_accumulators.drain().collect();
                                    sorted_calls.sort_by_key(|(idx, _)| *idx);

                                    let parts: Vec<Part> = sorted_calls
                                        .into_iter()
                                        .map(|(_, (id, name, args_str))| {
                                            let args = crate::tool_args::streamed_tool_arguments(
                                                &provider_name,
                                                &name,
                                                &args_str,
                                            );
                                            Part::FunctionCall {
                                                name,
                                                args,
                                                id: Some(id),
                                                thought_signature: None,
                                            }
                                        })
                                        .collect();

                                    let mut buffered = text_tool_buffer.flush();
                                    buffered.extend(parts);
                                    let mut response = LlmResponse {
                                        content: Some(Content {
                                            role: "model".to_string(),
                                            parts: buffered,
                                        }),
                                        usage_metadata,
                                        finish_reason,
                                        citation_metadata: None,
                                        partial: false,
                                        // Tool-call turns are not complete — tool
                                        // results must still be processed (issue #401).
                                        turn_complete: false,
                                        interrupted: false,
                                        error_code: None,
                                        error_message: None,
                                        provider_metadata,
                                        interaction_id: None,
                                        model: None,
                                        provider: None,
                                    };
                                    crate::usage_tracking::record_echo(
                                        &mut response,
                                        echoed.0.as_deref(),
                                        echoed.1.as_deref(),
                                    );
                                    yield response;
                                    continue;
                                }

                                // Flush literal prefixes before the final becomes authoritative.
                                let mut parts = text_tool_buffer.flush();
                                if !delta_text.is_empty() {
                                    parts.push(Part::Text { text: delta_text });
                                }

                                let mut response = LlmResponse {
                                    content: if parts.is_empty() { None } else {
                                        Some(Content {
                                            role: "model".to_string(),
                                            parts,
                                        })
                                    },
                                    usage_metadata,
                                    finish_reason,
                                    citation_metadata: None,
                                    partial: false,
                                    turn_complete: true,
                                    interrupted: false,
                                    error_code: None,
                                    error_message: None,
                                    provider_metadata,
                                    interaction_id: None,
                                    model: None,
                                    provider: None,
                                };
                                crate::usage_tracking::record_echo(
                                    &mut response,
                                    echoed.0.as_deref(),
                                    echoed.1.as_deref(),
                                );
                                yield response;
                                continue;
                            }

                            // Emit partial text content via tool call buffer.
                            // The buffer detects <tool_call> tags split across chunks
                            // and converts them to Part::FunctionCall.
                            if !delta_text.is_empty() {
                                    match text_tool_buffer.push(&delta_text) {
                                        crate::tool_call_parser::BufferAction::Emit(parts) => {
                                            for part in parts {
                                                let is_tool = matches!(part, Part::FunctionCall { .. });
                                                yield LlmResponse {
                                                    content: Some(Content {
                                                        role: "model".to_string(),
                                                        parts: vec![part],
                                                    }),
                                                    usage_metadata: None,
                                                    finish_reason: None,
                                                    citation_metadata: None,
                                                    partial: !is_tool,
                                                    turn_complete: false,
                                                    interrupted: false,
                                                    error_code: None,
                                                    error_message: None,
                                                    provider_metadata: None,
                                                    interaction_id: None,
                                                    model: None,
                                                    provider: None,
                                                };
                                            }
                                        }
                                        crate::tool_call_parser::BufferAction::Buffering => {
                                            // Still accumulating a potential tool call
                                        }
                                    }
                                }
                        }
                    }
                }

                if !finished {
                    Err(crate::stream_error::incomplete(
                        &provider_name,
                        error_codes.incomplete_stream,
                        if tool_call_accumulators.is_empty() {
                            "the response finished"
                        } else {
                            "its tool calls finished"
                        },
                    ))?;
                }

                // Flush any remaining buffered content from the tool call buffer
                for part in text_tool_buffer.flush() {
                    let is_tool = matches!(part, Part::FunctionCall { .. });
                    yield LlmResponse {
                        content: Some(Content {
                            role: "model".to_string(),
                            parts: vec![part],
                        }),
                        usage_metadata: None,
                        finish_reason: if is_tool { Some(adk_core::FinishReason::Stop) } else { None },
                        citation_metadata: None,
                        partial: !is_tool,
                        turn_complete: false,
                        interrupted: false,
                        error_code: None,
                        error_message: None,
                        provider_metadata: None,
                        interaction_id: None,
                        model: None,
                        provider: None,
                    };
                }
            };

            let response_stream =
                crate::usage_tracking::with_terminal_usage(Box::pin(response_stream));
            let response_stream: LlmResponseStream = if dialect == ChatDialect::Mistral {
                Box::pin(response_stream.map(|item| item.map(echo_mistral_tier)))
            } else {
                response_stream
            };
            Ok(crate::usage_tracking::with_priced_usage_tracking(
                response_stream,
                usage_span,
                attribution.0,
                attribution.1,
            ))
        } else {
            // ── Non-streaming path (preserved identically) ──────────
            let response_stream = try_stream! {
                let response = execute_with_retry(&retry_config, is_retryable_model_error, || {
                    let model = model.clone();
                    let provider_name = provider_name.clone();
                    let http = http.clone();
                    let target = target.clone();
                    let body = request_body.clone();
                    async move {
                        let http_resp = send_request(&http, &target, &body).await?;

                        let bytes = http_resp.bytes().await.map_err(|e| {
                            AdkError::new(
                                ErrorComponent::Model,
                                crate::http_timeouts::transport_category(&e),
                                error_codes.request,
                                format!("{provider_name} response could not be read: {e}"),
                            )
                            .with_provider(&provider_name)
                        })?;
                        let raw_json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
                            AdkError::new(
                                ErrorComponent::Model,
                                ErrorCategory::Internal,
                                error_codes.parse,
                                format!(
                                    "{provider_name} response parse error: {}",
                                    adk_core::json_error_summary(&e)
                                ),
                            )
                            .with_provider(&provider_name)
                        })?;

                        tracing::debug!(
                            provider = %provider_name,
                            model = %model,
                            has_reasoning = raw_json
                                .pointer("/choices/0/message/reasoning_content")
                                .is_some(),
                            "openai chat completion response"
                        );

                        Ok(raw_json)
                    }
                })
                .await?;

                // Some providers answer HTTP 200 with an error object or an `error` finish.
                let reported_error = response.get("error").filter(|error| !error.is_null()).or_else(|| {
                    (response.pointer("/choices/0/finish_reason").and_then(serde_json::Value::as_str)
                        == Some("error"))
                    .then_some(&serde_json::Value::Null)
                });
                if let Some(error) = reported_error {
                    Err(crate::stream_error::reported(&provider_name, error_codes.stream_error, error))?;
                }

                let (request_id, tier) = chat_echo(&provider_name, &response);
                let mut response = convert::from_raw_openai_response(
                    &provider_name,
                    &response,
                    &declared_tools,
                );
                crate::usage_tracking::record_echo(&mut response, request_id.as_deref(), tier.as_deref());
                yield if dialect == ChatDialect::Mistral { echo_mistral_tier(response) } else { response };
            };

            Ok(crate::usage_tracking::with_priced_usage_tracking(
                Box::pin(response_stream),
                usage_span,
                attribution.0,
                attribution.1,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{GenericSchemaAdapter, LlmRequest, SchemaCache};
    use std::sync::Arc;

    mod sse_lines {
        use super::take_line;

        #[test]
        fn preserves_every_split() {
            let expected = r#"data: {"text":"é中文🙂�","arguments":"{\"path\":\"资料.txt\",\"text\":\"改动🙂\"}"}"#;
            let framed = format!("{expected}\r\n");
            for split in 0..framed.len() {
                let mut buffer = framed.as_bytes()[..split].to_vec();
                assert_eq!(take_line(&mut buffer).unwrap(), None);
                buffer.extend_from_slice(&framed.as_bytes()[split..]);
                assert_eq!(take_line(&mut buffer).unwrap().as_deref(), Some(expected));
                assert!(buffer.is_empty());
            }
        }

        #[test]
        fn accepts_bytewise_delivery() {
            let expected = "data: 中文🙂é";
            let mut buffer = Vec::new();
            for byte in expected.as_bytes() {
                buffer.push(*byte);
                assert_eq!(take_line(&mut buffer).unwrap(), None);
            }
            buffer.push(b'\n');
            assert_eq!(take_line(&mut buffer).unwrap().as_deref(), Some(expected));
            assert!(buffer.is_empty());
        }

        #[test]
        fn leaves_following_lines() {
            let mut buffer = "data: 第一行\r\n\r\ndata: 第二行🙂\n".as_bytes().to_vec();
            assert_eq!(take_line(&mut buffer).unwrap().as_deref(), Some("data: 第一行"));
            assert_eq!(take_line(&mut buffer).unwrap().as_deref(), Some(""));
            assert_eq!(take_line(&mut buffer).unwrap().as_deref(), Some("data: 第二行🙂"));
            assert_eq!(take_line(&mut buffer).unwrap(), None);
        }

        #[test]
        fn rejects_invalid_utf8() {
            for invalid in [b"data: \xc3(\n".as_slice(), b"data: \xf0\x9f\n".as_slice()] {
                assert!(take_line(&mut invalid.to_vec()).is_err());
            }
        }
    }

    #[test]
    fn test_parallel_tool_calls_config() {
        let config =
            OpenAICompatibleConfig::new("test-key", "test-model").with_parallel_tool_calls(false);

        assert!(!config.parallel_tool_calls, "parallel_tool_calls should be false in config");

        let client = OpenAICompatible::new(config).expect("client creation failed");
        assert!(!client.parallel_tool_calls, "parallel_tool_calls should be false in client");
    }

    #[test]
    fn test_parallel_tool_calls_default() {
        let config = OpenAICompatibleConfig::new("test-key", "test-model");

        assert!(config.parallel_tool_calls, "parallel_tool_calls should default to true");

        let client = OpenAICompatible::new(config).expect("client creation failed");
        assert!(client.parallel_tool_calls, "parallel_tool_calls should default to true in client");
    }

    #[test]
    fn streamed_tool_arguments_require_valid_json() {
        let parse = |name: &str, arguments: &str| {
            crate::tool_args::streamed_tool_arguments("compatible-provider", name, arguments)
        };
        assert_eq!(parse("bash", r#"{"command":"pwd"}"#)["command"], "pwd");
        for empty in ["", "   ", "[]"] {
            assert_eq!(parse("no_args", empty), serde_json::json!({}), "{empty:?}");
        }
        // A truncated or non-object payload is marked, never run with substituted arguments.
        for malformed in [r#"{"command":"#, r#"["pwd"]"#] {
            let args = parse("bash", malformed);
            assert!(adk_core::invalid_tool_arguments_reason(&args).is_some(), "{malformed:?}");
        }
    }

    #[test]
    fn streamed_structured_tool_arguments_are_canonicalized() {
        let mut arguments = String::new();
        append_tool_call_arguments(&mut arguments, &serde_json::json!({"command": "pwd"}));

        assert_eq!(
            crate::tool_args::streamed_tool_arguments("compatible-provider", "bash", &arguments),
            serde_json::json!({"command": "pwd"})
        );
    }

    #[test]
    fn streamed_empty_snapshot_before_string_fragments_is_ignored() {
        for placeholder in [serde_json::json!({}), serde_json::json!([])] {
            let mut arguments = String::new();
            append_tool_call_arguments(&mut arguments, &placeholder);
            assert_eq!(
                crate::tool_args::streamed_tool_arguments(
                    "compatible-provider",
                    "no_args",
                    &arguments
                ),
                serde_json::json!({})
            );

            append_tool_call_arguments(&mut arguments, &serde_json::json!(r#"{"command""#));
            append_tool_call_arguments(&mut arguments, &serde_json::json!(r#": "pwd"}"#));

            assert_eq!(
                crate::tool_args::streamed_tool_arguments(
                    "compatible-provider",
                    "bash",
                    &arguments
                ),
                serde_json::json!({"command": "pwd"})
            );
        }
    }

    #[test]
    fn gpt_56_chat_tools_preserve_configured_reasoning() {
        let adapter = GenericSchemaAdapter;
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        let mut request = LlmRequest {
            model: crate::catalog::OPENAI_DEFAULT.to_string(),
            contents: Vec::new(),
            config: None,
            tools: adk_core::ToolDeclarations::new(),
            previous_response_id: None,
        };
        request.tools.insert(
            "lookup".to_string(),
            serde_json::json!({
                "description": "Look up a record",
                "parameters": {"type": "object", "properties": {}}
            }),
        );

        for (configured_effort, expected) in [
            (None, None),
            (Some(OpenAIReasoningEffort::Medium), Some("medium")),
            (Some(OpenAIReasoningEffort::Max), Some("max")),
        ] {
            let body = build_request_json(
                crate::catalog::OPENAI_DEFAULT,
                &request,
                &configured_effort,
                ChatCapabilities {
                    parallel_tool_calls: true,
                    native_pdf: false,
                    dialect: ChatDialect::OpenAi,
                },
                None,
                &adapter,
                &cache,
            )
            .expect("request should build");

            assert_eq!(body.get("reasoning_effort").and_then(serde_json::Value::as_str), expected);
        }
    }

    #[test]
    fn gpt_56_without_tools_keeps_server_reasoning_default() {
        let adapter = GenericSchemaAdapter;
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        let request = LlmRequest {
            model: crate::catalog::OPENAI_DEFAULT.to_string(),
            contents: Vec::new(),
            config: None,
            tools: adk_core::ToolDeclarations::new(),
            previous_response_id: None,
        };

        let body = build_request_json(
            crate::catalog::OPENAI_DEFAULT,
            &request,
            &None,
            ChatCapabilities {
                parallel_tool_calls: true,
                native_pdf: false,
                dialect: ChatDialect::OpenAi,
            },
            None,
            &adapter,
            &cache,
        )
        .expect("request should build");

        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn gpt_56_chat_serializes_max_reasoning() {
        let adapter = GenericSchemaAdapter;
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        let request = LlmRequest {
            model: crate::catalog::OPENAI_DEFAULT.to_string(),
            contents: Vec::new(),
            config: None,
            tools: adk_core::ToolDeclarations::new(),
            previous_response_id: None,
        };

        let body = build_request_json(
            crate::catalog::OPENAI_DEFAULT,
            &request,
            &Some(OpenAIReasoningEffort::Max),
            ChatCapabilities {
                parallel_tool_calls: true,
                native_pdf: false,
                dialect: ChatDialect::OpenAi,
            },
            None,
            &adapter,
            &cache,
        )
        .expect("request should build");

        assert_eq!(body["reasoning_effort"], "max");
    }

    #[test]
    fn gemini_37_compatible_path_rejects_sampling_locally() {
        for model in [
            "gemini-3.7-flash",
            "gemini-3.8-flash",
            crate::catalog::GEMINI_DEFAULT,
            "models/gemini-helium",
            "gemini-4-hydrogen",
            "models/gemini-4-neon",
            "gemini-4-carbon",
            "gemini-4-argon",
        ] {
            let mut request = LlmRequest::new(model, Vec::new());
            request.config =
                Some(adk_core::GenerateContentConfig { top_p: Some(0.9), ..Default::default() });
            let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));

            let error = build_request_json(
                model,
                &request,
                &None,
                ChatCapabilities {
                    parallel_tool_calls: true,
                    native_pdf: false,
                    dialect: ChatDialect::OpenAi,
                },
                None,
                &GenericSchemaAdapter,
                &cache,
            )
            .expect_err("sampling should be rejected before network I/O");

            assert_eq!(error.code, "model.gemini.sampling_unsupported", "{model}");
        }
    }

    /// Gemini Helium refuses `temperature` and `top_k` as well as `top_p`, and a request
    /// without them is built.
    #[test]
    fn gemini_helium_compatible_path_refuses_every_sampling_parameter() {
        let build = |config: adk_core::GenerateContentConfig| {
            let mut request =
                LlmRequest::new("gemini-helium", vec![Content::new("user").with_text("hi")]);
            request.config = Some(config);
            let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
            build_request_json(
                "gemini-helium",
                &request,
                &None,
                ChatCapabilities {
                    parallel_tool_calls: true,
                    native_pdf: false,
                    dialect: ChatDialect::OpenAi,
                },
                None,
                &GenericSchemaAdapter,
                &cache,
            )
        };
        for config in [
            adk_core::GenerateContentConfig { temperature: Some(0.2), ..Default::default() },
            adk_core::GenerateContentConfig { top_k: Some(20), ..Default::default() },
        ] {
            let error = build(config).expect_err("sampling is refused before network I/O");
            assert_eq!(error.code, "model.gemini.sampling_unsupported");
        }
        let body = build(adk_core::GenerateContentConfig::default()).expect("request builds");
        assert!(body.get("temperature").is_none() && body.get("top_p").is_none(), "{body}");
    }

    #[test]
    fn orcarouter_preset_sets_endpoint_and_provider() {
        let config = OpenAICompatibleConfig::orcarouter("test-key", "openai/gpt-5.6-terra");
        assert_eq!(config.provider_name, "orcarouter");
        assert_eq!(config.model, "openai/gpt-5.6-terra");
        assert_eq!(config.base_url.as_deref(), Some("https://api.orcarouter.ai/v1"));
        assert_eq!(config.api_key, "test-key");

        let client = OpenAICompatible::new(config).expect("client builds");
        assert_eq!(client.name(), "openai/gpt-5.6-terra");
    }

    #[test]
    fn vultr_preset_sets_endpoint_and_provider() {
        let config = OpenAICompatibleConfig::vultr("test-key", "qwen3.8-27b");
        assert_eq!(config.provider_name, "vultr");
        assert_eq!(config.model, "qwen3.8-27b");
        assert_eq!(config.base_url.as_deref(), Some("https://api.vultrinference.com/v1"));
        assert_eq!(config.api_key, "test-key");

        let client = OpenAICompatible::new(config).expect("client builds");
        assert_eq!(client.name(), "qwen3.8-27b");
    }

    #[test]
    fn api_route_preset_sets_endpoint_and_provider() {
        let config = OpenAICompatibleConfig::api_route("test-key", "gpt-6.1-sol");
        assert_eq!(config.provider_name, "api-route");
        assert_eq!(config.model, "gpt-6.1-sol");
        assert_eq!(config.base_url.as_deref(), Some("https://global.api-route.com/v1"));
        assert_eq!(config.api_key, "test-key");

        let client = OpenAICompatible::new(config).expect("client builds");
        assert_eq!(client.name(), "gpt-6.1-sol");
    }

    #[test]
    fn gemini_preset_sets_endpoint_and_provider() {
        let config = OpenAICompatibleConfig::gemini("test-key", "gemini-3.5-flash");
        assert_eq!(config.provider_name, "gemini");
        assert_eq!(config.model, "gemini-3.5-flash");
        assert_eq!(
            config.base_url.as_deref(),
            Some("https://generativelanguage.googleapis.com/v1beta/openai")
        );
        assert_eq!(config.api_key, "test-key");
    }

    #[test]
    fn gemini_preset_supports_reasoning_effort() {
        // Gemini's OpenAI-compat layer maps reasoning_effort onto thinking levels.
        let config = OpenAICompatibleConfig::gemini("k", "gemini-3.5-flash")
            .with_reasoning_effort(OaiReasoningEffort::Low);
        assert_eq!(config.reasoning_effort, Some(OaiReasoningEffort::Low));
    }

    #[test]
    fn gemini_preset_builds_client() {
        let config = OpenAICompatibleConfig::gemini("k", "gemini-3.5-flash");
        let client = OpenAICompatible::new(config).expect("client builds");
        assert_eq!(client.name(), "gemini-3.5-flash");
    }

    fn chat_body(contents: Vec<Content>) -> serde_json::Value {
        let request = LlmRequest::new("gpt-4.1-mini", contents);
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        build_request_json(
            "gpt-4.1-mini",
            &request,
            &None,
            ChatCapabilities {
                parallel_tool_calls: true,
                native_pdf: false,
                dialect: ChatDialect::OpenAi,
            },
            Some(ReasoningReplayField::ReasoningContent),
            &GenericSchemaAdapter,
            &cache,
        )
        .expect("request should build")
    }

    fn response(id: &str, value: serde_json::Value) -> Part {
        Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new("get_weather", value),
            id: Some(id.to_string()),
            annotations: None,
        }
    }

    #[test]
    fn several_function_responses_become_one_tool_message_each() {
        let call = |id: &str| Part::FunctionCall {
            name: "get_weather".to_string(),
            args: serde_json::json!({"city": id}),
            id: Some(id.to_string()),
            thought_signature: None,
        };
        let body = chat_body(vec![
            Content::new("user").with_text("Weather in Paris and Tokyo?"),
            Content {
                role: "model".to_string(),
                parts: vec![
                    Part::Thinking { thinking: "two cities".to_string(), signature: None },
                    call("call_paris"),
                    call("call_tokyo"),
                ],
            },
            Content {
                role: "function".to_string(),
                parts: vec![
                    response("call_paris", serde_json::json!({"error": "not run"})),
                    response("call_tokyo", serde_json::json!({"error": "not run"})),
                    Part::Text { text: "Both calls were refused.".to_string() },
                ],
            },
            Content::new("model").with_text("I could not check."),
        ]);

        let messages = body["messages"].as_array().expect("messages");
        let shape: Vec<(String, Option<String>)> = messages
            .iter()
            .map(|message| {
                (
                    message["role"].as_str().unwrap_or_default().to_string(),
                    message["tool_call_id"].as_str().map(str::to_string),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                ("user".to_string(), None),
                ("assistant".to_string(), None),
                ("tool".to_string(), Some("call_paris".to_string())),
                ("tool".to_string(), Some("call_tokyo".to_string())),
                ("user".to_string(), None),
                ("assistant".to_string(), None),
            ]
        );
        assert_eq!(messages[4]["content"], "Both calls were refused.");
        // Reasoning stays on the assistant message its content became.
        assert_eq!(messages[1]["reasoning_content"], "two cities");
        assert!(messages[5].get("reasoning_content").is_none());
    }

    #[test]
    fn user_role_function_responses_are_tool_messages() {
        let body = chat_body(vec![Content {
            role: "user".to_string(),
            parts: vec![response("call_1", serde_json::json!({"ok": true}))],
        }]);
        assert_eq!(body["messages"][0]["role"], "tool");
        assert_eq!(body["messages"][0]["tool_call_id"], "call_1");
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn generation_config_fields_reach_the_chat_request() {
        let mut request =
            LlmRequest::new("gpt-4.1-mini", vec![Content::new("user").with_text("hi")]);
        request.config = Some(adk_core::GenerateContentConfig {
            stop_sequences: vec!["7".to_string()],
            seed: Some(42),
            presence_penalty: Some(0.5),
            frequency_penalty: Some(0.25),
            top_logprobs: Some(2),
            ..Default::default()
        });
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        let body = build_request_json(
            "gpt-4.1-mini",
            &request,
            &None,
            ChatCapabilities {
                parallel_tool_calls: true,
                native_pdf: false,
                dialect: ChatDialect::OpenAi,
            },
            None,
            &GenericSchemaAdapter,
            &cache,
        )
        .expect("request should build");

        assert_eq!(body["stop"], serde_json::json!(["7"]));
        assert_eq!(body["seed"], 42);
        assert_eq!(body["presence_penalty"], 0.5);
        assert_eq!(body["frequency_penalty"], 0.25);
        assert_eq!(body["logprobs"], true);
        assert_eq!(body["top_logprobs"], 2);
    }

    fn body_in(
        dialect: ChatDialect,
        model: &str,
        config: adk_core::GenerateContentConfig,
    ) -> Result<serde_json::Value, AdkError> {
        let mut request = LlmRequest::new(model, vec![Content::new("user").with_text("hi")]);
        request.config = Some(config);
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        build_request_json(
            model,
            &request,
            &None,
            ChatCapabilities { parallel_tool_calls: true, native_pdf: false, dialect },
            None,
            &GenericSchemaAdapter,
            &cache,
        )
    }

    /// A retired Mistral ID is refused with the catalog's error; a deprecated one is still sent.
    #[test]
    fn mistral_refuses_retired_models_and_sends_deprecated_ones() {
        let config = adk_core::GenerateContentConfig::default();
        for model in ["codestral-2508", "codestral-latest"] {
            let error = body_in(ChatDialect::Mistral, model, config.clone()).expect_err(model);
            assert_eq!(
                (error.code, error.message),
                (
                    "model.catalog.retired_model",
                    format!(
                        "model '{model}' is retired for provider 'mistral'; use 'mistral-small-latest' instead"
                    ),
                ),
            );
        }
        assert_eq!(
            body_in(ChatDialect::Mistral, "mistral-medium-3-5", config).unwrap(),
            serde_json::json!({
                "model": "mistral-medium-3-5",
                "messages": [{"role": "user", "content": "hi"}]
            })
        );
    }

    #[test]
    fn mistral_requests_name_the_output_cap_and_seed_as_mistral_does() {
        let config = adk_core::GenerateContentConfig {
            max_output_tokens: Some(256),
            seed: Some(7),
            ..Default::default()
        };

        assert_eq!(
            body_in(ChatDialect::Mistral, "mistral-small-latest", config.clone()).unwrap(),
            serde_json::json!({
                "model": "mistral-small-latest",
                "messages": [{"role": "user", "content": "hi"}],
                "max_tokens": 256,
                "random_seed": 7
            })
        );
        assert_eq!(
            body_in(ChatDialect::OpenAi, "mistral-small-latest", config).unwrap(),
            serde_json::json!({
                "model": "mistral-small-latest",
                "messages": [{"role": "user", "content": "hi"}],
                "max_completion_tokens": 256,
                "seed": 7
            })
        );
    }

    #[test]
    fn mistral_large_4_takes_the_request_effort() {
        let config = adk_core::GenerateContentConfig {
            effort: Some(adk_core::Effort::Medium),
            ..Default::default()
        };
        for model in ["mistral-large-4", "mistral-large-4-0", "mistral-large-latest"] {
            let body = body_in(ChatDialect::Mistral, model, config.clone()).unwrap();
            assert_eq!(body["reasoning_effort"], "medium", "{model}");
        }
        // Small 4 takes none and high, so medium is clamped to the nearest, high.
        let body = body_in(ChatDialect::Mistral, "mistral-small-latest", config.clone()).unwrap();
        assert_eq!(body["reasoning_effort"], "high");
        // Mistral 5 documents no levels, so the request's effort is not sent.
        let body = body_in(ChatDialect::Mistral, "mistral-5-nano", config.clone()).unwrap();
        assert!(body.get("reasoning_effort").is_none());
        // GLM 5.3 takes low, high and max; low and high are equally near medium, and the
        // higher wins.
        for model in ["zai-glm-5-3", "zai-glm-latest", "zai-glm-5-3-flash"] {
            let body = body_in(ChatDialect::Mistral, model, config.clone()).unwrap();
            assert_eq!(body["reasoning_effort"], "high", "{model}");
        }
    }

    fn mistral_body(
        model: &str,
        options: adk_core::RequestOptions,
    ) -> Result<serde_json::Value, AdkError> {
        let mut config = adk_core::GenerateContentConfig::default();
        options.apply(&mut config);
        body_in(ChatDialect::Mistral, model, config)
    }

    /// Spec 3.8 §7.14 item 4: `RequestOptions::effort` reaches every Mistral model with a
    /// capability row, under the request's `EffortPolicy`.
    #[test]
    fn mistral_request_options_effort_follows_the_capability_rows() {
        use adk_core::{EffortLevel, EffortPolicy, RequestOptions};
        let body = mistral_body(
            "mistral-small-2603",
            RequestOptions::default().with_effort(EffortLevel::None),
        )
        .unwrap();
        assert_eq!(body["reasoning_effort"], "none");
        let body = mistral_body(
            "mistral-large-latest",
            RequestOptions::default().with_effort(EffortLevel::Low),
        )
        .unwrap();
        assert_eq!(body["reasoning_effort"], "low");

        let refused = mistral_body(
            "mistral-medium-3-5",
            RequestOptions::default()
                .with_effort(EffortLevel::Low)
                .with_effort_policy(EffortPolicy::Refuse),
        )
        .expect_err("low is not in the row");
        assert_eq!(refused.code, "model.mistral.effort_unsupported");
        // Large 4 always reasons: none clamps to low, and is refused under Refuse.
        let body = mistral_body(
            "mistral-large-4",
            RequestOptions::default().with_effort(EffortLevel::None),
        )
        .unwrap();
        assert_eq!(body["reasoning_effort"], "low");
        let refused = mistral_body(
            "mistral-large-4",
            RequestOptions::default()
                .with_effort(EffortLevel::None)
                .with_effort_policy(EffortPolicy::Refuse),
        )
        .expect_err("Large 4 always reasons");
        assert_eq!(refused.code, "model.mistral.effort_unsupported");
    }

    /// Spec 3.8 §7.14 item 6: `ServiceTier` becomes `service_tier` and `CachePolicy::key`
    /// becomes `prompt_cache_key`; `extensions["openai"]` still wins.
    #[test]
    fn mistral_maps_service_tiers_and_cache_keys() {
        use adk_core::{CachePolicy, RequestOptions, ServiceTier};
        for (tier, wire) in [
            (ServiceTier::Auto, "auto"),
            (ServiceTier::Standard, "standard_only"),
            (ServiceTier::Priority, "priority"),
        ] {
            let body = mistral_body(
                "mistral-small-latest",
                RequestOptions::default().with_service_tier(tier),
            )
            .unwrap();
            assert_eq!(body["service_tier"], wire, "{tier:?}");
        }
        for tier in [ServiceTier::Flex, ServiceTier::Batch, ServiceTier::Ultrafast] {
            let error = mistral_body(
                "mistral-small-latest",
                RequestOptions::default().with_service_tier(tier),
            )
            .expect_err("not served on Chat Completions");
            assert_eq!(error.code, "model.mistral.service_tier_unsupported", "{tier:?}");
        }

        let cache = CachePolicy::new().with_key("tenant-42");
        let mut config = adk_core::GenerateContentConfig::default();
        RequestOptions::default()
            .with_service_tier(ServiceTier::Priority)
            .with_cache(cache)
            .apply(&mut config);
        let body = body_in(ChatDialect::Mistral, "mistral-large-latest", config.clone()).unwrap();
        assert_eq!(body["prompt_cache_key"], "tenant-42");
        config.extensions.insert("openai".to_string(), serde_json::json!({"service_tier": "auto"}));
        let body = body_in(ChatDialect::Mistral, "mistral-large-latest", config.clone()).unwrap();
        assert_eq!(body["service_tier"], "auto");

        // Other dialects do not read the neutral options here.
        let body = body_in(ChatDialect::OpenAi, "gpt-oss-120b", config).unwrap();
        assert!(body.get("prompt_cache_key").is_none());
    }

    /// The tier Mistral reports serving, `usage.service_tier`, becomes the response's echo.
    #[test]
    fn mistral_served_tier_is_echoed() {
        let usage = serde_json::json!({
            "prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12,
            "service_tier": "priority"
        });
        let response = LlmResponse {
            usage_metadata: convert::usage_metadata_from_raw(&usage),
            ..Default::default()
        };
        let echoed = echo_mistral_tier(response);
        let echo = adk_core::ProviderEcho::of_response(echoed.provider_metadata.as_ref())
            .expect("an echo");
        assert_eq!(echo.service_tier.as_deref(), Some("priority"));
        assert!(echo_mistral_tier(LlmResponse::default()).provider_metadata.is_none());
    }

    #[test]
    fn mistral_large_4_clamps_a_configured_effort_outside_its_row() {
        for (effort, sent) in [
            (OpenAIReasoningEffort::None, "low"),
            (OpenAIReasoningEffort::Minimal, "low"),
            (OpenAIReasoningEffort::XHigh, "high"),
            (OpenAIReasoningEffort::Max, "high"),
        ] {
            let request =
                LlmRequest::new("mistral-large-latest", vec![Content::new("user").with_text("hi")]);
            let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
            let body = build_request_json(
                "mistral-large-latest",
                &request,
                &Some(effort),
                ChatCapabilities {
                    parallel_tool_calls: true,
                    native_pdf: false,
                    dialect: ChatDialect::Mistral,
                },
                None,
                &GenericSchemaAdapter,
                &cache,
            )
            .expect("the level is clamped to the row");

            assert_eq!(body["reasoning_effort"], sent, "{effort:?}");
        }
    }

    #[test]
    fn mistral_replays_thinking_as_content_chunks() {
        let request = LlmRequest::new(
            "mistral-large-latest",
            vec![
                Content::new("user").with_text("What is 17 * 23?"),
                Content {
                    role: "model".to_string(),
                    parts: vec![
                        Part::Thinking {
                            thinking: "17 * 20 is 340 and 17 * 3 is 51.".to_string(),
                            signature: Some("sig-1".to_string()),
                        },
                        Part::Text { text: "17 * 23 = 391.".to_string() },
                    ],
                },
                Content::new("model").with_text("No reasoning here."),
            ],
        );
        let cache = SchemaCache::for_adapter(Arc::new(GenericSchemaAdapter));
        let body = build_request_json(
            "mistral-large-latest",
            &request,
            &None,
            ChatCapabilities {
                parallel_tool_calls: true,
                native_pdf: false,
                dialect: ChatDialect::Mistral,
            },
            Some(ReasoningReplayField::ContentChunks),
            &GenericSchemaAdapter,
            &cache,
        )
        .unwrap();

        assert_eq!(
            body["messages"],
            serde_json::json!([
                {"role": "user", "content": "What is 17 * 23?"},
                {"role": "assistant", "content": [
                    {
                        "type": "thinking",
                        "thinking": [{"type": "text", "text": "17 * 20 is 340 and 17 * 3 is 51."}],
                        "signature": "sig-1"
                    },
                    {"type": "text", "text": "17 * 23 = 391."}
                ]},
                {"role": "assistant", "content": "No reasoning here."}
            ])
        );
    }

    #[test]
    fn only_the_mistral_provider_replays_by_default() {
        let mistral =
            OpenAICompatible::new(OpenAICompatibleConfig::mistral("key", "mistral-large-latest"))
                .unwrap();
        assert_eq!(
            (mistral.dialect, mistral.reasoning_replay_field),
            (ChatDialect::Mistral, Some(ReasoningReplayField::ContentChunks))
        );
        assert_eq!(mistral.with_reasoning_replay(false).reasoning_replay_field, None);

        let together =
            OpenAICompatible::new(OpenAICompatibleConfig::together("key", "model")).unwrap();
        assert_eq!(
            (together.dialect, together.reasoning_replay_field),
            (ChatDialect::OpenAi, None)
        );
    }

    #[test]
    fn returned_logprobs_are_kept_in_provider_metadata() {
        let raw = serde_json::json!({
            "model": "gpt-4.1-mini",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "1"},
                "logprobs": {"content": [{"token": "1", "logprob": -0.01, "top_logprobs": []}]},
                "finish_reason": "stop"
            }]
        });
        let response = convert::from_raw_openai_response("openai", &raw, &Default::default());
        assert_eq!(response.provider_metadata.unwrap()["logprobs"]["content"][0]["token"], "1");
    }
}
