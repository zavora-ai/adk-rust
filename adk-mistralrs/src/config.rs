//! Configuration types for mistral.rs model loading.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use mistralrs::core::{DeviceLayerMapMetadata, DeviceMapMetadata};
use mistralrs::{
    AutoDeviceMapParams, DeviceMapSetting, IsqType, MemoryGpuConfig, ModelDType,
    PagedAttentionConfig, PagedAttentionMetaBuilder, Topology,
};
use tracing::debug;

use crate::error::{MistralRsError, Result};
use crate::mcp::McpClientConfig;

/// Configuration for mistral.rs model loading.
///
/// # Example
///
/// ```rust
/// use adk_mistralrs::{Device, DeviceConfig, MistralRsConfig, ModelSource};
///
/// let config = MistralRsConfig::builder()
///     .model_source(ModelSource::huggingface("Qwen/Qwen3-0.6B"))
///     .device(DeviceConfig::new(Device::Cpu))
///     .temperature(0.2)
///     .max_tokens(256)
///     .build();
/// assert_eq!(config.max_tokens, Some(256));
/// ```
#[derive(Debug, Clone)]
pub struct MistralRsConfig {
    /// Model source: HuggingFace ID, local path, GGUF, or UQFF path
    pub model_source: ModelSource,

    /// Model architecture type
    pub architecture: ModelArchitecture,

    /// Data type for model weights
    pub dtype: DataType,

    /// Device configuration
    pub device: DeviceConfig,

    /// ISQ quantization settings (optional)
    pub isq: Option<IsqConfig>,

    /// LoRA/X-LoRA adapter configuration (optional)
    pub adapter: Option<AdapterConfig>,

    /// Sampling temperature for every request; a request's `GenerateContentConfig` overrides it.
    pub temperature: Option<f32>,

    /// Nucleus sampling threshold for every request; a request's `GenerateContentConfig`
    /// overrides it.
    pub top_p: Option<f32>,

    /// Top-k sampling for every request; a request's `GenerateContentConfig` overrides it.
    pub top_k: Option<i32>,

    /// Most tokens a response generates; a request's `max_output_tokens` overrides it.
    pub max_tokens: Option<i32>,

    /// Context length the model is planned for, in tokens.
    ///
    /// mistral.rs 0.8.1 has no setting that caps a model's context, so the model's own maximum
    /// still applies. This value sets the sequence length that [`Device::Auto`] reserves memory
    /// for when it places layers, and the KV-cache size that PagedAttention allocates
    /// (`MemoryGpuConfig::ContextSize`). It has no effect on a model loaded on one explicit
    /// device without PagedAttention.
    pub num_ctx: Option<usize>,

    /// Most sequences the engine runs at once; mistral.rs defaults to 32.
    pub max_num_seqs: Option<usize>,

    /// Turns the thinking mode of a model whose chat template has one (Qwen 3, for example) on
    /// or off. `None` leaves the template's default.
    pub enable_thinking: Option<bool>,

    /// Enable PagedAttention
    pub paged_attention: bool,

    /// Topology file for per-layer config (optional)
    pub topology_path: Option<PathBuf>,

    /// Custom chat template (optional)
    pub chat_template: Option<String>,

    /// Custom tokenizer path (optional)
    pub tokenizer_path: Option<PathBuf>,

    /// MatFormer configuration for Gemma 3n (optional)
    pub matformer: Option<MatFormerConfig>,

    /// Not read by any model in this crate.
    #[deprecated(
        since = "3.0.0",
        note = "no model reads it; load the file with `McpClientConfig::from_file` and attach \
                the toolsets from `McpClientConfig::connect` (feature `mcp`) to an `LlmAgent`"
    )]
    pub mcp_config: Option<PathBuf>,

    /// Not read by any model in this crate.
    #[deprecated(
        since = "3.0.0",
        note = "no model reads it; attach the toolsets from `McpClientConfig::connect` \
                (feature `mcp`) to an `LlmAgent`, so every MCP call goes through the governed \
                tool path"
    )]
    pub mcp_client: Option<McpClientConfig>,
}

impl Default for MistralRsConfig {
    // The deprecated MCP fields still need a default value.
    #[allow(deprecated)]
    fn default() -> Self {
        Self {
            model_source: ModelSource::HuggingFace(String::new()),
            architecture: ModelArchitecture::default(),
            dtype: DataType::default(),
            device: DeviceConfig::default(),
            isq: None,
            adapter: None,
            temperature: None,
            top_p: None,
            top_k: None,
            max_tokens: None,
            num_ctx: None,
            max_num_seqs: None,
            enable_thinking: None,
            paged_attention: false,
            topology_path: None,
            chat_template: None,
            tokenizer_path: None,
            matformer: None,
            mcp_config: None,
            mcp_client: None,
        }
    }
}

impl MistralRsConfig {
    /// Create a new config builder
    pub fn builder() -> MistralRsConfigBuilder {
        MistralRsConfigBuilder::default()
    }

    /// Resolves the loading settings mistral.rs's text, vision and GGUF builders share.
    ///
    /// `multimodal` selects the memory plan `Device::Auto` places layers by. The model's layer
    /// count is read only when layer ranges are set.
    pub(crate) async fn load_settings(&self, multimodal: bool) -> Result<LoadSettings> {
        let has_ranges = self.device.layer_ranges.as_ref().is_some_and(|ranges| !ranges.is_empty());
        let layer_count =
            if has_ranges { Some(self.model_source.layer_count().await?) } else { None };
        let max_seq_len = self.num_ctx.unwrap_or(AutoDeviceMapParams::DEFAULT_MAX_SEQ_LEN);
        let max_batch_size = AutoDeviceMapParams::DEFAULT_MAX_BATCH_SIZE;
        let auto = if multimodal {
            AutoDeviceMapParams::Multimodal {
                max_seq_len,
                max_batch_size,
                max_image_shape: (
                    AutoDeviceMapParams::DEFAULT_MAX_IMAGE_LENGTH,
                    AutoDeviceMapParams::DEFAULT_MAX_IMAGE_LENGTH,
                ),
                max_num_images: AutoDeviceMapParams::DEFAULT_MAX_NUM_IMAGES,
            }
        } else {
            AutoDeviceMapParams::Text { max_seq_len, max_batch_size }
        };
        let placement = self.device.placement(auto, layer_count)?;

        let paged_attention = if self.paged_attention {
            if placement.force_cpu {
                return Err(MistralRsError::invalid_config(
                    "paged_attention",
                    "PagedAttention needs a GPU, and the model is placed on the CPU",
                    "Disable PagedAttention, or place the model on a CUDA or Metal device",
                ));
            }
            let mut paged = PagedAttentionMetaBuilder::default();
            if let Some(num_ctx) = self.num_ctx {
                paged = paged.with_gpu_memory(MemoryGpuConfig::ContextSize(num_ctx));
            }
            Some(paged.build().map_err(|e| {
                MistralRsError::model_load(
                    self.model_source.id(),
                    format!("PagedAttention initialization failed: {e}"),
                )
            })?)
        } else {
            None
        };

        let topology = match &self.topology_path {
            Some(path) if !path.exists() => {
                return Err(MistralRsError::topology_file(
                    path.display().to_string(),
                    "File does not exist",
                ));
            }
            Some(path) => Some(Topology::from_path(path).map_err(|e| {
                MistralRsError::topology_file(path.display().to_string(), e.to_string())
            })?),
            None => None,
        };

        Ok(LoadSettings { placement, paged_attention, topology })
    }
}

/// Loading settings resolved from a [`MistralRsConfig`]; see
/// [`MistralRsConfig::load_settings`].
pub(crate) struct LoadSettings {
    pub(crate) placement: Placement,
    pub(crate) paged_attention: Option<PagedAttentionConfig>,
    pub(crate) topology: Option<Topology>,
}

/// Applies the settings mistral.rs's `TextModelBuilder`, `GgufModelBuilder` and
/// `MultimodalModelBuilder` share; the builders have the same methods but no common trait.
macro_rules! apply_load_settings {
    ($builder:expr, $settings:expr, $config:expr) => {{
        let settings: $crate::config::LoadSettings = $settings;
        let config: &$crate::config::MistralRsConfig = $config;
        let mut builder = $builder.with_device_mapping(settings.placement.mapping).with_logging();
        if settings.placement.force_cpu {
            builder = builder.with_force_cpu();
        }
        if let Some(paged_attention) = settings.paged_attention {
            builder = builder.with_paged_attn(paged_attention);
        }
        if let Some(topology) = settings.topology {
            builder = builder.with_topology(topology);
        }
        if let Some(template) = &config.chat_template {
            builder = builder.with_chat_template(template);
        }
        if let Some(tokenizer) = &config.tokenizer_path {
            builder = builder.with_tokenizer_json(tokenizer.display());
        }
        if let Some(max_num_seqs) = config.max_num_seqs {
            builder = builder.with_max_num_seqs(max_num_seqs);
        }
        builder
    }};
}
pub(crate) use apply_load_settings;

/// Builder for MistralRsConfig
#[derive(Debug, Clone, Default)]
pub struct MistralRsConfigBuilder {
    config: MistralRsConfig,
}

impl MistralRsConfigBuilder {
    /// Set the model source
    pub fn model_source(mut self, source: ModelSource) -> Self {
        self.config.model_source = source;
        self
    }

    /// Set the model architecture
    pub fn architecture(mut self, arch: ModelArchitecture) -> Self {
        self.config.architecture = arch;
        self
    }

    /// Set the data type
    pub fn dtype(mut self, dtype: DataType) -> Self {
        self.config.dtype = dtype;
        self
    }

    /// Set the device configuration
    pub fn device(mut self, device: DeviceConfig) -> Self {
        self.config.device = device;
        self
    }

    /// Enable ISQ quantization
    pub fn isq(mut self, level: QuantizationLevel) -> Self {
        self.config.isq = Some(IsqConfig { level, layer_overrides: None });
        self
    }

    /// Set ISQ configuration with layer overrides
    pub fn isq_config(mut self, config: IsqConfig) -> Self {
        self.config.isq = Some(config);
        self
    }

    /// Set adapter configuration
    pub fn adapter(mut self, adapter: AdapterConfig) -> Self {
        self.config.adapter = Some(adapter);
        self
    }

    /// Set temperature
    pub fn temperature(mut self, temp: f32) -> Self {
        self.config.temperature = Some(temp);
        self
    }

    /// Set top_p
    pub fn top_p(mut self, top_p: f32) -> Self {
        self.config.top_p = Some(top_p);
        self
    }

    /// Set top_k
    pub fn top_k(mut self, top_k: i32) -> Self {
        self.config.top_k = Some(top_k);
        self
    }

    /// Set max_tokens
    pub fn max_tokens(mut self, max_tokens: i32) -> Self {
        self.config.max_tokens = Some(max_tokens);
        self
    }

    /// Set the context length the model is planned for; see [`MistralRsConfig::num_ctx`].
    pub fn num_ctx(mut self, num_ctx: usize) -> Self {
        self.config.num_ctx = Some(num_ctx);
        self
    }

    /// Set the most sequences the engine runs at once.
    pub fn max_num_seqs(mut self, max_num_seqs: usize) -> Self {
        self.config.max_num_seqs = Some(max_num_seqs);
        self
    }

    /// Turn the chat template's thinking mode on or off; see
    /// [`MistralRsConfig::enable_thinking`].
    pub fn enable_thinking(mut self, enabled: bool) -> Self {
        self.config.enable_thinking = Some(enabled);
        self
    }

    /// Enable PagedAttention
    pub fn paged_attention(mut self, enabled: bool) -> Self {
        self.config.paged_attention = enabled;
        self
    }

    /// Set topology file path
    pub fn topology_path(mut self, path: PathBuf) -> Self {
        self.config.topology_path = Some(path);
        self
    }

    /// Set custom chat template
    pub fn chat_template(mut self, template: String) -> Self {
        self.config.chat_template = Some(template);
        self
    }

    /// Set custom tokenizer path
    pub fn tokenizer_path(mut self, path: PathBuf) -> Self {
        self.config.tokenizer_path = Some(path);
        self
    }

    /// Set MatFormer configuration
    pub fn matformer(mut self, config: MatFormerConfig) -> Self {
        self.config.matformer = Some(config);
        self
    }

    /// Set MCP client configuration path. No model reads it.
    #[deprecated(
        since = "3.0.0",
        note = "no model reads it; load the file with `McpClientConfig::from_file` and attach \
                the toolsets from `McpClientConfig::connect` (feature `mcp`) to an `LlmAgent`"
    )]
    #[allow(deprecated)]
    pub fn mcp_config(mut self, path: PathBuf) -> Self {
        self.config.mcp_config = Some(path);
        self
    }

    /// Set MCP client configuration. No model reads it.
    #[deprecated(
        since = "3.0.0",
        note = "no model reads it; attach the toolsets from `McpClientConfig::connect` \
                (feature `mcp`) to an `LlmAgent`, so every MCP call goes through the governed \
                tool path"
    )]
    #[allow(deprecated)]
    pub fn mcp_client(mut self, config: McpClientConfig) -> Self {
        self.config.mcp_client = Some(config);
        self
    }

    /// Build the configuration
    pub fn build(self) -> MistralRsConfig {
        self.config
    }
}

/// Model source specification
#[derive(Debug, Clone)]
pub enum ModelSource {
    /// HuggingFace Hub model ID (e.g., "mistralai/Mistral-7B-v0.1")
    HuggingFace(String),
    /// Local directory path
    Local(PathBuf),
    /// Local GGUF file; its tokenizer and chat template come from the file's metadata unless
    /// the configuration names others.
    Gguf(PathBuf),
    /// GGUF files in a Hugging Face Hub repository, downloaded to the Hugging Face cache.
    HuggingFaceGguf {
        /// Repository ID, such as `Qwen/Qwen3-0.6B-GGUF`.
        repo: String,
        /// File names in the repository: one file, or every shard of a split model.
        files: Vec<String>,
    },
    /// UQFF pre-quantized file path
    Uqff(PathBuf),
}

impl ModelSource {
    /// Create a HuggingFace model source
    pub fn huggingface(model_id: impl Into<String>) -> Self {
        Self::HuggingFace(model_id.into())
    }

    /// Create a local path model source
    pub fn local(path: impl Into<PathBuf>) -> Self {
        Self::Local(path.into())
    }

    /// Create a GGUF file model source
    pub fn gguf(path: impl Into<PathBuf>) -> Self {
        Self::Gguf(path.into())
    }

    /// Create a source for one GGUF file in a Hugging Face Hub repository.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::ModelSource;
    ///
    /// let source = ModelSource::huggingface_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf");
    /// assert!(matches!(source, ModelSource::HuggingFaceGguf { .. }));
    /// ```
    pub fn huggingface_gguf(repo: impl Into<String>, file: impl Into<String>) -> Self {
        Self::HuggingFaceGguf { repo: repo.into(), files: vec![file.into()] }
    }

    /// Create a UQFF file model source
    pub fn uqff(path: impl Into<PathBuf>) -> Self {
        Self::Uqff(path.into())
    }

    /// The identifier logs and responses name the model by.
    pub(crate) fn id(&self) -> String {
        match self {
            Self::HuggingFace(id) => id.clone(),
            Self::Local(path) | Self::Gguf(path) | Self::Uqff(path) => path.display().to_string(),
            Self::HuggingFaceGguf { repo, files } => format!("{repo}/{}", files.join(",")),
        }
    }

    /// Reads how many repeating (transformer) layers the model has, from the `config.json` or
    /// GGUF metadata mistral.rs loads it from.
    ///
    /// Layer ranges are checked against this count before loading because mistral.rs 0.8.1
    /// panics, instead of returning an error, when ranges on two or more GPUs cover more layers
    /// than the model has.
    async fn layer_count(&self) -> Result<usize> {
        let id = self.id();
        let unreadable = |reason: String| {
            MistralRsError::invalid_config(
                "device.layer_ranges",
                reason,
                "Check that the model source points at a model with a `config.json` or GGUF metadata, or remove the layer ranges",
            )
        };
        let hub_file = |repo: String, file: String| async move {
            let api = hf_hub::api::tokio::ApiBuilder::from_env()
                .build()
                .map_err(|e| unreadable(format!("cannot reach the Hugging Face Hub: {e}")))?;
            api.model(repo.clone())
                .get(&file)
                .await
                .map_err(|e| unreadable(format!("cannot download '{file}' from '{repo}': {e}")))
        };
        match self {
            Self::Gguf(path) => gguf_block_count(path),
            Self::HuggingFaceGguf { repo, files } => {
                let first = files
                    .first()
                    .ok_or_else(|| unreadable(format!("'{repo}' names no GGUF file")))?;
                gguf_block_count(&hub_file(repo.clone(), first.clone()).await?)
            }
            Self::Local(dir) => config_layer_count(&dir.join("config.json")),
            Self::HuggingFace(repo) => {
                config_layer_count(&hub_file(repo.clone(), "config.json".to_string()).await?)
            }
            Self::Uqff(_) => Err(unreadable(format!(
                "layer ranges are not supported for the UQFF source '{id}'"
            ))),
        }
    }
}

/// Reads `num_hidden_layers` from a model's `config.json`, at the top level or, for
/// vision-language models, under `text_config`.
fn config_layer_count(path: &Path) -> Result<usize> {
    let invalid = |reason: String| {
        MistralRsError::invalid_config(
            "device.layer_ranges",
            reason,
            "Check the model's config.json, or remove the layer ranges",
        )
    };
    let text = std::fs::read_to_string(path)
        .map_err(|e| invalid(format!("cannot read '{}': {e}", path.display())))?;
    let config: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| invalid(format!("'{}' is not JSON: {e}", path.display())))?;
    config
        .get("num_hidden_layers")
        .or_else(|| config.pointer("/text_config/num_hidden_layers"))
        .and_then(serde_json::Value::as_u64)
        .map(|count| count as usize)
        .ok_or_else(|| invalid(format!("'{}' has no `num_hidden_layers`", path.display())))
}

/// Reads `<architecture>.block_count` from a GGUF file's metadata.
fn gguf_block_count(path: &Path) -> Result<usize> {
    let invalid = |reason: String| {
        MistralRsError::invalid_config(
            "device.layer_ranges",
            reason,
            "Check that the file is a GGUF model, or remove the layer ranges",
        )
    };
    let mut file = std::fs::File::open(path)
        .map_err(|e| invalid(format!("cannot open '{}': {e}", path.display())))?;
    let content = candle_core::quantized::gguf_file::Content::read(&mut file).map_err(|e| {
        invalid(format!("cannot read GGUF metadata from '{}': {e}", path.display()))
    })?;
    let architecture = content
        .metadata
        .get("general.architecture")
        .and_then(|value| value.to_string().ok())
        .ok_or_else(|| invalid(format!("'{}' names no `general.architecture`", path.display())))?;
    content
        .metadata
        .get(&format!("{architecture}.block_count"))
        .and_then(|value| value.to_u32().ok())
        .map(|count| count as usize)
        .ok_or_else(|| invalid(format!("'{}' has no `{architecture}.block_count`", path.display())))
}

/// Model architecture type
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelArchitecture {
    /// Plain text model
    #[default]
    Plain,
    /// Vision-language model
    Vision,
    /// Diffusion model for image generation
    Diffusion,
    /// Speech generation model
    Speech,
    /// Embedding model
    Embedding,
    /// X-LoRA adapter model
    XLora,
    /// LoRA adapter model
    Lora,
}

/// Data type for model weights
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DataType {
    /// 32-bit floating point
    F32,
    /// 16-bit floating point
    F16,
    /// Brain floating point 16
    BF16,
    /// Auto-detect based on model and hardware
    #[default]
    Auto,
}

impl DataType {
    /// The mistral.rs dtype a model loads its weights in.
    pub(crate) fn model_dtype(self) -> ModelDType {
        match self {
            DataType::F32 => ModelDType::F32,
            DataType::F16 => ModelDType::F16,
            DataType::BF16 => ModelDType::BF16,
            DataType::Auto => ModelDType::Auto,
        }
    }
}

/// Device configuration: one device for the whole model, or layer ranges split across
/// devices.
///
/// | Setting | Placement |
/// |---------|-----------|
/// | `Device::Auto` | mistral.rs picks the build's best device (Metal with `metal`, CUDA 0 with `cuda`, otherwise the CPU) and places layers by free memory |
/// | `Device::Cpu` | Every layer on the CPU, also in a GPU build |
/// | `Device::Cuda(0)` | Every layer on CUDA device 0; needs the `cuda` feature |
/// | `Device::Metal` | Every layer on the Metal device; needs the `metal` feature |
/// | Layer ranges | Each range's layers on its device, in order from layer 0; layers after the last GPU range run on the CPU |
///
/// mistral.rs 0.8.1 loads the non-layer weights of a text, vision or GGUF model on the build's
/// main device (CUDA 0 or Metal), so `Device::Cuda(n)` with `n > 0` is rejected; select the GPU
/// with `CUDA_VISIBLE_DEVICES=n` and use `Device::Cuda(0)`, or split layers with
/// [`DeviceConfig::multi_gpu`].
#[derive(Debug, Clone, Default)]
pub struct DeviceConfig {
    /// Primary device
    pub device: Device,
    /// Rejected when set: mistral.rs places layers by index, not by name.
    #[deprecated(
        since = "3.0.0",
        note = "mistral.rs places layers by index, not by name, so a model with a device map \
                fails to load; use `layer_ranges`"
    )]
    pub device_map: Option<HashMap<String, Device>>,
    /// Layer ranges split across devices; see [`DeviceConfig::validate`] for the rules.
    pub layer_ranges: Option<Vec<LayerDeviceRange>>,
}

/// Layer range to device mapping for multi-device model splitting.
#[derive(Debug, Clone)]
pub struct LayerDeviceRange {
    /// Starting layer index (inclusive)
    pub start_layer: usize,
    /// Ending layer index (exclusive)
    pub end_layer: usize,
    /// Device to place these layers on
    pub device: Device,
}

impl LayerDeviceRange {
    /// Create a new layer range mapping.
    pub fn new(start_layer: usize, end_layer: usize, device: Device) -> Self {
        Self { start_layer, end_layer, device }
    }
}

/// Where mistral.rs loads a model, resolved from a [`DeviceConfig`].
#[derive(Debug)]
pub(crate) struct Placement {
    pub(crate) mapping: DeviceMapSetting,
    pub(crate) force_cpu: bool,
}

impl DeviceConfig {
    /// Create a new device config with the specified device
    // The deprecated field still needs a value.
    #[allow(deprecated)]
    pub fn new(device: Device) -> Self {
        Self { device, device_map: None, layer_ranges: None }
    }

    /// Create a device config with device mapping. A model with this configuration fails to
    /// load.
    #[deprecated(
        since = "3.0.0",
        note = "mistral.rs places layers by index, not by name, so a model with a device map \
                fails to load; use `DeviceConfig::with_layer_range` or `DeviceConfig::multi_gpu`"
    )]
    #[allow(deprecated)]
    pub fn with_map(device: Device, device_map: HashMap<String, Device>) -> Self {
        Self { device, device_map: Some(device_map), layer_ranges: None }
    }

    /// Create a device config for multi-GPU model splitting.
    ///
    /// Each range's layers load on its device, in order from layer 0; layers after the last
    /// range run on the CPU. Model loading fails when the ranges end past the model's last
    /// layer.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::{DeviceConfig, Device, LayerDeviceRange};
    ///
    /// // Split a 32-layer model across 2 GPUs
    /// let config = DeviceConfig::multi_gpu(vec![
    ///     LayerDeviceRange::new(0, 16, Device::Cuda(0)),
    ///     LayerDeviceRange::new(16, 32, Device::Cuda(1)),
    /// ]);
    /// assert_eq!(config.layer_ranges.as_ref().map(Vec::len), Some(2));
    /// ```
    // The deprecated field still needs a value.
    #[allow(deprecated)]
    pub fn multi_gpu(layer_ranges: Vec<LayerDeviceRange>) -> Self {
        Self { device: Device::Auto, device_map: None, layer_ranges: Some(layer_ranges) }
    }

    /// Add a layer range to the device config.
    pub fn with_layer_range(mut self, start: usize, end: usize, device: Device) -> Self {
        let range = LayerDeviceRange::new(start, end, device);
        match &mut self.layer_ranges {
            Some(ranges) => ranges.push(range),
            None => self.layer_ranges = Some(vec![range]),
        }
        self
    }

    /// Check if this config uses multi-device splitting.
    // Reads the deprecated field so the answer stays truthful while it exists.
    #[allow(deprecated)]
    pub fn is_multi_device(&self) -> bool {
        self.device_map.is_some() || self.layer_ranges.is_some()
    }

    /// Get the number of unique devices used.
    // Reads the deprecated field so the answer stays truthful while it exists.
    #[allow(deprecated)]
    pub fn device_count(&self) -> usize {
        let mut devices = std::collections::HashSet::new();
        devices.insert(format!("{:?}", self.device));

        if let Some(map) = &self.device_map {
            for device in map.values() {
                devices.insert(format!("{:?}", device));
            }
        }

        if let Some(ranges) = &self.layer_ranges {
            for range in ranges {
                devices.insert(format!("{:?}", range.device));
            }
        }

        devices.len()
    }

    /// Checks that mistral.rs can apply this configuration in this build.
    ///
    /// Model loading runs the same check, and also rejects layer ranges that end past the
    /// model's last layer. The rules:
    ///
    /// - Every range is non-empty (`start_layer < end_layer`; `end_layer` is exclusive).
    /// - Ranges are contiguous from layer 0, without gaps or overlaps.
    /// - Every range names a concrete device; GPU ranges are all CUDA or all Metal, and CPU
    ///   ranges come after every GPU range.
    /// - `device` is `Auto`, or agrees with the ranges' devices.
    /// - Every device is compiled into this build (`cuda` or `metal` feature).
    /// - One CUDA device, as `device` or as a single GPU range, is ordinal 0.
    /// - `device_map` is unset.
    ///
    /// # Errors
    ///
    /// Returns [`MistralRsError::InvalidConfig`] naming the broken rule, or
    /// [`MistralRsError::DeviceNotAvailable`] for a device this build does not have.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::{Device, DeviceConfig, LayerDeviceRange};
    ///
    /// let overlapping = DeviceConfig::multi_gpu(vec![
    ///     LayerDeviceRange::new(0, 16, Device::Cpu),
    ///     LayerDeviceRange::new(12, 28, Device::Cpu),
    /// ]);
    /// assert!(overlapping.validate().is_err());
    /// assert!(DeviceConfig::new(Device::Cpu).validate().is_ok());
    /// ```
    pub fn validate(&self) -> Result<()> {
        let invalid = |reason: String, suggestion: &str| {
            MistralRsError::invalid_config("device.layer_ranges", reason, suggestion)
        };
        // The deprecated field is read only to reject it.
        #[allow(deprecated)]
        let device_map = &self.device_map;
        if device_map.as_ref().is_some_and(|map| !map.is_empty()) {
            return Err(MistralRsError::invalid_config(
                "device.device_map",
                "mistral.rs places layers by index, not by name",
                "Use DeviceConfig::with_layer_range or DeviceConfig::multi_gpu",
            ));
        }
        self.device.check_compiled()?;
        let ranges = self.layer_ranges.as_deref().unwrap_or_default();
        let mut next = 0;
        let mut gpu: Option<Device> = None;
        let mut gpu_ranges = 0;
        let mut cpu_seen = false;
        for (index, range) in ranges.iter().enumerate() {
            let (start, end) = (range.start_layer, range.end_layer);
            if start >= end {
                return Err(invalid(
                    format!("layer range {index} ({start}..{end}) is empty"),
                    "end_layer is exclusive and must be greater than start_layer",
                ));
            }
            if start < next {
                return Err(invalid(
                    format!(
                        "layer range {index} ({start}..{end}) overlaps the previous range, which ends at layer {next}"
                    ),
                    "Start each range where the previous one ends",
                ));
            }
            if start > next {
                return Err(invalid(
                    format!("layers {next}..{start} are in no range"),
                    "Ranges must be contiguous from layer 0; layers after the last GPU range run on the CPU",
                ));
            }
            match range.device {
                Device::Auto => {
                    return Err(invalid(
                        format!("layer range {index} has no concrete device"),
                        "Give each range Device::Cpu, Device::Cuda(n) or Device::Metal",
                    ));
                }
                Device::Cpu => cpu_seen = true,
                Device::Cuda(_) | Device::Metal => {
                    if cpu_seen {
                        return Err(invalid(
                            format!("layer range {index} is on a GPU after a CPU range"),
                            "mistral.rs runs CPU layers last; move the CPU ranges to the end",
                        ));
                    }
                    if gpu.is_some_and(|kind| {
                        !matches!(
                            (kind, range.device),
                            (Device::Cuda(_), Device::Cuda(_)) | (Device::Metal, Device::Metal)
                        )
                    }) {
                        return Err(invalid(
                            format!("layer range {index} mixes CUDA and Metal devices"),
                            "Put every GPU range on CUDA devices, or every one on Metal",
                        ));
                    }
                    range.device.check_compiled()?;
                    gpu = Some(range.device);
                    gpu_ranges += 1;
                }
            }
            next = end;
        }
        let agrees = match (self.device, gpu) {
            (Device::Auto, _) | (Device::Cpu, None) => true,
            (Device::Cuda(_), Some(Device::Cuda(_))) | (Device::Metal, Some(Device::Metal)) => true,
            (Device::Cuda(_) | Device::Metal, None) => ranges.is_empty(),
            (Device::Cpu | Device::Cuda(_) | Device::Metal, Some(_)) => false,
        };
        if !agrees {
            return Err(MistralRsError::invalid_config(
                "device.device",
                format!("device {:?} disagrees with the layer ranges' devices", self.device),
                "Set the device to Device::Auto when the layer ranges place the model",
            ));
        }
        // The engine loads a single device's layers on its main device, which is CUDA 0.
        let single = match (ranges.is_empty(), gpu_ranges, gpu) {
            (true, _, _) => Some(self.device),
            (false, 1, device) => device,
            (false, _, _) => None,
        };
        if let Some(Device::Cuda(ordinal @ 1..)) = single {
            return Err(MistralRsError::invalid_config(
                "device",
                format!(
                    "mistral.rs 0.8.1 loads a model on one GPU only on CUDA device 0, not {ordinal}"
                ),
                format!(
                    "Set CUDA_VISIBLE_DEVICES={ordinal} and use Device::Cuda(0), or split layers across GPUs with DeviceConfig::multi_gpu"
                ),
            ));
        }
        Ok(())
    }

    /// Resolves the mistral.rs device mapping; `layer_count` is the model's number of
    /// repeating layers, known when layer ranges are set.
    pub(crate) fn placement(
        &self,
        auto: AutoDeviceMapParams,
        layer_count: Option<usize>,
    ) -> Result<Placement> {
        self.validate()?;
        let ranges = self.layer_ranges.as_deref().unwrap_or_default();
        if let (Some(last), Some(count)) = (ranges.last(), layer_count)
            && last.end_layer > count
        {
            return Err(MistralRsError::invalid_config(
                "device.layer_ranges",
                format!(
                    "the layer ranges end at layer {}, but the model has {count} layers",
                    last.end_layer
                ),
                format!("End the last range at layer {count} or before"),
            ));
        }
        let gpu_layers: Vec<DeviceLayerMapMetadata> = ranges
            .iter()
            .filter_map(|range| {
                let layers = range.end_layer - range.start_layer;
                match range.device {
                    Device::Cuda(ordinal) => Some(DeviceLayerMapMetadata { ordinal, layers }),
                    Device::Metal => Some(DeviceLayerMapMetadata { ordinal: 0, layers }),
                    Device::Cpu | Device::Auto => None,
                }
            })
            .collect();
        let dummy = DeviceMapSetting::dummy();
        let placement = match (ranges.is_empty(), gpu_layers.is_empty(), self.device) {
            (false, true, _) => Placement { mapping: dummy, force_cpu: true },
            (false, false, _) => Placement {
                mapping: DeviceMapSetting::Map(DeviceMapMetadata::from_num_device_layers(
                    gpu_layers,
                )),
                force_cpu: false,
            },
            (true, _, Device::Auto) => {
                Placement { mapping: DeviceMapSetting::Auto(auto), force_cpu: false }
            }
            (true, _, Device::Cpu) => Placement { mapping: dummy, force_cpu: true },
            (true, _, Device::Cuda(_) | Device::Metal) => {
                Placement { mapping: dummy, force_cpu: false }
            }
        };
        debug!(device = ?self.device, placement = ?placement, "device placement resolved");
        Ok(placement)
    }
}

/// Device selection
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Device {
    /// Auto-detect best available device
    #[default]
    Auto,
    /// CPU
    Cpu,
    /// CUDA GPU with index
    Cuda(usize),
    /// Apple Metal
    Metal,
}

impl Device {
    /// Fails when this build of mistral.rs cannot use the device.
    fn check_compiled(self) -> Result<()> {
        match self {
            Device::Auto | Device::Cpu => Ok(()),
            // With `metal` compiled in, mistral.rs's main device is Metal even when `cuda` is.
            Device::Cuda(_) if cfg!(feature = "cuda") && !cfg!(feature = "metal") => Ok(()),
            Device::Metal if cfg!(feature = "metal") => Ok(()),
            Device::Cuda(ordinal) => {
                Err(MistralRsError::device_not_available(format!("CUDA:{ordinal}")))
            }
            Device::Metal => Err(MistralRsError::device_not_available("Metal")),
        }
    }
}

/// ISQ (In-Situ Quantization) configuration
#[derive(Debug, Clone)]
pub struct IsqConfig {
    /// Quantization level
    pub level: QuantizationLevel,
    /// Per-layer overrides (optional)
    pub layer_overrides: Option<HashMap<String, QuantizationLevel>>,
}

impl IsqConfig {
    /// Create a new ISQ config with the specified level
    pub fn new(level: QuantizationLevel) -> Self {
        Self { level, layer_overrides: None }
    }

    /// Create an ISQ config with layer overrides
    pub fn with_overrides(
        level: QuantizationLevel,
        overrides: HashMap<String, QuantizationLevel>,
    ) -> Self {
        Self { level, layer_overrides: Some(overrides) }
    }
}

/// Quantization level for ISQ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantizationLevel {
    /// 4-bit quantization (variant 0)
    Q4_0,
    /// 4-bit quantization (variant 1)
    Q4_1,
    /// 5-bit quantization (variant 0)
    Q5_0,
    /// 5-bit quantization (variant 1)
    Q5_1,
    /// 8-bit quantization (variant 0)
    Q8_0,
    /// 8-bit quantization (variant 1)
    Q8_1,
    /// 2-bit K-quant
    Q2K,
    /// 3-bit K-quant
    Q3K,
    /// 4-bit K-quant
    Q4K,
    /// 5-bit K-quant
    Q5K,
    /// 6-bit K-quant
    Q6K,
}

impl QuantizationLevel {
    /// The mistral.rs ISQ type for this level.
    pub(crate) fn isq_type(self) -> IsqType {
        match self {
            QuantizationLevel::Q4_0 => IsqType::Q4_0,
            QuantizationLevel::Q4_1 => IsqType::Q4_1,
            QuantizationLevel::Q5_0 => IsqType::Q5_0,
            QuantizationLevel::Q5_1 => IsqType::Q5_1,
            QuantizationLevel::Q8_0 => IsqType::Q8_0,
            QuantizationLevel::Q8_1 => IsqType::Q8_1,
            QuantizationLevel::Q2K => IsqType::Q2K,
            QuantizationLevel::Q3K => IsqType::Q3K,
            QuantizationLevel::Q4K => IsqType::Q4K,
            QuantizationLevel::Q5K => IsqType::Q5K,
            QuantizationLevel::Q6K => IsqType::Q6K,
        }
    }
}

/// LoRA/X-LoRA adapter configuration
#[derive(Debug, Clone)]
pub struct AdapterConfig {
    /// Adapter type
    pub adapter_type: AdapterType,
    /// Primary adapter source (HuggingFace ID or local path)
    pub adapter_source: String,
    /// Additional adapter IDs for multi-adapter LoRA
    pub additional_adapters: Vec<String>,
    /// Adapter ordering file (for X-LoRA)
    pub ordering: Option<PathBuf>,
    /// Target non-granular index for X-LoRA (optional)
    pub tgt_non_granular_index: Option<usize>,
}

impl AdapterConfig {
    /// Create a LoRA adapter config with a single adapter
    ///
    /// # Arguments
    ///
    /// * `source` - HuggingFace adapter ID or local path to adapter weights
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::AdapterConfig;
    ///
    /// let config = AdapterConfig::lora("username/my-lora-adapter");
    /// ```
    pub fn lora(source: impl Into<String>) -> Self {
        Self {
            adapter_type: AdapterType::LoRA,
            adapter_source: source.into(),
            additional_adapters: Vec::new(),
            ordering: None,
            tgt_non_granular_index: None,
        }
    }

    /// Create a LoRA adapter config with multiple adapters
    ///
    /// # Arguments
    ///
    /// * `adapters` - Iterator of HuggingFace adapter IDs or local paths
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::AdapterConfig;
    ///
    /// let config = AdapterConfig::lora_multi(vec![
    ///     "username/adapter1",
    ///     "username/adapter2",
    /// ]);
    /// ```
    pub fn lora_multi(adapters: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut adapters: Vec<String> = adapters.into_iter().map(|s| s.into()).collect();
        let primary = adapters.remove(0);
        Self {
            adapter_type: AdapterType::LoRA,
            adapter_source: primary,
            additional_adapters: adapters,
            ordering: None,
            tgt_non_granular_index: None,
        }
    }

    /// Create an X-LoRA adapter config with dynamic adapter mixing
    ///
    /// # Arguments
    ///
    /// * `source` - HuggingFace X-LoRA model ID or local path
    /// * `ordering` - Path to the ordering JSON file that specifies adapter configuration
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::AdapterConfig;
    /// use std::path::PathBuf;
    ///
    /// let config = AdapterConfig::xlora(
    ///     "username/my-xlora-model",
    ///     PathBuf::from("ordering.json")
    /// );
    /// ```
    pub fn xlora(source: impl Into<String>, ordering: PathBuf) -> Self {
        Self {
            adapter_type: AdapterType::XLoRA,
            adapter_source: source.into(),
            additional_adapters: Vec::new(),
            ordering: Some(ordering),
            tgt_non_granular_index: None,
        }
    }

    /// Set the target non-granular index for X-LoRA
    ///
    /// This is used for X-LoRA models to specify which adapter to use
    /// for non-granular (global) scaling.
    pub fn with_tgt_non_granular_index(mut self, index: usize) -> Self {
        self.tgt_non_granular_index = Some(index);
        self
    }

    /// Add additional adapters for multi-adapter LoRA
    pub fn with_additional_adapters(
        mut self,
        adapters: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.additional_adapters.extend(adapters.into_iter().map(|s| s.into()));
        self
    }

    /// Get all adapter IDs (primary + additional)
    pub fn all_adapter_ids(&self) -> Vec<String> {
        let mut ids = vec![self.adapter_source.clone()];
        ids.extend(self.additional_adapters.clone());
        ids
    }

    /// Check if this is a multi-adapter configuration
    pub fn is_multi_adapter(&self) -> bool {
        !self.additional_adapters.is_empty()
    }
}

/// Adapter type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterType {
    /// Standard LoRA adapter
    LoRA,
    /// X-LoRA with dynamic adapter mixing
    XLoRA,
}

impl std::fmt::Display for AdapterType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdapterType::LoRA => write!(f, "LoRA"),
            AdapterType::XLoRA => write!(f, "X-LoRA"),
        }
    }
}

/// MatFormer configuration for Gemma 3n models.
///
/// MatFormer (Matryoshka Transformer) allows creating smaller model variants
/// from a larger model by selecting specific "slices" of the model.
///
/// # Example
///
/// ```rust
/// use adk_mistralrs::MatFormerConfig;
///
/// // Simple configuration with just target size
/// let config = MatFormerConfig::new("2b");
///
/// // Configuration with custom config file
/// let config = MatFormerConfig::with_config_path(
///     "4b",
///     "/path/to/matformer_config.csv"
/// );
/// ```
#[derive(Debug, Clone)]
pub struct MatFormerConfig {
    /// Target model size/slice name (e.g., "2b", "4b", "E2B", "E4B")
    pub target_size: String,
    /// Optional path to MatFormer configuration CSV file
    pub config_path: Option<PathBuf>,
}

impl MatFormerConfig {
    /// Create a new MatFormer config with target size.
    ///
    /// # Arguments
    ///
    /// * `target_size` - The target model size or slice name (e.g., "2b", "4b")
    pub fn new(target_size: impl Into<String>) -> Self {
        Self { target_size: target_size.into(), config_path: None }
    }

    /// Create a MatFormer config with a custom configuration file.
    ///
    /// # Arguments
    ///
    /// * `target_size` - The target model size or slice name
    /// * `config_path` - Path to the MatFormer configuration CSV file
    pub fn with_config_path(
        target_size: impl Into<String>,
        config_path: impl Into<PathBuf>,
    ) -> Self {
        Self { target_size: target_size.into(), config_path: Some(config_path.into()) }
    }

    /// Set the configuration file path.
    pub fn config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_builder() {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface("test/model"))
            .architecture(ModelArchitecture::Plain)
            .dtype(DataType::Auto)
            .temperature(0.7)
            .top_p(0.9)
            .max_tokens(1024)
            .paged_attention(true)
            .build();

        assert!(matches!(config.model_source, ModelSource::HuggingFace(_)));
        assert_eq!(config.architecture, ModelArchitecture::Plain);
        assert_eq!(config.dtype, DataType::Auto);
        assert_eq!(config.temperature, Some(0.7));
        assert_eq!(config.top_p, Some(0.9));
        assert_eq!(config.max_tokens, Some(1024));
        assert!(config.paged_attention);
    }

    #[test]
    fn test_model_source_variants() {
        let hf = ModelSource::huggingface("org/model");
        assert!(matches!(hf, ModelSource::HuggingFace(_)));

        let local = ModelSource::local("/path/to/model");
        assert!(matches!(local, ModelSource::Local(_)));

        let gguf = ModelSource::gguf("/path/to/model.gguf");
        assert!(matches!(gguf, ModelSource::Gguf(_)));

        let uqff = ModelSource::uqff("/path/to/model.uqff");
        assert!(matches!(uqff, ModelSource::Uqff(_)));
    }

    #[test]
    fn test_all_architecture_variants() {
        let variants = [
            ModelArchitecture::Plain,
            ModelArchitecture::Vision,
            ModelArchitecture::Diffusion,
            ModelArchitecture::Speech,
            ModelArchitecture::Embedding,
            ModelArchitecture::XLora,
            ModelArchitecture::Lora,
        ];
        assert_eq!(variants.len(), 7);
    }

    #[test]
    fn test_all_dtype_variants() {
        let variants = [DataType::F32, DataType::F16, DataType::BF16, DataType::Auto];
        assert_eq!(variants.len(), 4);
    }

    #[test]
    fn test_all_device_variants() {
        let variants = [Device::Auto, Device::Cpu, Device::Cuda(0), Device::Cuda(1), Device::Metal];
        assert_eq!(variants.len(), 5);
    }

    #[test]
    fn test_all_quantization_variants() {
        let variants = [
            QuantizationLevel::Q4_0,
            QuantizationLevel::Q4_1,
            QuantizationLevel::Q5_0,
            QuantizationLevel::Q5_1,
            QuantizationLevel::Q8_0,
            QuantizationLevel::Q8_1,
            QuantizationLevel::Q2K,
            QuantizationLevel::Q3K,
            QuantizationLevel::Q4K,
            QuantizationLevel::Q5K,
            QuantizationLevel::Q6K,
        ];
        assert_eq!(variants.len(), 11);
    }

    #[test]
    fn test_isq_config() {
        let config = IsqConfig::new(QuantizationLevel::Q4_0);
        assert_eq!(config.level, QuantizationLevel::Q4_0);
        assert!(config.layer_overrides.is_none());

        let mut overrides = HashMap::new();
        overrides.insert("layer1".to_string(), QuantizationLevel::Q8_0);
        let config_with_overrides = IsqConfig::with_overrides(QuantizationLevel::Q4_0, overrides);
        assert!(config_with_overrides.layer_overrides.is_some());
    }

    #[test]
    fn test_adapter_config() {
        let lora = AdapterConfig::lora("path/to/adapter");
        assert_eq!(lora.adapter_type, AdapterType::LoRA);
        assert!(lora.ordering.is_none());
        assert!(!lora.is_multi_adapter());
        assert_eq!(lora.all_adapter_ids(), vec!["path/to/adapter"]);

        let xlora = AdapterConfig::xlora("path/to/adapter", PathBuf::from("ordering.json"));
        assert_eq!(xlora.adapter_type, AdapterType::XLoRA);
        assert!(xlora.ordering.is_some());

        // Test multi-adapter LoRA
        let multi_lora = AdapterConfig::lora_multi(vec!["adapter1", "adapter2", "adapter3"]);
        assert_eq!(multi_lora.adapter_type, AdapterType::LoRA);
        assert!(multi_lora.is_multi_adapter());
        assert_eq!(multi_lora.all_adapter_ids(), vec!["adapter1", "adapter2", "adapter3"]);

        // Test with_additional_adapters
        let extended =
            AdapterConfig::lora("primary").with_additional_adapters(vec!["secondary", "tertiary"]);
        assert_eq!(extended.all_adapter_ids(), vec!["primary", "secondary", "tertiary"]);

        // Test X-LoRA with tgt_non_granular_index
        let xlora_with_index = AdapterConfig::xlora("xlora-model", PathBuf::from("order.json"))
            .with_tgt_non_granular_index(2);
        assert_eq!(xlora_with_index.tgt_non_granular_index, Some(2));
    }

    #[test]
    fn test_adapter_type_display() {
        assert_eq!(format!("{}", AdapterType::LoRA), "LoRA");
        assert_eq!(format!("{}", AdapterType::XLoRA), "X-LoRA");
    }

    #[test]
    fn test_matformer_config() {
        // Test simple creation
        let config = MatFormerConfig::new("2b");
        assert_eq!(config.target_size, "2b");
        assert!(config.config_path.is_none());

        // Test with config path
        let config_with_path = MatFormerConfig::with_config_path("4b", "/path/to/config.csv");
        assert_eq!(config_with_path.target_size, "4b");
        assert!(config_with_path.config_path.is_some());
        assert_eq!(config_with_path.config_path.unwrap(), PathBuf::from("/path/to/config.csv"));

        // Test builder pattern
        let config_builder = MatFormerConfig::new("E2B").config_path("/custom/path.csv");
        assert_eq!(config_builder.target_size, "E2B");
        assert!(config_builder.config_path.is_some());
    }

    #[test]
    fn test_matformer_in_config() {
        let config = MistralRsConfig::builder()
            .model_source(ModelSource::huggingface("google/gemma-3n-E4B-it"))
            .architecture(ModelArchitecture::Vision)
            .matformer(MatFormerConfig::new("E4B"))
            .build();

        assert!(config.matformer.is_some());
        assert_eq!(config.matformer.as_ref().unwrap().target_size, "E4B");
    }

    #[test]
    fn data_types_map_to_mistralrs_dtypes() {
        assert!(matches!(DataType::BF16.model_dtype(), ModelDType::BF16));
        assert!(matches!(DataType::Auto.model_dtype(), ModelDType::Auto));
        assert!(matches!(QuantizationLevel::Q4K.isq_type(), IsqType::Q4K));
    }

    #[test]
    fn test_device_config_single() {
        let config = DeviceConfig::new(Device::Cuda(0));
        assert_eq!(config.device, Device::Cuda(0));
        assert!(!config.is_multi_device());
        assert_eq!(config.device_count(), 1);
    }

    #[test]
    // The deprecated device map is still accepted by the type and rejected on validation.
    #[allow(deprecated)]
    fn a_device_map_by_layer_name_is_rejected() {
        let mut map = HashMap::new();
        map.insert("layer1".to_string(), Device::Cpu);
        let config = DeviceConfig::with_map(Device::Auto, map);
        assert!(config.is_multi_device());
        let error = config.validate().unwrap_err();
        assert!(
            matches!(error, MistralRsError::InvalidConfig { ref field, .. } if field == "device.device_map")
        );
    }

    fn ranges(ranges: &[(usize, usize, Device)]) -> DeviceConfig {
        DeviceConfig::multi_gpu(
            ranges
                .iter()
                .map(|&(start, end, device)| LayerDeviceRange::new(start, end, device))
                .collect(),
        )
    }

    fn reason(config: &DeviceConfig) -> String {
        match config.validate() {
            Err(MistralRsError::InvalidConfig { reason, .. }) => reason,
            other => panic!("expected an invalid configuration, got {other:?}"),
        }
    }

    #[test]
    fn invalid_layer_ranges_are_rejected_with_the_broken_rule() {
        assert!(reason(&ranges(&[(4, 4, Device::Cpu)])).contains("is empty"));
        assert!(
            reason(&ranges(&[(0, 16, Device::Cpu), (12, 28, Device::Cpu)])).contains("overlaps")
        );
        assert!(
            reason(&ranges(&[(0, 8, Device::Cpu), (10, 28, Device::Cpu)]))
                .contains("8..10 are in no range")
        );
        assert!(reason(&ranges(&[(2, 28, Device::Cpu)])).contains("0..2 are in no range"));
        assert!(reason(&ranges(&[(0, 28, Device::Auto)])).contains("no concrete device"));
        assert!(
            reason(&ranges(&[(0, 8, Device::Cpu), (8, 28, Device::Cuda(0))]))
                .contains("after a CPU range")
        );
        assert!(ranges(&[(0, 14, Device::Cpu), (14, 28, Device::Cpu)]).validate().is_ok());
    }

    #[test]
    fn a_device_this_build_lacks_is_not_available() {
        if !cfg!(feature = "cuda") {
            assert!(matches!(
                DeviceConfig::new(Device::Cuda(0)).validate(),
                Err(MistralRsError::DeviceNotAvailable { .. })
            ));
            assert!(matches!(
                ranges(&[(0, 14, Device::Cuda(0)), (14, 28, Device::Cuda(1))]).validate(),
                Err(MistralRsError::DeviceNotAvailable { .. })
            ));
        }
        if !cfg!(feature = "metal") {
            assert!(matches!(
                DeviceConfig::new(Device::Metal).validate(),
                Err(MistralRsError::DeviceNotAvailable { .. })
            ));
        }
    }

    #[test]
    fn placement_follows_the_device() {
        let auto = AutoDeviceMapParams::Text { max_seq_len: 2048, max_batch_size: 1 };

        let cpu = DeviceConfig::new(Device::Cpu).placement(auto.clone(), None).unwrap();
        assert!(cpu.force_cpu);
        assert!(
            matches!(cpu.mapping, DeviceMapSetting::Map(ref map) if map.device_layers().is_none())
        );

        let automatic = DeviceConfig::new(Device::Auto).placement(auto.clone(), None).unwrap();
        assert!(!automatic.force_cpu);
        assert!(
            matches!(automatic.mapping, DeviceMapSetting::Auto(ref params) if params.max_seq_len() == 2048)
        );

        let host_ranges =
            ranges(&[(0, 28, Device::Cpu)]).placement(auto.clone(), Some(28)).unwrap();
        assert!(host_ranges.force_cpu);
    }

    #[test]
    fn layer_ranges_past_the_models_last_layer_are_rejected() {
        let auto = AutoDeviceMapParams::default_text();
        let error = ranges(&[(0, 40, Device::Cpu)]).placement(auto, Some(28)).unwrap_err();
        assert!(
            matches!(error, MistralRsError::InvalidConfig { ref reason, .. } if reason.contains("end at layer 40, but the model has 28 layers")),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_layer_count_comes_from_config_json() {
        let dir = std::env::temp_dir().join(format!("adk-mistralrs-layers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"text_config": {"num_hidden_layers": 36}}"#)
            .unwrap();
        let count = ModelSource::local(&dir).layer_count().await;
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(count.unwrap(), 36);
    }

    #[tokio::test]
    async fn num_ctx_sets_the_auto_memory_plan_and_paged_attention_needs_a_gpu() {
        let config = MistralRsConfig::builder().num_ctx(8192).build();
        let settings = config.load_settings(false).await.unwrap();
        assert!(
            matches!(settings.placement.mapping, DeviceMapSetting::Auto(ref params) if params.max_seq_len() == 8192)
        );

        let config = MistralRsConfig::builder()
            .device(DeviceConfig::new(Device::Cpu))
            .paged_attention(true)
            .build();
        assert!(matches!(
            config.load_settings(false).await,
            Err(MistralRsError::InvalidConfig { ref field, .. }) if field == "paged_attention"
        ));
    }

    #[test]
    fn test_device_config_multi_gpu() {
        let config = DeviceConfig::multi_gpu(vec![
            LayerDeviceRange::new(0, 16, Device::Cuda(0)),
            LayerDeviceRange::new(16, 32, Device::Cuda(1)),
        ]);

        assert!(config.is_multi_device());
        assert!(config.layer_ranges.is_some());
        assert_eq!(config.layer_ranges.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn test_device_config_with_layer_range() {
        let config = DeviceConfig::new(Device::Auto)
            .with_layer_range(0, 10, Device::Cuda(0))
            .with_layer_range(10, 20, Device::Cuda(1))
            .with_layer_range(20, 30, Device::Metal);

        assert!(config.is_multi_device());
        assert_eq!(config.layer_ranges.as_ref().unwrap().len(), 3);
    }

    #[test]
    fn test_layer_device_range() {
        let range = LayerDeviceRange::new(0, 16, Device::Cuda(0));
        assert_eq!(range.start_layer, 0);
        assert_eq!(range.end_layer, 16);
        assert_eq!(range.device, Device::Cuda(0));
    }
}
