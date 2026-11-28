//! Live on-device speech recognition on Apple Silicon MLX: Whisper checkpoints
//! load and transcribe audio using Metal GPU inference. Ignored by default, since
//! the default model (`mlx-community/whisper-large-v3-turbo`) downloads about
//! 1.6 GB. Put model files under
//! `$ADK_AUDIO_MODEL_DIR/mlx-community--whisper-large-v3-turbo`, or leave the
//! variable unset to let `LocalModelRegistry` download into the Hugging Face
//! cache.
//!
//! ```text
//! ADK_AUDIO_MODEL_DIR=/path/to/models cargo nextest run -p adk-audio --features mlx \
//!     --test mlx_stt_live_tests --run-ignored only --no-capture
//! ```

#![cfg(feature = "mlx")]

use adk_audio::{LocalModelRegistry, MlxSttConfig, MlxSttProvider};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "downloads mlx-community/whisper-large-v3-turbo (about 1.6 GB)"]
async fn default_model_loads() {
    let result = match std::env::var("ADK_AUDIO_MODEL_DIR") {
        Ok(dir) => {
            let registry = LocalModelRegistry::new(dir);
            MlxSttProvider::new(MlxSttConfig::default(), &registry).await
        }
        Err(_) => MlxSttProvider::default_whisper().await,
    };
    let _stt =
        result.expect("default Whisper model should inspect checkpoint and resolve tokenizer");
}
