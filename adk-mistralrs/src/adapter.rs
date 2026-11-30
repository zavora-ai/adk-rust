//! Adapter model support for LoRA and X-LoRA fine-tuned models.
//!
//! This module provides support for loading and using LoRA (Low-Rank Adaptation)
//! and X-LoRA (eXtended LoRA) adapters with mistral.rs models.
//!
//! ## LoRA Adapters
//!
//! LoRA adapters allow efficient fine-tuning by adding small trainable matrices
//! to the model's attention layers. This module supports:
//!
//! - Single adapter loading
//! - Multi-adapter loading (multiple LoRA adapters)
//! - Runtime adapter selection via request parameters
//!
//! ## X-LoRA Adapters
//!
//! X-LoRA extends LoRA with dynamic adapter mixing, allowing the model to
//! automatically blend multiple adapters based on the input context.
//!
//! ## Example
//!
//! ```rust,ignore
//! use adk_mistralrs::{MistralRsAdapterModel, AdapterConfig, MistralRsConfig, ModelSource};
//!
//! // Load a model with LoRA adapter
//! let config = MistralRsConfig::builder()
//!     .model_source(ModelSource::huggingface("meta-llama/Llama-2-7b-hf"))
//!     .adapter(AdapterConfig::lora("username/my-lora-adapter"))
//!     .build();
//!
//! let model = MistralRsAdapterModel::new(config).await?;
//!
//! // List available adapters
//! let adapters = model.available_adapters();
//!
//! // Swap to a different adapter at runtime
//! model.swap_adapter("another-adapter").await?;
//! ```

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use adk_core::{Llm, LlmRequest, LlmResponseStream};
use async_trait::async_trait;
use mistralrs::core::Ordering;
use mistralrs::{LoraModelBuilder, TextModelBuilder, XLoraModelBuilder};
use tokio::sync::RwLock;
use tracing::{debug, info, instrument};

use crate::chat;
use crate::config::{
    AdapterConfig, AdapterType, MistralRsConfig, ModelSource, apply_load_settings,
};
use crate::error::{MistralRsError, Result};

/// A mistral.rs model with LoRA or X-LoRA adapter support.
///
/// This struct wraps a mistral.rs model with adapter capabilities,
/// implementing the ADK `Llm` trait while providing additional
/// adapter management functionality.
///
/// # Features
///
/// - Load models with LoRA or X-LoRA adapters
/// - Hot-swap adapters at runtime
/// - Query available adapters
/// - Select adapters per-request
///
/// # Example
///
/// ```rust,ignore
/// use adk_mistralrs::{MistralRsAdapterModel, AdapterConfig, MistralRsConfig, ModelSource};
///
/// let config = MistralRsConfig::builder()
///     .model_source(ModelSource::huggingface("meta-llama/Llama-2-7b-hf"))
///     .adapter(AdapterConfig::lora("username/my-lora-adapter"))
///     .build();
///
/// let model = MistralRsAdapterModel::new(config).await?;
/// ```
pub struct MistralRsAdapterModel {
    /// The underlying mistral.rs model instance
    model: Arc<mistralrs::Model>,
    /// Model name for identification
    name: String,
    /// Configuration used to create this model
    config: MistralRsConfig,
    /// Currently active adapter name
    active_adapter: RwLock<Option<String>>,
    /// Set of available adapter names
    available_adapters: HashSet<String>,
}

impl MistralRsAdapterModel {
    /// Create a new adapter model from configuration.
    ///
    /// The configuration must include an adapter configuration. If no adapter
    /// is specified, use `MistralRsModel` instead.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration with adapter settings
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No adapter configuration is provided
    /// - The adapter files cannot be found
    /// - The model fails to load
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let config = MistralRsConfig::builder()
    ///     .model_source(ModelSource::huggingface("meta-llama/Llama-2-7b-hf"))
    ///     .adapter(AdapterConfig::lora("username/my-lora-adapter"))
    ///     .build();
    ///
    /// let model = MistralRsAdapterModel::new(config).await?;
    /// ```
    #[instrument(skip(config), fields(model_source = ?config.model_source))]
    pub async fn new(config: MistralRsConfig) -> Result<Self> {
        let adapter_config = config.adapter.as_ref().ok_or_else(|| {
            MistralRsError::invalid_config(
                "adapter",
                "Adapter configuration is required for MistralRsAdapterModel",
                "Use AdapterConfig::lora() or AdapterConfig::xlora() to configure an adapter",
            )
        })?;

        let model_id = config.model_source.id();
        if let ModelSource::Gguf(_) | ModelSource::HuggingFaceGguf { .. } = &config.model_source {
            return Err(MistralRsError::invalid_config(
                "model_source",
                "MistralRsAdapterModel loads safetensors base models, not GGUF",
                "Use a Hugging Face model ID or a local model directory as the base model",
            ));
        }

        info!(
            "Loading mistral.rs adapter model: {} with {} adapter",
            model_id, adapter_config.adapter_type
        );

        let settings = config.load_settings(false).await?;
        let mut text_builder =
            TextModelBuilder::new(model_id.clone()).with_dtype(config.dtype.model_dtype());
        if let Some(isq) = &config.isq {
            text_builder = text_builder.with_isq(isq.level.isq_type());
            debug!("ISQ quantization enabled: {:?}", isq.level);
        }
        let text_builder = apply_load_settings!(text_builder, settings, &config);

        // Build the model based on adapter type
        let (model, available_adapters) = match adapter_config.adapter_type {
            AdapterType::LoRA => {
                let adapter_ids = adapter_config.all_adapter_ids();
                debug!("Loading LoRA adapters: {:?}", adapter_ids);

                let lora_builder =
                    LoraModelBuilder::from_text_model_builder(text_builder, adapter_ids.clone());

                let model = lora_builder.build().await.map_err(|e| {
                    MistralRsError::adapter_load(
                        adapter_ids.join(", "),
                        format!("LoRA adapter loading failed: {}", e),
                    )
                })?;

                let adapters: HashSet<String> = adapter_ids.into_iter().collect();
                (model, adapters)
            }
            AdapterType::XLoRA => {
                let ordering_path = adapter_config.ordering.as_ref().ok_or_else(|| {
                    MistralRsError::invalid_config(
                        "ordering",
                        "X-LoRA requires an ordering file",
                        "Provide an ordering JSON file path with AdapterConfig::xlora()",
                    )
                })?;

                if !ordering_path.exists() {
                    return Err(MistralRsError::invalid_config(
                        "ordering",
                        format!("X-LoRA ordering file not found: {}", ordering_path.display()),
                        "Verify the ordering file path is correct",
                    ));
                }

                // Parse the ordering file to get adapter information
                let ordering = load_ordering_file(ordering_path)?;
                let adapter_names: HashSet<String> =
                    ordering.adapters.clone().unwrap_or_default().into_iter().collect();

                debug!("Loading X-LoRA model with ordering from: {:?}", ordering_path);

                let mut xlora_builder = XLoraModelBuilder::from_text_model_builder(
                    text_builder,
                    &adapter_config.adapter_source,
                    ordering,
                );

                if let Some(tgt_idx) = adapter_config.tgt_non_granular_index {
                    xlora_builder = xlora_builder.tgt_non_granular_index(tgt_idx);
                }

                let model = xlora_builder.build().await.map_err(|e| {
                    MistralRsError::adapter_load(
                        &adapter_config.adapter_source,
                        format!("X-LoRA model loading failed: {}", e),
                    )
                })?;

                (model, adapter_names)
            }
        };

        info!(
            "Adapter model loaded successfully: {} with {} adapter(s)",
            model_id,
            available_adapters.len()
        );

        let active_adapter = adapter_config.all_adapter_ids().first().cloned();

        Ok(Self {
            model: Arc::new(model),
            name: model_id,
            config,
            active_adapter: RwLock::new(active_adapter),
            available_adapters,
        })
    }

    /// Create a LoRA adapter model from HuggingFace model and adapter IDs.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace base model ID
    /// * `adapter_id` - HuggingFace LoRA adapter ID
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsAdapterModel::from_hf_lora(
    ///     "meta-llama/Llama-2-7b-hf",
    ///     "username/my-lora-adapter"
    /// ).await?;
    /// ```
    pub async fn from_hf_lora(model_id: &str, adapter_id: &str) -> Result<Self> {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface(model_id))
            .adapter(AdapterConfig::lora(adapter_id))
            .build();
        Self::new(config).await
    }

    /// Create a multi-adapter LoRA model from HuggingFace.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace base model ID
    /// * `adapter_ids` - List of HuggingFace LoRA adapter IDs
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsAdapterModel::from_hf_lora_multi(
    ///     "meta-llama/Llama-2-7b-hf",
    ///     vec!["adapter1", "adapter2"]
    /// ).await?;
    /// ```
    pub async fn from_hf_lora_multi(
        model_id: &str,
        adapter_ids: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self> {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface(model_id))
            .adapter(AdapterConfig::lora_multi(adapter_ids))
            .build();
        Self::new(config).await
    }

    /// Create an X-LoRA adapter model from HuggingFace.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace base model ID
    /// * `xlora_model_id` - HuggingFace X-LoRA model ID
    /// * `ordering_path` - Path to the ordering JSON file
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsAdapterModel::from_hf_xlora(
    ///     "meta-llama/Llama-2-7b-hf",
    ///     "username/my-xlora-model",
    ///     "ordering.json"
    /// ).await?;
    /// ```
    pub async fn from_hf_xlora(
        model_id: &str,
        xlora_model_id: &str,
        ordering_path: impl AsRef<Path>,
    ) -> Result<Self> {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface(model_id))
            .adapter(AdapterConfig::xlora(xlora_model_id, ordering_path.as_ref().to_path_buf()))
            .build();
        Self::new(config).await
    }

    /// Get the list of available adapter names.
    ///
    /// # Returns
    ///
    /// A vector of adapter names that can be used with `swap_adapter()`.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let adapters = model.available_adapters();
    /// println!("Available adapters: {:?}", adapters);
    /// ```
    pub fn available_adapters(&self) -> Vec<String> {
        self.available_adapters.iter().cloned().collect()
    }

    /// Get the currently active adapter name.
    ///
    /// # Returns
    ///
    /// The name of the currently active adapter, or `None` if no adapter is active.
    pub async fn active_adapter(&self) -> Option<String> {
        self.active_adapter.read().await.clone()
    }

    /// Swap to a different adapter at runtime.
    ///
    /// This allows changing which adapter is used for subsequent requests
    /// without reloading the model.
    ///
    /// # Arguments
    ///
    /// * `adapter_name` - Name of the adapter to activate
    ///
    /// # Errors
    ///
    /// Returns an error if the adapter name is not in the list of available adapters.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// model.swap_adapter("my-other-adapter").await?;
    /// ```
    pub async fn swap_adapter(&self, adapter_name: &str) -> Result<()> {
        if !self.available_adapters.contains(adapter_name) {
            return Err(MistralRsError::adapter_not_found(adapter_name, self.available_adapters()));
        }

        let mut active = self.active_adapter.write().await;
        *active = Some(adapter_name.to_string());
        debug!("Swapped to adapter: {}", adapter_name);
        Ok(())
    }

    /// Check if a specific adapter is available.
    ///
    /// # Arguments
    ///
    /// * `adapter_name` - Name of the adapter to check
    ///
    /// # Returns
    ///
    /// `true` if the adapter is available, `false` otherwise.
    pub fn has_adapter(&self, adapter_name: &str) -> bool {
        self.available_adapters.contains(adapter_name)
    }

    /// Get the model configuration.
    pub fn config(&self) -> &MistralRsConfig {
        &self.config
    }

    /// Get the adapter configuration.
    pub fn adapter_config(&self) -> Option<&AdapterConfig> {
        self.config.adapter.as_ref()
    }

    /// Check if this is an X-LoRA model.
    pub fn is_xlora(&self) -> bool {
        self.config.adapter.as_ref().map(|a| a.adapter_type == AdapterType::XLoRA).unwrap_or(false)
    }
}

#[async_trait]
impl Llm for MistralRsAdapterModel {
    // Local inference has no per-token price.
    fn max_cost_micro_usd(&self, _request: &adk_core::LlmRequest) -> Option<u64> {
        Some(0)
    }

    // mistral.rs runs the model in this process.
    fn data_locality(&self) -> adk_core::DataLocality {
        adk_core::DataLocality::InProcess
    }

    fn name(&self) -> &str {
        &self.name
    }

    #[instrument(name = "model.generate_content", skip(self, request), fields(model = %self.name))]
    async fn generate_content(
        &self,
        request: LlmRequest,
        stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        debug!("Generating content with {} messages", request.contents.len());
        let adapter = self.active_adapter.read().await.clone();
        let request = chat::chat_request(&request, &self.config, false, adapter)?;
        chat::generate(Arc::clone(&self.model), self.name.clone(), request, stream).await
    }
}

/// Load and parse an X-LoRA ordering file.
fn load_ordering_file(path: &Path) -> Result<Ordering> {
    let file = std::fs::File::open(path).map_err(|e| {
        MistralRsError::invalid_config(
            "ordering",
            format!("Failed to open ordering file '{}': {}", path.display(), e),
            "Verify the file exists and has read permissions",
        )
    })?;

    serde_json::from_reader(file).map_err(|e| {
        MistralRsError::invalid_config(
            "ordering",
            format!("Failed to parse ordering file '{}': {}", path.display(), e),
            "Verify the JSON format is correct. See mistral.rs documentation for ordering file schema.",
        )
    })
}

impl std::fmt::Debug for MistralRsAdapterModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MistralRsAdapterModel")
            .field("name", &self.name)
            .field("config", &self.config)
            .field("available_adapters", &self.available_adapters)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_adapter_config_lora() {
        let config = AdapterConfig::lora("test/adapter");
        assert_eq!(config.adapter_type, AdapterType::LoRA);
        assert_eq!(config.adapter_source, "test/adapter");
        assert!(!config.is_multi_adapter());
    }

    #[test]
    fn test_adapter_config_multi_lora() {
        let config = AdapterConfig::lora_multi(vec!["adapter1", "adapter2", "adapter3"]);
        assert_eq!(config.adapter_type, AdapterType::LoRA);
        assert_eq!(config.adapter_source, "adapter1");
        assert!(config.is_multi_adapter());
        assert_eq!(config.all_adapter_ids(), vec!["adapter1", "adapter2", "adapter3"]);
    }

    #[test]
    fn test_adapter_config_xlora() {
        let config = AdapterConfig::xlora("xlora/model", std::path::PathBuf::from("order.json"));
        assert_eq!(config.adapter_type, AdapterType::XLoRA);
        assert!(config.ordering.is_some());
    }

    #[test]
    fn test_adapter_type_display() {
        assert_eq!(format!("{}", AdapterType::LoRA), "LoRA");
        assert_eq!(format!("{}", AdapterType::XLoRA), "X-LoRA");
    }
}
