//! Token prices for every provider and cost calculation from [`UsageMetadata`],
//! plus per-unit prices for models billed per image, per second of audio or per character.
//!
//! [`PricingCatalog`] is the single table `adk-model` uses to fill
//! [`UsageMetadata::cost`](adk_core::UsageMetadata::cost) on provider responses that do not report a cost
//! themselves. It consolidates the vendor tables in `adk_gemini::pricing`,
//! `adk_model::openai::pricing` and `adk_anthropic::pricing` (tests keep the
//! rates in step) and adds DeepSeek, Groq, xAI and Mistral list prices. Every
//! rate is USD per one million tokens.
//!
//! # Usage normalization
//!
//! `adk-model` providers report `prompt_token_count` *including* cache reads
//! and cache writes, and `candidates_token_count` including thinking tokens.
//! The catalog bills each prompt token once:
//!
//! | Tokens | Rate |
//! |--------|------|
//! | `prompt − cache reads − cache writes` | `input` |
//! | `cache_read_input_token_count` | `cache_read` |
//! | Short-TTL cache writes (Anthropic 5 minutes, OpenAI 30 minutes) | `cache_write_5m` |
//! | Long-TTL cache writes (Anthropic 1 hour, OpenAI 12 hours) | `cache_write_1h` |
//! | `candidates_token_count` | `output` |
//!
//! The split of cache writes by TTL is [`ModalityUsage`]'s: the long-TTL share comes from
//! Anthropic's `cache_creation.ephemeral_1h_input_tokens` or OpenAI's
//! `input_tokens_details.cache_write_tokens_details.ttl_12h_tokens`, the rest is short.
//!
//! # Rate cards
//!
//! A [`RateCard`] prices a model beyond its standard rates: service tiers as multipliers
//! keyed by the tier the provider reports serving, the long-context band of its standard
//! [`ModelPrice`], background-window discounts, a regional-processing uplift, dated rate
//! changes and per-minute session prices. [`PricingCatalog::cost_usd_with`] and
//! [`PricingCatalog::receipt_cost_micro_usd`] consult a model's card before its
//! [`ModelPrice`]; [`PricingCatalog::max_cost_micro_usd`] bounds a request at the tier it
//! asks for. The standard catalog's cards:
//!
//! | Model | Tiers over standard | Other |
//! |-------|---------------------|-------|
//! | `gpt-6.3-astra` | priority 2×, batch 0.5× | background `2h` 0.7×, `8h` 0.6×; regional 1.1×; audio at 1,200 tokens per minute |
//! | `gpt-6.2-astra`, `gpt-6.2-sol` | priority 2×, ultrafast 3× (6× from 2027-03-01), batch 0.5× | background `2h` 0.7×, `8h` 0.6×; regional 1.1× |
//! | `gpt-6-astra`, `gpt-6.1-sol` | priority 2×, ultrafast 6×, batch and flex 0.5× | regional 1.1× |
//! | `gpt-6-sol` | priority 2×, batch and flex 0.5× | regional 1.1× |
//! | `gpt-6.1-terra`, `gpt-6-luna` | priority 2×, batch and flex 0.5× | background `2h` 0.7×, `8h` 0.6×; regional 1.1× |
//! | `gpt-6-luna` on `openai-decisions` | — | input only: $0.10, cached $0.01, output free; regional 1.1× |
//! | `gpt-live-1.2`, `gpt-live-1.1`, `gpt-live-1` | — | $0.05 per active minute, $0.02 per standby minute; on `gpt-live-1.2`, $0.02 more per minute of shared video |
//! | `gemini-decision-2` | priority 1.8× | input only: $0.10, output free; regional (`us`, `eu`) 1.1× |
//! | `gemini-decision-1` | — | input only: $0.10, output free |
//! | `gemini-4-hydrogen`, `-neon`, `-carbon`, `-argon` | priority 1.8×, flex and batch 0.5× | cache writes at 1.25× input from 2027-01-12 |
//! | `gemini-helium` | priority 1.8×, flex and batch 0.5× | — |
//! | `claude-opus-5-5`, `claude-fable-5-2` | priority (`speed: "fast"`) 2×, batch 0.5× | — |
//! | `claude-sonnet-5-5`, `claude-haiku-5-5` | batch 0.5× | — |
//!
//! A tier, background window or regional uplift a card does not list leaves the cost
//! unknown (`None`), as does any tier other than standard on a model without a card.
//!
//! # Model resolution
//!
//! Lookup strips resource prefixes (`models/`, `publishers/…/models/`,
//! `vendor/`), Bedrock region and vendor prefixes (`us.anthropic.`) and
//! version suffixes (`-v1:0`), then matches the identifier exactly or as a
//! dated alias of a listed model: `claude-sonnet-4-5-20250929`,
//! `gpt-4.1-2025-04-14`, `gpt-6.3-astra-2026-12-11` and `claude-sonnet-4-5@20250929`
//! resolve, while an unlisted point release such as `claude-opus-4-9` does not.
//!
//! A vendor's list price applies only to providers that bill it: Google rates
//! to `gemini`, `gemini-decisions` and `openrouter`; OpenAI rates to `openai`,
//! `openai-responses`, `openai-live`, `openai-decisions`, `azure-openai`, `azure-ai` and
//! `openrouter`; Anthropic rates to `anthropic`,
//! `bedrock`, `azure-ai` and `openrouter`; DeepSeek rates to `deepseek`; Groq
//! rates to `groq`; xAI rates to `xai` and `openrouter`; Mistral rates to
//! `mistral` and `openrouter`. `ollama` runs locally and costs zero, except
//! `*cloud*` models.
//!
//! # Limitations
//!
//! - Tiers, background windows and regional uplifts apply only to models with a
//!   [`RateCard`]; FedRAMP and Private Inference premiums are not modelled.
//! - Image, audio and realtime output rates are not modelled; models whose
//!   output is billed by modality are left out, so they resolve to `None`.
//! - Cache storage (Gemini per-hour storage) is not a per-request cost.
//! - Built-in tool fees ([`BuiltinToolFee`])
//!   apply on the vendor's own API only, ignore free allowances, and leave
//!   container-billed tools (OpenAI's `code_interpreter` and hosted shell, Anthropic's code
//!   execution) unpriced, so a request declaring one cannot be bounded. Meta's
//!   `code_interpreter` is recorded at $0 until its pilot ends at 23:59 UTC on 2027-01-15
//!   ([`PricingCatalog::builtin_tool_fee_ends`]), and is unpriced after it.
//! - The input tokens a server-run built-in tool's results add (search results, fetched
//!   pages) are not in a request's cost bound.
//! - DeepSeek's off-peak discount ([`OffPeak`]) applies outside the published
//!   UTC peak hours on weekdays; Chinese public holidays, which are off-peak in
//!   full, are billed at the peak rate, which over-estimates.
//! - Models a vendor prices only on request ("Contact Sales") are left out:
//!   Groq's Llama models.
//!
//! `None` from [`PricingCatalog::cost_usd`] means the cost is unknown, never
//! that the request was free.
//!
//! # Per-unit prices
//!
//! Models billed in units rather than tokens carry a [`UnitPrice`]: an
//! [`adk_core::UnitRate`] per [`adk_core::UsageUnit`]. [`PricingCatalog::unit_cost_micro_usd`]
//! prices a [`UsageVector`], both the most a call can use (its
//! spend hold) and what it used.
//!
//! | Model | Unit | Price |
//! |-------|------|-------|
//! | `muse-image-1.0` | images returned | $0.01 per image |
//! | `muse-voice-transcribe-1.0` | audio milliseconds, billed in whole seconds rounded down | $0.18 per hour |
//! | `sam-3.1` | images segmented | $2.50 per 1,000 images |
//! | `sam-3.1` | video frames segmented | $0.20 per 1,000 frames, at least 50 frames per request |
//!
//! # Example
//!
//! ```
//! use adk_core::UsageMetadata;
//! use adk_model::pricing::PricingCatalog;
//!
//! let usage = UsageMetadata {
//!     prompt_token_count: 1_000_000,
//!     candidates_token_count: 100_000,
//!     total_token_count: 1_100_000,
//!     cache_read_input_token_count: Some(400_000),
//!     ..Default::default()
//! };
//! // 600K uncached at $2.00 + 400K cached at $0.50 + 100K output at $8.00.
//! let cost = PricingCatalog::standard().cost_usd(Some("openai"), "gpt-4.1", &usage).unwrap();
//! assert!((cost - 2.20).abs() < 1e-9);
//! assert!(PricingCatalog::standard().cost_usd(Some("openai"), "my-fine-tune", &usage).is_none());
//! ```

use adk_core::{
    LlmRequest, ModalityUsage, Part, Receipt, UnitRate, UsageMetadata, UsageUnit, UsageVector,
};
use chrono::{DateTime, NaiveDate, Utc};
use std::sync::LazyLock;

/// Date the standard catalog's rates were last verified against the vendors'
/// published price lists.
pub const PRICING_EFFECTIVE_DATE: &str = "2026-12-19";

/// The vendor whose published list price a [`ModelPrice`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PriceVendor {
    /// Google Gemini.
    Google,
    /// OpenAI.
    OpenAI,
    /// Anthropic Claude.
    Anthropic,
    /// DeepSeek.
    DeepSeek,
    /// Groq, which hosts open-weight models at its own prices.
    Groq,
    /// Meta Muse Spark models served by the Meta Model API.
    Meta,
    /// xAI Grok.
    XAi,
    /// Mistral AI.
    Mistral,
}

impl PriceVendor {
    /// Returns `true` when `provider` bills this vendor's models at list price.
    pub fn billed_by(self, provider: &str) -> bool {
        match self {
            Self::Google => matches!(provider, "gemini" | "gemini-decisions" | "openrouter"),
            Self::OpenAI => matches!(
                provider,
                "openai"
                    | "openai-responses"
                    | "openai-live"
                    | "openai-decisions"
                    | "azure-openai"
                    | "azure-ai"
                    | "openrouter"
            ),
            Self::Anthropic => {
                matches!(provider, "anthropic" | "bedrock" | "azure-ai" | "openrouter")
            }
            Self::DeepSeek => provider == "deepseek",
            Self::Groq => provider == "groq",
            Self::Meta => provider == "muse",
            Self::XAi => matches!(provider, "xai" | "openrouter"),
            Self::Mistral => matches!(provider, "mistral" | "openrouter"),
        }
    }
}

impl PriceVendor {
    /// Returns `true` when `provider` is the vendor's own API, the only place its
    /// published built-in tool fees apply.
    pub fn first_party(self, provider: &str) -> bool {
        match self {
            Self::Google => provider == "gemini",
            Self::OpenAI => matches!(provider, "openai" | "openai-responses"),
            Self::Anthropic => provider == "anthropic",
            Self::DeepSeek => provider == "deepseek",
            Self::Groq => provider == "groq",
            Self::Meta => provider == "muse",
            Self::XAi => provider == "xai",
            Self::Mistral => provider == "mistral",
        }
    }
}

/// How a [`BuiltinToolFee`] is charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeeUnit {
    /// Once per reported use, such as one search query.
    PerUse,
    /// Once per response that used the tool at all, such as one grounded prompt.
    PerResponse,
}

/// A vendor's fee for a provider-executed built-in tool, on top of token costs.
///
/// `kind` is a [`BuiltinToolUse::kind`](adk_core::BuiltinToolUse::kind). The fee
/// applies to every model of the vendor unless restricted with
/// [`for_models`](Self::for_models).
///
/// # Example
///
/// ```
/// use adk_model::pricing::{BuiltinToolFee, PriceVendor};
///
/// let fee = BuiltinToolFee::per_use(PriceVendor::Google, "google_search", 0.014)
///     .for_models(["gemini-3*"]);
/// assert!(fee.applies_to("gemini-3.8-flash"));
/// assert!(!fee.applies_to("gemma-4-31b-it"));
/// assert!((fee.cost_usd(3) - 0.042).abs() < 1e-12);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinToolFee {
    /// Vendor whose published fee this is.
    pub vendor: PriceVendor,
    /// Built-in tool kind the fee applies to.
    pub kind: String,
    /// Model identifiers the fee applies to; empty means every model. An entry
    /// ending in `*` is a prefix; any other entry matches exactly or as a dated alias.
    pub models: Vec<String>,
    /// Fee in USD per [`unit`](Self::unit).
    pub usd: f64,
    /// What one fee is charged for.
    pub unit: FeeUnit,
}

impl BuiltinToolFee {
    /// A fee of `usd` per use of `kind`.
    pub fn per_use(vendor: PriceVendor, kind: impl Into<String>, usd: f64) -> Self {
        Self { vendor, kind: kind.into(), models: Vec::new(), usd, unit: FeeUnit::PerUse }
    }

    /// A fee of `usd` per response that used `kind` at least once.
    pub fn per_response(vendor: PriceVendor, kind: impl Into<String>, usd: f64) -> Self {
        Self { unit: FeeUnit::PerResponse, ..Self::per_use(vendor, kind, usd) }
    }

    /// Restricts the fee to `models`.
    pub fn for_models(mut self, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.models = models.into_iter().map(Into::into).collect();
        self
    }

    /// Whether the fee applies to `model`.
    pub fn applies_to(&self, model: &str) -> bool {
        if self.models.is_empty() {
            return true;
        }
        let canonical = canonical_model_id(model);
        self.models.iter().any(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => canonical.starts_with(prefix),
            None => canonical == *pattern || is_snapshot_of(&canonical, pattern),
        })
    }

    /// Fee in USD for `count` uses in one response.
    pub fn cost_usd(&self, count: u32) -> f64 {
        match self.unit {
            FeeUnit::PerUse => f64::from(count) * self.usd,
            FeeUnit::PerResponse if count > 0 => self.usd,
            FeeUnit::PerResponse => 0.0,
        }
    }
}

/// Per-million-token prices for one rate card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelRates {
    /// Uncached input tokens.
    pub input: f64,
    /// Output tokens, including thinking tokens.
    pub output: f64,
    /// Input tokens read from a cache.
    pub cache_read: f64,
    /// Input tokens written to a cache entry with the short TTL (Anthropic 5 minutes,
    /// OpenAI 30 minutes) or an untyped one.
    pub cache_write_5m: f64,
    /// Input tokens written to a cache entry with the long TTL (Anthropic 1 hour, OpenAI
    /// 12 hours).
    pub cache_write_1h: f64,
}

impl ModelRates {
    /// Rates with cache reads and writes billed at the input rate.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::pricing::ModelRates;
    ///
    /// let rates = ModelRates::new(2.0, 8.0).with_cache_read(0.5);
    /// assert_eq!(rates.cache_read, 0.5);
    /// assert_eq!(rates.cache_write_5m, 2.0);
    /// ```
    pub const fn new(input: f64, output: f64) -> Self {
        Self { input, output, cache_read: input, cache_write_5m: input, cache_write_1h: input }
    }

    /// Sets the cache-read rate.
    pub const fn with_cache_read(mut self, rate: f64) -> Self {
        self.cache_read = rate;
        self
    }

    /// Sets the short-TTL and long-TTL cache-write rates (Anthropic 5 minutes and 1 hour,
    /// OpenAI 30 minutes and 12 hours).
    pub const fn with_cache_writes(mut self, five_minute: f64, one_hour: f64) -> Self {
        self.cache_write_5m = five_minute;
        self.cache_write_1h = one_hour;
        self
    }

    /// Every rate multiplied by `factor`.
    fn scaled(self, factor: f64) -> Self {
        Self {
            input: self.input * factor,
            output: self.output * factor,
            cache_read: self.cache_read * factor,
            cache_write_5m: self.cache_write_5m * factor,
            cache_write_1h: self.cache_write_1h * factor,
        }
    }

    /// The highest rate an input token can be billed at: uncached, cache read or cache write.
    fn max_input_rate(&self) -> f64 {
        self.input.max(self.cache_read).max(self.cache_write_5m).max(self.cache_write_1h)
    }
}

/// A rate card that replaces the base rates once a prompt reaches a size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LongContextTier {
    /// Smallest prompt, cache reads and writes included, billed at `rates`.
    pub min_prompt_tokens: u64,
    /// Rates for the whole request once the threshold is reached.
    pub rates: ModelRates,
}

/// A scheduled change to a model's rates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateChange {
    /// First day (UTC) the new rates apply.
    pub effective: NaiveDate,
    /// Rates from `effective` onward.
    pub rates: ModelRates,
}

/// The price of one model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPrice {
    /// Vendor whose list price this is.
    pub vendor: PriceVendor,
    /// Canonical model identifier.
    pub model: String,
    /// Base rate card.
    pub rates: ModelRates,
    /// Long-context rate card, when the vendor publishes one.
    pub long_context: Option<LongContextTier>,
    /// Scheduled change to the base rates, such as the end of an introductory price.
    pub change: Option<RateChange>,
    /// Largest output, reasoning included, the model produces for one request; used to
    /// bound a request that sets no output cap.
    pub max_output_tokens: Option<u64>,
    /// The most tokens a request may carry, as the vendor publishes it: the stated maximum
    /// input where the vendor gives one, else the context window. Auto-compaction compacts
    /// an agent's history before a request nears it.
    pub context_window_tokens: Option<u64>,
    /// Discounted rates outside the vendor's peak hours.
    pub off_peak: Option<OffPeak>,
}

/// A time-of-day discount: outside the peak windows every rate is multiplied by `factor`.
///
/// # Example
///
/// ```
/// use adk_model::pricing::OffPeak;
/// use chrono::{TimeZone, Utc};
///
/// // DeepSeek: peak 01:00–04:00 and 06:00–10:00 UTC on weekdays, half price otherwise.
/// let off_peak = OffPeak::weekdays(0.5, &[(1, 4), (6, 10)]);
/// assert!(off_peak.is_peak(Utc.with_ymd_and_hms(2026, 10, 12, 7, 30, 0).unwrap()));
/// assert!(!off_peak.is_peak(Utc.with_ymd_and_hms(2026, 10, 12, 12, 0, 0).unwrap()));
/// assert!(!off_peak.is_peak(Utc.with_ymd_and_hms(2026, 10, 11, 7, 30, 0).unwrap()));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct OffPeak {
    /// Multiplier applied to every rate off peak.
    pub factor: f64,
    /// Peak windows as `[start, end)` UTC hours, Monday through Friday.
    pub peak_hours_utc: Vec<(u32, u32)>,
}

impl OffPeak {
    /// Peak during `peak_hours_utc` on weekdays; `factor` applies at all other times.
    pub fn weekdays(factor: f64, peak_hours_utc: &[(u32, u32)]) -> Self {
        Self { factor, peak_hours_utc: peak_hours_utc.to_vec() }
    }

    /// Whether `at` falls in a peak window.
    pub fn is_peak(&self, at: chrono::DateTime<chrono::Utc>) -> bool {
        use chrono::{Datelike, Timelike, Weekday};
        if matches!(at.weekday(), Weekday::Sat | Weekday::Sun) {
            return false;
        }
        let hour = at.hour();
        self.peak_hours_utc.iter().any(|(start, end)| hour >= *start && hour < *end)
    }
}

impl ModelPrice {
    /// Creates a price with only base rates.
    pub fn new(vendor: PriceVendor, model: impl Into<String>, rates: ModelRates) -> Self {
        Self {
            vendor,
            model: model.into(),
            rates,
            long_context: None,
            change: None,
            max_output_tokens: None,
            context_window_tokens: None,
            off_peak: None,
        }
    }

    /// Discounts every rate outside the peak windows of `off_peak`.
    pub fn with_off_peak(mut self, off_peak: OffPeak) -> Self {
        self.off_peak = Some(off_peak);
        self
    }

    /// Sets the model's maximum output tokens per request.
    pub fn with_max_output_tokens(mut self, tokens: u64) -> Self {
        self.max_output_tokens = Some(tokens);
        self
    }

    /// Sets the most tokens a request to the model may carry.
    pub fn with_context_window(mut self, tokens: u64) -> Self {
        self.context_window_tokens = Some(tokens);
        self
    }

    /// Upper bound in USD on a request of at most `prompt_tokens` input tokens and
    /// `output_tokens` output tokens, priced on `date`.
    ///
    /// Every input token is priced at the highest input-side rate (uncached, cache read
    /// or cache write) of the tier the prompt bound falls in, so cache writes and
    /// long-context switches never push the actual cost above the bound.
    pub fn max_cost_usd(&self, prompt_tokens: u64, output_tokens: u64, date: NaiveDate) -> f64 {
        let rates = self.rates_for(prompt_tokens, date);
        (prompt_tokens as f64 * rates.max_input_rate() + output_tokens as f64 * rates.output)
            / 1_000_000.0
    }

    /// Adds a long-context tier.
    pub fn with_long_context(mut self, min_prompt_tokens: u64, rates: ModelRates) -> Self {
        self.long_context = Some(LongContextTier { min_prompt_tokens, rates });
        self
    }

    /// Schedules new base rates from `effective` onward.
    pub fn with_change(mut self, effective: NaiveDate, rates: ModelRates) -> Self {
        self.change = Some(RateChange { effective, rates });
        self
    }

    /// The rate card for a prompt of `prompt_tokens` on `date`.
    pub fn rates_for(&self, prompt_tokens: u64, date: NaiveDate) -> ModelRates {
        if let Some(tier) = self.long_context
            && prompt_tokens >= tier.min_prompt_tokens
        {
            return tier.rates;
        }
        match self.change {
            Some(change) if date >= change.effective => change.rates,
            _ => self.rates,
        }
    }

    /// Cost in USD of one response's usage, priced on `date`.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::UsageMetadata;
    /// use adk_model::pricing::{ModelPrice, ModelRates, PriceVendor};
    ///
    /// let price = ModelPrice::new(PriceVendor::Google, "my-model", ModelRates::new(1.0, 4.0));
    /// let usage = UsageMetadata {
    ///     prompt_token_count: 500_000,
    ///     candidates_token_count: 250_000,
    ///     ..Default::default()
    /// };
    /// let today = chrono::Utc::now().date_naive();
    /// assert!((price.cost_usd(&usage, today) - 1.5).abs() < 1e-9);
    /// ```
    pub fn cost_usd(&self, usage: &UsageMetadata, date: NaiveDate) -> f64 {
        let usage = ModalityUsage::from(usage);
        token_cost_usd(&usage, &self.rates_for(prompt_tokens(&usage), date))
    }

    /// Cost in USD of one response's usage at the instant `at`, with any off-peak
    /// discount applied.
    pub fn cost_usd_at(&self, usage: &UsageMetadata, at: chrono::DateTime<chrono::Utc>) -> f64 {
        let usage = ModalityUsage::from(usage);
        token_cost_usd(&usage, &self.rates_at(prompt_tokens(&usage), at))
    }

    /// The rate card for a prompt of `prompt_tokens` at the instant `at`, with any off-peak
    /// discount applied.
    fn rates_at(&self, prompt_tokens: u64, at: DateTime<Utc>) -> ModelRates {
        let rates = self.rates_for(prompt_tokens, at.date_naive());
        match &self.off_peak {
            Some(off_peak) if !off_peak.is_peak(at) => rates.scaled(off_peak.factor),
            _ => rates,
        }
    }
}

/// A processing tier a [`RateCard`] prices, keyed by the tier the provider reports serving.
///
/// | Tier | Reported as |
/// |------|-------------|
/// | `Standard` | `default`, `standard`, `standard_only`, or `auto` (the project default) |
/// | `Priority` | OpenAI `priority` and `fast`, Gemini `priority`, Anthropic `speed: "fast"` |
/// | `Ultrafast` | OpenAI `ultrafast` |
/// | `Flex` | OpenAI and Gemini `flex` |
/// | `Batch` | `batch`: the vendors' batch APIs |
///
/// # Example
///
/// ```
/// use adk_model::pricing::PriceTier;
///
/// assert_eq!(PriceTier::from_served("default"), Some(PriceTier::Standard));
/// assert_eq!(PriceTier::from_served("fast"), Some(PriceTier::Priority));
/// assert_eq!(PriceTier::from_served("Priority"), Some(PriceTier::Priority));
/// assert_eq!(PriceTier::from_served("scale"), None);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PriceTier {
    /// Standard processing.
    Standard,
    /// Faster processing at a premium.
    Priority,
    /// OpenAI's fastest processing, on separate rate limits.
    Ultrafast,
    /// Slower, preemptible processing at a discount.
    Flex,
    /// Asynchronous batch processing at a discount.
    Batch,
}

impl PriceTier {
    /// The tier a reported `service_tier` (or Anthropic `speed`) value is priced at, ignoring
    /// case; `None` for a value no rate card prices, such as OpenAI's legacy `scale`.
    pub fn from_served(tier: &str) -> Option<Self> {
        match tier.trim().to_ascii_lowercase().as_str() {
            "default" | "standard" | "standard_only" | "auto" => Some(Self::Standard),
            "priority" | "fast" => Some(Self::Priority),
            "ultrafast" => Some(Self::Ultrafast),
            "flex" => Some(Self::Flex),
            "batch" => Some(Self::Batch),
            _ => None,
        }
    }
}

/// An OpenAI background completion window, billed below the standard rate.
///
/// # Example
///
/// ```
/// use adk_model::pricing::BackgroundWindow;
///
/// assert_eq!(BackgroundWindow::from_wire("8h"), Some(BackgroundWindow::EightHours));
/// // `soonest` is billed at the standard rate.
/// assert_eq!(BackgroundWindow::from_wire("soonest"), None);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BackgroundWindow {
    /// `completion_window: "2h"`.
    TwoHours,
    /// `completion_window: "8h"`.
    EightHours,
}

impl BackgroundWindow {
    /// The window a `background_options.completion_window` value names, or `None` for a
    /// value without a discount.
    pub fn from_wire(window: &str) -> Option<Self> {
        match window {
            "2h" => Some(Self::TwoHours),
            "8h" => Some(Self::EightHours),
            _ => None,
        }
    }
}

/// Per-minute prices of a live session's time, billed to the millisecond without rounding.
///
/// # Example
///
/// ```
/// use adk_model::pricing::DurationRates;
///
/// let live = DurationRates::per_minute(0.05, 0.02);
/// // 90 s active and 30 s on standby.
/// assert!((live.cost_usd(90_000, 30_000) - 0.085).abs() < 1e-12);
/// // GPT-Live 1.2: 120 s active with video shared for 60 s of it.
/// let video = live.with_video_per_minute(0.02);
/// assert!((video.cost_usd(120_000, 0) + video.video_cost_usd(60_000) - 0.12).abs() < 1e-12);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct DurationRates {
    /// USD per minute while the session is active.
    pub active_per_minute_usd: f64,
    /// USD per minute while the session is on standby.
    pub standby_per_minute_usd: f64,
    /// USD per minute while video is shared, on top of the session's time.
    pub video_per_minute_usd: f64,
}

impl DurationRates {
    /// `active` USD per active minute and `standby` USD per standby minute, with no video
    /// price.
    pub const fn per_minute(active: f64, standby: f64) -> Self {
        Self {
            active_per_minute_usd: active,
            standby_per_minute_usd: standby,
            video_per_minute_usd: 0.0,
        }
    }

    /// Sets the price per minute of shared video.
    #[must_use]
    pub const fn with_video_per_minute(mut self, usd: f64) -> Self {
        self.video_per_minute_usd = usd;
        self
    }

    /// Cost in USD of `video_ms` milliseconds of shared video.
    pub fn video_cost_usd(&self, video_ms: u64) -> f64 {
        video_ms as f64 * self.video_per_minute_usd / 60_000.0
    }

    /// Cost in USD of `active_ms` active and `standby_ms` standby milliseconds.
    pub fn cost_usd(&self, active_ms: u64, standby_ms: u64) -> f64 {
        (active_ms as f64 * self.active_per_minute_usd
            + standby_ms as f64 * self.standby_per_minute_usd)
            / 60_000.0
    }
}

/// How a call was served, for pricing it with a [`RateCard`]: the tier served, a background
/// window, regional processing and the instant.
///
/// The default is the standard tier, now.
///
/// # Example
///
/// ```
/// use adk_model::pricing::{PriceContext, PriceTier};
///
/// let context = PriceContext::new().with_served_tier("priority").with_regional_processing();
/// assert_eq!(context.tier, Some(PriceTier::Priority));
/// assert!(context.regional);
///
/// // A tier no rate card prices leaves the call unpriced rather than priced as standard.
/// assert!(PriceContext::new().with_served_tier("scale").unpriced_tier);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct PriceContext {
    /// The tier served; `None` is the standard tier.
    pub tier: Option<PriceTier>,
    /// The background completion window the call ran in, if any.
    pub background: Option<BackgroundWindow>,
    /// Whether the call was processed in a data-residency region at the vendor's uplift.
    pub regional: bool,
    /// When the call was served; `None` is now.
    pub at: Option<DateTime<Utc>>,
    /// Whether the provider reported serving a tier [`PriceTier::from_served`] does not
    /// recognise, such as OpenAI's legacy `scale`: no rate card prices it, so the call is
    /// unpriced.
    pub unpriced_tier: bool,
}

impl PriceContext {
    /// The standard tier, now.
    pub fn new() -> Self {
        Self::default()
    }

    /// Prices the call at `tier`.
    pub fn with_tier(mut self, tier: PriceTier) -> Self {
        self.tier = Some(tier);
        self
    }

    /// Prices the call at the tier a provider reported serving
    /// ([`Receipt::tier_served`]); a value [`PriceTier::from_served`] does not recognise
    /// leaves the call unpriced ([`unpriced_tier`](Self::unpriced_tier)).
    pub fn with_served_tier(mut self, served: &str) -> Self {
        self.tier = PriceTier::from_served(served);
        self.unpriced_tier = self.tier.is_none();
        if self.unpriced_tier {
            tracing::warn!(service_tier = %served, "unrecognised served tier; the call is unpriced");
        }
        self
    }

    /// Prices the call in a background completion window.
    pub fn in_background(mut self, window: BackgroundWindow) -> Self {
        self.background = Some(window);
        self
    }

    /// Prices the call with the vendor's regional-processing uplift.
    pub fn with_regional_processing(mut self) -> Self {
        self.regional = true;
        self
    }

    /// Prices the call as served at `at`.
    pub fn priced_at(mut self, at: DateTime<Utc>) -> Self {
        self.at = Some(at);
        self
    }

    /// Whether the tier served is the standard one.
    pub(crate) fn is_standard_tier(&self) -> bool {
        matches!(self.tier, None | Some(PriceTier::Standard)) && !self.unpriced_tier
    }

    /// Whether the context is the standard tier with no window or uplift.
    fn is_standard(&self) -> bool {
        self.is_standard_tier() && self.background.is_none() && !self.regional
    }
}

/// A tier's multiplier over the standard rates, from a date onward.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TierMultiplier {
    tier: PriceTier,
    multiplier: f64,
    from: Option<NaiveDate>,
}

/// One model's prices by service tier, context band and cache-write TTL, with the vendor's
/// background-window discounts, regional-processing uplift and per-minute session prices.
///
/// The standard tier is a [`ModelPrice`]: its base rates (cache reads and short- and
/// long-TTL cache writes), its long-context band and its scheduled change. Every other tier
/// multiplies those rates, keyed by the tier the provider reports serving
/// ([`PriceContext::with_served_tier`]). A card restricted to one provider
/// ([`for_provider`](Self::for_provider)) prices that provider's endpoint apart from the
/// model's other uses, such as `gpt-6-luna` on OpenAI's Decisions endpoint.
///
/// # Example
///
/// ```
/// use adk_core::ModalityUsage;
/// use adk_model::pricing::{
///     BackgroundWindow, ModelPrice, ModelRates, PriceContext, PriceTier, PriceVendor, RateCard,
/// };
///
/// let standard = ModelPrice::new(
///     PriceVendor::OpenAI,
///     "my-model",
///     ModelRates::new(8.0, 40.0).with_cache_read(0.40).with_cache_writes(10.0, 20.0),
/// )
/// .with_long_context(272_001, ModelRates::new(16.0, 60.0).with_cache_read(0.80));
/// let card = RateCard::new(standard)
///     .with_tier(PriceTier::Priority, 2.0)
///     .with_background_discount(BackgroundWindow::TwoHours, 0.7);
///
/// let priority = PriceContext::new().with_tier(PriceTier::Priority);
/// assert_eq!(card.rates_for(1_000, &priority).unwrap().input, 16.0);
/// // Above 272K input tokens the long-context band applies to the whole request.
/// assert_eq!(card.rates_for(300_000, &priority).unwrap().output, 120.0);
/// // A tier the card does not list leaves the cost unknown.
/// assert!(card.rates_for(1_000, &PriceContext::new().with_tier(PriceTier::Flex)).is_none());
///
/// let mut usage = ModalityUsage::default();
/// usage.input_text = 100_000;
/// // 100K input tokens at $8.00, 30% off in the two-hour window.
/// let background = PriceContext::new().in_background(BackgroundWindow::TwoHours);
/// assert!((card.cost_usd(&usage, &background).unwrap() - 0.56).abs() < 1e-9);
/// ```
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RateCard {
    standard: ModelPrice,
    provider: Option<String>,
    changes: Vec<RateChange>,
    tiers: Vec<TierMultiplier>,
    background: Vec<(BackgroundWindow, f64)>,
    regional_uplift: Option<f64>,
    duration: Option<DurationRates>,
    audio_input_tokens_per_minute: Option<u64>,
}

impl RateCard {
    /// A card whose standard tier is `standard`, with no other tier.
    pub fn new(standard: ModelPrice) -> Self {
        Self {
            standard,
            provider: None,
            changes: Vec::new(),
            tiers: Vec::new(),
            background: Vec::new(),
            regional_uplift: None,
            duration: None,
            audio_input_tokens_per_minute: None,
        }
    }

    /// A card for a session billed by time alone, such as a GPT-Live session, whose tokens
    /// cost nothing apart from the backend calls it makes.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::ModalityUsage;
    /// use adk_model::pricing::{DurationRates, PriceContext, PriceVendor, RateCard};
    ///
    /// let card = RateCard::session(PriceVendor::OpenAI, "my-live", DurationRates::per_minute(0.05, 0.02));
    /// let mut usage = ModalityUsage::default();
    /// usage.duration_active_ms = 60_000;
    /// assert!((card.cost_usd(&usage, &PriceContext::new()).unwrap() - 0.05).abs() < 1e-12);
    /// ```
    pub fn session(vendor: PriceVendor, model: impl Into<String>, rates: DurationRates) -> Self {
        Self::new(ModelPrice::new(vendor, model, ModelRates::new(0.0, 0.0)))
            .with_duration_rates(rates)
    }

    /// Restricts the card to `provider`, so it prices that provider's endpoint only.
    pub fn for_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Prices `tier` at `multiplier` times the standard rates.
    pub fn with_tier(self, tier: PriceTier, multiplier: f64) -> Self {
        self.with_tier_multiplier(TierMultiplier { tier, multiplier, from: None })
    }

    /// Prices `tier` at `multiplier` times the standard rates from `effective` (UTC) onward.
    pub fn with_tier_from(self, tier: PriceTier, effective: NaiveDate, multiplier: f64) -> Self {
        self.with_tier_multiplier(TierMultiplier { tier, multiplier, from: Some(effective) })
    }

    fn with_tier_multiplier(mut self, entry: TierMultiplier) -> Self {
        self.tiers.retain(|existing| existing.tier != entry.tier || existing.from != entry.from);
        self.tiers.push(entry);
        self
    }

    /// Replaces the standard rates below the long-context band from `effective` (UTC)
    /// onward, for a change on top of the standard price's own scheduled change.
    pub fn with_rates_from(mut self, effective: NaiveDate, rates: ModelRates) -> Self {
        self.changes.push(RateChange { effective, rates });
        self
    }

    /// Prices standard-tier calls in a background `window` at `multiplier` times the
    /// standard rates.
    pub fn with_background_discount(mut self, window: BackgroundWindow, multiplier: f64) -> Self {
        self.background.retain(|(existing, _)| *existing != window);
        self.background.push((window, multiplier));
        self
    }

    /// Prices regionally processed calls at `multiplier` times their tier's rates.
    pub fn with_regional_uplift(mut self, multiplier: f64) -> Self {
        self.regional_uplift = Some(multiplier);
        self
    }

    /// Prices session time at `rates`.
    pub fn with_duration_rates(mut self, rates: DurationRates) -> Self {
        self.duration = Some(rates);
        self
    }

    /// Records that audio input bills as `tokens` input tokens per minute.
    pub fn with_audio_input_tokens_per_minute(mut self, tokens: u64) -> Self {
        self.audio_input_tokens_per_minute = Some(tokens);
        self
    }

    /// Canonical model identifier.
    pub fn model(&self) -> &str {
        &self.standard.model
    }

    /// Vendor whose list price this is.
    pub fn vendor(&self) -> PriceVendor {
        self.standard.vendor
    }

    /// The one provider the card prices, if it is restricted.
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// The standard-tier price.
    pub fn standard(&self) -> &ModelPrice {
        &self.standard
    }

    /// Per-minute session prices, if the card has them.
    pub fn duration_rates(&self) -> Option<DurationRates> {
        self.duration
    }

    /// The multiplier over the standard rates for `tier` on `date`, or `None` when the card
    /// does not offer the tier. The standard tier's is 1.
    pub fn tier_multiplier(&self, tier: PriceTier, date: NaiveDate) -> Option<f64> {
        if tier == PriceTier::Standard {
            return Some(1.0);
        }
        self.tiers
            .iter()
            .filter(|entry| entry.tier == tier && entry.from.is_none_or(|from| date >= from))
            .max_by_key(|entry| entry.from)
            .map(|entry| entry.multiplier)
    }

    /// Input tokens billed for `millis` of input audio, rounded up, when the vendor bills
    /// audio by duration.
    pub fn audio_input_tokens(&self, millis: u64) -> Option<u64> {
        let per_minute = self.audio_input_tokens_per_minute?;
        Some(millis.saturating_mul(per_minute).div_ceil(60_000))
    }

    /// The rates for a prompt of `prompt_tokens` served as `context` describes, or `None`
    /// when the card does not price that tier, window or uplift.
    pub fn rates_for(&self, prompt_tokens: u64, context: &PriceContext) -> Option<ModelRates> {
        let at = context.at.unwrap_or_else(Utc::now);
        let factor = self.factor(context, at, true)?;
        Some(self.base_rates(prompt_tokens, at.date_naive()).scaled(factor))
    }

    /// Cost in USD of `usage` served as `context` describes: its tokens and, for a session,
    /// its active, standby and shared-video time. `None` when the card does not price the
    /// tier, window or uplift, or the usage reports session time the card has no price for.
    pub fn cost_usd(&self, usage: &ModalityUsage, context: &PriceContext) -> Option<f64> {
        let at = context.at.unwrap_or_else(Utc::now);
        let factor = self.factor(context, at, true)?;
        let rates = self.base_rates(prompt_tokens(usage), at.date_naive()).scaled(factor);
        let session = match self.duration {
            Some(duration) => {
                (duration.cost_usd(usage.duration_active_ms, usage.duration_standby_ms)
                    + duration.video_cost_usd(usage.duration_video_ms))
                    * factor
            }
            None if has_session_time(usage) => return None,
            None => 0.0,
        };
        Some(token_cost_usd(usage, &rates) + session)
    }

    /// Upper bound in USD on a request of at most `prompt_tokens` input tokens and
    /// `output_tokens` output tokens served as `context` describes, with every input token at
    /// the highest input-side rate and no off-peak discount.
    ///
    /// `None` when the card does not price the tier, window or uplift, or bills session time,
    /// which a request's size does not bound.
    pub fn max_cost_usd(
        &self,
        prompt_tokens: u64,
        output_tokens: u64,
        context: &PriceContext,
    ) -> Option<f64> {
        if self.duration.is_some() {
            return None;
        }
        let at = context.at.unwrap_or_else(Utc::now);
        let rates = self
            .base_rates(prompt_tokens, at.date_naive())
            .scaled(self.factor(context, at, false)?);
        Some(
            (prompt_tokens as f64 * rates.max_input_rate() + output_tokens as f64 * rates.output)
                / 1_000_000.0,
        )
    }

    /// Whether output tokens cost nothing in every band, as on a decision endpoint.
    fn output_is_free(&self) -> bool {
        self.standard.rates.output <= 0.0
            && self.standard.long_context.is_none_or(|band| band.rates.output <= 0.0)
            && self.standard.change.is_none_or(|change| change.rates.output <= 0.0)
            && self.changes.iter().all(|change| change.rates.output <= 0.0)
    }

    /// The standard rates for a prompt of `prompt_tokens` on `date`.
    fn base_rates(&self, prompt_tokens: u64, date: NaiveDate) -> ModelRates {
        if let Some(band) = self.standard.long_context
            && prompt_tokens >= band.min_prompt_tokens
        {
            return band.rates;
        }
        self.changes
            .iter()
            .filter(|change| date >= change.effective)
            .max_by_key(|change| change.effective)
            .map_or_else(|| self.standard.rates_for(prompt_tokens, date), |change| change.rates)
    }

    /// The multiplier `context` applies to the standard rates at `at`.
    fn factor(&self, context: &PriceContext, at: DateTime<Utc>, discounted: bool) -> Option<f64> {
        if context.unpriced_tier {
            return None;
        }
        let tier = context.tier.unwrap_or(PriceTier::Standard);
        let mut factor = self.tier_multiplier(tier, at.date_naive())?;
        if let Some(window) = context.background {
            // Background windows apply to standard processing only.
            if tier != PriceTier::Standard {
                return None;
            }
            factor *= self
                .background
                .iter()
                .find(|(listed, _)| *listed == window)
                .map(|(_, multiplier)| *multiplier)?;
        }
        if context.regional {
            factor *= self.regional_uplift?;
        }
        if discounted
            && let Some(off_peak) = &self.standard.off_peak
            && !off_peak.is_peak(at)
        {
            factor *= off_peak.factor;
        }
        Some(factor)
    }
}

/// A vendor's list price for one model billed in units rather than tokens.
///
/// # Example
///
/// ```
/// use adk_core::{UnitRate, UsageUnit, UsageVector};
/// use adk_model::pricing::{PriceVendor, PricingCatalog, UnitPrice};
///
/// let catalog = PricingCatalog::new("internal").with_unit_price(UnitPrice::new(
///     PriceVendor::Meta,
///     "muse-image-1.0",
///     UnitRate::new(UsageUnit::Images, 10_000, 1),
/// ));
/// let four = UsageVector::new().with(UsageUnit::Images, 4);
/// assert_eq!(catalog.unit_cost_micro_usd(Some("muse"), "muse-image-1.0", &four), Some(40_000));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitPrice {
    /// Vendor whose published price this is.
    pub vendor: PriceVendor,
    /// Model identifier, matched as [`PricingCatalog::lookup`] matches token prices.
    pub model: String,
    /// The price per unit.
    pub rate: UnitRate,
}

impl UnitPrice {
    /// `rate` for `model`, as published by `vendor`.
    pub fn new(vendor: PriceVendor, model: impl Into<String>, rate: UnitRate) -> Self {
        Self { vendor, model: model.into(), rate }
    }
}

/// A table of model prices, looked up by provider and model identifier.
///
/// [`PricingCatalog::standard`] is the table every `adk-model` provider uses.
/// Build a custom table with [`PricingCatalog::new`] and
/// [`with_price`](Self::with_price) to price fine-tuned or self-hosted models
/// in your own [`Llm`](adk_core::Llm) implementations.
///
/// # Example
///
/// ```
/// use adk_core::UsageMetadata;
/// use adk_model::pricing::{ModelPrice, ModelRates, PriceVendor, PricingCatalog};
///
/// let catalog = PricingCatalog::new("internal-2026-10")
///     .with_price(ModelPrice::new(PriceVendor::OpenAI, "ft-support-bot", ModelRates::new(3.0, 12.0)));
/// let usage = UsageMetadata { prompt_token_count: 1_000_000, ..Default::default() };
/// assert_eq!(catalog.cost_usd(None, "ft-support-bot", &usage), Some(3.0));
/// assert_eq!(catalog.version(), "internal-2026-10");
/// ```
#[derive(Debug, Clone)]
pub struct PricingCatalog {
    version: String,
    prices: Vec<ModelPrice>,
    cards: Vec<RateCard>,
    fees: Vec<BuiltinToolFee>,
    /// The fees recorded with an end, by their index in `fees`.
    fee_ends: Vec<(usize, DateTime<Utc>)>,
    units: Vec<UnitPrice>,
}

impl PricingCatalog {
    /// Creates an empty catalog labelled `version`.
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            prices: Vec::new(),
            cards: Vec::new(),
            fees: Vec::new(),
            fee_ends: Vec::new(),
            units: Vec::new(),
        }
    }

    /// The standard catalog of published list prices, verified on
    /// [`PRICING_EFFECTIVE_DATE`].
    pub fn standard() -> &'static PricingCatalog {
        static STANDARD: LazyLock<PricingCatalog> = LazyLock::new(standard_catalog);
        &STANDARD
    }

    /// Adds or replaces the price for `price.model`.
    ///
    /// A [`RateCard`] for the model that is not restricted to one provider takes `price` as
    /// its standard tier and keeps its other tiers, so the card and the price never disagree.
    pub fn with_price(mut self, price: ModelPrice) -> Self {
        for card in &mut self.cards {
            if card.provider.is_none() && card.standard.model == price.model {
                card.standard = price.clone();
            }
        }
        self.prices.retain(|existing| existing.model != price.model);
        self.prices.push(price);
        self
    }

    /// Adds or replaces the rate card for `card.model()` and its provider restriction.
    ///
    /// The card prices the model before its [`ModelPrice`] does. [`lookup`](Self::lookup)
    /// still returns the model's [`ModelPrice`]; add the card's standard price with
    /// [`with_price`](Self::with_price) where callers of `lookup` should find it too.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::UsageMetadata;
    /// use adk_model::pricing::{
    ///     ModelPrice, ModelRates, PriceContext, PriceTier, PriceVendor, PricingCatalog, RateCard,
    /// };
    ///
    /// let price = ModelPrice::new(PriceVendor::OpenAI, "ft-router", ModelRates::new(1.0, 4.0));
    /// let catalog = PricingCatalog::new("internal")
    ///     .with_price(price.clone())
    ///     .with_rate_card(RateCard::new(price).with_tier(PriceTier::Batch, 0.5));
    /// let usage = UsageMetadata { prompt_token_count: 1_000_000, ..Default::default() };
    /// let batch = PriceContext::new().with_tier(PriceTier::Batch);
    /// assert_eq!(catalog.cost_usd_with(Some("openai"), "ft-router", &usage, &batch), Some(0.5));
    /// ```
    pub fn with_rate_card(mut self, card: RateCard) -> Self {
        self.cards.retain(|existing| {
            existing.standard.model != card.standard.model || existing.provider != card.provider
        });
        self.cards.push(card);
        self
    }

    /// Every rate card in the catalog.
    pub fn rate_cards(&self) -> &[RateCard] {
        &self.cards
    }

    /// Resolves the rate card for `model` as served by `provider`.
    ///
    /// The model matches as in [`lookup`](Self::lookup): exactly, or as a dated alias such as
    /// `gpt-6.3-astra-2026-12-11`. A card restricted to a provider matches only that
    /// provider and wins over an unrestricted one; an unrestricted card matches the
    /// providers its vendor bills ([`PriceVendor::billed_by`]), or any provider for `None`.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::pricing::PricingCatalog;
    ///
    /// let catalog = PricingCatalog::standard();
    /// let card = catalog.rate_card(Some("openai"), "gpt-6.3-astra-2026-12-11").unwrap();
    /// assert_eq!(card.model(), "gpt-6.3-astra");
    /// // gpt-6-luna on the Decisions endpoint bills input only.
    /// let decisions = catalog.rate_card(Some("openai-decisions"), "gpt-6-luna").unwrap();
    /// assert_eq!(decisions.standard().rates.output, 0.0);
    /// assert_eq!(catalog.rate_card(Some("openai"), "gpt-6-luna").unwrap().standard().rates.output, 0.50);
    /// ```
    pub fn rate_card(&self, provider: Option<&str>, model: &str) -> Option<&RateCard> {
        let canonical = canonical_model_id(model);
        self.cards
            .iter()
            .filter(|card| {
                let model = card.standard.model.as_str();
                let matches = canonical == model || is_snapshot_of(&canonical, model);
                let serves = match (card.provider.as_deref(), provider) {
                    (Some(only), Some(provider)) => only == provider,
                    (Some(_), None) => false,
                    (None, Some(provider)) => card.standard.vendor.billed_by(provider),
                    (None, None) => true,
                };
                matches && serves
            })
            .max_by_key(|card| {
                (
                    card.provider.is_some(),
                    card.standard.model == canonical,
                    card.standard.model.len(),
                )
            })
    }

    /// Version label; for the standard catalog, the verification date.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Every price in the catalog.
    pub fn prices(&self) -> &[ModelPrice] {
        &self.prices
    }

    /// Adds a built-in tool fee. A fee added later takes precedence over an earlier one for
    /// the same kind and model, so a fee added to [`PricingCatalog::standard`]'s copy overrides
    /// the standard one, in both a cost and a cost bound.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{BuiltinToolUse, UsageMetadata};
    /// use adk_model::pricing::{
    ///     BuiltinToolFee, ModelPrice, ModelRates, PriceVendor, PricingCatalog,
    /// };
    ///
    /// let catalog = PricingCatalog::new("internal")
    ///     .with_price(ModelPrice::new(PriceVendor::Anthropic, "my-claude", ModelRates::new(1.0, 5.0)))
    ///     .with_builtin_tool_fee(BuiltinToolFee::per_use(PriceVendor::Anthropic, "web_search", 0.01));
    /// let usage = UsageMetadata {
    ///     builtin_tool_uses: vec![BuiltinToolUse::new("web_search", 2)],
    ///     ..Default::default()
    /// };
    /// assert_eq!(catalog.cost_usd(Some("anthropic"), "my-claude", &usage), Some(0.02));
    /// ```
    pub fn with_builtin_tool_fee(mut self, fee: BuiltinToolFee) -> Self {
        self.fees.push(fee);
        self
    }

    /// Adds `fee`, in force until `ends`: a pilot or promotional price the vendor has said
    /// will change.
    ///
    /// From `ends` on the kind is unpriced: its uses add nothing to a cost, and a request that
    /// declares the tool cannot be bounded
    /// ([`max_cost_micro_usd`](Self::max_cost_micro_usd)). A bound taken within a day of
    /// `ends` already treats the kind as unpriced, since the call can be billed after it.
    /// [`builtin_tool_fee_ends`](Self::builtin_tool_fee_ends) reads the end back.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::pricing::{BuiltinToolFee, PriceVendor, PricingCatalog};
    /// use chrono::{TimeZone, Utc};
    ///
    /// let ends = Utc.with_ymd_and_hms(2027, 1, 15, 23, 59, 0).unwrap();
    /// let pilot = BuiltinToolFee::per_use(PriceVendor::Meta, "code_execution", 0.0);
    /// let catalog = PricingCatalog::new("pilot").with_builtin_tool_fee_until(pilot, ends);
    /// assert_eq!(
    ///     catalog.builtin_tool_fee_ends(Some("muse"), "muse-spark-1.3", "code_execution"),
    ///     Some(ends)
    /// );
    /// ```
    pub fn with_builtin_tool_fee_until(mut self, fee: BuiltinToolFee, ends: DateTime<Utc>) -> Self {
        self.fee_ends.push((self.fees.len(), ends));
        self.fees.push(fee);
        self
    }

    /// Every built-in tool fee in the catalog.
    pub fn builtin_tool_fees(&self) -> &[BuiltinToolFee] {
        &self.fees
    }

    /// Adds or replaces the price of `price.model` in `price.rate.unit`.
    pub fn with_unit_price(mut self, price: UnitPrice) -> Self {
        self.units.retain(|existing| {
            existing.model != price.model || existing.rate.unit != price.rate.unit
        });
        self.units.push(price);
        self
    }

    /// Every per-unit price in the catalog.
    pub fn unit_prices(&self) -> &[UnitPrice] {
        &self.units
    }

    /// Resolves the price of `unit` on `model` as served by `provider`.
    ///
    /// The model matches as in [`lookup`](Self::lookup): exactly, or as a dated alias.
    /// `None` for `provider` matches any vendor.
    pub fn unit_price(
        &self,
        provider: Option<&str>,
        model: &str,
        unit: UsageUnit,
    ) -> Option<&UnitPrice> {
        let canonical = canonical_model_id(model);
        let candidates = self.units.iter().filter(|price| price.rate.unit == unit);
        let candidate =
            candidates.clone().find(|price| price.model == canonical).or_else(|| {
                candidates
                    .filter(|price| is_snapshot_of(&canonical, &price.model))
                    .max_by_key(|price| price.model.len())
            })?;
        match provider {
            Some(provider) if !candidate.vendor.billed_by(provider) => None,
            _ => Some(candidate),
        }
    }

    /// Cost in micro-USD of `usage` on `model` as served by `provider`, or `None` when a
    /// unit it counts has no price.
    ///
    /// Pass the most a call can use to get the bound its spend hold reserves, and what it
    /// used to get what it commits.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{UsageUnit, UsageVector};
    /// use adk_model::pricing::PricingCatalog;
    ///
    /// let catalog = PricingCatalog::standard();
    /// // 90.4 s of audio bills as 90 s at $0.18 per hour.
    /// let audio = UsageVector::new().with(UsageUnit::AudioMillis, 90_400);
    /// assert_eq!(
    ///     catalog.unit_cost_micro_usd(Some("muse"), "muse-voice-transcribe-1.0", &audio),
    ///     Some(4_500)
    /// );
    /// let pages = UsageVector::new().with(UsageUnit::Pages, 1);
    /// assert_eq!(catalog.unit_cost_micro_usd(Some("muse"), "muse-voice-transcribe-1.0", &pages), None);
    /// ```
    pub fn unit_cost_micro_usd(
        &self,
        provider: Option<&str>,
        model: &str,
        usage: &UsageVector,
    ) -> Option<u64> {
        usage.iter().try_fold(0u64, |total, (unit, amount)| {
            let price = self.unit_price(provider, model, unit)?;
            Some(total.saturating_add(price.rate.cost_micro_usd(amount)))
        })
    }

    /// Resolves the fee for `kind` on `model` as served by `provider`.
    ///
    /// Fees apply only on the vendor's own API ([`PriceVendor::first_party`]);
    /// `None` for `provider` matches any vendor. A fee recorded with an end
    /// ([`with_builtin_tool_fee_until`](Self::with_builtin_tool_fee_until)) resolves until then.
    pub fn builtin_tool_fee(
        &self,
        provider: Option<&str>,
        model: &str,
        kind: &str,
    ) -> Option<&BuiltinToolFee> {
        self.builtin_tool_fee_at(provider, model, kind, Utc::now())
    }

    /// When the fee for `kind` on `model` as served by `provider` stops applying, for a fee
    /// recorded with an end, such as a free pilot; `None` for a fee without one, or no fee.
    ///
    /// The end is returned after it has passed too, so it marks when the price must be read
    /// again. See [`with_builtin_tool_fee_until`](Self::with_builtin_tool_fee_until).
    pub fn builtin_tool_fee_ends(
        &self,
        provider: Option<&str>,
        model: &str,
        kind: &str,
    ) -> Option<DateTime<Utc>> {
        let vendor = self.lookup(provider, model).map(|price| price.vendor);
        self.fees
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, fee)| fee_matches(fee, vendor, provider, model, kind))
            .find_map(|(index, _)| {
                self.fee_ends.iter().find(|(fee, _)| *fee == index).map(|(_, ends)| *ends)
            })
    }

    fn builtin_tool_fee_at(
        &self,
        provider: Option<&str>,
        model: &str,
        kind: &str,
        at: DateTime<Utc>,
    ) -> Option<&BuiltinToolFee> {
        let vendor = self.lookup(provider, model).map(|price| price.vendor);
        self.matching_fee_at(vendor, provider, model, kind, at)
    }

    /// The latest-added fee for `kind` on `model` of `vendor` (`None` matches any vendor) as
    /// served by `provider`, in force at `at`.
    fn matching_fee_at(
        &self,
        vendor: Option<PriceVendor>,
        provider: Option<&str>,
        model: &str,
        kind: &str,
        at: DateTime<Utc>,
    ) -> Option<&BuiltinToolFee> {
        self.fees
            .iter()
            .enumerate()
            .rev()
            .find(|(index, fee)| {
                fee_matches(fee, vendor, provider, model, kind) && self.fee_in_force(*index, at)
            })
            .map(|(_, fee)| fee)
    }

    /// Whether the fee at `index` in `fees` applies at `at`: always, unless it was recorded
    /// with an end that has passed.
    fn fee_in_force(&self, index: usize, at: DateTime<Utc>) -> bool {
        self.fee_ends.iter().all(|(fee, ends)| *fee != index || at < *ends)
    }

    /// Fees in USD for the built-in tool uses in `usage`. Unpriced kinds add nothing.
    pub fn builtin_tool_cost_usd(
        &self,
        provider: Option<&str>,
        model: &str,
        usage: &UsageMetadata,
    ) -> f64 {
        usage
            .builtin_tool_uses
            .iter()
            .filter_map(|used| match self.builtin_tool_fee(provider, model, &used.kind) {
                Some(fee) => Some(fee.cost_usd(used.count)),
                None => {
                    tracing::debug!(
                        builtin_tool.kind = %used.kind,
                        gen_ai.request.model = %model,
                        "no published fee for built-in tool; cost covers tokens only"
                    );
                    None
                }
            })
            .sum()
    }

    /// The most tokens a request to `model` as served by `provider` may carry, as its vendor
    /// publishes it, or `None` when the catalog has no figure for it.
    ///
    /// Model ids resolve as in [`lookup`](Self::lookup).
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::pricing::PricingCatalog;
    ///
    /// let catalog = PricingCatalog::standard();
    /// assert_eq!(catalog.context_window(Some("anthropic"), "claude-sonnet-5-5"), Some(1_000_000));
    /// assert_eq!(catalog.context_window(Some("gemini"), "gemini-3.8-flash"), Some(1_048_576));
    /// assert_eq!(catalog.context_window(Some("openai"), "my-fine-tune"), None);
    /// ```
    pub fn context_window(&self, provider: Option<&str>, model: &str) -> Option<u64> {
        self.lookup(provider, model)
            .or_else(|| self.rate_card(provider, model).map(RateCard::standard))?
            .context_window_tokens
    }

    /// Resolves the price for `model` as served by `provider`.
    ///
    /// `provider` is the [`LlmResponse::provider`](adk_core::LlmResponse::provider)
    /// identifier. `None` matches any vendor, for callers that price a model
    /// they know to be billed at list price.
    pub fn lookup(&self, provider: Option<&str>, model: &str) -> Option<&ModelPrice> {
        let canonical = canonical_model_id(model);
        let candidate =
            self.prices.iter().find(|price| price.model == canonical).or_else(|| {
                self.prices
                    .iter()
                    .filter(|price| is_snapshot_of(&canonical, &price.model))
                    .max_by_key(|price| price.model.len())
            })?;
        match provider {
            Some(provider) if !candidate.vendor.billed_by(provider) => None,
            _ => Some(candidate),
        }
    }

    /// Upper bound in micro-USD on what `request` can cost on `model` as served by
    /// `provider`, or `None` when it cannot be bounded.
    ///
    /// `max_output_tokens` is the output cap the client sends with the request; `None`
    /// uses the model's maximum output ([`ModelPrice::max_output_tokens`]), or zero on an
    /// endpoint whose output is free.
    ///
    /// Each declared built-in tool is bounded by its own recorded fee
    /// ([`builtin_tool_fee`](Self::builtin_tool_fee)), never by another tool's: a per-response
    /// fee counts once, and a per-use fee, zero included, counts up to the uses the request
    /// allows — the tool's `max_uses`, or `max_tool_calls` in `extensions["openai"]` (OpenAI) or
    /// `extensions["muse"]` (Meta), which caps a response's built-in tool calls across tools.
    /// A tool the client executes (computer use, Anthropic's bash and text editor, OpenAI's
    /// `apply_patch` and a `local` shell) needs neither a fee nor a cap. A fee recorded with an
    /// end bounds only while it stays in force for the next day.
    ///
    /// The bound is `None` for an unpriced model, a model with neither output cap, a request
    /// whose input size is unknown ([`request_input_token_bound`]), or a request declaring a
    /// server-run built-in tool with no recorded fee (OpenAI's `code_interpreter`, a hosted
    /// shell and MCP, billed by container time or not published) or a per-use one without a cap.
    /// The input tokens a server-run tool's results add are not in the bound. Local Ollama
    /// models bound at zero.
    ///
    /// A model with a [`RateCard`] is bounded at the tier the request asks for in
    /// `extensions["openai"]["service_tier"]` or `extensions["adk"]["service_tier"]`, the
    /// standard tier when it asks for none or for `auto`, and `None` when the card does not
    /// offer that tier. A project whose default tier is a premium one asks for it explicitly
    /// so the bound covers it. Regional-processing uplifts are not in the bound.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{Content, LlmRequest};
    /// use adk_model::pricing::PricingCatalog;
    ///
    /// let request = LlmRequest::new("gpt-4.1", vec![Content::new("user").with_text("hi")]);
    /// let catalog = PricingCatalog::standard();
    /// let bound = catalog.max_cost_micro_usd(Some("openai"), "gpt-4.1", &request, Some(1_000));
    /// // (2,048 + 16 + 2) input tokens × $2.00 + 1,000 output tokens × $8.00, rounded up.
    /// assert_eq!(bound, Some(12_133));
    /// assert_eq!(catalog.max_cost_micro_usd(Some("openai"), "my-fine-tune", &request, Some(1_000)), None);
    /// ```
    pub fn max_cost_micro_usd(
        &self,
        provider: Option<&str>,
        model: &str,
        request: &LlmRequest,
        max_output_tokens: Option<u64>,
    ) -> Option<u64> {
        self.max_cost_micro_usd_at(
            provider,
            model,
            request,
            max_output_tokens,
            requested_tier(request),
        )
    }

    /// [`max_cost_micro_usd`](Self::max_cost_micro_usd) at `tier`, for a client that sends a
    /// tier the request does not name, such as Anthropic fast mode set on the client.
    pub(crate) fn max_cost_micro_usd_at(
        &self,
        provider: Option<&str>,
        model: &str,
        request: &LlmRequest,
        max_output_tokens: Option<u64>,
        tier: Option<PriceTier>,
    ) -> Option<u64> {
        if provider == Some("ollama") {
            return (!model.contains("cloud")).then_some(0);
        }
        let now = Utc::now();
        // A call that starts before a scheduled rate change can be priced after it.
        let tomorrow = now + chrono::Duration::days(1);
        let (vendor, usd) = match self.rate_card(provider, model) {
            Some(card) => {
                let output = max_output_tokens
                    .or(card.standard.max_output_tokens)
                    .or_else(|| self.lookup(provider, model)?.max_output_tokens)
                    .or_else(|| card.output_is_free().then_some(0))?;
                let prompt = request_input_token_bound(request)?;
                let context = PriceContext { tier, ..PriceContext::new() };
                let today = card.max_cost_usd(prompt, output, &context.priced_at(now))?;
                let next = card.max_cost_usd(prompt, output, &context.priced_at(tomorrow))?;
                (card.vendor(), today.max(next))
            }
            None => {
                // Only a rate card prices a tier above the standard rate; a discount tier is
                // bounded by the standard rate.
                if matches!(tier, Some(PriceTier::Priority | PriceTier::Ultrafast)) {
                    return None;
                }
                let price = self.lookup(provider, model)?;
                let output = max_output_tokens.or(price.max_output_tokens)?;
                let prompt = request_input_token_bound(request)?;
                let today = price.max_cost_usd(prompt, output, now.date_naive());
                let next = price.max_cost_usd(prompt, output, tomorrow.date_naive());
                (price.vendor, today.max(next))
            }
        };
        let usd = usd + self.builtin_tool_fee_bound_usd(provider, model, vendor, request, now)?;
        // One extra micro-USD absorbs floating-point rounding in the commit.
        adk_core::usd_to_micro_usd(usd).map(|micro| micro.saturating_add(1))
    }

    /// Upper bound in USD on the built-in tool fees one response to `request` can incur.
    ///
    /// Each declared tool is priced at its own fee, in force both at `at` and a day later:
    /// a per-response fee once, a per-use fee (zero included) up to the uses the request allows
    /// — the tool's `max_uses`, or the request's `max_tool_calls`, which caps every tool's
    /// calls together and is spent on the dearest tools first. A tool the client executes
    /// needs neither a fee nor a cap. A server-run tool with no fee, or a per-use one without
    /// a cap, leaves the request unbounded.
    fn builtin_tool_fee_bound_usd(
        &self,
        provider: Option<&str>,
        model: &str,
        vendor: PriceVendor,
        request: &LlmRequest,
        at: DateTime<Utc>,
    ) -> Option<f64> {
        let declared: Vec<&serde_json::Value> =
            request.tools.values().filter_map(adk_core::builtin_tool_configuration).collect();
        if declared.is_empty() {
            return Some(0.0);
        }
        // A call that starts before a fee's recorded end can be billed after it.
        let later = at + chrono::Duration::days(1);
        let mut per_response = 0.0;
        let mut billed_per_response: Vec<&str> = Vec::new();
        let mut per_use: Vec<(f64, Option<u64>)> = Vec::new();
        for configuration in declared {
            let kind = declared_kind(configuration)?;
            if client_executed(kind, configuration) {
                continue;
            }
            let fee_at = |when| self.matching_fee_at(Some(vendor), provider, model, kind, when);
            let (now, then) = (fee_at(at)?, fee_at(later)?);
            let usd = now.usd.max(then.usd);
            if now.unit == FeeUnit::PerResponse && then.unit == FeeUnit::PerResponse {
                if !billed_per_response.contains(&kind) {
                    billed_per_response.push(kind);
                    per_response += usd;
                }
            } else {
                per_use
                    .push((usd, configuration.get("max_uses").and_then(serde_json::Value::as_u64)));
            }
        }
        // The namespace the vendor's own client sends as `max_tool_calls`.
        let namespace = match vendor {
            PriceVendor::OpenAI => Some("openai"),
            PriceVendor::Meta => Some("muse"),
            _ => None,
        };
        let mut calls_left = namespace.and_then(|namespace| {
            request.config.as_ref()?.extensions.get(namespace)?.get("max_tool_calls")?.as_u64()
        });
        per_use.sort_by(|(left, _), (right, _)| right.total_cmp(left));
        let mut usd = per_response;
        for (fee, own_cap) in per_use {
            // A zero fee still needs a cap: a server-run tool's results return as input tokens
            // the request's size does not bound, so its uses must be limited.
            let uses = match (own_cap, calls_left) {
                (Some(cap), Some(left)) => cap.min(left),
                (Some(cap), None) => cap,
                (None, Some(left)) => left,
                (None, None) => return None,
            };
            if let Some(left) = calls_left.as_mut() {
                *left -= uses;
            }
            usd += uses as f64 * fee;
        }
        Some(usd)
    }

    /// Cost in USD of one response's usage at the standard tier, now, or `None` when the
    /// model is unpriced.
    ///
    /// The cost is the token cost plus the fees for the response's
    /// [`builtin_tool_uses`](UsageMetadata::builtin_tool_uses) that the catalog
    /// prices. Local Ollama models cost zero. [`cost_usd_with`](Self::cost_usd_with) prices
    /// another tier.
    pub fn cost_usd(
        &self,
        provider: Option<&str>,
        model: &str,
        usage: &UsageMetadata,
    ) -> Option<f64> {
        self.cost_usd_with(provider, model, usage, &PriceContext::new())
    }

    /// Cost in USD of one response's usage served as `context` describes, or `None` when the
    /// model, or the tier, window or uplift `context` names, is unpriced.
    ///
    /// The model's [`RateCard`] prices it when it has one; otherwise its [`ModelPrice`]
    /// prices the standard tier and nothing else. Built-in tool fees are added as in
    /// [`cost_usd`](Self::cost_usd).
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::UsageMetadata;
    /// use adk_model::pricing::{PriceContext, PricingCatalog};
    ///
    /// let catalog = PricingCatalog::standard();
    /// let usage = UsageMetadata {
    ///     prompt_token_count: 100_000,
    ///     candidates_token_count: 10_000,
    ///     ..Default::default()
    /// };
    /// let served = PriceContext::new().with_served_tier("priority");
    /// let fast = catalog.cost_usd_with(Some("openai"), "gpt-6.3-astra-2026-12-11", &usage, &served);
    /// // 100K × $16.00 + 10K × $80.00: twice the standard rates.
    /// assert!((fast.unwrap() - 2.40).abs() < 1e-9);
    /// // gpt-4.1 has no rate card, so only its standard tier is priced.
    /// assert_eq!(catalog.cost_usd_with(Some("openai"), "gpt-4.1", &usage, &served), None);
    /// ```
    pub fn cost_usd_with(
        &self,
        provider: Option<&str>,
        model: &str,
        usage: &UsageMetadata,
        context: &PriceContext,
    ) -> Option<f64> {
        if provider == Some("ollama") {
            return (!model.contains("cloud")).then_some(0.0);
        }
        let tokens = self.usage_cost_usd(provider, model, &ModalityUsage::from(usage), context)?;
        Some(tokens + self.builtin_tool_cost_usd(provider, model, usage))
    }

    /// Cost in micro-USD of the call `receipt` records, priced from what it says was served:
    /// the provider, the served model (else the requested one), the tier served, its usage by
    /// modality with cache writes split by TTL, its session time, and when it was made.
    ///
    /// `None` when the model or the tier served is unpriced. A receipt carries no built-in
    /// tool uses, so their fees are not included.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{ModalityUsage, Receipt};
    /// use adk_model::pricing::PricingCatalog;
    ///
    /// let mut usage = ModalityUsage::default();
    /// usage.duration_active_ms = 120_000;
    /// usage.duration_standby_ms = 60_000;
    /// let receipt = Receipt::new("gpt-live-1.1", "sha256:00")
    ///     .with_provider("openai-live")
    ///     .with_usage(usage);
    /// // Two active minutes at $0.05 and one standby minute at $0.02.
    /// assert_eq!(PricingCatalog::standard().receipt_cost_micro_usd(&receipt), Some(120_000));
    /// ```
    pub fn receipt_cost_micro_usd(&self, receipt: &Receipt) -> Option<u64> {
        let provider = receipt.provider.as_deref();
        let mut context = PriceContext::new().priced_at(receipt.at);
        if let Some(tier) = &receipt.tier_served {
            context = context.with_served_tier(tier);
        }
        let usd = if provider == Some("ollama") {
            let model = receipt.served_model.as_deref().unwrap_or(&receipt.requested_model);
            (!model.contains("cloud")).then_some(0.0)?
        } else {
            receipt
                .served_model
                .as_deref()
                .and_then(|served| self.usage_cost_usd(provider, served, &receipt.usage, &context))
                .or_else(|| {
                    self.usage_cost_usd(
                        provider,
                        &receipt.requested_model,
                        &receipt.usage,
                        &context,
                    )
                })?
        };
        adk_core::usd_to_micro_usd(usd)
    }

    /// Token and session-time cost of `usage`: the model's rate card when it has one, else
    /// its standard [`ModelPrice`] for a standard-tier call without session time.
    fn usage_cost_usd(
        &self,
        provider: Option<&str>,
        model: &str,
        usage: &ModalityUsage,
        context: &PriceContext,
    ) -> Option<f64> {
        if let Some(card) = self.rate_card(provider, model) {
            return card.cost_usd(usage, context);
        }
        let price = self.lookup(provider, model)?;
        if !context.is_standard() || has_session_time(usage) {
            return None;
        }
        let at = context.at.unwrap_or_else(Utc::now);
        Some(token_cost_usd(usage, &price.rates_at(prompt_tokens(usage), at)))
    }
}

/// Whether `usage` reports a live session's time, which only a session card prices.
fn has_session_time(usage: &ModalityUsage) -> bool {
    usage.duration_active_ms > 0 || usage.duration_standby_ms > 0 || usage.duration_video_ms > 0
}

/// Whether `fee` is the one for `kind` on `model` as served by `provider`, whose catalog
/// vendor is `vendor` (`None` when the model is unpriced).
fn fee_matches(
    fee: &BuiltinToolFee,
    vendor: Option<PriceVendor>,
    provider: Option<&str>,
    model: &str,
    kind: &str,
) -> bool {
    fee.kind == kind
        && vendor.is_none_or(|vendor| vendor == fee.vendor)
        && provider.is_none_or(|provider| fee.vendor.first_party(provider))
        && fee.applies_to(model)
}

/// Built-in tool kinds the client executes, which no vendor bills beyond tokens: computer use
/// (OpenAI, Gemini, Anthropic's computer and browser toolsets), Anthropic's bash, text editor
/// and memory tools, and OpenAI's `apply_patch` and `local_shell`.
const CLIENT_EXECUTED_KINDS: [&str; 10] = [
    "computer",
    "computer_use",
    "computer_use_preview",
    "computer_toolset",
    "browser_toolset",
    "bash",
    "text_editor",
    "memory",
    "apply_patch",
    "local_shell",
];

/// Whether the client executes the built-in tool `configuration` declares as `kind`: a
/// [`CLIENT_EXECUTED_KINDS`] kind, or OpenAI's shell in a `local` environment (a hosted shell
/// runs in a container OpenAI bills by time).
fn client_executed(kind: &str, configuration: &serde_json::Value) -> bool {
    CLIENT_EXECUTED_KINDS.contains(&kind)
        || (kind == "shell"
            && configuration.pointer("/environment/type").and_then(serde_json::Value::as_str)
                == Some("local"))
}

/// The [`BuiltinToolUse::kind`](adk_core::BuiltinToolUse::kind) a built-in tool's
/// provider-native configuration declares: its `type` without a version date (Anthropic
/// `web_search_20250305`, OpenAI `web_search_2025_08_26`), or for Gemini, which names a tool by
/// its one key (`{"google_search": {}}`), that key in snake case. OpenAI's `code_interpreter`
/// and DeepSeek's hosted web tools are named as their uses are reported. `None` for a
/// configuration whose kind cannot be read.
fn declared_kind(configuration: &serde_json::Value) -> Option<&str> {
    let kind = match configuration.get("type") {
        Some(kind) => kind.as_str()?,
        None => match configuration.as_object()? {
            object if object.len() == 1 => object.keys().next()?.as_str(),
            _ => return None,
        },
    };
    let digits = |text: &str, len: usize| {
        text.len() == len && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    let kind = match kind.rsplit_once('_') {
        Some((base, date)) if digits(date, 8) => base,
        // `_YYYY_MM_DD`.
        Some((rest, day)) if digits(day, 2) => match rest.rsplit_once('_') {
            Some((rest, month)) if digits(month, 2) => match rest.rsplit_once('_') {
                Some((base, year)) if digits(year, 4) => base,
                _ => kind,
            },
            _ => kind,
        },
        _ => kind,
    };
    Some(match kind {
        "code_interpreter" | "codeExecution" => "code_execution",
        "googleSearch" => "google_search",
        "googleMaps" => "google_maps",
        "urlContext" => "url_context",
        "fileSearch" => "file_search",
        "computerUse" => "computer_use",
        "deepseek_web_search" => "web_search",
        "deepseek_read_url" => "web_fetch",
        kind => kind,
    })
}

/// The tier a request asks for: `extensions["openai"]["service_tier"]`, else
/// `extensions["adk"]["service_tier"]`.
fn requested_tier(request: &LlmRequest) -> Option<PriceTier> {
    let extensions = &request.config.as_ref()?.extensions;
    ["openai", "adk"]
        .into_iter()
        .find_map(|namespace| extensions.get(namespace)?.get("service_tier")?.as_str())
        .and_then(PriceTier::from_served)
}

/// Prompt tokens, cache reads and writes included.
fn prompt_tokens(usage: &ModalityUsage) -> u64 {
    usage
        .input_text
        .saturating_add(usage.input_image)
        .saturating_add(usage.input_audio)
        .saturating_add(usage.input_video)
}

/// Cost in USD of `usage`'s tokens at `rates`, each prompt token billed once: uncached, read
/// from a cache, or written to a cache with the short or the long TTL.
fn token_cost_usd(usage: &ModalityUsage, rates: &ModelRates) -> f64 {
    let writes = usage.cache_write_short.saturating_add(usage.cache_write_long);
    let uncached = prompt_tokens(usage).saturating_sub(usage.cache_read.saturating_add(writes));
    let output =
        usage.output_text.saturating_add(usage.output_audio).saturating_add(usage.reasoning);
    (uncached as f64 * rates.input
        + usage.cache_read as f64 * rates.cache_read
        + usage.cache_write_short as f64 * rates.cache_write_5m
        + usage.cache_write_long as f64 * rates.cache_write_1h
        + output as f64 * rates.output)
        / 1_000_000.0
}

/// Tokens counted for one inline image, audio or video part when its byte size is smaller.
///
/// Providers bill media by dimensions or duration rather than bytes, so a small but
/// highly compressed file can cost more tokens than it has bytes.
pub const MEDIA_PART_MIN_TOKENS: u64 = 16_384;

/// Fixed input tokens added to every request bound for provider-side framing: role
/// markers, tool-use system prompts and response-format instructions.
pub const REQUEST_OVERHEAD_TOKENS: u64 = 2_048;

/// Upper bound on the input tokens of `request`, or `None` when the request references
/// content whose size is unknown (a `FileData` URI).
///
/// Every tokenizer `adk-model` providers use emits at most one token per UTF-8 byte, so
/// the byte length of each text and JSON part bounds its tokens. Inline media counts its
/// byte length, at least [`MEDIA_PART_MIN_TOKENS`]; [`REQUEST_OVERHEAD_TOKENS`] plus 16
/// tokens per message and per tool cover the framing a provider adds.
///
/// # Example
///
/// ```
/// use adk_core::{Content, LlmRequest};
/// use adk_model::pricing::{REQUEST_OVERHEAD_TOKENS, request_input_token_bound};
///
/// let request = LlmRequest::new("gpt-5.4-mini", vec![Content::new("user").with_text("hello")]);
/// assert_eq!(request_input_token_bound(&request), Some(REQUEST_OVERHEAD_TOKENS + 16 + 5));
/// ```
pub fn request_input_token_bound(request: &LlmRequest) -> Option<u64> {
    let json_len = |value: &dyn erased::Json| value.byte_len();
    let mut tokens = REQUEST_OVERHEAD_TOKENS;
    for content in &request.contents {
        tokens = tokens.saturating_add(16);
        for part in &content.parts {
            let part_tokens = match part {
                Part::Text { text } => text.len() as u64,
                Part::Thinking { thinking, signature } => {
                    (thinking.len() + signature.as_ref().map_or(0, String::len)) as u64
                }
                Part::InlineData { data, .. } => (data.len() as u64).max(MEDIA_PART_MIN_TOKENS),
                Part::FileData { .. } => return None,
                _ => json_len(part),
            };
            tokens = tokens.saturating_add(part_tokens);
        }
    }
    for declaration in request.tools.values() {
        tokens = tokens.saturating_add(16).saturating_add(json_len(declaration));
    }
    if let Some(config) = &request.config {
        if let Some(schema) = &config.response_schema {
            tokens = tokens.saturating_add(json_len(schema));
        }
        tokens = tokens.saturating_add(config.stop_sequences.iter().map(|s| s.len() as u64).sum());
    }
    Some(tokens)
}

/// The output cap a request sets, if any.
#[cfg(any(
    feature = "anthropic",
    feature = "azure-ai",
    feature = "bedrock",
    feature = "gemini",
    feature = "ollama",
    feature = "openai"
))]
pub(crate) fn request_output_cap(request: &LlmRequest) -> Option<u64> {
    request
        .config
        .as_ref()
        .and_then(|config| config.max_output_tokens)
        .and_then(|tokens| u64::try_from(tokens).ok())
}

mod erased {
    /// Serialized JSON length of a value, for token bounds.
    pub trait Json {
        fn byte_len(&self) -> u64;
    }

    impl<T: serde::Serialize> Json for T {
        fn byte_len(&self) -> u64 {
            serde_json::to_vec(self).map_or(u64::MAX / 4, |bytes| bytes.len() as u64)
        }
    }
}

/// Strips transport prefixes and suffixes so a served identifier matches the catalog.
fn canonical_model_id(model: &str) -> String {
    let lowered = model.trim().to_ascii_lowercase();
    let mut id = lowered.rsplit('/').next().unwrap_or(&lowered);
    // Bedrock cross-region inference profiles and vendor prefixes.
    for region in ["us.", "eu.", "apac.", "global.", "us-gov.", "jp.", "au.", "ca."] {
        if let Some(rest) = id.strip_prefix(region) {
            id = rest;
            break;
        }
    }
    if let Some(rest) = id.strip_prefix("anthropic.") {
        id = rest;
    }
    // Bedrock model versions: `-v1:0`, `-v2`.
    let id = match id.rfind("-v") {
        Some(index)
            if id[index + 2..]
                .split(':')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) =>
        {
            &id[..index]
        }
        _ => id,
    };
    // Vertex AI pins Claude versions with `@`; OpenRouter writes Claude versions with dots.
    let mut id = id.replace('@', "-");
    if id.starts_with("claude-") {
        id = id.replace('.', "-");
    }
    id
}

/// Whether `canonical` is a snapshot of `model`: `model` followed by a version suffix. A
/// Mistral `-YYMM` suffix names a separate release with its own price, so it is never a
/// snapshot: the retired `mistral-large-2411` is not Mistral Large 4.
fn is_snapshot_of(canonical: &str, model: &str) -> bool {
    const MISTRAL_FAMILIES: [&str; 8] = [
        "mistral-",
        "codestral",
        "magistral-",
        "devstral-",
        "ministral-",
        "pixtral-",
        "voxtral-",
        "open-mistral",
    ];
    canonical.strip_prefix(model).is_some_and(|rest| {
        is_version_suffix(rest)
            && !(MISTRAL_FAMILIES.iter().any(|family| model.starts_with(family))
                && rest.bytes().skip(1).all(|b| b.is_ascii_digit()))
    })
}

/// A dated or revision suffix: `-20250929`, `-2025-04-14`, `-001` or `-latest`.
fn is_version_suffix(rest: &str) -> bool {
    let Some(rest) = rest.strip_prefix('-') else {
        return false;
    };
    if rest == "latest" {
        return true;
    }
    let digits =
        |part: &str, len: usize| part.len() == len && part.bytes().all(|b| b.is_ascii_digit());
    if rest.len() >= 3 && rest.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let parts: Vec<&str> = rest.split('-').collect();
    matches!(parts.as_slice(), [year, month, day] if digits(year, 4) && digits(month, 2) && digits(day, 2))
}

fn standard_catalog() -> PricingCatalog {
    use PriceVendor::{Anthropic, DeepSeek, Google, Groq, Meta, Mistral, OpenAI, XAi};

    let gemini = |model: &str, input: f64, output: f64, cache_read: f64| {
        ModelPrice::new(Google, model, ModelRates::new(input, output).with_cache_read(cache_read))
    };
    let openai = |model: &str, input: f64, output: f64, cache_read: f64| {
        ModelPrice::new(OpenAI, model, ModelRates::new(input, output).with_cache_read(cache_read))
    };
    let claude = |model: &str, input: f64, output: f64, read: f64, write_5m: f64, write_1h: f64| {
        ModelPrice::new(
            Anthropic,
            model,
            ModelRates::new(input, output)
                .with_cache_read(read)
                .with_cache_writes(write_5m, write_1h),
        )
    };
    // Gemini's long-context rates apply to prompts over 200K tokens.
    const GEMINI_LONG: u64 = 200_001;
    // OpenAI's long-context rates apply above 272K input tokens.
    const OPENAI_LONG: u64 = 272_001;
    // GPT-6 cache writes bill 1.25× input (30-minute TTL) or 2.5× input (12-hour TTL); above
    // 272K input tokens the whole request pays 2× the input and cache rates and 1.5× output.
    let gpt_6 = |model: &str, input: f64, output: f64, cache_read: f64| {
        ModelPrice::new(
            OpenAI,
            model,
            ModelRates::new(input, output)
                .with_cache_read(cache_read)
                .with_cache_writes(input * 1.25, input * 2.5),
        )
        .with_long_context(
            OPENAI_LONG,
            ModelRates::new(input * 2.0, output * 1.5)
                .with_cache_read(cache_read * 2.0)
                .with_cache_writes(input * 2.5, input * 5.0),
        )
    };
    // xAI bills every token of a request at the long-context rate once the prompt
    // reaches 200K tokens.
    const XAI_LONG: u64 = 200_000;
    let cached = |vendor: PriceVendor, model: &str, input: f64, output: f64, cache_read: f64| {
        ModelPrice::new(vendor, model, ModelRates::new(input, output).with_cache_read(cache_read))
    };
    let deepseek_off_peak = OffPeak::weekdays(0.5, &[(1, 4), (6, 10)]);
    let grok = |model: &str, base: (f64, f64, f64), long: (f64, f64, f64)| {
        cached(XAi, model, base.0, base.2, base.1)
            .with_long_context(XAI_LONG, ModelRates::new(long.0, long.2).with_cache_read(long.1))
    };
    // (input, cached input, output) per million tokens.
    let grok_47 = ((2.00, 0.50, 6.00), (4.00, 1.00, 12.00));
    let grok_45 = ((2.00, 0.30, 6.00), (4.00, 0.60, 12.00));
    let grok_420 = ((1.25, 0.20, 2.50), (2.50, 0.40, 5.00));
    let grok_build = ((1.00, 0.20, 2.00), (2.00, 0.40, 4.00));
    // Gemini 3.8, 3.7 and 3.6 Flash introductory rates end on 2026-12-31.
    let flash_2027 = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap_or(NaiveDate::MAX);
    let flash_2027_rates = ModelRates::new(1.50, 7.50).with_cache_read(0.15);
    // Gemini 4 Carbon and Argon introductory rates end on 2026-11-30.
    let gemini_4_december = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap_or(NaiveDate::MAX);
    let gemini_4_rates = ModelRates::new(4.00, 20.00).with_cache_read(0.20);

    let prices = vec![
        // ── Google Gemini ──
        // https://aistudio.google.com/docs/pricing, retrieved 2026-11-29. `gemini-3.7-flash`
        // is deprecated and not listed there; requests for it are routed to and reported as
        // `gemini-3.8-flash` (https://aistudio.google.com/docs/deprecations). Gemini Helium
        // from the same page, retrieved 2026-12-19: one rate at every prompt size.
        gemini("gemini-helium", 1.50, 7.50, 0.075),
        gemini("gemini-4-hydrogen", 1.50, 7.50, 0.075),
        gemini("gemini-4-neon", 3.00, 15.00, 0.15),
        gemini("gemini-4-carbon", 2.00, 10.00, 0.10).with_change(gemini_4_december, gemini_4_rates),
        gemini("gemini-4-argon", 2.00, 10.00, 0.10).with_change(gemini_4_december, gemini_4_rates),
        gemini("gemini-3.8-flash", 0.75, 3.75, 0.075).with_change(flash_2027, flash_2027_rates),
        gemini("gemini-3.7-flash", 0.75, 3.75, 0.075).with_change(flash_2027, flash_2027_rates),
        gemini("gemini-3.6-flash", 0.75, 3.75, 0.075).with_change(flash_2027, flash_2027_rates),
        gemini("gemini-3.5-flash", 1.50, 9.00, 0.15),
        gemini("gemini-3.5-flash-lite", 0.30, 2.50, 0.03),
        gemini("gemini-3.1-pro-preview-customtools", 2.00, 12.00, 0.20)
            .with_long_context(GEMINI_LONG, ModelRates::new(4.00, 18.00).with_cache_read(0.40)),
        gemini("gemini-3.1-pro-preview", 2.00, 12.00, 0.20)
            .with_long_context(GEMINI_LONG, ModelRates::new(4.00, 18.00).with_cache_read(0.40)),
        gemini("gemini-3-pro-preview", 2.00, 12.00, 0.20)
            .with_long_context(GEMINI_LONG, ModelRates::new(4.00, 18.00).with_cache_read(0.40)),
        gemini("gemini-3.1-flash-lite", 0.25, 1.50, 0.025),
        gemini("gemini-3-flash-preview", 0.50, 3.00, 0.05),
        gemini("gemini-2.5-pro", 1.25, 10.00, 0.125)
            .with_long_context(GEMINI_LONG, ModelRates::new(2.50, 15.00).with_cache_read(0.25)),
        gemini("gemini-2.5-flash", 0.30, 2.50, 0.03),
        gemini("gemini-2.5-flash-preview-09-2025", 0.30, 2.50, 0.03),
        gemini("gemini-2.5-flash-lite", 0.10, 0.40, 0.01),
        gemini("gemini-2.5-flash-lite-preview-09-2025", 0.10, 0.40, 0.01),
        // Image output is billed at this rate; text output costs less.
        gemini("gemini-2.5-flash-image", 0.30, 30.00, 0.30),
        gemini("gemini-2.5-flash-image-preview", 0.30, 30.00, 0.30),
        gemini("gemini-2.5-computer-use-preview-10-2025", 1.25, 10.00, 1.25)
            .with_long_context(GEMINI_LONG, ModelRates::new(2.50, 15.00)),
        gemini("gemini-2.5-flash-preview-tts", 0.50, 10.00, 0.50),
        gemini("gemini-2.5-pro-preview-tts", 1.00, 20.00, 1.00),
        gemini("gemini-embedding-2", 0.20, 0.0, 0.20),
        gemini("gemini-embedding-001", 0.15, 0.0, 0.15),
        // ── OpenAI ──
        // https://developers.openai.com/api/docs/pricing, retrieved 2026-12-18: "Short
        // context: ≤272K input tokens. Long context: >272K input tokens." Rate cards in
        // `standard_rate_cards` price the other tiers.
        gpt_6("gpt-6.3-astra", 8.00, 40.00, 0.40),
        gpt_6("gpt-6.2-astra", 8.00, 40.00, 0.40),
        gpt_6("gpt-6-astra", 10.00, 50.00, 1.00),
        gpt_6("gpt-6.2-sol", 2.00, 10.00, 0.10),
        gpt_6("gpt-6.1-sol", 2.00, 10.00, 0.10),
        gpt_6("gpt-6.1-terra", 1.00, 5.00, 0.05),
        gpt_6("gpt-6-sol", 2.00, 10.00, 0.20),
        gpt_6("gpt-6-luna", 0.10, 0.50, 0.01),
        gpt_6("gpt-6-cyber", 20.00, 100.00, 2.00),
        openai("gpt-5.6", 4.00, 20.00, 0.40)
            .with_long_context(OPENAI_LONG, ModelRates::new(8.00, 30.00).with_cache_read(0.80)),
        openai("gpt-5.6-sol", 4.00, 20.00, 0.40)
            .with_long_context(OPENAI_LONG, ModelRates::new(8.00, 30.00).with_cache_read(0.80)),
        openai("daybreak-blue-latest", 4.00, 20.00, 0.40),
        openai("gpt-5.6-terra", 2.00, 12.00, 0.20)
            .with_long_context(OPENAI_LONG, ModelRates::new(4.00, 18.00).with_cache_read(0.40)),
        openai("gpt-5.6-luna", 0.20, 1.20, 0.02)
            .with_long_context(OPENAI_LONG, ModelRates::new(0.40, 1.80).with_cache_read(0.04)),
        openai("gpt-5.6-cyber", 12.50, 75.00, 1.25),
        openai("daybreak-red-latest", 12.50, 75.00, 1.25),
        openai("gpt-5.5", 5.00, 30.00, 0.50)
            .with_long_context(OPENAI_LONG, ModelRates::new(10.00, 45.00).with_cache_read(1.00)),
        openai("gpt-5.5-pro", 30.00, 180.00, 30.00)
            .with_long_context(OPENAI_LONG, ModelRates::new(60.00, 270.00)),
        openai("gpt-5.5-cyber", 12.50, 75.00, 1.25),
        openai("gpt-5.4", 2.50, 15.00, 0.25)
            .with_long_context(OPENAI_LONG, ModelRates::new(5.00, 22.50).with_cache_read(0.50)),
        openai("gpt-5.4-mini", 0.75, 4.50, 0.075),
        openai("gpt-5.4-nano", 0.20, 1.25, 0.02),
        openai("gpt-5.4-pro", 30.00, 180.00, 30.00)
            .with_long_context(OPENAI_LONG, ModelRates::new(60.00, 270.00)),
        openai("gpt-5.3-codex", 1.75, 14.00, 0.175),
        openai("gpt-5.2", 1.75, 14.00, 0.175),
        openai("gpt-5.2-pro", 21.00, 168.00, 21.00),
        openai("gpt-5.1", 1.25, 10.00, 0.125),
        openai("gpt-5", 1.25, 10.00, 0.125),
        openai("gpt-5-mini", 0.25, 2.00, 0.025),
        openai("gpt-5-nano", 0.05, 0.40, 0.005),
        openai("gpt-5-pro", 15.00, 120.00, 15.00),
        openai("gpt-5-search-api", 1.25, 10.00, 0.125),
        openai("chat-latest", 5.00, 30.00, 0.50),
        openai("gpt-4.1", 2.00, 8.00, 0.50),
        openai("gpt-4.1-mini", 0.40, 1.60, 0.10),
        openai("gpt-4.1-nano", 0.10, 0.40, 0.025),
        openai("o3", 2.00, 8.00, 0.50),
        openai("o4-mini", 1.10, 4.40, 0.275),
        openai("o3-mini", 1.10, 4.40, 0.55),
        openai("o1", 15.00, 60.00, 7.50),
        openai("gpt-4o", 2.50, 10.00, 1.25),
        openai("gpt-4o-mini", 0.15, 0.60, 0.075),
        // ── Anthropic ──
        // https://platform.claude.com/docs/en/about-claude/pricing, retrieved 2026-11-17.
        claude("claude-fable-5-2", 8.0, 40.0, 0.20, 10.0, 16.0),
        claude("claude-mythos-5-2", 8.0, 40.0, 0.20, 10.0, 16.0),
        claude("claude-fable-5-1", 10.0, 50.0, 0.25, 12.5, 20.0),
        claude("claude-mythos-5-1", 10.0, 50.0, 0.25, 12.5, 20.0),
        claude("claude-fable-5", 10.0, 50.0, 1.0, 12.5, 20.0),
        claude("claude-mythos-5", 10.0, 50.0, 1.0, 12.5, 20.0),
        claude("claude-opus-5-5", 4.0, 20.0, 0.20, 5.0, 8.0),
        claude("claude-opus-5", 5.0, 25.0, 0.50, 6.25, 10.0),
        claude("claude-sonnet-5-5", 2.0, 10.0, 0.10, 2.5, 4.0),
        claude("claude-sonnet-5", 2.0, 10.0, 0.20, 2.5, 4.0),
        // Haiku 5.5 bills the whole request at the long-prompt rate over 100K tokens.
        claude("claude-haiku-5-5", 0.10, 0.50, 0.01, 0.125, 0.20).with_long_context(
            100_001,
            ModelRates::new(0.50, 2.50).with_cache_read(0.05).with_cache_writes(0.625, 1.0),
        ),
        claude("claude-opus-4-8", 5.0, 25.0, 0.50, 6.25, 10.0),
        claude("claude-opus-4-7", 5.0, 25.0, 0.50, 6.25, 10.0),
        claude("claude-opus-4-6", 5.0, 25.0, 0.50, 6.25, 10.0),
        claude("claude-opus-4-5", 5.0, 25.0, 0.50, 6.25, 10.0),
        claude("claude-opus-4-1", 15.0, 75.0, 1.50, 18.75, 30.0),
        claude("claude-opus-4", 15.0, 75.0, 1.50, 18.75, 30.0),
        claude("claude-sonnet-4-6", 3.0, 15.0, 0.30, 3.75, 6.0),
        claude("claude-sonnet-4-5", 3.0, 15.0, 0.30, 3.75, 6.0),
        claude("claude-sonnet-4", 3.0, 15.0, 0.30, 3.75, 6.0),
        claude("claude-haiku-4-5", 1.0, 5.0, 0.10, 1.25, 2.0),
        claude("claude-haiku-3-5", 0.80, 4.0, 0.08, 1.0, 1.60),
        claude("claude-3-5-haiku", 0.80, 4.0, 0.08, 1.0, 1.60),
        // ── DeepSeek ──
        // Source: https://api-docs.deepseek.com/quick_start/pricing, retrieved 2026-12-18.
        // Peak rates (cache miss, cache hit, output); "Peak hours are 01:00 - 04:00 and
        // 06:00 - 10:00 UTC, Monday through Friday" and "Off-peak rates are half of the
        // peak rates". The legacy `deepseek-v4-flash` and `deepseek-v4-flash-vision-exp`
        // are "billed at the Flash price"; `deepseek-chat` and `deepseek-reasoner` are no
        // longer listed and stay unpriced.
        cached(DeepSeek, "deepseek-flash", 0.30, 1.20, 0.006)
            .with_off_peak(deepseek_off_peak.clone()),
        cached(DeepSeek, "deepseek-v4-flash", 0.30, 1.20, 0.006)
            .with_off_peak(deepseek_off_peak.clone()),
        cached(DeepSeek, "deepseek-v4-flash-vision-exp", 0.30, 1.20, 0.006)
            .with_off_peak(deepseek_off_peak.clone()),
        cached(DeepSeek, "deepseek-v4-pro", 1.32, 3.96, 0.044).with_off_peak(deepseek_off_peak),
        // ── Groq ──
        // Source: https://console.groq.com/docs/models and the per-model pages under
        // https://console.groq.com/docs/model/, retrieved 2026-11-17. Cached-input rates
        // are listed for the GPT-OSS models.
        cached(Groq, "gpt-oss-120b", 0.15, 0.60, 0.075),
        cached(Groq, "gpt-oss-20b", 0.075, 0.30, 0.037),
        cached(Groq, "gpt-oss-safeguard-20b", 0.075, 0.30, 0.037),
        ModelPrice::new(Groq, "qwen3.8-27b", ModelRates::new(0.80, 4.00)),
        // ── Meta Muse ──
        // Source: https://dev.meta.ai/docs/pricing-rate-limits, retrieved 2026-12-19.
        // Standard rates cover muse-spark-1.3/1.2/1.1. The Contributor checkpoints Meta removed
        // on 2026-12-16 stay unpriced, as retired models do.
        cached(Meta, "muse-spark-1.3", 1.25, 4.25, 0.15),
        cached(Meta, "muse-spark-1.2", 1.25, 4.25, 0.15),
        cached(Meta, "muse-spark-1.1", 1.25, 4.25, 0.15),
        cached(Meta, "muse-wonder-1.0", 4.00, 20.00, 0.20),
        // Muse Ember 1.1 has no long-context rate (https://dev.meta.ai/docs/muse-ember).
        cached(Meta, "muse-ember-1.1", 0.07, 0.35, 0.002),
        // Muse Ember bills the whole request at its long-context rate once the input,
        // cached tokens included, exceeds 200K tokens.
        cached(Meta, "muse-ember-1.0", 0.10, 0.50, 0.004)
            .with_long_context(200_001, ModelRates::new(0.30, 1.50).with_cache_read(0.012)),
        // The image, video, transcription and segmentation models bill per unit, not per
        // token; their rates are in `standard_unit_prices`. muse-realtime-voice-1.0 bills
        // session time on its rate card.
        // ── xAI ──
        // Source: https://docs.x.ai/docs/models, retrieved 2026-11-17. Aliases are the ones
        // the page lists for each model; `-latest` and dated suffixes resolve automatically.
        grok("grok-4.7", grok_47.0, grok_47.1),
        grok("grok-4.6", grok_47.0, grok_47.1),
        grok("grok-4.5", grok_45.0, grok_45.1),
        grok("grok-build-latest", grok_45.0, grok_45.1),
        grok("grok-4.3", grok_420.0, grok_420.1),
        grok("grok-4.20", grok_420.0, grok_420.1),
        grok("grok-4.20-0309-reasoning", grok_420.0, grok_420.1),
        grok("grok-4.20-reasoning", grok_420.0, grok_420.1),
        grok("grok-4.20-0309-non-reasoning", grok_420.0, grok_420.1),
        grok("grok-4.20-non-reasoning", grok_420.0, grok_420.1),
        grok("grok-4.20-multi-agent-0309", grok_420.0, grok_420.1),
        grok("grok-4.20-multi-agent", grok_420.0, grok_420.1),
        grok("grok-build-0.1", grok_build.0, grok_build.1),
        grok("grok-code-fast-1", grok_build.0, grok_build.1),
        grok("grok-code-fast", grok_build.0, grok_build.1),
        // ── Mistral ──
        // Source: https://docs.mistral.ai/inference/pricing, with API ids and aliases from the
        // model pages under https://docs.mistral.ai/models/, retrieved 2026-12-19. Only the
        // aliases the pages list are priced, so a retired dated id never resolves to a current
        // model's rate. `mistral-large-latest` and `mistral-large` name Mistral Large 4;
        // Medium 3.5 and Large 3 are deprecated and keep the rates they were listed at.
        cached(Mistral, "mistral-large-4", 0.7, 2.1, 0.07),
        cached(Mistral, "mistral-large-4-0", 0.7, 2.1, 0.07),
        cached(Mistral, "mistral-large-latest", 0.7, 2.1, 0.07),
        cached(Mistral, "mistral-large", 0.7, 2.1, 0.07),
        cached(Mistral, "mistral-5-flash", 0.21, 0.60, 0.025),
        cached(Mistral, "mistral-5-0-flash", 0.21, 0.60, 0.025),
        cached(Mistral, "mistral-5-nano", 0.105, 0.30, 0.0125),
        cached(Mistral, "mistral-5-0-nano", 0.105, 0.30, 0.0125),
        cached(Mistral, "mistral-medium-3-5", 1.5, 7.5, 0.15),
        cached(Mistral, "mistral-medium-3", 1.5, 7.5, 0.15),
        cached(Mistral, "mistral-medium-latest", 1.5, 7.5, 0.15),
        cached(Mistral, "mistral-large-2512", 0.5, 1.5, 0.05),
        cached(Mistral, "mistral-small-2603", 0.15, 0.6, 0.015),
        cached(Mistral, "mistral-small-latest", 0.15, 0.6, 0.015),
        cached(Mistral, "ministral-14b-2512", 0.2, 0.2, 0.02),
        cached(Mistral, "ministral-14b-latest", 0.2, 0.2, 0.02),
        cached(Mistral, "ministral-8b-2512", 0.15, 0.15, 0.015),
        cached(Mistral, "ministral-8b-latest", 0.15, 0.15, 0.015),
        cached(Mistral, "ministral-3b-2512", 0.1, 0.1, 0.01),
        cached(Mistral, "ministral-3b-latest", 0.1, 0.1, 0.01),
        // Codestral 25.08 retires on 2026-12-31; its rows go when it does.
        cached(Mistral, "codestral-2508", 0.3, 0.9, 0.03),
        cached(Mistral, "codestral-latest", 0.3, 0.9, 0.03),
        // Third-party models Mistral hosts (https://docs.mistral.ai/models/zai-glm-5-4,
        // /zai-glm-5-3, /zai-glm-5-3-flash and /deepseek-v4-flash-1017), priced so a cost cap
        // admits them; no role constant recommends them. `zai-glm-5` and `zai-glm-latest` are
        // GLM 5.3's aliases. The DeepSeek id is the one its model card lists, and the pricing
        // page's spelling `deepseek-v4-flash-1017` is priced too.
        cached(Mistral, "zai-glm-5-4", 1.40, 4.40, 0.18),
        cached(Mistral, "zai-glm-5-3", 1.40, 4.40, 0.14),
        cached(Mistral, "zai-glm-5", 1.40, 4.40, 0.14),
        cached(Mistral, "zai-glm-latest", 1.40, 4.40, 0.14),
        cached(Mistral, "zai-glm-5-3-flash", 0.15, 0.50, 0.03),
        cached(Mistral, "deepseek-v4-1-flash-1017", 0.30, 1.20, 0.007),
        cached(Mistral, "deepseek-v4-flash-1017", 0.30, 1.20, 0.007),
    ];

    // Maximum output tokens per request, reasoning included, used to bound requests that
    // set no output cap. Sources, retrieved 2026-11-17:
    // - Anthropic: https://platform.claude.com/docs/en/about-claude/models/overview
    //   ("Max output", synchronous Messages API).
    // - Gemini: https://aistudio.google.com/docs/models/<id> ("Output token limit");
    //   https://aistudio.google.com/docs/thinking counts thought tokens in the limit.
    // - OpenAI: https://developers.openai.com/api/docs/models/<id> ("max output tokens");
    //   https://developers.openai.com/api/docs/guides/reasoning counts reasoning tokens.
    // - DeepSeek: https://api-docs.deepseek.com/quick_start/pricing ("MAXIMUM: 384K").
    // - Groq: https://console.groq.com/docs/models ("Max Completion Tokens").
    // - Mistral: https://docs.mistral.ai/models/<slug> states only a context window, which
    //   Mistral defines as input plus output tokens, so the window bounds the output.
    // - Meta: https://dev.meta.ai/docs/muse-ember ("Max output").
    // xAI publishes no output limit, so Grok requests bound only with an explicit cap.
    const GEMINI_MAX_OUTPUT: u64 = 65_536;
    const CLAUDE_MAX_OUTPUT: u64 = 128_000;
    let max_output: &[(&str, u64)] = &[
        ("claude-fable-5-2", CLAUDE_MAX_OUTPUT),
        ("claude-mythos-5-2", CLAUDE_MAX_OUTPUT),
        ("claude-fable-5-1", CLAUDE_MAX_OUTPUT),
        ("claude-mythos-5-1", CLAUDE_MAX_OUTPUT),
        ("claude-fable-5", CLAUDE_MAX_OUTPUT),
        ("claude-mythos-5", CLAUDE_MAX_OUTPUT),
        ("claude-opus-5-5", CLAUDE_MAX_OUTPUT),
        ("claude-opus-5", CLAUDE_MAX_OUTPUT),
        ("claude-sonnet-5-5", CLAUDE_MAX_OUTPUT),
        ("claude-sonnet-5", CLAUDE_MAX_OUTPUT),
        ("claude-haiku-5-5", CLAUDE_MAX_OUTPUT),
        ("claude-opus-4-8", CLAUDE_MAX_OUTPUT),
        ("claude-opus-4-7", CLAUDE_MAX_OUTPUT),
        ("claude-opus-4-6", CLAUDE_MAX_OUTPUT),
        ("claude-opus-4-5", 64_000),
        ("claude-opus-4-1", 32_000),
        ("claude-opus-4", 32_000),
        ("claude-sonnet-4-6", CLAUDE_MAX_OUTPUT),
        ("claude-sonnet-4-5", 64_000),
        ("claude-sonnet-4", 64_000),
        ("claude-haiku-4-5", 64_000),
        ("gemini-helium", GEMINI_MAX_OUTPUT),
        ("gemini-4-hydrogen", GEMINI_MAX_OUTPUT),
        ("gemini-4-neon", GEMINI_MAX_OUTPUT),
        ("gemini-4-carbon", GEMINI_MAX_OUTPUT),
        ("gemini-4-argon", GEMINI_MAX_OUTPUT),
        ("gemini-3.8-flash", GEMINI_MAX_OUTPUT),
        ("gemini-3.7-flash", GEMINI_MAX_OUTPUT),
        ("gemini-3.6-flash", GEMINI_MAX_OUTPUT),
        ("gemini-3.5-flash", GEMINI_MAX_OUTPUT),
        ("gemini-3.5-flash-lite", GEMINI_MAX_OUTPUT),
        ("gemini-3.1-pro-preview", GEMINI_MAX_OUTPUT),
        ("gemini-3.1-flash-lite", GEMINI_MAX_OUTPUT),
        ("gemini-3-flash-preview", GEMINI_MAX_OUTPUT),
        ("gemini-2.5-pro", GEMINI_MAX_OUTPUT),
        ("gemini-2.5-flash", GEMINI_MAX_OUTPUT),
        ("gemini-2.5-flash-lite", GEMINI_MAX_OUTPUT),
        ("gpt-6.3-astra", 128_000),
        ("gpt-6.2-astra", 128_000),
        ("gpt-6-astra", 128_000),
        ("gpt-6.2-sol", 128_000),
        ("gpt-6.1-sol", 128_000),
        ("gpt-6.1-terra", 128_000),
        ("gpt-6-sol", 128_000),
        ("gpt-6-luna", 128_000),
        ("gpt-6-cyber", 128_000),
        ("gpt-5.6", 128_000),
        ("gpt-5.6-sol", 128_000),
        ("gpt-5.6-terra", 128_000),
        ("gpt-5.6-luna", 128_000),
        ("gpt-5.6-cyber", 128_000),
        ("gpt-5.5", 128_000),
        ("gpt-5.5-pro", 128_000),
        ("gpt-5.4", 128_000),
        ("gpt-5.4-pro", 128_000),
        ("gpt-5.4-mini", 128_000),
        ("gpt-5.4-nano", 128_000),
        ("gpt-5.3-codex", 128_000),
        ("gpt-5.2", 128_000),
        ("gpt-5.2-pro", 128_000),
        ("gpt-5.1", 128_000),
        ("gpt-5", 128_000),
        ("gpt-5-mini", 128_000),
        ("gpt-5-nano", 128_000),
        ("gpt-5-pro", 272_000),
        ("gpt-4.1", 32_768),
        ("gpt-4.1-mini", 32_768),
        ("gpt-4.1-nano", 32_768),
        ("o3", 100_000),
        ("o4-mini", 100_000),
        ("o3-mini", 100_000),
        ("o1", 100_000),
        ("gpt-4o", 16_384),
        ("gpt-4o-mini", 16_384),
        ("deepseek-flash", 393_216),
        ("deepseek-v4-flash", 393_216),
        ("deepseek-v4-flash-vision-exp", 393_216),
        ("deepseek-v4-pro", 393_216),
        ("gpt-oss-120b", 65_536),
        ("gpt-oss-20b", 65_536),
        ("gpt-oss-safeguard-20b", 65_536),
        ("qwen3.8-27b", 16_384),
        ("chat-latest", 128_000),
        ("muse-ember-1.1", 524_288),
        ("muse-ember-1.0", 524_288),
        ("mistral-large-4", 1_000_000),
        ("mistral-large-4-0", 1_000_000),
        ("mistral-medium-3-5", 262_144),
        ("mistral-medium-3", 262_144),
        ("mistral-medium-latest", 262_144),
        ("mistral-large-2512", 262_144),
        ("mistral-large-latest", 1_000_000),
        ("mistral-large", 1_000_000),
        ("mistral-5-flash", 262_144),
        ("mistral-5-0-flash", 262_144),
        ("mistral-5-nano", 262_144),
        ("mistral-5-0-nano", 262_144),
        ("zai-glm-5-4", 131_072),
        ("zai-glm-5-3", 131_072),
        ("zai-glm-5", 131_072),
        ("zai-glm-latest", 131_072),
        ("zai-glm-5-3-flash", 131_072),
        ("deepseek-v4-1-flash-1017", 131_072),
        ("deepseek-v4-flash-1017", 131_072),
        ("mistral-small-2603", 262_144),
        ("mistral-small-latest", 262_144),
        ("ministral-14b-2512", 262_144),
        ("ministral-14b-latest", 262_144),
        ("ministral-8b-2512", 262_144),
        ("ministral-8b-latest", 262_144),
        ("ministral-3b-2512", 262_144),
        ("ministral-3b-latest", 262_144),
        ("codestral-2508", 131_072),
        ("codestral-latest", 131_072),
    ];
    // The most tokens a request may carry: the page's stated maximum input where it gives
    // one, else its context window. Sources, retrieved 2026-11-17:
    // - Anthropic: https://platform.claude.com/docs/en/about-claude/models/overview
    //   ("Context").
    // - Gemini: https://aistudio.google.com/docs/models/<id> ("Input token limit", separate
    //   from the 65,536-token output limit; Gemini 4 shares one 1,048,576-token window).
    // - OpenAI: https://developers.openai.com/api/docs/models/<id> ("Maximum input tokens"
    //   where listed, else "context window").
    // - DeepSeek: https://api-docs.deepseek.com/quick_start/pricing ("CONTEXT LENGTH 1M");
    //   the page states `deepseek-v4-flash` is served by deepseek-flash.
    // - Groq: https://console.groq.com/docs/models ("CONTEXT WINDOW (TOKENS)").
    // - xAI: https://docs.x.ai/docs/models ("Context").
    // - Mistral: https://docs.mistral.ai/models/<slug> ("Context").
    // - Meta: https://dev.meta.ai/docs/muse-spark, /muse-wonder and /muse-ember ("Context").
    const CLAUDE_WINDOW: u64 = 1_000_000;
    const GEMINI_INPUT: u64 = 1_048_576;
    let context_window: &[(&str, u64)] = &[
        ("claude-fable-5-2", CLAUDE_WINDOW),
        ("claude-mythos-5-2", CLAUDE_WINDOW),
        ("claude-fable-5-1", CLAUDE_WINDOW),
        ("claude-mythos-5-1", CLAUDE_WINDOW),
        ("claude-fable-5", CLAUDE_WINDOW),
        ("claude-mythos-5", CLAUDE_WINDOW),
        ("claude-opus-5-5", CLAUDE_WINDOW),
        ("claude-opus-5", CLAUDE_WINDOW),
        ("claude-sonnet-5-5", CLAUDE_WINDOW),
        ("claude-sonnet-5", CLAUDE_WINDOW),
        ("claude-haiku-5-5", CLAUDE_WINDOW),
        ("claude-opus-4-8", CLAUDE_WINDOW),
        ("claude-opus-4-7", CLAUDE_WINDOW),
        ("claude-opus-4-6", CLAUDE_WINDOW),
        ("claude-sonnet-4-6", CLAUDE_WINDOW),
        ("claude-opus-4-5", 200_000),
        ("claude-opus-4-1", 200_000),
        ("claude-opus-4", 200_000),
        ("claude-sonnet-4-5", 200_000),
        ("claude-sonnet-4", 200_000),
        ("claude-haiku-4-5", 200_000),
        ("gemini-helium", GEMINI_INPUT),
        ("gemini-4-hydrogen", GEMINI_INPUT),
        ("gemini-4-neon", GEMINI_INPUT),
        ("gemini-4-carbon", GEMINI_INPUT),
        ("gemini-4-argon", GEMINI_INPUT),
        ("gemini-3.8-flash", GEMINI_INPUT),
        ("gemini-3.7-flash", GEMINI_INPUT),
        ("gemini-3.6-flash", GEMINI_INPUT),
        ("gemini-3.5-flash", GEMINI_INPUT),
        ("gemini-3.5-flash-lite", GEMINI_INPUT),
        ("gemini-3.1-pro-preview", GEMINI_INPUT),
        ("gemini-3.1-flash-lite", GEMINI_INPUT),
        ("gemini-3-flash-preview", GEMINI_INPUT),
        ("gemini-2.5-pro", GEMINI_INPUT),
        ("gemini-2.5-flash", GEMINI_INPUT),
        ("gemini-2.5-flash-lite", GEMINI_INPUT),
        ("gpt-6.3-astra", 922_000),
        ("gpt-6.2-astra", 922_000),
        ("gpt-6-astra", 922_000),
        ("gpt-6.2-sol", 922_000),
        ("gpt-6.1-sol", 922_000),
        ("gpt-6.1-terra", 922_000),
        ("gpt-6-sol", 922_000),
        ("gpt-6-luna", 922_000),
        ("gpt-6-cyber", 922_000),
        ("gpt-5.6", 922_000),
        ("gpt-5.6-sol", 922_000),
        ("gpt-5.6-terra", 922_000),
        ("gpt-5.6-luna", 922_000),
        ("gpt-5.6-cyber", 272_000),
        ("gpt-5.5", 1_050_000),
        ("gpt-5.5-pro", 1_050_000),
        ("gpt-5.4", 1_050_000),
        ("gpt-5.4-pro", 1_050_000),
        ("gpt-5.3-codex", 272_000),
        ("gpt-5.2-pro", 400_000),
        ("gpt-5-pro", 400_000),
        ("chat-latest", 272_000),
        ("gpt-5.4-mini", 272_000),
        ("gpt-5.4-nano", 272_000),
        ("gpt-5.2", 400_000),
        ("gpt-5.1", 400_000),
        ("gpt-5", 272_000),
        ("gpt-5-mini", 272_000),
        ("gpt-5-nano", 272_000),
        ("gpt-4.1", 1_047_576),
        ("gpt-4.1-mini", 1_047_576),
        ("gpt-4o", 128_000),
        ("gpt-4o-mini", 128_000),
        ("o3", 200_000),
        ("o4-mini", 200_000),
        // As `GET /models` reports them; the pricing page rounds to 1M.
        ("deepseek-flash", 1_048_576),
        ("deepseek-v4-flash", 1_000_000),
        ("deepseek-v4-flash-vision-exp", 1_000_000),
        ("deepseek-v4-pro", 1_048_576),
        ("gpt-oss-120b", 131_072),
        ("gpt-oss-20b", 131_072),
        ("gpt-oss-safeguard-20b", 131_072),
        ("qwen3.8-27b", 131_072),
        ("grok-4.7", 500_000),
        ("grok-4.6", 500_000),
        ("grok-4.5", 500_000),
        ("grok-build-latest", 500_000),
        ("grok-build-0.1", 256_000),
        ("grok-code-fast-1", 256_000),
        ("grok-code-fast", 256_000),
        ("grok-4.3", 1_000_000),
        ("grok-4.20", 1_000_000),
        ("grok-4.20-0309-reasoning", 1_000_000),
        ("grok-4.20-reasoning", 1_000_000),
        ("grok-4.20-0309-non-reasoning", 1_000_000),
        ("grok-4.20-non-reasoning", 1_000_000),
        ("grok-4.20-multi-agent-0309", 1_000_000),
        ("grok-4.20-multi-agent", 1_000_000),
        ("mistral-large-4", 1_000_000),
        ("mistral-large-4-0", 1_000_000),
        ("mistral-large-latest", 1_000_000),
        ("mistral-large", 1_000_000),
        ("mistral-5-flash", 1_000_000),
        ("mistral-5-0-flash", 1_000_000),
        ("mistral-5-nano", 1_000_000),
        ("mistral-5-0-nano", 1_000_000),
        ("zai-glm-5-4", 1_000_000),
        ("zai-glm-5-3", 1_000_000),
        ("zai-glm-5", 1_000_000),
        ("zai-glm-latest", 1_000_000),
        ("zai-glm-5-3-flash", 1_000_000),
        ("deepseek-v4-1-flash-1017", 1_000_000),
        ("deepseek-v4-flash-1017", 1_000_000),
        ("mistral-medium-3-5", 256_000),
        ("mistral-medium-latest", 256_000),
        ("mistral-large-2512", 256_000),
        ("mistral-small-2603", 256_000),
        ("ministral-14b-2512", 256_000),
        ("codestral-2508", 128_000),
        ("muse-spark-1.3", 1_048_576),
        ("muse-spark-1.2", 1_048_576),
        ("muse-spark-1.1", 1_048_576),
        ("muse-wonder-1.0", 1_048_576),
        ("muse-ember-1.1", 1_048_576),
        ("muse-ember-1.0", 1_048_576),
    ];
    let prices = prices
        .into_iter()
        .map(|price| match max_output.iter().find(|(model, _)| *model == price.model) {
            Some((_, tokens)) => price.with_max_output_tokens(*tokens),
            None => price,
        })
        .map(|price| match context_window.iter().find(|(model, _)| *model == price.model) {
            Some((_, tokens)) => price.with_context_window(*tokens),
            None => price,
        })
        .collect::<Vec<_>>();
    let catalog = PricingCatalog {
        version: PRICING_EFFECTIVE_DATE.to_string(),
        cards: standard_rate_cards(&prices),
        prices,
        fees: standard_fees(),
        fee_ends: Vec::new(),
        units: standard_unit_prices(),
    };
    // https://dev.meta.ai/docs/pricing-rate-limits (fetched 2026-12-19): `code_interpreter` is
    // "free until 23:59 UTC on 2027-01-15" during a pilot; its price after the pilot is
    // unpublished, so the kind is unpriced from then on.
    let pilot_ends = NaiveDate::from_ymd_opt(2027, 1, 15)
        .and_then(|date| date.and_hms_opt(23, 59, 0))
        .map_or(DateTime::<Utc>::MIN_UTC, |end| end.and_utc());
    catalog.with_builtin_tool_fee_until(
        BuiltinToolFee::per_use(PriceVendor::Meta, "code_execution", 0.0),
        pilot_ends,
    )
}

/// Published tier, background, regional and per-minute prices, verified on 2026-12-18.
fn standard_rate_cards(prices: &[ModelPrice]) -> Vec<RateCard> {
    use PriceTier::{Batch, Flex, Priority, Ultrafast};
    use PriceVendor::{Google, OpenAI};

    // A card's standard tier is the model's standard price, so the two never disagree.
    let card = |model: &str, configure: &dyn Fn(RateCard) -> RateCard| {
        prices
            .iter()
            .find(|price| price.model == model)
            .cloned()
            .map(|price| configure(RateCard::new(price)))
    };
    const OPENAI_LONG: u64 = 272_001;

    // https://developers.openai.com/api/docs/pricing, retrieved 2026-12-18. Fast is the
    // `priority` service tier. Background windows apply to Standard processing on 6.3 Astra,
    // 6.2 Astra, 6.2 Sol, 6.1 Terra and 6 Luna. Regional processing and data residency add
    // 10% on models released on or after 2026-03-05. Ultrafast is 3× Standard on 6.2 Astra
    // and Sol through 2027-02-28 and 6× from 2027-03-01; 6× on 6 Astra and 6.1 Sol. Flex
    // is not offered on 6.2 or 6.3.
    let ultrafast_change = NaiveDate::from_ymd_opt(2027, 3, 1).unwrap_or(NaiveDate::MAX);
    let openai = |card: RateCard| card.with_tier(Priority, 2.0).with_regional_uplift(1.1);
    let background = |card: RateCard| {
        card.with_background_discount(BackgroundWindow::TwoHours, 0.7)
            .with_background_discount(BackgroundWindow::EightHours, 0.6)
    };
    let promoted_ultrafast = |card: RateCard| {
        card.with_tier(Ultrafast, 3.0).with_tier_from(Ultrafast, ultrafast_change, 6.0)
    };
    let mut cards: Vec<RateCard> = [
        card("gpt-6.3-astra", &|card: RateCard| {
            background(openai(card).with_tier(Batch, 0.5)).with_audio_input_tokens_per_minute(1_200)
        }),
        card("gpt-6.2-astra", &|card: RateCard| {
            background(promoted_ultrafast(openai(card)).with_tier(Batch, 0.5))
        }),
        card("gpt-6.2-sol", &|card: RateCard| {
            background(promoted_ultrafast(openai(card)).with_tier(Batch, 0.5))
        }),
        card("gpt-6-astra", &|card: RateCard| {
            openai(card).with_tier(Ultrafast, 6.0).with_tier(Batch, 0.5).with_tier(Flex, 0.5)
        }),
        card("gpt-6.1-sol", &|card: RateCard| {
            openai(card).with_tier(Ultrafast, 6.0).with_tier(Batch, 0.5).with_tier(Flex, 0.5)
        }),
        card("gpt-6-sol", &|card: RateCard| {
            openai(card).with_tier(Batch, 0.5).with_tier(Flex, 0.5)
        }),
        card("gpt-6.1-terra", &|card: RateCard| {
            background(openai(card).with_tier(Batch, 0.5).with_tier(Flex, 0.5))
        }),
        card("gpt-6-luna", &|card: RateCard| {
            background(openai(card).with_tier(Batch, 0.5).with_tier(Flex, 0.5))
        }),
        // https://aistudio.google.com/docs/pricing, retrieved 2026-12-18: priority 1.8×, batch
        // and flex 0.5× on Gemini 4.
        card("gemini-4-hydrogen", &gemini_4),
        card("gemini-4-neon", &gemini_4),
        card("gemini-4-carbon", &gemini_4),
        card("gemini-4-argon", &gemini_4),
        // Gemini Helium (same page, retrieved 2026-12-19): priority $2.70 / $13.50 / $0.135,
        // batch and flex $0.75 / $3.75 / $0.0375. The 2027-01-12 cache-write charge is stated
        // for Gemini 4 without naming Helium, so its card carries none.
        card("gemini-helium", &|card: RateCard| {
            card.with_tier(Priority, 1.8).with_tier(Flex, 0.5).with_tier(Batch, 0.5)
        }),
        // Flex is 50% off on 3.8 Flash, 3.6 Flash and 3.5 Flash-Lite (/docs/flex-inference).
        // Priority is "+75–100%" with no per-model figure, and batch is published for Gemini 4
        // only, so both stay unpriced on these cards.
        card("gemini-3.8-flash", &|card: RateCard| card.with_tier(Flex, 0.5)),
        card("gemini-3.6-flash", &|card: RateCard| card.with_tier(Flex, 0.5)),
        card("gemini-3.5-flash-lite", &|card: RateCard| card.with_tier(Flex, 0.5)),
        // https://platform.claude.com/docs/en/about-claude/pricing, retrieved 2026-12-18:
        // `speed: "fast"` bills Opus 5.5 at $8/$40 and Fable 5.2 at $16/$80, twice the
        // standard rates; Message Batches bill 50%; `inference_geo: "us"` bills 1.1× on Claude
        // 4.6 and later. Fast-mode cache rates are not published; the card scales them with the
        // base rates.
        card("claude-opus-5-5", &|card: RateCard| {
            card.with_tier(Priority, 2.0).with_tier(Batch, 0.5).with_regional_uplift(1.1)
        }),
        card("claude-fable-5-2", &|card: RateCard| {
            card.with_tier(Priority, 2.0).with_tier(Batch, 0.5).with_regional_uplift(1.1)
        }),
        card("claude-sonnet-5-5", &|card: RateCard| {
            card.with_tier(Batch, 0.5).with_regional_uplift(1.1)
        }),
        card("claude-haiku-5-5", &|card: RateCard| {
            card.with_tier(Batch, 0.5).with_regional_uplift(1.1)
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    // https://docs.mistral.ai/inference/priority-tier, /inference/batch-processing and
    // /inference/pricing, retrieved 2026-12-19: Priority Tier bills 1.75x on input, output and
    // cached tokens, after the cache discount; batch bills 50%; regional inference adds 10%.
    let mistral = |card: RateCard| {
        card.with_tier(Priority, 1.75).with_tier(Batch, 0.5).with_regional_uplift(1.1)
    };
    cards.extend(
        [
            "mistral-large-4",
            "mistral-large-4-0",
            "mistral-large-latest",
            "mistral-large",
            "mistral-small-2603",
            "mistral-small-latest",
            "mistral-medium-3-5",
            "mistral-medium-latest",
            "mistral-5-flash",
            "mistral-5-0-flash",
            "mistral-5-nano",
            "mistral-5-0-nano",
        ]
        .into_iter()
        .filter_map(|model| card(model, &mistral)),
    );
    cards.extend([
        // OpenAI Decisions (OpenAI blog, 2026-10-22): input $0.10, cached $0.01, cache writes
        // charged, no output charge; the regional premium and long-context multipliers apply.
        RateCard::new(
            ModelPrice::new(
                OpenAI,
                "gpt-6-luna",
                ModelRates::new(0.10, 0.0).with_cache_read(0.01).with_cache_writes(0.125, 0.25),
            )
            .with_long_context(
                OPENAI_LONG,
                ModelRates::new(0.20, 0.0).with_cache_read(0.02).with_cache_writes(0.25, 0.50),
            ),
        )
        .for_provider("openai-decisions")
        .with_regional_uplift(1.1),
        // GPT-Live sessions (https://developers.openai.com/api/docs/guides/live): $0.05 per
        // active minute and $0.02 per standby minute, billed per second; the Responses calls a
        // session makes are billed separately. gpt-live-1.2 adds $0.02 per minute while video
        // is shared (https://developers.openai.com/api/docs/pricing#live-session-duration).
        RateCard::session(
            OpenAI,
            "gpt-live-1.2",
            DurationRates::per_minute(0.05, 0.02).with_video_per_minute(0.02),
        ),
        RateCard::session(OpenAI, "gpt-live-1.1", DurationRates::per_minute(0.05, 0.02)),
        RateCard::session(OpenAI, "gpt-live-1", DurationRates::per_minute(0.05, 0.02)),
        // Gemini Decisions (https://aistudio.google.com/docs/pricing and
        // https://cloud.google.com/model-garden/pricing): $0.10 per million input tokens,
        // output not billed, no caching discount. Decision 2 on Google Cloud: $0.11 on `us` and
        // `eu`, Priority PayGo $0.18 global and $0.198 on `us` and `eu`.
        RateCard::new(ModelPrice::new(Google, "gemini-decision-2", ModelRates::new(0.10, 0.0)))
            .with_tier(Priority, 1.8)
            .with_regional_uplift(1.1),
        RateCard::new(ModelPrice::new(Google, "gemini-decision-1", ModelRates::new(0.10, 0.0))),
        // Muse Realtime Voice (https://dev.meta.ai/docs/pricing-rate-limits, retrieved
        // 2026-12-19): $0.02 per minute of session time, metered per second, silence included;
        // the delegated model bills its own tokens.
        RateCard::session(
            PriceVendor::Meta,
            "muse-realtime-voice-1.0",
            DurationRates::per_minute(0.02, 0.02),
        ),
    ]);
    cards
}

/// Gemini 4 tiers, and the cache writes Google bills from 2027-01-12 (1.25× input, with a
/// five-minute TTL; reads stay at 0.05× input).
fn gemini_4(card: RateCard) -> RateCard {
    let effective = NaiveDate::from_ymd_opt(2027, 1, 12).unwrap_or(NaiveDate::MAX);
    let rates = card.standard.rates_for(0, effective);
    let writes = rates.input * 1.25;
    card.with_tier(PriceTier::Priority, 1.8)
        .with_tier(PriceTier::Flex, 0.5)
        .with_tier(PriceTier::Batch, 0.5)
        .with_rates_from(effective, rates.with_cache_writes(writes, writes))
}

/// Published per-unit prices, verified on 2026-10-31.
fn standard_unit_prices() -> Vec<UnitPrice> {
    use PriceVendor::Meta;
    vec![
        // https://dev.meta.ai/docs/pricing-rate-limits (fetched 2026-10-31): muse-image-1.0
        // "$0.01 per image", billed only for images generated and returned.
        UnitPrice::new(Meta, "muse-image-1.0", UnitRate::new(UsageUnit::Images, 10_000, 1)),
        // Retrieved 2026-12-19: muse-image-2.0 "$0.01 per image" returned; muse-video-2.0
        // "$0.08 per second" of video generated and of input video, billed on the requested
        // duration.
        UnitPrice::new(Meta, "muse-image-2.0", UnitRate::new(UsageUnit::Images, 10_000, 1)),
        UnitPrice::new(
            Meta,
            "muse-video-2.0",
            UnitRate::new(UsageUnit::VideoMillis, 80_000, 1_000),
        ),
        // muse-voice-transcribe-1.0 "$0.18 per hour of audio processed", "metered in whole
        // seconds, rounded down"; streaming and file transcription are priced the same.
        UnitPrice::new(
            Meta,
            "muse-voice-transcribe-1.0",
            UnitRate::new(UsageUnit::AudioMillis, 180_000, 3_600_000).rounded_down_to(1_000),
        ),
        // sam-3.1 image segmentation "$2.50 per 1,000 images".
        UnitPrice::new(Meta, "sam-3.1", UnitRate::new(UsageUnit::Images, 2_500_000, 1_000)),
        // sam-3.1 video segmentation "$0.20 per 1,000 frames", "a minimum of 50 frames per
        // request" (https://dev.meta.ai/docs/sam/segmenting, fetched 2026-11-21).
        UnitPrice::new(
            Meta,
            "sam-3.1",
            UnitRate::new(UsageUnit::Frames, 200_000, 1_000).with_minimum_per_request(50),
        ),
    ]
}

/// Published built-in tool fees, verified on 2026-10-11; Meta's on 2026-12-19.
///
/// Free monthly or daily allowances are not tracked, so a run inside an allowance
/// is over-estimated. Kinds without an entry here add no fee to a cost and leave a request
/// that declares them unbounded: Anthropic and OpenAI code execution and OpenAI's hosted
/// shell, billed per container; OpenAI image generation and MCP. Gemini 3+ Maps grounding is
/// billed per Maps query, which responses do not report, so each grounded response counts as
/// one use and its cost is a lower bound. Meta's `code_interpreter` pilot is added in
/// `standard_catalog`, with its end.
fn standard_fees() -> Vec<BuiltinToolFee> {
    use PriceVendor::{Anthropic, DeepSeek, Google, Meta, OpenAI};
    // OpenAI containers (`code_interpreter`, hosted shell) cost $0.03 (1 GB), $0.12 (4 GB),
    // $0.48 (16 GB) or $1.92 (64 GB) per 20 minutes, billed per minute with a 5-minute minimum
    // (https://developers.openai.com/api/docs/pricing, 2026-12-19). Neither the request nor the
    // usage reports a container's memory and minutes, so that price is no per-use fee.
    vec![
        // https://dev.meta.ai/docs/pricing-rate-limits (fetched 2026-12-19): `web_search`
        // "$2.50 per 1,000 queries, plus token costs"; one query per `web_search_call` item.
        BuiltinToolFee::per_use(Meta, "web_search", 0.0025),
        // https://platform.claude.com/docs/en/about-claude/pricing (fetched 2026-10-11):
        // web search "$10 per 1,000 searches"; web fetch "no additional cost".
        BuiltinToolFee::per_use(Anthropic, "web_search", 0.010),
        BuiltinToolFee::per_use(Anthropic, "web_fetch", 0.0),
        // https://developers.openai.com/api/docs/pricing (fetched 2026-10-11, 2026-12-19):
        // web search "$10.00 / 1k calls", `web_search_preview` $25.00 / 1k calls; file search
        // tool call "$2.50 / 1k calls". A request declaring `web_search_preview` is bounded at
        // its own price; its uses are reported as `web_search` calls, so the cost after the
        // call is under-estimated.
        BuiltinToolFee::per_use(OpenAI, "web_search", 0.010),
        BuiltinToolFee::per_use(OpenAI, "web_search_preview", 0.025),
        BuiltinToolFee::per_use(OpenAI, "file_search", 0.0025),
        // https://aistudio.google.com/docs/pricing (fetched 2026-11-17, 2026-12-19): Gemini 3
        // and newer, Gemini Helium included (/docs/models/gemini-helium lists Search and Maps
        // grounding), Google Search "$14 per 1,000 requests" (search queries) and Maps grounding
        // $14 per 1,000 after 5,000 free a month. Free allowances are not modelled.
        BuiltinToolFee::per_use(Google, "google_search", 0.014).for_models([
            "gemini-3*",
            "gemini-4*",
            "gemini-helium*",
        ]),
        BuiltinToolFee::per_use(Google, "google_maps", 0.014).for_models([
            "gemini-3*",
            "gemini-4*",
            "gemini-helium*",
        ]),
        // Gemini 2.5 Pro and Flash, Google Search "$35 / 1,000 grounded prompts" and
        // Google Maps "$25 / 1,000 grounded prompts".
        BuiltinToolFee::per_response(Google, "google_search", 0.035)
            .for_models(["gemini-2.5-pro", "gemini-2.5-flash"]),
        BuiltinToolFee::per_response(Google, "google_maps", 0.025)
            .for_models(["gemini-2.5-pro", "gemini-2.5-flash"]),
        // "Code execution is billed at the standard token rates for the selected model."
        BuiltinToolFee::per_use(Google, "code_execution", 0.0),
        // https://api-docs.deepseek.com/quick_start/pricing (2026-11-18 onward): server-side
        // search and fetch "no longer billed per call; results billed as tokens".
        BuiltinToolFee::per_use(DeepSeek, "web_search", 0.0),
        BuiltinToolFee::per_use(DeepSeek, "web_fetch", 0.0),
        BuiltinToolFee::per_use(DeepSeek, "image_search", 0.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_media_is_priced_per_unit() {
        let catalog = PricingCatalog::standard();
        let images = |count| UsageVector::new().with(UsageUnit::Images, count);
        assert_eq!(
            catalog.unit_cost_micro_usd(Some("muse"), "muse-image-1.0", &images(1)),
            Some(10_000)
        );
        assert_eq!(
            catalog.unit_cost_micro_usd(Some("muse"), "sam-3.1", &images(1_000)),
            Some(2_500_000)
        );
        assert_eq!(catalog.unit_cost_micro_usd(Some("muse"), "sam-3.1", &images(1)), Some(2_500));
        let frames = |count| UsageVector::new().with(UsageUnit::Frames, count);
        let video = |count| catalog.unit_cost_micro_usd(Some("muse"), "sam-3.1", &frames(count));
        // Thirty seconds at 30 fps; a 12-frame clip bills the 50-frame minimum.
        assert_eq!(video(900), Some(180_000));
        assert_eq!(video(12), Some(10_000));
        assert_eq!(video(50), Some(10_000));
        assert_eq!(video(3_600), Some(720_000));
        let audio = |ms| UsageVector::new().with(UsageUnit::AudioMillis, ms);
        let transcribe =
            |ms| catalog.unit_cost_micro_usd(Some("muse"), "muse-voice-transcribe-1.0", &audio(ms));
        assert_eq!(transcribe(90_000), Some(4_500));
        assert_eq!(transcribe(3_600_000), Some(180_000));
        assert_eq!(transcribe(999), Some(0));
        assert_eq!(
            catalog.unit_cost_micro_usd(Some("muse"), "muse-image-2.0", &images(10)),
            Some(100_000)
        );
        // Ten seconds of generated video and four of input video.
        let video = UsageVector::new().with(UsageUnit::VideoMillis, 14_000);
        assert_eq!(
            catalog.unit_cost_micro_usd(Some("muse"), "muse-video-2.0", &video),
            Some(1_120_000)
        );
    }

    #[test]
    fn muse_ember_1_1_has_one_rate_at_every_context_size() {
        let price = PricingCatalog::standard().lookup(Some("muse"), "muse-ember-1.1").unwrap();
        assert_eq!(
            (price.max_output_tokens, price.context_window_tokens),
            (Some(524_288), Some(1_048_576))
        );
        for prompt in [1_000, 900_000] {
            let usage = UsageMetadata {
                prompt_token_count: prompt,
                candidates_token_count: 1_000_000,
                ..Default::default()
            };
            let cost = price.cost_usd(&usage, today());
            let expected = 0.07 * f64::from(prompt) / 1e6 + 0.35;
            assert!((cost - expected).abs() < 1e-9, "{prompt}: {cost}");
        }
    }

    #[test]
    fn a_unit_price_applies_only_where_the_vendor_bills_it() {
        let catalog = PricingCatalog::standard();
        let images = UsageVector::new().with(UsageUnit::Images, 1);
        assert_eq!(catalog.unit_cost_micro_usd(Some("openai"), "muse-image-1.0", &images), None);
        assert_eq!(catalog.unit_cost_micro_usd(None, "muse-image-1.0", &images), Some(10_000));
        assert_eq!(catalog.unit_cost_micro_usd(Some("openai"), "muse-image-2.0", &images), None);
        // A token price is not a unit price.
        assert!(catalog.lookup(Some("muse"), "muse-image-1.0").is_none());
        assert_eq!(catalog.unit_cost_micro_usd(Some("muse"), "muse-spark-1.3", &images), None);
    }

    #[test]
    fn a_unit_price_replaces_the_same_model_and_unit() {
        let catalog = PricingCatalog::new("t")
            .with_unit_price(UnitPrice::new(
                PriceVendor::Meta,
                "m",
                UnitRate::new(UsageUnit::Images, 1, 1),
            ))
            .with_unit_price(UnitPrice::new(
                PriceVendor::Meta,
                "m",
                UnitRate::new(UsageUnit::Pages, 5, 1),
            ))
            .with_unit_price(UnitPrice::new(
                PriceVendor::Meta,
                "m",
                UnitRate::new(UsageUnit::Images, 2, 1),
            ));
        assert_eq!(catalog.unit_prices().len(), 2);
        let both = UsageVector::new().with(UsageUnit::Images, 3).with(UsageUnit::Pages, 1);
        assert_eq!(catalog.unit_cost_micro_usd(None, "m", &both), Some(11));
        assert_eq!(catalog.unit_cost_micro_usd(None, "m", &UsageVector::new()), Some(0));
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, 10).unwrap()
    }

    fn usage(prompt: i32, output: i32) -> UsageMetadata {
        UsageMetadata {
            prompt_token_count: prompt,
            candidates_token_count: output,
            total_token_count: prompt + output,
            ..Default::default()
        }
    }

    fn tool_usage(uses: &[(&str, u32)]) -> UsageMetadata {
        UsageMetadata {
            builtin_tool_uses: uses
                .iter()
                .map(|(kind, count)| adk_core::BuiltinToolUse::new(*kind, *count))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn builtin_tool_fees_are_added_on_the_vendor_api_only() {
        let catalog = PricingCatalog::standard();
        let searched = tool_usage(&[("web_search", 3), ("web_fetch", 2), ("code_execution", 1)]);
        let cost = |provider: &str, model: &str, usage: &UsageMetadata| {
            catalog.cost_usd(Some(provider), model, usage).unwrap()
        };
        assert!((cost("anthropic", "claude-sonnet-4-6", &searched) - 0.03).abs() < 1e-12);
        assert_eq!(cost("bedrock", "claude-sonnet-4-6", &searched), 0.0);
        assert!(
            (cost("openai", "gpt-5.6-luna", &tool_usage(&[("web_search", 2), ("file_search", 4)]))
                - 0.03)
                .abs()
                < 1e-12
        );

        let gemini3 =
            tool_usage(&[("google_search", 4), ("code_execution", 2), ("google_maps", 1)]);
        // Four searches and one Maps-grounded response at $0.014 each.
        assert!((cost("gemini", "gemini-3.7-flash", &gemini3) - 0.070).abs() < 1e-12);
        assert!((cost("gemini", "gemini-helium", &gemini3) - 0.070).abs() < 1e-12);
        let gemini25 = tool_usage(&[("google_search", 4), ("google_maps", 1)]);
        assert!((cost("gemini", "gemini-2.5-flash", &gemini25) - 0.06).abs() < 1e-12);
        assert!(
            catalog
                .builtin_tool_fee(Some("gemini"), "gemini-2.5-flash-lite", "google_search")
                .is_none()
        );
        assert!(
            catalog
                .builtin_tool_fee(Some("anthropic"), "claude-haiku-4-5", "code_execution")
                .is_none()
        );
    }

    fn price(provider: &str, model: &str) -> &'static ModelPrice {
        PricingCatalog::standard()
            .lookup(Some(provider), model)
            .unwrap_or_else(|| panic!("{provider}/{model} should be priced"))
    }

    #[test]
    fn context_windows_resolve_by_provider_and_dated_alias() {
        let catalog = PricingCatalog::standard();
        let window = |provider: &str, model: &str| catalog.context_window(Some(provider), model);
        assert_eq!(window("anthropic", "claude-sonnet-5-5"), Some(1_000_000));
        assert_eq!(window("bedrock", "us.anthropic.claude-haiku-4-5-20251001-v1:0"), Some(200_000));
        assert_eq!(window("gemini", "models/gemini-3.5-flash-lite"), Some(1_048_576));
        assert_eq!(window("openai", "gpt-5.6-terra"), Some(922_000));
        assert_eq!(window("groq", "openai/gpt-oss-120b"), Some(131_072));
        // A vendor's window applies only where the provider serves that vendor's models.
        assert_eq!(window("groq", "claude-sonnet-5-5"), None);
        assert_eq!(window("anthropic", "claude-fable-5-2"), Some(1_000_000));
        assert_eq!(window("anthropic", "claude-opus-4-5-20251101"), Some(200_000));
        assert_eq!(window("xai", "grok-code-fast-1"), Some(256_000));
        // Priced, but no published window was recorded.
        assert_eq!(window("gemini", "gemini-2.5-flash-image"), None);
        // Every model with a recorded window is priced, so none is silently dropped.
        let recorded =
            catalog.prices().iter().filter(|p| p.context_window_tokens.is_some()).count();
        assert_eq!(recorded, 122);
    }

    #[test]
    fn gemini_cached_tokens_are_billed_once() {
        // promptTokenCount includes cachedContentTokenCount.
        let usage = UsageMetadata {
            cache_read_input_token_count: Some(400_000),
            ..usage(1_000_000, 200_000)
        };
        let cost = price("gemini", "gemini-2.5-flash").cost_usd(&usage, today());
        // 600K × $0.30 + 400K × $0.03 + 200K × $2.50
        assert!((cost - (0.18 + 0.012 + 0.50)).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn gemini_long_context_switches_the_whole_request() {
        let price = price("gemini", "models/gemini-2.5-pro");
        let short = price.cost_usd(&usage(200_000, 0), today());
        let long = price.cost_usd(&usage(200_001, 0), today());
        assert!((short - 0.25).abs() < 1e-9, "{short}");
        assert!((long - 200_001.0 * 2.50 / 1e6).abs() < 1e-9, "{long}");
    }

    #[test]
    fn gemini_flash_introductory_rates_end_in_2027() {
        let price = price("gemini", "gemini-3.7-flash");
        let before = price.cost_usd(&usage(1_000_000, 0), today());
        let after =
            price.cost_usd(&usage(1_000_000, 0), NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert!((before - 0.75).abs() < 1e-9);
        assert!((after - 1.50).abs() < 1e-9);
    }

    #[test]
    fn anthropic_cache_writes_split_by_ttl() {
        // Normalized prompt = input + cache reads + cache writes.
        let usage = UsageMetadata {
            prompt_token_count: 1_000 + 200_000 + 100_000,
            candidates_token_count: 2_000,
            cache_read_input_token_count: Some(200_000),
            cache_creation_input_token_count: Some(100_000),
            provider_usage: Some(serde_json::json!({ "cache_creation_input_tokens_1h": 40_000 })),
            ..Default::default()
        };
        let cost = price("anthropic", "claude-sonnet-4-5-20250929").cost_usd(&usage, today());
        let expected =
            (1_000.0 * 3.0 + 200_000.0 * 0.30 + 60_000.0 * 3.75 + 40_000.0 * 6.0 + 2_000.0 * 15.0)
                / 1e6;
        assert!((cost - expected).abs() < 1e-9, "{cost} vs {expected}");
    }

    #[test]
    fn haiku_55_long_prompt_counts_cached_tokens() {
        let usage =
            UsageMetadata { cache_read_input_token_count: Some(90_000), ..usage(100_001, 0) };
        let cost = price("anthropic", "claude-haiku-5-5").cost_usd(&usage, today());
        let expected = (10_001.0 * 0.50 + 90_000.0 * 0.05) / 1e6;
        assert!((cost - expected).abs() < 1e-12, "{cost}");
    }

    #[test]
    fn openai_long_context_starts_above_272k() {
        let gpt_55 = price("openai", "gpt-5.5");
        assert_eq!(gpt_55.rates_for(272_000, today()).input, 5.00);
        assert_eq!(gpt_55.rates_for(272_001, today()).input, 10.00);
        let sol = price("openai", "gpt-6.1-sol");
        assert_eq!(
            sol.rates_for(272_000, today()),
            ModelRates::new(2.00, 10.00).with_cache_read(0.10).with_cache_writes(2.50, 5.00)
        );
        assert_eq!(
            sol.rates_for(272_001, today()),
            ModelRates::new(4.00, 15.00).with_cache_read(0.20).with_cache_writes(5.00, 10.00)
        );
    }

    #[test]
    fn the_rates_are_verified_no_earlier_than_the_catalog() {
        let date = |value: &str| NaiveDate::parse_from_str(value, "%Y-%m-%d").unwrap();
        assert!(
            date(PRICING_EFFECTIVE_DATE) >= date(crate::catalog::CATALOG_AS_OF),
            "PRICING_EFFECTIVE_DATE {PRICING_EFFECTIVE_DATE} predates the catalog's {}",
            crate::catalog::CATALOG_AS_OF
        );
    }

    #[test]
    fn mistral_hosted_aliases_are_priced_as_their_models() {
        let catalog = PricingCatalog::standard();
        let date = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        let rates = |model: &str| {
            let price = catalog.lookup(Some("mistral"), model).expect(model);
            (price.rates_for(0, date), price.max_output_tokens)
        };
        for (alias, model) in [
            ("zai-glm-5", "zai-glm-5-3"),
            ("zai-glm-latest", "zai-glm-5-3"),
            ("deepseek-v4-flash-1017", "deepseek-v4-1-flash-1017"),
            ("mistral-medium-latest", "mistral-medium-3-5"),
        ] {
            assert_eq!(rates(alias), rates(model), "{alias}");
            assert_eq!(
                catalog.context_window(Some("mistral"), alias),
                catalog.context_window(Some("mistral"), model),
                "{alias}"
            );
        }
        // Mistral Medium's alias carries its model's Priority and batch card.
        let card = |model: &str| {
            let card = catalog.rate_card(Some("mistral"), model).expect(model);
            [PriceTier::Priority, PriceTier::Batch].map(|tier| card.tier_multiplier(tier, date))
        };
        assert_eq!(card("mistral-medium-latest"), card("mistral-medium-3-5"));
    }

    #[test]
    fn dated_aliases_resolve_and_unlisted_releases_do_not() {
        let catalog = PricingCatalog::standard();
        for (provider, model, expected) in [
            ("openai", "gpt-4.1-2025-04-14", "gpt-4.1"),
            ("openai", "gpt-4o-mini-2024-07-18", "gpt-4o-mini"),
            ("anthropic", "claude-opus-4-1-20250805", "claude-opus-4-1"),
            ("anthropic", "claude-3-5-haiku-20241022", "claude-3-5-haiku"),
            ("bedrock", "us.anthropic.claude-sonnet-4-5-20250929-v1:0", "claude-sonnet-4-5"),
            ("bedrock", "anthropic.claude-haiku-4-5-20251001-v1:0", "claude-haiku-4-5"),
            ("openrouter", "anthropic/claude-sonnet-4.5", "claude-sonnet-4-5"),
            ("openrouter", "google/gemini-3.7-flash", "gemini-3.7-flash"),
            ("gemini", "models/gemini-2.5-flash-001", "gemini-2.5-flash"),
            ("anthropic", "claude-opus-5-5-latest", "claude-opus-5-5"),
            ("groq", "openai/gpt-oss-120b", "gpt-oss-120b"),
            ("groq", "qwen/qwen3.8-27b", "qwen3.8-27b"),
            ("xai", "grok-4.5-latest", "grok-4.5"),
            ("xai", "grok-4.20-0309", "grok-4.20"),
            ("xai", "grok-code-fast-1-0825", "grok-code-fast-1"),
            ("openrouter", "x-ai/grok-4.6", "grok-4.6"),
            ("mistral", "mistral-medium-latest", "mistral-medium-latest"),
            ("mistral", "codestral-2508", "codestral-2508"),
            ("mistral", "mistral-large-4", "mistral-large-4"),
            ("openai", "gpt-6.1-sol", "gpt-6.1-sol"),
            ("anthropic", "claude-fable-5-2", "claude-fable-5-2"),
            ("bedrock", "global.anthropic.claude-fable-5-2", "claude-fable-5-2"),
        ] {
            assert_eq!(
                catalog.lookup(Some(provider), model).map(|price| price.model.as_str()),
                Some(expected),
                "{provider}/{model}"
            );
        }
        for (provider, model) in [
            // Retired Mistral releases are not the current model behind their family alias.
            ("mistral", "mistral-large-2411"),
            ("mistral", "mistral-large-2407"),
            ("mistral", "mistral-small-2402"),
            ("anthropic", "claude-opus-4-9"),
            ("openai", "gpt-5-turbo"),
            ("openai", "gpt-image-2"),
            ("gemini", "gemini-3.1-flash-live-preview"),
            ("gemini", "gemini-3.8-live"),
            ("groq", "llama-3.3-70b-versatile"),
            ("groq", "minimaxai/minimax-m2.7"),
            ("cerebras", "gpt-oss-120b"),
            ("xai", "grok-5"),
            ("mistral", "mistral-medium-2508"),
            ("together", "gpt-4.1"),
            ("deepseek", "gpt-4.1"),
            ("opencode", "claude-sonnet-5"),
        ] {
            assert!(catalog.lookup(Some(provider), model).is_none(), "{provider}/{model}");
        }
    }

    #[test]
    fn xai_long_context_starts_at_200k_and_bills_the_whole_request() {
        let price = price("xai", "grok-4.6");
        let short = price.cost_usd(&usage(199_999, 1_000), today());
        let long = price.cost_usd(&usage(200_000, 1_000), today());
        assert!((short - (199_999.0 * 2.00 + 1_000.0 * 6.00) / 1e6).abs() < 1e-12, "{short}");
        assert!((long - (200_000.0 * 4.00 + 1_000.0 * 12.00) / 1e6).abs() < 1e-12, "{long}");
    }

    #[test]
    fn groq_cached_input_is_billed_at_the_cached_rate() {
        let usage =
            UsageMetadata { cache_read_input_token_count: Some(500_000), ..usage(1_000_000, 0) };
        let cost = price("groq", "openai/gpt-oss-20b").cost_usd(&usage, today());
        assert!((cost - (500_000.0 * 0.075 + 500_000.0 * 0.037) / 1e6).abs() < 1e-12, "{cost}");
    }

    fn text_request(model: &str, text: &str) -> LlmRequest {
        LlmRequest::new(model, vec![adk_core::Content::new("user").with_text(text)])
    }

    #[test]
    fn the_cost_bound_covers_the_most_expensive_usage_the_request_allows() {
        let catalog = PricingCatalog::standard();
        let request = text_request("claude-sonnet-4-5", &"word ".repeat(10_000));
        let prompt = request_input_token_bound(&request).unwrap();
        let bound = catalog
            .max_cost_micro_usd(Some("anthropic"), "claude-sonnet-4-5", &request, Some(4_096))
            .unwrap();
        // Worst case: every prompt token written to the 1-hour cache, full output.
        let worst = UsageMetadata {
            prompt_token_count: prompt as i32,
            candidates_token_count: 4_096,
            cache_creation_input_token_count: Some(prompt as i32),
            provider_usage: Some(serde_json::json!({ "cache_creation_input_tokens_1h": prompt })),
            ..Default::default()
        };
        let cost = catalog.cost_usd(Some("anthropic"), "claude-sonnet-4-5", &worst).unwrap();
        assert!(adk_core::usd_to_micro_usd(cost).unwrap() <= bound, "{cost} vs {bound}");
    }

    #[test]
    fn a_prompt_bound_past_the_long_context_threshold_uses_long_rates() {
        let catalog = PricingCatalog::standard();
        let request = text_request("gemini-2.5-pro", &"x".repeat(300_000));
        let bound = catalog
            .max_cost_micro_usd(Some("gemini"), "gemini-2.5-pro", &request, Some(0))
            .unwrap();
        let prompt = request_input_token_bound(&request).unwrap() as f64;
        assert_eq!(bound, (prompt * 2.50).ceil() as u64 + 1);
    }

    #[test]
    fn requests_without_an_output_cap_use_the_model_limit_or_stay_unbounded() {
        let catalog = PricingCatalog::standard();
        let request = text_request("gpt-4.1", "hi");
        let uncapped = catalog.max_cost_micro_usd(Some("openai"), "gpt-4.1", &request, None);
        let capped = catalog.max_cost_micro_usd(Some("openai"), "gpt-4.1", &request, Some(32_768));
        assert_eq!(uncapped, capped);
        // xAI publishes no output limit.
        assert_eq!(catalog.max_cost_micro_usd(Some("xai"), "grok-4.6", &request, None), None);
        assert!(catalog.max_cost_micro_usd(Some("xai"), "grok-4.6", &request, Some(100)).is_some());
        assert_eq!(
            catalog.max_cost_micro_usd(Some("together"), "gpt-4.1", &request, Some(1)),
            None
        );
        assert_eq!(catalog.max_cost_micro_usd(Some("ollama"), "qwen3.5", &request, None), Some(0));
    }

    #[test]
    fn built_in_tool_fees_are_bounded_by_max_uses_or_left_unbounded() {
        let catalog = PricingCatalog::standard();
        let with_tool = |model: &str, tool: serde_json::Value| {
            let mut request = text_request(model, "search the web");
            request.tools.insert("web_search".to_string(), tool);
            request
        };
        let plain = catalog
            .max_cost_micro_usd(
                Some("anthropic"),
                "claude-sonnet-4-6",
                &text_request("claude-sonnet-4-6", "search the web"),
                Some(1_000),
            )
            .unwrap();
        let capped = with_tool(
            "claude-sonnet-4-6",
            serde_json::json!({ "x-adk-anthropic-tool": { "type": "web_search_20250305", "max_uses": 3 } }),
        );
        let bound = catalog.max_cost_micro_usd(
            Some("anthropic"),
            "claude-sonnet-4-6",
            &capped,
            Some(1_000),
        );
        // Three searches at $0.01 each, plus the declaration's own input bytes.
        assert!(bound.unwrap() >= plain + 30_000, "{bound:?} vs {plain}");
        // Off the vendor's own API no fee is recorded, so the tool's price is unknown.
        assert_eq!(
            catalog.max_cost_micro_usd(Some("bedrock"), "claude-sonnet-4-6", &capped, Some(1_000)),
            None
        );

        let uncapped = with_tool(
            "claude-sonnet-4-6",
            serde_json::json!({ "x-adk-anthropic-tool": { "type": "web_search_20250305" } }),
        );
        assert_eq!(
            catalog.max_cost_micro_usd(
                Some("anthropic"),
                "claude-sonnet-4-6",
                &uncapped,
                Some(1_000)
            ),
            None
        );

        // Gemini 2.5 Search grounding is billed once per response; Maps, not declared, is not
        // in the bound.
        let grounded = with_tool(
            "gemini-2.5-flash",
            serde_json::json!({ "x-adk-gemini-tool": { "googleSearch": {} } }),
        );
        let bound = catalog
            .max_cost_micro_usd(Some("gemini"), "gemini-2.5-flash", &grounded, Some(0))
            .unwrap();
        let tokens = request_input_token_bound(&grounded).unwrap() as f64;
        assert_eq!(bound, (tokens * 0.30 + 35_000.0).ceil() as u64 + 1);
    }

    fn declaring(
        model: &str,
        tools: &[serde_json::Value],
        extensions: serde_json::Value,
    ) -> LlmRequest {
        let mut request = text_request(model, "use the tools");
        for (index, tool) in tools.iter().enumerate() {
            let name = format!("tool_{index}");
            request.tools.insert(name.clone(), serde_json::json!({ "name": name }));
            let declaration = request.tools.get_mut(&name).unwrap();
            for (marker, configuration) in tool.as_object().unwrap() {
                declaration[marker] = configuration.clone();
            }
        }
        let mut config = adk_core::GenerateContentConfig::default();
        if let serde_json::Value::Object(extensions) = extensions {
            config.extensions.extend(extensions);
        }
        request.config = Some(config);
        request
    }

    fn fee_bound(
        provider: &str,
        model: &str,
        vendor: PriceVendor,
        request: &LlmRequest,
    ) -> Option<f64> {
        PricingCatalog::standard().builtin_tool_fee_bound_usd(
            Some(provider),
            model,
            vendor,
            request,
            Utc::now(),
        )
    }

    #[test]
    fn a_built_in_tool_without_a_recorded_fee_leaves_the_request_unbounded() {
        // OpenAI's code interpreter runs in a container billed up to $1.92 per 20 minutes: it
        // is never priced at web search's fee, however few calls the request allows.
        let code = declaring(
            "gpt-6.2-sol",
            &[serde_json::json!({ "x-adk-openai-tool": {
                "type": "code_interpreter",
                "container": { "type": "auto", "memory_limit": "64g" }
            } })],
            serde_json::json!({ "openai": { "max_tool_calls": 1 } }),
        );
        assert_eq!(fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &code), None);
        assert_eq!(
            PricingCatalog::standard().max_cost_micro_usd(
                Some("openai"),
                "gpt-6.2-sol",
                &code,
                Some(1_000)
            ),
            None
        );
        // Beside a priced tool, it still leaves the request unbounded.
        let mixed = declaring(
            "gpt-6.2-sol",
            &[
                serde_json::json!({ "x-adk-openai-tool": { "type": "web_search" } }),
                serde_json::json!({ "x-adk-openai-tool": { "type": "mcp", "server_label": "crm" } }),
            ],
            serde_json::json!({ "openai": { "max_tool_calls": 2 } }),
        );
        assert_eq!(fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &mixed), None);
        // A hosted shell runs in a container too; a local one runs on the client.
        let hosted = serde_json::json!({ "x-adk-openai-tool": {
            "type": "shell", "environment": { "type": "container_auto" }
        } });
        let local = serde_json::json!({ "x-adk-openai-tool": {
            "type": "shell", "environment": { "type": "local" }
        } });
        let calls = serde_json::json!({ "openai": { "max_tool_calls": 3 } });
        let request = declaring("gpt-6.2-sol", &[hosted], calls.clone());
        assert_eq!(fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &request), None);
        let request = declaring("gpt-6.2-sol", &[local], calls);
        assert_eq!(fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &request), Some(0.0));
        // Anthropic code execution, with a cap on its uses, has no fee of its own either.
        let anthropic = declaring(
            "claude-sonnet-5-5",
            &[serde_json::json!({ "x-adk-anthropic-tool": {
                "type": "code_execution_20260521", "max_uses": 2
            } })],
            serde_json::json!({}),
        );
        assert_eq!(
            fee_bound("anthropic", "claude-sonnet-5-5", PriceVendor::Anthropic, &anthropic),
            None
        );
        // Gemini 3+ URL context has no fee recorded.
        let url = declaring(
            "gemini-helium",
            &[serde_json::json!({ "x-adk-gemini-tool": { "url_context": {} } })],
            serde_json::json!({}),
        );
        assert_eq!(fee_bound("gemini", "gemini-helium", PriceVendor::Google, &url), None);
    }

    #[test]
    fn a_built_in_tool_is_bounded_by_its_own_fee_and_the_shared_call_cap() {
        // `max_tool_calls` caps every built-in call together and is spent on the dearest tool.
        let request = declaring(
            "gpt-6.2-sol",
            &[
                serde_json::json!({ "x-adk-openai-tool": { "type": "file_search" } }),
                serde_json::json!({ "x-adk-openai-tool": { "type": "web_search" } }),
                serde_json::json!({ "x-adk-openai-tool": { "type": "computer" } }),
            ],
            serde_json::json!({ "openai": { "max_tool_calls": 3 } }),
        );
        let bound = fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &request).unwrap();
        assert!((bound - 0.030).abs() < 1e-12, "{bound}");
        // `web_search_preview` costs $25 per 1,000 calls, not web search's $10.
        let preview = declaring(
            "gpt-6.2-sol",
            &[
                serde_json::json!({ "x-adk-openai-tool": { "type": "web_search_preview_2025_03_11" } }),
            ],
            serde_json::json!({ "openai": { "max_tool_calls": 10 } }),
        );
        let bound = fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &preview).unwrap();
        assert!((bound - 0.25).abs() < 1e-12, "{bound}");
        // Each Anthropic tool at its own fee: three searches at $0.01, two free fetches.
        let anthropic = declaring(
            "claude-sonnet-5-5",
            &[
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "web_search_20260318", "max_uses": 3 } }),
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "web_fetch_20260318", "max_uses": 2 } }),
            ],
            serde_json::json!({}),
        );
        let bound = fee_bound("anthropic", "claude-sonnet-5-5", PriceVendor::Anthropic, &anthropic)
            .unwrap();
        assert!((bound - 0.03).abs() < 1e-12, "{bound}");
    }

    #[test]
    fn a_zero_fee_server_tool_still_needs_a_use_cap() {
        // Anthropic web fetch costs nothing per use, but the pages it reads are billed input.
        let uncapped = declaring(
            "claude-sonnet-5-5",
            &[serde_json::json!({ "x-adk-anthropic-tool": { "type": "web_fetch_20260318" } })],
            serde_json::json!({}),
        );
        assert_eq!(
            fee_bound("anthropic", "claude-sonnet-5-5", PriceVendor::Anthropic, &uncapped),
            None
        );
        let capped = declaring(
            "claude-sonnet-5-5",
            &[
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "web_fetch_20260318", "max_uses": 5 } }),
            ],
            serde_json::json!({}),
        );
        assert_eq!(
            fee_bound("anthropic", "claude-sonnet-5-5", PriceVendor::Anthropic, &capped),
            Some(0.0)
        );
        // Gemini code execution is free per use and Gemini takes no cap.
        let gemini = declaring(
            "gemini-helium",
            &[serde_json::json!({ "x-adk-gemini-tool": { "code_execution": {} } })],
            serde_json::json!({}),
        );
        assert_eq!(fee_bound("gemini", "gemini-helium", PriceVendor::Google, &gemini), None);
    }

    #[test]
    fn client_executed_tools_need_neither_a_fee_nor_a_cap() {
        let anthropic = declaring(
            "claude-opus-5-5",
            &[
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "computer_toolset_20260801" } }),
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "browser_toolset_20260801" } }),
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "bash_20250124" } }),
                serde_json::json!({ "x-adk-anthropic-tool": { "type": "text_editor_20250728" } }),
            ],
            serde_json::json!({}),
        );
        assert_eq!(
            fee_bound("anthropic", "claude-opus-5-5", PriceVendor::Anthropic, &anthropic),
            Some(0.0)
        );
        let openai = declaring(
            "gpt-6.2-sol",
            &[
                serde_json::json!({ "x-adk-openai-tool": { "type": "apply_patch" } }),
                serde_json::json!({ "x-adk-openai-tool": { "type": "computer" } }),
            ],
            serde_json::json!({}),
        );
        assert_eq!(fee_bound("openai", "gpt-6.2-sol", PriceVendor::OpenAI, &openai), Some(0.0));
        let gemini = declaring(
            "gemini-helium",
            &[
                serde_json::json!({ "x-adk-gemini-tool": { "computerUse": { "environment": "browser" } } }),
            ],
            serde_json::json!({}),
        );
        assert_eq!(fee_bound("gemini", "gemini-helium", PriceVendor::Google, &gemini), Some(0.0));
    }

    #[test]
    fn a_fee_added_later_overrides_the_standard_one_in_cost_and_bound() {
        let ends = pilot_end();
        let catalog = PricingCatalog::standard().clone().with_builtin_tool_fee(
            BuiltinToolFee::per_use(PriceVendor::Meta, "code_execution", 0.05),
        );
        let during = ends - chrono::Duration::days(3);
        assert_eq!(
            catalog
                .builtin_tool_fee_at(Some("muse"), "muse-spark-1.3", "code_execution", during)
                .map(|fee| fee.usd),
            Some(0.05)
        );
        let request = declaring(
            "muse-spark-1.3",
            &[serde_json::json!({ "x-adk-openai-tool": { "type": "code_interpreter" } })],
            serde_json::json!({ "muse": { "max_tool_calls": 2 } }),
        );
        let bound = catalog
            .builtin_tool_fee_bound_usd(
                Some("muse"),
                "muse-spark-1.3",
                PriceVendor::Meta,
                &request,
                during,
            )
            .unwrap();
        assert!((bound - 0.10).abs() < 1e-12, "{bound}");
        // The override has no end, so it bounds after the pilot too.
        assert!(
            catalog
                .builtin_tool_fee_bound_usd(
                    Some("muse"),
                    "muse-spark-1.3",
                    PriceVendor::Meta,
                    &request,
                    ends
                )
                .is_some()
        );
    }

    #[test]
    fn every_current_gemini_text_model_prices_search_and_maps_grounding() {
        let catalog = PricingCatalog::standard();
        use crate::catalog::{MODEL_CATALOG, ModelLifecycle, ModelRole};
        for model in MODEL_CATALOG.iter().filter(|model| {
            model.provider == "gemini"
                && model.lifecycle != ModelLifecycle::Retired
                && matches!(
                    model.role,
                    ModelRole::Balanced | ModelRole::Flagship | ModelRole::Economy
                )
                && ["gemini-3", "gemini-4", "gemini-helium"]
                    .iter()
                    .any(|prefix| model.model.starts_with(prefix))
        }) {
            for kind in ["google_search", "google_maps"] {
                let fee = catalog.builtin_tool_fee(Some("gemini"), model.model, kind);
                assert_eq!(fee.map(|fee| fee.usd), Some(0.014), "{} {kind}", model.model);
            }
        }
        assert!(
            catalog.builtin_tool_fee(Some("gemini"), "gemini-helium", "google_search").is_some()
        );
    }

    fn pilot_end() -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(2027, 1, 15, 23, 59, 0).unwrap()
    }

    #[test]
    fn muse_built_in_tools_are_metered_per_tool() {
        let catalog = PricingCatalog::standard();
        let during = pilot_end() - chrono::Duration::minutes(1);
        let fee = |model: &str, kind: &str, at| {
            catalog.builtin_tool_fee_at(Some("muse"), model, kind, at).map(|fee| fee.usd)
        };
        for model in ["muse-spark-1.3", "muse-ember-1.1", "muse-wonder-1.0"] {
            // Web search: $2.50 per 1,000 queries.
            assert_eq!(fee(model, "web_search", during), Some(0.0025), "{model}");
            assert_eq!(fee(model, "web_search", pilot_end()), Some(0.0025), "{model}");
            // Code interpreter: $0 during the pilot, unpriced after it.
            assert_eq!(fee(model, "code_execution", during), Some(0.0), "{model}");
            assert_eq!(fee(model, "code_execution", pilot_end()), None, "{model}");
            // Computer use runs on the client: tokens only.
            assert_eq!(fee(model, "computer", during), None, "{model}");
        }
        assert_eq!(
            catalog.builtin_tool_fee_ends(Some("muse"), "muse-spark-1.3", "code_execution"),
            Some(pilot_end())
        );
        assert_eq!(
            catalog.builtin_tool_fee_ends(Some("muse"), "muse-spark-1.3", "web_search"),
            None
        );

        let used = tool_usage(&[("web_search", 4), ("code_execution", 3)]);
        let fees = catalog.builtin_tool_cost_usd(Some("muse"), "muse-spark-1.3", &used);
        assert!((fees - 0.01).abs() < 1e-12, "{fees}");
        let tokens_only =
            catalog.cost_usd(Some("muse"), "muse-spark-1.3", &UsageMetadata::default()).unwrap();
        let cost = catalog.cost_usd(Some("muse"), "muse-spark-1.3", &used).unwrap();
        assert!((cost - tokens_only - 0.01).abs() < 1e-12, "{cost}");
        // Off Meta's own API the fee does not apply.
        assert!(
            catalog.builtin_tool_fee(Some("openrouter"), "muse-spark-1.3", "web_search").is_none()
        );
    }

    #[test]
    fn muse_built_in_tools_are_bounded_by_their_price_and_max_tool_calls() {
        let catalog = PricingCatalog::standard();
        let during = pilot_end() - chrono::Duration::days(2);
        let declaring =
            |tools: &[serde_json::Value], namespace: &str, options: serde_json::Value| {
                let mut request = text_request("muse-spark-1.3", "look it up");
                for tool in tools {
                    let name = tool["type"].as_str().unwrap().to_string();
                    request.tools.insert(
                        name.clone(),
                        serde_json::json!({ "name": name, "x-adk-openai-tool": tool }),
                    );
                }
                let mut config = adk_core::GenerateContentConfig::default();
                config.extensions.insert(namespace.to_string(), options);
                request.config = Some(config);
                request
            };
        let bound = |request: &LlmRequest, at| {
            catalog.builtin_tool_fee_bound_usd(
                Some("muse"),
                "muse-spark-1.3",
                PriceVendor::Meta,
                request,
                at,
            )
        };
        let code =
            serde_json::json!({ "type": "code_interpreter", "container": { "type": "auto" } });
        let computer = serde_json::json!({ "type": "computer" });
        let search = serde_json::json!({ "type": "web_search" });

        // Free during the pilot, yet its results are billed input, so it needs a cap; computer
        // use runs on the client and needs none.
        let free = declaring(&[code.clone(), computer.clone()], "muse", serde_json::json!({}));
        assert_eq!(bound(&free, during), None);
        let capped = declaring(
            &[code, computer.clone()],
            "muse",
            serde_json::json!({ "max_tool_calls": 2 }),
        );
        assert_eq!(bound(&capped, during), Some(0.0));
        // After the pilot the price is unknown: no cap bounds it, and it is never priced at web
        // search's fee.
        assert_eq!(bound(&capped, pilot_end()), None);
        // Within a day of the pilot's end the call can be billed after it.
        assert_eq!(bound(&capped, pilot_end() - chrono::Duration::minutes(2)), None);

        // Web search bills per query, so the request must cap its built-in tool calls.
        let searching = declaring(std::slice::from_ref(&search), "muse", serde_json::json!({}));
        assert_eq!(bound(&searching, during), None);
        let capped = declaring(
            &[search.clone(), computer],
            "muse",
            serde_json::json!({ "max_tool_calls": 4 }),
        );
        assert!((bound(&capped, during).unwrap() - 0.01).abs() < 1e-12);
        // `extensions["openai"]` is not sent to Meta, so it caps nothing.
        let elsewhere = declaring(&[search], "openai", serde_json::json!({ "max_tool_calls": 4 }));
        assert_eq!(bound(&elsewhere, during), None);
        assert!(
            catalog
                .max_cost_micro_usd(Some("muse"), "muse-spark-1.3", &capped, Some(1_000))
                .is_some()
        );

        // OpenAI's computer tool runs on the client, so it no longer leaves a request unbounded.
        let mut operator = text_request("gpt-4.1", "fill in the form");
        operator.tools.insert(
            "computer".to_string(),
            serde_json::json!({ "name": "computer", "x-adk-openai-tool": { "type": "computer" } }),
        );
        assert!(
            catalog.max_cost_micro_usd(Some("openai"), "gpt-4.1", &operator, Some(1_000)).is_some()
        );
    }

    #[test]
    fn a_request_referencing_a_file_uri_cannot_be_bounded() {
        let mut request = text_request("gpt-4.1", "describe");
        request.contents[0].parts.push(Part::FileData {
            mime_type: "video/mp4".to_string(),
            file_uri: "gs://bucket/video.mp4".to_string(),
            annotations: None,
        });
        assert_eq!(request_input_token_bound(&request), None);
        let mut inline = text_request("gpt-4.1", "");
        inline.contents[0].parts.push(Part::InlineData {
            mime_type: "image/png".to_string(),
            data: vec![0; 10],
            uri: None,
            annotations: None,
        });
        assert_eq!(
            request_input_token_bound(&inline),
            Some(REQUEST_OVERHEAD_TOKENS + 16 + MEDIA_PART_MIN_TOKENS)
        );
    }

    #[test]
    fn gemini_reports_37_flash_as_38_flash_and_both_are_priced() {
        let catalog = PricingCatalog::standard();
        let usage = usage(1_000_000, 100_000);
        for model in ["gemini-3.8-flash", "gemini-3.7-flash", "models/gemini-3.8-flash"] {
            let cost = price("gemini", model).cost_usd(&usage, today());
            assert!((cost - (0.75 + 0.375)).abs() < 1e-9, "{model}: {cost}");
        }
        assert_eq!(price("gemini", "gemini-3.8-flash").max_output_tokens, Some(65_536));
        let after = price("gemini", "gemini-3.8-flash")
            .cost_usd(&usage, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert!((after - (1.50 + 0.75)).abs() < 1e-9, "{after}");
        assert!(
            catalog
                .cost_usd(Some("gemini"), "gemini-3.1-pro-preview-customtools", &usage)
                .is_some()
        );
    }

    #[test]
    fn deepseek_bills_peak_rates_in_peak_hours_and_half_off_peak() {
        use chrono::TimeZone;
        let usage = UsageMetadata {
            cache_read_input_token_count: Some(500_000),
            ..usage(1_000_000, 100_000)
        };
        let flash = price("deepseek", "deepseek-flash");
        // Monday 2026-10-12 07:00 UTC is peak; 12:00 UTC and Sunday are off-peak.
        let peak = chrono::Utc.with_ymd_and_hms(2026, 10, 12, 7, 0, 0).unwrap();
        let midday = chrono::Utc.with_ymd_and_hms(2026, 10, 12, 12, 0, 0).unwrap();
        let sunday = chrono::Utc.with_ymd_and_hms(2026, 10, 11, 7, 0, 0).unwrap();
        // 500K uncached × $0.30 + 500K cache hits × $0.006 + 100K × $1.20.
        let expected_peak = 0.15 + 0.003 + 0.12;
        assert!((flash.cost_usd_at(&usage, peak) - expected_peak).abs() < 1e-9);
        assert!((flash.cost_usd_at(&usage, midday) - expected_peak / 2.0).abs() < 1e-9);
        assert!((flash.cost_usd_at(&usage, sunday) - expected_peak / 2.0).abs() < 1e-9);
        let pro = price("deepseek", "deepseek-v4-pro");
        assert!((pro.cost_usd_at(&usage, peak) - (0.66 + 0.022 + 0.396)).abs() < 1e-9);
        assert_eq!(price("deepseek", "deepseek-v4-flash").rates, flash.rates);
        assert!(PricingCatalog::standard().lookup(Some("deepseek"), "deepseek-chat").is_none());
        // The bound prices at peak, so it covers an off-peak call too.
        let request = text_request("deepseek-flash", "hi");
        let bound = PricingCatalog::standard()
            .max_cost_micro_usd(Some("deepseek"), "deepseek-flash", &request, None)
            .unwrap();
        let prompt = request_input_token_bound(&request).unwrap() as f64;
        assert_eq!(bound, (prompt * 0.30 + 393_216.0 * 1.20).ceil() as u64 + 1);
    }

    #[test]
    fn local_ollama_is_free_and_cloud_ollama_is_unpriced() {
        let catalog = PricingCatalog::standard();
        assert_eq!(catalog.cost_usd(Some("ollama"), "qwen3.5", &usage(10, 10)), Some(0.0));
        assert_eq!(catalog.cost_usd(Some("ollama"), "gpt-oss:120b-cloud", &usage(10, 10)), None);
    }

    #[test]
    fn negative_counts_never_produce_negative_cost() {
        let usage = UsageMetadata { cache_read_input_token_count: Some(5_000), ..usage(-10, -10) };
        assert_eq!(price("openai", "gpt-4.1").cost_usd(&usage, today()), 5_000.0 * 0.5 / 1e6);
    }

    #[cfg(feature = "gemini")]
    #[test]
    fn gemini_rates_match_adk_gemini_pricing() {
        for price in PricingCatalog::standard().prices() {
            if price.vendor != PriceVendor::Google {
                continue;
            }
            let Some(vendor) = adk_gemini::pricing::GeminiPricing::for_model_id(&price.model)
            else {
                continue;
            };
            // adk-gemini prices on today's date, so it matches the base rates or, once a
            // dated change is in force (Gemini 4 Carbon and Argon from 2026-12-01), the new ones.
            let same = |a: f64, b: f64| (a - b).abs() < 1e-9;
            let matches = |rates: ModelRates| {
                same(rates.input, vendor.input)
                    && same(rates.output, vendor.output)
                    && (vendor.cache_input <= 0.0 || same(rates.cache_read, vendor.cache_input))
            };
            assert!(
                matches(price.rates) || price.change.is_some_and(|change| matches(change.rates)),
                "{}: adk-gemini prices it at {vendor:?}",
                price.model
            );
            match price.long_context {
                Some(tier) => assert_eq!(tier.rates.input, vendor.input_long, "{}", price.model),
                None => assert_eq!(vendor.input_long, vendor.input, "{}", price.model),
            }
        }
    }

    #[cfg(feature = "openai")]
    #[test]
    fn openai_rates_match_openai_pricing() {
        for price in PricingCatalog::standard().prices() {
            if price.vendor != PriceVendor::OpenAI {
                continue;
            }
            let vendor = crate::openai::pricing::lookup_pricing(&price.model)
                .unwrap_or_else(|| panic!("{} is missing from openai::pricing", price.model));
            assert_eq!(price.rates.input, vendor.input, "{}", price.model);
            assert_eq!(price.rates.output, vendor.output, "{}", price.model);
            assert_eq!(price.rates.cache_read, vendor.cached_input, "{}", price.model);
        }
    }

    #[cfg(feature = "anthropic")]
    #[test]
    fn anthropic_rates_match_adk_anthropic_pricing() {
        for price in PricingCatalog::standard().prices() {
            if price.vendor != PriceVendor::Anthropic {
                continue;
            }
            let vendor = adk_anthropic::pricing::ModelPricing::for_model_id(&price.model)
                .unwrap_or_else(|| {
                    panic!("{} is missing from adk_anthropic::pricing", price.model)
                });
            assert_eq!(price.rates.input, vendor.input, "{}", price.model);
            assert_eq!(price.rates.output, vendor.output, "{}", price.model);
            assert_eq!(price.rates.cache_read, vendor.cache_read, "{}", price.model);
            assert_eq!(price.rates.cache_write_5m, vendor.cache_write_5m, "{}", price.model);
            assert_eq!(price.rates.cache_write_1h, vendor.cache_write_1h, "{}", price.model);
        }
    }

    fn on(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|date| date.and_hms_opt(12, 0, 0))
            .map(|naive| naive.and_utc())
            .unwrap()
    }

    fn card(provider: &str, model: &str) -> &'static RateCard {
        PricingCatalog::standard()
            .rate_card(Some(provider), model)
            .unwrap_or_else(|| panic!("{provider}/{model} should have a rate card"))
    }

    /// `(input, cached, output, write 30 m or 5 m, write 12 h or 1 h)` per million tokens.
    fn rates_of(rates: ModelRates) -> [f64; 5] {
        [rates.input, rates.cache_read, rates.output, rates.cache_write_5m, rates.cache_write_1h]
    }

    fn assert_rates(actual: Option<ModelRates>, expected: [f64; 5], what: &str) {
        let actual = rates_of(actual.unwrap_or_else(|| panic!("{what} should be priced")));
        for (got, want) in actual.iter().zip(expected) {
            assert!((got - want).abs() < 1e-9, "{what}: {actual:?} != {expected:?}");
        }
    }

    fn tier(tier: PriceTier, at: DateTime<Utc>) -> PriceContext {
        PriceContext::new().with_tier(tier).priced_at(at)
    }

    /// The published `gpt-6.3-astra` table (spec 3.8 §7.5; developers.openai.com pricing,
    /// 2026-12-18), short and long context.
    #[test]
    fn gpt_6_3_astra_matches_the_published_rate_card() {
        let astra = card("openai", "gpt-6.3-astra");
        let now = on(2026, 12, 18);
        let short = 272_000;
        let long = 272_001;
        for (context, prompt, expected, what) in [
            (tier(PriceTier::Standard, now), short, [8.00, 0.40, 40.00, 10.00, 20.00], "std short"),
            (tier(PriceTier::Standard, now), long, [16.00, 0.80, 60.00, 20.00, 40.00], "std long"),
            (tier(PriceTier::Priority, now), short, [16.00, 0.80, 80.00, 20.00, 40.00], "fast"),
            (
                tier(PriceTier::Priority, now),
                long,
                [32.00, 1.60, 120.00, 40.00, 80.00],
                "fast long",
            ),
            (tier(PriceTier::Batch, now), short, [4.00, 0.20, 20.00, 5.00, 10.00], "batch"),
            (tier(PriceTier::Batch, now), long, [8.00, 0.40, 30.00, 10.00, 20.00], "batch long"),
        ] {
            assert_rates(astra.rates_for(prompt, &context), expected, what);
        }
        // Flex and Ultrafast are not offered on 6.3, so their cost is unknown.
        assert!(astra.rates_for(1, &tier(PriceTier::Flex, now)).is_none());
        assert!(astra.rates_for(1, &tier(PriceTier::Ultrafast, now)).is_none());
        // Audio bills 1,200 tokens per minute.
        assert_eq!(astra.audio_input_tokens(90_000), Some(1_800));
        // The catalog's standard price is the card's standard tier.
        let catalog = PricingCatalog::standard();
        assert_eq!(catalog.lookup(Some("openai"), "gpt-6.3-astra"), Some(astra.standard()));
    }

    /// Mistral's tiers: Priority 1.75× on input, cached and output tokens, batch 0.5×, and no
    /// flex tier.
    #[test]
    fn mistral_rate_card_prices_priority_and_batch() {
        let now = on(2026, 12, 19);
        for (model, standard) in [
            ("mistral-large-latest", [0.70, 0.07, 2.10]),
            ("mistral-large", [0.70, 0.07, 2.10]),
            ("mistral-5-nano", [0.105, 0.0125, 0.30]),
        ] {
            let card = card("mistral", model);
            for (tier_asked, factor) in
                [(PriceTier::Standard, 1.0), (PriceTier::Priority, 1.75), (PriceTier::Batch, 0.5)]
            {
                let rates = card.rates_for(1, &tier(tier_asked, now)).unwrap();
                let got = [rates.input, rates.cache_read, rates.output];
                for (got, want) in got.iter().zip(standard) {
                    assert!((got - want * factor).abs() < 1e-9, "{model} {tier_asked:?}: {got}");
                }
            }
            assert!(card.rates_for(1, &tier(PriceTier::Flex, now)).is_none(), "{model}");
        }
        assert!(PricingCatalog::standard().rate_card(Some("mistral"), "codestral-2508").is_none());
    }

    /// The GPT-6 family table: Fast 2×, Ultrafast 3× (6× from 2027-03-01) on 6.2 Astra and
    /// Sol, Ultrafast 6× on 6 Astra and 6.1 Sol, Batch and Flex 0.5×.
    #[test]
    fn gpt_6_family_tiers_match_the_published_table() {
        let december = on(2026, 12, 18);
        let march = on(2027, 3, 1);
        let rows: &[(&str, PriceTier, DateTime<Utc>, [f64; 5])] = &[
            ("gpt-6.2-astra", PriceTier::Standard, december, [8.0, 0.40, 40.0, 10.0, 20.0]),
            ("gpt-6.2-astra", PriceTier::Priority, december, [16.0, 0.80, 80.0, 20.0, 40.0]),
            ("gpt-6.2-astra", PriceTier::Ultrafast, december, [24.0, 1.20, 120.0, 30.0, 60.0]),
            (
                "gpt-6.2-astra",
                PriceTier::Ultrafast,
                on(2027, 2, 28),
                [24.0, 1.20, 120.0, 30.0, 60.0],
            ),
            ("gpt-6.2-astra", PriceTier::Ultrafast, march, [48.0, 2.40, 240.0, 60.0, 120.0]),
            ("gpt-6.2-astra", PriceTier::Batch, december, [4.0, 0.20, 20.0, 5.0, 10.0]),
            ("gpt-6-astra", PriceTier::Standard, december, [10.0, 1.00, 50.0, 12.5, 25.0]),
            ("gpt-6-astra", PriceTier::Priority, december, [20.0, 2.00, 100.0, 25.0, 50.0]),
            ("gpt-6-astra", PriceTier::Ultrafast, december, [60.0, 6.00, 300.0, 75.0, 150.0]),
            ("gpt-6-astra", PriceTier::Batch, december, [5.0, 0.50, 25.0, 6.25, 12.5]),
            ("gpt-6-astra", PriceTier::Flex, december, [5.0, 0.50, 25.0, 6.25, 12.5]),
            ("gpt-6.2-sol", PriceTier::Standard, december, [2.0, 0.10, 10.0, 2.5, 5.0]),
            ("gpt-6.2-sol", PriceTier::Priority, december, [4.0, 0.20, 20.0, 5.0, 10.0]),
            ("gpt-6.2-sol", PriceTier::Ultrafast, december, [6.0, 0.30, 30.0, 7.5, 15.0]),
            ("gpt-6.2-sol", PriceTier::Ultrafast, march, [12.0, 0.60, 60.0, 15.0, 30.0]),
            ("gpt-6.2-sol", PriceTier::Batch, december, [1.0, 0.05, 5.0, 1.25, 2.5]),
            ("gpt-6.1-sol", PriceTier::Ultrafast, december, [12.0, 0.60, 60.0, 15.0, 30.0]),
            ("gpt-6.1-sol", PriceTier::Flex, december, [1.0, 0.05, 5.0, 1.25, 2.5]),
            ("gpt-6-sol", PriceTier::Priority, december, [4.0, 0.40, 20.0, 5.0, 10.0]),
            ("gpt-6-sol", PriceTier::Batch, december, [1.0, 0.10, 5.0, 1.25, 2.5]),
            ("gpt-6.1-terra", PriceTier::Standard, december, [1.0, 0.05, 5.0, 1.25, 2.5]),
            ("gpt-6.1-terra", PriceTier::Priority, december, [2.0, 0.10, 10.0, 2.5, 5.0]),
            ("gpt-6.1-terra", PriceTier::Flex, december, [0.5, 0.025, 2.5, 0.625, 1.25]),
            ("gpt-6-luna", PriceTier::Standard, december, [0.10, 0.01, 0.50, 0.125, 0.25]),
            ("gpt-6-luna", PriceTier::Priority, december, [0.20, 0.02, 1.00, 0.25, 0.5]),
            ("gpt-6-luna", PriceTier::Batch, december, [0.05, 0.005, 0.25, 0.0625, 0.125]),
        ];
        for (model, served, at, expected) in rows {
            let what = format!("{model} {served:?} {at}");
            assert_rates(
                card("openai", model).rates_for(1_000, &tier(*served, *at)),
                *expected,
                &what,
            );
        }
        for (model, missing) in [
            ("gpt-6.2-astra", PriceTier::Flex),
            ("gpt-6.2-sol", PriceTier::Flex),
            ("gpt-6-sol", PriceTier::Ultrafast),
            ("gpt-6.1-terra", PriceTier::Ultrafast),
        ] {
            assert!(
                card("openai", model).rates_for(1, &tier(missing, december)).is_none(),
                "{model}"
            );
        }
    }

    #[test]
    fn cache_writes_bill_at_their_ttl_rate() {
        // 12K input: 4K read from the cache, 3K written for 30 minutes, 4K for 12 hours.
        let openai = UsageMetadata {
            cache_read_input_token_count: Some(4_000),
            cache_creation_input_token_count: Some(7_000),
            provider_usage: Some(serde_json::json!({
                "input_tokens": 12_000,
                "input_tokens_details": {
                    "cached_tokens": 4_000,
                    "cache_write_tokens": 7_000,
                    "cache_write_tokens_details": { "ttl_30m_tokens": 3_000, "ttl_12h_tokens": 4_000 }
                },
                "output_tokens": 1_000
            })),
            ..usage(12_000, 1_000)
        };
        let cost = PricingCatalog::standard().cost_usd(Some("openai"), "gpt-6.3-astra", &openai);
        // 1K × $8 + 4K × $0.40 + 3K × $10 + 4K × $20 + 1K output × $40.
        let expected = (8_000.0 + 1_600.0 + 30_000.0 + 80_000.0 + 40_000.0) / 1e6;
        assert!((cost.unwrap() - expected).abs() < 1e-12, "{cost:?}");
        // Anthropic's one-hour writes still bill at the one-hour rate.
        let anthropic = UsageMetadata {
            cache_creation_input_token_count: Some(1_000_000),
            provider_usage: Some(serde_json::json!({
                "cache_creation": { "ephemeral_1h_input_tokens": 400_000 }
            })),
            ..usage(1_000_000, 0)
        };
        let cost = price("anthropic", "claude-opus-5-5").cost_usd(&anthropic, today());
        assert!((cost - (0.6 * 5.0 + 0.4 * 8.0)).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn background_windows_and_the_regional_uplift_apply_where_published() {
        let now = on(2026, 12, 18);
        let astra = card("openai", "gpt-6.3-astra");
        let standard = PriceContext::new().priced_at(now);
        let input = |context: PriceContext| astra.rates_for(1_000, &context).map(|r| r.input);
        let close = |got: Option<f64>, want: f64| got.is_some_and(|got| (got - want).abs() < 1e-9);
        assert!(close(input(standard.in_background(BackgroundWindow::TwoHours)), 5.6));
        assert!(close(input(standard.in_background(BackgroundWindow::EightHours)), 4.8));
        assert!(close(input(standard.with_regional_processing()), 8.8));
        assert!(close(input(tier(PriceTier::Priority, now).with_regional_processing()), 17.6));
        // Background windows discount Standard processing only.
        assert_eq!(
            input(tier(PriceTier::Priority, now).in_background(BackgroundWindow::TwoHours)),
            None
        );
        // gpt-6-astra has no background discount.
        let six = card("openai", "gpt-6-astra");
        assert!(six.rates_for(1, &standard.in_background(BackgroundWindow::TwoHours)).is_none());
        // A model without a rate card prices the standard tier only.
        let catalog = PricingCatalog::standard();
        let usage = usage(1_000_000, 0);
        assert_eq!(catalog.cost_usd_with(Some("openai"), "gpt-4.1", &usage, &standard), Some(2.0));
        assert_eq!(
            catalog.cost_usd_with(
                Some("openai"),
                "gpt-4.1",
                &usage,
                &standard.with_regional_processing()
            ),
            None
        );
    }

    #[test]
    fn decision_endpoints_bill_input_only() {
        let catalog = PricingCatalog::standard();
        let now = on(2026, 12, 18);
        // 100K tokens in and out, below the 272K long-context band.
        let usage = usage(100_000, 100_000);
        let cost = |provider: &str, model: &str, context: PriceContext| {
            catalog.cost_usd_with(Some(provider), model, &usage, &context.priced_at(now)).unwrap()
        };
        let close = |got: f64, want: f64| assert!((got - want).abs() < 1e-9, "{got} != {want}");
        close(cost("openai-decisions", "gpt-6-luna", PriceContext::new()), 0.010);
        close(
            cost("openai-decisions", "gpt-6-luna", PriceContext::new().with_regional_processing()),
            0.011,
        );
        // The same model on Responses bills its output.
        close(cost("openai", "gpt-6-luna", PriceContext::new()), 0.060);
        close(cost("gemini-decisions", "gemini-decision-2", PriceContext::new()), 0.010);
        close(
            cost(
                "gemini-decisions",
                "gemini-decision-2",
                PriceContext::new().with_regional_processing(),
            ),
            0.011,
        );
        close(
            cost(
                "gemini-decisions",
                "gemini-decision-2",
                PriceContext::new().with_served_tier("priority"),
            ),
            0.018,
        );
        close(
            cost(
                "gemini-decisions",
                "gemini-decision-2",
                PriceContext::new().with_served_tier("priority").with_regional_processing(),
            ),
            0.0198,
        );
        close(cost("gemini-decisions", "gemini-decision-1", PriceContext::new()), 0.010);
        let priority = PriceContext::new().with_tier(PriceTier::Priority).priced_at(now);
        assert_eq!(
            catalog.cost_usd_with(Some("gemini-decisions"), "gemini-decision-1", &usage, &priority),
            None
        );
        // Cached input on the OpenAI Decisions endpoint and its long-context band.
        let cached = UsageMetadata { cache_read_input_token_count: Some(100_000), ..usage.clone() };
        close(catalog.cost_usd(Some("openai-decisions"), "gpt-6-luna", &cached).unwrap(), 0.001);
        let decisions = card("openai-decisions", "gpt-6-luna");
        assert_rates(
            decisions.rates_for(300_000, &PriceContext::new()),
            [0.20, 0.02, 0.0, 0.25, 0.50],
            "decisions long",
        );
    }

    #[test]
    fn gpt_live_bills_active_and_standby_minutes() {
        let catalog = PricingCatalog::standard();
        let mut usage = ModalityUsage::default();
        usage.duration_active_ms = 90_500;
        usage.duration_standby_ms = 45_000;
        for model in ["gpt-live-1.2", "gpt-live-1.1", "gpt-live-1"] {
            let receipt = Receipt::new(model, "sha256:00")
                .with_provider("openai-live")
                .with_usage(usage.clone());
            // 90.5 s × $0.05/min + 45 s × $0.02/min, billed per second without rounding.
            assert_eq!(catalog.receipt_cost_micro_usd(&receipt), Some(90_417), "{model}");
        }
        // The published worked example: a two-minute active call with one minute of video
        // costs $0.12 on gpt-live-1.2; 1.1 takes no video, so its card has no video price.
        let mut video = ModalityUsage::default();
        video.duration_active_ms = 120_000;
        video.duration_video_ms = 60_000;
        let priced = |model: &str| {
            let receipt = Receipt::new(model, "sha256:00")
                .with_provider("openai-live")
                .with_usage(video.clone());
            catalog.receipt_cost_micro_usd(&receipt)
        };
        assert_eq!(
            (priced("gpt-live-1.2"), priced("gpt-live-1.1")),
            (Some(120_000), Some(100_000))
        );
        // A session's length is not bounded by its request.
        let request = text_request("gpt-live-1.1", "hi");
        assert_eq!(
            catalog.max_cost_micro_usd(Some("openai-live"), "gpt-live-1.1", &request, None),
            None
        );
        // A token-priced model has no price for session time.
        let receipt =
            Receipt::new("gpt-6.3-astra", "sha256:00").with_provider("openai").with_usage(usage);
        assert_eq!(catalog.receipt_cost_micro_usd(&receipt), None);
    }

    #[test]
    fn gemini_4_tiers_and_the_2027_cache_writes() {
        let december = on(2026, 12, 18);
        let after = on(2027, 1, 12);
        for (model, served, at, expected) in [
            ("gemini-4-carbon", PriceTier::Standard, december, [4.0, 0.20, 20.0, 4.0, 4.0]),
            ("gemini-4-carbon", PriceTier::Priority, december, [7.2, 0.36, 36.0, 7.2, 7.2]),
            ("gemini-4-carbon", PriceTier::Batch, december, [2.0, 0.10, 10.0, 2.0, 2.0]),
            ("gemini-4-carbon", PriceTier::Flex, december, [2.0, 0.10, 10.0, 2.0, 2.0]),
            ("gemini-4-carbon", PriceTier::Standard, after, [4.0, 0.20, 20.0, 5.0, 5.0]),
            ("gemini-4-neon", PriceTier::Batch, december, [1.5, 0.075, 7.5, 1.5, 1.5]),
            ("gemini-4-hydrogen", PriceTier::Batch, december, [0.75, 0.0375, 3.75, 0.75, 0.75]),
            ("gemini-4-hydrogen", PriceTier::Standard, after, [1.5, 0.075, 7.5, 1.875, 1.875]),
            ("gemini-4-argon", PriceTier::Standard, december, [4.0, 0.20, 20.0, 4.0, 4.0]),
        ] {
            let what = format!("{model} {served:?} {at}");
            assert_rates(
                card("gemini", model).rates_for(1_000, &tier(served, at)),
                expected,
                &what,
            );
        }
        assert!(
            card("gemini", "gemini-4-carbon")
                .rates_for(1, &tier(PriceTier::Ultrafast, december))
                .is_none()
        );
    }

    /// The published Gemini Helium rates (<https://aistudio.google.com/docs/pricing>,
    /// 2026-12-19): one band, priority 1.8×, batch and flex 0.5×, and no cache-write charge
    /// from 2027-01-12, which the page states for Gemini 4 without naming Helium.
    #[test]
    fn gemini_helium_tiers_match_the_published_table() {
        let december = on(2026, 12, 19);
        let after = on(2027, 1, 12);
        let helium = card("gemini", "models/gemini-helium");
        for (served, at, expected) in [
            (PriceTier::Standard, december, [1.50, 0.075, 7.50, 1.50, 1.50]),
            (PriceTier::Standard, after, [1.50, 0.075, 7.50, 1.50, 1.50]),
            (PriceTier::Priority, december, [2.70, 0.135, 13.50, 2.70, 2.70]),
            (PriceTier::Batch, december, [0.75, 0.0375, 3.75, 0.75, 0.75]),
            (PriceTier::Flex, december, [0.75, 0.0375, 3.75, 0.75, 0.75]),
        ] {
            let what = format!("gemini-helium {served:?} {at}");
            assert_rates(helium.rates_for(1_000, &tier(served, at)), expected, &what);
        }
        // No long-context band: a 1M-token prompt pays the same rates.
        assert_rates(
            helium.rates_for(1_000_000, &tier(PriceTier::Standard, december)),
            [1.50, 0.075, 7.50, 1.50, 1.50],
            "gemini-helium long prompt",
        );
        assert!(helium.rates_for(1, &tier(PriceTier::Ultrafast, december)).is_none());
        let catalog = PricingCatalog::standard();
        let price = catalog.lookup(Some("gemini"), "gemini-helium").expect("Helium is priced");
        assert_eq!(
            (price.max_output_tokens, catalog.context_window(Some("gemini"), "gemini-helium")),
            (Some(65_536), Some(1_048_576))
        );
        assert_eq!(price, helium.standard());
    }

    #[test]
    fn claude_fast_mode_and_batches() {
        let now = on(2026, 12, 18);
        for (model, served, expected) in [
            ("claude-opus-5-5", "fast", [8.0, 0.40, 40.0, 10.0, 16.0]),
            ("claude-fable-5-2", "fast", [16.0, 0.40, 80.0, 20.0, 32.0]),
            ("claude-opus-5-5", "batch", [2.0, 0.10, 10.0, 2.5, 4.0]),
            ("claude-sonnet-5-5", "batch", [1.0, 0.05, 5.0, 1.25, 2.0]),
            ("claude-haiku-5-5", "batch", [0.05, 0.005, 0.25, 0.0625, 0.10]),
            ("claude-fable-5-2", "batch", [4.0, 0.10, 20.0, 5.0, 8.0]),
        ] {
            let context = PriceContext::new().with_served_tier(served).priced_at(now);
            assert_rates(card("anthropic", model).rates_for(1_000, &context), expected, model);
        }
        let fast = PriceContext::new().with_served_tier("fast").priced_at(now);
        assert!(card("anthropic", "claude-sonnet-5-5").rates_for(1, &fast).is_none());
        // Bedrock bills Anthropic's list price, cards included.
        assert_eq!(card("bedrock", "claude-opus-5-5").model(), "claude-opus-5-5");
    }

    #[test]
    fn rate_cards_resolve_snapshots_and_restricted_providers() {
        let catalog = PricingCatalog::standard();
        assert_eq!(card("openai", "gpt-6.3-astra-2026-12-11").model(), "gpt-6.3-astra");
        assert_eq!(card("azure-openai", "gpt-6.2-sol").model(), "gpt-6.2-sol");
        assert!(catalog.rate_card(Some("groq"), "gpt-6.3-astra").is_none());
        assert!(catalog.rate_card(Some("openai"), "gpt-6.3-astra-pro").is_none());
        // gpt-live-1 is not a dated alias of gpt-live-1.1, nor the reverse.
        assert_eq!(card("openai-live", "gpt-live-1").model(), "gpt-live-1");
        // The Decisions card prices only its endpoint; elsewhere the general card applies.
        assert_eq!(card("openai-decisions", "gpt-6-luna").provider(), Some("openai-decisions"));
        assert_eq!(card("openai", "gpt-6-luna").provider(), None);
        assert_eq!(catalog.rate_card(None, "gpt-6-luna").map(RateCard::provider), Some(None));
        // Every unrestricted token card's standard tier is the model's standard price.
        for card in catalog.rate_cards() {
            if card.provider().is_some() || card.duration_rates().is_some() {
                continue;
            }
            if let Some(price) = catalog.lookup(None, card.model()) {
                assert_eq!(price, card.standard(), "{}", card.model());
            }
        }
        // A served tier from the dated snapshot prices at that tier: 100K × $16.
        let usage = usage(100_000, 0);
        let fast = PriceContext::new().with_served_tier("priority");
        let cost = catalog.cost_usd_with(Some("openai"), "gpt-6.3-astra-2026-12-11", &usage, &fast);
        assert!((cost.unwrap() - 1.6).abs() < 1e-9);
    }

    #[test]
    fn with_price_keeps_a_card_in_step_and_with_rate_card_replaces() {
        let rates = |input| ModelRates::new(input, input * 4.0);
        let price = |input| ModelPrice::new(PriceVendor::OpenAI, "m", rates(input));
        let catalog = PricingCatalog::new("t")
            .with_rate_card(RateCard::new(price(1.0)).with_tier(PriceTier::Batch, 0.5))
            .with_rate_card(RateCard::new(price(1.0)).with_tier(PriceTier::Batch, 0.25))
            .with_rate_card(RateCard::new(price(9.0)).for_provider("p"))
            .with_price(price(2.0));
        assert_eq!(catalog.rate_cards().len(), 2);
        let batch = PriceContext::new().with_tier(PriceTier::Batch);
        let usage = usage(1_000_000, 0);
        assert_eq!(catalog.cost_usd_with(Some("openai"), "m", &usage, &batch), Some(0.5));
        // The restricted card keeps its own standard tier.
        assert_eq!(catalog.cost_usd_with(Some("p"), "m", &usage, &PriceContext::new()), Some(9.0));
    }

    #[test]
    fn cost_caps_bound_every_current_generation_model() {
        let catalog = PricingCatalog::standard();
        let request = text_request("m", &"word ".repeat(1_000));
        for (provider, model) in [
            ("openai", "gpt-6.3-astra"),
            ("openai", "gpt-6.3-astra-2026-12-11"),
            ("openai-responses", "gpt-6.2-astra"),
            ("openai", "gpt-6.2-sol"),
            ("openai", "gpt-6-astra"),
            ("openai", "gpt-6.1-sol"),
            ("openai", "gpt-6.1-terra"),
            ("openai", "gpt-6-sol"),
            ("openai", "gpt-6-luna"),
            ("openai", "gpt-6-cyber"),
            ("openai-decisions", "gpt-6-luna"),
            ("gemini-decisions", "gemini-decision-1"),
            ("gemini-decisions", "gemini-decision-2"),
            ("gemini", "gemini-helium"),
            ("gemini", "gemini-4-hydrogen"),
            ("gemini", "gemini-4-neon"),
            ("gemini", "gemini-4-carbon"),
            ("anthropic", "claude-fable-5-2"),
            ("anthropic", "claude-opus-5-5"),
            ("anthropic", "claude-sonnet-5-5"),
            ("anthropic", "claude-haiku-5-5"),
            ("deepseek", "deepseek-flash"),
            ("deepseek", "deepseek-v4-pro"),
            ("deepseek", "deepseek-v4-flash-vision-exp"),
        ] {
            let bound = catalog.max_cost_micro_usd(Some(provider), model, &request, None);
            assert!(bound.is_some_and(|bound| bound > 1), "{provider}/{model} is unbounded");
        }
        assert_eq!(
            price("deepseek", "deepseek-v4-flash-vision-exp").rates,
            price("deepseek", "deepseek-flash").rates
        );
    }

    #[test]
    fn the_cost_bound_is_taken_at_the_requested_tier() {
        let catalog = PricingCatalog::standard();
        let with_tier = |namespace: &str, tier: &str| {
            let mut request = text_request("gpt-6.3-astra", &"word ".repeat(1_000));
            let mut extensions = serde_json::Map::new();
            extensions.insert(namespace.to_string(), serde_json::json!({ "service_tier": tier }));
            request.config = Some(adk_core::GenerateContentConfig {
                extensions,
                max_output_tokens: Some(1_000),
                ..Default::default()
            });
            request
        };
        let bound = |request: &LlmRequest| {
            catalog.max_cost_micro_usd(Some("openai"), "gpt-6.3-astra", request, Some(1_000))
        };
        let standard = bound(&with_tier("openai", "default")).unwrap();
        let priority = bound(&with_tier("openai", "priority")).unwrap();
        let batch = bound(&with_tier("adk", "batch")).unwrap();
        assert_eq!(bound(&with_tier("openai", "auto")), Some(standard));
        assert!(priority.abs_diff(2 * standard) <= 2, "{priority} vs {standard}");
        assert!(batch.abs_diff(standard / 2) <= 2, "{batch} vs {standard}");
        // A tier 6.3 does not offer cannot be bounded.
        assert_eq!(bound(&with_tier("openai", "flex")), None);
        // Output on a decision endpoint is free, so no output cap is needed.
        let request = text_request("gemini-decision-2", "is this spam?");
        assert!(
            catalog
                .max_cost_micro_usd(Some("gemini-decisions"), "gemini-decision-2", &request, None)
                .is_some()
        );
        // gpt-4.1 has no rate card: a priority request cannot be bounded at the standard rate,
        // and a discount tier is bounded by it.
        let cardless = |namespace: &str, tier: &str| {
            let mut request = with_tier(namespace, tier);
            request.model = "gpt-4.1".to_string();
            catalog.max_cost_micro_usd(Some("openai"), "gpt-4.1", &request, Some(1_000))
        };
        assert_eq!(cardless("openai", "priority"), None);
        assert_eq!(cardless("adk", "ultrafast"), None);
        assert_eq!(cardless("openai", "flex"), cardless("openai", "default"));
        assert!(cardless("openai", "default").is_some());
    }

    #[test]
    fn an_unrecognised_or_unpriced_served_tier_leaves_the_call_unpriced() {
        let catalog = PricingCatalog::standard();
        let usage = UsageMetadata {
            prompt_token_count: 100_000,
            candidates_token_count: 10_000,
            ..Default::default()
        };
        let cost = |model: &str, served: &str| {
            catalog.cost_usd_with(
                Some("openai"),
                model,
                &usage,
                &PriceContext::new().with_served_tier(served),
            )
        };
        assert!(cost("gpt-6.3-astra", "default").is_some());
        // OpenAI's legacy `scale` is on no card, so it is not priced as standard.
        assert_eq!(cost("gpt-6.3-astra", "scale"), None);
        // gpt-4.1 has no card, so only its standard tier is priced.
        assert_eq!(cost("gpt-4.1", "priority"), None);
        let receipt = Receipt::new("gpt-6.3-astra", "sha256:00")
            .with_provider("openai")
            .with_tier_served("scale")
            .with_usage(ModalityUsage::from(&usage));
        assert_eq!(catalog.receipt_cost_micro_usd(&receipt), None);
    }

    #[test]
    fn the_cost_of_a_response_is_left_unset_for_a_tier_the_catalog_does_not_price() {
        let response = |model: &str, tier: &str| {
            let mut response = adk_core::LlmResponse {
                usage_metadata: Some(UsageMetadata {
                    prompt_token_count: 100_000,
                    candidates_token_count: 10_000,
                    ..Default::default()
                }),
                provider_metadata: Some(serde_json::json!({"openai": {"service_tier": tier}})),
                ..Default::default()
            };
            crate::usage_tracking::attribute_and_price(&mut response, "openai", model);
            response.usage_metadata.and_then(|usage| usage.cost)
        };
        assert!(response("gpt-4.1", "default").is_some());
        assert_eq!(response("gpt-4.1", "priority"), None);
        assert_eq!(response("gpt-6.3-astra", "scale"), None);
        let standard = response("gpt-6.3-astra", "default").unwrap();
        let priority = response("gpt-6.3-astra", "priority").unwrap();
        assert!((priority - 2.0 * standard).abs() < 1e-9, "{priority} vs {standard}");
    }

    #[test]
    fn gemini_flash_cards_price_flex_and_leave_priority_and_batch_unpriced() {
        let catalog = PricingCatalog::standard();
        let usage = UsageMetadata {
            prompt_token_count: 1_000_000,
            candidates_token_count: 100_000,
            ..Default::default()
        };
        let at = DateTime::parse_from_rfc3339("2026-12-20T12:00:00Z").unwrap().to_utc();
        for model in ["gemini-3.8-flash", "gemini-3.6-flash", "gemini-3.5-flash-lite"] {
            let cost = |tier: PriceTier| {
                catalog.cost_usd_with(
                    Some("gemini"),
                    model,
                    &usage,
                    &PriceContext::new().with_tier(tier).priced_at(at),
                )
            };
            let standard = cost(PriceTier::Standard).unwrap();
            assert!((cost(PriceTier::Flex).unwrap() - standard / 2.0).abs() < 1e-9, "{model}");
            assert_eq!(
                (cost(PriceTier::Priority), cost(PriceTier::Batch)),
                (None, None),
                "{model}"
            );
        }
    }

    #[test]
    fn claude_us_inference_is_priced_at_the_regional_uplift() {
        let catalog = PricingCatalog::standard();
        let usage = UsageMetadata {
            prompt_token_count: 1_000_000,
            candidates_token_count: 100_000,
            ..Default::default()
        };
        for model in
            ["claude-opus-5-5", "claude-fable-5-2", "claude-sonnet-5-5", "claude-haiku-5-5"]
        {
            let cost = |context: PriceContext| {
                catalog.cost_usd_with(Some("anthropic"), model, &usage, &context).unwrap()
            };
            let standard = cost(PriceContext::new());
            let us = cost(PriceContext::new().with_regional_processing());
            assert!((us - standard * 1.1).abs() < 1e-9, "{model}: {us} vs {standard}");
        }
    }
}
