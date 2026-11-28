//! MLX local inference backend for Apple Silicon.
//!
//! Provides `MlxTtsProvider` and `MlxSttProvider` for on-device TTS and STT.
//! On Apple Silicon (`aarch64-apple-darwin`), `mlx-rs` is enabled for Metal GPU
//! inference; on other platforms, `MlxSttProvider::transcribe` returns an
//! actionable platform error.
//!
//! Requires the `mlx` feature flag.

#[allow(dead_code)] // used from Task 3 onward
mod checkpoint;
mod config;
mod mel;
mod stt;
mod tts;

pub use config::{MlxQuantization, MlxSttConfig, MlxTtsConfig};
pub use mel::compute_log_mel_spectrogram;
pub use stt::MlxSttProvider;
pub use tts::MlxTtsProvider;
