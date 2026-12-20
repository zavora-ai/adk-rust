//! Token usage of a live interaction and its price.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::wire::{ModalityTokens, WireUsage};

/// An interaction's running token totals, as its `interaction.status_update` and terminal
/// frames report them, split by modality.
///
/// Thought tokens are counted apart from `output_total`, as the service reports them, and are
/// billed at the text output rate.
///
/// # Example
///
/// ```rust
/// use adk_realtime::gemini::interactions::InteractionUsage;
///
/// let earlier = InteractionUsage { input_text: 100, output_audio: 40, ..Default::default() };
/// let later = InteractionUsage { input_text: 250, output_audio: 90, ..Default::default() };
/// assert_eq!(later.saturating_sub(&earlier).output_audio, 50);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct InteractionUsage {
    /// Input text tokens.
    pub input_text: u64,
    /// Input audio tokens.
    pub input_audio: u64,
    /// Input image, video and other media tokens.
    pub input_media: u64,
    /// Every input token, those the modalities above do not account for included.
    pub input_total: u64,
    /// Cached input text tokens, part of `input_text`.
    pub cached_text: u64,
    /// Cached input audio tokens, part of `input_audio`.
    pub cached_audio: u64,
    /// Cached input media tokens, part of `input_media`.
    pub cached_media: u64,
    /// Every cached input token.
    pub cached_total: u64,
    /// Output text tokens.
    pub output_text: u64,
    /// Output audio tokens.
    pub output_audio: u64,
    /// Every output token except thought tokens.
    pub output_total: u64,
    /// Thought tokens.
    pub thought: u64,
}

fn sum_by(entries: &[ModalityTokens], wanted: &dyn Fn(&str) -> bool) -> u64 {
    entries
        .iter()
        .filter(|entry| wanted(&entry.modality.to_ascii_lowercase()))
        .fold(0u64, |sum, entry| sum.saturating_add(entry.tokens))
}

fn split(entries: &[ModalityTokens]) -> (u64, u64, u64) {
    let text = sum_by(entries, &|m| m == "text");
    let audio = sum_by(entries, &|m| m == "audio");
    let media = sum_by(entries, &|m| m != "text" && m != "audio");
    (text, audio, media)
}

impl InteractionUsage {
    pub(crate) fn from_wire(wire: &WireUsage) -> Self {
        let (input_text, input_audio, input_media) = split(&wire.input_tokens_by_modality);
        let (cached_text, cached_audio, cached_media) = split(&wire.cached_tokens_by_modality);
        let (output_text, output_audio, output_media) = split(&wire.output_tokens_by_modality);
        let input_sum = input_text.saturating_add(input_audio).saturating_add(input_media);
        let cached_sum = cached_text.saturating_add(cached_audio).saturating_add(cached_media);
        let output_sum = output_text.saturating_add(output_audio).saturating_add(output_media);
        Self {
            input_text,
            input_audio,
            input_media,
            input_total: wire.total_input_tokens.unwrap_or(0).max(input_sum),
            cached_text,
            cached_audio,
            cached_media,
            cached_total: wire.total_cached_tokens.unwrap_or(0).max(cached_sum),
            output_text,
            output_audio,
            output_total: wire.total_output_tokens.unwrap_or(0).max(output_sum),
            thought: wire.total_thought_tokens.unwrap_or(0),
        }
    }

    /// Each count less `earlier`'s, never below zero.
    #[must_use]
    pub fn saturating_sub(&self, earlier: &Self) -> Self {
        Self {
            input_text: self.input_text.saturating_sub(earlier.input_text),
            input_audio: self.input_audio.saturating_sub(earlier.input_audio),
            input_media: self.input_media.saturating_sub(earlier.input_media),
            input_total: self.input_total.saturating_sub(earlier.input_total),
            cached_text: self.cached_text.saturating_sub(earlier.cached_text),
            cached_audio: self.cached_audio.saturating_sub(earlier.cached_audio),
            cached_media: self.cached_media.saturating_sub(earlier.cached_media),
            cached_total: self.cached_total.saturating_sub(earlier.cached_total),
            output_text: self.output_text.saturating_sub(earlier.output_text),
            output_audio: self.output_audio.saturating_sub(earlier.output_audio),
            output_total: self.output_total.saturating_sub(earlier.output_total),
            thought: self.thought.saturating_sub(earlier.thought),
        }
    }

    /// Each count, the larger of the two: running totals never go back.
    #[must_use]
    pub fn max(&self, other: &Self) -> Self {
        Self {
            input_text: self.input_text.max(other.input_text),
            input_audio: self.input_audio.max(other.input_audio),
            input_media: self.input_media.max(other.input_media),
            input_total: self.input_total.max(other.input_total),
            cached_text: self.cached_text.max(other.cached_text),
            cached_audio: self.cached_audio.max(other.cached_audio),
            cached_media: self.cached_media.max(other.cached_media),
            cached_total: self.cached_total.max(other.cached_total),
            output_text: self.output_text.max(other.output_text),
            output_audio: self.output_audio.max(other.output_audio),
            output_total: self.output_total.max(other.output_total),
            thought: self.thought.max(other.thought),
        }
    }

    /// Each count added to `other`'s.
    #[must_use]
    pub fn saturating_add(&self, other: &Self) -> Self {
        Self {
            input_text: self.input_text.saturating_add(other.input_text),
            input_audio: self.input_audio.saturating_add(other.input_audio),
            input_media: self.input_media.saturating_add(other.input_media),
            input_total: self.input_total.saturating_add(other.input_total),
            cached_text: self.cached_text.saturating_add(other.cached_text),
            cached_audio: self.cached_audio.saturating_add(other.cached_audio),
            cached_media: self.cached_media.saturating_add(other.cached_media),
            cached_total: self.cached_total.saturating_add(other.cached_total),
            output_text: self.output_text.saturating_add(other.output_text),
            output_audio: self.output_audio.saturating_add(other.output_audio),
            output_total: self.output_total.saturating_add(other.output_total),
            thought: self.thought.saturating_add(other.thought),
        }
    }

    /// `true` when no token is counted.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Every token the interaction billed: input, output and thought.
    pub fn total_tokens(&self) -> u64 {
        self.input_total.saturating_add(self.output_total).saturating_add(self.thought)
    }

    /// The usage as Gemini's `usageMetadata`, which
    /// [`RealtimeUsage::from_response`](crate::metering::RealtimeUsage::from_response) reads.
    /// Thought tokens count as text output.
    pub(crate) fn usage_metadata(&self) -> Value {
        let count = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
        let mut prompt = vec![
            json!({"modality": "TEXT", "tokenCount": count(self.input_text)}),
            json!({"modality": "AUDIO", "tokenCount": count(self.input_audio)}),
        ];
        if self.input_media > 0 {
            prompt.push(json!({"modality": "IMAGE", "tokenCount": count(self.input_media)}));
        }
        json!({
            "promptTokenCount": count(self.input_total),
            "responseTokenCount": count(self.output_total.saturating_add(self.thought)),
            "totalTokenCount": count(self.total_tokens()),
            "cachedContentTokenCount": count(self.cached_total),
            "thoughtsTokenCount": count(self.thought),
            "promptTokensDetails": prompt,
            "responseTokensDetails": [
                {"modality": "TEXT", "tokenCount": count(self.output_text.saturating_add(self.thought))},
                {"modality": "AUDIO", "tokenCount": count(self.output_audio)},
            ],
        })
    }
}

/// Prices of a live interaction's tokens, in micro-USD per million tokens of each kind.
///
/// Tokens a report does not attribute to a modality are priced at the highest rate of their
/// side, so a missing breakdown never prices usage below what it could have cost.
///
/// # Example
///
/// ```rust
/// use adk_realtime::gemini::interactions::{InteractionUsage, InteractionsPricing};
///
/// let pricing = InteractionsPricing::gemini_live_1();
/// let usage = InteractionUsage {
///     input_text: 1_000_000,
///     input_total: 1_000_000,
///     output_audio: 1_000_000,
///     output_total: 1_000_000,
///     ..Default::default()
/// };
/// // $0.75 of text input and $12.00 of audio output.
/// assert_eq!(pricing.cost_micro_usd(&usage), 12_750_000);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct InteractionsPricing {
    /// Uncached input text.
    pub input_text_micro_usd_per_million: u64,
    /// Uncached input audio.
    pub input_audio_micro_usd_per_million: u64,
    /// Uncached input images and video.
    pub input_media_micro_usd_per_million: u64,
    /// Cached input text.
    pub cached_text_micro_usd_per_million: u64,
    /// Cached input audio.
    pub cached_audio_micro_usd_per_million: u64,
    /// Cached input images and video.
    pub cached_media_micro_usd_per_million: u64,
    /// Output text, and thought tokens.
    pub output_text_micro_usd_per_million: u64,
    /// Output audio.
    pub output_audio_micro_usd_per_million: u64,
}

impl InteractionsPricing {
    /// Prices for text and audio, with images and video at the audio input rate and no cache
    /// discount. Refine them with [`with_media_input`](Self::with_media_input) and
    /// [`with_cached`](Self::with_cached).
    pub fn per_million(
        input_text: u64,
        input_audio: u64,
        output_text: u64,
        output_audio: u64,
    ) -> Self {
        Self {
            input_text_micro_usd_per_million: input_text,
            input_audio_micro_usd_per_million: input_audio,
            input_media_micro_usd_per_million: input_audio,
            cached_text_micro_usd_per_million: input_text,
            cached_audio_micro_usd_per_million: input_audio,
            cached_media_micro_usd_per_million: input_audio,
            output_text_micro_usd_per_million: output_text,
            output_audio_micro_usd_per_million: output_audio,
        }
    }

    /// Sets the uncached image and video input rate.
    #[must_use]
    pub fn with_media_input(mut self, micro_usd_per_million: u64) -> Self {
        self.input_media_micro_usd_per_million = micro_usd_per_million;
        self
    }

    /// Sets the cached input rates of text, audio, and images and video.
    #[must_use]
    pub fn with_cached(mut self, text: u64, audio: u64, media: u64) -> Self {
        self.cached_text_micro_usd_per_million = text;
        self.cached_audio_micro_usd_per_million = audio;
        self.cached_media_micro_usd_per_million = media;
        self
    }

    /// `gemini-live-1`'s paid-tier prices (<https://aistudio.google.com/docs/pricing#gemini-live-1>,
    /// read 2026-12-20), per million tokens: input $0.75 text, $3.00 audio, $1.00 images and
    /// video; cached input $0.0375 text, $0.15 audio, $0.05 images and video; output $4.50
    /// text, $12.00 audio. The free tier is not billed.
    pub fn gemini_live_1() -> Self {
        Self::per_million(750_000, 3_000_000, 4_500_000, 12_000_000)
            .with_media_input(1_000_000)
            .with_cached(37_500, 150_000, 50_000)
    }

    /// The published prices of `model` (with or without `models/`), or `None` for a model this
    /// version has no prices for.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::gemini::interactions::InteractionsPricing;
    ///
    /// assert_eq!(
    ///     InteractionsPricing::for_model("models/gemini-live-1"),
    ///     Some(InteractionsPricing::gemini_live_1())
    /// );
    /// assert_eq!(InteractionsPricing::for_model("gemini-live-duplex-1"), None);
    /// ```
    pub fn for_model(model: &str) -> Option<Self> {
        match model.strip_prefix("models/").unwrap_or(model) {
            "gemini-live-1" => Some(Self::gemini_live_1()),
            _ => None,
        }
    }

    fn max_input(&self) -> u64 {
        self.input_text_micro_usd_per_million
            .max(self.input_audio_micro_usd_per_million)
            .max(self.input_media_micro_usd_per_million)
    }

    fn max_cached(&self) -> u64 {
        self.cached_text_micro_usd_per_million
            .max(self.cached_audio_micro_usd_per_million)
            .max(self.cached_media_micro_usd_per_million)
    }

    /// The highest rate any token can be billed at.
    pub(crate) fn max_rate(&self) -> u64 {
        self.max_input()
            .max(self.max_cached())
            .max(self.output_text_micro_usd_per_million)
            .max(self.output_audio_micro_usd_per_million)
    }

    /// The cost of `usage` in micro-USD, rounded up once.
    pub fn cost_micro_usd(&self, usage: &InteractionUsage) -> u64 {
        let mut total: u128 = 0;
        let mut add = |tokens: u64, rate: u64| total += u128::from(tokens) * u128::from(rate);
        let modalities = [
            (
                usage.input_text,
                usage.cached_text,
                self.input_text_micro_usd_per_million,
                self.cached_text_micro_usd_per_million,
            ),
            (
                usage.input_audio,
                usage.cached_audio,
                self.input_audio_micro_usd_per_million,
                self.cached_audio_micro_usd_per_million,
            ),
            (
                usage.input_media,
                usage.cached_media,
                self.input_media_micro_usd_per_million,
                self.cached_media_micro_usd_per_million,
            ),
        ];
        for (input, cached, input_rate, cached_rate) in modalities {
            let cached = cached.min(input);
            add(input - cached, input_rate);
            add(cached, cached_rate);
        }
        let attributed =
            usage.input_text.saturating_add(usage.input_audio).saturating_add(usage.input_media);
        let attributed_cached =
            usage.cached_text.saturating_add(usage.cached_audio).saturating_add(usage.cached_media);
        let other = usage.input_total.saturating_sub(attributed);
        let other_cached = usage.cached_total.saturating_sub(attributed_cached).min(other);
        add(other - other_cached, self.max_input());
        add(other_cached, self.max_cached());
        let output_attributed = usage.output_text.saturating_add(usage.output_audio);
        add(
            usage.output_text.saturating_add(usage.thought),
            self.output_text_micro_usd_per_million,
        );
        add(usage.output_audio, self.output_audio_micro_usd_per_million);
        add(
            usage.output_total.saturating_sub(output_attributed),
            self.output_text_micro_usd_per_million.max(self.output_audio_micro_usd_per_million),
        );
        u64::try_from(total.div_ceil(1_000_000)).unwrap_or(u64::MAX)
    }

    /// The cost of `usage` in USD.
    pub fn cost_usd(&self, usage: &InteractionUsage) -> f64 {
        self.cost_micro_usd(usage) as f64 / 1_000_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(value: serde_json::Value) -> WireUsage {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_report_splits_by_modality() {
        let usage = InteractionUsage::from_wire(&wire(json!({
            "total_tokens": 959, "total_input_tokens": 545,
            "input_tokens_by_modality": [{"modality": "text", "tokens": 474}, {"modality": "audio", "tokens": 71}],
            "total_output_tokens": 121,
            "output_tokens_by_modality": [{"modality": "text", "tokens": 12}, {"modality": "audio", "tokens": 109}],
            "total_thought_tokens": 293
        })));
        assert_eq!(
            usage,
            InteractionUsage {
                input_text: 474,
                input_audio: 71,
                input_total: 545,
                output_text: 12,
                output_audio: 109,
                output_total: 121,
                thought: 293,
                ..Default::default()
            }
        );
        assert_eq!(usage.total_tokens(), 959);
    }

    #[test]
    fn the_live_report_prices_at_the_published_rates() {
        let usage = InteractionUsage {
            input_text: 474,
            input_audio: 71,
            input_total: 545,
            output_text: 12,
            output_audio: 109,
            output_total: 121,
            thought: 293,
            ..Default::default()
        };
        // 474 × 0.75 + 71 × 3.00 + (12 + 293) × 4.50 + 109 × 12.00 = 3,249 micro-USD.
        assert_eq!(InteractionsPricing::gemini_live_1().cost_micro_usd(&usage), 3_249);
    }

    #[test]
    fn unattributed_tokens_price_at_the_highest_rate_of_their_side() {
        let usage = InteractionUsage {
            input_total: 1_000_000,
            output_total: 1_000_000,
            ..Default::default()
        };
        assert_eq!(InteractionsPricing::gemini_live_1().cost_micro_usd(&usage), 15_000_000);
    }

    #[test]
    fn cached_tokens_take_the_cached_rate() {
        let usage = InteractionUsage {
            input_audio: 1_000_000,
            cached_audio: 1_000_000,
            input_total: 1_000_000,
            cached_total: 1_000_000,
            ..Default::default()
        };
        assert_eq!(InteractionsPricing::gemini_live_1().cost_micro_usd(&usage), 150_000);
    }

    #[test]
    fn commits_as_differences_sum_to_the_cost_of_the_total() {
        let pricing = InteractionsPricing::gemini_live_1();
        let steps = [
            InteractionUsage {
                input_text: 128,
                input_total: 128,
                output_text: 12,
                output_total: 12,
                thought: 32,
                ..Default::default()
            },
            InteractionUsage {
                input_text: 288,
                input_total: 288,
                output_text: 12,
                output_audio: 71,
                output_total: 83,
                thought: 261,
                ..Default::default()
            },
            InteractionUsage {
                input_text: 474,
                input_audio: 71,
                input_total: 545,
                output_text: 12,
                output_audio: 109,
                output_total: 121,
                thought: 293,
                ..Default::default()
            },
        ];
        let mut committed = 0;
        for total in steps {
            committed += pricing.cost_micro_usd(&total) - committed;
        }
        assert_eq!(committed, pricing.cost_micro_usd(&steps[2]));
    }

    #[test]
    fn usage_metadata_reads_back_as_realtime_usage() {
        let usage = InteractionUsage {
            input_text: 10,
            input_audio: 5,
            input_total: 15,
            output_audio: 7,
            output_total: 7,
            thought: 3,
            ..Default::default()
        };
        let read = crate::metering::RealtimeUsage::from_response(
            &json!({"usageMetadata": usage.usage_metadata()}),
        )
        .unwrap();
        assert_eq!((read.input_tokens, read.output_tokens, read.total_tokens), (15, 10, 25));
        assert_eq!(
            (read.input_audio_tokens, read.output_audio_tokens, read.output_text_tokens),
            (Some(5), Some(7), Some(3))
        );
    }
}
