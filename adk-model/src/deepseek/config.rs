//! Configuration types for DeepSeek provider.
//!
//! Supports the current DeepSeek models (`deepseek-flash`, `deepseek-v4-pro`).
//! `deepseek-chat` and `deepseek-reasoner` were retired on 2026-07-24. The
//! `deepseek-v4-flash` and `deepseek-v4-flash-vision-exp` models were retired on 2026-09-10;
//! their names are still accepted and served by `deepseek-flash`.

use serde::{Deserialize, Serialize};

/// Default DeepSeek API base URL.
pub const DEEPSEEK_API_BASE: &str = "https://api.deepseek.com";

/// DeepSeek beta API base URL (for FIM completion, prefix completion, strict tool mode).
pub const DEEPSEEK_BETA_API_BASE: &str = "https://api.deepseek.com/beta";

/// DeepSeek Anthropic-compatible API base URL.
pub const DEEPSEEK_ANTHROPIC_API_BASE: &str = "https://api.deepseek.com/anthropic";

/// Thinking mode toggle for DeepSeek V4 models.
///
/// V4 models default to thinking enabled. Use `Disabled` to explicitly turn it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingMode {
    /// Enable chain-of-thought reasoning before the final answer.
    Enabled,
    /// Disable thinking mode (no reasoning output).
    Disabled,
}

/// Reasoning effort level for thinking mode, as [`DeepSeekConfig::reasoning_effort`] sets it.
///
/// Controls how much computation the model spends on chain-of-thought reasoning. With no
/// effort set, the API reasons at `high`.
///
/// DeepSeek's levels are `none`, `low`, `high` and `max`; the API also accepts `minimal` as
/// `low`, `medium` and `xhigh` as `high`, and `ultra` as `max`. This enum offers `High` and
/// `Max`; [`DeepSeekEffort`] with [`DeepSeekClient::with_effort`](super::DeepSeekClient::with_effort)
/// offers every level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    /// Standard reasoning depth (the API's default).
    High,
    /// Maximum reasoning depth.
    Max,
}

impl std::fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::High => write!(f, "high"),
            Self::Max => write!(f, "max"),
        }
    }
}

/// Reasoning effort on DeepSeek's own scale: `none`, `low`, `high` and `max`.
///
/// `None` turns thinking off; every other level turns it on at that depth.
/// [`DeepSeekClient::with_effort`](super::DeepSeekClient::with_effort) sets it for every call
/// of a client, and a request's neutral effort (`adk_core::RequestOptions::effort`, else
/// `GenerateContentConfig::effort`) maps onto it for one call.
///
/// # Example
///
/// ```
/// use adk_model::deepseek::{DeepSeekEffort, ReasoningEffort};
///
/// assert_eq!(DeepSeekEffort::Low.as_str(), "low");
/// assert_eq!(DeepSeekEffort::from(ReasoningEffort::Max), DeepSeekEffort::Max);
/// assert_eq!(serde_json::to_value(DeepSeekEffort::None).unwrap(), "none");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum DeepSeekEffort {
    /// No reasoning: thinking is turned off.
    None,
    /// Light reasoning.
    Low,
    /// Standard reasoning depth (the API's default).
    High,
    /// Maximum reasoning depth.
    Max,
}

impl DeepSeekEffort {
    /// The level's name as the API spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

impl std::fmt::Display for DeepSeekEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<ReasoningEffort> for DeepSeekEffort {
    fn from(effort: ReasoningEffort) -> Self {
        match effort {
            ReasoningEffort::High => Self::High,
            ReasoningEffort::Max => Self::Max,
        }
    }
}

/// Level of DeepSeek's `safety_check` risk control.
///
/// `High` reviews the input, the output and images. A blocked reply finishes with
/// `FinishReason::Safety` and DeepSeek's `refusal` text in `LlmResponse::error_message`; a
/// blocked input fails with HTTP 400 `Content Exists Risk`. DeepSeek asks public-facing
/// applications to turn it on. With a safety check, `temperature` and `top_p` are ignored.
///
/// # Example
///
/// ```
/// use adk_model::deepseek::DeepSeekSafety;
///
/// assert_eq!(DeepSeekSafety::High.as_str(), "high");
/// assert_eq!(serde_json::to_value(DeepSeekSafety::Low).unwrap(), "low");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum DeepSeekSafety {
    /// The lighter review.
    Low,
    /// Review of the input, the output and images.
    High,
}

impl DeepSeekSafety {
    /// The level's name as the API spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::High => "high",
        }
    }
}

/// Configuration for DeepSeek API.
///
/// # V4 Models
///
/// ```rust,ignore
/// use adk_model::deepseek::DeepSeekConfig;
///
/// // V4 Pro (strongest reasoning)
/// let pro = DeepSeekConfig::v4_pro("api-key");
///
/// // V4 Flash (fast, cost-efficient)
/// let flash = DeepSeekConfig::v4_flash("api-key");
///
/// // V4 Pro with max reasoning effort
/// let pro_max = DeepSeekConfig::v4_pro("api-key")
///     .with_reasoning_effort(ReasoningEffort::Max);
/// ```
///
/// The API key is redacted from `Debug` output and omitted when serializing.
#[derive(Clone, Serialize, Deserialize)]
pub struct DeepSeekConfig {
    /// DeepSeek API key. Never serialized; deserializing a config without it
    /// yields an empty key.
    #[serde(skip_serializing, default)]
    pub api_key: String,
    /// Model name (e.g., `"deepseek-flash"`, `"deepseek-v4-pro"`).
    pub model: String,
    /// Optional custom base URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Thinking mode toggle. `None` = server default (enabled for V4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingMode>,
    /// Reasoning effort level. `None` = server default (`high`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Maximum tokens for output, thinking tokens included. `None` keeps the server's
    /// default: 8K tokens without thinking, 64K with thinking, 128K at effort `max`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Enable beta features (prefix completion, FIM, strict tool mode).
    /// When true, uses `https://api.deepseek.com/beta` as base URL.
    #[serde(default)]
    pub beta: bool,
    /// Enable strict tool mode (beta). When true, tool definitions include
    /// `"strict": true` and the model strictly follows the JSON schema.
    #[serde(default)]
    pub strict_tools: bool,

    // --- Backward compatibility ---
    /// Legacy field: `true` maps to `thinking: Some(Enabled)`.
    /// Prefer using `thinking` directly for new code.
    #[serde(default)]
    pub thinking_enabled: bool,
}

impl std::fmt::Debug for DeepSeekConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeepSeekConfig")
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("thinking", &self.thinking)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("max_tokens", &self.max_tokens)
            .field("beta", &self.beta)
            .field("strict_tools", &self.strict_tools)
            .field("thinking_enabled", &self.thinking_enabled)
            .finish()
    }
}

impl Default for DeepSeekConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            model: crate::catalog::DEEPSEEK_DEFAULT.to_string(),
            base_url: None,
            thinking: None,
            reasoning_effort: None,
            max_tokens: None,
            beta: false,
            strict_tools: false,
            thinking_enabled: false,
        }
    }
}

impl DeepSeekConfig {
    /// Create a new DeepSeek config with the given API key and model.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self { api_key: api_key.into(), model: model.into(), ..Default::default() }
    }

    // --- V4 model constructors ---

    /// Create a config for `deepseek-v4-pro` (strongest reasoning, thinking enabled).
    ///
    /// No output cap is set: `max_tokens` counts thinking tokens, so the server's default
    /// leaves room for the answer after long reasoning.
    pub fn v4_pro(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: "deepseek-v4-pro".to_string(),
            thinking: Some(ThinkingMode::Enabled),
            reasoning_effort: Some(ReasoningEffort::High),
            ..Default::default()
        }
    }

    /// Create a config for `deepseek-flash` (fast, cost-efficient, vision-capable).
    pub fn v4_flash(api_key: impl Into<String>) -> Self {
        Self { api_key: api_key.into(), model: "deepseek-flash".to_string(), ..Default::default() }
    }

    // --- Named-role constructors ---

    /// Create a config for DeepSeek's balanced chat model.
    ///
    /// Resolves to [`crate::catalog::DEEPSEEK_DEFAULT`]. Previously this selected
    /// `deepseek-chat`, which DeepSeek retired on 2026-07-24.
    pub fn chat(api_key: impl Into<String>) -> Self {
        Self::new(api_key, crate::catalog::DEEPSEEK_DEFAULT)
    }

    /// Create a config for DeepSeek's reasoning-oriented model with thinking enabled.
    ///
    /// Resolves to `deepseek-v4-pro`. Previously this selected
    /// `deepseek-reasoner`, which DeepSeek retired on 2026-07-24. Thinking is a
    /// per-request mode on the V4 models rather than a separate model. No output cap is set,
    /// as for [`v4_pro`](Self::v4_pro).
    pub fn reasoner(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: "deepseek-v4-pro".to_string(),
            thinking: Some(ThinkingMode::Enabled),
            thinking_enabled: true,
            ..Default::default()
        }
    }

    // --- Builder methods ---

    /// Set thinking mode explicitly.
    ///
    /// When set to `Disabled`, `reasoning_effort` is cleared, since the API ignores an effort
    /// while thinking is disabled.
    pub fn with_thinking_mode(mut self, mode: ThinkingMode) -> Self {
        self.thinking = Some(mode);
        if mode == ThinkingMode::Enabled {
            self.thinking_enabled = true;
        } else {
            self.thinking_enabled = false;
            self.reasoning_effort = None;
        }
        self
    }

    /// Enable or disable thinking mode (legacy API, prefer `with_thinking_mode`).
    pub fn with_thinking(mut self, enabled: bool) -> Self {
        self.thinking_enabled = enabled;
        self.thinking = Some(if enabled { ThinkingMode::Enabled } else { ThinkingMode::Disabled });
        if !enabled {
            self.reasoning_effort = None;
        }
        self
    }

    /// Set reasoning effort level for thinking mode.
    pub fn with_reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Set max tokens for output. The cap counts thinking tokens too, so a low cap can end
    /// a thinking turn with `FinishReason::MaxTokens` before any answer.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Set custom base URL.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Enable beta features (prefix completion, FIM, strict tool mode).
    pub fn with_beta(mut self) -> Self {
        self.beta = true;
        self
    }

    /// Enable strict tool mode (beta feature).
    /// Tool definitions will include `"strict": true` and the model will
    /// strictly follow the JSON schema for tool call arguments.
    pub fn with_strict_tools(mut self) -> Self {
        self.strict_tools = true;
        self.beta = true; // strict tools require beta
        self
    }

    /// Get the effective base URL.
    pub fn effective_base_url(&self) -> &str {
        if let Some(ref url) = self.base_url {
            return url;
        }
        if self.beta {
            return DEEPSEEK_BETA_API_BASE;
        }
        DEEPSEEK_API_BASE
    }

    /// Whether this config turns thinking on explicitly.
    ///
    /// A config that sets no thinking mode returns the legacy `thinking_enabled` flag, though
    /// the API then thinks by default; the client streams that reasoning as it arrives.
    pub fn is_thinking_enabled(&self) -> bool {
        match self.thinking {
            Some(ThinkingMode::Enabled) => true,
            Some(ThinkingMode::Disabled) => false,
            None => self.thinking_enabled, // legacy fallback
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_model_is_v4_flash() {
        let config = DeepSeekConfig::default();
        assert_eq!(config.model, "deepseek-flash");
    }

    #[test]
    fn test_v4_pro_constructor() {
        let config = DeepSeekConfig::v4_pro("key");
        assert_eq!(config.model, "deepseek-v4-pro");
        assert_eq!(config.thinking, Some(ThinkingMode::Enabled));
        assert_eq!(config.reasoning_effort, Some(ReasoningEffort::High));
        assert!(config.is_thinking_enabled());
    }

    #[test]
    fn thinking_constructors_keep_the_server_output_cap() {
        // `max_tokens` counts thinking tokens, so a fixed 8,192 cap cut long reasoning off
        // before any answer.
        for config in [DeepSeekConfig::v4_pro("key"), DeepSeekConfig::reasoner("key")] {
            assert_eq!(config.max_tokens, None, "{}", config.model);
        }
    }

    #[test]
    fn deepseek_effort_names_every_api_level() {
        let levels =
            [DeepSeekEffort::None, DeepSeekEffort::Low, DeepSeekEffort::High, DeepSeekEffort::Max];
        let names: Vec<String> = levels.iter().map(ToString::to_string).collect();
        assert_eq!(names, ["none", "low", "high", "max"]);
        for level in levels {
            assert_eq!(serde_json::to_value(level).unwrap(), level.as_str());
        }
        assert_eq!(DeepSeekEffort::from(ReasoningEffort::High), DeepSeekEffort::High);
        assert_eq!(DeepSeekEffort::from(ReasoningEffort::Max), DeepSeekEffort::Max);
    }

    #[test]
    fn test_v4_flash_constructor() {
        let config = DeepSeekConfig::v4_flash("key");
        assert_eq!(config.model, "deepseek-flash");
        assert!(config.thinking.is_none());
    }

    #[test]
    fn test_legacy_chat_constructor() {
        let config = DeepSeekConfig::chat("key");
        assert_eq!(config.model, crate::catalog::DEEPSEEK_DEFAULT);
        assert!(!config.is_thinking_enabled());
    }

    #[test]
    fn test_legacy_reasoner_constructor() {
        let config = DeepSeekConfig::reasoner("key");
        assert_eq!(config.model, "deepseek-v4-pro");
        assert!(config.is_thinking_enabled());
    }

    #[test]
    fn test_with_reasoning_effort() {
        let config = DeepSeekConfig::v4_pro("key").with_reasoning_effort(ReasoningEffort::Max);
        assert_eq!(config.reasoning_effort, Some(ReasoningEffort::Max));
    }

    #[test]
    fn test_with_thinking_mode_disabled() {
        let config = DeepSeekConfig::v4_pro("key").with_thinking_mode(ThinkingMode::Disabled);
        assert!(!config.is_thinking_enabled());
    }

    #[test]
    fn test_beta_base_url() {
        let config = DeepSeekConfig::v4_pro("key").with_beta();
        assert_eq!(config.effective_base_url(), DEEPSEEK_BETA_API_BASE);
    }

    #[test]
    fn test_strict_tools_enables_beta() {
        let config = DeepSeekConfig::v4_pro("key").with_strict_tools();
        assert!(config.beta);
        assert!(config.strict_tools);
        assert_eq!(config.effective_base_url(), DEEPSEEK_BETA_API_BASE);
    }

    #[test]
    fn test_custom_base_url_overrides_beta() {
        let config =
            DeepSeekConfig::v4_pro("key").with_beta().with_base_url("https://custom.api.com");
        assert_eq!(config.effective_base_url(), "https://custom.api.com");
    }

    #[test]
    fn test_legacy_with_thinking_true() {
        let config = DeepSeekConfig::chat("key").with_thinking(true);
        assert!(config.is_thinking_enabled());
        assert_eq!(config.thinking, Some(ThinkingMode::Enabled));
    }

    #[test]
    fn test_legacy_with_thinking_false() {
        let config = DeepSeekConfig::reasoner("key").with_thinking(false);
        assert!(!config.is_thinking_enabled());
        assert_eq!(config.thinking, Some(ThinkingMode::Disabled));
    }

    #[test]
    fn test_reasoning_effort_display() {
        assert_eq!(ReasoningEffort::High.to_string(), "high");
        assert_eq!(ReasoningEffort::Max.to_string(), "max");
    }
}
