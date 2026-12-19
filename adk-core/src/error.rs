// Unified structured error envelope for all ADK-Rust operations.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

/// The subsystem that produced the error — the origin, not the boundary it surfaces through.
///
/// Choose the variant matching where the failure actually happened, not which trait
/// boundary returned it. For example:
/// - A code-execution timeout inside `python_code_tool.rs` → [`Code`](Self::Code)
/// - An auth denial inside middleware → [`Auth`](Self::Auth)
/// - A missing API key detected in model config → [`Model`](Self::Model) with `InvalidInput`
/// - A database write failure in session persistence → [`Session`](Self::Session)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorComponent {
    /// Error originated in agent logic.
    Agent,
    /// Error originated in model/LLM interaction.
    Model,
    /// Error originated in tool execution.
    Tool,
    /// Error originated in session management.
    Session,
    /// Error originated in artifact storage.
    Artifact,
    /// Error originated in memory/RAG operations.
    Memory,
    /// Error originated in graph workflow execution.
    Graph,
    /// Error originated in realtime audio/video streaming.
    Realtime,
    /// Error originated in code execution.
    Code,
    /// Error originated in the HTTP server.
    Server,
    /// Error originated in authentication/authorization.
    Auth,
    /// Error originated in guardrail validation.
    Guardrail,
    /// Error originated in evaluation framework.
    Eval,
    /// Error originated in deployment operations.
    Deploy,
}

impl fmt::Display for ErrorComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Agent => "agent",
            Self::Model => "model",
            Self::Tool => "tool",
            Self::Session => "session",
            Self::Artifact => "artifact",
            Self::Memory => "memory",
            Self::Graph => "graph",
            Self::Realtime => "realtime",
            Self::Code => "code",
            Self::Server => "server",
            Self::Auth => "auth",
            Self::Guardrail => "guardrail",
            Self::Eval => "eval",
            Self::Deploy => "deploy",
        };
        f.write_str(s)
    }
}

/// The kind of failure independent of subsystem.
///
/// Choose the variant that best describes what went wrong:
/// - [`InvalidInput`](Self::InvalidInput) — caller provided bad data (config, request body, parameters)
/// - [`Unauthorized`](Self::Unauthorized) — missing or invalid credentials
/// - [`Forbidden`](Self::Forbidden) — valid credentials but insufficient permissions, or a
///   provider's policy stop ([`AdkError::policy_stop`])
/// - [`NotFound`](Self::NotFound) — requested resource does not exist
/// - [`RateLimited`](Self::RateLimited) — upstream rate limit hit (retryable by default)
/// - [`Timeout`](Self::Timeout) — operation exceeded time limit (retryable by default)
/// - [`Unavailable`](Self::Unavailable) — upstream service temporarily down (retryable by default)
/// - [`Cancelled`](Self::Cancelled) — operation was cancelled by caller or system
/// - [`Internal`](Self::Internal) — unexpected internal error (bugs, invariant violations)
/// - [`Unsupported`](Self::Unsupported) — requested feature or operation is not supported
/// - [`ResourceExhausted`](Self::ResourceExhausted) — a configured budget (model calls, tokens,
///   cost, wall time, tool calls) or a provider account's quota, credit balance or spend limit
///   is used up; not retryable within the same run
/// - [`Conflict`](Self::Conflict) — the write lost a race or used a stale version; reload and
///   retry, or stop
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    /// Caller provided bad data (config, request body, parameters).
    InvalidInput,
    /// Missing or invalid credentials.
    Unauthorized,
    /// Valid credentials but insufficient permissions.
    ///
    /// A provider's safety stop is also `Forbidden`, with code
    /// [`AdkError::POLICY_STOP_CODE`]; see [`AdkError::policy_stop`].
    Forbidden,
    /// Requested resource does not exist.
    NotFound,
    /// Upstream rate limit hit (retryable by default).
    RateLimited,
    /// Operation exceeded time limit (retryable by default).
    Timeout,
    /// Upstream service temporarily down (retryable by default).
    Unavailable,
    /// Operation was cancelled by caller or system.
    Cancelled,
    /// Unexpected internal error (bugs, invariant violations).
    Internal,
    /// Requested feature or operation is not supported.
    Unsupported,
    /// A configured resource budget, or a provider account's quota, credit balance or
    /// spend limit, is used up.
    ///
    /// Not retryable within the same run: retrying spends against the same
    /// exhausted budget, or fails until the account has credit again. See
    /// [`RunBudget`](crate::RunBudget).
    ResourceExhausted,
    /// The write lost a race or used a stale version; reload and retry, or stop.
    ///
    /// Not retryable as is: repeating the same write with the same stale version or
    /// epoch fails again. Maps to HTTP 409.
    Conflict,
}

impl ErrorCategory {
    /// Whether the category describes the call rather than what happened upstream.
    ///
    /// `InvalidInput`, `Forbidden`, `NotFound`, `Unsupported`, `Conflict` and
    /// `ResourceExhausted` say what the call asked for and why it was not done, so their
    /// messages are the guidance the caller needs. The others report an upstream or
    /// internal failure, whose message can quote credentials, hosts or response bodies.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::ErrorCategory;
    ///
    /// assert!(ErrorCategory::Forbidden.is_rejection());
    /// assert!(!ErrorCategory::Unavailable.is_rejection());
    /// ```
    pub fn is_rejection(self) -> bool {
        matches!(
            self,
            Self::InvalidInput
                | Self::Forbidden
                | Self::NotFound
                | Self::Unsupported
                | Self::Conflict
                | Self::ResourceExhausted
        )
    }
}

impl fmt::Display for ErrorCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::InvalidInput => "invalid_input",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::RateLimited => "rate_limited",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::Cancelled => "cancelled",
            Self::Internal => "internal",
            Self::Unsupported => "unsupported",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Conflict => "conflict",
        };
        f.write_str(s)
    }
}

/// Structured retry guidance attached to every [`AdkError`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetryHint {
    /// Whether the operation should be retried.
    pub should_retry: bool,
    /// Suggested delay before retrying, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// Maximum number of retry attempts suggested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

impl RetryHint {
    /// Derive a default retry hint from the error category.
    pub fn for_category(category: ErrorCategory) -> Self {
        match category {
            ErrorCategory::RateLimited | ErrorCategory::Unavailable | ErrorCategory::Timeout => {
                Self { should_retry: true, ..Default::default() }
            }
            _ => Self::default(),
        }
    }

    /// Convert `retry_after_ms` to a [`Duration`].
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after_ms.map(Duration::from_millis)
    }

    /// Set the retry-after delay from a [`Duration`].
    pub fn with_retry_after(mut self, duration: Duration) -> Self {
        self.retry_after_ms = Some(duration.as_millis() as u64);
        self
    }
}

/// Optional structured metadata carried by an [`AdkError`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ErrorDetails {
    /// HTTP status code from the upstream service, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_status_code: Option<u16>,
    /// Request ID from the upstream service for correlation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Name of the provider that produced the error (e.g., "openai", "gemini").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Additional key-value metadata for debugging.
    ///
    /// Model providers in `adk-model` store the provider's own error code, such as
    /// `RATE_LIMIT_EXCEEDED` or `context_length_exceeded`, as a string under
    /// `"provider_error_code"`, and the usage of a response the provider billed before the
    /// client rejected it under [`AdkError::USAGE_METADATA_KEY`]
    /// ([`AdkError::with_usage_metadata`]).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, Value>,
}

/// Unified structured error type for all ADK-Rust operations.
///
/// # Migration from enum syntax
///
/// Before (0.4.x enum):
/// ```rust,ignore
/// // Construction
/// Err(AdkError::Model("rate limited".into()))
/// // Matching
/// matches!(err, AdkError::Model(_))
/// ```
///
/// After (0.5.x struct):
/// ```rust
/// use adk_core::{AdkError, ErrorComponent, ErrorCategory};
///
/// // Structured construction
/// let err = AdkError::new(
///     ErrorComponent::Model,
///     ErrorCategory::RateLimited,
///     "model.openai.rate_limited",
///     "rate limited",
/// );
/// assert!(err.is_retryable()); // RateLimited → should_retry = true
///
/// // Backward-compat construction (for migration)
/// let err = AdkError::model("rate limited");
/// assert!(err.is_model());
/// ```
pub struct AdkError {
    /// The subsystem that produced the error.
    pub component: ErrorComponent,
    /// The kind of failure.
    pub category: ErrorCategory,
    /// Machine-readable error code (e.g., "model.openai.rate_limited").
    pub code: &'static str,
    /// Human-readable error message.
    pub message: String,
    /// Retry guidance for this error.
    pub retry: RetryHint,
    /// Additional structured metadata.
    pub details: Box<ErrorDetails>,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl fmt::Debug for AdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("AdkError");
        d.field("component", &self.component)
            .field("category", &self.category)
            .field("code", &self.code)
            .field("message", &self.message)
            .field("retry", &self.retry)
            .field("details", &self.details);
        if let Some(src) = &self.source {
            d.field("source", &format_args!("{src}"));
        }
        d.finish()
    }
}

impl fmt::Display for AdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}: {}", self.component, self.category, self.message)
    }
}

impl std::error::Error for AdkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e.as_ref() as &(dyn std::error::Error + 'static))
    }
}

const _: () = {
    fn _assert_send<T: Send>() {}
    fn _assert_sync<T: Sync>() {}
    fn _assertions() {
        _assert_send::<AdkError>();
        _assert_sync::<AdkError>();
    }
};

impl AdkError {
    /// Creates a new `AdkError` with the given component, category, code, and message.
    pub fn new(
        component: ErrorComponent,
        category: ErrorCategory,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            component,
            category,
            code,
            message: message.into(),
            retry: RetryHint::for_category(category),
            details: Box::new(ErrorDetails::default()),
            source: None,
        }
    }

    /// Attaches a source error for error chaining.
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Overrides the default retry hint.
    pub fn with_retry(mut self, retry: RetryHint) -> Self {
        self.retry = retry;
        self
    }

    /// Replaces the error details.
    pub fn with_details(mut self, details: ErrorDetails) -> Self {
        self.details = Box::new(details);
        self
    }

    /// Sets the upstream HTTP status code in details.
    pub fn with_upstream_status(mut self, status_code: u16) -> Self {
        self.details.upstream_status_code = Some(status_code);
        self
    }

    /// Sets the upstream request ID in details.
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.details.request_id = Some(request_id.into());
        self
    }

    /// Sets the provider name in details.
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.details.provider = Some(provider.into());
        self
    }

    /// The [`ErrorDetails::metadata`] key that holds the usage of a response the provider
    /// billed before the client rejected it ([`with_usage_metadata`](Self::with_usage_metadata)).
    pub const USAGE_METADATA_KEY: &'static str = "usage_metadata";

    /// Records the usage the provider reported for a response it billed before the client
    /// rejected it, such as one that ends in an unfinished tool call.
    ///
    /// The usage travels in `details.metadata` under
    /// [`USAGE_METADATA_KEY`](Self::USAGE_METADATA_KEY). A
    /// [`ModelCallScope`](crate::ModelCallScope) and
    /// [`generate_with_budget`](crate::generate_with_budget) count it against the run budget
    /// once, commit its cost in the spend ledger and store the call's
    /// [`Receipt`](crate::Receipt), as they do for a response's usage.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{AdkError, ErrorCategory, ErrorComponent, UsageMetadata};
    ///
    /// let usage = UsageMetadata {
    ///     prompt_token_count: 7,
    ///     candidates_token_count: 3,
    ///     total_token_count: 10,
    ///     cost: Some(0.001),
    ///     ..Default::default()
    /// };
    /// let error = AdkError::new(
    ///     ErrorComponent::Model,
    ///     ErrorCategory::Internal,
    ///     "model.openrouter.invalid_tool_call",
    ///     "OpenRouter returned an unfinished tool call",
    /// )
    /// .with_usage_metadata(usage);
    /// let reported = error.usage_metadata().unwrap();
    /// assert_eq!((reported.total_token_count, reported.cost), (10, Some(0.001)));
    /// ```
    pub fn with_usage_metadata(mut self, usage: crate::UsageMetadata) -> Self {
        // Serializing `UsageMetadata` cannot fail: every map key is a string.
        if let Ok(value) = serde_json::to_value(usage) {
            self.details.metadata.insert(Self::USAGE_METADATA_KEY.to_string(), value);
        }
        self
    }

    /// The usage the provider reported for the failed call, when the error carries it
    /// ([`with_usage_metadata`](Self::with_usage_metadata)).
    pub fn usage_metadata(&self) -> Option<crate::UsageMetadata> {
        let value = self.details.metadata.get(Self::USAGE_METADATA_KEY)?;
        serde_json::from_value(value.clone()).ok()
    }
}

impl AdkError {
    /// Creates a `NotFound` error for the given component.
    pub fn not_found(
        component: ErrorComponent,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::new(component, ErrorCategory::NotFound, code, message)
    }

    /// Creates a `RateLimited` error for the given component.
    pub fn rate_limited(
        component: ErrorComponent,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::new(component, ErrorCategory::RateLimited, code, message)
    }

    /// Creates an `Unauthorized` error for the given component.
    pub fn unauthorized(
        component: ErrorComponent,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::new(component, ErrorCategory::Unauthorized, code, message)
    }

    /// Creates an `Internal` error for the given component.
    pub fn internal(
        component: ErrorComponent,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::new(component, ErrorCategory::Internal, code, message)
    }

    /// Creates a `Timeout` error for the given component.
    pub fn timeout(
        component: ErrorComponent,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::new(component, ErrorCategory::Timeout, code, message)
    }

    /// Creates an `Unavailable` error for the given component.
    pub fn unavailable(
        component: ErrorComponent,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self::new(component, ErrorCategory::Unavailable, code, message)
    }
}

impl AdkError {
    /// The code of a provider's policy stop, built by [`policy_stop`](Self::policy_stop).
    pub const POLICY_STOP_CODE: &'static str = "model.policy_stop";

    /// The [`ErrorDetails::metadata`] key that holds a policy stop's reason, as the provider
    /// names it.
    pub const POLICY_METADATA_KEY: &'static str = "policy";

    /// Creates the error for a request the provider stopped under its safety policy, such as
    /// OpenAI's 403 `misalignment_policy_violation` or `cyber_policy`.
    ///
    /// The error is [`ErrorCategory::Forbidden`] from [`ErrorComponent::Model`], with code
    /// [`POLICY_STOP_CODE`](Self::POLICY_STOP_CODE), `retry.should_retry = false`, the
    /// provider in [`ErrorDetails::provider`] and `policy` under
    /// [`POLICY_METADATA_KEY`](Self::POLICY_METADATA_KEY). A policy stop is final: it is
    /// never [retryable](Self::is_retryable), and no retry loop or fallback chain sends the
    /// same request again, to the same model or another.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{AdkError, ErrorCategory};
    ///
    /// let err = AdkError::policy_stop(
    ///     "openai",
    ///     "misalignment_policy_violation",
    ///     "OpenAI stopped the response under its misalignment policy; review the request \
    ///      with an operator before sending it again",
    /// )
    /// .with_upstream_status(403);
    ///
    /// assert!(err.is_policy_stop());
    /// assert!(!err.is_retryable());
    /// assert_eq!(err.category, ErrorCategory::Forbidden);
    /// assert_eq!(err.code, AdkError::POLICY_STOP_CODE);
    /// assert_eq!(
    ///     err.details.metadata[AdkError::POLICY_METADATA_KEY],
    ///     "misalignment_policy_violation"
    /// );
    /// ```
    pub fn policy_stop(
        provider: impl Into<String>,
        policy: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let mut error = Self::new(
            ErrorComponent::Model,
            ErrorCategory::Forbidden,
            Self::POLICY_STOP_CODE,
            message,
        )
        .with_provider(provider);
        error.details.metadata.insert(Self::POLICY_METADATA_KEY.to_string(), json!(policy.into()));
        error
    }

    /// Returns `true` if a provider stopped the request under its safety policy: the error's
    /// code is [`POLICY_STOP_CODE`](Self::POLICY_STOP_CODE), whatever its component.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{AdkError, ErrorCategory, ErrorComponent};
    ///
    /// let stop = AdkError::policy_stop("openai", "cyber_policy", "stopped by the cyber policy");
    /// assert!(stop.is_policy_stop());
    ///
    /// let refusal =
    ///     AdkError::new(ErrorComponent::Model, ErrorCategory::Forbidden, "model.refusal", "no");
    /// assert!(!refusal.is_policy_stop());
    /// ```
    pub fn is_policy_stop(&self) -> bool {
        self.code == Self::POLICY_STOP_CODE
    }
}

impl AdkError {
    /// Legacy convenience constructor for agent errors.
    pub fn agent(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Agent, ErrorCategory::Internal, "agent.legacy", message)
    }

    /// Legacy convenience constructor for model errors.
    pub fn model(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Model, ErrorCategory::Internal, "model.legacy", message)
    }

    /// Legacy convenience constructor for tool errors.
    pub fn tool(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Tool, ErrorCategory::Internal, "tool.legacy", message)
    }

    /// Legacy convenience constructor for session errors.
    pub fn session(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Session, ErrorCategory::Internal, "session.legacy", message)
    }

    /// Legacy convenience constructor for memory errors.
    pub fn memory(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Memory, ErrorCategory::Internal, "memory.legacy", message)
    }

    /// Legacy convenience constructor for configuration errors.
    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Server, ErrorCategory::InvalidInput, "config.legacy", message)
    }

    /// Legacy convenience constructor for artifact errors.
    pub fn artifact(message: impl Into<String>) -> Self {
        Self::new(ErrorComponent::Artifact, ErrorCategory::Internal, "artifact.legacy", message)
    }
}

impl AdkError {
    /// Returns `true` if this error originated in agent logic.
    pub fn is_agent(&self) -> bool {
        self.component == ErrorComponent::Agent
    }
    /// Returns `true` if this error originated in model interaction.
    pub fn is_model(&self) -> bool {
        self.component == ErrorComponent::Model
    }
    /// Returns `true` if this error originated in tool execution.
    pub fn is_tool(&self) -> bool {
        self.component == ErrorComponent::Tool
    }
    /// Returns `true` if this error originated in session management.
    pub fn is_session(&self) -> bool {
        self.component == ErrorComponent::Session
    }
    /// Returns `true` if this error originated in artifact storage.
    pub fn is_artifact(&self) -> bool {
        self.component == ErrorComponent::Artifact
    }
    /// Returns `true` if this error originated in memory operations.
    pub fn is_memory(&self) -> bool {
        self.component == ErrorComponent::Memory
    }
    /// Returns `true` if this is a configuration error (legacy code path).
    pub fn is_config(&self) -> bool {
        self.code == "config.legacy"
    }
}

impl AdkError {
    /// Returns `true` if this error should be retried.
    ///
    /// A [policy stop](Self::is_policy_stop) is never retryable, even when its retry hint was
    /// overridden.
    pub fn is_retryable(&self) -> bool {
        self.retry.should_retry && !self.is_policy_stop()
    }
    /// Returns `true` if this is a not-found error.
    pub fn is_not_found(&self) -> bool {
        self.category == ErrorCategory::NotFound
    }
    /// Returns `true` if this is an unauthorized error.
    pub fn is_unauthorized(&self) -> bool {
        self.category == ErrorCategory::Unauthorized
    }
    /// Returns `true` if this is a rate-limited error.
    pub fn is_rate_limited(&self) -> bool {
        self.category == ErrorCategory::RateLimited
    }
    /// Returns `true` if this is a timeout error.
    pub fn is_timeout(&self) -> bool {
        self.category == ErrorCategory::Timeout
    }
    /// Returns `true` if the write lost a race or used a stale version.
    pub fn is_conflict(&self) -> bool {
        self.category == ErrorCategory::Conflict
    }

    /// Describes the error by its component, category, and code, without its message.
    ///
    /// A message can carry credentials, internal hosts, or upstream response bodies, so this
    /// form is what an agent shows a model for a failure whose message stays local. The code is
    /// a compile-time constant, never caller data.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{AdkError, ErrorCategory, ErrorComponent};
    ///
    /// let err = AdkError::new(
    ///     ErrorComponent::Tool,
    ///     ErrorCategory::Unavailable,
    ///     "tool.orders_db.unavailable",
    ///     "connect postgres://admin:secret@db.internal/prod failed",
    /// );
    /// assert_eq!(err.redacted(), "tool.unavailable (tool.orders_db.unavailable)");
    /// ```
    pub fn redacted(&self) -> String {
        format!("{}.{} ({})", self.component, self.category, self.code)
    }

    /// Describes the error for a log line or span field without its message.
    ///
    /// The form is [`redacted`](Self::redacted) followed by the upstream status, provider,
    /// provider error code, and request ID when they are set. A provider error code or
    /// request ID is shown only when it is a short identifier, since both come from the
    /// upstream response.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{AdkError, ErrorCategory, ErrorComponent};
    ///
    /// let err = AdkError::new(
    ///     ErrorComponent::Model,
    ///     ErrorCategory::InvalidInput,
    ///     "model.gemini.bad_request",
    ///     "Invalid value at 'contents[0]' (acct-7731)",
    /// )
    /// .with_upstream_status(400)
    /// .with_provider("gemini");
    /// assert_eq!(
    ///     err.diagnostics().to_string(),
    ///     "model.invalid_input (model.gemini.bad_request); status 400; provider gemini"
    /// );
    /// ```
    pub fn diagnostics(&self) -> ErrorDiagnostics<'_> {
        ErrorDiagnostics(self)
    }
}

/// An [`AdkError`] described by everything but its message, from [`AdkError::diagnostics`].
#[derive(Debug, Clone, Copy)]
pub struct ErrorDiagnostics<'a>(&'a AdkError);

impl fmt::Display for ErrorDiagnostics<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let error = self.0;
        write!(f, "{}.{} ({})", error.component, error.category, error.code)?;
        let details = &error.details;
        if let Some(status) = details.upstream_status_code {
            write!(f, "; status {status}")?;
        }
        if let Some(provider) = details.provider.as_deref().filter(|value| is_identifier(value)) {
            write!(f, "; provider {provider}")?;
        }
        if let Some(code) = details
            .metadata
            .get("provider_error_code")
            .and_then(Value::as_str)
            .filter(|value| is_identifier(value))
        {
            write!(f, "; provider code {code}")?;
        }
        if let Some(request_id) = details.request_id.as_deref().filter(|value| is_identifier(value))
        {
            write!(f, "; request id {request_id}")?;
        }
        Ok(())
    }
}

/// Whether `value` is short and limited to ASCII alphanumerics, `_`, `.`, `-`, and `:`.
fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-:".contains(&byte))
}

/// Longest excerpt of upstream text, such as a provider's HTTP error body, that an error
/// message quotes.
pub const UPSTREAM_EXCERPT_BYTES: usize = 512;

/// Returns `text` trimmed and cut to at most [`UPSTREAM_EXCERPT_BYTES`] at a character
/// boundary.
///
/// Provider error bodies can echo the request — prompts, tool arguments, file contents — and
/// can be arbitrarily long, so an error message quotes at most this much of one.
///
/// # Example
///
/// ```rust
/// use adk_core::{UPSTREAM_EXCERPT_BYTES, upstream_excerpt};
///
/// let body = "x".repeat(4 * UPSTREAM_EXCERPT_BYTES);
/// assert_eq!(upstream_excerpt(&body).len(), UPSTREAM_EXCERPT_BYTES);
/// assert_eq!(upstream_excerpt("  bad request \n"), "bad request");
/// ```
pub fn upstream_excerpt(text: &str) -> &str {
    let text = text.trim();
    &text[..text.floor_char_boundary(UPSTREAM_EXCERPT_BYTES)]
}

/// Describes a JSON decoding error by its class and position, without the text it quotes.
///
/// A `serde_json` data error quotes the offending value, such as `invalid type: string
/// "..."`, and a provider response carries generated text and tool arguments, so an error
/// message about an undecodable response uses this description instead.
///
/// # Example
///
/// ```rust
/// use adk_core::json_error_summary;
///
/// let error = serde_json::from_str::<u32>(r#""acct-7731""#).unwrap_err();
/// assert_eq!(json_error_summary(&error), "schema error at line 1 column 11");
/// ```
pub fn json_error_summary(error: &serde_json::Error) -> String {
    let class = match error.classify() {
        serde_json::error::Category::Io => "io",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "schema",
        serde_json::error::Category::Eof => "truncated input",
    };
    match error.line() {
        0 => format!("{class} error"),
        line => format!("{class} error at line {line} column {}", error.column()),
    }
}

impl AdkError {
    /// Maps the error category to an appropriate HTTP status code.
    #[allow(unreachable_patterns)]
    pub fn http_status_code(&self) -> u16 {
        match self.category {
            ErrorCategory::InvalidInput => 400,
            ErrorCategory::Unauthorized => 401,
            ErrorCategory::Forbidden => 403,
            ErrorCategory::NotFound => 404,
            ErrorCategory::RateLimited => 429,
            ErrorCategory::Timeout => 408,
            ErrorCategory::Unavailable => 503,
            ErrorCategory::Cancelled => 499,
            ErrorCategory::Internal => 500,
            ErrorCategory::Unsupported => 501,
            ErrorCategory::ResourceExhausted => 429,
            ErrorCategory::Conflict => 409,
            _ => 500,
        }
    }
}

impl AdkError {
    /// Serializes the error as a JSON Problem Details object.
    pub fn to_problem_json(&self) -> Value {
        json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "component": self.component,
                "category": self.category,
                "requestId": self.details.request_id,
                "retryAfter": self.retry.retry_after_ms,
                "upstreamStatusCode": self.details.upstream_status_code,
            }
        })
    }
}

/// Convenience alias used throughout ADK crates.
pub type Result<T> = std::result::Result<T, AdkError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_sets_fields() {
        let err = AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::RateLimited,
            "model.rate_limited",
            "too many requests",
        );
        assert_eq!(err.component, ErrorComponent::Model);
        assert_eq!(err.category, ErrorCategory::RateLimited);
        assert_eq!(err.code, "model.rate_limited");
        assert_eq!(err.message, "too many requests");
        assert!(err.retry.should_retry);
    }

    #[test]
    fn test_display_format() {
        let err = AdkError::new(
            ErrorComponent::Session,
            ErrorCategory::NotFound,
            "session.not_found",
            "session xyz not found",
        );
        assert_eq!(err.to_string(), "session.not_found: session xyz not found");
    }

    #[test]
    fn diagnostics_name_every_detail_but_the_message() {
        let mut err = AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.openai.bad_request",
            "Invalid value: 'acct-7731-secret'",
        )
        .with_upstream_status(400)
        .with_provider("openai")
        .with_request_id("req_123");
        err.details.metadata.insert("provider_error_code".into(), json!("invalid_value"));

        assert_eq!(
            err.diagnostics().to_string(),
            "model.invalid_input (model.openai.bad_request); status 400; provider openai; \
             provider code invalid_value; request id req_123"
        );
    }

    #[test]
    fn diagnostics_omit_upstream_values_that_are_not_identifiers() {
        let mut err =
            AdkError::new(ErrorComponent::Model, ErrorCategory::Internal, "model.x", "boom")
                .with_request_id("req 1 acct-7731-secret")
                .with_provider("open\u{1b}]ai");
        err.details.metadata.insert("provider_error_code".into(), json!("a b"));

        assert_eq!(err.diagnostics().to_string(), "model.internal (model.x)");
    }

    #[test]
    fn upstream_excerpt_trims_and_cuts_at_a_character_boundary() {
        let long = format!("  {}🙂tail", "x".repeat(UPSTREAM_EXCERPT_BYTES - 2));
        assert_eq!(upstream_excerpt(&long), "x".repeat(UPSTREAM_EXCERPT_BYTES - 2));
        assert_eq!(upstream_excerpt(" short \n"), "short");
        assert_eq!(upstream_excerpt(""), "");
    }

    #[test]
    fn json_error_summary_never_quotes_the_input() {
        let data = serde_json::from_str::<u32>(r#""acct-7731-secret""#).unwrap_err();
        assert_eq!(json_error_summary(&data), "schema error at line 1 column 18");
        let syntax = serde_json::from_str::<Value>("{acct-7731-secret").unwrap_err();
        assert_eq!(json_error_summary(&syntax), "syntax error at line 1 column 2");
        let eof = serde_json::from_str::<Value>(r#"{"a": "acct"#).unwrap_err();
        assert_eq!(json_error_summary(&eof), "truncated input error at line 1 column 11");
        let from_value = serde_json::from_value::<u32>(json!("acct-7731-secret")).unwrap_err();
        assert_eq!(json_error_summary(&from_value), "schema error");
    }

    #[test]
    fn test_convenience_not_found() {
        let err = AdkError::not_found(ErrorComponent::Session, "session.not_found", "gone");
        assert_eq!(err.category, ErrorCategory::NotFound);
        assert!(!err.is_retryable());
    }

    #[test]
    fn test_convenience_rate_limited() {
        let err = AdkError::rate_limited(ErrorComponent::Model, "model.rate_limited", "slow down");
        assert!(err.is_retryable());
        assert!(err.is_rate_limited());
    }

    #[test]
    fn test_convenience_unauthorized() {
        let err = AdkError::unauthorized(ErrorComponent::Auth, "auth.unauthorized", "bad token");
        assert!(err.is_unauthorized());
        assert!(!err.is_retryable());
    }

    #[test]
    fn test_convenience_internal() {
        let err = AdkError::internal(ErrorComponent::Agent, "agent.internal", "oops");
        assert_eq!(err.category, ErrorCategory::Internal);
    }

    #[test]
    fn test_convenience_timeout() {
        let err = AdkError::timeout(ErrorComponent::Model, "model.timeout", "timed out");
        assert!(err.is_timeout());
        assert!(err.is_retryable());
    }

    #[test]
    fn test_convenience_unavailable() {
        let err = AdkError::unavailable(ErrorComponent::Model, "model.unavailable", "503");
        assert!(err.is_retryable());
    }

    #[test]
    fn test_backward_compat_agent() {
        let err = AdkError::agent("test error");
        assert!(err.is_agent());
        assert_eq!(err.code, "agent.legacy");
        assert_eq!(err.category, ErrorCategory::Internal);
        assert_eq!(err.to_string(), "agent.internal: test error");
    }

    #[test]
    fn test_backward_compat_model() {
        let err = AdkError::model("model fail");
        assert!(err.is_model());
        assert_eq!(err.code, "model.legacy");
    }

    #[test]
    fn test_backward_compat_tool() {
        let err = AdkError::tool("tool fail");
        assert!(err.is_tool());
        assert_eq!(err.code, "tool.legacy");
    }

    #[test]
    fn test_backward_compat_session() {
        let err = AdkError::session("session fail");
        assert!(err.is_session());
        assert_eq!(err.code, "session.legacy");
    }

    #[test]
    fn test_backward_compat_memory() {
        let err = AdkError::memory("memory fail");
        assert!(err.is_memory());
        assert_eq!(err.code, "memory.legacy");
    }

    #[test]
    fn test_backward_compat_artifact() {
        let err = AdkError::artifact("artifact fail");
        assert!(err.is_artifact());
        assert_eq!(err.code, "artifact.legacy");
    }

    #[test]
    fn test_backward_compat_config() {
        let err = AdkError::config("bad config");
        assert!(err.is_config());
        assert_eq!(err.code, "config.legacy");
        assert_eq!(err.component, ErrorComponent::Server);
        assert_eq!(err.category, ErrorCategory::InvalidInput);
    }

    #[test]
    fn test_backward_compat_codes_end_with_legacy() {
        let errors = [
            AdkError::agent("a"),
            AdkError::model("m"),
            AdkError::tool("t"),
            AdkError::session("s"),
            AdkError::memory("mem"),
            AdkError::config("c"),
            AdkError::artifact("art"),
        ];
        for err in &errors {
            assert!(err.code.ends_with(".legacy"), "code '{}' should end with .legacy", err.code);
        }
    }

    #[test]
    fn test_is_config_false_for_non_config() {
        assert!(!AdkError::agent("not config").is_config());
    }

    #[test]
    fn test_retryable_categories_default_true() {
        for cat in [ErrorCategory::RateLimited, ErrorCategory::Unavailable, ErrorCategory::Timeout]
        {
            let err = AdkError::new(ErrorComponent::Model, cat, "test", "msg");
            assert!(err.is_retryable(), "expected is_retryable() == true for {cat}");
        }
    }

    #[test]
    fn test_retryable_override_to_false() {
        let err =
            AdkError::new(ErrorComponent::Model, ErrorCategory::RateLimited, "m.rl", "overridden")
                .with_retry(RetryHint { should_retry: false, ..Default::default() });
        assert!(!err.is_retryable());
    }

    #[test]
    fn test_non_retryable_categories_default_false() {
        for cat in [
            ErrorCategory::InvalidInput,
            ErrorCategory::Unauthorized,
            ErrorCategory::Forbidden,
            ErrorCategory::NotFound,
            ErrorCategory::Cancelled,
            ErrorCategory::Internal,
            ErrorCategory::Unsupported,
            ErrorCategory::ResourceExhausted,
            ErrorCategory::Conflict,
        ] {
            let err = AdkError::new(ErrorComponent::Model, cat, "test", "msg");
            assert!(!err.is_retryable(), "expected is_retryable() == false for {cat}");
        }
    }

    #[test]
    fn test_http_status_code_mapping() {
        let cases = [
            (ErrorCategory::InvalidInput, 400),
            (ErrorCategory::Unauthorized, 401),
            (ErrorCategory::Forbidden, 403),
            (ErrorCategory::NotFound, 404),
            (ErrorCategory::RateLimited, 429),
            (ErrorCategory::Timeout, 408),
            (ErrorCategory::Unavailable, 503),
            (ErrorCategory::Cancelled, 499),
            (ErrorCategory::Internal, 500),
            (ErrorCategory::Unsupported, 501),
            (ErrorCategory::ResourceExhausted, 429),
            (ErrorCategory::Conflict, 409),
        ];
        for (cat, expected) in &cases {
            let err = AdkError::new(ErrorComponent::Server, *cat, "test", "msg");
            assert_eq!(err.http_status_code(), *expected, "wrong status for {cat}");
        }
    }

    #[test]
    fn test_source_returns_some_when_set() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let err = AdkError::new(ErrorComponent::Session, ErrorCategory::NotFound, "s.f", "missing")
            .with_source(io_err);
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn test_source_returns_none_when_not_set() {
        assert!(std::error::Error::source(&AdkError::agent("no source")).is_none());
    }

    #[test]
    fn test_retry_hint_for_category() {
        assert!(RetryHint::for_category(ErrorCategory::RateLimited).should_retry);
        assert!(RetryHint::for_category(ErrorCategory::Unavailable).should_retry);
        assert!(RetryHint::for_category(ErrorCategory::Timeout).should_retry);
        assert!(!RetryHint::for_category(ErrorCategory::Internal).should_retry);
        assert!(!RetryHint::for_category(ErrorCategory::NotFound).should_retry);
    }

    #[test]
    fn test_retry_hint_with_retry_after() {
        let hint = RetryHint::default().with_retry_after(Duration::from_secs(5));
        assert_eq!(hint.retry_after_ms, Some(5000));
        assert_eq!(hint.retry_after(), Some(Duration::from_secs(5)));
    }

    #[test]
    fn test_to_problem_json() {
        let err = AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::RateLimited,
            "model.rate_limited",
            "slow down",
        )
        .with_request_id("req-123")
        .with_upstream_status(429);
        let j = err.to_problem_json();
        let o = &j["error"];
        assert_eq!(o["code"], "model.rate_limited");
        assert_eq!(o["message"], "slow down");
        assert_eq!(o["component"], "model");
        assert_eq!(o["category"], "rate_limited");
        assert_eq!(o["requestId"], "req-123");
        assert_eq!(o["upstreamStatusCode"], 429);
    }

    #[test]
    fn test_conflict_category() {
        let err = AdkError::new(
            ErrorComponent::Agent,
            ErrorCategory::Conflict,
            "run_store.stale_epoch",
            "stale",
        );
        assert!(err.is_conflict());
        assert!(!err.is_retryable());
        assert_eq!(err.http_status_code(), 409);
        assert_eq!(ErrorCategory::Conflict.to_string(), "conflict");
        assert_eq!(err.to_problem_json()["error"]["category"], "conflict");
    }

    #[test]
    fn a_policy_stop_is_a_final_forbidden_model_error_carrying_the_policy() {
        let err = AdkError::policy_stop(
            "openai",
            "misalignment_policy_violation",
            "stopped under the misalignment policy",
        )
        .with_upstream_status(403)
        .with_request_id("req_123");

        assert_eq!(
            (
                err.component,
                err.category,
                err.code,
                err.message.as_str(),
                err.retry.should_retry,
                err.details.provider.as_deref(),
                err.details.upstream_status_code,
                err.details.metadata.clone(),
            ),
            (
                ErrorComponent::Model,
                ErrorCategory::Forbidden,
                "model.policy_stop",
                "stopped under the misalignment policy",
                false,
                Some("openai"),
                Some(403),
                HashMap::from([("policy".to_string(), json!("misalignment_policy_violation"))]),
            )
        );
        assert!(err.is_policy_stop());
        assert!(!err.is_retryable());
        assert_eq!(err.http_status_code(), 403);
        assert_eq!(err.to_problem_json()["error"]["code"], "model.policy_stop");
        assert_eq!(
            err.diagnostics().to_string(),
            "model.forbidden (model.policy_stop); status 403; provider openai; request id req_123"
        );
    }

    #[test]
    fn a_policy_stop_is_never_retryable_whatever_its_hint_or_category() {
        let overridden =
            AdkError::policy_stop("openai", "cyber_policy", "stopped").with_retry(RetryHint {
                should_retry: true,
                retry_after_ms: Some(1),
                max_attempts: None,
            });
        assert!(!overridden.is_retryable());

        // The code alone marks a policy stop, so one built by hand in a retryable category
        // stays final.
        for category in
            [ErrorCategory::RateLimited, ErrorCategory::Unavailable, ErrorCategory::Timeout]
        {
            for component in [ErrorComponent::Model, ErrorComponent::Realtime] {
                let err = AdkError::new(component, category, AdkError::POLICY_STOP_CODE, "stopped");
                assert!(err.is_policy_stop(), "{component} {category}");
                assert!(!err.is_retryable(), "{component} {category}");
            }
        }
    }

    #[test]
    fn other_forbidden_errors_are_not_policy_stops() {
        for err in [
            AdkError::new(ErrorComponent::Model, ErrorCategory::Forbidden, "model.refusal", "no"),
            AdkError::new(ErrorComponent::Auth, ErrorCategory::Forbidden, "auth.forbidden", "no"),
            AdkError::model("policy_stop"),
        ] {
            assert!(!err.is_policy_stop(), "{}", err.code);
        }
    }

    #[test]
    fn test_to_problem_json_null_optionals() {
        let j = AdkError::agent("simple").to_problem_json();
        let o = &j["error"];
        assert!(o["requestId"].is_null());
        assert!(o["retryAfter"].is_null());
        assert!(o["upstreamStatusCode"].is_null());
    }

    #[test]
    fn test_builder_chaining() {
        let err = AdkError::new(ErrorComponent::Model, ErrorCategory::Unavailable, "m.u", "down")
            .with_provider("openai")
            .with_request_id("req-456")
            .with_upstream_status(503)
            .with_retry(RetryHint {
                should_retry: true,
                retry_after_ms: Some(1000),
                max_attempts: Some(3),
            });
        assert_eq!(err.details.provider.as_deref(), Some("openai"));
        assert_eq!(err.details.request_id.as_deref(), Some("req-456"));
        assert_eq!(err.details.upstream_status_code, Some(503));
        assert!(err.is_retryable());
        assert_eq!(err.retry.retry_after_ms, Some(1000));
        assert_eq!(err.retry.max_attempts, Some(3));
    }

    #[test]
    fn test_error_component_display() {
        assert_eq!(ErrorComponent::Agent.to_string(), "agent");
        assert_eq!(ErrorComponent::Model.to_string(), "model");
        assert_eq!(ErrorComponent::Graph.to_string(), "graph");
        assert_eq!(ErrorComponent::Realtime.to_string(), "realtime");
        assert_eq!(ErrorComponent::Deploy.to_string(), "deploy");
    }

    #[test]
    fn test_error_category_display() {
        assert_eq!(ErrorCategory::InvalidInput.to_string(), "invalid_input");
        assert_eq!(ErrorCategory::RateLimited.to_string(), "rate_limited");
        assert_eq!(ErrorCategory::NotFound.to_string(), "not_found");
        assert_eq!(ErrorCategory::Internal.to_string(), "internal");
    }

    #[test]
    #[allow(clippy::unnecessary_literal_unwrap)]
    fn test_result_type() {
        let ok: Result<i32> = Ok(42);
        assert_eq!(ok.unwrap(), 42);
        let err: Result<i32> = Err(AdkError::config("invalid"));
        assert!(err.is_err());
    }

    #[test]
    fn test_with_details() {
        let d = ErrorDetails {
            upstream_status_code: Some(502),
            request_id: Some("abc".into()),
            provider: Some("gemini".into()),
            metadata: HashMap::new(),
        };
        let err = AdkError::agent("test").with_details(d);
        assert_eq!(err.details.upstream_status_code, Some(502));
        assert_eq!(err.details.request_id.as_deref(), Some("abc"));
        assert_eq!(err.details.provider.as_deref(), Some("gemini"));
    }

    #[test]
    fn test_debug_impl() {
        let s = format!("{:?}", AdkError::agent("debug test"));
        assert!(s.contains("AdkError"));
        assert!(s.contains("agent.legacy"));
    }

    #[test]
    fn test_send_sync() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}
        assert_send::<AdkError>();
        assert_sync::<AdkError>();
    }
}
