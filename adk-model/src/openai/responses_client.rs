//! OpenAI Responses API client implementation.

#[path = "responses_parse.rs"]
pub(super) mod parse;
#[path = "responses_wire.rs"]
pub(super) mod wire;
use super::config::{
    OpenAIReasoningEffort, OpenAIResponsesConfig, PromptCacheRetention, ReasoningSummary,
    ServiceTier,
};
use super::responses_convert;
use super::responses_stream::StreamState;
use super::{responses_errors, responses_lines};
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};
use adk_core::{AdkError, ErrorCategory, ErrorComponent, Llm, LlmRequest, LlmResponseStream};
use async_stream::try_stream;
use async_trait::async_trait;
use futures::StreamExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

tokio::task_local! {
    /// Set while a streamed generation request is sent; the transport raises it when the
    /// response body hits the idle timeout. The SDK reports a failed SSE stream only as text,
    /// so the flag is how the stream's error is classified as a timeout.
    static STREAM_IDLE_TIMEOUT: Arc<AtomicBool>;
}

/// Client for the OpenAI Responses API (`/responses` endpoint).
///
/// Wraps `async-openai`'s typed `Responses` client and implements `adk_core::Llm`.
/// Supports reasoning summaries, conversation state via `previous_response_id`,
/// and built-in tools (web search, file search, code interpreter).
///
/// # Example
///
/// ```rust,ignore
/// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
///
/// let config = OpenAIResponsesConfig::new("sk-...", "o3");
/// let client = OpenAIResponsesClient::new(config)?;
/// ```
pub struct OpenAIResponsesClient {
    client: async_openai::Client<async_openai::config::OpenAIConfig>,
    model: String,
    reasoning_effort: Option<OpenAIReasoningEffort>,
    reasoning_summary: Option<ReasoningSummary>,
    /// Service tier sent when a request's `openai` extension names none.
    service_tier: Option<ServiceTier>,
    /// Prompt cache retention sent when a request's `openai` extension names none.
    prompt_cache_retention: Option<PromptCacheRetention>,
    retry_config: RetryConfig,
    /// HTTP client for direct API calls (compaction, polling, etc.).
    http: reqwest::Client,
    /// Redirect-free HTTP client under the async-openai generation transport.
    transport: reqwest::Client,
    /// Headers added to generation and auxiliary requests.
    default_headers: http::HeaderMap,
    /// Generation request adapter, kept so rebuilding the transport preserves it.
    adapter: Option<super::RequestAdapter>,
    /// Response header observer, kept so rebuilding the transport preserves it.
    observer: Option<super::ResponseObserver>,
    /// API key for direct HTTP requests.
    api_key: String,
    /// Base URL for the API (defaults to `https://api.openai.com/v1`).
    base_url: String,
    /// Whether Open Responses mode is enabled for third-party compatibility.
    ///
    /// When `true`, relaxes strict OpenAI field validation and allows
    /// connecting to Open Responses-compatible endpoints without an OpenAI API key.
    open_responses_mode: bool,
    /// Connect and idle bounds of both HTTP clients.
    timeouts: crate::HttpTimeouts,
    /// Provider that serves the endpoint, when not OpenAI; see [`Self::with_provider_name`].
    provider_name: Option<String>,
    /// Streamed generations go over these WebSocket connections; see [`Self::with_websocket`].
    #[cfg(feature = "openai-ws")]
    websocket: Option<Arc<super::WsTransport>>,
    /// Whether a generation the WebSocket could not send goes over HTTP.
    #[cfg(feature = "openai-ws")]
    websocket_fallback: bool,
}

impl OpenAIResponsesClient {
    /// Create a new Responses API client from the given config.
    ///
    /// # Errors
    ///
    /// Returns `AdkError` with `InvalidInput` if `api_key` is empty and
    /// Open Responses mode is not enabled with a custom base URL.
    pub fn new(config: OpenAIResponsesConfig) -> Result<Self, AdkError> {
        let reasoning_effort = config.reasoning_effort.map(OpenAIReasoningEffort::from);
        Self::new_inner(config, reasoning_effort)
    }

    /// Create a Responses API client with the complete reasoning-effort vocabulary.
    ///
    /// This constructor supports the `none`, `minimal`, `xhigh`, and `max` values
    /// used across current OpenAI model generations while retaining the original
    /// configuration field for backward compatibility.
    pub fn new_with_reasoning_effort(
        config: OpenAIResponsesConfig,
        reasoning_effort: OpenAIReasoningEffort,
    ) -> Result<Self, AdkError> {
        Self::new_inner(config, Some(reasoning_effort))
    }

    fn new_inner(
        config: OpenAIResponsesConfig,
        reasoning_effort: Option<OpenAIReasoningEffort>,
    ) -> Result<Self, AdkError> {
        let open_responses_mode = config.open_responses_mode.unwrap_or(false);

        // In Open Responses mode with a custom base URL, allow empty API keys
        // since third-party providers (LM Studio, Ollama, vLLM) may not require
        // OpenAI-specific authentication.
        let has_custom_base_url = config.base_url.is_some();
        if config.api_key.is_empty() && !(open_responses_mode && has_custom_base_url) {
            return Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                "model.openai_responses.invalid_config",
                "OpenAI Responses API key must not be empty",
            )
            .with_provider("openai-responses"));
        }

        // Use a placeholder API key for Open Responses mode when no key is provided.
        // This satisfies the async-openai client requirement for a non-empty key
        // while the actual endpoint may not validate it.
        let effective_api_key = if config.api_key.is_empty() && open_responses_mode {
            "open-responses-no-key".to_string()
        } else {
            config.api_key.clone()
        };

        let mut openai_config =
            async_openai::config::OpenAIConfig::new().with_api_key(&effective_api_key);
        if let Some(org_id) = &config.organization_id {
            openai_config = openai_config.with_org_id(org_id);
        }
        if let Some(base_url) = &config.base_url {
            openai_config = openai_config.with_api_base(base_url);
        }
        let client = async_openai::Client::with_config(openai_config);
        let uses_max_reasoning = matches!(reasoning_effort, Some(OpenAIReasoningEffort::Max));
        let timeouts = crate::HttpTimeouts::default();
        let (transport, http) = responses_http_clients(&http::HeaderMap::new(), timeouts)?;
        // ADK owns retry policy. async-openai's default executor has another
        // retry layer, including when this model's retries are disabled.
        let client = with_transport(
            client,
            &transport,
            http::HeaderMap::new(),
            uses_max_reasoning,
            open_responses_mode,
            None,
            None,
        );

        let base_url =
            config.base_url.clone().unwrap_or_else(|| "https://api.openai.com/v1".to_string());

        Ok(Self {
            client,
            model: config.model,
            reasoning_effort,
            reasoning_summary: config.reasoning_summary,
            service_tier: config.service_tier,
            prompt_cache_retention: config.prompt_cache_retention,
            retry_config: RetryConfig::default(),
            http,
            transport,
            default_headers: http::HeaderMap::new(),
            adapter: None,
            observer: None,
            api_key: config.api_key,
            base_url,
            open_responses_mode,
            timeouts,
            provider_name: None,
            #[cfg(feature = "openai-ws")]
            websocket: None,
            #[cfg(feature = "openai-ws")]
            websocket_fallback: false,
        })
    }

    /// Names the provider that serves the endpoint, such as `muse` for the Meta Model API.
    ///
    /// The name replaces `openai-responses` on the telemetry span, in the spend bound
    /// ([`Llm::max_cost_micro_usd`]) and on every error the client returns, and replaces
    /// `openai` as the provider responses are priced and attributed under, so the pricing
    /// catalog bills the provider's own rates.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
    ///
    /// let config = OpenAIResponsesConfig::new("key", "muse-spark-1.3")
    ///     .with_base_url("https://api.meta.ai/v1")
    ///     .with_open_responses_mode(true);
    /// let client = OpenAIResponsesClient::new(config)?.with_provider_name("muse");
    /// assert_eq!(client.provider_name(), "muse");
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_provider_name(mut self, provider_name: impl Into<String>) -> Self {
        self.provider_name = Some(provider_name.into());
        self
    }

    /// Streams generations over `transport`'s pooled WebSocket connections
    /// (requires the `openai-ws` feature).
    ///
    /// Build the transport from the same [`OpenAIResponsesConfig`] as the client, so it uses
    /// the same credentials and endpoint. Non-streaming and `background` requests stay on
    /// HTTP. A WebSocket failure is returned as it is unless
    /// [`with_websocket_fallback`](Self::with_websocket_fallback) is on.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig, WsTransport};
    ///
    /// let config = OpenAIResponsesConfig::new("sk-...", "gpt-6.1-sol");
    /// let client = OpenAIResponsesClient::new(config.clone())?
    ///     .with_websocket(WsTransport::new(&config)?)
    ///     .with_websocket_fallback(true);
    /// ```
    #[cfg(feature = "openai-ws")]
    #[must_use]
    pub fn with_websocket(mut self, transport: super::WsTransport) -> Self {
        self.websocket = Some(Arc::new(transport));
        self
    }

    /// Sends a streamed generation over HTTP when the WebSocket failed before any of it was
    /// written — a refused or failed handshake, a connect timeout, or every connection busy
    /// past the acquire timeout (default off; requires the `openai-ws` feature).
    ///
    /// A failure after the request was written never falls back: the server may be
    /// generating it, and a second request would generate, run hosted tools and bill twice.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = client.with_websocket(WsTransport::new(&config)?).with_websocket_fallback(true);
    /// ```
    #[cfg(feature = "openai-ws")]
    #[must_use]
    pub fn with_websocket_fallback(mut self, fallback: bool) -> Self {
        self.websocket_fallback = fallback;
        self
    }

    /// The provider name spans, spend bounds and errors carry: the
    /// [`with_provider_name`](Self::with_provider_name) name, or `openai-responses`.
    pub fn provider_name(&self) -> &str {
        self.provider_name.as_deref().unwrap_or("openai-responses")
    }

    /// Adds default HTTP headers to generation and auxiliary requests.
    ///
    /// Headers with the same name replace earlier defaults; the per-request
    /// authorization header takes precedence. The generation transport keeps
    /// redirects disabled, the Open Responses and maximum-reasoning rewrites, and any
    /// [`Self::with_request_adapter`] adapter, whichever order the methods are called
    /// in. Unlike builder methods that only store a value, this method rebuilds both
    /// `reqwest` clients, so it returns `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
    /// use http::header::{HeaderMap, HeaderValue};
    ///
    /// let mut headers = HeaderMap::new();
    /// headers.insert("x-session-id", HeaderValue::from_static("conversation-1"));
    /// let client = OpenAIResponsesClient::new(OpenAIResponsesConfig::new("sk-key", "gpt-5"))?
    ///     .with_default_headers(headers)?;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an `Internal` error with code `model.openai.http_client_init` when
    /// either HTTP client cannot be built.
    pub fn with_default_headers(mut self, headers: http::HeaderMap) -> Result<Self, AdkError> {
        self.default_headers.extend(headers);
        self.rebuild_http()
    }

    /// Sets the connect and idle timeouts of the generation transport and of the auxiliary
    /// client, so a stalled stream fails instead of holding the run.
    ///
    /// See [`HttpTimeouts`](crate::HttpTimeouts) for the defaults. Like
    /// [`Self::with_default_headers`], this rebuilds both `reqwest` clients, so it returns
    /// `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig};
    /// use adk_model::HttpTimeouts;
    ///
    /// let client = OpenAIResponsesClient::new(OpenAIResponsesConfig::new("sk-key", "gpt-6.1-sol"))?
    ///     .with_timeouts(HttpTimeouts::new(Duration::from_secs(10), Duration::from_secs(120)))?;
    /// # let _ = client;
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an `Internal` error with code `model.openai.http_client_init` when
    /// either HTTP client cannot be built.
    pub fn with_timeouts(mut self, timeouts: crate::HttpTimeouts) -> Result<Self, AdkError> {
        self.timeouts = timeouts;
        self.rebuild_http()
    }

    fn rebuild_http(mut self) -> Result<Self, AdkError> {
        (self.transport, self.http) = responses_http_clients(&self.default_headers, self.timeouts)?;
        self.client = with_transport(
            self.client,
            &self.transport,
            self.default_headers.clone(),
            matches!(self.reasoning_effort, Some(OpenAIReasoningEffort::Max)),
            self.open_responses_mode,
            self.adapter.clone(),
            self.observer.clone(),
        );
        Ok(self)
    }

    /// Set the retry configuration, consuming self.
    #[must_use]
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// Customize generation request fields and headers before each HTTP attempt.
    ///
    /// The adapter runs under this client's [`RetryConfig`]; no HTTP retry layer is
    /// added. It applies to generation requests, not to compaction or polling.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig, RequestAdapter};
    /// use std::sync::Arc;
    ///
    /// let adapter: RequestAdapter = Arc::new(|body, headers| {
    ///     body["metadata"] = serde_json::json!({"application": "example"});
    ///     headers.insert("x-request-source", "example".parse().expect("valid header"));
    ///     Ok(())
    /// });
    /// let client = OpenAIResponsesClient::new(OpenAIResponsesConfig::new("sk-key", "gpt-5"))?
    ///     .with_request_adapter(adapter);
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_request_adapter(mut self, adapter: super::RequestAdapter) -> Self {
        self.adapter = Some(adapter);
        self.client = with_transport(
            self.client,
            &self.transport,
            self.default_headers.clone(),
            matches!(self.reasoning_effort, Some(OpenAIReasoningEffort::Max)),
            self.open_responses_mode,
            self.adapter.clone(),
            self.observer.clone(),
        );
        self
    }

    /// Observe raw response headers for each Responses generation HTTP attempt.
    ///
    /// The observer runs before status handling or body consumption, including
    /// for unsuccessful responses. It runs once per HTTP attempt, so a request
    /// retried under [`RetryConfig`] calls it once per attempt. It applies to
    /// `POST /responses` only, not to background polling, cancellation, or
    /// compaction requests.
    ///
    /// The callback runs on the request path: it must not panic, block, or
    /// perform I/O. Headers may include cookies and other credentials, so do not
    /// log or retain the whole map.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::openai::{OpenAIResponsesClient, OpenAIResponsesConfig, ResponseObserver};
    /// use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    ///
    /// let observed = Arc::new(AtomicUsize::new(0));
    /// let count = Arc::clone(&observed);
    /// let observer: ResponseObserver = Arc::new(move |headers| {
    ///     if headers.contains_key("x-request-id") {
    ///         count.fetch_add(1, Ordering::Relaxed);
    ///     }
    /// });
    /// let client = OpenAIResponsesClient::new(OpenAIResponsesConfig::new("sk-key", "gpt-5"))?
    ///     .with_response_observer(observer);
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    #[must_use]
    pub fn with_response_observer(mut self, observer: super::ResponseObserver) -> Self {
        self.observer = Some(observer);
        self.client = with_transport(
            self.client,
            &self.transport,
            self.default_headers.clone(),
            matches!(self.reasoning_effort, Some(OpenAIReasoningEffort::Max)),
            self.open_responses_mode,
            self.adapter.clone(),
            self.observer.clone(),
        );
        self
    }

    /// Set the retry configuration by mutable reference.
    pub fn set_retry_config(&mut self, retry_config: RetryConfig) {
        self.retry_config = retry_config;
    }

    /// Get a reference to the current retry configuration.
    pub fn retry_config(&self) -> &RetryConfig {
        &self.retry_config
    }

    /// Get a reference to the underlying async-openai client.
    pub(crate) fn openai_client(
        &self,
    ) -> &async_openai::Client<async_openai::config::OpenAIConfig> {
        &self.client
    }

    /// Get the HTTP client for direct API calls.
    pub(crate) fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    /// Get the API key.
    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    /// Get the base URL.
    pub(crate) fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The settings every request this client builds starts from, under the capability rows of
    /// the provider that bills it.
    pub(super) fn request_defaults(&self) -> responses_convert::RequestDefaults<'_> {
        responses_convert::RequestDefaults {
            provider: self.provider_name.as_deref().unwrap_or("openai"),
            reasoning_effort: self.reasoning_effort,
            reasoning_summary: self.reasoning_summary,
            service_tier: self.service_tier,
            prompt_cache_retention: self.prompt_cache_retention,
        }
    }

    /// Whether Open Responses mode is enabled.
    ///
    /// When `true`, the client relaxes strict OpenAI field validation for
    /// compatibility with third-party Open Responses-compatible endpoints.
    pub fn is_open_responses_mode(&self) -> bool {
        self.open_responses_mode
    }
}

/// The redirect-free generation transport and the auxiliary client, both with `headers` and
/// `timeouts`.
fn responses_http_clients(
    headers: &http::HeaderMap,
    timeouts: crate::HttpTimeouts,
) -> Result<(reqwest::Client, reqwest::Client), AdkError> {
    let transport = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeouts.connect)
        .read_timeout(timeouts.idle)
        .build()
        .map_err(http_client_init_error)?;
    let http = timeouts
        .apply(reqwest::Client::builder())
        .default_headers(headers.clone())
        .build()
        .map_err(http_client_init_error)?;
    Ok((transport, http))
}

fn http_client_init_error(err: impl std::error::Error + Send + Sync + 'static) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.openai.http_client_init",
        format!("failed to initialize the Responses HTTP client: {err}"),
    )
    .with_provider("openai-responses")
    .with_source(err)
}

fn with_transport(
    client: async_openai::Client<async_openai::config::OpenAIConfig>,
    http: &reqwest::Client,
    headers: http::HeaderMap,
    uses_max_reasoning: bool,
    open_responses_mode: bool,
    adapter: Option<super::RequestAdapter>,
    observer: Option<super::ResponseObserver>,
) -> async_openai::Client<async_openai::config::OpenAIConfig> {
    use async_openai::error::OpenAIError;
    use async_openai::middleware::{HttpRequestFactory, ReqwestService};
    use tower::ServiceExt;

    let transport = ReqwestService::new(http.clone());
    let service = tower::service_fn(move |factory: HttpRequestFactory| {
        let transport = transport.clone();
        let headers = headers.clone();
        let adapter = adapter.clone();
        let observer = observer.clone();
        // Read while the caller's request future polls this one, before the body is handed
        // to the SDK's stream task.
        let idle_timeout = STREAM_IDLE_TIMEOUT.try_with(Arc::clone).ok();
        async move {
            let streaming = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let requested_streaming = streaming.clone();
            let original = factory.clone();
            let rewritten = HttpRequestFactory::new(move || {
                let original = original.clone();
                let headers = headers.clone();
                let adapter = adapter.clone();
                let streaming = requested_streaming.clone();
                async move {
                    let mut request = original.build().await?;
                    // Defaults participate in the adapter's final header set, not a later merge.
                    for (name, value) in &headers {
                        request.headers_mut().entry(name).or_insert_with(|| value.clone());
                    }
                    if request.url().path().ends_with("/responses") {
                        let body =
                            request.body().and_then(|body| body.as_bytes()).ok_or_else(|| {
                                OpenAIError::InvalidArgument(
                                    "Responses request body was not replayable".to_string(),
                                )
                            })?;
                        let body_text = String::from_utf8_lossy(body).into_owned();
                        let mut value: serde_json::Value = serde_json::from_slice(body)
                            .map_err(|error| OpenAIError::JSONDeserialize(error, body_text))?;
                        // Placeholders become the JSON they carry before an adapter sees the body.
                        let spliced = wire::splice_raw(&mut value);
                        let customized = spliced || adapter.is_some();
                        customize_body(&mut value, adapter.as_ref(), request.headers_mut())?;
                        streaming.store(
                            value.get("stream").and_then(serde_json::Value::as_bool) == Some(true),
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        if customized {
                            let encoded = serde_json::to_vec(&value).map_err(|error| {
                                OpenAIError::InvalidArgument(format!(
                                    "failed to serialize Responses request: {error}"
                                ))
                            })?;
                            *request.body_mut() = Some(encoded.into());
                            request.headers_mut().remove(reqwest::header::CONTENT_LENGTH);
                        }
                    }
                    Ok(request)
                }
            });
            let response = transport.oneshot(rewritten).await?;
            if response.url().path().ends_with("/responses")
                && let Some(observer) = observer
            {
                observer(response.headers());
            }
            normalize_responses_response(
                response,
                uses_max_reasoning,
                open_responses_mode,
                streaming.load(std::sync::atomic::Ordering::Relaxed),
                idle_timeout,
            )
            .await
        }
    });

    client.with_http_service(service)
}

async fn normalize_responses_response(
    response: reqwest::Response,
    uses_max_reasoning: bool,
    open_responses_mode: bool,
    requested_streaming: bool,
    idle_timeout: Option<Arc<AtomicBool>>,
) -> Result<reqwest::Response, async_openai::error::OpenAIError> {
    use futures::TryStreamExt;

    if !response.status().is_success() {
        return responses_errors::normalize_response(response, open_responses_mode).await;
    }
    // OpenAI's own stream framing needs no rewrite; the SDK's SSE parser handles it.
    let rewrite = uses_max_reasoning || open_responses_mode;

    // The adapted request selects SSE framing. Compatible endpoints can omit or
    // mislabel Content-Type even when returning an incremental event stream.
    let content_type =
        response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
    let is_event_stream = requested_streaming
        || content_type.is_some_and(|value| value.starts_with("text/event-stream"));
    // An event stream is wrapped to report an idle timeout, even when it needs no rewrite.
    let watch_idle = is_event_stream && idle_timeout.is_some();
    if !(rewrite || watch_idle) {
        return Ok(response);
    }
    let status = response.status();
    let version = response.version();
    let url = response.url().clone();
    let mut headers = response.headers().clone();
    headers.remove(reqwest::header::CONTENT_LENGTH);

    let body = if is_event_stream {
        let mut upstream = response.bytes_stream().inspect_err(move |error| {
            if error.is_timeout()
                && let Some(idle_timeout) = &idle_timeout
            {
                idle_timeout.store(true, Ordering::Relaxed);
            }
        });
        if !rewrite {
            return rebuild(status, version, url, headers, reqwest::Body::wrap_stream(upstream));
        }
        let normalized = async_stream::stream! {
            let mut lines = responses_lines::Lines::default();
            let mut stream_state = OpenResponsesStreamState::default();
            while let Some(chunk) = upstream.next().await {
                match chunk {
                    Ok(chunk) => {
                        for line in lines.push(&chunk) {
                            let normalized = stream_state.normalize_line(
                                &line,
                                uses_max_reasoning,
                                open_responses_mode,
                            );
                            let failed = normalized.is_err();
                            yield normalized;
                            if failed {
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        yield Err(std::io::Error::other(error));
                        return;
                    }
                }
            }
            if let Some(pending) = lines.finish() {
                yield stream_state.normalize_line(
                    &pending,
                    uses_max_reasoning,
                    open_responses_mode,
                );
            }
        };
        reqwest::Body::wrap_stream(normalized)
    } else {
        let bytes = response.bytes().await.map_err(async_openai::error::OpenAIError::Reqwest)?;
        reqwest::Body::from(normalize_responses_bytes(
            &bytes,
            uses_max_reasoning,
            open_responses_mode,
            None,
        ))
    };

    rebuild(status, version, url, headers, body)
}

/// A response with `body` in place of the one it was read from.
fn rebuild(
    status: reqwest::StatusCode,
    version: http::Version,
    url: reqwest::Url,
    headers: http::HeaderMap,
    body: reqwest::Body,
) -> Result<reqwest::Response, async_openai::error::OpenAIError> {
    use reqwest::ResponseBuilderExt;

    let mut rebuilt =
        http::Response::builder().status(status).version(version).url(url).body(body).map_err(
            |error| {
                async_openai::error::OpenAIError::InvalidArgument(format!(
                    "failed to rebuild the Responses response: {error}"
                ))
            },
        )?;
    *rebuilt.headers_mut() = headers;
    Ok(reqwest::Response::from(rebuilt))
}

fn normalize_responses_bytes(
    bytes: &[u8],
    uses_max_reasoning: bool,
    open_responses_mode: bool,
    stream_state: Option<&mut OpenResponsesStreamState>,
) -> Vec<u8> {
    let normalized = if uses_max_reasoning {
        String::from_utf8_lossy(bytes)
            .replace("\"effort\":\"max\"", "\"effort\":\"xhigh\"")
            .replace("\"effort\": \"max\"", "\"effort\": \"xhigh\"")
            .into_bytes()
    } else {
        bytes.to_vec()
    };
    if !open_responses_mode {
        return normalized;
    }
    // Empty SSE data fields are heartbeats, not JSON model events.
    if normalized.strip_prefix(b"data:").is_some_and(|payload| payload.trim_ascii().is_empty()) {
        return Vec::new();
    }

    let payload_start = normalized
        .strip_prefix(b"data:")
        .map_or(0, |payload| normalized.len() - payload.trim_ascii_start().len());
    let payload_end = normalized.trim_ascii_end().len();
    let Some(payload) = normalized.get(payload_start..payload_end) else {
        return normalized;
    };
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return normalized;
    };
    let message_status = value
        .pointer("/response/status")
        .or_else(|| value.get("status"))
        .and_then(serde_json::Value::as_str)
        .filter(|status| matches!(*status, "in_progress" | "completed" | "incomplete"))
        .unwrap_or("in_progress")
        .to_string();
    if let Some(stream_state) = stream_state {
        stream_state.normalize_event(&mut value);
    }
    default_open_responses_reasoning_summaries(&mut value);
    add_open_responses_defaults(&mut value, &message_status);

    let Ok(encoded) = serde_json::to_vec(&value) else {
        return normalized;
    };
    let mut rebuilt = Vec::with_capacity(normalized.len().max(encoded.len()));
    rebuilt.extend_from_slice(&normalized[..payload_start]);
    rebuilt.extend_from_slice(&encoded);
    rebuilt.extend_from_slice(&normalized[payload_end..]);
    rebuilt
}

#[derive(Default)]
struct OpenResponsesStreamState {
    function_calls: std::collections::BTreeMap<u64, StreamedFunctionCall>,
    identity_conflict: bool,
}

#[derive(Default)]
struct StreamedFunctionCall {
    item_id: Option<String>,
    call_id: Option<String>,
    arguments: Option<String>,
}

impl OpenResponsesStreamState {
    fn normalize_line(
        &mut self,
        bytes: &[u8],
        uses_max_reasoning: bool,
        open_responses_mode: bool,
    ) -> std::io::Result<Vec<u8>> {
        let normalized =
            normalize_responses_bytes(bytes, uses_max_reasoning, open_responses_mode, Some(self));
        if self.identity_conflict {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "conflicting tool-call identities in Open Responses stream",
            ));
        }
        Ok(normalized)
    }

    fn bind_call(
        &mut self,
        output_index: u64,
        item_id: Option<&str>,
        call_id: Option<&str>,
    ) -> Option<&mut StreamedFunctionCall> {
        let call = self.function_calls.entry(output_index).or_default();
        if item_id.zip(call.item_id.as_deref()).is_some_and(|(next, previous)| next != previous)
            || call_id.zip(call.call_id.as_deref()).is_some_and(|(next, previous)| next != previous)
        {
            // A reused index cannot transfer accumulated arguments to another call.
            self.identity_conflict = true;
            return None;
        }
        if call.item_id.is_none() {
            call.item_id = item_id.map(str::to_owned);
        }
        if call.call_id.is_none() {
            call.call_id = call_id.map(str::to_owned);
        }
        Some(call)
    }

    fn normalize_event(&mut self, event: &mut serde_json::Value) {
        if self.identity_conflict {
            return;
        }
        let event_type = event.get("type").and_then(serde_json::Value::as_str);
        match event_type {
            Some("response.output_item.added" | "response.output_item.done") => {
                let is_done = event_type == Some("response.output_item.done");
                if let Some(output_index) =
                    event.get("output_index").and_then(serde_json::Value::as_u64)
                    && let Some(item) = event.get_mut("item")
                    && item.get("type").and_then(serde_json::Value::as_str) == Some("function_call")
                {
                    let Some(call) = self.bind_call(
                        output_index,
                        item.get("id").and_then(serde_json::Value::as_str),
                        item.get("call_id").and_then(serde_json::Value::as_str),
                    ) else {
                        return;
                    };
                    if is_done
                        && let Some(arguments) =
                            item.get("arguments").and_then(serde_json::Value::as_str)
                        && (!arguments.trim().is_empty() || call.arguments.is_none())
                    {
                        call.arguments = Some(arguments.to_string());
                    } else if is_done
                        && let Some(arguments) = &call.arguments
                        && missing_or_blank_arguments(item.get("arguments"))
                    {
                        item["arguments"] = arguments.clone().into();
                    }
                }
            }
            Some("response.function_call_arguments.delta") => {
                if let (Some(output_index), Some(delta)) = (
                    event.get("output_index").and_then(serde_json::Value::as_u64),
                    event.get("delta").and_then(serde_json::Value::as_str),
                ) {
                    let Some(call) = self.bind_call(
                        output_index,
                        event.get("item_id").and_then(serde_json::Value::as_str),
                        event.get("call_id").and_then(serde_json::Value::as_str),
                    ) else {
                        return;
                    };
                    call.arguments.get_or_insert_default().push_str(delta);
                }
            }
            Some("response.function_call_arguments.done") => {
                if let Some(output_index) =
                    event.get("output_index").and_then(serde_json::Value::as_u64)
                {
                    let Some(call) = self.bind_call(
                        output_index,
                        event.get("item_id").and_then(serde_json::Value::as_str),
                        event.get("call_id").and_then(serde_json::Value::as_str),
                    ) else {
                        return;
                    };
                    if let Some(arguments) =
                        event.get("arguments").and_then(serde_json::Value::as_str)
                        && (!arguments.trim().is_empty() || call.arguments.is_none())
                    {
                        call.arguments = Some(arguments.to_string());
                    } else if let Some(arguments) = &call.arguments
                        && missing_or_blank_arguments(event.get("arguments"))
                    {
                        event["arguments"] = serde_json::Value::String(arguments.clone());
                    }
                }
            }
            Some("response.completed") => {
                if let Some(output) =
                    event.pointer_mut("/response/output").and_then(serde_json::Value::as_array_mut)
                {
                    for (output_index, item) in output.iter_mut().enumerate() {
                        let is_function_call = item.get("type").and_then(serde_json::Value::as_str)
                            == Some("function_call");
                        if !is_function_call || !missing_or_blank_arguments(item.get("arguments")) {
                            continue;
                        }
                        let item_id = item.get("id").and_then(serde_json::Value::as_str);
                        let call_id = item.get("call_id").and_then(serde_json::Value::as_str);
                        let call = self
                            .function_calls
                            .values()
                            .find(|call| {
                                ((item_id.is_some() && item_id == call.item_id.as_deref())
                                    || (call_id.is_some() && call_id == call.call_id.as_deref()))
                                    && item_id
                                        .zip(call.item_id.as_deref())
                                        .is_none_or(|(left, right)| left == right)
                                    && call_id
                                        .zip(call.call_id.as_deref())
                                        .is_none_or(|(left, right)| left == right)
                            })
                            .or_else(|| {
                                self.function_calls.get(&(output_index as u64)).filter(|call| {
                                    // An index must not override a contradictory item identity.
                                    item_id
                                        .zip(call.item_id.as_deref())
                                        .is_none_or(|(left, right)| left == right)
                                        && call_id
                                            .zip(call.call_id.as_deref())
                                            .is_none_or(|(left, right)| left == right)
                                })
                            });
                        if let Some(arguments) = call.and_then(|call| call.arguments.as_ref()) {
                            item["arguments"] = arguments.clone().into();
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn missing_or_blank_arguments(value: Option<&serde_json::Value>) -> bool {
    value.is_none_or(|value| value.as_str().is_some_and(|arguments| arguments.trim().is_empty()))
}

// Only output items carry SDK reasoning summaries. Nested data in opaque items replays verbatim.
fn default_open_responses_reasoning_summaries(value: &mut serde_json::Value) {
    use serde_json::Value;

    fn default_summary(item: &mut Value) {
        if let Value::Object(fields) = item
            && fields.get("type").and_then(Value::as_str) == Some("reasoning")
        {
            fields.entry("summary").or_insert_with(|| Value::Array(Vec::new()));
        }
    }

    for path in ["/output", "/response/output"] {
        if let Some(Value::Array(items)) = value.pointer_mut(path) {
            items.iter_mut().for_each(default_summary);
        }
    }
    if matches!(
        value.get("type").and_then(Value::as_str),
        Some("response.output_item.added" | "response.output_item.done")
    ) && let Some(item) = value.get_mut("item")
    {
        default_summary(item);
    }
}

fn add_open_responses_defaults(value: &mut serde_json::Value, message_status: &str) {
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                add_open_responses_defaults(item, message_status);
            }
        }
        serde_json::Value::Object(fields) => {
            match fields.get("type").and_then(serde_json::Value::as_str) {
                Some("message") => {
                    fields.entry("id").or_insert_with(|| {
                        serde_json::Value::String("msg_open_responses".to_string())
                    });
                    fields
                        .entry("status")
                        .or_insert_with(|| serde_json::Value::String(message_status.to_string()));
                }
                Some("output_text") => {
                    fields
                        .entry("annotations")
                        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                }
                _ => {}
            }
            for field in fields.values_mut() {
                add_open_responses_defaults(field, message_status);
            }
        }
        _ => {}
    }
}

/// Edits a generation body as every transport sends it: the request adapter. The body already
/// names the reasoning effort sent, `max` included ([`responses_convert::request_body`]).
/// HTTP runs it on each attempt, the WebSocket once.
fn customize_body(
    value: &mut serde_json::Value,
    adapter: Option<&super::RequestAdapter>,
    headers: &mut reqwest::header::HeaderMap,
) -> Result<(), async_openai::error::OpenAIError> {
    if let Some(adapter) = adapter {
        adapter(value, headers).map_err(|_| {
            async_openai::error::OpenAIError::InvalidArgument(
                "Responses request customization failed".into(),
            )
        })?;
    }
    Ok(())
}

/// Map an `async_openai::error::OpenAIError` to an `AdkError`.
pub(super) fn map_openai_error(e: async_openai::error::OpenAIError) -> AdkError {
    map_error(e, parse::Layer::ResponseBody)
}

fn map_error(e: async_openai::error::OpenAIError, layer: parse::Layer) -> AdkError {
    if let async_openai::error::OpenAIError::JSONDeserialize(error, body) = e {
        return parse::error(&error, &body, layer);
    }
    if let Some(error) = responses_errors::mapped_http_error(&e) {
        return error;
    }
    // An unknown stream event quotes its data, which can carry generated text.
    let error_string = e.to_string();
    let error_string = adk_core::upstream_excerpt(&error_string);

    if let async_openai::error::OpenAIError::ApiError(ref api_err) = e {
        return responses_errors::map_api_error(api_err);
    }

    // Network errors, and responses that stall past an `HttpTimeouts` bound; both retryable.
    if let async_openai::error::OpenAIError::Reqwest(ref error) = e {
        let category =
            if error.is_timeout() { ErrorCategory::Timeout } else { ErrorCategory::Unavailable };
        return AdkError::new(
            ErrorComponent::Model,
            category,
            "model.openai_responses.request",
            format!("OpenAI Responses API network error: {error_string}"),
        )
        .with_provider("openai-responses");
    }

    // Stream errors → Unavailable
    if let async_openai::error::OpenAIError::StreamError(_) = e {
        return AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::Unavailable,
            "model.openai_responses.stream",
            format!("OpenAI Responses API stream error: {error_string}"),
        )
        .with_provider("openai-responses");
    }

    // Fallback
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.openai_responses.unknown",
        format!("OpenAI Responses API error: {error_string}"),
    )
    .with_provider("openai-responses")
}

#[async_trait]
impl Llm for OpenAIResponsesClient {
    // The request's `max_output_tokens`, reasoning included, or the model's output limit.
    fn max_cost_micro_usd(&self, request: &adk_core::LlmRequest) -> Option<u64> {
        crate::pricing::PricingCatalog::standard().max_cost_micro_usd(
            Some(self.provider_name()),
            self.name(),
            request,
            crate::pricing::request_output_cap(request),
        )
    }

    fn context_window(&self) -> Option<u64> {
        crate::pricing::PricingCatalog::standard()
            .context_window(Some(self.provider_name()), self.name())
    }

    // An Open Responses server at a loopback address keeps the request on this machine.
    fn data_locality(&self) -> adk_core::DataLocality {
        adk_core::DataLocality::of_url(&self.base_url)
    }

    // Named as its responses are billed: `openai` unless the client is configured otherwise.
    fn data_destinations(&self) -> Vec<adk_core::DataDestination> {
        vec![adk_core::DataDestination::of_url(
            self.provider_name.as_deref().unwrap_or("openai"),
            &self.base_url,
        )]
    }

    fn name(&self) -> &str {
        &self.model
    }

    // OpenAI runs `web_search` with `filters.allowed_domains`; DeepSeek's Responses endpoint
    // runs it for `deepseek-v4-pro` only, with no documented options
    // (https://api-docs.deepseek.com/guides/responses_api); no other endpoint is assumed to
    // (spec 3.1 §7.20).
    fn native_web_search(&self) -> Option<adk_core::NativeWebSearch> {
        match crate::provider::url_host(&self.base_url).as_deref() {
            Some("api.openai.com") => Some(adk_core::NativeWebSearch::new(
                "openai",
                adk_core::NativeWebSearchTool::OpenAiWebSearch,
                true,
            )),
            Some("api.deepseek.com") if self.model.starts_with("deepseek-v4-pro") => {
                Some(adk_core::NativeWebSearch::new(
                    "deepseek",
                    adk_core::NativeWebSearchTool::DeepSeekWebSearch,
                    false,
                ))
            }
            _ => None,
        }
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
        request: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream, AdkError> {
        // The API bills audio by duration inside `input_tokens`; the rate card states how many
        // of them the request's audio is, so the receipt can count them as audio.
        let audio_millis = responses_convert::request_audio_millis(&request);
        let audio_tokens = (audio_millis > 0)
            .then(|| {
                crate::pricing::PricingCatalog::standard()
                    .rate_card(
                        Some(self.provider_name.as_deref().unwrap_or("openai")),
                        &self.model,
                    )?
                    .audio_input_tokens(audio_millis)
            })
            .flatten()
            .and_then(|tokens| i32::try_from(tokens).ok());
        let provider = self.provider_name.clone();
        // Items the client runs become calls to the declared tools that run them (OA-D15).
        let client_tools = super::client_calls::ClientTools::of(&request);
        if provider.is_none() && audio_tokens.is_none() && client_tools.is_empty() {
            return self.generate(request, stream).await;
        }
        let responses = self.generate(request, stream).await.map_err(|error| match &provider {
            Some(provider) => error.with_provider(provider.clone()),
            None => error,
        })?;
        Ok(Box::pin(responses.map(move |item| match item {
            Ok(mut response) => {
                client_tools.expose(&mut response);
                // Opaque items replay only to the provider that decoded them.
                if let Some(provider) = &provider {
                    responses_convert::own_opaque_items(&mut response, provider);
                }
                if let (Some(tokens), Some(usage)) =
                    (audio_tokens, response.usage_metadata.as_mut())
                    && usage.audio_input_token_count.is_none()
                {
                    usage.audio_input_token_count = Some(tokens.min(usage.prompt_token_count));
                }
                Ok(response)
            }
            Err(error) => Err(match &provider {
                Some(provider) => error.with_provider(provider.clone()),
                None => error,
            }),
        })))
    }
}

impl OpenAIResponsesClient {
    async fn generate(
        &self,
        mut request: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream, AdkError> {
        // Native items reach this provider only from the turns its own origin marks.
        adk_core::history::retain_replayable(
            &mut request.contents,
            &adk_core::history::ProviderOrigin::new(
                self.provider_name.as_deref().unwrap_or("openai"),
                &self.model,
            ),
        );
        let usage_span =
            crate::telemetry::inference_span(self.provider_name(), &self.model, stream, &request);
        // Responses are priced under the provider that bills them.
        let billed_by = self.provider_name.as_deref().unwrap_or("openai");

        let mut body =
            responses_convert::request_body(&self.model, &request, &self.request_defaults())?;
        let background = body.get("background") == Some(&serde_json::Value::Bool(true));

        let native_tools = responses_convert::request_uses_native_tools(&request);

        #[cfg(feature = "openai-ws")]
        if stream
            && !background
            && let Some(websocket) = &self.websocket
        {
            // The WebSocket frame carries the body HTTP would send; its headers were fixed at
            // the handshake, so header edits by the adapter do not apply.
            let mut frame = body.clone();
            customize_body(&mut frame, self.adapter.as_ref(), &mut self.default_headers.clone())
                .map_err(map_openai_error)?;
            match websocket.send_body(frame).await {
                Ok(response_stream) => {
                    return Ok(crate::usage_tracking::with_priced_usage_tracking(
                        response_stream,
                        usage_span,
                        billed_by,
                        &self.model,
                    ));
                }
                // Nothing reached the server, so the one request goes over HTTP instead.
                Err(error)
                    if self.websocket_fallback
                        && error.code != super::ws_transport::SEND_OUTCOME_UNKNOWN =>
                {
                    tracing::debug!(
                        error.code = error.code,
                        "websocket could not send the request; sending it over http"
                    );
                }
                Err(error) => return Err(error),
            }
        }

        if stream {
            // Explicitly set stream=true — async-openai's create_stream() does NOT
            // set this field automatically, causing the server to return JSON instead
            // of text/event-stream, which triggers an InvalidContentType error.
            body["stream"] = serde_json::Value::Bool(true);

            let idle_timeout = Arc::new(AtomicBool::new(false));
            let event_stream = STREAM_IDLE_TIMEOUT
                .scope(
                    idle_timeout.clone(),
                    execute_with_retry(&self.retry_config, is_retryable_model_error, || {
                        let client = self.client.clone();
                        let request = body.clone();
                        async move {
                            client
                                .responses()
                                .create_stream_byot::<_, serde_json::Value>(request)
                                .await
                                .map_err(|error| map_error(error, parse::Layer::StreamSetup))
                        }
                    }),
                )
                .await?;

            let mut state = StreamState::new(native_tools);
            let response_stream = try_stream! {
                futures::pin_mut!(event_stream);
                while let Some(event_result) = event_stream.next().await {
                    let value = event_result.map_err(|error| {
                        if idle_timeout.load(Ordering::Relaxed) {
                            AdkError::new(
                                ErrorComponent::Model,
                                ErrorCategory::Timeout,
                                "model.openai_responses.stream",
                                "OpenAI Responses stream sent no data within the idle timeout",
                            )
                            .with_provider("openai-responses")
                        } else {
                            map_error(error, parse::Layer::StreamEvent)
                        }
                    })?;
                    match wire::event(value)? {
                        wire::Event::Terminal(response) => {
                            yield state.finish(&response)?;
                            return;
                        }
                        wire::Event::Content(event) => {
                            if let Some(response) = state.partial(*event) {
                                yield response;
                            }
                        }
                        wire::Event::OpaqueItemDone { output_index, item } => {
                            state.opaque_done(output_index, *item);
                        }
                        wire::Event::Activity => {}
                    }
                }
                // Physical EOF is recoverable; a malformed terminal remains a wire error.
                Err(AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Unavailable,
                    "model.openai_responses.unfinished_stream",
                    "OpenAI Responses stream ended before completion",
                ).with_provider("openai-responses"))?;
            };

            Ok(crate::usage_tracking::with_priced_usage_tracking(
                Box::pin(response_stream),
                usage_span,
                billed_by,
                &self.model,
            ))
        } else {
            // Non-streaming path
            let client = self.client.clone();
            let retry_config = self.retry_config.clone();
            body["stream"] = serde_json::Value::Bool(false);

            let response_stream = try_stream! {
                let response = execute_with_retry(
                    &retry_config,
                    is_retryable_model_error,
                    || {
                        let client = client.clone();
                        let req = body.clone();
                        async move {
                            client
                                .responses()
                                .create_byot::<_, serde_json::Value>(req)
                                .await
                                .map_err(map_openai_error)
                        }
                    },
                )
                .await?;

                // Only a background submission may come back before the generation finishes.
                let projected = if background {
                    wire::background_response(response.clone(), &response, parse::Layer::ResponseBody)?
                } else {
                    wire::response(response.clone(), &response, parse::Layer::ResponseBody)?
                };
                if wire::is_pending(&projected.status) {
                    yield responses_convert::from_pending_projection(&projected);
                } else {
                    yield responses_convert::from_projection(&projected);
                }
            };

            Ok(crate::usage_tracking::with_priced_usage_tracking(
                Box::pin(response_stream),
                usage_span,
                billed_by,
                &self.model,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai::config::OpenAIResponsesConfig;
    use adk_core::Part;
    use async_openai::error::{ApiError, ApiErrorResponse, OpenAIError};
    use async_openai::types::responses::Response;
    use serde_json::json;

    fn terminal(output: serde_json::Value) -> Response {
        serde_json::from_value(json!({
            "id": "resp_test", "object": "response", "created_at": 0,
            "model": "test-model", "status": "completed", "output": output,
            "usage": {
                "input_tokens": 10, "input_tokens_details": {"cached_tokens": 0},
                "output_tokens": 5, "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 15
            }
        }))
        .expect("terminal response should deserialize")
    }

    const FIRST_ARGUMENTS: &str = r#"{"path":"first.txt"}"#;
    fn stream_with_first_call() -> OpenResponsesStreamState {
        let mut state = OpenResponsesStreamState::default();
        state.normalize_event(&mut json!({"type":"response.output_item.added", "output_index":0,
            "item":{"type":"function_call", "id":"item_A", "call_id":"call_A", "name":"read_file"}}));
        state.normalize_event(
            &mut json!({"type":"response.function_call_arguments.delta", "output_index":0,
            "item_id":"item_A", "delta":FIRST_ARGUMENTS}),
        );
        state
    }
    #[test]
    fn commentary_is_delivered_and_replaced_by_final_content() {
        let mut state = StreamState::new(false);
        let added = serde_json::from_value(serde_json::json!({
            "type":"response.output_item.added", "sequence_number":0, "output_index":0,
            "item":{"type":"message", "id":"msg", "role":"assistant", "status":"in_progress",
                    "phase":"commentary", "content":[]}
        }))
        .unwrap();
        assert!(state.partial(added).is_none());
        let delta = serde_json::from_value(serde_json::json!({
            "type":"response.output_text.delta", "sequence_number":1, "item_id":"msg",
            "output_index":0, "content_index":0, "delta":"Checking", "logprobs":[]
        }))
        .unwrap();
        let response = state.partial(delta).unwrap();
        let Part::ServerToolCall { server_tool_call } = &response.content.unwrap().parts[0] else {
            panic!("native message expected");
        };
        assert_eq!(server_tool_call["phase"], "commentary");
        assert_eq!(server_tool_call["content"][0]["text"], "Checking");
        let final_response = state.complete(terminal(json!([
            {"type":"message", "id":"msg", "role":"assistant", "status":"completed",
             "phase":"commentary", "content":[{"type":"output_text", "text":"Checking", "annotations":[]}]},
            {"type":"message", "id":"answer", "role":"assistant", "status":"completed",
             "content":[{"type":"output_text", "text":"Done", "annotations":[]}]}
        ])));
        let parts = &final_response.content.as_ref().unwrap().parts;
        assert!(
            matches!(&parts[0], Part::ServerToolCall { server_tool_call } if server_tool_call["phase"] == "commentary")
        );
        assert_eq!(parts[1], Part::Text { text: "Done".into() });
        assert_eq!(final_response.provider_metadata.unwrap()["content_complete"], true);
    }

    #[test]
    fn output_done_does_not_reuse_another_calls_arguments() {
        let mut state = stream_with_first_call();
        let mut done = json!({"type":"response.output_item.done", "output_index":0,
            "item":{"type":"function_call", "id":"item_B", "call_id":"call_B", "name":"read_file"}});
        state.normalize_event(&mut done);
        assert_ne!(
            done["item"]["arguments"], FIRST_ARGUMENTS,
            "arguments from the first call were injected into the second: {done}"
        );
    }
    #[test]
    fn output_added_does_not_overwrite_accumulated_call_identity() {
        let mut state = stream_with_first_call();
        state.normalize_event(&mut json!({"type":"response.output_item.added", "output_index":0,
            "item":{"type":"function_call", "id":"item_B", "call_id":"call_B", "name":"read_file"}}));
        let mut completed = json!({"type":"response.completed", "response":{"output":[
            {"type":"function_call","id":"item_B","call_id":"call_B","name":"read_file"}]}});
        state.normalize_event(&mut completed);
        assert_ne!(completed["response"]["output"][0]["arguments"], FIRST_ARGUMENTS, "{completed}");
    }
    #[test]
    fn argument_done_does_not_reuse_another_items_arguments() {
        let mut state = stream_with_first_call();
        let mut done = json!({"type":"response.function_call_arguments.done", "output_index":0,
            "item_id":"item_B"});
        state.normalize_event(&mut done);
        assert_ne!(done["arguments"], FIRST_ARGUMENTS, "{done}");
    }
    #[test]
    fn argument_delta_does_not_concatenate_different_items() {
        let mut state = stream_with_first_call();
        state.normalize_event(
            &mut json!({"type":"response.function_call_arguments.delta", "output_index":0,
            "item_id":"item_B", "delta":r#"{"path":"B"}"#}),
        );
        let mut done = json!({"type":"response.function_call_arguments.done","output_index":0,"item_id":"item_B"});
        state.normalize_event(&mut done);
        assert!(!done["arguments"].as_str().unwrap_or("").contains(FIRST_ARGUMENTS), "{done}");
    }
    #[test]
    fn blank_completed_arguments_restore_valid_deltas() {
        let mut state = stream_with_first_call();
        let mut done = json!({"type":"response.function_call_arguments.done", "output_index":0,
            "item_id":"item_A", "arguments":""});
        state.normalize_event(&mut done);
        assert_eq!(done["arguments"], FIRST_ARGUMENTS);
        let mut item_done = json!({"type":"response.output_item.done", "output_index":0,
            "item":{"type":"function_call","id":"item_A","call_id":"call_A","arguments":""}});
        state.normalize_event(&mut item_done);
        assert_eq!(item_done["item"]["arguments"], FIRST_ARGUMENTS);
        let mut completed = json!({"type":"response.completed","response":{"output":[
            {"type":"function_call","id":"item_A","call_id":"call_A","name":"read_file","arguments":""}]}});
        state.normalize_event(&mut completed);
        assert_eq!(completed["response"]["output"][0]["arguments"], FIRST_ARGUMENTS, "{completed}");
    }
    #[test]
    fn whitespace_completed_arguments_restore_valid_deltas() {
        let mut state = stream_with_first_call();
        let mut completed = json!({"type":"response.completed","response":{"output":[
            {"type":"function_call","id":"item_A","call_id":"call_A","name":"read_file","arguments":" \t\r\n"}]}});
        state.normalize_event(&mut completed);
        assert_eq!(completed["response"]["output"][0]["arguments"], FIRST_ARGUMENTS, "{completed}");
    }
    #[test]
    fn omitted_completed_arguments_restore_the_matching_call() {
        let mut state = stream_with_first_call();
        let mut completed = json!({"type":"response.completed","response":{"output":[
            {"type":"function_call","id":"item_A","call_id":"call_A","name":"read_file"}]}});
        state.normalize_event(&mut completed);
        assert_eq!(completed["response"]["output"][0]["arguments"], FIRST_ARGUMENTS);
    }

    #[test]
    fn every_stream_update_rejects_item_and_call_identity_conflicts() {
        for event_type in [
            "response.output_item.added",
            "response.output_item.done",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
        ] {
            for (item_id, call_id) in
                [("item_A", "call_B"), ("item_B", "call_A"), ("item_B", "call_B")]
            {
                let mut state = stream_with_first_call();
                let event = json!({
                    "type": event_type, "output_index": 0,
                    "item_id": item_id, "call_id": call_id, "delta": " ",
                    "arguments": r#"{"path":"second.txt"}"#,
                    "item": {"type":"function_call", "id":item_id, "call_id":call_id,
                        "name":"read_file", "arguments":r#"{"path":"second.txt"}"#},
                });
                let line = format!("data: {event}\n");
                let error = state.normalize_line(line.as_bytes(), false, true).unwrap_err();
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
                let call = &state.function_calls[&0];
                assert_eq!(
                    (call.item_id.as_deref(), call.call_id.as_deref(), call.arguments.as_deref()),
                    (Some("item_A"), Some("call_A"), Some(FIRST_ARGUMENTS)),
                );
                assert!(state.normalize_line(b"data: {}\n", false, true).is_err());
            }
        }
    }

    #[test]
    fn completed_explicit_arguments_are_not_replaced_by_cached_deltas() {
        for arguments in [
            json!("{}"),
            json!(r#"{"path":"explicit.txt"}"#),
            json!(null),
            json!({"path":"object"}),
        ] {
            let mut state = stream_with_first_call();
            let mut event = json!({"type":"response.completed", "response":{"output":[
                {"type":"function_call","id":"item_A","call_id":"call_A","name":"read_file","arguments":arguments}]}});
            let expected = event.clone();
            state.normalize_event(&mut event);
            assert_eq!(event, expected);
        }
    }

    #[test]
    fn completion_marks_malformed_call_arguments() {
        let mut state = StreamState::new(false);
        let result = state.complete(terminal(json!([{
            "type":"function_call", "id":"fc_bad", "call_id":"call_bad",
            "name":"read_file", "arguments":"{invalid", "status":"completed"
        }])));
        // Malformed arguments are not a stream failure: the call is marked so the agent
        // answers it with an error and the model can retry.
        assert!(result.error_code.is_none());
        let parts = result.content.expect("call content").parts;
        assert!(matches!(
            parts.as_slice(),
            [Part::FunctionCall { args, .. }] if adk_core::invalid_tool_arguments_reason(args).is_some()
        ));
    }

    #[test]
    fn open_responses_mode_ignores_empty_sse_payloads() {
        for frame in ["data:\n", "data: \r\n", "data:"] {
            assert!(normalize_responses_bytes(frame.as_bytes(), false, true, None).is_empty());
        }
        for frame in ["\n", ": keepalive\n"] {
            assert_eq!(
                normalize_responses_bytes(frame.as_bytes(), false, true, None),
                frame.as_bytes()
            );
        }
    }

    #[test]
    fn open_responses_mode_restores_sparse_arguments_by_output_index() {
        for first_arguments in [None, Some("{}"), Some(r#"{"path":"first.txt"}"#)] {
            let mut state = OpenResponsesStreamState::default();
            state.normalize_event(&mut serde_json::json!({
                "type": "response.function_call_arguments.delta", "output_index": 1,
                "item_id": "fc_b", "delta": r#"{"path":"second.txt"}"#
            }));
            let mut event = serde_json::json!({
                "type": "response.completed", "response": {"output": [
                    {"type": "function_call", "call_id": "call_a", "name": "read_file"},
                    {"type": "function_call", "call_id": "call_b", "name": "read_file"}
                ]}
            });
            if let Some(arguments) = first_arguments {
                event["response"]["output"][0]["arguments"] = arguments.into();
            }
            let mut expected = event.clone();
            expected["response"]["output"][1]["arguments"] = r#"{"path":"second.txt"}"#.into();

            state.normalize_event(&mut event);

            assert_eq!(event, expected);
        }
    }

    #[test]
    fn open_responses_mode_matches_item_identity_in_sparse_completed_output() {
        let mut state = OpenResponsesStreamState::default();
        for (index, id, path) in [(1, "fc_a", "first.txt"), (3, "fc_b", "second.txt")] {
            state.normalize_event(&mut serde_json::json!({
                "type": "response.function_call_arguments.delta", "output_index": index,
                "item_id": id, "delta": serde_json::json!({"path": path}).to_string()
            }));
        }
        let mut event = serde_json::json!({
            "type": "response.completed", "response": {"output": [
                {"type": "function_call", "id": "fc_b", "call_id": "call_b", "name": "read_file"}
            ]}
        });
        let mut expected = event.clone();
        expected["response"]["output"][0]["arguments"] = r#"{"path":"second.txt"}"#.into();

        state.normalize_event(&mut event);

        assert_eq!(event, expected);
    }

    #[test]
    fn open_responses_mode_matches_call_identity_from_output_item_events() {
        let mut state = OpenResponsesStreamState::default();
        state.normalize_event(&mut serde_json::json!({
            "type": "response.output_item.added", "output_index": 2,
            "item": {"type": "function_call", "id": "fc_b", "call_id": "call_b",
                "name": "read_file", "arguments": "{}"}
        }));
        state.normalize_event(&mut serde_json::json!({
            "type": "response.function_call_arguments.delta", "output_index": 2,
            "item_id": "fc_b", "delta": r#"{"path":"second.txt"}"#
        }));
        let mut event = serde_json::json!({
            "type": "response.completed", "response": {"output": [
                {"type": "function_call", "call_id": "call_b", "name": "read_file"}
            ]}
        });
        let mut expected = event.clone();
        expected["response"]["output"][0]["arguments"] = r#"{"path":"second.txt"}"#.into();

        state.normalize_event(&mut event);

        assert_eq!(event, expected);
    }

    #[test]
    fn completion_preserves_citations() {
        let mut state = StreamState::new(false);
        let completed = state.complete(terminal(json!([{
            "type":"message", "id":"answer", "role":"assistant", "status":"completed",
            "content":[{"type":"output_text", "text":"answer", "annotations":[{
                "type":"url_citation", "start_index":0, "end_index":6,
                "url":"https://example.test", "title":"Example"
            }]}]
        }])));

        let content = completed.content.as_ref().expect("answer should be present");
        assert_eq!(content.role, "model");
        assert_eq!(content.parts, [Part::Text { text: "answer".into() }]);
        assert_eq!(
            completed
                .citation_metadata
                .expect("citations should survive stream completion")
                .citation_sources[0]
                .uri
                .as_deref(),
            Some("https://example.test")
        );
    }

    fn api_error(status_code: u16) -> OpenAIError {
        OpenAIError::ApiError(ApiErrorResponse {
            status_code: reqwest::StatusCode::from_u16(status_code)
                .expect("status code should be valid"),
            api_error: ApiError {
                message: "upstream error".to_string(),
                r#type: None,
                param: None,
                code: None,
            },
        })
    }

    #[test]
    fn max_reasoning_is_the_wire_value_and_a_requested_xhigh_stays_xhigh() {
        let client = OpenAIResponsesClient::new_with_reasoning_effort(
            OpenAIResponsesConfig::new("key", "gpt-5.6-terra"),
            OpenAIReasoningEffort::Max,
        )
        .unwrap();
        let mut request =
            adk_core::LlmRequest::new("gpt-5.6-terra", vec![adk_core::Content::new("user")]);
        let body = |request: &adk_core::LlmRequest| {
            responses_convert::request_body("gpt-5.6-terra", request, &client.request_defaults())
                .unwrap()
        };
        assert_eq!(body(&request)["reasoning"]["effort"], "max");

        adk_core::RequestOptions::new()
            .with_effort(adk_core::EffortLevel::XHigh)
            .apply_to_request(&mut request);
        assert_eq!(body(&request)["reasoning"]["effort"], "xhigh");
    }

    #[test]
    fn max_reasoning_response_is_normalized_for_the_upstream_sdk() {
        let compact = br#"{"reasoning":{"effort":"max"}}"#;
        let spaced = br#"data: {"response":{"reasoning":{"effort": "max"}}}\n\n"#;

        assert_eq!(
            normalize_responses_bytes(compact, true, false, None),
            br#"{"reasoning":{"effort":"xhigh"}}"#
        );
        assert_eq!(
            normalize_responses_bytes(spaced, true, false, None),
            br#"data: {"response":{"reasoning":{"effort": "xhigh"}}}\n\n"#
        );
    }

    #[test]
    fn open_responses_mode_defaults_omitted_output_message_fields() {
        let event = br#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}]}}

"#;

        let normalized = normalize_responses_bytes(event, false, true, None);
        let payload = normalized
            .strip_prefix(b"data: ")
            .expect("SSE data prefix should survive")
            .trim_ascii_end();
        let value: serde_json::Value =
            serde_json::from_slice(payload).expect("normalized event should remain JSON");

        assert_eq!(
            value["response"]["output"][0]["content"][0]["annotations"],
            serde_json::json!([])
        );
        assert_eq!(value["response"]["output"][0]["id"], "msg_open_responses");
        assert_eq!(value["response"]["output"][0]["status"], "completed");
    }

    #[test]
    fn open_responses_mode_defaults_missing_reasoning_summary_and_keeps_citations() {
        let body = json!({"id":"resp_1", "status":"completed", "output":[
            {"type":"reasoning", "id":"rs_1"},
            {"type":"message", "id":"msg_1", "role":"assistant", "status":"completed",
             "content":[{"type":"output_text", "text":"Result", "annotations":[
                 {"type":"url_citation", "url":"https://example.org", "title":"Example",
                  "start_index":0, "end_index":6}
             ]}]}
        ]});
        let bytes = serde_json::to_vec(&body).unwrap();
        assert_eq!(normalize_responses_bytes(&bytes, false, false, None), bytes);
        assert!(wire::response(body.clone(), &body, parse::Layer::ResponseBody).is_err());

        let normalized = normalize_responses_bytes(&bytes, false, true, None);
        let value: serde_json::Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(value["output"][0]["summary"], json!([]));
        let response = wire::response(value.clone(), &value, parse::Layer::ResponseBody).unwrap();
        let answer = responses_convert::from_projection(&response);
        let sources = answer.citation_metadata.unwrap().citation_sources;
        assert_eq!(sources[0].uri.as_deref(), Some("https://example.org"));
    }

    #[test]
    fn open_responses_mode_defaults_missing_reasoning_summary_in_sse() {
        let item = json!({"type":"reasoning", "id":"rs_1"});
        for event in [
            json!({"type":"response.output_item.added", "sequence_number":1, "output_index":0, "item":item}),
            json!({"type":"response.output_item.done", "sequence_number":2, "output_index":0, "item":item}),
            json!({"type":"response.completed", "sequence_number":3,
                   "response":{"id":"resp_1", "status":"completed", "output":[item]}}),
        ] {
            let frame = format!("data: {event}\n\n");
            let normalized = normalize_responses_bytes(frame.as_bytes(), false, true, None);
            let payload = normalized.strip_prefix(b"data: ").unwrap();
            wire::event(serde_json::from_slice(payload).unwrap()).unwrap();
        }
    }

    #[test]
    fn open_responses_mode_preserves_supplied_summaries_and_nested_data() {
        let body = json!({"output":[
            {"type":"reasoning", "id":"rs_1", "summary":[{"type":"summary_text", "text":"Existing"}]},
            {"type":"reasoning", "id":"rs_2", "summary":null},
            {"type":"custom_result", "data":{"type":"reasoning"}}
        ]});
        let normalized =
            normalize_responses_bytes(&serde_json::to_vec(&body).unwrap(), false, true, None);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&normalized).unwrap(), body);
    }

    #[test]
    fn open_responses_mode_restores_streamed_function_arguments() {
        let events = [
            br#"data: {"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"{\"command\":"}

"#
            .as_slice(),
            br#"data: {"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"\"pwd\"}"}

"#
            .as_slice(),
            br#"data: {"type":"response.function_call_arguments.done","output_index":1,"item_id":"fc_1"}

"#
            .as_slice(),
            br#"data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash"}]}}

"#
            .as_slice(),
        ];
        let mut stream_state = OpenResponsesStreamState::default();
        let normalized: Vec<Vec<u8>> = events
            .iter()
            .map(|event| normalize_responses_bytes(event, false, true, Some(&mut stream_state)))
            .collect();

        let done: serde_json::Value = serde_json::from_slice(
            normalized[2]
                .strip_prefix(b"data: ")
                .expect("SSE data prefix should survive")
                .trim_ascii_end(),
        )
        .expect("normalized arguments event should remain JSON");
        let completed: serde_json::Value = serde_json::from_slice(
            normalized[3]
                .strip_prefix(b"data: ")
                .expect("SSE data prefix should survive")
                .trim_ascii_end(),
        )
        .expect("normalized completion event should remain JSON");

        assert_eq!(done["arguments"], r#"{"command":"pwd"}"#);
        assert_eq!(completed["response"]["output"][0]["arguments"], r#"{"command":"pwd"}"#);
    }

    #[test]
    fn open_responses_mode_preserves_deltas_after_blank_done_snapshots() {
        for event_type in ["response.function_call_arguments.done", "response.output_item.done"] {
            for blank_arguments in ["", " \t\r\n"] {
                let mut state = OpenResponsesStreamState::default();
                state.normalize_event(&mut serde_json::json!({
                    "type": "response.function_call_arguments.delta", "output_index": 0,
                    "item_id": "fc_a", "delta": r#"{"path":"first.txt"}"#
                }));
                let mut done = serde_json::json!({
                    "type": event_type, "output_index": 0, "item_id": "fc_a",
                    "arguments": blank_arguments,
                    "item": {"type": "function_call", "id": "fc_a", "arguments": blank_arguments}
                });
                state.normalize_event(&mut done);
                let restored_done_arguments =
                    if event_type == "response.function_call_arguments.done" {
                        &done["arguments"]
                    } else {
                        &done["item"]["arguments"]
                    };
                assert_eq!(
                    restored_done_arguments, r#"{"path":"first.txt"}"#,
                    "{event_type} should restore deltas into a whitespace-only done snapshot"
                );
                let mut completed = serde_json::json!({
                    "type": "response.completed", "response": {"output": [
                        {"type": "function_call", "id": "fc_a", "call_id": "call_a", "name": "read_file"}
                    ]}
                });
                state.normalize_event(&mut completed);
                assert_eq!(
                    completed["response"]["output"][0]["arguments"], r#"{"path":"first.txt"}"#,
                    "{event_type} should ignore a whitespace-only done snapshot"
                );
            }
        }
    }

    #[test]
    fn open_responses_mode_never_restores_arguments_from_conflicting_ids() {
        let mut state = OpenResponsesStreamState::default();
        for (index, id, call_id, arguments) in
            [(0, "fc_a", "call_a", "1"), (1, "fc_b", "call_b", "2")]
        {
            state.normalize_event(&mut serde_json::json!({
                "type": "response.output_item.done", "output_index": index,
                "item": {"type": "function_call", "id": id, "call_id": call_id, "arguments": arguments}
            }));
        }
        for (id, call_id) in [("fc_b", "call_a"), ("fc_a", "call_b")] {
            let mut event = serde_json::json!({
                "type": "response.completed", "response": {"output": [
                    {"type": "function_call", "id": id, "call_id": call_id, "name": "read_file"}
                ]}
            });
            let expected = event.clone();
            state.normalize_event(&mut event);
            assert_eq!(event, expected);
        }
    }

    #[test]
    fn maps_api_error_statuses() {
        let cases = [
            (400, ErrorCategory::InvalidInput, "model.openai_responses.invalid_request", false),
            (401, ErrorCategory::Unauthorized, "model.openai_responses.unauthorized", false),
            (403, ErrorCategory::Forbidden, "model.openai_responses.forbidden", false),
            (404, ErrorCategory::NotFound, "model.openai_responses.not_found", false),
            (408, ErrorCategory::Timeout, "model.openai_responses.timeout", true),
            (418, ErrorCategory::InvalidInput, "model.openai_responses.invalid_request", false),
            (429, ErrorCategory::RateLimited, "model.openai_responses.rate_limited", true),
            (500, ErrorCategory::Unavailable, "model.openai_responses.unavailable", true),
            (503, ErrorCategory::Unavailable, "model.openai_responses.unavailable", true),
            (529, ErrorCategory::Unavailable, "model.openai_responses.unavailable", true),
            (599, ErrorCategory::Internal, "model.openai_responses.api_error", false),
        ];

        for (status, category, code, retryable) in cases {
            let error = map_openai_error(api_error(status));

            assert_eq!(
                (
                    error.category,
                    error.code,
                    error.is_retryable(),
                    error.details.upstream_status_code,
                ),
                (category, code, retryable, Some(status))
            );
        }
    }

    #[test]
    fn test_new_rejects_empty_api_key_without_open_responses_mode() {
        let config = OpenAIResponsesConfig::new("", "gpt-4o");
        let result = OpenAIResponsesClient::new(config);
        match result {
            Err(err) => assert_eq!(err.code, "model.openai_responses.invalid_config"),
            Ok(_) => panic!("expected error for empty API key"),
        }
    }

    #[test]
    fn test_new_rejects_empty_api_key_with_open_responses_mode_but_no_base_url() {
        // Open Responses mode alone is not enough — a custom base URL is also required
        let config = OpenAIResponsesConfig::new("", "local-model").with_open_responses_mode(true);
        let result = OpenAIResponsesClient::new(config);
        match result {
            Err(err) => assert_eq!(err.code, "model.openai_responses.invalid_config"),
            Ok(_) => panic!("expected error for empty API key without base URL"),
        }
    }

    #[test]
    fn test_new_allows_empty_api_key_with_open_responses_mode_and_base_url() {
        // Open Responses mode + custom base URL should allow empty API key
        let config = OpenAIResponsesConfig::new("", "local-model")
            .with_open_responses_mode(true)
            .with_base_url("http://localhost:1234/v1");
        let result = OpenAIResponsesClient::new(config);
        assert!(result.is_ok());
    }

    #[test]
    fn test_open_responses_mode_stored_on_client() {
        let config = OpenAIResponsesConfig::new("", "local-model")
            .with_open_responses_mode(true)
            .with_base_url("http://localhost:1234/v1");
        let client = OpenAIResponsesClient::new(config).unwrap();
        assert!(client.is_open_responses_mode());
        assert_eq!(client.base_url(), "http://localhost:1234/v1");
    }

    #[test]
    fn test_new_with_api_key_and_open_responses_mode() {
        // Even with Open Responses mode, providing an API key should work fine
        let config = OpenAIResponsesConfig::new("sk-test", "local-model")
            .with_open_responses_mode(true)
            .with_base_url("http://localhost:1234/v1");
        let client = OpenAIResponsesClient::new(config).unwrap();
        assert!(client.is_open_responses_mode());
        assert_eq!(client.api_key(), "sk-test");
    }

    #[test]
    fn test_new_without_open_responses_mode_stores_false() {
        let config = OpenAIResponsesConfig::new("sk-test", "gpt-4o");
        let client = OpenAIResponsesClient::new(config).unwrap();
        assert!(!client.is_open_responses_mode());
    }

    #[test]
    fn test_custom_base_url_without_open_responses_mode_still_requires_api_key() {
        // Custom base URL alone doesn't bypass the API key requirement
        let config =
            OpenAIResponsesConfig::new("", "local-model").with_base_url("http://localhost:1234/v1");
        let result = OpenAIResponsesClient::new(config);
        assert!(result.is_err());
    }

    #[test]
    fn test_custom_base_url_with_api_key_works_without_open_responses_mode() {
        let config = OpenAIResponsesConfig::new("sk-test", "local-model")
            .with_base_url("http://localhost:1234/v1");
        let client = OpenAIResponsesClient::new(config).unwrap();
        assert!(!client.is_open_responses_mode());
        assert_eq!(client.base_url(), "http://localhost:1234/v1");
    }
}
