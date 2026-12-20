//! Configuration types for OpenAI providers.

use serde::{Deserialize, Serialize};

/// Reasoning effort level for OpenAI reasoning models (e.g., o1, o3).
///
/// Controls how much reasoning effort the model applies. Maps directly to
/// the OpenAI `reasoning_effort` API field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    /// Minimal reasoning — fastest, cheapest.
    Low,
    /// Balanced reasoning (default for most reasoning models).
    Medium,
    /// Maximum reasoning — most thorough but slowest.
    High,
}

/// Complete reasoning-effort vocabulary supported across OpenAI model generations.
///
/// This additive type preserves the original exhaustive [`ReasoningEffort`] enum while
/// exposing the `none`, `minimal`, `xhigh`, and `max` values used by newer models.
/// GPT-5.6 supports every value except `minimal` through the Responses API;
/// Chat Completions supports up to `xhigh`. Older GPT-5 models may support
/// `minimal` but not `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenAIReasoningEffort {
    /// Disable reasoning for the lowest latency.
    None,
    /// Use minimal reasoning on models that retain the legacy setting.
    Minimal,
    /// Use low reasoning effort.
    Low,
    /// Use balanced reasoning effort.
    Medium,
    /// Use high reasoning effort.
    High,
    /// Use extra-high reasoning effort.
    XHigh,
    /// Use maximum reasoning effort on models that support it through Responses.
    Max,
}

/// The harness effort levels (spec 3.1 §7.23) as `reasoning_effort` values.
///
/// # Example
///
/// ```rust
/// use adk_model::openai::ReasoningEffort;
///
/// assert_eq!(ReasoningEffort::from(adk_core::Effort::Low), ReasoningEffort::Low);
/// ```
impl From<adk_core::Effort> for ReasoningEffort {
    fn from(effort: adk_core::Effort) -> Self {
        match effort {
            adk_core::Effort::Low => Self::Low,
            adk_core::Effort::Medium => Self::Medium,
            adk_core::Effort::High => Self::High,
        }
    }
}

/// The harness effort levels (spec 3.1 §7.23); `None`, `Minimal`, `XHigh` and `Max` stay
/// reachable only through the client's own configuration.
impl From<adk_core::Effort> for OpenAIReasoningEffort {
    fn from(effort: adk_core::Effort) -> Self {
        ReasoningEffort::from(effort).into()
    }
}

impl From<ReasoningEffort> for OpenAIReasoningEffort {
    fn from(value: ReasoningEffort) -> Self {
        match value {
            ReasoningEffort::Low => Self::Low,
            ReasoningEffort::Medium => Self::Medium,
            ReasoningEffort::High => Self::High,
        }
    }
}

/// Whether `model` is a reasoning model that takes `reasoning_effort` (spec 3.1 §7.23): the
/// o-series, GPT-OSS, and GPT-5 and later except their `-chat` variants.
pub(crate) fn takes_reasoning_effort(model: &str) -> bool {
    let model = model.strip_prefix("ft:").unwrap_or(model);
    let model = model.rsplit('/').next().unwrap_or(model);
    if model.starts_with("gpt-oss") {
        return true;
    }
    if let Some(rest) = model.strip_prefix('o') {
        return rest.starts_with(|c: char| c.is_ascii_digit());
    }
    let Some(version) = model.strip_prefix("gpt-") else {
        return false;
    };
    let major_end = version.find(|c: char| !c.is_ascii_digit()).unwrap_or(version.len());
    version[..major_end].parse::<u32>().is_ok_and(|major| major >= 5) && !model.contains("-chat")
}

/// The reasoning effort of one request (spec 3.1 §7.23, §10 C4): the request's `effort` wins
/// over the client's `configured` level for this call when the model takes one — a reasoning
/// model, or any model whose client was configured with an effort — and is logged and
/// ignored otherwise.
pub(crate) fn request_reasoning_effort(
    model: &str,
    configured: Option<OpenAIReasoningEffort>,
    request: &adk_core::LlmRequest,
) -> Option<OpenAIReasoningEffort> {
    let Some(level) = request.config.as_ref().and_then(|config| config.effort) else {
        return configured;
    };
    if configured.is_some() || takes_reasoning_effort(model) {
        return Some(level.into());
    }
    tracing::debug!(
        model.name = model,
        effort = %level,
        "model takes no reasoning effort; the request's effort is ignored"
    );
    configured
}

/// Configuration for OpenAI API.
///
/// The API key is redacted from `Debug` output and omitted when serializing.
#[derive(Clone, Serialize, Deserialize)]
pub struct OpenAIConfig {
    /// OpenAI API key. Never serialized; deserializing a config without it
    /// yields an empty key.
    #[serde(skip_serializing, default)]
    pub api_key: String,
    /// Model name (e.g., "gpt-6.1-sol", "gpt-5.6-sol").
    pub model: String,
    /// Optional organization ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
    /// Optional project ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional custom base URL for OpenAI-compatible APIs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Reasoning effort for OpenAI reasoning models (o1, o3, etc.).
    ///
    /// When set, the `reasoning_effort` field is included in the API request.
    /// Only applicable to reasoning-capable models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl std::fmt::Debug for OpenAIConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAIConfig")
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("organization_id", &self.organization_id)
            .field("project_id", &self.project_id)
            .field("base_url", &self.base_url)
            .field("reasoning_effort", &self.reasoning_effort)
            .finish()
    }
}

impl Default for OpenAIConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            model: crate::catalog::OPENAI_DEFAULT.to_string(),
            organization_id: None,
            project_id: None,
            base_url: None,
            reasoning_effort: None,
        }
    }
}

impl OpenAIConfig {
    /// Create a new OpenAI config with the given API key and model.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self { api_key: api_key.into(), model: model.into(), ..Default::default() }
    }

    /// Create a config for an OpenAI-compatible API (e.g., Ollama, vLLM).
    pub fn compatible(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            api_key: api_key.into(),
            model: model.into(),
            base_url: Some(base_url.into()),
            ..Default::default()
        }
    }

    /// Set the organization ID.
    pub fn with_organization(mut self, org_id: impl Into<String>) -> Self {
        self.organization_id = Some(org_id.into());
        self
    }

    /// Set the project ID.
    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    /// Set the reasoning effort for reasoning models (o1, o3, etc.).
    pub fn with_reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }
}

/// Configuration for Azure OpenAI Service.
///
/// The API key is redacted from `Debug` output and omitted when serializing.
#[derive(Clone, Serialize, Deserialize)]
pub struct AzureConfig {
    /// Azure OpenAI API key. Never serialized; deserializing a config without
    /// it yields an empty key.
    #[serde(skip_serializing, default)]
    pub api_key: String,
    /// Azure resource endpoint (e.g., `https://my-resource.openai.azure.com`).
    pub api_base: String,
    /// API version (e.g., "2024-02-15-preview").
    pub api_version: String,
    /// Deployment name/ID.
    pub deployment_id: String,
}

impl std::fmt::Debug for AzureConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureConfig")
            .field("api_key", &"[REDACTED]")
            .field("api_base", &self.api_base)
            .field("api_version", &self.api_version)
            .field("deployment_id", &self.deployment_id)
            .finish()
    }
}

impl AzureConfig {
    /// Create a new Azure OpenAI config.
    pub fn new(
        api_key: impl Into<String>,
        api_base: impl Into<String>,
        api_version: impl Into<String>,
        deployment_id: impl Into<String>,
    ) -> Self {
        Self {
            api_key: api_key.into(),
            api_base: api_base.into(),
            api_version: api_version.into(),
            deployment_id: deployment_id.into(),
        }
    }
}

/// Service tier for processing priority.
///
/// Controls the processing priority for API requests. Priority tier
/// provides lower latency and more consistent token generation speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceTier {
    /// Automatic tier selection (default behavior).
    Auto,
    /// Priority processing for lower latency.
    Priority,
}

/// Prompt cache retention duration.
///
/// Controls how long prompt prefixes are cached for repeated requests.
/// Caching reduces costs for requests that share the same prompt prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptCacheRetention {
    /// In-memory cache (shortest retention, lowest cost).
    InMemory,
    /// 24-hour cache retention.
    #[serde(rename = "24h")]
    TwentyFourHours,
}

/// Reasoning summary mode for the Responses API.
///
/// Controls whether and how the model generates a summary of its internal
/// reasoning process. Only applicable to o-series reasoning models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningSummary {
    /// Let the model decide whether to include a summary.
    Auto,
    /// Include a brief summary of the reasoning.
    Concise,
    /// Include a thorough summary of the reasoning.
    Detailed,
}

/// Configuration for the OpenAI Responses API client.
///
/// # Example
///
/// ```rust,ignore
/// use adk_model::openai::{OpenAIResponsesConfig, ReasoningEffort, ReasoningSummary};
///
/// let config = OpenAIResponsesConfig::new("sk-...", "gpt-6.2-sol")
///     .with_reasoning_effort(ReasoningEffort::High)
///     .with_reasoning_summary(ReasoningSummary::Concise);
/// ```
///
/// The API key is redacted from `Debug` output and omitted when serializing.
#[derive(Clone, Serialize, Deserialize)]
pub struct OpenAIResponsesConfig {
    /// OpenAI API key. Never serialized; deserializing a config without it
    /// yields an empty key.
    #[serde(skip_serializing, default)]
    pub api_key: String,
    /// Model name (e.g., "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna").
    pub model: String,
    /// Optional organization ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
    /// Optional project ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional custom base URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Reasoning effort for o-series models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Reasoning summary mode for o-series models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_summary: Option<ReasoningSummary>,
    /// Default service tier for processing priority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTier>,
    /// Default prompt cache retention policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_retention: Option<PromptCacheRetention>,
    /// Enable Open Responses mode for third-party compatibility.
    ///
    /// When enabled, relaxes strict OpenAI field validation to support
    /// Open Responses-compatible endpoints (LM Studio, Ollama, vLLM).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_responses_mode: Option<bool>,
}

impl std::fmt::Debug for OpenAIResponsesConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAIResponsesConfig")
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("organization_id", &self.organization_id)
            .field("project_id", &self.project_id)
            .field("base_url", &self.base_url)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("reasoning_summary", &self.reasoning_summary)
            .field("service_tier", &self.service_tier)
            .field("prompt_cache_retention", &self.prompt_cache_retention)
            .field("open_responses_mode", &self.open_responses_mode)
            .finish()
    }
}

impl OpenAIResponsesConfig {
    /// Create a new Responses API config with the given API key and model.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: model.into(),
            organization_id: None,
            project_id: None,
            base_url: None,
            reasoning_effort: None,
            reasoning_summary: None,
            service_tier: None,
            prompt_cache_retention: None,
            open_responses_mode: None,
        }
    }

    /// Set the organization ID.
    #[must_use]
    pub fn with_organization(mut self, org_id: impl Into<String>) -> Self {
        self.organization_id = Some(org_id.into());
        self
    }

    /// Set the project ID.
    #[must_use]
    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    /// Set the base URL.
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set the reasoning effort for o-series models.
    #[must_use]
    pub fn with_reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Set the reasoning summary mode for o-series models.
    #[must_use]
    pub fn with_reasoning_summary(mut self, summary: ReasoningSummary) -> Self {
        self.reasoning_summary = Some(summary);
        self
    }

    /// Set the default service tier for processing priority.
    ///
    /// Priority tier provides lower latency and more consistent token generation.
    #[must_use]
    pub fn with_service_tier(mut self, tier: ServiceTier) -> Self {
        self.service_tier = Some(tier);
        self
    }

    /// Set the default prompt cache retention policy.
    ///
    /// Controls how long prompt prefixes are cached for cost optimization.
    #[must_use]
    pub fn with_prompt_cache_retention(mut self, retention: PromptCacheRetention) -> Self {
        self.prompt_cache_retention = Some(retention);
        self
    }

    /// Enable or disable Open Responses mode.
    ///
    /// When enabled, relaxes strict OpenAI field validation for compatibility
    /// with third-party Open Responses-compatible endpoints.
    #[must_use]
    pub fn with_open_responses_mode(mut self, enabled: bool) -> Self {
        self.open_responses_mode = Some(enabled);
        self
    }
}

#[cfg(test)]
mod effort_tests {
    use super::{OpenAIReasoningEffort, ReasoningEffort};

    #[test]
    fn reasoning_models_take_a_reasoning_effort() {
        for model in
            ["gpt-5.6-terra", "gpt-5", "o3", "o4-mini", "openai/gpt-oss-120b", "ft:gpt-5:org"]
        {
            assert!(super::takes_reasoning_effort(model), "{model}");
        }
        for model in ["gpt-4.1", "gpt-4o-mini", "gpt-5-chat-latest", "omni-moderation", "llama-4"] {
            assert!(!super::takes_reasoning_effort(model), "{model}");
        }
    }

    /// The harness levels map to their namesakes on both effort vocabularies.
    #[test]
    fn every_harness_effort_maps_to_its_namesake() {
        for (core, provider) in [
            (adk_core::Effort::Low, ReasoningEffort::Low),
            (adk_core::Effort::Medium, ReasoningEffort::Medium),
            (adk_core::Effort::High, ReasoningEffort::High),
        ] {
            assert_eq!(ReasoningEffort::from(core), provider);
            assert_eq!(OpenAIReasoningEffort::from(core), OpenAIReasoningEffort::from(provider));
        }
    }
}
