//! MistralRsModel - the main model provider implementing the Llm trait.

use std::path::Path;
use std::sync::Arc;

use adk_core::{Llm, LlmRequest, LlmResponseStream};
use async_trait::async_trait;
use mistralrs::{GgufModelBuilder, TextModelBuilder};
use tracing::{debug, info, instrument};

use crate::chat;
use crate::config::{MistralRsConfig, ModelSource, QuantizationLevel, apply_load_settings};
use crate::error::{MistralRsError, Result};
use crate::tracing_utils::{
    TimingGuard, log_inference_start, log_model_loading_complete, log_model_loading_start,
};

/// mistral.rs model provider for ADK.
///
/// Wraps a mistral.rs text model and implements the ADK [`Llm`] trait, so an `LlmAgent` runs
/// on it like on any other model: the request's tools are declared to the model, tool calls
/// in its replies become [`Part::FunctionCall`](adk_core::Part::FunctionCall)s, and the
/// agent runs them on the governed tool path and sends the results back.
///
/// # Example
///
/// ```rust,no_run
/// use adk_mistralrs::{MistralRsConfig, MistralRsModel, ModelSource};
///
/// # async fn load() -> adk_mistralrs::Result<()> {
/// let model = MistralRsModel::new(
///     MistralRsConfig::builder()
///         .model_source(ModelSource::huggingface_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf"))
///         .build(),
/// )
/// .await?;
/// # let _ = model;
/// # Ok(())
/// # }
/// ```
pub struct MistralRsModel {
    /// The underlying mistral.rs model instance
    model: Arc<mistralrs::Model>,
    /// Model name for identification
    name: String,
    /// Configuration used to create this model
    config: MistralRsConfig,
}

impl MistralRsModel {
    /// Create a new model from configuration.
    ///
    /// A [`ModelSource::Gguf`] or [`ModelSource::HuggingFaceGguf`] source loads through
    /// mistral.rs's GGUF loader; the other sources load safetensors weights.
    ///
    /// # Errors
    ///
    /// Returns [`MistralRsError::InvalidConfig`] for a configuration mistral.rs cannot apply,
    /// such as invalid layer ranges or ISQ on a GGUF model,
    /// [`MistralRsError::DeviceNotAvailable`] for a device this build does not have, and
    /// [`MistralRsError::ModelLoad`] when mistral.rs fails to load the model.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_mistralrs::{MistralRsConfig, MistralRsModel, ModelSource};
    ///
    /// # async fn load() -> adk_mistralrs::Result<()> {
    /// let config = MistralRsConfig::builder()
    ///     .model_source(ModelSource::huggingface("Qwen/Qwen3-0.6B"))
    ///     .build();
    /// let model = MistralRsModel::new(config).await?;
    /// # let _ = model;
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip(config), fields(model_source = ?config.model_source))]
    pub async fn new(config: MistralRsConfig) -> Result<Self> {
        let model_id = config.model_source.id();
        let _timer = TimingGuard::new("model_loading", &model_id);
        let start_time = std::time::Instant::now();
        let source_type = match &config.model_source {
            ModelSource::HuggingFace(_) => "HuggingFace",
            ModelSource::Local(_) => "Local",
            ModelSource::Gguf(_) | ModelSource::HuggingFaceGguf { .. } => "GGUF",
            ModelSource::Uqff(_) => "UQFF",
        };
        log_model_loading_start(
            &model_id,
            source_type,
            config.isq.is_some(),
            config.paged_attention,
        );

        let settings = config.load_settings(false).await?;
        let gguf = match &config.model_source {
            ModelSource::Gguf(path) => {
                let file = path.file_name().and_then(|name| name.to_str());
                let (Some(file), true) = (file, path.is_file()) else {
                    return Err(MistralRsError::model_not_found(path.display().to_string()));
                };
                let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
                let dir = dir.unwrap_or(Path::new("."));
                Some(GgufModelBuilder::new(dir.display(), vec![file]))
            }
            ModelSource::HuggingFaceGguf { repo, files } => {
                Some(GgufModelBuilder::new(repo, files.clone()))
            }
            ModelSource::HuggingFace(_) | ModelSource::Local(_) | ModelSource::Uqff(_) => None,
        };

        let model = match gguf {
            Some(builder) => {
                if config.isq.is_some() {
                    return Err(MistralRsError::invalid_config(
                        "isq",
                        "a GGUF model is already quantized, and mistral.rs applies no ISQ to it",
                        "Remove the ISQ setting, or load safetensors weights",
                    ));
                }
                apply_load_settings!(builder, settings, &config).build().await
            }
            None => {
                let mut builder =
                    TextModelBuilder::new(&model_id).with_dtype(config.dtype.model_dtype());
                if let Some(isq) = &config.isq {
                    builder = builder.with_isq(isq.level.isq_type());
                    debug!("ISQ quantization enabled: {:?}", isq.level);
                }
                apply_load_settings!(builder, settings, &config).build().await
            }
        }
        .map_err(|e| MistralRsError::model_load(&model_id, e.to_string()))?;

        let duration_ms = start_time.elapsed().as_millis() as u64;
        log_model_loading_complete(&model_id, duration_ms);
        info!("Model loaded successfully: {} ({}ms)", model_id, duration_ms);

        Ok(Self { model: Arc::new(model), name: model_id, config })
    }

    /// Create from HuggingFace model ID with defaults.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace model ID (e.g., "microsoft/Phi-3.5-mini-instruct")
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsModel::from_hf("microsoft/Phi-3.5-mini-instruct").await?;
    /// ```
    pub async fn from_hf(model_id: &str) -> Result<Self> {
        let config =
            MistralRsConfig::builder().model_source(ModelSource::huggingface(model_id)).build();
        Self::new(config).await
    }

    /// Create from a local GGUF file.
    ///
    /// The tokenizer and chat template come from the file's metadata.
    ///
    /// # Errors
    ///
    /// Returns [`MistralRsError::ModelNotFound`] when `path` is not a file, and
    /// [`MistralRsError::ModelLoad`] when mistral.rs fails to load it.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_mistralrs::MistralRsModel;
    ///
    /// # async fn load() -> adk_mistralrs::Result<()> {
    /// let model = MistralRsModel::from_gguf("models/Qwen3-0.6B-Q8_0.gguf").await?;
    /// # let _ = model;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn from_gguf(path: impl AsRef<Path>) -> Result<Self> {
        let config =
            MistralRsConfig::builder().model_source(ModelSource::gguf(path.as_ref())).build();
        Self::new(config).await
    }

    /// Create from a GGUF file in a Hugging Face Hub repository.
    ///
    /// # Errors
    ///
    /// Returns [`MistralRsError::ModelLoad`] when the download or the load fails.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_mistralrs::MistralRsModel;
    ///
    /// # async fn load() -> adk_mistralrs::Result<()> {
    /// let model =
    ///     MistralRsModel::from_hf_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf").await?;
    /// # let _ = model;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn from_hf_gguf(repo: &str, file: &str) -> Result<Self> {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface_gguf(repo, file))
            .build();
        Self::new(config).await
    }

    /// Create with ISQ quantization.
    ///
    /// # Arguments
    ///
    /// * `config` - Base configuration
    /// * `level` - Quantization level to apply
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let config = MistralRsConfig::builder()
    ///     .model_source(ModelSource::huggingface("mistralai/Mistral-7B-v0.1"))
    ///     .build();
    /// let model = MistralRsModel::with_isq(config, QuantizationLevel::Q4_0).await?;
    /// ```
    pub async fn with_isq(mut config: MistralRsConfig, level: QuantizationLevel) -> Result<Self> {
        config.isq = Some(crate::config::IsqConfig::new(level));
        Self::new(config).await
    }

    /// Create from UQFF pre-quantized model files.
    ///
    /// UQFF (Universal Quantized File Format) models are pre-quantized and load faster
    /// than ISQ (In-Situ Quantization) because they skip the quantization step.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace model ID containing the UQFF files
    /// * `uqff_files` - List of UQFF file names within the model repository
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsModel::from_uqff(
    ///     "EricB/Phi-3.5-mini-instruct-UQFF",
    ///     vec!["phi3.5-mini-instruct-q8_0.uqff".into()]
    /// ).await?;
    /// ```
    pub async fn from_uqff(
        model_id: impl Into<String>,
        uqff_files: Vec<std::path::PathBuf>,
    ) -> Result<Self> {
        use mistralrs::UqffTextModelBuilder;

        let model_id = model_id.into();
        info!("Loading UQFF model: {} with files: {:?}", model_id, uqff_files);

        if uqff_files.is_empty() {
            return Err(MistralRsError::invalid_config(
                "uqff_files",
                "UQFF file list cannot be empty",
                "Provide at least one UQFF file path",
            ));
        }

        let builder = UqffTextModelBuilder::new(&model_id, uqff_files.clone());

        let model = builder.into_inner().with_logging().build().await.map_err(|e| {
            MistralRsError::model_load(&model_id, format!("UQFF model loading failed: {}", e))
        })?;

        let config = MistralRsConfig::builder().model_source(ModelSource::uqff(&model_id)).build();

        info!("UQFF model loaded successfully: {}", model_id);

        Ok(Self { model: Arc::new(model), name: model_id, config })
    }

    /// Validate UQFF file format before loading.
    ///
    /// Checks that the file exists and has the correct extension.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the UQFF file
    ///
    /// # Returns
    ///
    /// `Ok(())` if the file is valid, `Err` otherwise.
    pub fn validate_uqff_file(path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();

        if !path.exists() {
            return Err(MistralRsError::model_not_found(path.display().to_string()));
        }

        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if extension != "uqff" {
            return Err(MistralRsError::uqff_validation(
                path.display().to_string(),
                format!("Invalid file extension: expected '.uqff', got '.{}'", extension),
            ));
        }

        Ok(())
    }
    /// Get the model configuration
    pub fn config(&self) -> &MistralRsConfig {
        &self.config
    }
}

#[async_trait]
impl Llm for MistralRsModel {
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

    #[instrument(skip(self, request), fields(model = %self.name))]
    async fn generate_content(
        &self,
        request: LlmRequest,
        stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        log_inference_start(&self.name, request.contents.len(), stream);
        let request = chat::chat_request(&request, &self.config, false, None)?;
        chat::generate(Arc::clone(&self.model), self.name.clone(), request, stream).await
    }
}

impl std::fmt::Debug for MistralRsModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MistralRsModel")
            .field("name", &self.name)
            .field("config", &self.config)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_gguf_file_is_not_found() {
        let error = MistralRsModel::from_gguf("/nonexistent/model.gguf").await.unwrap_err();
        assert!(matches!(error, MistralRsError::ModelNotFound { .. }), "{error}");
    }

    #[tokio::test]
    async fn isq_on_a_gguf_model_is_rejected() {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface_gguf(
                "Qwen/Qwen3-0.6B-GGUF",
                "Qwen3-0.6B-Q8_0.gguf",
            ))
            .isq(QuantizationLevel::Q4K)
            .device(crate::DeviceConfig::new(crate::Device::Cpu))
            .build();
        let error = MistralRsModel::new(config).await.unwrap_err();
        assert!(
            matches!(error, MistralRsError::InvalidConfig { ref field, .. } if field == "isq"),
            "{error}"
        );
    }
}
