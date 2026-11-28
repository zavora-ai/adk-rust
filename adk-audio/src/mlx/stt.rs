//! MLX STT provider for Apple Silicon.

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;

use crate::error::{AudioError, AudioResult};
use crate::frame::AudioFrame;
use crate::registry::LocalModelRegistry;
use crate::traits::{SttOptions, SttProvider, Transcript};

use super::checkpoint::{self, Checkpoint, WhisperDims};
use super::config::MlxSttConfig;
use super::tokenizer;

/// MLX-based STT provider using Metal GPU on Apple Silicon.
///
/// Runs Whisper models locally via `mlx-rs` with unified memory.
/// Supports 16kHz mono input; audio is resampled automatically if needed.
pub struct MlxSttProvider {
    #[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
    config: MlxSttConfig,
    #[allow(dead_code)]
    model_path: std::path::PathBuf,
    #[allow(dead_code)] // Used when full inference is wired
    checkpoint: Checkpoint,
    #[allow(dead_code)] // Used when full inference is wired
    tokenizer: tokenizers::Tokenizer,
}

#[cold]
#[cfg_attr(all(target_os = "macos", target_arch = "aarch64"), allow(dead_code))]
pub(crate) fn unsupported_platform() -> AudioError {
    AudioError::Stt {
        provider: "MLX".into(),
        message: "MLX inference requires Apple Silicon (aarch64-apple-darwin); use whisper-onnx \
                  or a cloud STT provider"
            .into(),
    }
}

impl MlxSttProvider {
    /// Create a test instance without downloading a model.
    #[doc(hidden)]
    pub fn with_dummy() -> Self {
        Self {
            config: MlxSttConfig::default(),
            model_path: std::path::PathBuf::from("/tmp/model"),
            checkpoint: Checkpoint {
                dims: WhisperDims {
                    n_mels: 80,
                    n_audio_ctx: 1500,
                    n_audio_state: 384,
                    n_audio_head: 6,
                    n_audio_layer: 4,
                    n_vocab: 51865,
                    n_text_ctx: 448,
                    n_text_state: 384,
                    n_text_head: 6,
                    n_text_layer: 4,
                },
                weights: std::path::PathBuf::from("/tmp/model/weights.safetensors"),
            },
            tokenizer: tokenizers::Tokenizer::new(tokenizers::models::bpe::BPE::default()),
        }
    }

    /// Load model from HuggingFace Hub or local cache.
    pub async fn new(config: MlxSttConfig, registry: &LocalModelRegistry) -> AudioResult<Self> {
        let model_path = registry.get_or_download(&config.model_id).await?;
        let checkpoint = checkpoint::inspect(&model_path)?;
        let tokenizer = tokenizer::resolve_tokenizer(&model_path, &checkpoint.dims).await?;
        Ok(Self { config, model_path, checkpoint, tokenizer })
    }

    /// Convenience: load default Whisper large-v3-turbo with default registry.
    pub async fn default_whisper() -> AudioResult<Self> {
        let registry = LocalModelRegistry::default();
        Self::new(MlxSttConfig::default(), &registry).await
    }
}

#[async_trait]
impl SttProvider for MlxSttProvider {
    async fn transcribe(&self, audio: &AudioFrame, _opts: &SttOptions) -> AudioResult<Transcript> {
        // Convert PCM16 to f32 normalized samples
        let samples: Vec<f32> = audio.samples().iter().map(|&s| s as f32 / 32768.0).collect();

        if samples.is_empty() {
            return Err(AudioError::Stt {
                provider: "MLX".into(),
                message: "empty audio input".into(),
            });
        }

        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            return Err(unsupported_platform());
        }

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            // Compute log-mel spectrogram
            let mel = super::mel::compute_log_mel_spectrogram(&samples, self.config.sample_rate)?;

            // TODO: Full MLX Whisper inference pipeline requires loading encoder/decoder
            // weights into mlx_rs arrays and running the forward pass on Metal GPU.
            // This requires Whisper-specific architecture code.
            // For now, return a placeholder indicating spectrogram dimensions.
            Err(AudioError::Stt {
                provider: "MLX".into(),
                message: format!(
                    "MLX Whisper inference is not yet implemented — use a cloud STT provider \
                     instead. mel spectrogram {}×{} frames. Model at: {}",
                    mel.n_frames,
                    mel.n_mels,
                    self.model_path.display()
                ),
            })
        }
    }

    async fn transcribe_stream(
        &self,
        _audio: Pin<Box<dyn Stream<Item = AudioFrame> + Send>>,
        _opts: &SttOptions,
    ) -> AudioResult<crate::TranscriptStream> {
        Err(AudioError::Stt {
            provider: "MLX".into(),
            message: "streaming transcription not yet implemented; call `transcribe` with the \
                      buffered audio"
                .into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_platform_message() {
        let msg = unsupported_platform().to_string();
        assert!(msg.contains("requires Apple Silicon (aarch64-apple-darwin)"), "msg: {msg}");
        assert!(msg.contains("whisper-onnx"), "msg: {msg}");
        assert_eq!(
            msg,
            "STT error (MLX): MLX inference requires Apple Silicon (aarch64-apple-darwin); use \
             whisper-onnx or a cloud STT provider"
        );
    }

    #[tokio::test]
    async fn transcribe_stream_returns_explicit_unimplemented_error() {
        let provider = MlxSttProvider::with_dummy();

        let result = provider
            .transcribe_stream(Box::pin(futures::stream::empty()), &SttOptions::default())
            .await;

        match result {
            Err(AudioError::Stt { provider, message }) => {
                assert_eq!(provider, "MLX");
                assert!(message.contains("not yet implemented"));
            }
            Err(err) => panic!("unexpected audio error: {err}"),
            Ok(_) => panic!("expected explicit STT error"),
        }
    }

    struct TempCache {
        cache_dir: std::path::PathBuf,
    }

    impl TempCache {
        fn new(name: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let cache_dir = std::env::temp_dir()
                .join(format!("adk-audio-mlx-stt-{}-{name}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&cache_dir);
            std::fs::create_dir_all(&cache_dir).unwrap();
            Self { cache_dir }
        }

        fn model_dir(&self, slug: &str) -> std::path::PathBuf {
            let dir = self.cache_dir.join(slug);
            std::fs::create_dir_all(&dir).unwrap();
            let cfg = r#"{"n_mels":80,"n_audio_ctx":1500,"n_audio_state":384,"n_audio_head":6,"n_audio_layer":4,"n_vocab":51865,"n_text_ctx":448,"n_text_state":384,"n_text_head":6,"n_text_layer":4}"#;
            std::fs::write(dir.join("config.json"), cfg).unwrap();
            dir
        }
    }

    impl Drop for TempCache {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.cache_dir);
        }
    }

    #[tokio::test]
    async fn new_loads_local_checkpoint_and_tokenizer() {
        let cache = TempCache::new("ok");
        let model_dir = cache.model_dir("test-org--whisper-tiny");

        let header =
            br#"{"encoder.conv1.weight":{"dtype":"F16","shape":[1],"data_offsets":[0,2]}}"#;
        let mut weights = Vec::with_capacity(8 + header.len() + 2);
        weights.extend_from_slice(&(header.len() as u64).to_le_bytes());
        weights.extend_from_slice(header);
        weights.extend_from_slice(&[0u8, 0u8]);
        std::fs::write(model_dir.join("weights.safetensors"), weights).unwrap();

        tokenizers::Tokenizer::new(tokenizers::models::bpe::BPE::default())
            .save(model_dir.join("tokenizer.json"), false)
            .unwrap();

        let registry = LocalModelRegistry::new(&cache.cache_dir);
        let config =
            MlxSttConfig { model_id: "test-org/whisper-tiny".into(), ..Default::default() };

        let provider = MlxSttProvider::new(config, &registry).await.expect("new should succeed");
        assert_eq!(provider.checkpoint.dims.n_vocab, 51865);
        assert!(provider.checkpoint.weights.ends_with("weights.safetensors"));
    }

    #[tokio::test]
    async fn new_rejects_npz_checkpoint() {
        let cache = TempCache::new("npz");
        let model_dir = cache.model_dir("test-org--whisper-npz");
        std::fs::write(model_dir.join("weights.npz"), b"PK\x03\x04").unwrap();

        let registry = LocalModelRegistry::new(&cache.cache_dir);
        let config = MlxSttConfig { model_id: "test-org/whisper-npz".into(), ..Default::default() };

        let err = match MlxSttProvider::new(config, &registry).await {
            Err(err) => err,
            Ok(_) => panic!("npz must fail"),
        };
        assert!(err.to_string().contains("weights.npz"), "err: {err}");
    }
}
