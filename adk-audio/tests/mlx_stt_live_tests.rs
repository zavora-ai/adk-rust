//! Live on-device speech recognition on Apple Silicon MLX: Whisper checkpoints
//! load and transcribe audio using Metal GPU inference. Ignored by default:
//! `whisper_tiny_fp16_transcribes_a_podcast_segment` downloads
//! `mlx-community/whisper-tiny-fp16` (about 75 MB) plus the OpenAI tokenizer,
//! and `default_model_loads` downloads `mlx-community/whisper-large-v3-turbo`
//! (about 1.6 GB). Put model files under `$ADK_AUDIO_MODEL_DIR/<org>--<repo>`,
//! or leave the variable unset to let `LocalModelRegistry` download into the
//! Hugging Face cache.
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
    let _stt = result.expect("default Whisper model should load");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "downloads mlx-community/whisper-tiny-fp16 and needs Apple Silicon"]
async fn whisper_tiny_fp16_transcribes_a_podcast_segment() {
    use adk_audio::{AudioFormat, SttOptions, SttProvider, decode};

    // Episode 2's script gives this line as "Exactly. Semver stability. The whole thing."
    let wav = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/podcast/ep2-segments/03-james-semver.wav"
    ))
    .unwrap();
    let audio = decode(&wav, AudioFormat::Wav).unwrap();
    let config =
        MlxSttConfig { model_id: "mlx-community/whisper-tiny-fp16".into(), ..Default::default() };
    let registry =
        std::env::var("ADK_AUDIO_MODEL_DIR").map(LocalModelRegistry::new).unwrap_or_default();

    let stt = MlxSttProvider::new(config, &registry).await.unwrap();
    let opts = SttOptions::default().with_language("en");
    let started = std::time::Instant::now();
    let transcript = stt.transcribe(&audio, &opts).await.unwrap();
    let elapsed = started.elapsed();

    let audio_secs = audio.duration_ms as f64 / 1000.0;
    println!(
        "{:?} in {elapsed:?} for {audio_secs:.2} s of audio (real-time factor {:.3})",
        transcript.text,
        elapsed.as_secs_f64() / audio_secs
    );
    let text = transcript.text.to_lowercase();
    // The tiny model hears "Semver stability" as other words; the rest of the line is stable.
    for words in ["exactly", "the whole thing"] {
        assert!(text.contains(words), "`{words}` is missing from {text:?}");
    }
}
