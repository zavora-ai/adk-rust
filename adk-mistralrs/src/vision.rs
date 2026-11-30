//! Vision model support for multimodal inference.
//!
//! This module provides support for vision-language models that can process
//! both text and images, such as LLaVa, Qwen-VL, Gemma 3, Phi-3.5-vision, etc.
//!
//! ## Features
//!
//! - Load vision models from HuggingFace Hub
//! - Process images in JPEG, PNG, WebP formats
//! - Support base64-encoded images and URLs
//! - Multimodal generation with text + images + audio
//!
//! ## Example
//!
//! ```rust,ignore
//! use adk_mistralrs::{MistralRsVisionModel, MistralRsConfig, ModelSource};
//! use image::DynamicImage;
//!
//! let model = MistralRsVisionModel::from_hf("microsoft/Phi-3.5-vision-instruct").await?;
//!
//! // Generate with an image
//! let image = image::open("photo.jpg")?;
//! let response = model.generate_with_image(
//!     "What is in this image?",
//!     vec![image],
//! ).await?;
//! ```

use std::path::Path;
use std::sync::Arc;

use adk_core::{Llm, LlmRequest, LlmResponseStream};
use async_trait::async_trait;
use image::DynamicImage;
use mistralrs::{AudioInput, MultimodalMessages, MultimodalModelBuilder, TextMessageRole};
use tracing::{debug, info, instrument};

use crate::chat;
use crate::config::{
    MistralRsConfig, ModelArchitecture, ModelSource, QuantizationLevel, apply_load_settings,
};
use crate::error::{MistralRsError, Result};

/// A mistral.rs vision model for multimodal inference.
///
/// This struct wraps a mistral.rs vision model and implements the ADK `Llm` trait,
/// providing additional methods for image and audio input handling.
///
/// # Supported Models
///
/// - LLaVa (llava-hf/llava-1.5-7b-hf)
/// - Phi-3.5-vision (microsoft/Phi-3.5-vision-instruct)
/// - Qwen-VL (Qwen/Qwen2-VL-7B-Instruct)
/// - Gemma 3 vision variants
/// - And other vision-language models supported by mistral.rs
///
/// # Example
///
/// ```rust,ignore
/// use adk_mistralrs::{MistralRsVisionModel, MistralRsConfig, ModelSource};
///
/// let model = MistralRsVisionModel::from_hf("microsoft/Phi-3.5-vision-instruct").await?;
/// ```
pub struct MistralRsVisionModel {
    /// The underlying mistral.rs model instance
    model: Arc<mistralrs::Model>,
    /// Model name for identification
    name: String,
    /// Configuration used to create this model
    config: MistralRsConfig,
}

impl MistralRsVisionModel {
    /// Create a new vision model from configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration specifying model source and options
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let config = MistralRsConfig::builder()
    ///     .model_source(ModelSource::huggingface("microsoft/Phi-3.5-vision-instruct"))
    ///     .architecture(ModelArchitecture::Vision)
    ///     .build();
    /// let model = MistralRsVisionModel::new(config).await?;
    /// ```
    #[instrument(skip(config), fields(model_source = ?config.model_source))]
    pub async fn new(config: MistralRsConfig) -> Result<Self> {
        let model_id = config.model_source.id();
        if let ModelSource::Gguf(_) | ModelSource::HuggingFaceGguf { .. } = &config.model_source {
            return Err(MistralRsError::invalid_config(
                "model_source",
                "mistral.rs 0.8.1 loads vision models from safetensors weights, not GGUF",
                "Use a Hugging Face model ID or a local model directory",
            ));
        }

        info!("Loading mistral.rs vision model: {}", model_id);

        let settings = config.load_settings(true).await?;
        let mut builder =
            MultimodalModelBuilder::new(model_id.clone()).with_dtype(config.dtype.model_dtype());

        // Apply ISQ quantization if configured
        if let Some(isq) = &config.isq {
            builder = builder.with_isq(isq.level.isq_type());
            debug!("ISQ quantization enabled: {:?}", isq.level);
        }
        builder = apply_load_settings!(builder, settings, &config);

        // Apply MatFormer configuration if present
        if let Some(matformer) = &config.matformer {
            // Apply config path if provided
            if let Some(config_path) = &matformer.config_path {
                builder = builder.with_matformer_config_path(config_path.clone());
                debug!("MatFormer config path: {:?}", config_path);
            }
            // Apply slice name
            builder = builder.with_matformer_slice_name(matformer.target_size.clone());
            debug!("MatFormer slice configured: {}", matformer.target_size);
        }

        let model = builder
            .build()
            .await
            .map_err(|e| MistralRsError::model_load(&model_id, e.to_string()))?;

        info!("Vision model loaded successfully: {}", model_id);

        Ok(Self { model: Arc::new(model), name: model_id, config })
    }

    /// Create from HuggingFace model ID with defaults.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace model ID (e.g., "microsoft/Phi-3.5-vision-instruct")
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsVisionModel::from_hf("microsoft/Phi-3.5-vision-instruct").await?;
    /// ```
    pub async fn from_hf(model_id: &str) -> Result<Self> {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface(model_id))
            .architecture(ModelArchitecture::Vision)
            .build();
        Self::new(config).await
    }

    /// Create with ISQ quantization.
    ///
    /// # Arguments
    ///
    /// * `model_id` - HuggingFace model ID
    /// * `level` - Quantization level to apply
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let model = MistralRsVisionModel::from_hf_with_isq(
    ///     "microsoft/Phi-3.5-vision-instruct",
    ///     QuantizationLevel::Q4K
    /// ).await?;
    /// ```
    pub async fn from_hf_with_isq(model_id: &str, level: QuantizationLevel) -> Result<Self> {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface(model_id))
            .architecture(ModelArchitecture::Vision)
            .isq(level)
            .build();
        Self::new(config).await
    }

    /// Get the model configuration.
    pub fn config(&self) -> &MistralRsConfig {
        &self.config
    }

    /// Get a reference to the underlying mistral.rs model.
    ///
    /// This is useful for advanced operations that require direct access
    /// to the mistral.rs Model API.
    pub fn inner(&self) -> &mistralrs::Model {
        &self.model
    }

    /// Generate a response with image input.
    ///
    /// # Arguments
    ///
    /// * `prompt` - Text prompt describing what to do with the image
    /// * `images` - Vector of images to process
    ///
    /// # Returns
    ///
    /// The model's text response describing or analyzing the images.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let image = image::open("photo.jpg")?;
    /// let response = model.generate_with_image(
    ///     "Describe this image in detail.",
    ///     vec![image],
    /// ).await?;
    /// println!("{}", response);
    /// ```
    pub async fn generate_with_image(
        &self,
        prompt: &str,
        images: Vec<DynamicImage>,
    ) -> Result<String> {
        let messages =
            MultimodalMessages::new().add_image_message(TextMessageRole::User, prompt, images);

        let response = self
            .model
            .send_chat_request(messages)
            .await
            .map_err(|e| MistralRsError::inference(&self.name, e.to_string()))?;

        response
            .choices
            .first()
            .and_then(|c| c.message.content.clone())
            .ok_or_else(|| MistralRsError::inference(&self.name, "No response content"))
    }

    /// Generate a response with multimodal input (text + images + audio).
    ///
    /// # Arguments
    ///
    /// * `prompt` - Text prompt
    /// * `images` - Vector of images (can be empty)
    /// * `audios` - Vector of audio inputs (can be empty)
    ///
    /// # Returns
    ///
    /// The model's text response.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let image = image::open("photo.jpg")?;
    /// let audio = AudioInput::from_bytes(&audio_bytes)?;
    /// let response = model.generate_with_multimodal(
    ///     "Describe what you see and hear.",
    ///     vec![image],
    ///     vec![audio],
    /// ).await?;
    /// ```
    pub async fn generate_with_multimodal(
        &self,
        prompt: &str,
        images: Vec<DynamicImage>,
        audios: Vec<AudioInput>,
    ) -> Result<String> {
        let messages = MultimodalMessages::new().add_multimodal_message(
            TextMessageRole::User,
            prompt,
            images,
            audios,
            vec![],
        );

        let response = self
            .model
            .send_chat_request(messages)
            .await
            .map_err(|e| MistralRsError::inference(&self.name, e.to_string()))?;

        response
            .choices
            .first()
            .and_then(|c| c.message.content.clone())
            .ok_or_else(|| MistralRsError::inference(&self.name, "No response content"))
    }
}

#[async_trait]
impl Llm for MistralRsVisionModel {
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
        debug!("Generating vision content with {} messages", request.contents.len());
        let request = chat::chat_request(&request, &self.config, true, None)?;
        chat::generate(Arc::clone(&self.model), self.name.clone(), request, stream).await
    }
}

/// Decode a base64-encoded image.
pub fn image_from_base64(data: &str) -> Result<DynamicImage> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| MistralRsError::image_processing(format!("Invalid base64: {}", e)))?;

    image::load_from_memory(&bytes)
        .map_err(|e| MistralRsError::image_processing(format!("Failed to decode image: {}", e)))
}

/// Load an image from raw bytes.
pub fn image_from_bytes(data: &[u8]) -> Result<DynamicImage> {
    image::load_from_memory(data)
        .map_err(|e| MistralRsError::image_processing(format!("Failed to decode image: {}", e)))
}

/// Decode a base64-encoded audio.
pub fn audio_from_base64(data: &str) -> Result<AudioInput> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| MistralRsError::audio_processing(format!("Invalid base64: {}", e)))?;

    AudioInput::from_bytes(&bytes)
        .map_err(|e| MistralRsError::audio_processing(format!("Failed to decode audio: {}", e)))
}

/// Load audio from raw bytes.
pub fn audio_from_bytes(data: &[u8]) -> Result<AudioInput> {
    AudioInput::from_bytes(data)
        .map_err(|e| MistralRsError::audio_processing(format!("Failed to decode audio: {}", e)))
}

/// Load an image from a file path.
pub fn image_from_path(path: impl AsRef<Path>) -> Result<DynamicImage> {
    let path = path.as_ref();
    image::open(path).map_err(|e| {
        MistralRsError::image_processing(format!(
            "Failed to load image from '{}': {}",
            path.display(),
            e
        ))
    })
}

/// Load an image from a URL (blocking).
#[cfg(feature = "reqwest")]
pub fn image_from_url(url: &str) -> Result<DynamicImage> {
    let bytes = reqwest::blocking::get(url)
        .map_err(|e| MistralRsError::image_processing(format!("Failed to fetch URL: {}", e)))?
        .bytes()
        .map_err(|e| MistralRsError::image_processing(format!("Failed to read response: {}", e)))?;

    image::load_from_memory(&bytes)
        .map_err(|e| MistralRsError::image_processing(format!("Failed to decode image: {}", e)))
}

/// Load an image from a URL (async).
#[cfg(feature = "reqwest")]
pub async fn image_from_url_async(url: &str) -> Result<DynamicImage> {
    let bytes = reqwest::get(url)
        .await
        .map_err(|e| MistralRsError::image_processing(format!("Failed to fetch URL: {}", e)))?
        .bytes()
        .await
        .map_err(|e| MistralRsError::image_processing(format!("Failed to read response: {}", e)))?;

    image::load_from_memory(&bytes)
        .map_err(|e| MistralRsError::image_processing(format!("Failed to decode image: {}", e)))
}

/// Load audio from a file path.
pub fn audio_from_path(path: impl AsRef<Path>) -> Result<AudioInput> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).map_err(|e| {
        MistralRsError::audio_processing(format!(
            "Failed to read audio file '{}': {}",
            path.display(),
            e
        ))
    })?;

    AudioInput::from_bytes(&bytes).map_err(|e| {
        MistralRsError::audio_processing(format!(
            "Failed to decode audio from '{}': {}",
            path.display(),
            e
        ))
    })
}

impl std::fmt::Debug for MistralRsVisionModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MistralRsVisionModel")
            .field("name", &self.name)
            .field("config", &self.config)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_from_base64_invalid() {
        let result = image_from_base64("not-valid-base64!!!");
        assert!(result.is_err());
    }

    #[test]
    fn test_audio_from_base64_invalid() {
        let result = audio_from_base64("not-valid-base64!!!");
        assert!(result.is_err());
    }
}
