//! DeepSeek client implementation.
//!
//! Supports the current DeepSeek models (`deepseek-flash`, `deepseek-v4-pro`).
//! `deepseek-chat` and `deepseek-reasoner` were retired on 2026-07-24. The
//! `deepseek-v4-flash` and `deepseek-v4-flash-vision-exp` models were retired on 2026-09-10;
//! their names are still accepted and served by `deepseek-flash`.

use super::config::{DeepSeekConfig, DeepSeekEffort, DeepSeekSafety, ThinkingMode};
use super::convert::{
    self, ChatCompletionRequest, ChatCompletionResponse, ResponseFormat, ThinkingConfig,
};
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};
use adk_core::{
    AdkError, EffortLevel, EffortPolicy, ErrorCategory, ErrorComponent, GenericSchemaAdapter, Llm,
    LlmRequest, LlmResponse, LlmResponseStream, Part, RequestOptions, SchemaAdapter, ToolChoice,
};
use async_stream::try_stream;
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::Client;
use serde_json::Value;

/// Stream that ended, or whose connection failed, before a finish reason.
const INCOMPLETE_STREAM: &str = "model.deepseek.incomplete_stream";
/// Stream chunk that is not valid JSON or not a chat completion chunk.
const INVALID_CHUNK: &str = "model.deepseek.invalid_chunk";
/// Error DeepSeek reported after HTTP 200: an error frame inside the stream, or a
/// non-streaming body carrying `error`.
const STREAM_ERROR: &str = "model.deepseek.stream_error";
/// Generation DeepSeek stopped for lack of server capacity.
const INSUFFICIENT_RESOURCES: &str = "model.deepseek.insufficient_system_resource";
/// Request effort the API has no level for, refused under `EffortPolicy::Refuse`.
const EFFORT_UNSUPPORTED: &str = "model.deepseek.effort_unsupported";
/// A forced `tool_choice` in thinking mode, which DeepSeek answers with HTTP 400.
const TOOL_CHOICE_IN_THINKING: &str = "model.deepseek.tool_choice_in_thinking_mode";
/// A `tool_choice` DeepSeek cannot express, or one naming an undeclared tool.
const TOOL_CHOICE_UNSUPPORTED: &str = "model.deepseek.tool_choice_unsupported";
/// A JSON Output reply DeepSeek blanked: it replaces invalid JSON with spaces.
const BLANK_JSON_OUTPUT: &str = "model.deepseek.blank_json_output";
/// An end-user identifier DeepSeek's `user_id` does not accept.
const INVALID_USER_ID: &str = "model.deepseek.invalid_user_id";
/// The longest `user_id` DeepSeek accepts, in bytes.
const MAX_USER_ID_BYTES: usize = 512;

/// An `InvalidInput` error with `code`, refused before sending.
pub(super) fn refused(code: &'static str, message: String) -> AdkError {
    AdkError::new(ErrorComponent::Model, ErrorCategory::InvalidInput, code, message)
        .with_provider("deepseek")
}

/// Adds the usage DeepSeek reported for a failed generation to `error`, priced from the
/// catalog, so a run meters what DeepSeek billed for it.
fn with_billed_usage(error: AdkError, usage: Option<&Value>, model: &str) -> AdkError {
    let Some(mut usage) = usage.and_then(convert::usage) else {
        return error;
    };
    usage.cost =
        crate::pricing::PricingCatalog::standard().cost_usd(Some("deepseek"), model, &usage);
    error.with_usage_metadata(usage)
}

/// A generation DeepSeek reported as failed after HTTP 200. The error object's numeric
/// status or code sets the category; an unclassified failure is a retryable `Unavailable`.
fn generation_failed(error: &Value, usage: Option<&Value>, model: &str) -> AdkError {
    with_billed_usage(crate::stream_error::reported("deepseek", STREAM_ERROR, error), usage, model)
}

/// A generation DeepSeek ended with `insufficient_system_resource`: retryable, since the
/// shortage is the server's.
fn insufficient_resources(usage: Option<&Value>, model: &str) -> AdkError {
    let error = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Unavailable,
        INSUFFICIENT_RESOURCES,
        "DeepSeek stopped the generation for lack of server resources \
         (finish_reason insufficient_system_resource); retry the request",
    )
    .with_provider("deepseek");
    let error =
        crate::error_metadata::with_code(error, Some(convert::INSUFFICIENT_SYSTEM_RESOURCE));
    with_billed_usage(error, usage, model)
}

/// A JSON Output reply that came back blank, with `finish_reason: "stop"`. DeepSeek replaces
/// JSON it could not complete with spaces, so the call is retryable; the error carries the
/// usage DeepSeek billed for it.
fn blank_json_output(usage: Option<&Value>, model: &str) -> AdkError {
    let error = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Unavailable,
        BLANK_JSON_OUTPUT,
        "DeepSeek returned blank content for a JSON Output request (response_format \
         json_object), which it sends in place of invalid JSON; retry the request, or use \
         OpenAIResponsesClient on https://api.deepseek.com for json_schema enforcement",
    )
    .with_provider("deepseek");
    with_billed_usage(error, usage, model)
}

/// DeepSeek client for V4 and legacy models.
///
/// # V4 Models
///
/// ```rust,ignore
/// use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekEffort, ReasoningEffort};
///
/// // V4 Pro with max reasoning
/// let pro = DeepSeekClient::new(
///     DeepSeekConfig::v4_pro("api-key")
///         .with_reasoning_effort(ReasoningEffort::Max)
/// )?;
///
/// // Flash (fast, vision-capable; thinks at `high` by default)
/// let flash = DeepSeekClient::v4_flash("api-key")?;
///
/// // Flash with light reasoning
/// let light = DeepSeekClient::v4_flash("api-key")?.with_effort(DeepSeekEffort::Low);
/// ```
///
/// # Legacy Models
///
/// ```rust,ignore
/// // Still works — backward compatible
/// let chat = DeepSeekClient::chat("api-key")?;
/// let reasoner = DeepSeekClient::reasoner("api-key")?;
/// ```
pub struct DeepSeekClient {
    pub(super) client: Client,
    pub(super) config: DeepSeekConfig,
    retry_config: RetryConfig,
    effort: Option<DeepSeekEffort>,
    safety: Option<DeepSeekSafety>,
}

impl DeepSeekClient {
    /// Create a new DeepSeek client.
    pub fn new(config: DeepSeekConfig) -> Result<Self, AdkError> {
        crate::catalog::warn_if_obsolete("deepseek", &config.model);
        let client = crate::HttpTimeouts::default()
            .apply(Client::builder())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AdkError::model(format!("failed to create HTTP client: {e}")))?;

        Ok(Self {
            client,
            config,
            retry_config: RetryConfig::default(),
            effort: None,
            safety: None,
        })
    }

    /// Sets the reasoning effort of every call on DeepSeek's own scale.
    ///
    /// [`DeepSeekEffort::None`] turns thinking off; `Low`, `High` and `Max` turn it on at that
    /// depth. The level replaces the config's `thinking` and `reasoning_effort`. A request's
    /// own effort (`adk_core::RequestOptions::effort`, else `GenerateContentConfig::effort`)
    /// still wins for that call, unless this level turned thinking off.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekEffort};
    ///
    /// let client = DeepSeekClient::new(DeepSeekConfig::v4_flash("sk-key"))?
    ///     .with_effort(DeepSeekEffort::Low);
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_effort(mut self, effort: DeepSeekEffort) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Turns on DeepSeek's `safety_check` risk control for every call at `level`.
    ///
    /// A reply the check blocks finishes with `FinishReason::Safety` and DeepSeek's `refusal`
    /// text in `LlmResponse::error_message`; an input it blocks fails with HTTP 400. A request's
    /// `extensions["deepseek"]["safety_check"]` (`"low"`, `"high"` or the wire object) wins for
    /// that call.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig, DeepSeekSafety};
    ///
    /// let client = DeepSeekClient::new(DeepSeekConfig::v4_flash("sk-key"))?
    ///     .with_safety_check(DeepSeekSafety::High);
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_safety_check(mut self, level: DeepSeekSafety) -> Self {
        self.safety = Some(level);
        self
    }

    /// Sets the connect and idle timeouts of the HTTP transport, so a stalled stream fails
    /// with a `Timeout` error instead of holding the run.
    ///
    /// See [`HttpTimeouts`](crate::HttpTimeouts) for the defaults.
    ///
    /// # Example
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig};
    /// use adk_model::HttpTimeouts;
    ///
    /// let client = DeepSeekClient::new(DeepSeekConfig::v4_flash("sk-key"))?
    ///     .with_timeouts(HttpTimeouts::new(Duration::from_secs(10), Duration::from_secs(120)))?;
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the DeepSeek HTTP client cannot be built.
    pub fn with_timeouts(mut self, timeouts: crate::HttpTimeouts) -> Result<Self, AdkError> {
        self.client = timeouts
            .apply(Client::builder())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AdkError::model(format!("failed to create HTTP client: {e}")))?;
        Ok(self)
    }

    /// Create a client for `deepseek-v4-pro` (strongest reasoning, thinking enabled).
    pub fn v4_pro(api_key: impl Into<String>) -> Result<Self, AdkError> {
        Self::new(DeepSeekConfig::v4_pro(api_key))
    }

    /// Create a client for `deepseek-flash` (fast, cost-efficient, vision-capable).
    pub fn v4_flash(api_key: impl Into<String>) -> Result<Self, AdkError> {
        Self::new(DeepSeekConfig::v4_flash(api_key))
    }

    /// Create a client for DeepSeek's balanced chat model.
    pub fn chat(api_key: impl Into<String>) -> Result<Self, AdkError> {
        Self::new(DeepSeekConfig::chat(api_key))
    }

    /// Create a client for DeepSeek's reasoning model with thinking enabled.
    pub fn reasoner(api_key: impl Into<String>) -> Result<Self, AdkError> {
        Self::new(DeepSeekConfig::reasoner(api_key))
    }

    /// Set retry configuration.
    #[must_use]
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// Set retry configuration (mutable).
    pub fn set_retry_config(&mut self, retry_config: RetryConfig) {
        self.retry_config = retry_config;
    }

    /// Get the current retry configuration.
    pub fn retry_config(&self) -> &RetryConfig {
        &self.retry_config
    }

    /// Build the API URL for chat completions.
    fn api_url(&self) -> String {
        let base = self.config.effective_base_url();
        format!("{}/chat/completions", base.trim_end_matches('/'))
    }

    /// Build a chat completion request from an LLM request.
    ///
    /// # Errors
    ///
    /// Returns `model.unsupported_config` when the config sets `seed`, which DeepSeek does not
    /// accept, or `top_logprobs`, whose results this client does not return;
    /// `request_options.invalid` when `extensions["adk"]` does not parse;
    /// `model.deepseek.effort_unsupported` when the request's effort has no DeepSeek level
    /// and its `EffortPolicy` is `Refuse`; `model.deepseek.tool_choice_in_thinking_mode` for a
    /// forced tool choice while thinking is on; `model.deepseek.tool_choice_unsupported` for a
    /// tool choice naming an undeclared tool or a hosted web tool;
    /// `model.deepseek.hosted_tool_unsupported` for a hosted web tool on a model other than
    /// `deepseek-flash`, with the hosted-tool errors of [`convert::convert_tools`]; and
    /// `model.deepseek.invalid_user_id` for an end user DeepSeek's `user_id` does not accept.
    fn build_request(
        &self,
        request: &LlmRequest,
        stream: bool,
    ) -> Result<ChatCompletionRequest, AdkError> {
        let config = request.config.as_ref();
        {
            use crate::generation_config::{Supports, reject_unsupported};
            // DeepSeek ignores the penalties in every mode, so they are dropped, not refused.
            let supports = Supports {
                stop_sequences: true,
                seed: false,
                penalties: true,
                top_logprobs: false,
            };
            reject_unsupported("deepseek", config, supports)?;
        }
        if config.is_some_and(|c| c.frequency_penalty.is_some() || c.presence_penalty.is_some()) {
            tracing::debug!("deepseek ignores frequency_penalty and presence_penalty; not sent");
        }
        // `deepseek-flash`, and the retired Flash names it serves, take images in `tool` and
        // `system` messages, where other models get a tool's images in a user message after
        // it, and serve the hosted web tools.
        let flash = matches!(
            self.config.model.as_str(),
            "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp"
        );
        let contents = if flash {
            std::borrow::Cow::Borrowed(request.contents.as_slice())
        } else {
            crate::tool_result::with_images(&request.contents)
        };
        let mut messages: Vec<_> = contents
            .iter()
            .flat_map(|content| convert::content_to_messages(content, flash))
            .collect();

        // Chat Completions' structured-output contract is JSON Output: `response_format`
        // accepts only `{"type": "json_object"}` (`json_schema` is on the Responses endpoint),
        // and the API requires the word "json" in the system or user prompt, otherwise it can
        // return empty content. https://api-docs.deepseek.com/guides/json_mode
        let response_format = match request.config.as_ref().and_then(|c| c.response_schema.as_ref())
        {
            Some(schema) => {
                if !mentions_json(&messages) {
                    messages.insert(
                        0,
                        convert::system_message(format!(
                            "Respond with a single json object matching this schema: {schema}"
                        )),
                    );
                }
                Some(ResponseFormat { format_type: "json_object".to_string() })
            }
            None => None,
        };

        let mut tools = if request.tools.is_empty() {
            None
        } else {
            Some(convert::convert_tools(&request.tools, self.config.strict_tools)?)
        };
        let hosted = |tool: &&convert::Tool| tool.function.is_none();
        if let Some(tool) = tools.iter().flatten().find(hosted)
            && !flash
        {
            return Err(refused(
                convert::HOSTED_TOOL_UNSUPPORTED,
                format!(
                    "DeepSeek serves its hosted {} on deepseek-flash only, not {}; send the \
                     request to deepseek-flash, or use adk_tool::DeepSeekWebSearchTool with \
                     OpenAIResponsesClient for web search on deepseek-v4-pro",
                    tool.tool_type, self.config.model
                ),
            ));
        }
        let options = RequestOptions::from_request(request)?;
        // DeepSeek has one service tier, caches by prefix on its own, and has no compaction.
        if let Some(tier) = &options.service_tier {
            tracing::debug!(service_tier = ?tier, "deepseek serves one tier; service_tier is not sent");
        }
        if options.cache.is_some() {
            tracing::debug!(
                "deepseek caches prompt prefixes on its own; the cache policy is not sent"
            );
        }
        if let Some(compaction) = &options.compaction {
            tracing::debug!(compaction = ?compaction, "deepseek has no compaction; the policy is not sent");
        }
        if let Some(model) = &options.model {
            tracing::debug!(model.requested = %model, "a single provider client ignores the request's model");
        }
        // `extensions["deepseek"]` carries the wire forms, which win over the neutral options.
        let extension = |key: &str| {
            config
                .and_then(|c| c.extensions.get("deepseek"))
                .and_then(|fields| fields.get(key))
                .filter(|value| !value.is_null())
        };
        let tool_choice = match (extension("tool_choice"), &options.tool_choice) {
            (Some(raw), _) => {
                let named = raw.pointer("/function/name").or_else(|| raw.get("type"));
                if let Some(name) = named.and_then(Value::as_str).filter(|name| {
                    convert::HOSTED_WEB_TOOLS.contains(name)
                        || tools.iter().flatten().filter(hosted).any(|tool| tool.name == *name)
                }) {
                    return Err(refused(
                        TOOL_CHOICE_UNSUPPORTED,
                        format!(
                            "DeepSeek returns HTTP 400 for a tool_choice naming the hosted \
                             {name}; send auto, and the model calls it when it needs it"
                        ),
                    ));
                }
                Some(raw.clone())
            }
            (None, None) => None,
            (None, Some(ToolChoice::Auto)) => Some(Value::from("auto")),
            (None, Some(ToolChoice::None)) => Some(Value::from("none")),
            (None, Some(ToolChoice::Required)) => Some(Value::from("required")),
            // An empty list allows no tool; the declared tools stay, so the prompt keeps them.
            (None, Some(ToolChoice::Only(names))) if names.is_empty() => Some(Value::from("none")),
            // DeepSeek has no allowed-tools list, so only the named tools are declared.
            (None, Some(ToolChoice::Only(names))) => {
                let declared = tools.as_deref().unwrap_or_default();
                if let Some(unknown) =
                    names.iter().find(|name| !declared.iter().any(|tool| &tool.name == *name))
                {
                    return Err(refused(
                        TOOL_CHOICE_UNSUPPORTED,
                        format!(
                            "tool_choice names `{unknown}`, which the request does not declare; \
                             name only declared tools"
                        ),
                    ));
                }
                if let Some(tools) = tools.as_mut() {
                    tools.retain(|tool| names.contains(&tool.name));
                }
                Some(Value::from("auto"))
            }
            (None, Some(other)) => {
                return Err(refused(
                    TOOL_CHOICE_UNSUPPORTED,
                    format!(
                        "DeepSeek has no tool_choice for {other:?}; use auto, none, required or \
                         only, or send the wire form in extensions[\"deepseek\"][\"tool_choice\"]"
                    ),
                ));
            }
        };
        let user_id = match &options.end_user {
            None => None,
            Some(user)
                if !user.id.is_empty()
                    && user.id.is_ascii()
                    && user.id.len() <= MAX_USER_ID_BYTES =>
            {
                Some(user.id.clone())
            }
            Some(user) => {
                return Err(refused(
                    INVALID_USER_ID,
                    format!(
                        "DeepSeek's user_id takes 1 to {MAX_USER_ID_BYTES} ASCII bytes, and the \
                         end user's identifier has {} bytes{}; use EndUser::hashed, which \
                         gives 64 hex characters",
                        user.id.len(),
                        if user.id.is_ascii() { "" } else { " with non-ASCII characters" }
                    ),
                ));
            }
        };
        let safety_check = match extension("safety_check") {
            Some(Value::String(level)) => Some(serde_json::json!({ "level": level })),
            Some(raw) => Some(raw.clone()),
            None => self.safety.map(|level| serde_json::json!({ "level": level.as_str() })),
        };
        let title = match extension("title") {
            Some(Value::Bool(enabled)) => enabled.then(|| serde_json::json!({ "enabled": true })),
            Some(raw) => Some(raw.clone()),
            None => None,
        };

        // Get generation config
        let temperature = request.config.as_ref().and_then(|c| c.temperature);
        let top_p = request.config.as_ref().and_then(|c| c.top_p);
        let max_tokens = request
            .config
            .as_ref()
            .and_then(|c| c.max_output_tokens)
            .map(|t| t as u32)
            .or(self.config.max_tokens);

        // The client's posture: `with_effort` replaces the config's thinking mode and effort.
        let (client_thinking, client_effort) = match self.effort {
            Some(DeepSeekEffort::None) => (Some(ThinkingMode::Disabled), None),
            Some(effort) => (Some(ThinkingMode::Enabled), Some(effort)),
            None => (
                self.config
                    .thinking
                    .or(self.config.thinking_enabled.then_some(ThinkingMode::Enabled)),
                self.config.reasoning_effort.map(DeepSeekEffort::from),
            ),
        };

        // The request's effort wins for this call, `RequestOptions::effort` over
        // `GenerateContentConfig::effort`; thinking the client turned off takes none.
        let (thinking, effort) = match options.effective_effort(config.and_then(|c| c.effort)) {
            None => (client_thinking, client_effort),
            Some(level) if client_thinking == Some(ThinkingMode::Disabled) => {
                tracing::debug!(
                    effort = %level,
                    "deepseek thinking is disabled; the request's effort is ignored"
                );
                (client_thinking, client_effort)
            }
            Some(level) => {
                // The API's own aliases: minimal is low, medium and xhigh are high.
                let (effort, exact) = match level {
                    EffortLevel::None => (DeepSeekEffort::None, true),
                    EffortLevel::Minimal => (DeepSeekEffort::Low, false),
                    EffortLevel::Low => (DeepSeekEffort::Low, true),
                    EffortLevel::Medium => (DeepSeekEffort::High, false),
                    EffortLevel::High => (DeepSeekEffort::High, true),
                    EffortLevel::XHigh => (DeepSeekEffort::High, false),
                    EffortLevel::Max => (DeepSeekEffort::Max, true),
                    // A level added after this client: the API's default.
                    _ => (DeepSeekEffort::High, false),
                };
                if !exact {
                    if options.effort_policy == EffortPolicy::Refuse {
                        return Err(AdkError::new(
                            ErrorComponent::Model,
                            ErrorCategory::InvalidInput,
                            EFFORT_UNSUPPORTED,
                            format!(
                                "{} takes reasoning effort none, low, high or max, not {level}; \
                                 choose one of those, or use EffortPolicy::Clamp to send \
                                 {effort}",
                                self.config.model
                            ),
                        )
                        .with_provider("deepseek"));
                    }
                    tracing::debug!(
                        effort.requested = %level,
                        effort.sent = %effort,
                        "deepseek has no such effort level; sending the nearest"
                    );
                }
                match effort {
                    DeepSeekEffort::None => (Some(ThinkingMode::Disabled), None),
                    effort => (client_thinking, Some(effort)),
                }
            }
        };
        // Thinking is on unless turned off, and DeepSeek answers a forced choice in thinking
        // mode with HTTP 400, except `required` beside a hosted web tool, which acts as `auto`.
        let hosted_declared = tools.iter().flatten().any(|tool| hosted(&tool));
        let forced = tool_choice.as_ref().is_some_and(|choice| {
            choice.is_object()
                || choice.as_str().is_some_and(|mode| mode == "required" && !hosted_declared)
        });
        if hosted_declared
            && thinking != Some(ThinkingMode::Disabled)
            && tool_choice.as_ref().and_then(Value::as_str) == Some("required")
        {
            tracing::debug!(
                model.name = %self.config.model,
                "tool_choice required beside a hosted web tool acts as auto in thinking mode"
            );
        }
        if forced && thinking != Some(ThinkingMode::Disabled) {
            return Err(refused(
                TOOL_CHOICE_IN_THINKING,
                format!(
                    "{} returns HTTP 400 for tool_choice {} in thinking mode; turn thinking \
                     off for this call with effort none, or let the model choose with \
                     ToolChoice::Auto",
                    self.config.model,
                    tool_choice.as_ref().map(Value::to_string).unwrap_or_default()
                ),
            ));
        }
        let thinking = thinking.map(|mode| match mode {
            ThinkingMode::Enabled => ThinkingConfig::enabled(),
            ThinkingMode::Disabled => ThinkingConfig::disabled(),
        });

        Ok(ChatCompletionRequest {
            model: self.config.model.clone(),
            messages,
            temperature,
            top_p,
            max_tokens,
            stream: Some(stream),
            tools,
            response_format,
            thinking,
            reasoning_effort: effort.map(|effort| effort.as_str().to_string()),
            stop: config.map(|c| c.stop_sequences.clone()).filter(|stop| !stop.is_empty()),
            tool_choice,
            safety_check,
            title,
            user_id,
        })
    }
}

/// Whether the conversation already satisfies DeepSeek's requirement that the word
/// "json" appear in the prompt when JSON Output is enabled.
fn mentions_json(messages: &[convert::Message]) -> bool {
    messages.iter().any(|message| {
        message.content.as_deref().is_some_and(|text| text.to_lowercase().contains("json"))
    })
}

#[async_trait]
impl Llm for DeepSeekClient {
    // The model's output limit bounds every request, whatever `max_tokens` it sends.
    fn max_cost_micro_usd(&self, request: &adk_core::LlmRequest) -> Option<u64> {
        crate::pricing::PricingCatalog::standard().max_cost_micro_usd(
            Some("deepseek"),
            self.name(),
            request,
            None,
        )
    }

    fn context_window(&self) -> Option<u64> {
        crate::pricing::PricingCatalog::standard().context_window(Some("deepseek"), self.name())
    }

    fn data_destinations(&self) -> Vec<adk_core::DataDestination> {
        vec![adk_core::DataDestination::of_url("deepseek", self.config.effective_base_url())]
    }

    fn name(&self) -> &str {
        &self.config.model
    }

    fn schema_adapter(&self) -> &dyn SchemaAdapter {
        // DeepSeek uses the OpenAI-compatible API, so it uses the same transforms
        // as OpenAiSchemaAdapter (which is functionally identical to GenericSchemaAdapter).
        static ADAPTER: GenericSchemaAdapter = GenericSchemaAdapter;
        &ADAPTER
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
            &adk_core::history::ProviderOrigin::new("deepseek", &self.config.model),
        );
        let usage_span =
            crate::telemetry::inference_span("deepseek", &self.config.model, stream, &request);
        let api_url = self.api_url();
        let api_key = self.config.api_key.clone();
        let chat_request = self.build_request(&request, stream)?;
        let client = self.client.clone();
        let retry_config = self.retry_config.clone();
        let model = self.config.model.clone();
        let json_output = chat_request.response_format.is_some();
        // The API thinks unless the request turns thinking off, so reasoning streams as it
        // arrives; reasoning sent despite `disabled` is held for the final chunk.
        let thinking_enabled = chat_request
            .thinking
            .as_ref()
            .is_none_or(|thinking| thinking.thinking_type != "disabled");

        let response_stream = try_stream! {
            let response = execute_with_retry(&retry_config, is_retryable_model_error, || {
                let client = client.clone();
                let api_url = api_url.clone();
                let api_key = api_key.clone();
                let chat_request = chat_request.clone();
                async move {
                    let response = client
                        .post(&api_url)
                        .header("Authorization", format!("Bearer {api_key}"))
                        .header("Content-Type", "application/json")
                        .json(&chat_request)
                        .send()
                        .await
                        .map_err(|e| AdkError::new(
                            ErrorComponent::Model,
                            crate::http_timeouts::transport_category(&e),
                            "model.deepseek.request",
                            format!("DeepSeek API request failed: {e}"),
                        ).with_provider("deepseek"))?;

                    if !response.status().is_success() {
                        let status = response.status();
                        let status_code = status.as_u16();
                        let retry_after = response
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|value| value.to_str().ok())
                            .and_then(crate::retry::parse_retry_after);
                        let error_text = response.text().await.unwrap_or_default();
                        // The safety check's input rejection is billed at the cache-hit price
                        // and final: no retry, and no fallback to another model.
                        if status_code == 400
                            && error_text.to_ascii_lowercase().contains("content exists risk")
                        {
                            let stop = AdkError::policy_stop(
                                "deepseek",
                                "content_exists_risk",
                                "DeepSeek's safety check rejected the input (HTTP 400 Content \
                                 Exists Risk); review the request before sending it again",
                            )
                            .with_upstream_status(status_code);
                            let usage = serde_json::from_str::<Value>(&error_text)
                                .ok()
                                .and_then(|body| body.get("usage").and_then(convert::usage));
                            return Err(match usage {
                                Some(usage) => stop.with_usage_metadata(usage),
                                None => stop,
                            });
                        }
                        let error = AdkError::new(
                            ErrorComponent::Model,
                            crate::retry::category_for_status_code(status_code),
                            "model.deepseek.api_error",
                            format!(
                                "DeepSeek API error (HTTP {status}): {}",
                                adk_core::upstream_excerpt(&error_text)
                            ),
                        ).with_upstream_status(status_code).with_provider("deepseek");
                        let error = crate::error_metadata::classify_quota(
                            error,
                            crate::error_metadata::body_reports_exhausted_quota(&error_text),
                        );
                        return Err(crate::retry::with_retry_after(
                            crate::error_metadata::from_body(error, &error_text),
                            retry_after,
                        ));
                    }

                    Ok(response)
                }
            })
            .await?;

            if stream {
                let mut byte_stream = response.bytes_stream();
                let mut buffer = Vec::new();
                let mut finished = false;
                let mut tool_call_accumulators: std::collections::HashMap<u32, (String, String, String)> =
                    std::collections::HashMap::new();
                let mut reasoning_buffer = String::new();
                // What the safety check blocked, reported on the final chunk.
                let mut refusal = String::new();
                // Whether any answer text arrived, for a JSON Output reply DeepSeek blanked.
                let mut answered = false;
                // A finished generation that fails the call, raised once its usage is read.
                let mut rejected: Option<AdkError> = None;
                // The response id every chunk carries; the receipt keeps it as the request id.
                // DeepSeek serves one tier, so no tier is echoed.
                let mut response_id: Option<String> = None;

                'body: while let Some(chunk_result) = byte_stream.next().await {
                    let chunk = match chunk_result {
                        Ok(chunk) => chunk,
                        Err(_) if finished => break,
                        Err(error) => Err(crate::stream_error::interrupted("deepseek", INCOMPLETE_STREAM, &error))?,
                    };

                    buffer.extend_from_slice(&chunk);

                    while let Some(line) = match crate::sse::take_line(&mut buffer) {
                        Ok(line) => line,
                        Err(_) if finished => break 'body,
                        Err(error) => Err(error)?,
                    } {

                        if line == "data: [DONE]" && finished {
                            break 'body;
                        }
                        if line.is_empty() || line == "data: [DONE]" {
                            continue;
                        }

                        if let Some(data) = line.strip_prefix("data: ") {
                            let value = match serde_json::from_str::<serde_json::Value>(data) {
                                Ok(value) => value,
                                Err(_) if finished => continue,
                                Err(error) => Err(crate::stream_error::undecodable("deepseek", INVALID_CHUNK, &error))?,
                            };
                            if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
                                Err(generation_failed(error, value.get("usage"), &model))?;
                            }
                            match serde_json::from_value::<ChatCompletionResponse>(value) {
                                Ok(chunk_response) => {
                                    if !chunk_response._id.is_empty() {
                                        response_id = Some(chunk_response._id.clone());
                                    }
                                    if chunk_response.choices.is_empty() {
                                        if let Some(error) = rejected.take() {
                                            rejected = Some(with_billed_usage(error, chunk_response.usage.as_ref(), &model));
                                        } else if let Some(usage) = chunk_response.usage.as_ref().and_then(convert::usage) {
                                            let mut response = LlmResponse { usage_metadata: Some(usage), partial: true, ..Default::default() };
                                            crate::usage_tracking::record_echo(&mut response, response_id.as_deref(), None);
                                            yield response;
                                        }
                                        continue;
                                    }
                                    if let Some(choice) = chunk_response.choices.first() {
                                        if let Some(delta) = &choice.delta {
                                            if let Some(blocked) = &delta.refusal {
                                                refusal.push_str(blocked);
                                            }
                                            answered |= delta
                                                .content
                                                .as_deref()
                                                .is_some_and(|text| !text.trim().is_empty());
                                            // Accumulate reasoning content
                                            if let Some(reasoning) = &delta.reasoning_content
                                                && !reasoning.is_empty() {
                                                    reasoning_buffer.push_str(reasoning);
                                                    if thinking_enabled {
                                                        yield LlmResponse {
                                                            content: Some(adk_core::Content {
                                                                role: "model".to_string(),
                                                                parts: vec![Part::Thinking {
                                                                    thinking: reasoning.clone(),
                                                                    signature: None,
                                                                }],
                                                            }),
                                                            partial: true,
                                                            turn_complete: false,
                                                            ..Default::default()
                                                        };
                                                    }
                                                }

                                            // Handle tool calls
                                            if let Some(tool_calls) = &delta.tool_calls {
                                                for tc in tool_calls {
                                                    let index = tc.index;
                                                    let entry = tool_call_accumulators
                                                        .entry(index)
                                                        .or_insert_with(|| {
                                                            let call_id = tc.id.clone().unwrap_or_else(|| {
                                                                format!("call_{index}")
                                                            });
                                                            (call_id, String::new(), String::new())
                                                        });
                                                    if let Some(id) = &tc.id {
                                                        entry.0.clone_from(id);
                                                    }
                                                    if let Some(func) = &tc.function {
                                                        if let Some(name) = &func.name {
                                                            entry.1.clone_from(name);
                                                        }
                                                        if let Some(args_chunk) = &func.arguments {
                                                            entry.2.push_str(args_chunk);
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Check for finish
                                        if choice.finish_reason.is_some() {
                                            if choice.finish_reason.as_deref() == Some("error") {
                                                Err(generation_failed(&Value::Null, chunk_response.usage.as_ref(), &model))?;
                                            }
                                            finished = true;
                                            if choice.finish_reason.as_deref() == Some(convert::INSUFFICIENT_SYSTEM_RESOURCE) {
                                                // A usage trailer may still follow; the error carries it.
                                                rejected = Some(insufficient_resources(chunk_response.usage.as_ref(), &model));
                                                continue;
                                            }
                                            if json_output
                                                && !answered
                                                && tool_call_accumulators.is_empty()
                                                && choice.finish_reason.as_deref() == Some("stop")
                                            {
                                                // A usage trailer may still follow; the error carries it.
                                                rejected = Some(blank_json_output(chunk_response.usage.as_ref(), &model));
                                                continue;
                                            }
                                            let interrupted = choice.finish_reason.as_deref() == Some(convert::ABORTED);
                                            let finish_reason = choice.finish_reason.as_deref().map(convert::finish_reason);

                                            if !tool_call_accumulators.is_empty() {
                                                let mut sorted_calls: Vec<_> =
                                                    tool_call_accumulators.drain().collect();
                                                sorted_calls.sort_by_key(|(idx, _)| *idx);
                                                let tool_calls = sorted_calls
                                                    .into_iter()
                                                    .map(|(_, (id, name, args_str))| {
                                                        let args = crate::tool_args::streamed_tool_arguments(
                                                            "deepseek",
                                                            &name,
                                                            &args_str,
                                                        );
                                                        (id, name, args)
                                                    })
                                                    .collect::<Vec<_>>();
                                                let tool_reasoning = convert::pending_reasoning(
                                                    &mut reasoning_buffer,
                                                    thinking_enabled,
                                                );
                                                let mut response = convert::create_tool_call_response(
                                                    tool_calls,
                                                    finish_reason,
                                                    tool_reasoning,
                                                );
                                                response.usage_metadata = chunk_response.usage.as_ref().and_then(convert::usage);
                                                response.interrupted = interrupted;
                                                crate::usage_tracking::record_echo(&mut response, response_id.as_deref(), None);
                                                yield response;
                                                continue;
                                            }

                                            let parts = convert::final_chunk_parts(
                                                choice.delta.as_ref(),
                                                &mut reasoning_buffer,
                                                thinking_enabled,
                                            );

                                            let content = if parts.is_empty() {
                                                None
                                            } else {
                                                Some(adk_core::Content {
                                                    role: "model".to_string(),
                                                    parts,
                                                })
                                            };
                                            // Tool-call turns are not complete (issue #401).
                                            let turn_complete = content
                                                .as_ref()
                                                .is_none_or(|c| !c.has_function_calls());

                                            let mut response = LlmResponse {
                                                content,
                                                usage_metadata: chunk_response.usage.as_ref().and_then(convert::usage),
                                                finish_reason,
                                                partial: false,
                                                turn_complete,
                                                interrupted,
                                                error_message: (!refusal.is_empty()).then(|| std::mem::take(&mut refusal)),
                                                ..Default::default()
                                            };
                                            crate::usage_tracking::record_echo(&mut response, response_id.as_deref(), None);
                                            yield response;
                                        } else {
                                            // Emit partial text content and accumulate
                                            if let Some(delta) = &choice.delta
                                                && let Some(text) = &delta.content
                                                    && !text.is_empty() {
                                                        yield LlmResponse {
                                                            content: Some(adk_core::Content {
                                                                role: "model".to_string(),
                                                                parts: vec![Part::Text {
                                                                    text: text.clone(),
                                                                }],
                                                            }),
                                                            partial: true,
                                                            turn_complete: false,
                                                            ..Default::default()
                                                        };
                                                    }
                                        }
                                    }
                                }
                                Err(_) if finished => {},
                                Err(error) => {
                                    Err(crate::stream_error::undecodable("deepseek", INVALID_CHUNK, &error))?;
                                }
                            }
                        }
                    }
                }
                if let Some(error) = rejected {
                    Err(error)?;
                }
                if !finished {
                    Err(crate::stream_error::incomplete(
                        "deepseek",
                        INCOMPLETE_STREAM,
                        "the response finished",
                    ))?;
                }
            } else {
                // Non-streaming mode
                let response_text = response.text().await.map_err(|e| AdkError::new(
                    ErrorComponent::Model,
                    crate::http_timeouts::transport_category(&e),
                    "model.deepseek.request",
                    format!("failed to read response: {e}"),
                ).with_provider("deepseek"))?;

                let parse_error = |e: serde_json::Error| AdkError::model(format!(
                    "failed to parse response: {}",
                    adk_core::json_error_summary(&e)
                ));
                let body: Value = serde_json::from_str(&response_text).map_err(parse_error)?;
                // A generation that fails after the response started answers HTTP 200 with
                // `{"error": ..., "usage": ...}`.
                if let Some(error) = body.get("error").filter(|error| !error.is_null()) {
                    Err(generation_failed(error, body.get("usage"), &model))?;
                }
                let chat_response: ChatCompletionResponse =
                    serde_json::from_value(body).map_err(parse_error)?;
                if chat_response.choices.first().and_then(|choice| choice.finish_reason.as_deref())
                    == Some(convert::INSUFFICIENT_SYSTEM_RESOURCE)
                {
                    Err(insufficient_resources(chat_response.usage.as_ref(), &model))?;
                }
                let mut response = convert::from_response(&chat_response);
                crate::usage_tracking::record_echo(&mut response, Some(&chat_response._id), None);
                let blank = response.content.as_ref().is_none_or(|content| {
                    !content.has_function_calls()
                        && content.parts.iter().filter_map(Part::text).all(|text| text.trim().is_empty())
                });
                if json_output
                    && blank
                    && chat_response.choices.first().and_then(|choice| choice.finish_reason.as_deref())
                        == Some("stop")
                {
                    Err(blank_json_output(chat_response.usage.as_ref(), &model))?;
                }

                yield response;
            }
        };

        let response_stream: LlmResponseStream = Box::pin(response_stream);
        let response_stream = if stream {
            crate::usage_tracking::with_terminal_usage(response_stream)
        } else {
            response_stream
        };
        Ok(crate::usage_tracking::with_priced_usage_tracking(
            response_stream,
            usage_span,
            "deepseek",
            &self.config.model,
        ))
    }
}

#[cfg(test)]
mod response_format_tests {
    //! `build_request` read temperature, top-p, token limits, tools, thinking, and
    //! reasoning effort but always sent `response_format: None`, even with a
    //! `response_schema` present, while the module advertised structured JSON output.
    //! The schema reached the model only as the agent's textual instruction, so native
    //! enforcement was never requested and structured turns could cost retries.

    use super::*;
    use adk_core::{Content, GenerateContentConfig, LlmRequest};
    use serde_json::json;

    fn client() -> DeepSeekClient {
        DeepSeekClient::chat("test-key").expect("client builds")
    }

    fn schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": { "answer": { "type": "string" } },
            "required": ["answer"]
        })
    }

    fn request_with(config: Option<GenerateContentConfig>, prompt: &str) -> LlmRequest {
        let mut request =
            LlmRequest::new("deepseek-flash", vec![Content::new("user").with_text(prompt)]);
        request.config = config;
        request
    }

    #[test]
    fn a_response_schema_requests_json_output() {
        let request = request_with(
            Some(GenerateContentConfig { response_schema: Some(schema()), ..Default::default() }),
            "give me the answer as json",
        );

        let built = client().build_request(&request, false).expect("request builds");
        let wire = serde_json::to_value(&built).expect("request serializes");

        // DeepSeek accepts only `json_object`; there is no `json_schema` mode.
        assert_eq!(
            wire["response_format"],
            json!({ "type": "json_object" }),
            "a response schema must request DeepSeek's JSON Output mode"
        );
    }

    #[test]
    fn no_schema_leaves_the_response_format_unset() {
        let request = request_with(None, "hello");
        let built = client().build_request(&request, false).expect("request builds");
        let wire = serde_json::to_value(&built).expect("request serializes");

        assert!(
            wire.get("response_format").is_none(),
            "an ordinary turn must not request JSON Output"
        );
    }

    #[test]
    fn the_documented_json_keyword_requirement_is_satisfied() {
        // DeepSeek requires the word "json" in the system or user prompt whenever
        // JSON Output is enabled, or the API may return empty content.
        let request = request_with(
            Some(GenerateContentConfig { response_schema: Some(schema()), ..Default::default() }),
            "summarise the document",
        );

        let built = client().build_request(&request, false).expect("request builds");

        assert!(
            built.messages.iter().any(|m| m
                .content
                .as_deref()
                .is_some_and(|text| text.to_lowercase().contains("json"))),
            "enabling JSON Output without the keyword risks empty responses"
        );
    }

    #[test]
    fn an_existing_json_mention_is_not_duplicated() {
        let request = request_with(
            Some(GenerateContentConfig { response_schema: Some(schema()), ..Default::default() }),
            "reply in json please",
        );

        let built = client().build_request(&request, false).expect("request builds");

        assert_eq!(
            built.messages.len(),
            1,
            "the prompt already mentions json, so nothing needs to be added"
        );
    }

    #[test]
    fn stop_sequences_are_sent_penalties_dropped_and_seed_rejected() {
        let request = request_with(
            Some(GenerateContentConfig {
                stop_sequences: vec!["END".to_string()],
                presence_penalty: Some(0.5),
                frequency_penalty: Some(0.25),
                ..Default::default()
            }),
            "hi",
        );
        let wire = serde_json::to_value(client().build_request(&request, false).unwrap()).unwrap();
        assert_eq!(wire["stop"], json!(["END"]));
        // DeepSeek documents both penalties as deprecated and ignored in every mode.
        assert_eq!(wire.get("presence_penalty"), None);
        assert_eq!(wire.get("frequency_penalty"), None);

        for config in [
            GenerateContentConfig { seed: Some(1), ..Default::default() },
            GenerateContentConfig { top_logprobs: Some(2), ..Default::default() },
        ] {
            let error = client()
                .build_request(&request_with(Some(config), "hi"), false)
                .expect_err("the field is unsupported");
            assert_eq!(error.code, "model.unsupported_config");
        }
    }
}
