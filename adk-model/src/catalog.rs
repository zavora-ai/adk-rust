//! Curated model identifiers, lifecycle metadata, and provider defaults.
//!
//! Provider catalogs change independently and often expose deployment-scoped or
//! account-scoped identifiers. This module therefore distinguishes curated ADK
//! recommendations from exhaustive provider discovery:
//!
//! - [`crate::catalog::recommended_model`] returns a stable ADK default only where a portable
//!   provider-level model ID exists.
//! - [`crate::catalog::lookup_model`] describes model IDs whose lifecycle ADK knows about.
//! - [`crate::catalog::validate_model_selection`] accepts unknown IDs so private, fine-tuned,
//!   newly released, and deployment-scoped models remain usable, but rejects
//!   identifiers known to be retired.
//! - [`crate::catalog::capabilities`] describes what a known model accepts and offers, and
//!   [`crate::catalog::validate_effort`] checks a reasoning effort against it.
//!
//! Azure AI, Amazon Bedrock, and Volcano Engine Ark intentionally have no
//! universal default. Their model or deployment identifiers vary by resource,
//! region, account, or endpoint and must be supplied explicitly.

use serde::{Deserialize, Serialize};

pub(crate) mod capability_table;
pub use capability_table::{
    CapabilitySupport, ModelCapabilities, RequestParameter, capabilities, validate_effort,
};

/// Date on which the bundled catalog was verified against provider documentation.
pub const CATALOG_AS_OF: &str = "2026-12-19";

/// Recommended Google Gemini model for general agent workloads.
///
/// Gemini Helium, generally available since 2026-12-18, which Google says succeeds Gemini 4
/// Hydrogen. `GeminiModel` refuses explicit context caching and sampling parameters on it
/// before sending and accepts every thinking level from `minimal` to `xhigh`; the model thinks
/// at `high` unless a request sets a level. Gemini 4 Hydrogen stays in the catalog for coding
/// and agentic work.
pub const GEMINI_DEFAULT: &str = "gemini-helium";
/// Recommended Gemini model for the hardest reasoning work.
pub const GEMINI_FLAGSHIP: &str = "gemini-4-carbon";
/// Recommended Gemini model for high-volume, cost-sensitive work.
pub const GEMINI_ECONOMY: &str = "gemini-3.5-flash-lite";
/// Recommended OpenAI model balancing capability, latency, and cost.
///
/// GPT-6.2 Sol, OpenAI's model for everyday work. OpenAI rejects `temperature` and `top_p` on
/// it, as on every model from 6.2 on.
pub const OPENAI_DEFAULT: &str = "gpt-6.2-sol";
/// Recommended OpenAI model for the hardest work.
pub const OPENAI_FLAGSHIP: &str = "gpt-6.3-astra";
/// Recommended OpenAI model for low-latency work and computer use.
pub const OPENAI_FAST: &str = "gpt-6.1-terra";
/// Recommended OpenAI model for high-volume, cost-sensitive work.
pub const OPENAI_ECONOMY: &str = "gpt-6-luna";
/// Recommended Anthropic model balancing capability, latency, and cost.
pub const ANTHROPIC_DEFAULT: &str = "claude-sonnet-5-5";
/// Recommended Anthropic model for the hardest work.
pub const ANTHROPIC_FLAGSHIP: &str = "claude-fable-5-2";
/// Recommended Anthropic model for deep reasoning at a lower price than the flagship.
pub const ANTHROPIC_REASONING: &str = "claude-opus-5-5";
/// Recommended Anthropic model for high-volume, cost-sensitive work.
pub const ANTHROPIC_ECONOMY: &str = "claude-haiku-5-5";
/// Output-token cap ADK requests when the caller sets none, from Claude models whose
/// output limit is 128,000 tokens: Claude 5, Opus 4.6 to 4.8 and Sonnet 4.6.
///
/// Thinking counts toward the cap, and Claude 5 models think on every turn, so a
/// small cap ends turns with `max_tokens` before the answer.
pub const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 64_000;
/// Output-token cap ADK requests from the models of [`ANTHROPIC_DEFAULT_MAX_TOKENS`] at
/// `xhigh` or `max` effort when the caller sets none: their output limit, because a turn
/// at those levels can spend more than 64,000 tokens on thinking alone.
pub const ANTHROPIC_DEEP_EFFORT_MAX_TOKENS: u32 = 128_000;
/// Output-token cap ADK requests from earlier Claude 4 models when the caller sets none;
/// every one of them accepts at least 32,000 output tokens.
pub const ANTHROPIC_CLAUDE_4_MAX_TOKENS: u32 = 32_000;
/// Output-token cap ADK requests from older or unrecognized Anthropic models.
pub const ANTHROPIC_LEGACY_MAX_TOKENS: u32 = 4_096;
/// Recommended DeepSeek model for general agent workloads.
///
/// This is the id the API reports back. The legacy `deepseek-v4-flash` is still
/// accepted and is served by this same model.
pub const DEEPSEEK_DEFAULT: &str = "deepseek-flash";
/// Recommended Groq production model.
pub const GROQ_DEFAULT: &str = "openai/gpt-oss-120b";
/// Recommended Meta Muse model for general agent workloads.
pub const MUSE_DEFAULT: &str = "muse-spark-1.3";
/// Recommended Meta Muse model for high-volume, cost-sensitive work.
///
/// Muse Ember 1.1, released 2026-12-07, at $0.07 / $0.35 per million tokens with no
/// long-context premium. Ember reasons at `max` unless a request sets a lower effort, and its
/// reasoning counts toward the output cap.
pub const MUSE_ECONOMY: &str = "muse-ember-1.1";
/// Recommended Meta Muse video model: `muse-video-2.0`, 4 to 30 seconds of 720p video with
/// audio at $0.08 per second.
pub const MUSE_VIDEO_DEFAULT: &str = "muse-video-2.0";
/// Recommended Meta Muse speech-to-speech model: `muse-realtime-voice-1.0`, at $0.02 per minute
/// of session time.
pub const MUSE_REALTIME_DEFAULT: &str = "muse-realtime-voice-1.0";
/// Suggested local Ollama model. The model must already be installed locally.
pub const OLLAMA_DEFAULT: &str = "qwen3.5";
/// Recommended OpenRouter model. Callers should use model discovery for user-facing pickers.
pub const OPENROUTER_DEFAULT: &str = "qwen/qwen3.7-max";
/// Recommended OpenCode model, routed on both Zen (`opencode`) and Go (`opencode-go`).
pub const OPENCODE_DEFAULT: &str = "deepseek-v4.1-flash";
/// Recommended Fireworks balanced model.
pub const FIREWORKS_DEFAULT: &str = "accounts/fireworks/models/kimi-k3";
/// Recommended Together AI balanced model.
pub const TOGETHER_DEFAULT: &str = "moonshotai/Kimi-K3.1-Pro";
/// Recommended Mistral general-purpose model alias.
pub const MISTRAL_DEFAULT: &str = "mistral-large-latest";
/// Recommended Perplexity Sonar model.
pub const PERPLEXITY_DEFAULT: &str = "sonar-pro";
/// Recommended Cerebras production model.
pub const CEREBRAS_DEFAULT: &str = "gpt-oss-120b";
/// Recommended SambaNova production model.
pub const SAMBANOVA_DEFAULT: &str = "gpt-oss-120b";
/// Recommended xAI model.
pub const XAI_DEFAULT: &str = "grok-4.7";
/// Recommended MiniMax model. Model IDs are case-sensitive.
pub const MINIMAX_DEFAULT: &str = "MiniMax-M3";
/// Recommended Zhipu model.
pub const ZHIPU_DEFAULT: &str = "glm-5.3";
/// Recommended Baidu Qianfan model.
pub const BAIDU_DEFAULT: &str = "ernie-5.1";
/// Recommended Cohere model.
pub const COHERE_DEFAULT: &str = "command-a-plus-05-2026";

/// Recommended OpenAI Realtime model.
pub const OPENAI_REALTIME_DEFAULT: &str = "gpt-realtime-2.1";
/// Recommended OpenAI GPT-Live model, served on the Live API (`v1/live/sessions`).
///
/// OpenAI documents US and EU data residency for `gpt-live-1` and `gpt-live-1.1` only, so a
/// deployment that needs residency selects `gpt-live-1.1`.
pub const OPENAI_LIVE_DEFAULT: &str = "gpt-live-1.2";
/// Recommended model on OpenAI's Decisions endpoint (`POST /v1/decisions`), its only model.
pub const OPENAI_DECISION_DEFAULT: &str = "gpt-6-luna";
/// Recommended Gemini Decisions model.
pub const GEMINI_DECISION_DEFAULT: &str = "gemini-decision-2";
/// Recommended Gemini Live model: GA since 2026-12-16, served over both Gemini Live
/// (`BidiGenerateContent`) and the Live Interactions API.
pub const GEMINI_LIVE_DEFAULT: &str = "gemini-live-1";
/// Recommended OpenAI live transcription model.
pub const OPENAI_LIVE_TRANSCRIPTION_DEFAULT: &str = "gpt-live-transcribe";
/// Recommended Gemini speech-to-text model.
pub const GEMINI_TRANSCRIPTION_DEFAULT: &str = GEMINI_DEFAULT;
/// Recommended Deepgram speech-to-text model.
pub const DEEPGRAM_DEFAULT: &str = "nova-3";
/// Recommended Cartesia text-to-speech model.
pub const CARTESIA_DEFAULT: &str = "sonic-3.5";
/// Recommended Gemini text-to-speech model.
pub const GEMINI_TTS_DEFAULT: &str = "gemini-3.8-flash-tts";
/// Recommended Gemini embedding model.
pub const GEMINI_EMBEDDING_DEFAULT: &str = "gemini-embedding-2";
/// Recommended OpenAI embedding model.
pub const OPENAI_EMBEDDING_DEFAULT: &str = "text-embedding-3-small";

/// Lifecycle state for a model identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelLifecycle {
    /// Generally available and suitable for production defaults.
    Active,
    /// Available as a preview and subject to shorter lifecycle guarantees.
    Preview,
    /// Still available in at least one supported tier, but migration is recommended.
    Deprecated,
    /// No longer available on the provider surface represented by the entry.
    Retired,
}

/// Intended workload role of a curated model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelRole {
    /// Balanced default for general agent workloads.
    Balanced,
    /// Highest-quality or flagship workload tier.
    Flagship,
    /// Cost- or latency-oriented workload tier.
    Economy,
    /// Low-latency bidirectional audio model.
    Realtime,
    /// Speech recognition or transcription model.
    Transcription,
    /// Speech generation model.
    Speech,
    /// Embedding model.
    Embedding,
    /// Image generation model.
    Image,
}

/// One curated model-catalog entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogEntry {
    /// Provider machine identifier.
    pub provider: &'static str,
    /// Exact provider model identifier.
    pub model: &'static str,
    /// Intended workload role.
    pub role: ModelRole,
    /// Current lifecycle state.
    pub lifecycle: ModelLifecycle,
    /// Recommended replacement: the model to migrate to from a deprecated or retired entry,
    /// or the successor the provider names for an entry it still serves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement: Option<&'static str>,
    /// Known shutdown date in ISO 8601 form.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown_date: Option<&'static str>,
    /// Whether ADK uses this entry as the provider's portable default.
    pub recommended_default: bool,
}

impl ModelCatalogEntry {
    const fn active(provider: &'static str, model: &'static str, role: ModelRole) -> Self {
        Self {
            provider,
            model,
            role,
            lifecycle: ModelLifecycle::Active,
            replacement: None,
            shutdown_date: None,
            recommended_default: false,
        }
    }

    const fn default(provider: &'static str, model: &'static str, role: ModelRole) -> Self {
        Self { recommended_default: true, ..Self::active(provider, model, role) }
    }

    const fn preview(provider: &'static str, model: &'static str, role: ModelRole) -> Self {
        Self {
            provider,
            model,
            role,
            lifecycle: ModelLifecycle::Preview,
            replacement: None,
            shutdown_date: None,
            recommended_default: false,
        }
    }

    /// A served entry whose provider names `replacement` as its successor.
    const fn superseded_by(self, replacement: &'static str) -> Self {
        Self { replacement: Some(replacement), ..self }
    }

    const fn obsolete(
        provider: &'static str,
        model: &'static str,
        lifecycle: ModelLifecycle,
        replacement: &'static str,
        shutdown_date: Option<&'static str>,
    ) -> Self {
        Self {
            provider,
            model,
            role: ModelRole::Balanced,
            lifecycle,
            replacement: Some(replacement),
            shutdown_date,
            recommended_default: false,
        }
    }
}

/// Providers known to the catalog, including deployment-scoped providers.
pub const KNOWN_PROVIDERS: &[&str] = &[
    "gemini",
    "openai",
    "anthropic",
    "deepseek",
    "groq",
    "muse",
    "ollama",
    "openrouter",
    "opencode",
    "opencode-go",
    "fireworks",
    "together",
    "mistral",
    "perplexity",
    "cerebras",
    "sambanova",
    "xai",
    "minimax",
    "zhipu",
    "baidu",
    "cohere",
    "azure-ai",
    "bedrock",
    "bytedance",
    "openai-realtime",
    "openai-live",
    "gemini-live",
    "openai-decisions",
    "gemini-decisions",
    "openai-transcription",
    "gemini-transcription",
    "deepgram",
    "cartesia",
    "gemini-tts",
    "gemini-embedding",
    "openai-embedding",
];

/// Curated model entries bundled with ADK-Rust.
pub const MODEL_CATALOG: &[ModelCatalogEntry] = &[
    // Gemini: https://aistudio.google.com/docs/models and /docs/deprecations, 2026-12-18;
    // Helium from /docs/models/gemini-helium, 2026-12-19.
    ModelCatalogEntry::default("gemini", GEMINI_DEFAULT, ModelRole::Balanced),
    // Google says Helium succeeds Hydrogen and states no deprecation of it.
    ModelCatalogEntry::active("gemini", "gemini-4-hydrogen", ModelRole::Balanced)
        .superseded_by("gemini-helium"),
    // Google calls 3.8 Flash previous-generation Flash and still serves it with no shutdown date;
    // its upgrade table names Hydrogen as the successor.
    ModelCatalogEntry::active("gemini", "gemini-3.8-flash", ModelRole::Balanced)
        .superseded_by("gemini-4-hydrogen"),
    ModelCatalogEntry::active("gemini", "gemini-4-neon", ModelRole::Flagship),
    ModelCatalogEntry::active("gemini", "gemini-4-carbon", ModelRole::Flagship),
    // Still served; the replacements are the ones Google's upgrade table names.
    ModelCatalogEntry::active("gemini", "gemini-3.6-flash", ModelRole::Balanced)
        .superseded_by("gemini-4-hydrogen"),
    ModelCatalogEntry::active("gemini", "gemini-3.5-flash-lite", ModelRole::Economy),
    ModelCatalogEntry::active("gemini", "gemini-2.5-flash-lite", ModelRole::Economy),
    ModelCatalogEntry::preview("gemini", "gemini-3.1-pro-preview", ModelRole::Flagship)
        .superseded_by("gemini-4-neon"),
    ModelCatalogEntry::active("gemini", "gemini-nano-banana-2.1", ModelRole::Image),
    ModelCatalogEntry::active("gemini", "gemini-3.1-flash-lite-image", ModelRole::Image),
    ModelCatalogEntry::active("gemini", "gemini-3-pro-image", ModelRole::Image),
    ModelCatalogEntry::default("gemini-embedding", GEMINI_EMBEDDING_DEFAULT, ModelRole::Embedding),
    // OpenAI: https://developers.openai.com/api/docs/models and /docs/deprecations, 2026-12-18.
    ModelCatalogEntry::default("openai", OPENAI_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("openai", "gpt-6.3-astra", ModelRole::Flagship),
    ModelCatalogEntry::active("openai", "gpt-6.2-astra", ModelRole::Flagship),
    ModelCatalogEntry::active("openai", "gpt-6.1-sol", ModelRole::Balanced),
    ModelCatalogEntry::active("openai", "gpt-6-astra", ModelRole::Flagship),
    // Released 2026-11-05 for authorised vulnerability work; requests need an organisation
    // in the Daybreak programme and `access_programs.cyber`.
    ModelCatalogEntry::active("openai", "gpt-6-cyber", ModelRole::Flagship),
    ModelCatalogEntry::active("openai", "gpt-6.1-terra", ModelRole::Balanced),
    ModelCatalogEntry::active("openai", "gpt-6-luna", ModelRole::Economy),
    ModelCatalogEntry::active("openai", "gpt-6-sol", ModelRole::Balanced),
    ModelCatalogEntry::active("openai", "gpt-5.6-terra", ModelRole::Balanced),
    ModelCatalogEntry::active("openai", "gpt-5.6-sol", ModelRole::Flagship),
    ModelCatalogEntry::active("openai", "gpt-5.6-luna", ModelRole::Economy),
    ModelCatalogEntry::active("openai", "gpt-5.6", ModelRole::Flagship),
    // Anthropic: https://platform.claude.com/docs/en/about-claude/models/overview and
    // /model-deprecations, 2026-11-17.
    ModelCatalogEntry::default("anthropic", ANTHROPIC_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("anthropic", "claude-fable-5-2", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-mythos-5-2", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-opus-5-5", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-haiku-5-5", ModelRole::Economy),
    ModelCatalogEntry::active("anthropic", "claude-fable-5-1", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-mythos-5-1", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-fable-5", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-mythos-5", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-opus-5", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-sonnet-5", ModelRole::Balanced),
    ModelCatalogEntry::active("anthropic", "claude-opus-4-8", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-opus-4-7", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-opus-4-6", ModelRole::Flagship),
    ModelCatalogEntry::active("anthropic", "claude-sonnet-4-6", ModelRole::Balanced),
    ModelCatalogEntry::active("anthropic", "claude-haiku-4-5", ModelRole::Economy),
    // DeepSeek: https://api-docs.deepseek.com/quick_start/pricing, 2026-12-18.
    ModelCatalogEntry::default("deepseek", DEEPSEEK_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("deepseek", "deepseek-v4-pro", ModelRole::Flagship),
    // Groq: https://console.groq.com/docs/models, 2026-11-17.
    ModelCatalogEntry::default("groq", GROQ_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("groq", "openai/gpt-oss-20b", ModelRole::Economy),
    ModelCatalogEntry::preview("groq", "openai/gpt-oss-safeguard-20b", ModelRole::Economy),
    ModelCatalogEntry::preview("groq", "qwen/qwen3.8-27b", ModelRole::Balanced),
    // Meta Muse: https://dev.meta.ai/docs/models and /docs/pricing-rate-limits, 2026-12-19.
    ModelCatalogEntry::default("muse", MUSE_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("muse", "muse-spark-1.2", ModelRole::Balanced),
    ModelCatalogEntry::active("muse", "muse-spark-1.1", ModelRole::Balanced),
    ModelCatalogEntry::active("muse", MUSE_ECONOMY, ModelRole::Economy),
    ModelCatalogEntry::active("muse", "muse-ember-1.0", ModelRole::Economy),
    ModelCatalogEntry::preview("muse", "muse-wonder-1.0", ModelRole::Flagship),
    ModelCatalogEntry::active("muse", "muse-image-2.0", ModelRole::Image),
    ModelCatalogEntry::active("muse", "muse-image-1.0", ModelRole::Image),
    // `ModelRole` gains a video role in 4.0; until then Video 2 is listed as an image model.
    ModelCatalogEntry::active("muse", MUSE_VIDEO_DEFAULT, ModelRole::Image),
    ModelCatalogEntry::active("muse", MUSE_REALTIME_DEFAULT, ModelRole::Realtime),
    ModelCatalogEntry::active("muse", "muse-voice-transcribe-1.0", ModelRole::Transcription),
    ModelCatalogEntry::active("muse", "sam-3.1", ModelRole::Image),
    ModelCatalogEntry::default("ollama", OLLAMA_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("openrouter", OPENROUTER_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("opencode", OPENCODE_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("opencode-go", OPENCODE_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("fireworks", FIREWORKS_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("together", TOGETHER_DEFAULT, ModelRole::Balanced),
    // Mistral: https://docs.mistral.ai/models/ and /getting-started/models/models_overview/,
    // 2026-12-19. Mistral 5 Flash and Nano entered Public Preview on 2026-12-17.
    ModelCatalogEntry::default("mistral", MISTRAL_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("mistral", "mistral-large-4", ModelRole::Flagship),
    ModelCatalogEntry::active("mistral", "mistral-large-4-0", ModelRole::Flagship),
    ModelCatalogEntry::active("mistral", "mistral-small-latest", ModelRole::Economy),
    ModelCatalogEntry::active("mistral", "mistral-small-2603", ModelRole::Economy),
    ModelCatalogEntry::preview("mistral", "mistral-5-flash", ModelRole::Balanced),
    ModelCatalogEntry::preview("mistral", "mistral-5-0-flash", ModelRole::Balanced),
    ModelCatalogEntry::preview("mistral", "mistral-5-nano", ModelRole::Economy),
    ModelCatalogEntry::preview("mistral", "mistral-5-0-nano", ModelRole::Economy),
    ModelCatalogEntry::default("perplexity", PERPLEXITY_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("cerebras", CEREBRAS_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("sambanova", SAMBANOVA_DEFAULT, ModelRole::Balanced),
    // xAI: https://docs.x.ai/docs/models, 2026-11-17.
    ModelCatalogEntry::default("xai", XAI_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("xai", "grok-4.6", ModelRole::Balanced),
    ModelCatalogEntry::active("xai", "grok-4.3", ModelRole::Economy),
    // The coding model xAI names as the replacement of grok-code-fast-1.
    ModelCatalogEntry::active("xai", "grok-build-0.1", ModelRole::Balanced),
    ModelCatalogEntry::default("minimax", MINIMAX_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("minimax", "MiniMax-M3.1-Flash", ModelRole::Economy),
    ModelCatalogEntry::default("zhipu", ZHIPU_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::active("zhipu", "glm-5.2", ModelRole::Balanced),
    ModelCatalogEntry::default("baidu", BAIDU_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("cohere", COHERE_DEFAULT, ModelRole::Balanced),
    ModelCatalogEntry::default("openai-realtime", OPENAI_REALTIME_DEFAULT, ModelRole::Realtime),
    ModelCatalogEntry::active("openai-realtime", "gpt-realtime-2.1-mini", ModelRole::Realtime),
    // GPT-Live: https://developers.openai.com/api/docs/models/gpt-live-1.2 and
    // /docs/deprecations, 2026-12-19. `gpt-live-1.1` is not deprecated.
    ModelCatalogEntry::default("openai-live", OPENAI_LIVE_DEFAULT, ModelRole::Realtime),
    ModelCatalogEntry::active("openai-live", "gpt-live-1.1", ModelRole::Realtime),
    // Gemini Live: `gemini-live-1` is GA since 2026-12-16 and `gemini-4-live` since 2026-12-02.
    ModelCatalogEntry::default("gemini-live", GEMINI_LIVE_DEFAULT, ModelRole::Realtime),
    ModelCatalogEntry::preview("gemini-live", "gemini-3.1-flash-live-preview", ModelRole::Realtime),
    ModelCatalogEntry::active("gemini-live", "gemini-4-live", ModelRole::Realtime),
    // Full-duplex audio with continuous 1 FPS video, v1beta since 2026-12-16, served only on
    // the Live Interactions API.
    ModelCatalogEntry::preview("gemini-live", "gemini-live-duplex-1", ModelRole::Realtime),
    // Decision models answer typed questions and bill input tokens only. `ModelRole` gains a
    // decision role in 4.0; until then the provider key names the endpoint.
    ModelCatalogEntry::default("openai-decisions", OPENAI_DECISION_DEFAULT, ModelRole::Economy),
    ModelCatalogEntry::default("gemini-decisions", GEMINI_DECISION_DEFAULT, ModelRole::Economy),
    ModelCatalogEntry::active("gemini-decisions", "gemini-decision-1", ModelRole::Economy),
    ModelCatalogEntry::default(
        "openai-transcription",
        OPENAI_LIVE_TRANSCRIPTION_DEFAULT,
        ModelRole::Transcription,
    ),
    ModelCatalogEntry::default(
        "gemini-transcription",
        GEMINI_TRANSCRIPTION_DEFAULT,
        ModelRole::Transcription,
    ),
    ModelCatalogEntry::default("deepgram", DEEPGRAM_DEFAULT, ModelRole::Transcription),
    ModelCatalogEntry::default("cartesia", CARTESIA_DEFAULT, ModelRole::Speech),
    ModelCatalogEntry::default("gemini-tts", GEMINI_TTS_DEFAULT, ModelRole::Speech),
    ModelCatalogEntry::active("gemini-tts", "gemini-3.8-flash-lite-tts", ModelRole::Speech),
    ModelCatalogEntry::default("openai-embedding", OPENAI_EMBEDDING_DEFAULT, ModelRole::Embedding),
    // ── Deprecated: still served, migration recommended ──
    // Since 2026-12-15 existing projects calling Argon are routed to Carbon at Carbon's rates,
    // and new projects cannot call it.
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-4-argon",
        ModelLifecycle::Deprecated,
        "gemini-4-carbon",
        None,
    ),
    // Gemini 3.7 Flash and 3.5 Flash are routed to their successors on the Gemini API;
    // Vertex AI retires Gemini 3.7 Flash on 2027-01-28.
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3.7-flash",
        ModelLifecycle::Deprecated,
        "gemini-3.8-flash",
        None,
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3.5-flash",
        ModelLifecycle::Deprecated,
        "gemini-3.6-flash",
        None,
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3.1-flash-lite",
        ModelLifecycle::Deprecated,
        "gemini-3.5-flash-lite",
        Some("2027-05-07"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3-flash-preview",
        ModelLifecycle::Deprecated,
        "gemini-3.6-flash",
        None,
    ),
    // Since 2026-12-01 the Gemini API routes 2.5 Pro to 3.8 Flash and 2.5 Flash to
    // 3.5 Flash-Lite; Google's upgrade table names Hydrogen as 2.5 Pro's successor.
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-pro",
        ModelLifecycle::Deprecated,
        "gemini-4-hydrogen",
        Some("2026-12-01"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-flash",
        ModelLifecycle::Deprecated,
        "gemini-3.5-flash-lite",
        Some("2026-12-01"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3.1-flash-image",
        ModelLifecycle::Deprecated,
        "gemini-nano-banana-2.1",
        None,
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-flash-image",
        ModelLifecycle::Deprecated,
        "gemini-3.1-flash-lite-image",
        Some("2027-03-15"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini-embedding",
        "gemini-embedding-001",
        ModelLifecycle::Deprecated,
        GEMINI_EMBEDDING_DEFAULT,
        Some("2028-05-14"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-4.1",
        ModelLifecycle::Deprecated,
        "gpt-6-luna",
        Some("2027-01-14"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-4.1-mini",
        ModelLifecycle::Deprecated,
        "gpt-6-luna",
        Some("2027-01-14"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-4o",
        ModelLifecycle::Deprecated,
        "gpt-6-luna",
        Some("2027-01-14"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-4o-mini",
        ModelLifecycle::Deprecated,
        "gpt-6-luna",
        Some("2027-01-14"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5.1",
        ModelLifecycle::Deprecated,
        "gpt-6.2-sol",
        Some("2027-04-01"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5.3-codex",
        ModelLifecycle::Deprecated,
        "gpt-6.2-sol",
        Some("2027-04-01"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5.4-nano",
        ModelLifecycle::Deprecated,
        "gpt-6-luna",
        Some("2027-04-01"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-opus-4-5",
        ModelLifecycle::Deprecated,
        "claude-opus-5-5",
        Some("2027-01-22"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-opus-4-5-20251101",
        ModelLifecycle::Deprecated,
        "claude-opus-5-5",
        Some("2027-01-22"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-mythos-preview",
        ModelLifecycle::Deprecated,
        "claude-mythos-5-2",
        None,
    ),
    // DeepSeek retired both models on 2026-09-10; the API still accepts their names, serves
    // them with `deepseek-flash` and bills them at its price.
    ModelCatalogEntry::obsolete(
        "deepseek",
        "deepseek-v4-flash",
        ModelLifecycle::Deprecated,
        DEEPSEEK_DEFAULT,
        Some("2026-09-10"),
    ),
    ModelCatalogEntry::obsolete(
        "deepseek",
        "deepseek-v4-flash-vision-exp",
        ModelLifecycle::Deprecated,
        DEEPSEEK_DEFAULT,
        Some("2026-09-10"),
    ),
    // Groq shut these down for free and developer tiers on 2026-08-16; enterprise
    // contracts still run them.
    ModelCatalogEntry::obsolete(
        "groq",
        "llama-3.3-70b-versatile",
        ModelLifecycle::Deprecated,
        GROQ_DEFAULT,
        Some("2026-08-16"),
    ),
    ModelCatalogEntry::obsolete(
        "groq",
        "llama-3.1-8b-instant",
        ModelLifecycle::Deprecated,
        "openai/gpt-oss-20b",
        Some("2026-08-16"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "mistral-medium-latest",
        ModelLifecycle::Deprecated,
        MISTRAL_DEFAULT,
        Some("2027-04-30"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "mistral-medium-3-5",
        ModelLifecycle::Deprecated,
        MISTRAL_DEFAULT,
        Some("2027-04-30"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "mistral-medium-3",
        ModelLifecycle::Deprecated,
        MISTRAL_DEFAULT,
        Some("2027-04-30"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "mistral-large-2512",
        ModelLifecycle::Deprecated,
        MISTRAL_DEFAULT,
        Some("2027-04-30"),
    ),
    ModelCatalogEntry::obsolete(
        "xai",
        "grok-code-fast-1",
        ModelLifecycle::Deprecated,
        "grok-build-0.1",
        Some("2026-05-15"),
    ),
    // Fireworks stopped serving Kimi K2.6 serverless on 2026-09-25; on-demand
    // deployments still run it.
    ModelCatalogEntry::obsolete(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        ModelLifecycle::Deprecated,
        FIREWORKS_DEFAULT,
        Some("2026-09-25"),
    ),
    ModelCatalogEntry::obsolete(
        "together",
        "MiniMaxAI/MiniMax-M2.7",
        ModelLifecycle::Deprecated,
        TOGETHER_DEFAULT,
        None,
    ),
    ModelCatalogEntry::obsolete(
        "minimax",
        "MiniMax-M2.7",
        ModelLifecycle::Deprecated,
        MINIMAX_DEFAULT,
        None,
    ),
    ModelCatalogEntry::obsolete(
        "cartesia",
        "sonic-2",
        ModelLifecycle::Deprecated,
        CARTESIA_DEFAULT,
        None,
    ),
    // OpenAI deprecated these on 2026-12-01 and shuts them down on 2027-06-01.
    ModelCatalogEntry::obsolete(
        "openai-live",
        "gpt-live-1",
        ModelLifecycle::Deprecated,
        "gpt-live-1.1",
        Some("2027-06-01"),
    ),
    ModelCatalogEntry::obsolete(
        "openai-realtime",
        "gpt-realtime-2",
        ModelLifecycle::Deprecated,
        OPENAI_REALTIME_DEFAULT,
        Some("2027-06-01"),
    ),
    // Deprecated on 2026-07-20.
    ModelCatalogEntry::obsolete(
        "openai-realtime",
        "gpt-realtime",
        ModelLifecycle::Deprecated,
        OPENAI_REALTIME_DEFAULT,
        Some("2027-01-20"),
    ),
    ModelCatalogEntry::obsolete(
        "openai-realtime",
        "gpt-realtime-mini",
        ModelLifecycle::Deprecated,
        "gpt-realtime-2.1-mini",
        Some("2027-01-20"),
    ),
    // Google lists `gemini-live-1` as the replacement of both and gives no shutdown date.
    ModelCatalogEntry::obsolete(
        "gemini-live",
        "gemini-3.8-live",
        ModelLifecycle::Deprecated,
        "gemini-live-1",
        None,
    ),
    ModelCatalogEntry::obsolete(
        "gemini-live",
        "gemini-3.8-live-extended-thinking",
        ModelLifecycle::Deprecated,
        "gemini-live-1",
        None,
    ),
    // Google named `gemini-3.8-live` as the replacement of each of these, and `gemini-live-1`
    // now replaces it in turn.
    ModelCatalogEntry::obsolete(
        "gemini-live",
        "gemini-2.5-flash-native-audio-preview-12-2025",
        ModelLifecycle::Deprecated,
        "gemini-live-1",
        Some("2027-03-31"),
    ),
    // ── Retired: requests fail ──
    // Vertex AI's name, shut down on 2026-12-13; AI Studio answers it with an error.
    ModelCatalogEntry::obsolete(
        "gemini-live",
        "gemini-live-2.5-flash-native-audio",
        ModelLifecycle::Retired,
        "gemini-live-1",
        Some("2026-12-13"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini-tts",
        "gemini-3.1-flash-tts-preview",
        ModelLifecycle::Retired,
        GEMINI_TTS_DEFAULT,
        Some("2026-12-18"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini-tts",
        "gemini-2.5-flash-preview-tts",
        ModelLifecycle::Retired,
        "gemini-3.8-flash-tts",
        Some("2026-12-18"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini-tts",
        "gemini-2.5-pro-preview-tts",
        ModelLifecycle::Retired,
        "gemini-3.8-flash-tts",
        Some("2026-12-18"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3.1-flash-lite-preview",
        ModelLifecycle::Retired,
        "gemini-3.5-flash-lite",
        Some("2026-05-25"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3-pro-preview",
        ModelLifecycle::Retired,
        "gemini-3.1-pro-preview",
        Some("2026-03-09"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3.1-flash-image-preview",
        ModelLifecycle::Retired,
        "gemini-nano-banana-2.1",
        Some("2026-06-25"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-3-pro-image-preview",
        ModelLifecycle::Retired,
        "gemini-3-pro-image",
        Some("2026-06-25"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-computer-use-preview-10-2025",
        ModelLifecycle::Retired,
        GEMINI_DEFAULT,
        Some("2026-07-28"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-flash-preview-09-2025",
        ModelLifecycle::Retired,
        "gemini-3.6-flash",
        Some("2026-02-17"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-flash-lite-preview-09-2025",
        ModelLifecycle::Retired,
        "gemini-3.5-flash-lite",
        Some("2026-03-31"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.0-flash",
        ModelLifecycle::Retired,
        "gemini-3.6-flash",
        Some("2026-06-01"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.0-flash-001",
        ModelLifecycle::Retired,
        "gemini-3.6-flash",
        Some("2026-06-01"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.0-flash-lite",
        ModelLifecycle::Retired,
        "gemini-3.5-flash-lite",
        Some("2026-06-01"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.0-flash-lite-001",
        ModelLifecycle::Retired,
        "gemini-3.5-flash-lite",
        Some("2026-06-01"),
    ),
    ModelCatalogEntry::obsolete(
        "gemini",
        "gemini-2.5-flash-image-preview",
        ModelLifecycle::Retired,
        "gemini-nano-banana-2.1",
        Some("2026-01-15"),
    ),
    // OpenAI shut these down on 2026-12-11; `gpt-5-pro` and `o3-pro` map to `gpt-6.2-sol`
    // with `reasoning.mode: "pro"`.
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5",
        ModelLifecycle::Retired,
        "gpt-6.2-sol",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5-mini",
        ModelLifecycle::Retired,
        "gpt-6.1-terra",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5-nano",
        ModelLifecycle::Retired,
        "gpt-6-luna",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-5-pro",
        ModelLifecycle::Retired,
        "gpt-6.2-sol",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "o3",
        ModelLifecycle::Retired,
        "gpt-6.2-sol",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "o3-pro",
        ModelLifecycle::Retired,
        "gpt-6.2-sol",
        Some("2026-12-11"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "gpt-4.1-nano",
        ModelLifecycle::Retired,
        "gpt-5.6-luna",
        Some("2026-10-23"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "o4-mini",
        ModelLifecycle::Retired,
        "gpt-5.6-terra",
        Some("2026-10-23"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "o3-mini",
        ModelLifecycle::Retired,
        "gpt-5.6-sol",
        Some("2026-10-23"),
    ),
    ModelCatalogEntry::obsolete(
        "openai",
        "o1",
        ModelLifecycle::Retired,
        "gpt-5.6-sol",
        Some("2026-10-23"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-sonnet-4-5",
        ModelLifecycle::Retired,
        ANTHROPIC_DEFAULT,
        Some("2026-11-30"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-sonnet-4-5-20250929",
        ModelLifecycle::Retired,
        ANTHROPIC_DEFAULT,
        Some("2026-11-30"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-opus-4-1",
        ModelLifecycle::Retired,
        "claude-opus-4-8",
        Some("2026-08-05"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-opus-4-1-20250805",
        ModelLifecycle::Retired,
        "claude-opus-4-8",
        Some("2026-08-05"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-opus-4-0",
        ModelLifecycle::Retired,
        "claude-opus-4-8",
        Some("2026-06-15"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-opus-4-20250514",
        ModelLifecycle::Retired,
        "claude-opus-4-8",
        Some("2026-06-15"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-sonnet-4-0",
        ModelLifecycle::Retired,
        ANTHROPIC_DEFAULT,
        Some("2026-06-15"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-sonnet-4-20250514",
        ModelLifecycle::Retired,
        ANTHROPIC_DEFAULT,
        Some("2026-06-15"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-3-7-sonnet-20250219",
        ModelLifecycle::Retired,
        ANTHROPIC_DEFAULT,
        Some("2026-02-19"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-3-5-haiku-20241022",
        ModelLifecycle::Retired,
        "claude-haiku-5-5",
        Some("2026-02-19"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-3-haiku-20240307",
        ModelLifecycle::Retired,
        "claude-haiku-5-5",
        Some("2026-04-20"),
    ),
    ModelCatalogEntry::obsolete(
        "anthropic",
        "claude-3-opus-20240229",
        ModelLifecycle::Retired,
        "claude-opus-4-8",
        Some("2026-01-05"),
    ),
    ModelCatalogEntry::obsolete(
        "groq",
        "meta-llama/llama-4-scout-17b-16e-instruct",
        ModelLifecycle::Retired,
        GROQ_DEFAULT,
        Some("2026-07-17"),
    ),
    ModelCatalogEntry::obsolete(
        "groq",
        "qwen/qwen3-32b",
        ModelLifecycle::Retired,
        GROQ_DEFAULT,
        Some("2026-07-17"),
    ),
    ModelCatalogEntry::obsolete(
        "deepseek",
        "deepseek-chat",
        ModelLifecycle::Retired,
        DEEPSEEK_DEFAULT,
        Some("2026-07-24"),
    ),
    ModelCatalogEntry::obsolete(
        "deepseek",
        "deepseek-reasoner",
        ModelLifecycle::Retired,
        "deepseek-v4-pro",
        Some("2026-07-24"),
    ),
    // Meta removed the Contributor checkpoints from the Model API on 2026-12-16.
    ModelCatalogEntry::obsolete(
        "muse",
        "muse-spark-1.3-contributor",
        ModelLifecycle::Retired,
        "muse-spark-1.3",
        Some("2026-12-16"),
    ),
    ModelCatalogEntry::obsolete(
        "muse",
        "muse-spark-1.2-contributor",
        ModelLifecycle::Retired,
        "muse-spark-1.2",
        Some("2026-12-16"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "mistral-medium-2508",
        ModelLifecycle::Retired,
        MISTRAL_DEFAULT,
        Some("2026-08-31"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "mistral-medium-2505",
        ModelLifecycle::Retired,
        MISTRAL_DEFAULT,
        Some("2026-08-31"),
    ),
    // Mistral shuts Codestral 25.08 down on 2026-12-31 and names no replacement; Mistral Small 4
    // unifies Devstral, so the catalog points there.
    ModelCatalogEntry::obsolete(
        "mistral",
        "codestral-2508",
        ModelLifecycle::Retired,
        "mistral-small-latest",
        Some("2026-12-31"),
    ),
    ModelCatalogEntry::obsolete(
        "mistral",
        "codestral-latest",
        ModelLifecycle::Retired,
        "mistral-small-latest",
        Some("2026-12-31"),
    ),
    ModelCatalogEntry::obsolete(
        "cerebras",
        "llama-3.3-70b",
        ModelLifecycle::Retired,
        CEREBRAS_DEFAULT,
        None,
    ),
    ModelCatalogEntry::obsolete(
        "gemini-live",
        "gemini-live-2.5-flash-preview",
        ModelLifecycle::Retired,
        "gemini-live-1",
        Some("2025-12-09"),
    ),
    ModelCatalogEntry::obsolete(
        "minimax",
        "minimax-m2.7",
        ModelLifecycle::Retired,
        MINIMAX_DEFAULT,
        None,
    ),
    ModelCatalogEntry::obsolete("baidu", "ernie-5", ModelLifecycle::Retired, BAIDU_DEFAULT, None),
];

/// Return the curated portable default for a provider.
///
/// Returns `None` for deployment-scoped providers (`azure-ai`, `bedrock`, and
/// `bytedance`) and unknown providers.
pub fn recommended_model(provider: &str) -> Option<&'static str> {
    match provider {
        "gemini" => Some(GEMINI_DEFAULT),
        "openai" => Some(OPENAI_DEFAULT),
        "anthropic" => Some(ANTHROPIC_DEFAULT),
        "deepseek" => Some(DEEPSEEK_DEFAULT),
        "groq" => Some(GROQ_DEFAULT),
        "muse" => Some(MUSE_DEFAULT),
        "ollama" => Some(OLLAMA_DEFAULT),
        "openrouter" => Some(OPENROUTER_DEFAULT),
        "opencode" | "opencode-go" => Some(OPENCODE_DEFAULT),
        "fireworks" => Some(FIREWORKS_DEFAULT),
        "together" => Some(TOGETHER_DEFAULT),
        "mistral" => Some(MISTRAL_DEFAULT),
        "perplexity" => Some(PERPLEXITY_DEFAULT),
        "cerebras" => Some(CEREBRAS_DEFAULT),
        "sambanova" => Some(SAMBANOVA_DEFAULT),
        "xai" => Some(XAI_DEFAULT),
        "minimax" => Some(MINIMAX_DEFAULT),
        "zhipu" => Some(ZHIPU_DEFAULT),
        "baidu" => Some(BAIDU_DEFAULT),
        "cohere" => Some(COHERE_DEFAULT),
        "openai-realtime" => Some(OPENAI_REALTIME_DEFAULT),
        "openai-live" => Some(OPENAI_LIVE_DEFAULT),
        "gemini-live" => Some(GEMINI_LIVE_DEFAULT),
        "openai-decisions" => Some(OPENAI_DECISION_DEFAULT),
        "gemini-decisions" => Some(GEMINI_DECISION_DEFAULT),
        "openai-transcription" => Some(OPENAI_LIVE_TRANSCRIPTION_DEFAULT),
        "gemini-transcription" => Some(GEMINI_TRANSCRIPTION_DEFAULT),
        "deepgram" => Some(DEEPGRAM_DEFAULT),
        "cartesia" => Some(CARTESIA_DEFAULT),
        "gemini-tts" => Some(GEMINI_TTS_DEFAULT),
        "gemini-embedding" => Some(GEMINI_EMBEDDING_DEFAULT),
        "openai-embedding" => Some(OPENAI_EMBEDDING_DEFAULT),
        _ => None,
    }
}

/// Returns the output-token cap ADK requests from an Anthropic model when the
/// caller sets none.
///
/// A platform prefix such as `us.anthropic.` is ignored.
///
/// | Model | Cap |
/// |-------|-----|
/// | Claude 5 (`claude-fable-5*`, `claude-mythos-5*`, `claude-opus-5*`, `claude-sonnet-5*`, `claude-haiku-5*`), `claude-opus-4-6` to `claude-opus-4-8`, `claude-sonnet-4-6` | [`ANTHROPIC_DEFAULT_MAX_TOKENS`] |
/// | Other `claude-opus-*`, `claude-sonnet-*`, `claude-haiku-*`, `claude-fable-*`, `claude-mythos-*` | [`ANTHROPIC_CLAUDE_4_MAX_TOKENS`] |
/// | Older and unrecognized identifiers | [`ANTHROPIC_LEGACY_MAX_TOKENS`], which every model accepts |
///
/// # Example
///
/// ```
/// use adk_model::catalog::{
///     ANTHROPIC_CLAUDE_4_MAX_TOKENS, ANTHROPIC_DEFAULT_MAX_TOKENS, ANTHROPIC_LEGACY_MAX_TOKENS,
///     anthropic_default_max_tokens,
/// };
///
/// assert_eq!(anthropic_default_max_tokens("claude-opus-5-5"), ANTHROPIC_DEFAULT_MAX_TOKENS);
/// assert_eq!(anthropic_default_max_tokens("claude-haiku-4-5"), ANTHROPIC_CLAUDE_4_MAX_TOKENS);
/// assert_eq!(anthropic_default_max_tokens("claude-3-5-haiku-20241022"), ANTHROPIC_LEGACY_MAX_TOKENS);
/// ```
pub fn anthropic_default_max_tokens(model: &str) -> u32 {
    let family = model.find("claude-").map_or("", |start| &model[start + "claude-".len()..]);
    let large_output = [
        "fable-5",
        "mythos-5",
        "opus-5",
        "sonnet-5",
        "haiku-5",
        "opus-4-6",
        "opus-4-7",
        "opus-4-8",
        "sonnet-4-6",
    ];
    if large_output.iter().any(|prefix| family.starts_with(prefix)) {
        ANTHROPIC_DEFAULT_MAX_TOKENS
    } else if ["opus-", "sonnet-", "haiku-", "fable-", "mythos-"]
        .iter()
        .any(|prefix| family.starts_with(prefix))
    {
        ANTHROPIC_CLAUDE_4_MAX_TOKENS
    } else {
        ANTHROPIC_LEGACY_MAX_TOKENS
    }
}

/// Returns the output-token cap ADK requests from an Anthropic model at `xhigh` or `max`
/// effort when the caller sets none.
///
/// A model whose default is [`ANTHROPIC_DEFAULT_MAX_TOKENS`] gets
/// [`ANTHROPIC_DEEP_EFFORT_MAX_TOKENS`]; every other model keeps
/// [`anthropic_default_max_tokens`].
///
/// # Example
///
/// ```
/// use adk_model::catalog::{
///     ANTHROPIC_CLAUDE_4_MAX_TOKENS, ANTHROPIC_DEEP_EFFORT_MAX_TOKENS,
///     anthropic_deep_effort_max_tokens,
/// };
///
/// assert_eq!(anthropic_deep_effort_max_tokens("claude-fable-5-2"), ANTHROPIC_DEEP_EFFORT_MAX_TOKENS);
/// assert_eq!(anthropic_deep_effort_max_tokens("claude-opus-4-5"), ANTHROPIC_CLAUDE_4_MAX_TOKENS);
/// ```
pub fn anthropic_deep_effort_max_tokens(model: &str) -> u32 {
    match anthropic_default_max_tokens(model) {
        ANTHROPIC_DEFAULT_MAX_TOKENS => ANTHROPIC_DEEP_EFFORT_MAX_TOKENS,
        other => other,
    }
}

/// Return whether a provider requires an account-, endpoint-, or deployment-specific model ID.
pub fn requires_explicit_model(provider: &str) -> bool {
    matches!(provider, "azure-ai" | "bedrock" | "bytedance")
}

/// Look up lifecycle metadata for a provider model ID.
///
/// Gemini's optional `models/` resource prefix is ignored for catalog lookup.
pub fn lookup_model(provider: &str, model: &str) -> Option<&'static ModelCatalogEntry> {
    let normalized = if matches!(provider, "gemini" | "gemini-live" | "gemini-decisions") {
        model.strip_prefix("models/").unwrap_or(model)
    } else {
        model
    };
    MODEL_CATALOG.iter().find(|entry| entry.provider == provider && entry.model == normalized)
}

/// Validate a model selection without preventing newly released or private IDs.
///
/// Unknown IDs are accepted deliberately. Known retired IDs return an error;
/// known deprecated IDs remain usable so provider-plan exceptions and staged
/// migrations are not broken.
pub fn validate_model_selection(provider: &str, model: &str) -> adk_core::Result<()> {
    if model.trim().is_empty() {
        return Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Model,
            adk_core::ErrorCategory::InvalidInput,
            "model.catalog.empty_model",
            format!(
                "model ID for provider '{provider}' is empty; pass an explicit model or deployment ID"
            ),
        )
        .with_provider(provider));
    }
    if let Some(entry) = lookup_model(provider, model)
        && entry.lifecycle == ModelLifecycle::Retired
    {
        let replacement = entry.replacement.unwrap_or("a current provider model");
        return Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Model,
            adk_core::ErrorCategory::InvalidInput,
            "model.catalog.retired_model",
            format!(
                "model '{model}' is retired for provider '{provider}'; use '{replacement}' instead"
            ),
        )
        .with_provider(provider));
    }
    Ok(())
}

/// Emit a structured warning for a known deprecated or retired model.
///
/// Runtime constructors call this advisory helper instead of rejecting IDs to
/// preserve existing applications and provider-plan exceptions. Scaffolding
/// and validation tools should use [`crate::catalog::validate_model_selection`] to prevent new
/// projects from starting on a retired model.
pub fn warn_if_obsolete(provider: &str, model: &str) {
    if let Some(entry) = lookup_model(provider, model)
        && matches!(entry.lifecycle, ModelLifecycle::Deprecated | ModelLifecycle::Retired)
    {
        tracing::warn!(
            provider,
            model,
            lifecycle = ?entry.lifecycle,
            replacement = entry.replacement,
            shutdown_date = entry.shutdown_date,
            "configured model is obsolete"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn entries_are_unique() {
        let mut seen = HashSet::new();
        for entry in MODEL_CATALOG {
            assert!(
                seen.insert((entry.provider, entry.model)),
                "duplicate catalog entry: {entry:?}"
            );
        }
    }

    #[test]
    fn every_portable_default_is_active_and_catalogued() {
        for provider in KNOWN_PROVIDERS {
            let Some(model) = recommended_model(provider) else {
                assert!(requires_explicit_model(provider));
                continue;
            };
            let entry = lookup_model(provider, model)
                .unwrap_or_else(|| panic!("default {provider}/{model} is missing from catalog"));
            assert!(
                matches!(entry.lifecycle, ModelLifecycle::Active | ModelLifecycle::Preview),
                "obsolete default: {entry:?}"
            );
            assert!(entry.recommended_default, "default entry is not marked as default: {entry:?}");
        }
    }

    #[test]
    fn current_claude_models_are_active() {
        for (model, role) in [
            ("claude-fable-5-2", ModelRole::Flagship),
            ("claude-mythos-5-2", ModelRole::Flagship),
            ("claude-fable-5-1", ModelRole::Flagship),
            ("claude-opus-5-5", ModelRole::Flagship),
            ("claude-haiku-5-5", ModelRole::Economy),
        ] {
            assert_eq!(
                lookup_model("anthropic", model),
                Some(&ModelCatalogEntry::active("anthropic", model, role)),
                "{model}"
            );
            assert!(validate_model_selection("anthropic", model).is_ok());
        }
        assert_eq!(
            lookup_model("anthropic", "claude-sonnet-5-5"),
            Some(&ModelCatalogEntry::default(
                "anthropic",
                "claude-sonnet-5-5",
                ModelRole::Balanced
            ))
        );
    }

    #[test]
    fn superseded_models_name_a_current_replacement() {
        for (provider, model, lifecycle, replacement) in [
            ("gemini", "gemini-3.7-flash", ModelLifecycle::Deprecated, "gemini-3.8-flash"),
            ("openai", "gpt-5", ModelLifecycle::Retired, "gpt-6.2-sol"),
            ("openai", "o4-mini", ModelLifecycle::Retired, "gpt-5.6-terra"),
            ("anthropic", "claude-sonnet-4-5", ModelLifecycle::Retired, "claude-sonnet-5-5"),
            (
                "anthropic",
                "claude-sonnet-4-5-20250929",
                ModelLifecycle::Retired,
                "claude-sonnet-5-5",
            ),
            ("anthropic", "claude-opus-4-5", ModelLifecycle::Deprecated, "claude-opus-5-5"),
            (
                "anthropic",
                "claude-opus-4-5-20251101",
                ModelLifecycle::Deprecated,
                "claude-opus-5-5",
            ),
            ("anthropic", "claude-opus-4-1-20250805", ModelLifecycle::Retired, "claude-opus-4-8"),
            (
                "mistral",
                "mistral-medium-latest",
                ModelLifecycle::Deprecated,
                "mistral-large-latest",
            ),
            ("groq", "qwen/qwen3-32b", ModelLifecycle::Retired, "openai/gpt-oss-120b"),
        ] {
            let entry = lookup_model(provider, model).unwrap_or_else(|| panic!("{model}"));
            assert_eq!(
                (entry.lifecycle, entry.replacement),
                (lifecycle, Some(replacement)),
                "{provider}/{model}"
            );
        }
        // Every replacement is a catalogued model still offered: a migration hint never sends a
        // caller to another deprecated, retired or unknown model.
        for entry in MODEL_CATALOG {
            let Some(replacement) = entry.replacement else { continue };
            let target = lookup_model(entry.provider, replacement);
            assert!(
                target.is_some_and(|target| matches!(
                    target.lifecycle,
                    ModelLifecycle::Active | ModelLifecycle::Preview
                )),
                "{}/{} names {replacement}, which is {:?}",
                entry.provider,
                entry.model,
                target.map(|target| target.lifecycle)
            );
        }
    }

    #[test]
    fn anthropic_max_tokens_default_fits_the_model_generation() {
        for model in [
            ANTHROPIC_DEFAULT,
            "claude-opus-5-5",
            "claude-fable-5-1",
            "claude-haiku-5-5",
            "claude-opus-4-8",
            "us.anthropic.claude-sonnet-4-6",
        ] {
            assert_eq!(
                anthropic_default_max_tokens(model),
                ANTHROPIC_DEFAULT_MAX_TOKENS,
                "{model}"
            );
            assert_eq!(
                anthropic_deep_effort_max_tokens(model),
                ANTHROPIC_DEEP_EFFORT_MAX_TOKENS,
                "{model}"
            );
        }
        for model in [
            "claude-mythos-preview",
            "claude-opus-4-1-20250805",
            "claude-opus-4-5",
            "claude-haiku-4-5",
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        ] {
            assert_eq!(
                anthropic_default_max_tokens(model),
                ANTHROPIC_CLAUDE_4_MAX_TOKENS,
                "{model}"
            );
            assert_eq!(
                anthropic_deep_effort_max_tokens(model),
                ANTHROPIC_CLAUDE_4_MAX_TOKENS,
                "{model}"
            );
        }
        for model in ["claude-3-5-haiku-20241022", "claude-3-opus-20240229", "my-proxy-model"] {
            assert_eq!(anthropic_default_max_tokens(model), ANTHROPIC_LEGACY_MAX_TOKENS, "{model}");
        }
    }

    #[test]
    fn unknown_and_private_models_remain_usable() {
        assert!(validate_model_selection("openai", "ft:gpt-private:team:model").is_ok());
        assert!(validate_model_selection("azure-ai", "my-production-deployment").is_ok());
    }

    #[test]
    fn retired_model_reports_replacement() {
        let error = validate_model_selection("gemini", "models/gemini-2.0-flash")
            .expect_err("retired model must be rejected by explicit validation");
        assert!(error.to_string().contains("gemini-3.6-flash"));
    }

    /// Anthropic retired Claude Sonnet 4.5 on 2026-11-30 and retires Claude Opus 4.5 on
    /// 2027-01-22; both the alias and the dated snapshot carry the lifecycle.
    #[test]
    fn anthropic_lifecycles_follow_the_published_retirements() {
        for model in ["claude-sonnet-4-5", "claude-sonnet-4-5-20250929"] {
            assert_eq!(
                lookup_model("anthropic", model),
                Some(&ModelCatalogEntry::obsolete(
                    "anthropic",
                    model,
                    ModelLifecycle::Retired,
                    "claude-sonnet-5-5",
                    Some("2026-11-30"),
                )),
                "{model}"
            );
            let error = validate_model_selection("anthropic", model)
                .expect_err("a retired Claude model is rejected by explicit validation");
            assert_eq!(error.code, "model.catalog.retired_model");
            assert!(error.message.contains("claude-sonnet-5-5"), "{}", error.message);
        }
        for model in ["claude-opus-4-5", "claude-opus-4-5-20251101"] {
            assert_eq!(
                lookup_model("anthropic", model),
                Some(&ModelCatalogEntry::obsolete(
                    "anthropic",
                    model,
                    ModelLifecycle::Deprecated,
                    "claude-opus-5-5",
                    Some("2027-01-22"),
                )),
                "{model}"
            );
            assert!(validate_model_selection("anthropic", model).is_ok(), "{model}");
        }
    }

    /// Vertex AI shut its 2.5 native-audio name down on 2026-12-13, and AI Studio never served
    /// it, so both 2.5 Live names are rejected.
    #[test]
    fn live_catalog_rejects_the_retired_2_5_models() {
        let vertex = lookup_model("gemini-live", "models/gemini-live-2.5-flash-native-audio")
            .expect("Vertex Live model should be catalogued");
        assert_eq!(
            vertex,
            &ModelCatalogEntry::obsolete(
                "gemini-live",
                "gemini-live-2.5-flash-native-audio",
                ModelLifecycle::Retired,
                "gemini-live-1",
                Some("2026-12-13"),
            )
        );

        for model in ["gemini-live-2.5-flash-native-audio", "gemini-live-2.5-flash-preview"] {
            let error = validate_model_selection("gemini-live", model)
                .expect_err("a retired Live model must be rejected");
            assert!(error.to_string().contains("gemini-live-1"), "{model}: {error}");
        }
    }

    /// `gemini-live-1` is the default; Google lists it as the replacement of 3.1 Flash Live
    /// Preview and both 3.8 Live models.
    #[test]
    fn live_catalog_lists_the_default_the_ga_models_and_the_deprecated_3_8_models() {
        for (model, entry) in [
            (
                "models/gemini-live-1",
                ModelCatalogEntry::default("gemini-live", GEMINI_LIVE_DEFAULT, ModelRole::Realtime),
            ),
            (
                "gemini-3.1-flash-live-preview",
                ModelCatalogEntry::preview(
                    "gemini-live",
                    "gemini-3.1-flash-live-preview",
                    ModelRole::Realtime,
                ),
            ),
            (
                "gemini-4-live",
                ModelCatalogEntry::active("gemini-live", "gemini-4-live", ModelRole::Realtime),
            ),
            (
                "models/gemini-3.8-live",
                ModelCatalogEntry::obsolete(
                    "gemini-live",
                    "gemini-3.8-live",
                    ModelLifecycle::Deprecated,
                    "gemini-live-1",
                    None,
                ),
            ),
            (
                "gemini-3.8-live-extended-thinking",
                ModelCatalogEntry::obsolete(
                    "gemini-live",
                    "gemini-3.8-live-extended-thinking",
                    ModelLifecycle::Deprecated,
                    "gemini-live-1",
                    None,
                ),
            ),
        ] {
            assert_eq!(lookup_model("gemini-live", model), Some(&entry), "{model}");
            assert!(validate_model_selection("gemini-live", model).is_ok(), "{model}");
        }
    }

    #[test]
    fn every_entry_names_a_known_provider_and_each_provider_one_default() {
        for entry in MODEL_CATALOG {
            assert!(KNOWN_PROVIDERS.contains(&entry.provider), "unknown provider: {entry:?}");
        }
        for provider in KNOWN_PROVIDERS {
            let defaults: Vec<&str> = MODEL_CATALOG
                .iter()
                .filter(|entry| entry.provider == *provider && entry.recommended_default)
                .map(|entry| entry.model)
                .collect();
            let expected: Vec<&str> = recommended_model(provider).into_iter().collect();
            assert_eq!(defaults, expected, "{provider}");
        }
    }

    /// A deprecated entry whose shutdown date has passed is retired, unless the provider still
    /// answers the ID on some surface; each exception names that surface. A retired entry's
    /// shutdown date has passed, unless the catalog retires it ahead of an announced shutdown;
    /// each exception names that shutdown.
    #[test]
    fn lifecycles_agree_with_their_shutdown_dates() {
        let date = |value: &str| {
            chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .unwrap_or_else(|error| panic!("{value} is not an ISO 8601 date: {error}"))
        };
        let as_of = date(CATALOG_AS_OF);
        let still_answered = [
            // The Gemini API routes both to a current model.
            ("gemini", "gemini-2.5-pro"),
            ("gemini", "gemini-2.5-flash"),
            // The API accepts both names and serves them with `deepseek-flash`.
            ("deepseek", "deepseek-v4-flash"),
            ("deepseek", "deepseek-v4-flash-vision-exp"),
            // Enterprise contracts still run them.
            ("groq", "llama-3.3-70b-versatile"),
            ("groq", "llama-3.1-8b-instant"),
            // xAI lists it with Grok Build's prices.
            ("xai", "grok-code-fast-1"),
            // On-demand deployments still run it.
            ("fireworks", "accounts/fireworks/models/kimi-k2p6"),
        ];
        let retired_ahead = [
            // Mistral shuts both down on 2026-12-31; retired now so a release cut before that
            // date does not offer them after it.
            ("mistral", "codestral-2508"),
            ("mistral", "codestral-latest"),
        ];
        for entry in MODEL_CATALOG {
            let shutdown = entry.shutdown_date.map(date);
            match entry.lifecycle {
                ModelLifecycle::Active | ModelLifecycle::Preview => {
                    assert_eq!(shutdown, None, "a served entry has no shutdown date: {entry:?}");
                }
                ModelLifecycle::Deprecated => {
                    assert!(entry.replacement.is_some(), "{entry:?}");
                    let answered = still_answered.contains(&(entry.provider, entry.model));
                    assert!(
                        shutdown.is_none_or(|shutdown| shutdown > as_of) || answered,
                        "past its shutdown date on {CATALOG_AS_OF}; mark it retired: {entry:?}"
                    );
                }
                ModelLifecycle::Retired => {
                    assert!(entry.replacement.is_some(), "{entry:?}");
                    let ahead = retired_ahead.contains(&(entry.provider, entry.model));
                    assert!(
                        shutdown.is_none_or(|shutdown| shutdown <= as_of) || ahead,
                        "retired before its shutdown date: {entry:?}"
                    );
                    assert!(
                        !ahead || shutdown.is_some_and(|shutdown| shutdown > as_of),
                        "past its announced shutdown; drop it from `retired_ahead`: {entry:?}"
                    );
                }
            }
        }
    }

    /// Every default of a provider whose list prices the pricing catalog carries resolves to a
    /// price, so a cost cap admits it. `GEMINI_LIVE_DEFAULT` is priced by modality, which the
    /// token catalog cannot carry (see `UNPRICED_DEFAULTS`).
    #[test]
    fn priced_provider_defaults_resolve_in_the_pricing_catalog() {
        let pricing = crate::pricing::PricingCatalog::standard();
        for (provider, model) in [
            ("gemini", GEMINI_DEFAULT),
            ("openai", OPENAI_DEFAULT),
            ("anthropic", ANTHROPIC_DEFAULT),
            ("deepseek", DEEPSEEK_DEFAULT),
            ("groq", GROQ_DEFAULT),
            ("muse", MUSE_DEFAULT),
            ("mistral", MISTRAL_DEFAULT),
            ("xai", XAI_DEFAULT),
            ("openai-live", OPENAI_LIVE_DEFAULT),
            ("openai-decisions", OPENAI_DECISION_DEFAULT),
            ("gemini-decisions", GEMINI_DECISION_DEFAULT),
        ] {
            assert_eq!(recommended_model(provider), Some(model), "{provider}");
            let entry = lookup_model(provider, model).expect("defaults are catalogued");
            assert_eq!(entry.lifecycle, ModelLifecycle::Active, "{provider}/{model}");
            assert!(
                pricing.lookup(Some(provider), model).is_some()
                    || pricing.rate_card(Some(provider), model).is_some(),
                "{provider}/{model} has no price"
            );
        }
        // The Decisions endpoints bill input only, on cards of their own.
        for (provider, model) in
            [("openai-decisions", "gpt-6-luna"), ("gemini-decisions", "gemini-decision-1")]
        {
            let card = pricing.rate_card(Some(provider), model).expect("decision card");
            assert_eq!(card.standard().rates.output, 0.0, "{provider}/{model}");
        }
        // Every Live model in the catalog bills session time.
        for entry in MODEL_CATALOG.iter().filter(|entry| entry.provider == "openai-live") {
            let card = pricing.rate_card(Some("openai-live"), entry.model).expect("Live card");
            assert!(card.duration_rates().is_some(), "{}", entry.model);
        }
    }

    /// Every `*_DEFAULT` constant is priced, or recorded here as unpriced with the reason.
    #[test]
    fn every_default_is_priced_or_a_recorded_exception() {
        use adk_core::{UsageUnit, UsageVector};

        let pricing = crate::pricing::PricingCatalog::standard();
        let priced = |provider: &str, model: &str| {
            let per_unit = [UsageUnit::Images, UsageUnit::VideoMillis, UsageUnit::AudioMillis]
                .into_iter()
                .any(|unit| {
                    let units = UsageVector::new().with(unit, 1_000);
                    pricing.unit_cost_micro_usd(Some(provider), model, &units).is_some()
                });
            pricing.lookup(Some(provider), model).is_some()
                || pricing.rate_card(Some(provider), model).is_some()
                || per_unit
        };
        let mut mismatched = Vec::new();
        for (name, provider, model) in [
            ("GEMINI_DEFAULT", "gemini", GEMINI_DEFAULT),
            ("OPENAI_DEFAULT", "openai", OPENAI_DEFAULT),
            ("ANTHROPIC_DEFAULT", "anthropic", ANTHROPIC_DEFAULT),
            ("DEEPSEEK_DEFAULT", "deepseek", DEEPSEEK_DEFAULT),
            ("GROQ_DEFAULT", "groq", GROQ_DEFAULT),
            ("MUSE_DEFAULT", "muse", MUSE_DEFAULT),
            ("MUSE_VIDEO_DEFAULT", "muse", MUSE_VIDEO_DEFAULT),
            ("MUSE_REALTIME_DEFAULT", "muse", MUSE_REALTIME_DEFAULT),
            ("MISTRAL_DEFAULT", "mistral", MISTRAL_DEFAULT),
            ("XAI_DEFAULT", "xai", XAI_DEFAULT),
            ("OPENAI_LIVE_DEFAULT", "openai-live", OPENAI_LIVE_DEFAULT),
            ("OPENAI_DECISION_DEFAULT", "openai-decisions", OPENAI_DECISION_DEFAULT),
            ("GEMINI_DECISION_DEFAULT", "gemini-decisions", GEMINI_DECISION_DEFAULT),
            ("GEMINI_TRANSCRIPTION_DEFAULT", "gemini", GEMINI_TRANSCRIPTION_DEFAULT),
            ("OPENAI_REALTIME_DEFAULT", "openai", OPENAI_REALTIME_DEFAULT),
            ("OPENAI_LIVE_TRANSCRIPTION_DEFAULT", "openai", OPENAI_LIVE_TRANSCRIPTION_DEFAULT),
            ("GEMINI_TTS_DEFAULT", "gemini", GEMINI_TTS_DEFAULT),
            ("GEMINI_EMBEDDING_DEFAULT", "gemini", GEMINI_EMBEDDING_DEFAULT),
            ("OPENAI_EMBEDDING_DEFAULT", "openai", OPENAI_EMBEDDING_DEFAULT),
            ("GEMINI_LIVE_DEFAULT", "gemini", GEMINI_LIVE_DEFAULT),
            ("OLLAMA_DEFAULT", "ollama", OLLAMA_DEFAULT),
            ("OPENROUTER_DEFAULT", "openrouter", OPENROUTER_DEFAULT),
            ("OPENCODE_DEFAULT", "opencode", OPENCODE_DEFAULT),
            ("FIREWORKS_DEFAULT", "fireworks", FIREWORKS_DEFAULT),
            ("TOGETHER_DEFAULT", "together", TOGETHER_DEFAULT),
            ("PERPLEXITY_DEFAULT", "perplexity", PERPLEXITY_DEFAULT),
            ("CEREBRAS_DEFAULT", "cerebras", CEREBRAS_DEFAULT),
            ("SAMBANOVA_DEFAULT", "sambanova", SAMBANOVA_DEFAULT),
            ("MINIMAX_DEFAULT", "minimax", MINIMAX_DEFAULT),
            ("ZHIPU_DEFAULT", "zhipu", ZHIPU_DEFAULT),
            ("BAIDU_DEFAULT", "baidu", BAIDU_DEFAULT),
            ("COHERE_DEFAULT", "cohere", COHERE_DEFAULT),
            ("DEEPGRAM_DEFAULT", "deepgram", DEEPGRAM_DEFAULT),
            ("CARTESIA_DEFAULT", "cartesia", CARTESIA_DEFAULT),
        ] {
            let recorded = UNPRICED_DEFAULTS.iter().any(|(unpriced, _)| *unpriced == name);
            if priced(provider, model) == recorded {
                mismatched.push(format!("{name} ({provider}/{model})"));
            }
        }
        assert!(
            mismatched.is_empty(),
            "price these or record them in UNPRICED_DEFAULTS, and drop a recorded exception once \
             it is priced: {mismatched:?}"
        );
    }

    /// Defaults the standard catalog does not price, each with the reason.
    const UNPRICED_DEFAULTS: &[(&str, &str)] = &[
        (
            "GEMINI_LIVE_DEFAULT",
            "rates differ by modality (audio output $12.00, text $4.50 per million tokens) and \
             the token catalog carries one; adk-realtime's InteractionsPricing prices it",
        ),
        ("OPENAI_REALTIME_DEFAULT", "audio token rates are not in the research notes"),
        ("OPENAI_LIVE_TRANSCRIPTION_DEFAULT", "no rate in the research notes"),
        ("GEMINI_TTS_DEFAULT", "speech output rates are not in the research notes"),
        ("OPENAI_EMBEDDING_DEFAULT", "embedding rates are not in the research notes"),
        ("OLLAMA_DEFAULT", "local inference, priced at zero by provider"),
        ("OPENROUTER_DEFAULT", "the router bills the upstream model's price"),
        ("OPENCODE_DEFAULT", "OpenCode Go is a subscription; Zen bills the upstream price"),
        ("FIREWORKS_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("TOGETHER_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("PERPLEXITY_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("CEREBRAS_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("SAMBANOVA_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("MINIMAX_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("ZHIPU_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("BAIDU_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("COHERE_DEFAULT", "OpenAI-compatible preset with no rate in the research notes"),
        ("DEEPGRAM_DEFAULT", "speech providers in adk-audio price their own calls"),
        ("CARTESIA_DEFAULT", "speech providers in adk-audio price their own calls"),
    ];

    /// The role constants name active, priced models of their provider, never the default.
    #[test]
    fn role_constants_name_active_priced_models() {
        let pricing = crate::pricing::PricingCatalog::standard();
        for (provider, model) in [
            ("gemini", GEMINI_FLAGSHIP),
            ("gemini", GEMINI_ECONOMY),
            ("openai", OPENAI_FLAGSHIP),
            ("openai", OPENAI_FAST),
            ("openai", OPENAI_ECONOMY),
            ("anthropic", ANTHROPIC_FLAGSHIP),
            ("anthropic", ANTHROPIC_REASONING),
            ("anthropic", ANTHROPIC_ECONOMY),
            ("muse", MUSE_ECONOMY),
        ] {
            let entry = lookup_model(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} is missing from the catalog"));
            assert_eq!(
                (entry.lifecycle, entry.recommended_default),
                (ModelLifecycle::Active, false),
                "{provider}/{model}"
            );
            assert!(
                pricing.lookup(Some(provider), model).is_some()
                    || pricing.rate_card(Some(provider), model).is_some(),
                "{provider}/{model} has no price"
            );
        }
    }

    /// Gemini Helium and GPT-6.2 Sol are the defaults; the previous defaults and Gemini 4
    /// Hydrogen stay active, and the deprecated 3.7 Flash still names 3.8 Flash, the model
    /// Google routes it to.
    #[test]
    fn defaults_are_helium_and_gpt_6_2_sol() {
        assert_eq!(
            (GEMINI_DEFAULT, OPENAI_DEFAULT, GEMINI_TRANSCRIPTION_DEFAULT),
            ("gemini-helium", "gpt-6.2-sol", GEMINI_DEFAULT)
        );
        assert_eq!(recommended_model("gemini"), Some("gemini-helium"));
        let flash_3_7 = lookup_model("gemini", "gemini-3.7-flash").expect("3.7 Flash");
        assert_eq!(flash_3_7.replacement, Some("gemini-3.8-flash"));
        for (provider, model) in [
            ("gemini", "gemini-3.8-flash"),
            ("gemini", "gemini-4-hydrogen"),
            ("openai", "gpt-6.1-sol"),
        ] {
            let entry = lookup_model(provider, model).expect("previous default is catalogued");
            assert_eq!(
                (entry.lifecycle, entry.recommended_default),
                (ModelLifecycle::Active, false),
                "{provider}/{model}"
            );
            assert!(validate_model_selection(provider, model).is_ok(), "{provider}/{model}");
        }
    }

    /// `gpt-6-cyber` and `gemini-live-duplex-1` are listed, so a selection of either names
    /// its lifecycle instead of an unknown model.
    #[test]
    fn specialised_and_duplex_models_are_listed() {
        assert_eq!(
            lookup_model("openai", "gpt-6-cyber"),
            Some(&ModelCatalogEntry::active("openai", "gpt-6-cyber", ModelRole::Flagship))
        );
        assert_eq!(
            lookup_model("gemini-live", "models/gemini-live-duplex-1"),
            Some(&ModelCatalogEntry::preview(
                "gemini-live",
                "gemini-live-duplex-1",
                ModelRole::Realtime
            ))
        );
        assert!(
            crate::pricing::PricingCatalog::standard()
                .lookup(Some("openai"), "gpt-6-cyber")
                .is_some()
        );
    }

    #[test]
    fn openai_catalog_lists_6_x_live_and_decision_models() {
        for (provider, model, entry) in [
            (
                "openai",
                "gpt-6.3-astra",
                ModelCatalogEntry::active("openai", "gpt-6.3-astra", ModelRole::Flagship),
            ),
            (
                "openai",
                "gpt-6.2-astra",
                ModelCatalogEntry::active("openai", "gpt-6.2-astra", ModelRole::Flagship),
            ),
            (
                "openai",
                OPENAI_DEFAULT,
                ModelCatalogEntry::default("openai", "gpt-6.2-sol", ModelRole::Balanced),
            ),
            (
                "openai",
                "gpt-6.1-sol",
                ModelCatalogEntry::active("openai", "gpt-6.1-sol", ModelRole::Balanced),
            ),
            (
                "openai-live",
                OPENAI_LIVE_DEFAULT,
                ModelCatalogEntry::default("openai-live", "gpt-live-1.2", ModelRole::Realtime),
            ),
            (
                "openai-live",
                "gpt-live-1.1",
                ModelCatalogEntry::active("openai-live", "gpt-live-1.1", ModelRole::Realtime),
            ),
            (
                "openai-live",
                "gpt-live-1",
                ModelCatalogEntry::obsolete(
                    "openai-live",
                    "gpt-live-1",
                    ModelLifecycle::Deprecated,
                    "gpt-live-1.1",
                    Some("2027-06-01"),
                ),
            ),
            (
                "openai-decisions",
                OPENAI_DECISION_DEFAULT,
                ModelCatalogEntry::default("openai-decisions", "gpt-6-luna", ModelRole::Economy),
            ),
            (
                "openai-realtime",
                "gpt-realtime-2",
                ModelCatalogEntry::obsolete(
                    "openai-realtime",
                    "gpt-realtime-2",
                    ModelLifecycle::Deprecated,
                    "gpt-realtime-2.1",
                    Some("2027-06-01"),
                ),
            ),
        ] {
            assert_eq!(lookup_model(provider, model), Some(&entry), "{provider}/{model}");
            assert!(validate_model_selection(provider, model).is_ok(), "{provider}/{model}");
        }
    }

    /// OpenAI shut the GPT-5 generation and o3 down on 2026-12-11.
    #[test]
    fn retired_gpt_5_models_are_rejected_with_their_successor() {
        for (model, replacement) in [
            ("gpt-5", "gpt-6.2-sol"),
            ("gpt-5-mini", "gpt-6.1-terra"),
            ("gpt-5-nano", "gpt-6-luna"),
            ("gpt-5-pro", "gpt-6.2-sol"),
            ("o3", "gpt-6.2-sol"),
            ("o3-pro", "gpt-6.2-sol"),
        ] {
            assert_eq!(
                lookup_model("openai", model),
                Some(&ModelCatalogEntry::obsolete(
                    "openai",
                    model,
                    ModelLifecycle::Retired,
                    replacement,
                    Some("2026-12-11"),
                )),
                "{model}"
            );
            let error = validate_model_selection("openai", model)
                .expect_err("a retired OpenAI model is rejected by explicit validation");
            assert_eq!(error.code, "model.catalog.retired_model");
            assert!(error.message.contains(replacement), "{}", error.message);
        }
    }

    #[test]
    fn gemini_catalog_follows_the_december_changes() {
        for (provider, model, entry) in [
            (
                "gemini",
                GEMINI_DEFAULT,
                ModelCatalogEntry::default("gemini", "gemini-helium", ModelRole::Balanced),
            ),
            (
                "gemini",
                "models/gemini-4-hydrogen",
                ModelCatalogEntry::active("gemini", "gemini-4-hydrogen", ModelRole::Balanced)
                    .superseded_by("gemini-helium"),
            ),
            (
                "gemini",
                "models/gemini-3.8-flash",
                ModelCatalogEntry::active("gemini", "gemini-3.8-flash", ModelRole::Balanced)
                    .superseded_by("gemini-4-hydrogen"),
            ),
            (
                "gemini",
                "gemini-4-argon",
                ModelCatalogEntry::obsolete(
                    "gemini",
                    "gemini-4-argon",
                    ModelLifecycle::Deprecated,
                    "gemini-4-carbon",
                    None,
                ),
            ),
            (
                "gemini",
                "models/gemini-3.6-flash",
                ModelCatalogEntry::active("gemini", "gemini-3.6-flash", ModelRole::Balanced)
                    .superseded_by("gemini-4-hydrogen"),
            ),
            (
                "gemini",
                "gemini-3.1-pro-preview",
                ModelCatalogEntry::preview("gemini", "gemini-3.1-pro-preview", ModelRole::Flagship)
                    .superseded_by("gemini-4-neon"),
            ),
            (
                "gemini-decisions",
                GEMINI_DECISION_DEFAULT,
                ModelCatalogEntry::default(
                    "gemini-decisions",
                    "gemini-decision-2",
                    ModelRole::Economy,
                ),
            ),
            (
                "gemini-decisions",
                "models/gemini-decision-1",
                ModelCatalogEntry::active(
                    "gemini-decisions",
                    "gemini-decision-1",
                    ModelRole::Economy,
                ),
            ),
        ] {
            assert_eq!(lookup_model(provider, model), Some(&entry), "{provider}/{model}");
            assert!(validate_model_selection(provider, model).is_ok(), "{provider}/{model}");
        }
        for model in [
            "gemini-3.1-flash-tts-preview",
            "gemini-2.5-flash-preview-tts",
            "gemini-2.5-pro-preview-tts",
        ] {
            let entry = lookup_model("gemini-tts", model).expect("TTS preview is catalogued");
            assert_eq!(
                (entry.lifecycle, entry.shutdown_date),
                (ModelLifecycle::Retired, Some("2026-12-18")),
                "{model}"
            );
            assert!(validate_model_selection("gemini-tts", model).is_err(), "{model}");
        }
    }

    /// DeepSeek retired V4 Flash and its vision experiment on 2026-09-10 and still answers
    /// both names with `deepseek-flash`.
    #[test]
    fn retired_deepseek_models_stay_usable_under_their_names() {
        for model in ["deepseek-v4-flash", "deepseek-v4-flash-vision-exp"] {
            assert_eq!(
                lookup_model("deepseek", model),
                Some(&ModelCatalogEntry::obsolete(
                    "deepseek",
                    model,
                    ModelLifecycle::Deprecated,
                    DEEPSEEK_DEFAULT,
                    Some("2026-09-10"),
                )),
                "{model}"
            );
            assert!(validate_model_selection("deepseek", model).is_ok(), "{model}");
        }
    }

    /// Meta's December models are active and priced, and the Contributor checkpoints Meta
    /// removed on 2026-12-16 are rejected with their standard model.
    #[test]
    fn muse_catalog_follows_the_december_models() {
        use adk_core::{ModalityUsage, UsageUnit, UsageVector};

        for (model, role) in [
            (MUSE_ECONOMY, ModelRole::Economy),
            ("muse-image-2.0", ModelRole::Image),
            (MUSE_VIDEO_DEFAULT, ModelRole::Image),
            (MUSE_REALTIME_DEFAULT, ModelRole::Realtime),
        ] {
            assert_eq!(
                lookup_model("muse", model),
                Some(&ModelCatalogEntry::active("muse", model, role)),
                "{model}"
            );
        }
        let pricing = crate::pricing::PricingCatalog::standard();
        let one = |unit| UsageVector::new().with(unit, 1_000);
        assert_eq!(
            pricing.unit_cost_micro_usd(Some("muse"), "muse-image-2.0", &one(UsageUnit::Images)),
            Some(10_000_000)
        );
        assert_eq!(
            pricing.unit_cost_micro_usd(
                Some("muse"),
                MUSE_VIDEO_DEFAULT,
                &one(UsageUnit::VideoMillis)
            ),
            Some(80_000)
        );
        let voice = pricing.rate_card(Some("muse"), MUSE_REALTIME_DEFAULT).expect("voice card");
        let mut minute = ModalityUsage::default();
        minute.duration_active_ms = 60_000;
        let cost = voice.cost_usd(&minute, &crate::pricing::PriceContext::new()).unwrap();
        assert!((cost - 0.02).abs() < 1e-12, "{cost}");

        for (model, replacement) in [
            ("muse-spark-1.3-contributor", "muse-spark-1.3"),
            ("muse-spark-1.2-contributor", "muse-spark-1.2"),
        ] {
            assert_eq!(
                lookup_model("muse", model),
                Some(&ModelCatalogEntry::obsolete(
                    "muse",
                    model,
                    ModelLifecycle::Retired,
                    replacement,
                    Some("2026-12-16"),
                )),
                "{model}"
            );
            let error = validate_model_selection("muse", model).expect_err("retired");
            assert!(error.message.contains(replacement), "{}", error.message);
            assert!(pricing.lookup(Some("muse"), model).is_none(), "{model} stays unpriced");
        }
    }

    /// Mistral shuts Codestral 25.08 down on 2026-12-31 and names no replacement: the catalog
    /// retires both IDs in favour of Mistral Small 4, a served and priced entry, and drops their
    /// prices, so selection refuses them and a cost cap prices neither.
    #[test]
    fn codestral_is_retired_in_favour_of_small_4() {
        let pricing = crate::pricing::PricingCatalog::standard();
        for model in ["codestral-2508", "codestral-latest"] {
            assert_eq!(
                lookup_model("mistral", model),
                Some(&ModelCatalogEntry::obsolete(
                    "mistral",
                    model,
                    ModelLifecycle::Retired,
                    "mistral-small-latest",
                    Some("2026-12-31"),
                )),
                "{model}"
            );
            let error = validate_model_selection("mistral", model).expect_err("retired");
            assert_eq!(
                (error.code, error.message),
                (
                    "model.catalog.retired_model",
                    format!(
                        "model '{model}' is retired for provider 'mistral'; use 'mistral-small-latest' instead"
                    ),
                ),
            );
            assert!(pricing.lookup(Some("mistral"), model).is_none(), "{model} stays unpriced");
        }
        assert_eq!(
            lookup_model("mistral", "mistral-small-latest"),
            Some(&ModelCatalogEntry::active("mistral", "mistral-small-latest", ModelRole::Economy)),
        );
        assert!(pricing.lookup(Some("mistral"), "mistral-small-latest").is_some());
    }

    /// Mistral 5 is in Public Preview and Large 4 and Small 4 are listed under their dated IDs.
    #[test]
    fn mistral_catalog_follows_the_december_models() {
        let pricing = crate::pricing::PricingCatalog::standard();
        for (model, entry) in [
            (
                "mistral-5-flash",
                ModelCatalogEntry::preview("mistral", "mistral-5-flash", ModelRole::Balanced),
            ),
            (
                "mistral-5-0-nano",
                ModelCatalogEntry::preview("mistral", "mistral-5-0-nano", ModelRole::Economy),
            ),
            (
                "mistral-large-4-0",
                ModelCatalogEntry::active("mistral", "mistral-large-4-0", ModelRole::Flagship),
            ),
            (
                "mistral-small-2603",
                ModelCatalogEntry::active("mistral", "mistral-small-2603", ModelRole::Economy),
            ),
        ] {
            assert_eq!(lookup_model("mistral", model), Some(&entry), "{model}");
            assert!(validate_model_selection("mistral", model).is_ok(), "{model}");
        }
        for model in [
            "mistral-5-flash",
            "mistral-5-0-flash",
            "mistral-5-nano",
            "mistral-5-0-nano",
            "mistral-large",
            "mistral-large-4-0",
            "mistral-small-2603",
        ] {
            assert!(pricing.lookup(Some("mistral"), model).is_some(), "{model} is priced");
        }
    }

    #[test]
    fn catalog_is_serializable() {
        let value = serde_json::to_value(MODEL_CATALOG).expect("catalog should serialize");
        assert!(value.as_array().is_some_and(|entries| !entries.is_empty()));
    }
}
