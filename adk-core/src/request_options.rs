//! Provider-neutral per-request options (spec 3.8 §7.2).
//!
//! [`RequestOptions`] names the controls current models share — an open effort scale, tool
//! choice, service tier, prompt caching, end-user identity, compaction and a per-request model
//! override — once, for every provider. They travel in
//! `GenerateContentConfig::extensions["adk"]`, so a 3.0 request type carries them unchanged.
//!
//! | Rule | Behaviour |
//! |------|-----------|
//! | Precedence | A provider's own extension key for the same control wins over the neutral option; [`RequestOptions::effort`] wins over `GenerateContentConfig::effort`; an unset option keeps the client's configuration |
//! | Validation | A client checks each option against the model before sending: an effort the model lacks is clamped or refused as [`EffortPolicy`] says |
//! | Unmapped options | A client ignores an option it does not map for its provider |
//!
//! # Example
//!
//! ```rust
//! use adk_core::{
//!     CachePolicy, CacheTtl, EffortLevel, EndUser, GenerateContentConfig, RequestOptions,
//!     ServiceTier, ToolChoice,
//! };
//!
//! let mut config = GenerateContentConfig::default();
//! RequestOptions::new()
//!     .with_effort(EffortLevel::XHigh)
//!     .with_tool_choice(ToolChoice::Only(vec!["search".to_string()]))
//!     .with_service_tier(ServiceTier::Flex)
//!     .with_cache(CachePolicy::new().with_key("tenant-7").with_ttl(CacheTtl::Long))
//!     .with_end_user(EndUser::hashed(b"application salt", "user-42"))
//!     .apply(&mut config);
//!
//! assert_eq!(config.extensions["adk"]["effort"], "xhigh");
//! let options = RequestOptions::from_config(&config).unwrap();
//! assert_eq!(options.service_tier, Some(ServiceTier::Flex));
//! ```

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{AdkError, ErrorCategory, ErrorComponent, Result};
use crate::model::{Effort, GenerateContentConfig, LlmRequest};

/// The error code [`RequestOptions::from_config`] returns when the `adk` entry does not parse.
pub const REQUEST_OPTIONS_INVALID_CODE: &str = "request_options.invalid";

/// Reasoning effort on the open scale current models accept.
///
/// [`Effort`] stops at `High`; `EffortLevel` adds `None`, `Minimal`, `XHigh` and `Max`. Each
/// model accepts its own subset, and a client clamps or refuses a level its model lacks as
/// [`EffortPolicy`] says. Levels order from least to most reasoning.
///
/// # Example
///
/// ```rust
/// use adk_core::{Effort, EffortLevel};
///
/// assert_eq!("xhigh".parse::<EffortLevel>(), Ok(EffortLevel::XHigh));
/// assert_eq!(EffortLevel::from(Effort::High), EffortLevel::High);
/// assert_eq!(serde_json::to_value(EffortLevel::Max).unwrap(), "max");
/// assert!(EffortLevel::Minimal < EffortLevel::Low);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum EffortLevel {
    /// No reasoning.
    None,
    /// The least reasoning a provider offers short of none.
    Minimal,
    /// Light reasoning.
    Low,
    /// Balanced reasoning.
    Medium,
    /// Thorough reasoning.
    High,
    /// More reasoning than `High`, on the models that offer it.
    XHigh,
    /// The most reasoning a provider offers.
    Max,
}

impl EffortLevel {
    /// Every level, least reasoning first.
    pub const ALL: &'static [EffortLevel] = &[
        EffortLevel::None,
        EffortLevel::Minimal,
        EffortLevel::Low,
        EffortLevel::Medium,
        EffortLevel::High,
        EffortLevel::XHigh,
        EffortLevel::Max,
    ];

    /// The level's name as providers, flags and configuration files spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            EffortLevel::None => "none",
            EffortLevel::Minimal => "minimal",
            EffortLevel::Low => "low",
            EffortLevel::Medium => "medium",
            EffortLevel::High => "high",
            EffortLevel::XHigh => "xhigh",
            EffortLevel::Max => "max",
        }
    }
}

impl From<Effort> for EffortLevel {
    fn from(effort: Effort) -> Self {
        match effort {
            Effort::Low => Self::Low,
            Effort::Medium => Self::Medium,
            Effort::High => Self::High,
        }
    }
}

impl std::fmt::Display for EffortLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for EffortLevel {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(EffortLevel::None),
            "minimal" => Ok(EffortLevel::Minimal),
            "low" => Ok(EffortLevel::Low),
            "medium" => Ok(EffortLevel::Medium),
            "high" => Ok(EffortLevel::High),
            "xhigh" => Ok(EffortLevel::XHigh),
            "max" => Ok(EffortLevel::Max),
            other => Err(format!(
                "unknown effort '{other}'; use none, minimal, low, medium, high, xhigh or max"
            )),
        }
    }
}

/// What a client does when the model does not accept the requested [`EffortLevel`].
///
/// # Example
///
/// ```rust
/// use adk_core::EffortPolicy;
///
/// assert_eq!(EffortPolicy::default(), EffortPolicy::Clamp);
/// assert_eq!(serde_json::to_value(EffortPolicy::Refuse).unwrap(), "refuse");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EffortPolicy {
    /// Sends the nearest level the model accepts and logs the change at debug level.
    #[default]
    Clamp,
    /// Refuses the request before sending, with code `model.<provider>.effort_unsupported`.
    Refuse,
}

/// Which tools the model may call on this request.
///
/// # Example
///
/// ```rust
/// use adk_core::ToolChoice;
///
/// assert_eq!(serde_json::to_value(ToolChoice::Required).unwrap(), "required");
/// assert_eq!(
///     serde_json::to_value(ToolChoice::Only(vec!["search".into()])).unwrap(),
///     serde_json::json!({ "only": ["search"] })
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolChoice {
    /// The model decides whether to call a tool.
    Auto,
    /// The model calls no tool.
    None,
    /// The model calls at least one tool.
    Required,
    /// The model may call only the named tools; every tool stays declared, so a provider's
    /// prompt cache still matches (OpenAI `allowed_tools`).
    Only(Vec<String>),
}

/// The processing tier a request asks for.
///
/// Receipts record the tier the provider served, which can differ from the one asked for.
///
/// # Example
///
/// ```rust
/// use adk_core::ServiceTier;
///
/// assert_eq!(serde_json::to_value(ServiceTier::Ultrafast).unwrap(), "ultrafast");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ServiceTier {
    /// The provider chooses the tier.
    Auto,
    /// Standard processing at the list price.
    Standard,
    /// Faster processing at a premium (OpenAI `priority`, also called Fast).
    Priority,
    /// The provider's fastest tier (OpenAI `ultrafast`).
    Ultrafast,
    /// Cheaper processing that can be slower or queued.
    Flex,
    /// Batch processing at batch prices.
    Batch,
    /// Reserved capacity (OpenAI `scale`).
    Scale,
}

/// How long a provider keeps a prompt-cache entry.
///
/// # Example
///
/// ```rust
/// use adk_core::CacheTtl;
///
/// assert_eq!(serde_json::to_value(CacheTtl::Long).unwrap(), "long");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CacheTtl {
    /// The provider's short retention: five minutes on Anthropic, thirty minutes on OpenAI.
    Short,
    /// The provider's long retention: one hour on Anthropic, twelve hours on OpenAI.
    Long,
}

/// Prompt-caching hints for one request.
///
/// # Example
///
/// ```rust
/// use adk_core::{CachePolicy, CacheTtl};
///
/// let cache = CachePolicy::new()
///     .with_key("tenant-7")
///     .with_ttl(CacheTtl::Short)
///     .with_breakpoint(0)
///     .with_diagnostics();
/// assert_eq!(cache.breakpoints, vec![0]);
/// assert_eq!(
///     serde_json::to_value(&cache).unwrap(),
///     serde_json::json!({ "key": "tenant-7", "ttl": "short", "breakpoints": [0], "diagnostics": true })
/// );
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CachePolicy {
    /// Routing key for providers that take one (OpenAI `prompt_cache_key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// How long the provider keeps the entries this request writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<CacheTtl>,
    /// Indexes into `LlmRequest::contents` after which a cache breakpoint is placed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakpoints: Vec<usize>,
    /// Asks for the provider's cache diagnostics, which the call's receipt carries in
    /// [`Receipt::cache_diagnostics`](crate::Receipt::cache_diagnostics) when the provider
    /// reports them (OpenAI Responses, comparing with the request's previous response).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub diagnostics: bool,
}

impl CachePolicy {
    /// A policy with no key, the provider's default retention and no breakpoints.
    pub fn new() -> Self {
        Self::default()
    }

    /// Routes the request's cache lookups by `key`.
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Keeps the entries this request writes for `ttl`.
    pub fn with_ttl(mut self, ttl: CacheTtl) -> Self {
        self.ttl = Some(ttl);
        self
    }

    /// Places a cache breakpoint after `LlmRequest::contents[index]`.
    pub fn with_breakpoint(mut self, index: usize) -> Self {
        self.breakpoints.push(index);
        self
    }

    /// Asks the provider for its cache diagnostics.
    pub fn with_diagnostics(mut self) -> Self {
        self.diagnostics = true;
        self
    }
}

/// An opaque identifier of the person a request is made for, which providers use for abuse
/// detection (OpenAI `safety_identifier`, Anthropic `metadata.user_id`).
///
/// The identifier is never a raw user ID, name or address: [`EndUser::hashed`] derives it from
/// the session's user ID with an application salt.
///
/// # Example
///
/// ```rust
/// use adk_core::EndUser;
///
/// let user = EndUser::hashed(b"application salt", "ana@example.com");
/// assert_eq!(user.id.len(), 64);
/// assert!(!user.id.contains("ana"));
/// assert_eq!(user, EndUser::hashed(b"application salt", "ana@example.com"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EndUser {
    /// The identifier the provider receives.
    pub id: String,
}

impl EndUser {
    /// The end user `user_id` names, as the lowercase hex SHA-256 of the salt's length in
    /// bytes (eight bytes, big-endian), the salt, and `user_id`.
    ///
    /// The salt is an application secret; the length prefix keeps two salt and user pairs
    /// that concatenate to the same bytes apart.
    pub fn hashed(salt: &[u8], user_id: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update((salt.len() as u64).to_be_bytes());
        hasher.update(salt);
        hasher.update(user_id.as_bytes());
        let id = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        Self { id }
    }

    /// An end user whose identifier the caller has already made opaque.
    pub fn opaque(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

/// Whether a run fills [`RequestOptions::end_user`] from its session's user (spec 3.8 §7.2).
///
/// The application opts in with [`EndUserIdentity::hashed_session_user`]; the identifier is
/// then [`EndUser::hashed`] of the session's user ID with the application's salt, so the
/// provider never receives the raw user ID. The salt is redacted from `Debug` output.
///
/// # Example
///
/// ```rust
/// use adk_core::{Content, EndUser, EndUserIdentity, LlmRequest, RequestOptions};
///
/// let identity = EndUserIdentity::hashed_session_user(b"application salt");
/// let mut request = LlmRequest::new("gpt-6.3-astra", vec![Content::new("user").with_text("Hi")]);
/// identity.fill(&mut request, "user-42").unwrap();
///
/// let options = RequestOptions::from_request(&request).unwrap();
/// assert_eq!(options.end_user, Some(EndUser::hashed(b"application salt", "user-42")));
/// assert!(!format!("{identity:?}").contains("application salt"));
/// assert_eq!(EndUserIdentity::default().end_user("user-42"), None);
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum EndUserIdentity {
    /// The run leaves `end_user` as the application set it. The default.
    #[default]
    Off,
    /// The run names the session's user, hashed with the salt this variant holds.
    #[non_exhaustive]
    HashedSessionUser {
        /// The application secret [`EndUser::hashed`] salts the user ID with.
        salt: Vec<u8>,
    },
}

impl std::fmt::Debug for EndUserIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::HashedSessionUser { .. } => {
                f.debug_struct("HashedSessionUser").field("salt", &"[REDACTED]").finish()
            }
        }
    }
}

impl EndUserIdentity {
    /// Names each request's end user by the session's user ID, hashed with `salt`.
    pub fn hashed_session_user(salt: impl AsRef<[u8]>) -> Self {
        Self::HashedSessionUser { salt: salt.as_ref().to_vec() }
    }

    /// The end user a request made for `user_id` names, or `None` when the identity is off.
    pub fn end_user(&self, user_id: &str) -> Option<EndUser> {
        match self {
            Self::Off => None,
            Self::HashedSessionUser { salt } => Some(EndUser::hashed(salt, user_id)),
        }
    }

    /// Sets [`RequestOptions::end_user`] on `request` for `user_id`, unless the identity is off
    /// or the request already names an end user.
    ///
    /// # Errors
    ///
    /// Returns `request_options.invalid` when the request's `extensions["adk"]` entry does not
    /// parse as [`RequestOptions`].
    pub fn fill(&self, request: &mut LlmRequest, user_id: &str) -> Result<()> {
        let Some(end_user) = self.end_user(user_id) else {
            return Ok(());
        };
        let options = RequestOptions::from_request(request)?;
        if options.end_user.is_none() {
            options.with_end_user(end_user).apply_to_request(request);
        }
        Ok(())
    }
}

/// How a provider compacts a long conversation.
///
/// # Example
///
/// ```rust
/// use adk_core::CompactionPolicy;
///
/// let policy = CompactionPolicy::Auto { threshold_tokens: Some(200_000) };
/// assert_eq!(
///     serde_json::to_value(&policy).unwrap(),
///     serde_json::json!({ "auto": { "threshold_tokens": 200_000 } })
/// );
/// assert_eq!(serde_json::to_value(CompactionPolicy::OnDemand).unwrap(), "on_demand");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CompactionPolicy {
    /// The provider compacts on its own once the context passes `threshold_tokens`, or its
    /// own threshold when `None` (OpenAI `context_management`).
    Auto {
        /// The context size in tokens that starts compaction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threshold_tokens: Option<u64>,
    },
    /// The provider compacts when a request asks for it in the conversation (OpenAI
    /// `compaction_trigger`).
    OnDemand,
    /// Compaction is a separate call that returns the compacted conversation (OpenAI
    /// `POST /v1/responses/compact`).
    Standalone,
}

/// Neutral per-request options, stored in `GenerateContentConfig::extensions["adk"]`.
///
/// Every option is unset by default, and an unset option keeps the client's configuration.
/// The `adk` entry belongs to `RequestOptions`: [`apply`](Self::apply) replaces it whole.
///
/// # Example
///
/// ```rust
/// use adk_core::{Effort, EffortLevel, EffortPolicy, GenerateContentConfig, RequestOptions};
///
/// let mut config = GenerateContentConfig { effort: Some(Effort::Low), ..Default::default() };
/// RequestOptions::new()
///     .with_effort(EffortLevel::Max)
///     .with_effort_policy(EffortPolicy::Refuse)
///     .with_model("gpt-6.3-astra")
///     .apply(&mut config);
///
/// let options = RequestOptions::from_config(&config).unwrap();
/// assert_eq!(options.effective_effort(config.effort), Some(EffortLevel::Max));
/// assert_eq!(options.model.as_deref(), Some("gpt-6.3-astra"));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct RequestOptions {
    /// The reasoning effort of this call; wins over `GenerateContentConfig::effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortLevel>,
    /// What the client does when the model does not accept [`effort`](Self::effort).
    #[serde(skip_serializing_if = "is_clamp")]
    pub effort_policy: EffortPolicy,
    /// Which tools the model may call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// The processing tier asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTier>,
    /// Prompt-caching hints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CachePolicy>,
    /// The person the request is made for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_user: Option<EndUser>,
    /// How the provider compacts the conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionPolicy>,
    /// The model for this call only. A model wrapper that holds several models honours it — a
    /// `RoutedLlm` matches it against its route names and its routes' model names, across
    /// providers; a single provider client ignores it and logs at debug level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

fn is_clamp(policy: &EffortPolicy) -> bool {
    *policy == EffortPolicy::Clamp
}

impl RequestOptions {
    /// The key of the options in `GenerateContentConfig::extensions`.
    pub const NAMESPACE: &'static str = "adk";

    /// Options with every control unset.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs this call at `effort`.
    pub fn with_effort(mut self, effort: impl Into<EffortLevel>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    /// Sets what the client does when the model does not accept the effort.
    pub fn with_effort_policy(mut self, policy: EffortPolicy) -> Self {
        self.effort_policy = policy;
        self
    }

    /// Limits which tools the model may call.
    pub fn with_tool_choice(mut self, choice: ToolChoice) -> Self {
        self.tool_choice = Some(choice);
        self
    }

    /// Asks for the `tier` processing tier.
    pub fn with_service_tier(mut self, tier: ServiceTier) -> Self {
        self.service_tier = Some(tier);
        self
    }

    /// Sets the call's prompt-caching hints.
    pub fn with_cache(mut self, cache: CachePolicy) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Names the person the request is made for.
    pub fn with_end_user(mut self, end_user: EndUser) -> Self {
        self.end_user = Some(end_user);
        self
    }

    /// Sets how the provider compacts the conversation.
    pub fn with_compaction(mut self, compaction: CompactionPolicy) -> Self {
        self.compaction = Some(compaction);
        self
    }

    /// Sends this call to `model`, which a model wrapper resolves; see [`model`](Self::model).
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// The options in `config.extensions["adk"]`; with no entry, or a `null` one, every
    /// option is unset.
    ///
    /// # Errors
    ///
    /// Returns an `InvalidInput` error with code [`REQUEST_OPTIONS_INVALID_CODE`] when the
    /// `adk` entry does not parse as request options.
    pub fn from_config(config: &GenerateContentConfig) -> Result<Self> {
        match config.extensions.get(Self::NAMESPACE) {
            None | Some(serde_json::Value::Null) => Ok(Self::default()),
            Some(entry) => serde_json::from_value(entry.clone()).map_err(|err| {
                AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::InvalidInput,
                    REQUEST_OPTIONS_INVALID_CODE,
                    format!(
                        "GenerateContentConfig::extensions[\"adk\"] is not valid request \
                         options: {err}. Write the entry with RequestOptions::apply."
                    ),
                )
                .with_source(err)
            }),
        }
    }

    /// The options of `request`; a request without a config has every option unset.
    ///
    /// # Errors
    ///
    /// Returns an `InvalidInput` error with code [`REQUEST_OPTIONS_INVALID_CODE`] when the
    /// request's `adk` entry does not parse as request options.
    pub fn from_request(request: &LlmRequest) -> Result<Self> {
        request.config.as_ref().map_or_else(|| Ok(Self::default()), Self::from_config)
    }

    /// Stores these options in `config.extensions["adk"]`, replacing any there.
    ///
    /// Options with every control unset remove the entry. Other namespaces are untouched.
    pub fn apply(self, config: &mut GenerateContentConfig) {
        if self == Self::default() {
            config.extensions.remove(Self::NAMESPACE);
            return;
        }
        let entry = serde_json::to_value(&self)
            .expect("request options serialize: every field is a string, number, or enum");
        config.extensions.insert(Self::NAMESPACE.to_string(), entry);
    }

    /// Stores these options in `request`'s config, creating the config when it has none.
    pub fn apply_to_request(self, request: &mut LlmRequest) {
        self.apply(request.config.get_or_insert_with(GenerateContentConfig::default));
    }

    /// The effort a call runs at: [`effort`](Self::effort) when set, otherwise
    /// `config_effort`, the request's `GenerateContentConfig::effort`.
    pub fn effective_effort(&self, config_effort: Option<Effort>) -> Option<EffortLevel> {
        self.effort.or_else(|| config_effort.map(EffortLevel::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn effort_levels_order_parse_and_serialize_by_name() {
        for (index, level) in EffortLevel::ALL.iter().enumerate() {
            assert_eq!(level.as_str().parse::<EffortLevel>(), Ok(*level));
            assert_eq!(level.to_string(), level.as_str());
            assert_eq!(serde_json::to_value(level).unwrap(), level.as_str());
            assert_eq!(
                serde_json::from_value::<EffortLevel>(json!(level.as_str())).unwrap(),
                *level
            );
            if let Some(next) = EffortLevel::ALL.get(index + 1) {
                assert!(level < next, "{level} orders below {next}");
            }
        }
        assert_eq!(" XHigh ".parse::<EffortLevel>(), Ok(EffortLevel::XHigh));
        assert!("extreme".parse::<EffortLevel>().unwrap_err().contains("xhigh"));
    }

    #[test]
    fn every_three_level_effort_maps_to_the_same_level() {
        assert_eq!(
            Effort::ALL.map(EffortLevel::from),
            [EffortLevel::Low, EffortLevel::Medium, EffortLevel::High]
        );
        for effort in Effort::ALL {
            assert_eq!(EffortLevel::from(effort).as_str(), effort.as_str());
        }
    }

    #[test]
    fn tool_choice_service_tier_and_compaction_use_snake_case_names() {
        assert_eq!(
            serde_json::to_value([ToolChoice::Auto, ToolChoice::None, ToolChoice::Required])
                .unwrap(),
            json!(["auto", "none", "required"])
        );
        assert_eq!(
            serde_json::from_value::<ToolChoice>(json!({ "only": ["a", "b"] })).unwrap(),
            ToolChoice::Only(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            serde_json::to_value([
                ServiceTier::Auto,
                ServiceTier::Standard,
                ServiceTier::Priority,
                ServiceTier::Ultrafast,
                ServiceTier::Flex,
                ServiceTier::Batch,
                ServiceTier::Scale,
            ])
            .unwrap(),
            json!(["auto", "standard", "priority", "ultrafast", "flex", "batch", "scale"])
        );
        assert_eq!(
            serde_json::to_value([
                CompactionPolicy::Auto { threshold_tokens: None },
                CompactionPolicy::OnDemand,
                CompactionPolicy::Standalone,
            ])
            .unwrap(),
            json!([{ "auto": {} }, "on_demand", "standalone"])
        );
        assert_eq!(
            serde_json::to_value([CacheTtl::Short, CacheTtl::Long]).unwrap(),
            json!(["short", "long"])
        );
    }

    #[test]
    fn an_empty_cache_policy_serializes_to_an_empty_object() {
        assert_eq!(serde_json::to_value(CachePolicy::new()).unwrap(), json!({}));
        assert_eq!(serde_json::from_value::<CachePolicy>(json!({})).unwrap(), CachePolicy::new());
    }

    #[test]
    fn a_hashed_end_user_is_salted_sha256_and_never_the_raw_id() {
        let user = EndUser::hashed(b"app-salt", "user-42");
        assert_eq!(user.id, "e68abb0c59e5a6479cfa50da7793a72ebad84126958c9b9baff0f24e2364d4eb");
        assert!(!user.id.contains("user-42"));
        assert_ne!(user, EndUser::hashed(b"other-salt", "user-42"));
        assert_ne!(user, EndUser::hashed(b"app-salt", "user-43"));
        assert_ne!(EndUser::hashed(b"ab", "c"), EndUser::hashed(b"a", "bc"));
        assert_eq!(EndUser::opaque("4f1c").id, "4f1c");
    }

    #[test]
    fn a_config_without_options_reads_as_every_option_unset() {
        let config = GenerateContentConfig::default();
        assert_eq!(RequestOptions::from_config(&config).unwrap(), RequestOptions::default());

        let mut with_null = GenerateContentConfig::default();
        with_null.extensions.insert("adk".to_string(), serde_json::Value::Null);
        assert_eq!(RequestOptions::from_config(&with_null).unwrap(), RequestOptions::default());

        let request = LlmRequest::new("gemini-3.8-flash", vec![]);
        assert_eq!(RequestOptions::from_request(&request).unwrap(), RequestOptions::default());
    }

    #[test]
    fn an_unparseable_entry_is_an_invalid_input_error() {
        let mut config = GenerateContentConfig::default();
        config.extensions.insert("adk".to_string(), json!({ "effort": "extreme" }));
        let err = RequestOptions::from_config(&config).unwrap_err();
        assert_eq!(err.category, ErrorCategory::InvalidInput);
        assert_eq!(err.code, REQUEST_OPTIONS_INVALID_CODE);
        assert!(!err.is_retryable());

        config.extensions.insert("adk".to_string(), json!("high"));
        assert_eq!(
            RequestOptions::from_config(&config).unwrap_err().code,
            REQUEST_OPTIONS_INVALID_CODE
        );
    }

    #[test]
    fn apply_writes_only_the_set_options_and_replaces_the_entry() {
        let mut config = GenerateContentConfig::default();
        config.extensions.insert("openai".to_string(), json!({ "service_tier": "priority" }));
        config.extensions.insert("adk".to_string(), json!({ "model": "stale" }));

        RequestOptions::new()
            .with_effort(Effort::High)
            .with_tool_choice(ToolChoice::Required)
            .with_end_user(EndUser::opaque("4f1c"))
            .apply(&mut config);

        assert_eq!(
            config.extensions["adk"],
            json!({ "effort": "high", "tool_choice": "required", "end_user": { "id": "4f1c" } })
        );
        assert_eq!(config.extensions["openai"], json!({ "service_tier": "priority" }));

        RequestOptions::new().apply(&mut config);
        assert!(!config.extensions.contains_key("adk"));
        assert!(config.extensions.contains_key("openai"));
    }

    #[test]
    fn apply_to_request_creates_the_config() {
        let mut request = LlmRequest::new("gpt-6.2-sol", vec![]);
        RequestOptions::new()
            .with_service_tier(ServiceTier::Priority)
            .apply_to_request(&mut request);
        assert_eq!(
            RequestOptions::from_request(&request).unwrap().service_tier,
            Some(ServiceTier::Priority)
        );
    }

    #[test]
    fn the_neutral_effort_wins_over_the_config_effort() {
        let unset = RequestOptions::new();
        assert_eq!(unset.effective_effort(None), None);
        assert_eq!(unset.effective_effort(Some(Effort::Medium)), Some(EffortLevel::Medium));

        let set = RequestOptions::new().with_effort(EffortLevel::Minimal);
        assert_eq!(set.effective_effort(Some(Effort::High)), Some(EffortLevel::Minimal));
        assert_eq!(set.effective_effort(None), Some(EffortLevel::Minimal));
    }

    #[test]
    fn options_survive_a_serialized_config() {
        let mut config = GenerateContentConfig::default();
        let options = RequestOptions::new()
            .with_effort(EffortLevel::None)
            .with_effort_policy(EffortPolicy::Refuse)
            .with_tool_choice(ToolChoice::Only(vec!["calendar".to_string()]))
            .with_service_tier(ServiceTier::Batch)
            .with_cache(CachePolicy::new().with_ttl(CacheTtl::Long).with_breakpoint(2))
            .with_end_user(EndUser::hashed(b"salt", "user"))
            .with_compaction(CompactionPolicy::Auto { threshold_tokens: Some(150_000) })
            .with_model("claude-sonnet-5-5");
        options.clone().apply(&mut config);

        let text = serde_json::to_string(&config).unwrap();
        let decoded: GenerateContentConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(RequestOptions::from_config(&decoded).unwrap(), options);
        assert_eq!(decoded.extensions["adk"]["effort_policy"], "refuse");
    }

    fn hello() -> LlmRequest {
        LlmRequest::new("m", vec![crate::Content::new("user").with_text("Hi")])
    }

    /// Wave A review A-CORE-4: an opted-in identity names the session's user, hashed.
    #[test]
    fn a_hashed_session_user_identity_fills_the_salted_hash_of_the_user() {
        let mut request = hello();
        RequestOptions::new().with_effort(EffortLevel::High).apply_to_request(&mut request);
        EndUserIdentity::hashed_session_user(b"salt").fill(&mut request, "ana").unwrap();
        assert_eq!(
            RequestOptions::from_request(&request).unwrap(),
            RequestOptions::new()
                .with_effort(EffortLevel::High)
                .with_end_user(EndUser::hashed(b"salt", "ana"))
        );
    }

    #[test]
    fn an_end_user_identity_keeps_the_end_user_a_request_names() {
        let mut request = hello();
        RequestOptions::new()
            .with_end_user(EndUser::opaque("app-chosen"))
            .apply_to_request(&mut request);
        EndUserIdentity::hashed_session_user(b"salt").fill(&mut request, "ana").unwrap();
        assert_eq!(
            RequestOptions::from_request(&request).unwrap().end_user,
            Some(EndUser::opaque("app-chosen"))
        );
    }

    #[test]
    fn the_default_end_user_identity_fills_nothing() {
        let mut request = hello();
        EndUserIdentity::default().fill(&mut request, "ana").unwrap();
        assert!(request.config.is_none());
    }

    #[test]
    fn an_end_user_identity_never_prints_its_salt() {
        let identity = EndUserIdentity::hashed_session_user(b"s3cret-salt");
        assert_eq!(format!("{identity:?}"), r#"HashedSessionUser { salt: "[REDACTED]" }"#);
    }
}
