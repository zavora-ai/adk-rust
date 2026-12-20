//! Muse client implementation.

use super::config::{MUSE_API_BASE, MuseApi, MuseConfig};
use super::convert::{self, ChatCompletionRequest, ChatCompletionResponse};
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};
use adk_core::{
    AdkError, EffortLevel, ErrorCategory, ErrorComponent, FinishReason, Llm, LlmRequest,
    LlmResponse, LlmResponseStream, Part, RequestOptions, ToolChoice,
};
use async_stream::try_stream;
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::Client;
use serde_json::Value;

/// Closes every object schema in `value` with `additionalProperties: false` and returns whether
/// every object lists all of its `properties` in `required`.
///
/// Meta's strict mode rejects a schema with an optional property (HTTP 400), so such a schema is
/// sent with `strict: false`, which the API still constrains the output to. The caller's
/// `required` lists are never rewritten.
fn fit_strict_mode(value: &mut Value) -> bool {
    match value {
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("object") {
                object.entry("additionalProperties".to_string()).or_insert(Value::Bool(false));
            }
            let lists_every_property = match object.get("properties") {
                Some(Value::Object(properties)) => {
                    let required = object.get("required").and_then(Value::as_array);
                    properties.keys().all(|key| {
                        required.is_some_and(|required| {
                            required.iter().any(|name| name.as_str() == Some(key.as_str()))
                        })
                    })
                }
                _ => true,
            };
            // `&=` does not short-circuit, so every object is closed even after an optional one.
            let mut strict = lists_every_property;
            for child in object.values_mut() {
                strict &= fit_strict_mode(child);
            }
            strict
        }
        Value::Array(items) => {
            let mut strict = true;
            for item in items {
                strict &= fit_strict_mode(item);
            }
            strict
        }
        _ => true,
    }
}

/// Refuses an `extensions["muse"]["tool_choice"]` other than `auto`, the only value the Meta
/// Model API accepts on Chat Completions and Responses; `none`, `required` and named functions
/// return HTTP 400.
fn refuse_forced_tool_choice(options: Option<&Value>) -> Result<(), AdkError> {
    match options.and_then(|options| options.get("tool_choice")) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(choice)) if choice == "auto" => Ok(()),
        Some(choice) => Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.unsupported_config",
            format!(
                "the Meta Model API accepts only `auto` for `tool_choice`, not `{choice}`; \
                 remove `tool_choice` from extensions[\"muse\"] or set it to \"auto\""
            ),
        )
        .with_provider("muse")),
    }
}

/// Structured-output format for Muse, named after the model: strict when the schema fits Meta's
/// strict mode (see `fit_strict_mode`), otherwise non-strict.
fn response_format_for(model: &str, schema: &Value) -> convert::ResponseFormat {
    let mut schema = schema.clone();
    let strict = fit_strict_mode(&mut schema);
    let mut name: String = model
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .take(64)
        .collect();
    if name.is_empty() {
        name.push_str("response");
    }
    convert::ResponseFormat {
        format_type: "json_schema".to_string(),
        json_schema: convert::JsonSchema { name, schema, strict },
    }
}

/// Stream that ended, or whose connection failed, before the response finished.
const INCOMPLETE_STREAM: &str = "model.muse.incomplete_stream";
/// Stream chunk that is not valid JSON or not a chat completion chunk.
const INVALID_CHUNK: &str = "model.muse.invalid_chunk";
/// Error Muse reported inside the stream.
const STREAM_ERROR: &str = "model.muse.stream_error";

/// The longest `safety_identifier` Meta accepts, in characters.
const MAX_SAFETY_IDENTIFIER_CHARS: usize = 64;

/// Meta's request fields for the neutral options: `safety_identifier` from
/// `RequestOptions::end_user`, and `prompt_cache_key` and `prompt_cache_retention` (`in_memory`
/// for `CacheTtl::Short`, `24h` for `CacheTtl::Long`) from `RequestOptions::cache`. A tool
/// choice of `Auto` is Meta's default and sends nothing; `service_tier`, `compaction` and
/// `model` have no Meta field and are dropped with a `debug` log.
///
/// `overrides` is `extensions["muse"]`, whose values win: a neutral value it replaces is not
/// checked, and the `safety_identifier` it sends is checked instead.
///
/// # Errors
///
/// Returns `model.muse.invalid_safety_identifier` for a `safety_identifier` sent that is empty,
/// not a string or longer than 64 characters, and `model.unsupported_config` for a neutral tool
/// choice other than `Auto`, which Meta refuses with HTTP 400.
fn option_fields(
    options: &RequestOptions,
    overrides: Option<&Value>,
) -> Result<serde_json::Map<String, Value>, AdkError> {
    let overridden = |key: &str| {
        overrides.and_then(|overrides| overrides.get(key)).filter(|value| !value.is_null())
    };
    if overridden("tool_choice").is_none()
        && let Some(choice) =
            options.tool_choice.as_ref().filter(|choice| !matches!(choice, ToolChoice::Auto))
    {
        return Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.unsupported_config",
            format!(
                "the Meta Model API accepts only the `auto` tool choice, not {choice:?}; leave \
                 RequestOptions::tool_choice unset or set it to ToolChoice::Auto"
            ),
        )
        .with_provider("muse"));
    }
    let invalid_identifier = |length: usize| {
        AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.muse.invalid_safety_identifier",
            format!(
                "Meta's safety_identifier takes 1 to {MAX_SAFETY_IDENTIFIER_CHARS} characters, \
                 and the one sent has {length}; use EndUser::hashed, which gives 64 hex \
                 characters"
            ),
        )
        .with_provider("muse")
    };
    let fits = |identifier: &str| {
        let length = identifier.chars().count();
        if length == 0 || length > MAX_SAFETY_IDENTIFIER_CHARS {
            Err(invalid_identifier(length))
        } else {
            Ok(())
        }
    };
    let mut fields = serde_json::Map::new();
    if let Some(identifier) = overridden("safety_identifier") {
        fits(identifier.as_str().ok_or_else(|| invalid_identifier(0))?)?;
    } else if let Some(user) = &options.end_user {
        fits(&user.id)?;
        fields.insert("safety_identifier".to_string(), Value::from(user.id.clone()));
    }
    if let Some(cache) = &options.cache {
        if let Some(key) = &cache.key {
            fields.insert("prompt_cache_key".to_string(), Value::from(key.clone()));
        }
        let retention = match cache.ttl {
            Some(adk_core::CacheTtl::Short) => Some("in_memory"),
            Some(adk_core::CacheTtl::Long) => Some("24h"),
            _ => None,
        };
        if let Some(retention) = retention {
            fields.insert("prompt_cache_retention".to_string(), Value::from(retention));
        }
    }
    for (option, set) in [
        ("service_tier", options.service_tier.is_some()),
        ("compaction", options.compaction.is_some()),
        ("model", options.model.is_some()),
    ] {
        if set {
            tracing::debug!(option, "the Meta Model API has no field for this option; not sent");
        }
    }
    Ok(fields)
}

/// Muse client for Meta's Muse Spark models.
///
/// Calls Chat Completions by default, or the Responses API with
/// [`MuseConfig::with_api`]`(`[`MuseApi::Responses`]`)` (feature `muse-responses`).
///
/// # Example
///
/// ```rust,ignore
/// use adk_model::muse::{MuseClient, MuseConfig};
///
/// let client = MuseClient::new(MuseConfig::spark_1_3(
///     std::env::var("META_API_KEY").unwrap()
/// ))?;
/// ```
pub struct MuseClient {
    client: Client,
    config: MuseConfig,
    retry_config: RetryConfig,
    /// The Open Responses engine, when the config selects [`MuseApi::Responses`].
    #[cfg(feature = "muse-responses")]
    responses: Option<crate::openai::OpenAIResponsesClient>,
}

impl MuseClient {
    /// Create a new Muse client.
    ///
    /// # Errors
    ///
    /// Returns `model.muse.invalid_config` when the config selects [`MuseApi::Responses`]
    /// without the `muse-responses` feature, or an error when an HTTP client cannot be
    /// built.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::muse::{MuseApi, MuseClient, MuseConfig};
    ///
    /// let chat = MuseClient::new(MuseConfig::spark_1_3("LLM-key"))?;
    /// assert_eq!(chat.api(), MuseApi::ChatCompletions);
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn new(config: MuseConfig) -> Result<Self, AdkError> {
        crate::catalog::warn_if_obsolete("muse", &config.model);
        let client = crate::HttpTimeouts::default()
            .apply(Client::builder())
            .build()
            .map_err(|e| AdkError::model(format!("Failed to create HTTP client: {e}")))?;
        #[cfg(feature = "muse-responses")]
        let responses = match config.api {
            MuseApi::ChatCompletions => None,
            MuseApi::Responses => {
                // The engine sends every `text.format` schema as strict with only its root
                // closed; Meta's strict mode needs every object closed and fully required.
                let strict_fit: crate::openai::RequestAdapter =
                    std::sync::Arc::new(|body, _headers| {
                        if let Some(format) =
                            body.pointer_mut("/text/format").and_then(Value::as_object_mut)
                            && format.get("type").and_then(Value::as_str) == Some("json_schema")
                            && let Some(schema) = format.get_mut("schema")
                        {
                            let strict = fit_strict_mode(schema);
                            format.insert("strict".to_string(), Value::Bool(strict));
                        }
                        Ok(())
                    });
                Some(
                    crate::openai::OpenAIResponsesClient::new(
                        crate::openai::OpenAIResponsesConfig::new(
                            config.api_key.clone(),
                            config.model.clone(),
                        )
                        .with_base_url(config.effective_base_url().trim_end_matches('/'))
                        .with_open_responses_mode(true),
                    )?
                    .with_provider_name("muse")
                    .with_request_adapter(strict_fit),
                )
            }
        };
        #[cfg(not(feature = "muse-responses"))]
        if config.api == MuseApi::Responses {
            return Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                "model.muse.invalid_config",
                "MuseApi::Responses needs the adk-model `muse-responses` feature",
            )
            .with_provider("muse"));
        }

        Ok(Self {
            client,
            config,
            retry_config: RetryConfig::default(),
            #[cfg(feature = "muse-responses")]
            responses,
        })
    }

    /// The endpoint the client calls.
    pub fn api(&self) -> MuseApi {
        self.config.api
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
    /// use adk_model::muse::{MuseClient, MuseConfig};
    /// use adk_model::HttpTimeouts;
    ///
    /// let client = MuseClient::new(MuseConfig::new("LLM-key", "muse-spark-1.3"))?
    ///     .with_timeouts(HttpTimeouts::new(Duration::from_secs(10), Duration::from_secs(120)))?;
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the Muse HTTP client cannot be built.
    pub fn with_timeouts(mut self, timeouts: crate::HttpTimeouts) -> Result<Self, AdkError> {
        self.client = timeouts
            .apply(Client::builder())
            .build()
            .map_err(|e| AdkError::model(format!("Failed to create HTTP client: {e}")))?;
        #[cfg(feature = "muse-responses")]
        {
            self.responses =
                self.responses.map(|responses| responses.with_timeouts(timeouts)).transpose()?;
        }
        Ok(self)
    }

    /// Set the retry configuration (builder pattern).
    #[must_use]
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.set_retry_config(retry_config);
        self
    }

    /// Set the retry configuration (mutable reference).
    pub fn set_retry_config(&mut self, retry_config: RetryConfig) {
        #[cfg(feature = "muse-responses")]
        if let Some(responses) = self.responses.as_mut() {
            responses.set_retry_config(retry_config.clone());
        }
        self.retry_config = retry_config;
    }

    /// Returns the current retry configuration.
    pub fn retry_config(&self) -> &RetryConfig {
        &self.retry_config
    }

    /// Build the API URL for chat completions.
    fn api_url(&self) -> String {
        let base = self.config.base_url.as_deref().unwrap_or(MUSE_API_BASE);
        format!("{}/chat/completions", base.trim_end_matches('/'))
    }

    /// The effort a request asks for, checked against the model's capability row under the
    /// request's `EffortPolicy`: `wire`, an `extensions["muse"]` level, when it names one, else
    /// `RequestOptions::effort`, else `GenerateContentConfig::effort`.
    ///
    /// # Errors
    ///
    /// Returns `request_options.invalid` when `extensions["adk"]` does not parse, and
    /// `model.muse.effort_unsupported` for a level outside the row under `EffortPolicy::Refuse`.
    fn requested_effort(
        &self,
        request: &LlmRequest,
        wire: Option<&str>,
    ) -> Result<Option<EffortLevel>, AdkError> {
        let options = RequestOptions::from_request(request)?;
        let named = wire.and_then(|level| {
            serde_json::from_value::<EffortLevel>(Value::String(level.to_string())).ok()
        });
        let level = match named {
            Some(level) => Some(level),
            None => options.effective_effort(request.config.as_ref().and_then(|c| c.effort)),
        };
        level
            .map(|level| {
                crate::catalog::validate_effort(
                    "muse",
                    &self.config.model,
                    level,
                    options.effort_policy,
                )
            })
            .transpose()
    }

    /// The request the Responses engine sends: the Muse request profile checked, the
    /// `extensions["muse"]` options moved to the engine's namespace, the effort checked
    /// against the model's capability row, and the output cap raised to
    /// [`MUSE_MIN_MAX_TOKENS`](super::config::MUSE_MIN_MAX_TOKENS).
    ///
    /// # Errors
    ///
    /// Returns `model.unsupported_config` for a setting the Meta Responses API rejects,
    /// `model.muse.effort_unsupported` for an effort outside the model's row under
    /// `EffortPolicy::Refuse`, and `model.muse.invalid_safety_identifier` for an end user Meta's
    /// `safety_identifier` does not accept.
    #[cfg(feature = "muse-responses")]
    fn responses_request(
        &self,
        mut request: LlmRequest,
        stream: bool,
    ) -> Result<LlmRequest, AdkError> {
        crate::generation_config::reject_unsupported(
            "muse",
            request.config.as_ref(),
            crate::generation_config::Supports {
                stop_sequences: false,
                seed: false,
                penalties: false,
                top_logprobs: false,
            },
        )?;
        let unsupported = |message: &str| {
            AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                "model.unsupported_config",
                message,
            )
            .with_provider("muse")
        };
        let config = request.config.get_or_insert_with(Default::default);
        let options = config.extensions.remove("muse");
        let option = |key: &str| options.as_ref().and_then(|options| options.get(key));
        if stream && option("background").and_then(Value::as_bool) == Some(true) {
            return Err(unsupported(
                "the Meta Responses API rejects `background` with streaming; send the background request without streaming and poll it",
            ));
        }
        let wire_effort = option("reasoning")
            .and_then(|reasoning| reasoning.get("effort"))
            .and_then(Value::as_str);
        if wire_effort == Some("none") {
            return Err(unsupported(
                "the Meta Responses API rejects reasoning effort `none`; use `low`",
            ));
        }
        refuse_forced_tool_choice(options.as_ref())?;
        let encrypted = option("include").and_then(Value::as_array).is_some_and(|include| {
            include.iter().any(|item| item.as_str() == Some("reasoning.encrypted_content"))
        });
        if encrypted && option("previous_response_id").is_some() {
            return Err(unsupported(
                "the Meta Responses API rejects `reasoning.encrypted_content` with `previous_response_id`; chain turns with `previous_response_id` alone",
            ));
        }
        // The engine reads `extensions["openai"]`; an OpenAI namespace set for another client
        // is not sent to Meta.
        let mut forwarded: serde_json::Map<String, Value> = [
            "previous_response_id",
            "store",
            "reasoning",
            "include",
            "background",
            "prompt_cache_key",
            "prompt_cache_retention",
            "max_tool_calls",
            "parallel_tool_calls",
            "safety_identifier",
        ]
        .into_iter()
        .filter_map(|key| option(key).map(|value| (key.to_string(), value.clone())))
        .collect();
        // The neutral options fill what `extensions["muse"]` leaves unset.
        for (key, value) in
            option_fields(&RequestOptions::from_request(&request)?, options.as_ref())?
        {
            forwarded.entry(key).or_insert(value);
        }
        let wire_effort = wire_effort.map(str::to_string);
        let effort = self.requested_effort(&request, wire_effort.as_deref())?;
        let config = request.config.get_or_insert_with(Default::default);
        // The engine sends the extension's level as given, `max` included.
        if let Some(effort) = effort {
            let reasoning = forwarded
                .entry("reasoning")
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Some(reasoning) = reasoning.as_object_mut() {
                reasoning.insert("effort".to_string(), Value::from(effort.as_str()));
            }
        }
        config.extensions.insert("openai".to_string(), Value::Object(forwarded));
        // The neutral options are mapped to Meta's fields above; the engine's OpenAI mapping
        // of them (cache options, tiers, compaction) is not sent to Meta.
        config.extensions.remove(RequestOptions::NAMESPACE);
        let cap = config
            .max_output_tokens
            .and_then(|tokens| u32::try_from(tokens).ok())
            .or(self.config.max_tokens);
        config.max_output_tokens = cap
            .map(|cap| cap.max(super::config::MUSE_MIN_MAX_TOKENS))
            .and_then(|cap| i32::try_from(cap).ok());
        Ok(request)
    }

    /// Build a chat completion request from an LLM request.
    ///
    /// # Errors
    ///
    /// Returns `model.unsupported_config` when the config sets stop sequences or penalties,
    /// which Meta's Chat Completions rejects, or `top_logprobs`, which it does not document,
    /// when `extensions["muse"]` sets a `tool_choice` other than `auto`, or when the request
    /// declares a built-in tool (web search, code interpreter, computer use), which Meta offers
    /// on Responses only.
    fn build_request(
        &self,
        request: &LlmRequest,
        stream: bool,
    ) -> Result<ChatCompletionRequest, AdkError> {
        let config = request.config.as_ref();
        crate::generation_config::reject_unsupported(
            "muse",
            config,
            crate::generation_config::Supports {
                stop_sequences: false,
                seed: true,
                penalties: false,
                top_logprobs: false,
            },
        )?;
        let options = config.and_then(|c| c.extensions.get("muse"));
        refuse_forced_tool_choice(options)?;
        if let Some(name) = request.tools.iter().find_map(|(name, declaration)| {
            adk_core::builtin_tool_configuration(declaration).map(|_| name)
        }) {
            return Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                "model.unsupported_config",
                format!(
                    "Meta's Chat Completions has no built-in tools, so `{name}` cannot run; \
                     built-in tools run on Responses: set \
                     MuseConfig::with_api(MuseApi::Responses) (feature `muse-responses`)"
                ),
            )
            .with_provider("muse"));
        }
        // A tool message carries only text, so images a tool returned follow it.
        let messages: Vec<_> = crate::tool_result::with_images(&request.contents)
            .iter()
            .flat_map(convert::content_to_messages)
            .collect();

        let tools = if request.tools.is_empty() {
            None
        } else {
            Some(convert::convert_tools(&request.tools))
        };

        let temperature = request.config.as_ref().and_then(|c| c.temperature);
        let top_p = request.config.as_ref().and_then(|c| c.top_p);
        let max_tokens = request
            .config
            .as_ref()
            .and_then(|c| c.max_output_tokens)
            .map(|t| t as u32)
            .or(self.config.max_tokens)
            .map(|cap| cap.max(super::config::MUSE_MIN_MAX_TOKENS));
        let reasoning_effort =
            self.requested_effort(request, None)?.map(|level| level.as_str().to_string());
        // `extensions["muse"]` wins over the neutral options.
        let neutral = option_fields(&RequestOptions::from_request(request)?, options)?;
        let field = |key: &str| {
            options
                .and_then(|options| options.get(key))
                .or_else(|| neutral.get(key))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let response_format = config
            .and_then(|c| c.response_schema.as_ref())
            .map(|schema| response_format_for(&self.config.model, schema));

        Ok(ChatCompletionRequest {
            model: self.config.model.clone(),
            messages,
            temperature,
            top_p,
            max_tokens,
            stream: Some(stream),
            tools,
            seed: config.and_then(|c| c.seed),
            reasoning_effort,
            response_format,
            tool_choice: options
                .and_then(|options| options.get("tool_choice"))
                .filter(|choice| !choice.is_null())
                .cloned(),
            parallel_tool_calls: options
                .and_then(|options| options.get("parallel_tool_calls"))
                .and_then(Value::as_bool),
            prompt_cache_key: field("prompt_cache_key"),
            prompt_cache_retention: field("prompt_cache_retention"),
            safety_identifier: field("safety_identifier"),
        })
    }
}

#[async_trait]
impl Llm for MuseClient {
    fn max_cost_micro_usd(&self, request: &adk_core::LlmRequest) -> Option<u64> {
        // The cap sent: the request's or the client's, raised to Meta's minimum.
        let output_cap = request
            .config
            .as_ref()
            .and_then(|config| config.max_output_tokens)
            .and_then(|tokens| u32::try_from(tokens).ok())
            .or(self.config.max_tokens)
            .map(|cap| u64::from(cap.max(super::config::MUSE_MIN_MAX_TOKENS)));
        crate::pricing::PricingCatalog::standard().max_cost_micro_usd(
            Some("muse"),
            self.name(),
            request,
            output_cap,
        )
    }

    fn data_destinations(&self) -> Vec<adk_core::DataDestination> {
        vec![adk_core::DataDestination::of_url("muse", self.config.effective_base_url())]
    }

    fn name(&self) -> &str {
        &self.config.model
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
            &adk_core::history::ProviderOrigin::new("muse", &self.config.model),
        );
        #[cfg(feature = "muse-responses")]
        if let Some(responses) = &self.responses {
            let request = self.responses_request(request, stream)?;
            return responses.generate_content(request, stream).await;
        }
        let usage_span =
            crate::telemetry::inference_span("muse", &self.config.model, stream, &request);
        let api_url = self.api_url();
        let api_key = self.config.api_key.clone();
        let chat_request = self.build_request(&request, stream)?;
        let client = self.client.clone();
        let retry_config = self.retry_config.clone();

        let response_stream = try_stream! {
            // Retries only cover request setup/execution. Stream failures after start are surfaced
            // directly and are not auto-replayed.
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
                            "model.muse.request",
                            format!("Muse API request failed: {e}"),
                        ).with_provider("muse"))?;

                    if !response.status().is_success() {
                        let status = response.status();
                        let status_code = status.as_u16();
                        let retry_after = response
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|value| value.to_str().ok())
                            .and_then(crate::retry::parse_retry_after);
                        let error_text = response.text().await.unwrap_or_default();
                        let error = AdkError::new(
                            ErrorComponent::Model,
                            crate::retry::category_for_status_code(status_code),
                            "model.muse.api_error",
                            format!(
                                "Muse API error (HTTP {status}): {}",
                                adk_core::upstream_excerpt(&error_text)
                            ),
                        ).with_upstream_status(status_code).with_provider("muse");
                        return Err(crate::retry::with_retry_after(error, retry_after));
                    }

                    Ok(response)
                }
            })
            .await?;

            if stream {
                // Streaming mode - process SSE events
                let mut byte_stream = response.bytes_stream();
                // Bytes, not text: a network chunk can end inside a UTF-8 character.
                let mut buffer = Vec::new();
                // A finish reason or `[DONE]` marks a complete response; without one the
                // answer or a tool call may be truncated.
                let mut finished = false;
                let mut ended = false;
                // The response id the chunks carry; the receipt keeps it as the request id.
                // Muse serves one tier, so no tier is echoed.
                let mut response_id: Option<String> = None;

                // Accumulate tool calls across chunks
                let mut tool_call_accumulators: std::collections::HashMap<u32, (String, String, String)> =
                    std::collections::HashMap::new();

                while !ended {
                    match byte_stream.next().await {
                        Some(chunk) => buffer.extend_from_slice(&chunk.map_err(|error| {
                            crate::stream_error::interrupted("muse", INCOMPLETE_STREAM, &error)
                        })?),
                        None => {
                            ended = true;
                            // The last line may arrive without its line ending.
                            buffer.push(b'\n');
                        }
                    }

                    // Process complete SSE events
                    while let Some(line) = crate::sse::take_line(&mut buffer)? {
                        let Some(data) = crate::sse::data(&line) else {
                            continue;
                        };

                        if data == "[DONE]" {
                            if !tool_call_accumulators.is_empty() {
                                Err(crate::stream_error::incomplete(
                                    "muse",
                                    INCOMPLETE_STREAM,
                                    "its tool calls finished",
                                ))?;
                            }
                            finished = true;
                            continue;
                        }

                        let parsed = serde_json::from_str::<serde_json::Value>(data);
                        // A cut-off trailer after a finished response loses nothing.
                        if parsed.is_err() && ended && finished {
                            continue;
                        }
                        let value = parsed.map_err(|error| {
                            crate::stream_error::undecodable("muse", INVALID_CHUNK, &error)
                        })?;
                        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
                            Err(crate::stream_error::reported("muse", STREAM_ERROR, error))?;
                        }
                        // A chunk that does not decode can be the one finishing the turn,
                        // so it fails the stream rather than dropping its tool calls.
                        let chunk_response: ChatCompletionResponse = serde_json::from_value(value)
                            .map_err(|error| {
                                crate::stream_error::undecodable("muse", INVALID_CHUNK, &error)
                            })?;
                        if !chunk_response._id.is_empty() {
                            response_id = Some(chunk_response._id.clone());
                        }
                        if let Some(choice) = chunk_response.choices.first() {
                            // Handle tool call accumulation
                            if let Some(delta) = &choice.delta
                                && let Some(tool_calls) = &delta.tool_calls {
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
                                            entry.0 = id.clone();
                                        }

                                        if let Some(func) = &tc.function {
                                            if let Some(name) = &func.name {
                                                entry.1 = name.clone();
                                            }
                                            if let Some(args_chunk) = &func.arguments {
                                                entry.2.push_str(args_chunk);
                                            }
                                        }
                                    }
                                }

                            // Check for finish
                            if let Some(reason) = choice.finish_reason.as_deref() {
                                if reason == "error" {
                                    Err(crate::stream_error::reported(
                                        "muse",
                                        STREAM_ERROR,
                                        &serde_json::Value::Null,
                                    ))?;
                                }
                                finished = true;
                                let finish_reason = Some(match reason {
                                    "stop" | "tool_calls" => FinishReason::Stop,
                                    "length" => FinishReason::MaxTokens,
                                    "content_filter" => FinishReason::Safety,
                                    _ => FinishReason::Other,
                                });

                                // Emit tool calls if any
                                if !tool_call_accumulators.is_empty() {
                                    let mut sorted_calls: Vec<_> =
                                        tool_call_accumulators.drain().collect();
                                    sorted_calls.sort_by_key(|(idx, _)| *idx);

                                    let tool_calls = sorted_calls
                                        .into_iter()
                                        .map(|(_, (id, name, args_str))| {
                                            let args = crate::tool_args::streamed_tool_arguments(
                                                "muse",
                                                &name,
                                                &args_str,
                                            );
                                            (id, name, args)
                                        })
                                        .collect::<Vec<_>>();

                                    let mut response = convert::create_tool_call_response(
                                        tool_calls,
                                        finish_reason,
                                    );
                                    response.usage_metadata = chunk_response.usage_metadata();
                                    crate::usage_tracking::record_echo(&mut response, response_id.as_deref(), None);
                                    yield response;
                                    continue;
                                }

                                // Emit final response
                                let mut parts = Vec::new();

                                if let Some(delta) = &choice.delta
                                    && let Some(text) = &delta.content
                                        && !text.is_empty() {
                                            parts.push(Part::Text { text: text.clone() });
                                        }

                                let mut response = LlmResponse {
                                    content: if parts.is_empty() {
                                        None
                                    } else {
                                        Some(adk_core::Content {
                                            role: "model".to_string(),
                                            parts,
                                        })
                                    },
                                    usage_metadata: chunk_response.usage_metadata(),
                                    finish_reason,
                                    citation_metadata: None,
                                    partial: false,
                                    turn_complete: true,
                                    interrupted: false,
                                    error_code: None,
                                    error_message: None,
                                    provider_metadata: None,
                                    interaction_id: None,
                                    model: None,
                                    provider: None,
                                };
                                crate::usage_tracking::record_echo(&mut response, response_id.as_deref(), None);
                                yield response;
                            } else {
                                // Emit partial text content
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
                            }
                        }
                    }
                }
                if !finished {
                    Err(crate::stream_error::incomplete(
                        "muse",
                        INCOMPLETE_STREAM,
                        if tool_call_accumulators.is_empty() {
                            "the response finished"
                        } else {
                            "its tool calls finished"
                        },
                    ))?;
                }
            } else {
                // Non-streaming mode
                let response_text = response.text().await.map_err(|e| AdkError::new(
                    ErrorComponent::Model,
                    crate::http_timeouts::transport_category(&e),
                    "model.muse.request",
                    format!("Failed to read response: {e}"),
                ).with_provider("muse"))?;

                let chat_response: ChatCompletionResponse = serde_json::from_str(&response_text)
                    .map_err(|e| AdkError::model(format!(
                        "Failed to parse response: {}",
                        adk_core::json_error_summary(&e)
                    )))?;

                let mut response = convert::from_response(&chat_response);
                crate::usage_tracking::record_echo(&mut response, Some(&chat_response._id), None);
                yield response;
            }
        };

        Ok(crate::usage_tracking::with_priced_usage_tracking(
            Box::pin(response_stream),
            usage_span,
            "muse",
            &self.config.model,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{Content, GenerateContentConfig};

    fn request(config: GenerateContentConfig) -> LlmRequest {
        let mut request =
            LlmRequest::new("muse-spark-1.3", vec![Content::new("user").with_text("hi")]);
        request.config = Some(config);
        request
    }

    fn muse_options(options: Value) -> GenerateContentConfig {
        let mut config = GenerateContentConfig::default();
        config.extensions.insert("muse".to_string(), options);
        config
    }

    fn response_format(schema: Value) -> Value {
        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        let built = client
            .build_request(
                &request(GenerateContentConfig {
                    response_schema: Some(schema),
                    ..Default::default()
                }),
                false,
            )
            .unwrap();
        serde_json::to_value(built).unwrap()["response_format"].clone()
    }

    #[test]
    fn seed_is_sent_and_stop_penalties_and_logprobs_are_refused() {
        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        let built = client
            .build_request(
                &request(GenerateContentConfig { seed: Some(42), ..Default::default() }),
                false,
            )
            .unwrap();
        let wire = serde_json::to_value(built).unwrap();
        assert_eq!(wire["seed"], 42);
        for field in ["stop", "frequency_penalty", "presence_penalty"] {
            assert!(wire.get(field).is_none(), "{field} is never sent: {wire}");
        }

        // Meta's Chat Completions answers `stop` with HTTP 400, and documents that penalties
        // can fail the request.
        let refused = [
            (
                "stop_sequences",
                GenerateContentConfig {
                    stop_sequences: vec!["END".to_string()],
                    ..Default::default()
                },
            ),
            (
                "frequency_penalty",
                GenerateContentConfig { frequency_penalty: Some(0.25), ..Default::default() },
            ),
            (
                "presence_penalty",
                GenerateContentConfig { presence_penalty: Some(0.5), ..Default::default() },
            ),
            ("top_logprobs", GenerateContentConfig { top_logprobs: Some(2), ..Default::default() }),
        ];
        for (field, config) in refused {
            let error = client
                .build_request(&request(config), false)
                .expect_err("Muse Chat Completions cannot honour the field");
            assert_eq!(error.code, "model.unsupported_config");
            assert_eq!(error.category, ErrorCategory::InvalidInput);
            assert_eq!(error.details.provider.as_deref(), Some("muse"));
            assert!(error.message.contains(&format!("`{field}`")), "{}", error.message);
        }
    }

    #[test]
    fn tool_choice_other_than_auto_is_refused_before_sending() {
        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        for choice in [
            serde_json::json!("none"),
            serde_json::json!("required"),
            serde_json::json!({"type": "function", "function": {"name": "lookup"}}),
        ] {
            let error = client
                .build_request(
                    &request(muse_options(serde_json::json!({ "tool_choice": choice }))),
                    false,
                )
                .expect_err("Meta accepts only `auto`");
            assert_eq!(error.code, "model.unsupported_config", "{choice}");
            assert_eq!(error.category, ErrorCategory::InvalidInput);
            assert_eq!(error.details.provider.as_deref(), Some("muse"));
            assert!(error.message.contains("accepts only `auto`"), "{}", error.message);
        }

        let auto = client
            .build_request(
                &request(muse_options(serde_json::json!({ "tool_choice": "auto" }))),
                false,
            )
            .unwrap();
        assert_eq!(auto.tool_choice, Some(serde_json::json!("auto")));

        let unset = client
            .build_request(
                &request(muse_options(serde_json::json!({ "tool_choice": null }))),
                false,
            )
            .unwrap();
        assert_eq!(unset.tool_choice, None);
    }

    #[test]
    fn built_in_tools_are_refused_on_chat_completions() {
        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        for (name, native) in [
            ("web_search", serde_json::json!({ "type": "web_search" })),
            ("code_interpreter", serde_json::json!({ "type": "code_interpreter" })),
            ("computer", serde_json::json!({ "type": "computer" })),
        ] {
            let mut request = request(GenerateContentConfig::default());
            request.tools.insert(
                name.to_string(),
                serde_json::json!({ "name": name, "x-adk-openai-tool": native }),
            );
            let error = client.build_request(&request, false).expect_err("Responses only");
            assert_eq!(error.code, "model.unsupported_config", "{name}");
            assert_eq!(error.category, ErrorCategory::InvalidInput);
            assert_eq!(error.details.provider.as_deref(), Some("muse"));
            assert!(error.message.contains(&format!("`{name}`")), "{}", error.message);
            assert!(error.message.contains("MuseApi::Responses"), "{}", error.message);
        }

        let mut functions = request(GenerateContentConfig::default());
        functions.tools.insert(
            "lookup".to_string(),
            serde_json::json!({ "name": "lookup", "parameters": { "type": "object" } }),
        );
        assert_eq!(client.build_request(&functions, false).unwrap().tools.unwrap().len(), 1);
    }

    #[test]
    fn a_fully_required_schema_is_strict_and_left_as_given() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "card": {
                    "type": "object",
                    "properties": {"x": {"type": "string"}},
                    "required": ["x"],
                },
            },
            "required": ["title", "card"],
        });
        assert_eq!(
            response_format(schema),
            serde_json::json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "muse_spark_1_3",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": {
                            "title": {"type": "string"},
                            "card": {
                                "type": "object",
                                "properties": {"x": {"type": "string"}},
                                "required": ["x"],
                                "additionalProperties": false,
                            },
                        },
                        "required": ["title", "card"],
                        "additionalProperties": false,
                    },
                },
            })
        );
    }

    #[test]
    fn an_optional_property_at_any_depth_turns_strict_off() {
        // Each schema is sent with its `required` lists as given and every object closed.
        let cases = [
            (
                serde_json::json!({
                    "type": "object",
                    "properties": {"title": {"type": "string"}, "note": {"type": "string"}},
                    "required": ["title"],
                }),
                serde_json::json!({
                    "type": "object",
                    "properties": {"title": {"type": "string"}, "note": {"type": "string"}},
                    "required": ["title"],
                    "additionalProperties": false,
                }),
            ),
            (
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card": {
                            "type": "object",
                            "properties": {"x": {"type": "string"}, "y": {"type": "string"}},
                            "required": ["x"],
                        },
                    },
                    "required": ["card"],
                }),
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card": {
                            "type": "object",
                            "properties": {"x": {"type": "string"}, "y": {"type": "string"}},
                            "required": ["x"],
                            "additionalProperties": false,
                        },
                    },
                    "required": ["card"],
                    "additionalProperties": false,
                }),
            ),
            (
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "cards": {
                            "type": "array",
                            "items": {"type": "object", "properties": {"x": {"type": "string"}}},
                        },
                    },
                    "required": ["cards"],
                }),
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "cards": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {"x": {"type": "string"}},
                                "additionalProperties": false,
                            },
                        },
                    },
                    "required": ["cards"],
                    "additionalProperties": false,
                }),
            ),
        ];
        for (schema, sent) in cases {
            assert_eq!(
                response_format(schema),
                serde_json::json!({
                    "type": "json_schema",
                    "json_schema": {"name": "muse_spark_1_3", "strict": false, "schema": sent},
                })
            );
        }
    }

    #[test]
    fn small_caps_are_raised_to_the_reasoning_floor() {
        use adk_core::Effort;

        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        let tiny = client
            .build_request(
                &request(GenerateContentConfig {
                    max_output_tokens: Some(256),
                    ..Default::default()
                }),
                false,
            )
            .unwrap();
        assert_eq!(tiny.max_tokens, Some(crate::muse::config::MUSE_MIN_MAX_TOKENS));

        let roomy = client
            .build_request(
                &request(GenerateContentConfig {
                    max_output_tokens: Some(4096),
                    ..Default::default()
                }),
                false,
            )
            .unwrap();
        assert_eq!(roomy.max_tokens, Some(4096));

        let effort = client
            .build_request(
                &request(GenerateContentConfig { effort: Some(Effort::Low), ..Default::default() }),
                false,
            )
            .unwrap();
        assert_eq!(effort.reasoning_effort.as_deref(), Some("low"));

        let no_effort = client.build_request(&request(Default::default()), false).unwrap();
        assert_eq!(no_effort.reasoning_effort, None);
        assert_eq!(no_effort.max_tokens, None);
    }

    /// Spec 3.8 §7.13 item 3: Chat Completions sends `safety_identifier` from the end user and
    /// the cache fields from `CachePolicy`, and `extensions["muse"]` wins over them.
    #[test]
    fn request_options_reach_the_chat_wire() {
        use adk_core::{CachePolicy, CacheTtl, EndUser};

        let client = MuseClient::new(MuseConfig::ember_1_1("test-key")).unwrap();
        let mut config = muse_options(serde_json::json!({"prompt_cache_key": "ideate"}));
        RequestOptions::default()
            .with_cache(CachePolicy::new().with_key("tenant-7").with_ttl(CacheTtl::Short))
            .with_end_user(EndUser::opaque("user-42"))
            .apply(&mut config);
        let wire =
            serde_json::to_value(client.build_request(&request(config), false).unwrap()).unwrap();
        assert_eq!(
            [
                &wire["model"],
                &wire["prompt_cache_key"],
                &wire["prompt_cache_retention"],
                &wire["safety_identifier"]
            ],
            ["muse-ember-1.1", "ideate", "in_memory", "user-42"]
        );

        let mut config = GenerateContentConfig::default();
        RequestOptions::default().with_end_user(EndUser::opaque("")).apply(&mut config);
        let error = client.build_request(&request(config), false).unwrap_err();
        assert_eq!(error.code, "model.muse.invalid_safety_identifier");

        let mut config = GenerateContentConfig::default();
        RequestOptions::default().with_tool_choice(ToolChoice::Required).apply(&mut config);
        let error = client.build_request(&request(config), false).unwrap_err();
        assert_eq!(error.code, "model.unsupported_config");
    }

    #[test]
    fn the_merged_value_sent_is_the_one_checked() {
        use adk_core::EndUser;

        let client = MuseClient::new(MuseConfig::ember_1_1("test-key")).unwrap();
        let wire = |config| {
            serde_json::to_value(client.build_request(&request(config), false).unwrap()).unwrap()
        };
        // An extension identifier past Meta's 64 characters is refused before sending.
        for identifier in
            [serde_json::json!("x".repeat(100)), serde_json::json!(""), serde_json::json!(42)]
        {
            let config = muse_options(serde_json::json!({ "safety_identifier": identifier }));
            let error = client.build_request(&request(config), false).unwrap_err();
            assert_eq!(error.code, "model.muse.invalid_safety_identifier");
        }
        // The extension's identifier replaces an end user Meta would refuse.
        let mut config = muse_options(serde_json::json!({"safety_identifier": "tenant-7"}));
        RequestOptions::default().with_end_user(EndUser::opaque("")).apply(&mut config);
        assert_eq!(wire(config)["safety_identifier"], "tenant-7");
        // The extension's `auto` replaces a neutral forced choice.
        let mut config = muse_options(serde_json::json!({"tool_choice": "auto"}));
        RequestOptions::default().with_tool_choice(ToolChoice::Required).apply(&mut config);
        assert_eq!(wire(config)["tool_choice"], "auto");
    }

    #[test]
    fn a_cost_cap_bounds_spark_by_the_output_cap_sent() {
        use adk_core::Llm;

        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        // Spark has no recorded output limit, so a request without a cap cannot be bounded.
        assert_eq!(client.max_cost_micro_usd(&request(GenerateContentConfig::default())), None);
        let capped = |tokens| {
            client.max_cost_micro_usd(&request(GenerateContentConfig {
                max_output_tokens: Some(tokens),
                ..Default::default()
            }))
        };
        assert!(capped(4096).is_some());
        // A cap under Meta's minimum is sent as the minimum, so the bound is the minimum's.
        assert_eq!(capped(10), capped(crate::muse::config::MUSE_MIN_MAX_TOKENS as i32));
    }

    #[test]
    fn response_schema_and_options_are_sent() {
        let client = MuseClient::new(MuseConfig::new("test-key", "muse-spark-1.3")).unwrap();
        let mut config = GenerateContentConfig {
            max_output_tokens: Some(256),
            response_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string"},
                    "card": {"type": "object", "properties": {"x": {"type": "string"}}},
                },
                "required": ["title"],
            })),
            ..Default::default()
        };
        config.extensions.insert(
            "muse".to_string(),
            serde_json::json!({
                "prompt_cache_key": "ideate",
                "prompt_cache_retention": "24h",
                "tool_choice": "auto",
                "parallel_tool_calls": false,
            }),
        );
        let built = client.build_request(&request(config), false).unwrap();
        let wire = serde_json::to_value(built).unwrap();
        assert_eq!(wire["response_format"]["type"], "json_schema");
        // `card` is optional, which Meta's strict mode rejects.
        assert_eq!(wire["response_format"]["json_schema"]["strict"], false);
        assert_eq!(wire["response_format"]["json_schema"]["schema"]["additionalProperties"], false);
        assert_eq!(
            wire["response_format"]["json_schema"]["schema"]["properties"]["card"]["additionalProperties"],
            false
        );
        assert_eq!(
            wire["response_format"]["json_schema"]["schema"]["required"],
            serde_json::json!(["title"])
        );
        assert_eq!(wire["prompt_cache_key"], "ideate");
        assert_eq!(wire["prompt_cache_retention"], "24h");
        assert_eq!(wire["tool_choice"], "auto");
        assert_eq!(wire["parallel_tool_calls"], false);
        assert_eq!(wire["max_completion_tokens"], 1024);
        assert!(wire.get("max_tokens").is_none());
    }

    #[test]
    fn chat_url_appends_completions_to_base() {
        let client = MuseClient::new(MuseConfig::spark_1_3("test-key")).unwrap();
        assert_eq!(client.api_url(), "https://api.meta.ai/v1/chat/completions");

        let custom = MuseClient::new(
            MuseConfig::spark_1_3("test-key").with_base_url("https://proxy.local/meta/"),
        )
        .unwrap();
        assert_eq!(custom.api_url(), "https://proxy.local/meta/chat/completions");
    }
}
