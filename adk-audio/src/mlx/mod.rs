//! MLX local inference backend for Apple Silicon.
//!
//! Provides `MlxTtsProvider` and `MlxSttProvider` for on-device TTS and STT.
//! On Apple Silicon (`aarch64-apple-darwin`), `mlx-rs` is enabled for Metal GPU
//! inference; on other platforms, `MlxSttProvider::transcribe` returns an
//! actionable platform error.
//!
//! Requires the `mlx` feature flag.

mod checkpoint;
mod config;
mod filters;
mod mel;
mod stt;
mod tokenizer;
mod tts;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod whisper;

/// Benchmark and allocation-probe hooks for `benches/` and `tests/`; not a
/// public API and exempt from semver.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[doc(hidden)]
pub use whisper::bench as __bench;

pub use config::{MlxQuantization, MlxSttConfig, MlxTtsConfig};
pub use mel::compute_log_mel_spectrogram;
pub use stt::MlxSttProvider;
pub use tts::MlxTtsProvider;
