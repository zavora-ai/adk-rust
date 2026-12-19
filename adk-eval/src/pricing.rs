//! Per-model pricing configuration for cost estimation.
//!
//! This module provides pricing tables used by the [`CostTracker`](crate::CostTracker)
//! to compute estimated dollar costs from token usage. Pricing is specified as
//! cost per 1,000 tokens for both input and output.
//!
//! # Example
//!
//! ```rust
//! use adk_eval::pricing::{ModelPricing, default_pricing};
//!
//! // Use built-in pricing for common models
//! let pricing = default_pricing();
//! assert!(!pricing.is_empty());
//!
//! // Create custom pricing for a specific model
//! let custom = ModelPricing {
//!     model_name: "my-custom-model".to_string(),
//!     input_cost_per_1k: 0.001,
//!     output_cost_per_1k: 0.002,
//! };
//! ```

use serde::{Deserialize, Serialize};

/// Per-model pricing configuration.
///
/// Defines the cost per 1,000 input and output tokens for a specific model.
/// Used by [`CostTracker`](crate::CostTracker) to compute estimated dollar
/// costs from token counts extracted during evaluation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelPricing {
    /// Model identifier (e.g., "gemini-3.8-flash", "gpt-6.1-sol")
    pub model_name: String,
    /// Cost per 1,000 input tokens in USD
    pub input_cost_per_1k: f64,
    /// Cost per 1,000 output tokens in USD
    pub output_cost_per_1k: f64,
}

impl ModelPricing {
    /// Create a new `ModelPricing` entry.
    ///
    /// # Arguments
    ///
    /// * `model_name` - Model identifier string
    /// * `input_cost_per_1k` - Cost per 1K input tokens (USD)
    /// * `output_cost_per_1k` - Cost per 1K output tokens (USD)
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_eval::pricing::ModelPricing;
    ///
    /// let pricing = ModelPricing::new("gpt-4o", 0.0025, 0.01);
    /// assert_eq!(pricing.model_name, "gpt-4o");
    /// ```
    pub fn new(
        model_name: impl Into<String>,
        input_cost_per_1k: f64,
        output_cost_per_1k: f64,
    ) -> Self {
        Self { model_name: model_name.into(), input_cost_per_1k, output_cost_per_1k }
    }
}

/// Returns default pricing tables for current LLM models.
///
/// The table is derived from [`adk_model::pricing::PricingCatalog::standard`], so it carries
/// the same standard-tier list prices the runtime meters with, converted to USD per 1,000
/// tokens. A model the [model catalog](adk_model::catalog::MODEL_CATALOG) marks retired is
/// left out, together with the undated alias of a retired dated snapshot.
///
/// Only text input and output are modelled, at the rates in force today (UTC), so a scheduled
/// change such as the end of an introductory price applies from its effective date.
/// Prompt-cache reads, batch and priority tiers, long-context tiers, audio and image rates,
/// session-priced models and DeepSeek's off-peak halving are not represented; use
/// `adk_model::pricing` for those.
///
/// # Example
///
/// ```rust
/// use adk_eval::pricing::default_pricing;
///
/// let pricing = default_pricing();
/// let flash = pricing.iter().find(|p| p.model_name == "gemini-3.8-flash");
/// assert!(flash.is_some());
/// ```
pub fn default_pricing() -> Vec<ModelPricing> {
    use adk_model::catalog::{MODEL_CATALOG, ModelLifecycle};
    use adk_model::pricing::PricingCatalog;

    // Anthropic retires `claude-opus-4-20250514` while the price is kept under the undated
    // `claude-opus-4` to bill old receipts.
    let retired = |model: &str| {
        MODEL_CATALOG.iter().any(|entry| {
            entry.lifecycle == ModelLifecycle::Retired
                && entry.model.strip_prefix(model).is_some_and(|rest| {
                    rest.is_empty()
                        || rest.strip_prefix('-').is_some_and(|date| {
                            date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit())
                        })
                })
        })
    };
    let today = chrono::Utc::now().date_naive();
    let mut pricing: Vec<ModelPricing> = Vec::new();
    for price in PricingCatalog::standard().prices() {
        if retired(price.model.as_str())
            || pricing.iter().any(|known| known.model_name == price.model)
        {
            continue;
        }
        let rates = price.rates_for(0, today);
        pricing.push(ModelPricing::new(
            price.model.as_str(),
            rates.input / 1000.0,
            rates.output / 1000.0,
        ));
    }
    pricing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_model_pricing_new() {
        let pricing = ModelPricing::new("test-model", 0.001, 0.002);
        assert_eq!(pricing.model_name, "test-model");
        assert_eq!(pricing.input_cost_per_1k, 0.001);
        assert_eq!(pricing.output_cost_per_1k, 0.002);
    }

    #[test]
    fn test_default_pricing_not_empty() {
        let pricing = default_pricing();
        assert!(!pricing.is_empty());
    }

    #[test]
    fn test_default_pricing_includes_gemini() {
        let pricing = default_pricing();
        let gemini = pricing.iter().find(|p| p.model_name == "gemini-3.8-flash");
        assert!(gemini.is_some());
        let gemini = gemini.unwrap();
        assert!(gemini.input_cost_per_1k > 0.0);
        assert!(gemini.output_cost_per_1k > 0.0);
    }

    /// <https://aistudio.google.com/docs/pricing#gemini-4-neon>: $3.00 input and $15.00
    /// output per million tokens; Carbon and Argon cost $2.00 and $10.00, or $4.00 and $20.00
    /// from 2026-12-01.
    #[test]
    fn test_default_pricing_prices_gemini_4() {
        let pricing = default_pricing();
        let rates = |model: &str| {
            pricing
                .iter()
                .find(|p| p.model_name == model)
                .map(|p| (p.input_cost_per_1k, p.output_cost_per_1k))
        };
        assert_eq!(rates("gemini-4-neon"), Some((0.003, 0.015)));
        let carbon = rates("gemini-4-carbon").expect("gemini-4-carbon is priced");
        let close =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-12 && (a.1 - b.1).abs() < 1e-12;
        assert!(close(carbon, (0.002, 0.01)) || close(carbon, (0.004, 0.02)), "{carbon:?}");
        assert_eq!(rates("gemini-4-argon"), Some(carbon));
    }

    /// The table is the runtime's price catalog at today's rates, per 1,000 tokens, so the two
    /// cannot drift apart.
    #[test]
    fn test_default_pricing_matches_the_model_pricing_catalog() {
        let catalog = adk_model::pricing::PricingCatalog::standard();
        let today = chrono::Utc::now().date_naive();
        let pricing = default_pricing();
        for model in &pricing {
            let price = catalog
                .prices()
                .iter()
                .find(|price| price.model == model.model_name)
                .unwrap_or_else(|| panic!("{} is not in the pricing catalog", model.model_name));
            let rates = price.rates_for(0, today);
            assert_eq!(
                (model.input_cost_per_1k, model.output_cost_per_1k),
                (rates.input / 1000.0, rates.output / 1000.0),
                "{}",
                model.model_name
            );
        }
        for model in ["gpt-6.3-astra", "gpt-6.2-sol", "claude-sonnet-5-5", "deepseek-flash"] {
            assert!(pricing.iter().any(|p| p.model_name == model), "{model} is missing");
        }
        let sonnet = pricing.iter().find(|p| p.model_name == "claude-sonnet-5-5").unwrap();
        assert_eq!((sonnet.input_cost_per_1k, sonnet.output_cost_per_1k), (0.002, 0.01));
    }

    #[test]
    fn test_default_pricing_includes_openai() {
        let pricing = default_pricing();
        let gpt = pricing.iter().find(|p| p.model_name == "gpt-5.6-terra");
        assert!(gpt.is_some());
        let gpt = gpt.unwrap();
        assert!(gpt.input_cost_per_1k > 0.0);
        assert!(gpt.output_cost_per_1k > 0.0);
    }

    #[test]
    fn test_default_pricing_includes_anthropic() {
        let pricing = default_pricing();
        let claude = pricing.iter().find(|p| p.model_name == "claude-sonnet-5");
        assert!(claude.is_some());
        let claude = claude.unwrap();
        assert!(claude.input_cost_per_1k > 0.0);
        assert!(claude.output_cost_per_1k > 0.0);
    }

    /// The table must not carry models the vendors have shut down, and must not
    /// duplicate a model ID.
    #[test]
    fn test_default_pricing_excludes_retired_models() {
        use adk_model::catalog::{MODEL_CATALOG, ModelLifecycle};

        let pricing = default_pricing();
        let retired_in_catalog = MODEL_CATALOG
            .iter()
            .filter(|entry| entry.lifecycle == ModelLifecycle::Retired)
            .map(|entry| entry.model);
        for retired in [
            "gemini-2.0-flash",
            "gemini-2.0-flash-lite",
            "gemini-3-pro-preview",
            "gemini-2.5-flash-preview-tts",
            "claude-3-opus",
            "claude-3-haiku",
            "claude-3.5-haiku",
            "claude-3-5-haiku",
            "claude-opus-4",
            "claude-sonnet-4",
            "claude-sonnet-4-5",
            "claude-sonnet-4-20250514",
            "deepseek-chat",
            "deepseek-reasoner",
            "gpt-4",
            "gpt-4-turbo",
            "gpt-3.5-turbo",
            "gpt-5",
            "gpt-5-mini",
            "gpt-5-nano",
            "gpt-5-pro",
            "o3",
            "gpt-4.1-nano",
            "o4-mini",
            "o3-mini",
            "o1",
        ]
        .into_iter()
        .chain(retired_in_catalog)
        {
            assert!(
                !pricing.iter().any(|p| p.model_name == retired),
                "{retired} is retired and must not be in the default table"
            );
        }
        // Deprecated models are still served, so they stay priced.
        for deprecated in ["gemini-4-argon", "gemini-2.5-flash", "gpt-4o", "deepseek-v4-flash"] {
            assert!(pricing.iter().any(|p| p.model_name == deprecated), "{deprecated}");
        }

        let mut names: Vec<&str> = pricing.iter().map(|p| p.model_name.as_str()).collect();
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count, "duplicate model IDs in default pricing");
    }

    #[test]
    fn test_default_pricing_all_positive_costs() {
        let pricing = default_pricing();
        for model in &pricing {
            assert!(
                model.input_cost_per_1k >= 0.0,
                "Model {} has negative input cost",
                model.model_name
            );
            assert!(
                model.output_cost_per_1k >= 0.0,
                "Model {} has negative output cost",
                model.model_name
            );
        }
    }

    #[test]
    fn test_model_pricing_serialization_roundtrip() {
        let pricing = ModelPricing::new("test-model", 0.001, 0.002);
        let json = serde_json::to_string(&pricing).unwrap();
        let deserialized: ModelPricing = serde_json::from_str(&json).unwrap();
        assert_eq!(pricing, deserialized);
    }

    #[test]
    fn test_default_pricing_unique_model_names() {
        let pricing = default_pricing();
        let mut names: Vec<&str> = pricing.iter().map(|p| p.model_name.as_str()).collect();
        let original_len = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), original_len, "Default pricing contains duplicate model names");
    }
}
