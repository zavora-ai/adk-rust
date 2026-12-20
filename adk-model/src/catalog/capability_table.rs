//! Per-model capability rows (spec 3.8 §7.5): the reasoning effort levels a model accepts, the
//! request parameters it refuses or ignores, the service tiers it is served at, and the
//! long-running features it offers.
//!
//! Context and output limits are not stated here: [`capabilities`] reads them from the
//! standard pricing catalog, so each limit is stated once.

use std::cmp::Reverse;

use adk_core::{AdkError, EffortLevel, EffortPolicy, ErrorCategory, ErrorComponent, ServiceTier};
use serde::{Deserialize, Serialize};

use crate::pricing::PricingCatalog;

/// Whether a model offers a feature, as far as ADK knows.
///
/// # Example
///
/// ```
/// use adk_model::catalog::{CapabilitySupport, capabilities};
///
/// let astra = capabilities("openai", "gpt-6.3-astra").unwrap();
/// assert_eq!(astra.persistent_reasoning, CapabilitySupport::Beta);
/// assert_eq!(serde_json::to_value(CapabilitySupport::Unknown).unwrap(), "unknown");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum CapabilitySupport {
    /// Generally available for the model.
    Supported,
    /// Offered behind a provider beta header or flag.
    Beta,
    /// Not offered for the model.
    Unsupported,
    /// Not established by the provider's documentation; a client treats it as unsupported.
    Unknown,
}

/// A request parameter a model refuses or ignores.
///
/// # Example
///
/// ```
/// use adk_model::catalog::{RequestParameter, capabilities};
///
/// let opus = capabilities("anthropic", "claude-opus-5-5").unwrap();
/// assert!(opus.rejects.contains(&RequestParameter::ForcedToolChoice));
/// let hydrogen = capabilities("gemini", "gemini-4-hydrogen").unwrap();
/// assert!(hydrogen.ignores.contains(&RequestParameter::Temperature));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum RequestParameter {
    /// A sampling `temperature`; on Claude 5, a value other than the default.
    Temperature,
    /// A nucleus-sampling `top_p`; on Claude 5, a value other than the default.
    TopP,
    /// A `top_k` sampling cutoff.
    TopK,
    /// Stop sequences (`stop`, `stop_sequences`).
    StopSequences,
    /// Frequency and presence penalties.
    Penalties,
    /// A tool choice that makes the model call a tool: `required`, `any`, or a named tool.
    ForcedToolChoice,
    /// The tool choice `none`.
    ToolChoiceNone,
    /// A token budget for thinking (Anthropic `thinking: {type: "enabled", budget_tokens}`,
    /// Gemini `thinking_budget`).
    ThinkingBudget,
    /// An explicit prompt cache (Gemini `cached_content`).
    ExplicitCache,
}

/// What one model accepts and offers, as its provider documents it.
///
/// [`capabilities`] returns the row of a known model. An empty list or `None` means the
/// provider documents nothing ADK uses, not that the model lacks the capability.
///
/// # Example
///
/// ```
/// use adk_core::{EffortLevel, ServiceTier};
/// use adk_model::catalog::capabilities;
///
/// let carbon = capabilities("gemini", "gemini-4-carbon").unwrap();
/// assert_eq!(carbon.effort_levels, [EffortLevel::Low, EffortLevel::Medium, EffortLevel::High]);
/// assert_eq!(carbon.default_effort, Some(EffortLevel::Medium));
/// assert!(carbon.tiers.contains(&ServiceTier::Flex));
/// assert_eq!(carbon.context_window_tokens, Some(1_048_576));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ModelCapabilities {
    /// The reasoning effort levels the model accepts, least reasoning first. Empty when the
    /// provider documents none; [`validate_effort`] then sends every level unchanged.
    pub effort_levels: &'static [EffortLevel],
    /// The level the model runs at when a request sets none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<EffortLevel>,
    /// Parameters the provider refuses with an error for this model.
    pub rejects: &'static [RequestParameter],
    /// Parameters the provider accepts for this model without effect.
    pub ignores: &'static [RequestParameter],
    /// The processing tiers the model is served at; empty when ADK does not know them.
    /// `Priority` stands for OpenAI Fast and Anthropic `speed: "fast"`.
    pub tiers: &'static [ServiceTier],
    /// Async tool results: a long-running tool answers later while the turn goes on
    /// (OpenAI `async: true`, Anthropic `tool_result.status: "running"`).
    pub async_tools: CapabilitySupport,
    /// Reasoning that runs under a deadline across turns (OpenAI persistent reasoning).
    pub persistent_reasoning: CapabilitySupport,
    /// Mid-conversation changes to effort, tools or output format (OpenAI
    /// `configuration_update`, Anthropic mid-conversation `system` messages).
    pub config_change: CapabilitySupport,
    /// Compaction of a long conversation by the provider.
    pub compaction: CapabilitySupport,
    /// Top-level instructions that are part of the cached prompt prefix. OpenAI 6.2 and later
    /// append `instructions` after the input and bill them uncached, so the Responses client
    /// sends system text there as a leading `developer` message instead.
    pub cached_instructions: CapabilitySupport,
    /// Phase labels on assistant messages that a follow-up request sends back (OpenAI
    /// `phase`: `commentary` or `final_answer`).
    pub message_phases: CapabilitySupport,
    /// Provider-hosted web search (`web_search`), on the API that carries built-in tools:
    /// Responses for OpenAI and Muse, whose Chat Completions has none. Its fee, if any, is in
    /// the standard pricing catalog ([`PricingCatalog::builtin_tool_fee`]).
    pub web_search: CapabilitySupport,
    /// Provider-hosted code execution (`code_interpreter` on OpenAI and Muse Responses).
    pub code_execution: CapabilitySupport,
    /// The provider's computer-use tool (`computer` on OpenAI and Muse Responses), whose
    /// actions the client performs.
    pub computer_use: CapabilitySupport,
    /// Audio parts as model input, in user messages or tool results (OpenAI `input_audio`).
    /// A client refuses an audio part before sending when this is `Unsupported`.
    pub audio_input: CapabilitySupport,
    /// Video parts as model input (OpenAI `input_video_reference` read by `video_read`). A
    /// client refuses a video part before sending when this is `Unsupported`.
    pub video_input: CapabilitySupport,
    /// The most tokens a request may carry, from the standard pricing catalog
    /// ([`PricingCatalog::context_window`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
    /// The most output tokens one response may carry, from the standard pricing catalog.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}

impl ModelCapabilities {
    /// Whether the model accepts `level`: every level when the row lists none.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::EffortLevel;
    /// use adk_model::catalog::capabilities;
    ///
    /// let large = capabilities("mistral", "mistral-large-latest").unwrap();
    /// assert!(large.accepts_effort(EffortLevel::Medium));
    /// assert!(!large.accepts_effort(EffortLevel::None));
    /// ```
    pub fn accepts_effort(&self, level: EffortLevel) -> bool {
        self.effort_levels.is_empty() || self.effort_levels.contains(&level)
    }

    /// The level to send for `level`: `level` itself when the model accepts it, otherwise the
    /// nearest level it accepts.
    ///
    /// Of two levels equally near, the one nearer the model's default wins, then the higher.
    /// For DeepSeek this reproduces the provider's own mapping: `minimal` runs as `low`, and
    /// `medium` and `xhigh` as `high`.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::EffortLevel;
    /// use adk_model::catalog::capabilities;
    ///
    /// let flash = capabilities("deepseek", "deepseek-flash").unwrap();
    /// assert_eq!(flash.nearest_effort(EffortLevel::Medium), EffortLevel::High);
    /// assert_eq!(flash.nearest_effort(EffortLevel::Minimal), EffortLevel::Low);
    /// assert_eq!(flash.nearest_effort(EffortLevel::Max), EffortLevel::Max);
    /// ```
    pub fn nearest_effort(&self, level: EffortLevel) -> EffortLevel {
        if self.accepts_effort(level) {
            return level;
        }
        let rank = |level: EffortLevel| {
            EffortLevel::ALL.iter().position(|candidate| *candidate == level).unwrap_or_default()
        };
        let asked = rank(level);
        let default = self.default_effort.map(rank);
        self.effort_levels
            .iter()
            .copied()
            .min_by_key(|candidate| {
                let candidate = rank(*candidate);
                (
                    candidate.abs_diff(asked),
                    default.map_or(0, |default| candidate.abs_diff(default)),
                    Reverse(candidate),
                )
            })
            .unwrap_or(level)
    }
}

/// The capabilities every field of a row starts from: nothing documented.
const UNDOCUMENTED: ModelCapabilities = ModelCapabilities {
    effort_levels: &[],
    default_effort: None,
    rejects: &[],
    ignores: &[],
    tiers: &[],
    async_tools: CapabilitySupport::Unknown,
    persistent_reasoning: CapabilitySupport::Unknown,
    config_change: CapabilitySupport::Unknown,
    compaction: CapabilitySupport::Unknown,
    cached_instructions: CapabilitySupport::Unknown,
    message_phases: CapabilitySupport::Unknown,
    web_search: CapabilitySupport::Unknown,
    code_execution: CapabilitySupport::Unknown,
    computer_use: CapabilitySupport::Unknown,
    audio_input: CapabilitySupport::Unknown,
    video_input: CapabilitySupport::Unknown,
    context_window_tokens: None,
    max_output_tokens: None,
};

const NONE_TO_MAX_BUT_MINIMAL: &[EffortLevel] = &[
    EffortLevel::None,
    EffortLevel::Low,
    EffortLevel::Medium,
    EffortLevel::High,
    EffortLevel::XHigh,
    EffortLevel::Max,
];
const MINIMAL_TO_MAX: &[EffortLevel] = &[
    EffortLevel::Minimal,
    EffortLevel::Low,
    EffortLevel::Medium,
    EffortLevel::High,
    EffortLevel::XHigh,
    EffortLevel::Max,
];
const MINIMAL_TO_XHIGH: &[EffortLevel] = &[
    EffortLevel::Minimal,
    EffortLevel::Low,
    EffortLevel::Medium,
    EffortLevel::High,
    EffortLevel::XHigh,
];
const MINIMAL_TO_HIGH: &[EffortLevel] =
    &[EffortLevel::Minimal, EffortLevel::Low, EffortLevel::Medium, EffortLevel::High];
const LOW_TO_MAX: &[EffortLevel] = &[
    EffortLevel::Low,
    EffortLevel::Medium,
    EffortLevel::High,
    EffortLevel::XHigh,
    EffortLevel::Max,
];
const LOW_TO_XHIGH: &[EffortLevel] =
    &[EffortLevel::Low, EffortLevel::Medium, EffortLevel::High, EffortLevel::XHigh];
const LOW_TO_HIGH: &[EffortLevel] = &[EffortLevel::Low, EffortLevel::Medium, EffortLevel::High];

const SAMPLING: &[RequestParameter] =
    &[RequestParameter::Temperature, RequestParameter::TopP, RequestParameter::TopK];
const TEMPERATURE_AND_TOP_P: &[RequestParameter] =
    &[RequestParameter::Temperature, RequestParameter::TopP];

const STANDARD: &[ServiceTier] = &[ServiceTier::Standard];
const STANDARD_AND_BATCH: &[ServiceTier] = &[ServiceTier::Standard, ServiceTier::Batch];
const STANDARD_PRIORITY_BATCH: &[ServiceTier] =
    &[ServiceTier::Standard, ServiceTier::Priority, ServiceTier::Batch];
const STANDARD_PRIORITY_FLEX_BATCH: &[ServiceTier] =
    &[ServiceTier::Standard, ServiceTier::Priority, ServiceTier::Flex, ServiceTier::Batch];

/// GPT-6 on the Responses API: `configuration_update`, the three compaction modes and message
/// phases on every model, persistent reasoning, audio input and `video_read` on 6.3 Astra
/// alone, and `instructions` in the cached prefix before 6.2.
const GPT_6: ModelCapabilities = ModelCapabilities {
    persistent_reasoning: CapabilitySupport::Unsupported,
    config_change: CapabilitySupport::Supported,
    compaction: CapabilitySupport::Supported,
    cached_instructions: CapabilitySupport::Supported,
    message_phases: CapabilitySupport::Supported,
    audio_input: CapabilitySupport::Unsupported,
    video_input: CapabilitySupport::Unsupported,
    ..UNDOCUMENTED
};
/// GPT-6.2 and later: `instructions` follow the input, uncached.
const GPT_6_2: ModelCapabilities =
    ModelCapabilities { cached_instructions: CapabilitySupport::Unsupported, ..GPT_6 };

/// Claude 5 on the Messages API: every effort level from `low`, non-default sampling and a
/// thinking token budget return 400, mid-conversation `system` messages change the
/// configuration, and compaction on demand is a beta (`compact-2026-09-04`).
const CLAUDE_5: ModelCapabilities = ModelCapabilities {
    effort_levels: LOW_TO_MAX,
    rejects: &[
        RequestParameter::Temperature,
        RequestParameter::TopP,
        RequestParameter::TopK,
        RequestParameter::ThinkingBudget,
    ],
    config_change: CapabilitySupport::Supported,
    compaction: CapabilitySupport::Beta,
    ..UNDOCUMENTED
};
/// The Claude 5 models on which a forced `tool_choice` (`any` or `tool`) also returns 400.
const CLAUDE_5_AUTO_TOOL_CHOICE: &[RequestParameter] = &[
    RequestParameter::Temperature,
    RequestParameter::TopP,
    RequestParameter::TopK,
    RequestParameter::ThinkingBudget,
    RequestParameter::ForcedToolChoice,
];

/// Gemini on the Gemini API, which offers no compaction.
const GEMINI: ModelCapabilities =
    ModelCapabilities { compaction: CapabilitySupport::Unsupported, ..UNDOCUMENTED };

/// Gemini 4: thinking levels from `low` (`minimal` and a token budget return 400), no explicit
/// cache, sampling parameters ignored, and flex and priority processing.
const GEMINI_4: ModelCapabilities = ModelCapabilities {
    effort_levels: LOW_TO_HIGH,
    rejects: &[RequestParameter::ThinkingBudget, RequestParameter::ExplicitCache],
    ignores: SAMPLING,
    tiers: STANDARD_PRIORITY_FLEX_BATCH,
    ..GEMINI
};

/// Meta Muse reasoning models: `stop`, the penalties and any tool choice but `auto` return 400,
/// one standard tier, compaction left to the client, and `web_search`, `code_interpreter` and
/// `computer` on Responses only (https://dev.meta.ai/docs/search-grounding, /docs/code-execution
/// and /docs/computer-use, fetched 2026-12-19).
const MUSE: ModelCapabilities = ModelCapabilities {
    rejects: &[
        RequestParameter::StopSequences,
        RequestParameter::Penalties,
        RequestParameter::ForcedToolChoice,
        RequestParameter::ToolChoiceNone,
    ],
    tiers: STANDARD,
    async_tools: CapabilitySupport::Unsupported,
    config_change: CapabilitySupport::Unsupported,
    compaction: CapabilitySupport::Unsupported,
    web_search: CapabilitySupport::Supported,
    code_execution: CapabilitySupport::Supported,
    computer_use: CapabilitySupport::Supported,
    ..UNDOCUMENTED
};

/// The model IDs that serve Mistral Large 4, including the `mistral-large` alias.
pub(crate) const MISTRAL_LARGE_4_MODELS: &[&str] =
    &["mistral-large-4", "mistral-large-4-0", "mistral-large-latest", "mistral-large"];

/// Mistral Large 4 always reasons: it takes `low`, `medium` and `high`, and `none` returns 400
/// (<https://docs.mistral.ai/inference/conversations/reasoning>). Priority Tier and batch are
/// priced on its rate card.
pub(crate) const MISTRAL_LARGE_4: ModelCapabilities = ModelCapabilities {
    effort_levels: LOW_TO_HIGH,
    default_effort: Some(EffortLevel::High),
    tiers: STANDARD_PRIORITY_BATCH,
    ..UNDOCUMENTED
};

/// The models one set of capabilities describes, under one provider.
struct CapabilityRow {
    provider: &'static str,
    models: &'static [&'static str],
    capabilities: ModelCapabilities,
}

/// Capability rows, verified on 2026-12-18 against each provider's documentation.
static ROWS: &[CapabilityRow] = &[
    // OpenAI: https://developers.openai.com/api/docs/guides/reasoning, /guides/latest-model,
    // /guides/deployment-checklist, /guides/async-tool-calling, /guides/persistent-reasoning,
    // /guides/audio-understanding and /guides/tools-video-understanding.
    // 6.2 and later, and the Astra line, reject `temperature` and `top_p`; tiers follow the
    // rate cards in `pricing`.
    CapabilityRow {
        provider: "openai",
        models: &["gpt-6.3-astra"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_MAX,
            default_effort: Some(EffortLevel::Medium),
            rejects: TEMPERATURE_AND_TOP_P,
            tiers: STANDARD_PRIORITY_BATCH,
            async_tools: CapabilitySupport::Supported,
            persistent_reasoning: CapabilitySupport::Beta,
            audio_input: CapabilitySupport::Supported,
            video_input: CapabilitySupport::Supported,
            ..GPT_6_2
        },
    },
    CapabilityRow {
        provider: "openai",
        models: &["gpt-6.2-astra"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_MAX,
            rejects: TEMPERATURE_AND_TOP_P,
            tiers: &[
                ServiceTier::Standard,
                ServiceTier::Priority,
                ServiceTier::Ultrafast,
                ServiceTier::Batch,
            ],
            async_tools: CapabilitySupport::Supported,
            ..GPT_6_2
        },
    },
    CapabilityRow {
        provider: "openai",
        models: &["gpt-6.2-sol"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_MAX,
            // OpenAI's selection guide runs 6.2 Sol at medium by default.
            default_effort: Some(EffortLevel::Medium),
            rejects: TEMPERATURE_AND_TOP_P,
            tiers: &[
                ServiceTier::Standard,
                ServiceTier::Priority,
                ServiceTier::Ultrafast,
                ServiceTier::Batch,
            ],
            ..GPT_6_2
        },
    },
    CapabilityRow {
        provider: "openai",
        models: &["gpt-6-astra"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_MAX,
            rejects: TEMPERATURE_AND_TOP_P,
            tiers: &[
                ServiceTier::Standard,
                ServiceTier::Priority,
                ServiceTier::Ultrafast,
                ServiceTier::Flex,
                ServiceTier::Batch,
            ],
            async_tools: CapabilitySupport::Supported,
            ..GPT_6
        },
    },
    CapabilityRow {
        provider: "openai",
        models: &["gpt-6.1-sol"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_MAX,
            tiers: &[
                ServiceTier::Standard,
                ServiceTier::Priority,
                ServiceTier::Ultrafast,
                ServiceTier::Flex,
                ServiceTier::Batch,
            ],
            ..GPT_6
        },
    },
    CapabilityRow {
        provider: "openai",
        models: &["gpt-6-sol", "gpt-6.1-terra", "gpt-6-luna"],
        capabilities: ModelCapabilities {
            effort_levels: NONE_TO_MAX_BUT_MINIMAL,
            tiers: STANDARD_PRIORITY_FLEX_BATCH,
            ..GPT_6
        },
    },
    // `configuration_update` is GPT-6 and later; message phases start at GPT-5.3.
    CapabilityRow {
        provider: "openai",
        models: &["gpt-5.6", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"],
        capabilities: ModelCapabilities {
            effort_levels: NONE_TO_MAX_BUT_MINIMAL,
            persistent_reasoning: CapabilitySupport::Unsupported,
            config_change: CapabilitySupport::Unsupported,
            cached_instructions: CapabilitySupport::Supported,
            message_phases: CapabilitySupport::Supported,
            ..UNDOCUMENTED
        },
    },
    // Anthropic: https://platform.claude.com/docs/en/build-with-claude/effort,
    // /agents-and-tools/tool-use/async-tools and /about-claude/pricing (fast mode).
    CapabilityRow {
        provider: "anthropic",
        models: &["claude-fable-5-2"],
        capabilities: ModelCapabilities {
            default_effort: Some(EffortLevel::High),
            rejects: CLAUDE_5_AUTO_TOOL_CHOICE,
            tiers: STANDARD_PRIORITY_BATCH,
            ..CLAUDE_5
        },
    },
    CapabilityRow {
        provider: "anthropic",
        models: &["claude-opus-5-5"],
        capabilities: ModelCapabilities {
            default_effort: Some(EffortLevel::Medium),
            rejects: CLAUDE_5_AUTO_TOOL_CHOICE,
            tiers: STANDARD_PRIORITY_BATCH,
            async_tools: CapabilitySupport::Supported,
            ..CLAUDE_5
        },
    },
    CapabilityRow {
        provider: "anthropic",
        models: &["claude-sonnet-5-5"],
        capabilities: ModelCapabilities {
            default_effort: Some(EffortLevel::High),
            rejects: CLAUDE_5_AUTO_TOOL_CHOICE,
            tiers: STANDARD_AND_BATCH,
            ..CLAUDE_5
        },
    },
    CapabilityRow {
        provider: "anthropic",
        models: &["claude-haiku-5-5"],
        capabilities: ModelCapabilities {
            default_effort: Some(EffortLevel::Medium),
            tiers: STANDARD_AND_BATCH,
            ..CLAUDE_5
        },
    },
    // Fable 5.1 and 5 follow the Claude 5 sampling and thinking rules, and a forced tool choice
    // also returns 400 on 5.1; their effort levels and tiers are not tabulated.
    CapabilityRow {
        provider: "anthropic",
        models: &["claude-fable-5-1"],
        capabilities: ModelCapabilities {
            effort_levels: &[],
            rejects: CLAUDE_5_AUTO_TOOL_CHOICE,
            tiers: STANDARD,
            ..CLAUDE_5
        },
    },
    CapabilityRow {
        provider: "anthropic",
        models: &["claude-fable-5"],
        capabilities: ModelCapabilities { effort_levels: &[], tiers: STANDARD, ..CLAUDE_5 },
    },
    // Gemini: https://aistudio.google.com/docs/thinking, /docs/flex-inference and
    // /docs/priority-inference, and the Gemini 4 model pages.
    // Gemini Helium (/docs/models/gemini-helium, 2026-12-19): every level from `minimal`, no
    // explicit cache, in-range `temperature` and `top_p` ignored, `top_k` refused by the
    // Interactions API whatever its value, and text output only.
    CapabilityRow {
        provider: "gemini",
        models: &["gemini-helium"],
        capabilities: ModelCapabilities {
            effort_levels: MINIMAL_TO_XHIGH,
            default_effort: Some(EffortLevel::High),
            rejects: &[RequestParameter::TopK, RequestParameter::ExplicitCache],
            ignores: TEMPERATURE_AND_TOP_P,
            tiers: STANDARD_PRIORITY_FLEX_BATCH,
            // Search and Maps grounding, code execution, computer use, URL context and file
            // search (/docs/models/gemini-helium).
            web_search: CapabilitySupport::Supported,
            code_execution: CapabilitySupport::Supported,
            computer_use: CapabilitySupport::Supported,
            ..GEMINI
        },
    },
    CapabilityRow {
        provider: "gemini",
        models: &["gemini-4-hydrogen", "gemini-4-neon"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_XHIGH,
            default_effort: Some(EffortLevel::High),
            ..GEMINI_4
        },
    },
    CapabilityRow {
        provider: "gemini",
        models: &["gemini-4-carbon"],
        capabilities: ModelCapabilities { default_effort: Some(EffortLevel::Medium), ..GEMINI_4 },
    },
    CapabilityRow { provider: "gemini", models: &["gemini-4-argon"], capabilities: GEMINI_4 },
    // Gemini 3.8 Flash takes thinking levels, not budgets, and no sampling parameters.
    CapabilityRow {
        provider: "gemini",
        models: &["gemini-3.8-flash"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_HIGH,
            default_effort: Some(EffortLevel::Medium),
            rejects: &[
                RequestParameter::Temperature,
                RequestParameter::TopP,
                RequestParameter::TopK,
                RequestParameter::ThinkingBudget,
            ],
            tiers: STANDARD_PRIORITY_FLEX_BATCH,
            ..GEMINI
        },
    },
    CapabilityRow {
        provider: "gemini",
        models: &["gemini-3.5-flash-lite"],
        capabilities: ModelCapabilities {
            effort_levels: MINIMAL_TO_HIGH,
            default_effort: Some(EffortLevel::Minimal),
            tiers: STANDARD_PRIORITY_FLEX_BATCH,
            ..GEMINI
        },
    },
    // Gemini 3.6 Flash offers flex and priority; its thinking levels are not tabulated.
    CapabilityRow {
        provider: "gemini",
        models: &["gemini-3.6-flash"],
        capabilities: ModelCapabilities {
            tiers: &[ServiceTier::Standard, ServiceTier::Priority, ServiceTier::Flex],
            ..GEMINI
        },
    },
    CapabilityRow { provider: "gemini", models: &["gemini-3.1-pro-preview"], capabilities: GEMINI },
    // Gemini Live: gemini-live-1 and gemini-4-live take `minimal` to `high` and
    // gemini-live-duplex-1 `low` to `high`; Google Search is the only built-in tool the Live
    // API offers.
    CapabilityRow {
        provider: "gemini-live",
        models: &["gemini-live-1", "gemini-4-live"],
        capabilities: ModelCapabilities {
            effort_levels: MINIMAL_TO_HIGH,
            web_search: CapabilitySupport::Supported,
            code_execution: CapabilitySupport::Unsupported,
            ..UNDOCUMENTED
        },
    },
    CapabilityRow {
        provider: "gemini-live",
        models: &["gemini-live-duplex-1"],
        capabilities: ModelCapabilities {
            effort_levels: LOW_TO_HIGH,
            web_search: CapabilitySupport::Supported,
            code_execution: CapabilitySupport::Unsupported,
            ..UNDOCUMENTED
        },
    },
    // DeepSeek: https://api-docs.deepseek.com/guides/thinking_mode; `none` turns thinking
    // off, `service_tier` is ignored and the cache is automatic.
    CapabilityRow {
        provider: "deepseek",
        models: &["deepseek-flash", "deepseek-v4-pro"],
        capabilities: ModelCapabilities {
            effort_levels: &[
                EffortLevel::None,
                EffortLevel::Low,
                EffortLevel::High,
                EffortLevel::Max,
            ],
            default_effort: Some(EffortLevel::High),
            tiers: STANDARD,
            compaction: CapabilitySupport::Unsupported,
            ..UNDOCUMENTED
        },
    },
    // Meta Muse: https://dev.meta.ai/docs/reasoning, /docs/muse-spark, /docs/muse-wonder and
    // /docs/muse-ember. `none` returns 400; per-model `xhigh` support is not tabulated, so the
    // range from `minimal` stands.
    CapabilityRow {
        provider: "muse",
        models: &["muse-wonder-1.0", "muse-ember-1.1", "muse-ember-1.0"],
        capabilities: ModelCapabilities {
            effort_levels: MINIMAL_TO_MAX,
            default_effort: Some(EffortLevel::Max),
            ..MUSE
        },
    },
    CapabilityRow {
        provider: "muse",
        models: &["muse-spark-1.3"],
        capabilities: ModelCapabilities {
            effort_levels: MINIMAL_TO_MAX,
            default_effort: Some(EffortLevel::High),
            ..MUSE
        },
    },
    CapabilityRow {
        provider: "muse",
        models: &["muse-spark-1.2", "muse-spark-1.1"],
        capabilities: ModelCapabilities {
            effort_levels: MINIMAL_TO_XHIGH,
            default_effort: Some(EffortLevel::High),
            ..MUSE
        },
    },
    // Mistral: https://docs.mistral.ai/inference/conversations/reasoning. Mistral 5 Flash and
    // Nano document no effort levels; Priority Tier and batch are priced on their cards.
    CapabilityRow {
        provider: "mistral",
        models: MISTRAL_LARGE_4_MODELS,
        capabilities: MISTRAL_LARGE_4,
    },
    CapabilityRow {
        provider: "mistral",
        models: &["mistral-5-flash", "mistral-5-0-flash", "mistral-5-nano", "mistral-5-0-nano"],
        capabilities: ModelCapabilities { tiers: STANDARD_PRIORITY_BATCH, ..UNDOCUMENTED },
    },
    CapabilityRow {
        provider: "mistral",
        models: &[
            "mistral-small-2603",
            "mistral-small-latest",
            "mistral-medium-3-5",
            "mistral-medium-latest",
        ],
        capabilities: ModelCapabilities {
            effort_levels: &[EffortLevel::None, EffortLevel::High],
            tiers: STANDARD_PRIORITY_BATCH,
            ..UNDOCUMENTED
        },
    },
    // GLM 5.3 and 5.3 Flash, which Mistral hosts (/inference/conversations/reasoning): low,
    // high and max; their tiers are not on a card.
    CapabilityRow {
        provider: "mistral",
        models: &["zai-glm-5-3", "zai-glm-5", "zai-glm-latest", "zai-glm-5-3-flash"],
        capabilities: ModelCapabilities {
            effort_levels: &[EffortLevel::Low, EffortLevel::High, EffortLevel::Max],
            ..UNDOCUMENTED
        },
    },
];

/// The row of `model` under `provider`: an exact ID, an ID with a snapshot date
/// (`-2026-12-11` or `-20261211`), or for Gemini an ID with the `models/` prefix.
fn find_row(provider: &str, model: &str) -> Option<&'static CapabilityRow> {
    let model = match provider {
        "gemini" | "gemini-live" => model.strip_prefix("models/").unwrap_or(model),
        _ => model,
    };
    let row_of =
        |id: &str| ROWS.iter().find(|row| row.provider == provider && row.models.contains(&id));
    row_of(model).or_else(|| {
        // `-2026-12-11` (OpenAI) or `-20261211` (Anthropic).
        let is_date = |suffix: &[u8]| match suffix.len() {
            11 => suffix.iter().enumerate().all(|(index, byte)| match index {
                0 | 5 | 8 => *byte == b'-',
                _ => byte.is_ascii_digit(),
            }),
            9 => suffix[0] == b'-' && suffix[1..].iter().all(u8::is_ascii_digit),
            _ => false,
        };
        let family = [11, 9].into_iter().find_map(|len| {
            let (family, suffix) = model.split_at_checked(model.len().checked_sub(len)?)?;
            is_date(suffix.as_bytes()).then_some(family)
        })?;
        row_of(family)
    })
}

/// Returns the capability row of `model` as served by `provider`, or `None` for a model ADK
/// has no row for.
///
/// `provider` is a catalog provider ID (`openai`, `anthropic`, `gemini`, `deepseek`, `muse`,
/// `mistral`). A dated snapshot (`gpt-6.3-astra-2026-12-11`, `claude-opus-5-5-20261101`)
/// resolves to its model, and Gemini's `models/` prefix is ignored. The context and output
/// limits come from [`PricingCatalog::standard`].
///
/// # Example
///
/// ```
/// use adk_core::{EffortLevel, ServiceTier};
/// use adk_model::catalog::{CapabilitySupport, RequestParameter, capabilities};
///
/// let astra = capabilities("openai", "gpt-6.3-astra-2026-12-11").unwrap();
/// assert_eq!(astra.default_effort, Some(EffortLevel::Medium));
/// assert!(!astra.accepts_effort(EffortLevel::None));
/// assert!(astra.rejects.contains(&RequestParameter::Temperature));
/// assert_eq!(astra.tiers, [ServiceTier::Standard, ServiceTier::Priority, ServiceTier::Batch]);
/// assert_eq!(astra.async_tools, CapabilitySupport::Supported);
/// assert_eq!(astra.cached_instructions, CapabilitySupport::Unsupported);
/// assert_eq!(astra.max_output_tokens, Some(128_000));
///
/// assert!(capabilities("openai", "my-fine-tune").is_none());
/// ```
pub fn capabilities(provider: &str, model: &str) -> Option<ModelCapabilities> {
    let row = find_row(provider, model)?;
    let pricing = PricingCatalog::standard();
    // An alias the pricing catalog does not list, such as `mistral-large`, takes the limits of
    // the first model of its row that it does list.
    let ids = || std::iter::once(model).chain(row.models.iter().copied());
    Some(ModelCapabilities {
        context_window_tokens: ids().find_map(|id| pricing.context_window(Some(provider), id)),
        max_output_tokens: ids().find_map(|id| {
            pricing.lookup(Some(provider), id).and_then(|price| price.max_output_tokens)
        }),
        ..row.capabilities
    })
}

/// Checks `effort` against the capability row of `model` and returns the level to send.
///
/// | Row | Result |
/// |-----|--------|
/// | No row, or a row that lists no levels | `effort` unchanged |
/// | `effort` is listed | `effort` |
/// | Not listed, [`EffortPolicy::Clamp`] | The nearest listed level ([`ModelCapabilities::nearest_effort`]), logged at debug level |
/// | Not listed, [`EffortPolicy::Refuse`] | An error |
///
/// # Errors
///
/// Under [`EffortPolicy::Refuse`], returns an `InvalidInput` error with code
/// `model.<provider>.effort_unsupported` when the model's row does not list `effort`.
///
/// # Example
///
/// ```
/// use adk_core::{EffortLevel, EffortPolicy};
/// use adk_model::catalog::validate_effort;
///
/// // Gemini 4 Carbon takes low, medium and high.
/// let sent = validate_effort("gemini", "gemini-4-carbon", EffortLevel::Max, EffortPolicy::Clamp)?;
/// assert_eq!(sent, EffortLevel::High);
///
/// let refused =
///     validate_effort("gemini", "gemini-4-carbon", EffortLevel::Max, EffortPolicy::Refuse)
///         .unwrap_err();
/// assert_eq!(refused.code, "model.gemini.effort_unsupported");
///
/// // A model without a row is sent the level asked for.
/// let sent = validate_effort("openai", "my-fine-tune", EffortLevel::Max, EffortPolicy::Refuse)?;
/// assert_eq!(sent, EffortLevel::Max);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
pub fn validate_effort(
    provider: &str,
    model: &str,
    effort: EffortLevel,
    policy: EffortPolicy,
) -> adk_core::Result<EffortLevel> {
    let Some(row) = find_row(provider, model) else {
        return Ok(effort);
    };
    let capabilities = &row.capabilities;
    if capabilities.accepts_effort(effort) {
        return Ok(effort);
    }
    if policy == EffortPolicy::Refuse {
        let code = match provider {
            "openai" => "model.openai.effort_unsupported",
            "anthropic" => "model.anthropic.effort_unsupported",
            "gemini" => "model.gemini.effort_unsupported",
            "deepseek" => "model.deepseek.effort_unsupported",
            "muse" => "model.muse.effort_unsupported",
            "mistral" => "model.mistral.effort_unsupported",
            "gemini-live" => "model.gemini-live.effort_unsupported",
            _ => "model.effort_unsupported",
        };
        let accepted = capabilities
            .effort_levels
            .iter()
            .copied()
            .map(EffortLevel::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            code,
            format!(
                "{model} does not accept reasoning effort {effort}; use one of {accepted}, or \
                 EffortPolicy::Clamp to send the nearest of them"
            ),
        )
        .with_provider(provider));
    }
    let nearest = capabilities.nearest_effort(effort);
    tracing::debug!(
        provider,
        model.name = model,
        effort.requested = %effort,
        effort.sent = %nearest,
        "reasoning effort clamped to the nearest level the model accepts"
    );
    Ok(nearest)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::catalog::{KNOWN_PROVIDERS, ModelLifecycle, lookup_model};
    use crate::pricing::PriceTier;

    #[test]
    fn every_model_has_one_row_under_a_known_provider() {
        let mut seen = HashSet::new();
        for row in ROWS {
            assert!(KNOWN_PROVIDERS.contains(&row.provider), "unknown provider {}", row.provider);
            assert!(!row.models.is_empty(), "a {} row names no model", row.provider);
            for model in row.models {
                assert!(
                    seen.insert((row.provider, *model)),
                    "{}/{model} has two rows",
                    row.provider
                );
            }
        }
    }

    #[test]
    fn rows_are_well_formed() {
        for row in ROWS {
            let capabilities = &row.capabilities;
            let name = format!("{}/{:?}", row.provider, row.models);
            assert!(
                capabilities.effort_levels.windows(2).all(|pair| pair[0] < pair[1]),
                "{name}: effort levels ascend without repeats"
            );
            if let Some(default) = capabilities.default_effort {
                assert!(capabilities.effort_levels.contains(&default), "{name}: default listed");
            }
            assert!(
                capabilities
                    .rejects
                    .iter()
                    .all(|parameter| !capabilities.ignores.contains(parameter)),
                "{name}: a parameter is refused or ignored, not both"
            );
            assert!(
                capabilities.tiers.is_empty()
                    || capabilities.tiers.contains(&ServiceTier::Standard),
                "{name}: known tiers include standard"
            );
            assert_eq!(
                (capabilities.context_window_tokens, capabilities.max_output_tokens),
                (None, None),
                "{name}: limits come from the pricing catalog"
            );
        }
    }

    #[test]
    fn no_row_describes_a_retired_model() {
        for row in ROWS {
            for model in row.models {
                if let Some(entry) = lookup_model(row.provider, model) {
                    assert_ne!(
                        entry.lifecycle,
                        ModelLifecycle::Retired,
                        "{}/{model}",
                        row.provider
                    );
                }
            }
        }
    }

    #[test]
    fn tiers_match_the_rate_cards() {
        // Tiers a row offers that no card prices, so a request for one is unbounded.
        const UNPRICED: &[(&str, ServiceTier, &str)] = &[
            ("gemini-3.8-flash", ServiceTier::Priority, "+75–100%, no per-model figure"),
            ("gemini-3.8-flash", ServiceTier::Batch, "batch published for Gemini 4 only"),
            ("gemini-3.5-flash-lite", ServiceTier::Priority, "+75–100%, no per-model figure"),
            ("gemini-3.5-flash-lite", ServiceTier::Batch, "batch published for Gemini 4 only"),
            ("gemini-3.6-flash", ServiceTier::Priority, "+75–100%, no per-model figure"),
        ];
        let pricing = PricingCatalog::standard();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        let mut checked = 0;
        for row in ROWS {
            for model in row.models {
                let card = pricing.rate_card(Some(row.provider), model);
                checked += usize::from(card.is_some());
                for (tier, priced) in [
                    (ServiceTier::Standard, PriceTier::Standard),
                    (ServiceTier::Priority, PriceTier::Priority),
                    (ServiceTier::Ultrafast, PriceTier::Ultrafast),
                    (ServiceTier::Flex, PriceTier::Flex),
                    (ServiceTier::Batch, PriceTier::Batch),
                ] {
                    // Without a card, the model's own price covers the standard tier only.
                    let Some(card) = card else {
                        if tier != ServiceTier::Standard {
                            let excused = UNPRICED.iter().any(|(m, t, _)| m == model && *t == tier);
                            assert!(
                                excused || !row.capabilities.tiers.contains(&tier),
                                "{}/{model} offers {tier:?} and has no rate card",
                                row.provider
                            );
                        }
                        continue;
                    };
                    let excused = UNPRICED.iter().any(|(m, t, _)| m == model && *t == tier);
                    assert_eq!(
                        row.capabilities.tiers.contains(&tier) && !excused,
                        card.tier_multiplier(priced, date).is_some(),
                        "{}/{model} {tier:?}",
                        row.provider
                    );
                }
            }
        }
        // The eight GPT-6, four Gemini 4, Helium, two Gemini Flash and four Claude 5 models,
        // and the Mistral rows.
        assert!(checked >= 19, "{checked} rows checked");
    }

    /// Every current text and live model of a provider with a capability table has a row.
    #[test]
    fn every_current_model_of_a_tabled_provider_has_a_row() {
        use crate::catalog::{MODEL_CATALOG, ModelLifecycle, ModelRole};

        // Earlier generations and models whose capability pages the research does not cover.
        const UNTABLED: &[&str] = &[
            "gemini-2.5-flash-lite",
            "gpt-6-cyber",
            "claude-mythos-5-2",
            "claude-mythos-5-1",
            "claude-mythos-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
            // Speech to speech, with no reasoning or tool parameters of its own.
            "muse-realtime-voice-1.0",
            // Superseded by gemini-live-1; its capability page is not in the research.
            "gemini-3.1-flash-live-preview",
        ];
        let tabled =
            ["openai", "anthropic", "gemini", "gemini-live", "deepseek", "muse", "mistral"];
        let missing: Vec<_> = MODEL_CATALOG
            .iter()
            .filter(|entry| {
                tabled.contains(&entry.provider)
                    && !UNTABLED.contains(&entry.model)
                    && matches!(entry.lifecycle, ModelLifecycle::Active | ModelLifecycle::Preview)
                    && matches!(
                        entry.role,
                        ModelRole::Balanced
                            | ModelRole::Flagship
                            | ModelRole::Economy
                            | ModelRole::Realtime
                    )
                    && find_row(entry.provider, entry.model).is_none()
            })
            .map(|entry| format!("{}/{}", entry.provider, entry.model))
            .collect();
        assert!(missing.is_empty(), "no capability row: {missing:?}");
    }

    #[test]
    fn the_spec_example_rows_are_tabulated() {
        use CapabilitySupport::{Beta, Supported, Unknown, Unsupported};
        use RequestParameter::{
            ExplicitCache, ForcedToolChoice, Temperature, ThinkingBudget, TopK, TopP,
        };
        use ServiceTier::{Batch, Flex, Priority, Standard};

        assert_eq!(
            capabilities("openai", "gpt-6.3-astra"),
            Some(ModelCapabilities {
                effort_levels: &[
                    EffortLevel::Low,
                    EffortLevel::Medium,
                    EffortLevel::High,
                    EffortLevel::XHigh,
                    EffortLevel::Max,
                ],
                default_effort: Some(EffortLevel::Medium),
                rejects: &[Temperature, TopP],
                ignores: &[],
                tiers: &[Standard, Priority, Batch],
                async_tools: Supported,
                persistent_reasoning: Beta,
                config_change: Supported,
                compaction: Supported,
                cached_instructions: Unsupported,
                message_phases: Supported,
                web_search: Unknown,
                code_execution: Unknown,
                computer_use: Unknown,
                audio_input: Supported,
                video_input: Supported,
                context_window_tokens: Some(922_000),
                max_output_tokens: Some(128_000),
            })
        );
        assert_eq!(
            capabilities("anthropic", "claude-opus-5-5"),
            Some(ModelCapabilities {
                effort_levels: &[
                    EffortLevel::Low,
                    EffortLevel::Medium,
                    EffortLevel::High,
                    EffortLevel::XHigh,
                    EffortLevel::Max,
                ],
                default_effort: Some(EffortLevel::Medium),
                rejects: &[Temperature, TopP, TopK, ThinkingBudget, ForcedToolChoice],
                ignores: &[],
                tiers: &[Standard, Priority, Batch],
                async_tools: Supported,
                persistent_reasoning: Unknown,
                config_change: Supported,
                compaction: Beta,
                cached_instructions: Unknown,
                message_phases: Unknown,
                web_search: Unknown,
                code_execution: Unknown,
                computer_use: Unknown,
                audio_input: Unknown,
                video_input: Unknown,
                context_window_tokens: Some(1_000_000),
                max_output_tokens: Some(128_000),
            })
        );
        assert_eq!(
            capabilities("gemini", "gemini-4-hydrogen"),
            Some(ModelCapabilities {
                effort_levels: &[
                    EffortLevel::Low,
                    EffortLevel::Medium,
                    EffortLevel::High,
                    EffortLevel::XHigh,
                ],
                default_effort: Some(EffortLevel::High),
                rejects: &[ThinkingBudget, ExplicitCache],
                ignores: &[Temperature, TopP, TopK],
                tiers: &[Standard, Priority, Flex, Batch],
                async_tools: Unknown,
                persistent_reasoning: Unknown,
                config_change: Unknown,
                compaction: Unsupported,
                cached_instructions: Unknown,
                message_phases: Unknown,
                web_search: Unknown,
                code_execution: Unknown,
                computer_use: Unknown,
                audio_input: Unknown,
                video_input: Unknown,
                context_window_tokens: Some(1_048_576),
                max_output_tokens: Some(65_536),
            })
        );
    }

    #[test]
    fn audio_and_video_input_are_gpt_6_3_astra_only_among_gpt_6() {
        use CapabilitySupport::{Supported, Unknown, Unsupported};

        let media = |provider: &str, model: &str| {
            let row = capabilities(provider, model).unwrap();
            (row.audio_input, row.video_input)
        };
        assert_eq!(media("openai", "gpt-6.3-astra-2026-12-11"), (Supported, Supported));
        for model in ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6-astra", "gpt-6.1-sol", "gpt-6-luna"] {
            assert_eq!(media("openai", model), (Unsupported, Unsupported), "{model}");
        }
        assert_eq!(media("openai", "gpt-5.6"), (Unknown, Unknown));
        assert_eq!(media("anthropic", "claude-sonnet-5-5"), (Unknown, Unknown));
    }

    /// Gemini Helium (<https://aistudio.google.com/docs/models/gemini-helium>): `minimal` to
    /// `xhigh` at `high` by default, `top_k` and explicit caches refused, in-range
    /// `temperature` and `top_p` ignored, every tier its rate card prices, and the shared
    /// 1,048,576-token window with 65,536 output tokens.
    #[test]
    fn gemini_helium_row_follows_its_model_page() {
        use RequestParameter::{ExplicitCache, Temperature, TopK, TopP};
        use ServiceTier::{Batch, Flex, Priority, Standard};

        let expected = Some(ModelCapabilities {
            effort_levels: &[
                EffortLevel::Minimal,
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High,
                EffortLevel::XHigh,
            ],
            default_effort: Some(EffortLevel::High),
            rejects: &[TopK, ExplicitCache],
            ignores: &[Temperature, TopP],
            tiers: &[Standard, Priority, Flex, Batch],
            async_tools: CapabilitySupport::Unknown,
            persistent_reasoning: CapabilitySupport::Unknown,
            config_change: CapabilitySupport::Unknown,
            compaction: CapabilitySupport::Unsupported,
            cached_instructions: CapabilitySupport::Unknown,
            message_phases: CapabilitySupport::Unknown,
            web_search: CapabilitySupport::Supported,
            code_execution: CapabilitySupport::Supported,
            computer_use: CapabilitySupport::Supported,
            audio_input: CapabilitySupport::Unknown,
            video_input: CapabilitySupport::Unknown,
            context_window_tokens: Some(1_048_576),
            max_output_tokens: Some(65_536),
        });
        assert_eq!(capabilities("gemini", "gemini-helium"), expected);
        assert_eq!(capabilities("gemini", "models/gemini-helium"), expected);
        for level in [EffortLevel::Minimal, EffortLevel::XHigh] {
            assert_eq!(
                validate_effort("gemini", "gemini-helium", level, EffortPolicy::Refuse).unwrap(),
                level
            );
        }
        let refused =
            validate_effort("gemini", "gemini-helium", EffortLevel::Max, EffortPolicy::Refuse)
                .unwrap_err();
        assert_eq!(refused.code, "model.gemini.effort_unsupported");
    }

    #[test]
    fn openai_rows_record_instruction_caching_and_message_phases() {
        use CapabilitySupport::{Supported, Unsupported};

        for row in ROWS.iter().filter(|row| row.provider == "openai") {
            let uncached = ["gpt-6.3-astra", "gpt-6.2-astra", "gpt-6.2-sol"];
            for model in row.models {
                let capabilities = capabilities("openai", model).unwrap();
                let instructions = if uncached.contains(model) { Unsupported } else { Supported };
                assert_eq!(
                    (capabilities.cached_instructions, capabilities.message_phases),
                    (instructions, Supported),
                    "{model}"
                );
            }
        }
    }

    #[test]
    fn clamping_sends_the_nearest_level_the_model_accepts() {
        use EffortLevel::{High, Low, Max, Medium, Minimal, XHigh};

        for (provider, model, asked, sent) in [
            ("openai", "gpt-6.3-astra", EffortLevel::None, Low),
            ("openai", "gpt-6.3-astra", Minimal, Low),
            // Equally near `none` and `low`, with no default: the higher.
            ("openai", "gpt-6-luna", Minimal, Low),
            ("anthropic", "claude-haiku-5-5", EffortLevel::None, Low),
            ("gemini", "gemini-4-carbon", XHigh, High),
            ("gemini", "gemini-4-hydrogen", Max, XHigh),
            ("gemini", "gemini-4-hydrogen", Minimal, Low),
            ("gemini", "gemini-helium", Max, XHigh),
            ("gemini", "gemini-helium", EffortLevel::None, Minimal),
            ("gemini", "gemini-3.5-flash-lite", EffortLevel::None, Minimal),
            // DeepSeek's own mapping: ties go toward its default, `high`.
            ("deepseek", "deepseek-flash", Minimal, Low),
            ("deepseek", "deepseek-flash", Medium, High),
            ("deepseek", "deepseek-flash", XHigh, High),
            ("muse", "muse-spark-1.3", EffortLevel::None, Minimal),
            ("muse", "muse-spark-1.2", Max, XHigh),
            ("mistral", "mistral-large-latest", EffortLevel::None, Low),
            ("mistral", "mistral-large-latest", Max, High),
            ("mistral", "mistral-small-latest", Minimal, EffortLevel::None),
            ("mistral", "mistral-small-latest", Low, High),
            // An accepted level, and a model without a row, pass unchanged.
            ("openai", "gpt-6.3-astra", Max, Max),
            ("openai", "my-fine-tune", Minimal, Minimal),
        ] {
            assert_eq!(
                validate_effort(provider, model, asked, EffortPolicy::Clamp).unwrap(),
                sent,
                "{provider}/{model} asked {asked}"
            );
        }
    }

    #[test]
    fn refusing_names_the_provider_in_the_code() {
        for row in ROWS {
            let capabilities = &row.capabilities;
            let model = row.models[0];
            for level in EffortLevel::ALL.iter().copied() {
                let result = validate_effort(row.provider, model, level, EffortPolicy::Refuse);
                if capabilities.accepts_effort(level) {
                    assert_eq!(result.unwrap(), level, "{}/{model} {level}", row.provider);
                    continue;
                }
                let error = result.unwrap_err();
                assert_eq!(
                    (error.code.to_string(), error.category, error.details.provider.as_deref()),
                    (
                        format!("model.{}.effort_unsupported", row.provider),
                        ErrorCategory::InvalidInput,
                        Some(row.provider)
                    ),
                    "{}/{model} {level}",
                    row.provider
                );
                assert!(!error.is_retryable());
            }
        }
    }

    #[test]
    fn snapshots_and_resource_prefixes_resolve_to_their_row() {
        for (provider, model, listed) in [
            ("openai", "gpt-6.3-astra-2026-12-11", "gpt-6.3-astra"),
            ("anthropic", "claude-opus-5-5-20261101", "claude-opus-5-5"),
            ("gemini", "models/gemini-4-hydrogen", "gemini-4-hydrogen"),
        ] {
            assert!(capabilities(provider, listed).is_some(), "{listed}");
            assert_eq!(capabilities(provider, model), capabilities(provider, listed), "{model}");
        }
        // Mistral Large 3 (`2512`), other releases, and other providers have no row.
        for (provider, model) in [
            ("mistral", "mistral-large-2512"),
            ("openai", "gpt-6.3-astra-pro"),
            ("openai", "gpt-6.3"),
            ("anthropic", "claude-opus-5-5-v2"),
            ("openrouter", "gpt-6.3-astra"),
        ] {
            assert!(capabilities(provider, model).is_none(), "{provider}/{model}");
        }
    }

    #[test]
    fn every_mistral_large_4_id_shares_the_row_and_its_limits() {
        let expected = Some(ModelCapabilities {
            context_window_tokens: Some(1_000_000),
            max_output_tokens: Some(1_000_000),
            ..MISTRAL_LARGE_4
        });
        for model in MISTRAL_LARGE_4_MODELS {
            assert_eq!(capabilities("mistral", model), expected, "{model}");
        }
    }

    #[test]
    fn capabilities_serialize_in_camel_case() {
        assert_eq!(
            serde_json::to_value(capabilities("muse", "muse-ember-1.0").unwrap()).unwrap(),
            serde_json::json!({
                "effortLevels": ["minimal", "low", "medium", "high", "xhigh", "max"],
                "defaultEffort": "max",
                "rejects": ["stopSequences", "penalties", "forcedToolChoice", "toolChoiceNone"],
                "ignores": [],
                "tiers": ["standard"],
                "asyncTools": "unsupported",
                "persistentReasoning": "unknown",
                "configChange": "unsupported",
                "compaction": "unsupported",
                "cachedInstructions": "unknown",
                "messagePhases": "unknown",
                "webSearch": "supported",
                "codeExecution": "supported",
                "computerUse": "supported",
                "audioInput": "unknown",
                "videoInput": "unknown",
                "contextWindowTokens": 1_048_576,
                "maxOutputTokens": 524_288,
            })
        );
        // An undocumented default is left out.
        let medium =
            serde_json::to_value(capabilities("mistral", "mistral-medium-3-5").unwrap()).unwrap();
        assert!(medium.get("defaultEffort").is_none());
    }
}
