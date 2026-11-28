//! Criterion benchmarks for the Apple Silicon MLX Whisper STT pipeline.
//!
//! Benchmarks:
//! 1. `mlx_whisper/log_mel_30s` — 30 s 80-mel spectrogram on Metal GPU.
//! 2. `mlx_whisper/decode_step` — single cached greedy decoder step (`random_tiny_f32`
//!    and cached `whisper_tiny_fp16`).
//! 3. `mlx_whisper/transcribe_30s` — end-to-end 30 s transcription with
//!    `mlx-community/whisper-tiny-fp16` over `03-james-semver.wav` tiled to 30 s.
//!
//! Checkpoint-backed benchmarks never access the network: if
//! `mlx-community/whisper-tiny-fp16` is absent from `$ADK_AUDIO_MODEL_DIR`,
//! `~/.cache/adk-audio/models`, and the Hugging Face Hub cache, they print a
//! message and skip cleanly.

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() {}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod apple {
    use std::fs;
    use std::hint::black_box;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use adk_audio::mlx::__bench::{DecodeProbe, MelProbe};
    use adk_audio::{
        AudioFormat, AudioFrame, LocalModelRegistry, MlxSttConfig, MlxSttProvider, SttOptions,
        SttProvider, decode,
    };
    use criterion::{Criterion, criterion_group};

    const MODEL_ID: &str = "mlx-community/whisper-tiny-fp16";
    const FALLBACK_TOKENIZER_REPO: &str = "openai/whisper-large-v2";
    const WINDOW_SECS: usize = 30;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct CachedModel {
        model_dir: PathBuf,
        /// Registry root whose `<MODEL_ID>` directory contains both weights and
        /// `tokenizer.json`, guaranteeing `MlxSttProvider::new` runs offline.
        registry_dir: Option<PathBuf>,
        _staging: Option<TempDir>,
    }

    fn has_weights(dir: &Path) -> bool {
        dir.join("config.json").is_file()
            && (dir.join("model.safetensors").is_file()
                || dir.join("weights.safetensors").is_file())
    }

    fn hf_hub_cache_dir() -> Option<PathBuf> {
        if let Ok(dir) = std::env::var("HF_HUB_CACHE") {
            return Some(PathBuf::from(dir));
        }
        if let Ok(home) = std::env::var("HF_HOME") {
            return Some(PathBuf::from(home).join("hub"));
        }
        std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".cache/huggingface/hub"))
    }

    fn hf_snapshot_dir(hub_dir: &Path, repo_id: &str) -> Option<PathBuf> {
        let repo_dir = hub_dir.join(format!("models--{}", repo_id.replace('/', "--")));
        if let Ok(rev) = fs::read_to_string(repo_dir.join("refs/main")) {
            let snap = repo_dir.join("snapshots").join(rev.trim());
            if snap.is_dir() {
                return Some(snap);
            }
        }
        let entries = fs::read_dir(repo_dir.join("snapshots")).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                return Some(path);
            }
        }
        None
    }

    fn cached_fallback_tokenizer() -> Option<PathBuf> {
        let hub = hf_hub_cache_dir()?;
        let snap = hf_snapshot_dir(&hub, FALLBACK_TOKENIZER_REPO)?;
        let tok = snap.join("tokenizer.json");
        tok.is_file().then_some(tok)
    }

    /// Stages `source_dir` entries plus an offline `tokenizer.json` into a
    /// `LocalModelRegistry`-shaped temp directory so `MlxSttProvider::new`
    /// resolves completely offline without calling HuggingFace's API.
    fn stage_into_temp_registry(source_dir: &Path) -> Option<(PathBuf, TempDir)> {
        let staging_root =
            std::env::temp_dir().join(format!("adk-audio-mlx-bench-{}", std::process::id()));
        let _ = fs::remove_dir_all(&staging_root);
        let guard = TempDir(staging_root.clone());
        let staged_model = staging_root.join(MODEL_ID.replace('/', "--"));
        fs::create_dir_all(&staged_model).ok()?;

        for entry in fs::read_dir(source_dir).ok()?.flatten() {
            let file_name = entry.file_name();
            symlink(entry.path(), staged_model.join(file_name)).ok()?;
        }
        if !staged_model.join("tokenizer.json").is_file() {
            let tok = cached_fallback_tokenizer()?;
            symlink(tok, staged_model.join("tokenizer.json")).ok()?;
        }
        if !staged_model.join("tokenizer.json").is_file() {
            return None;
        }
        Some((staging_root, guard))
    }

    fn cached_from_local_registry(
        model_dir: PathBuf,
        registry_dir: PathBuf,
    ) -> Option<CachedModel> {
        if !has_weights(&model_dir) {
            return None;
        }
        if model_dir.join("tokenizer.json").is_file() {
            return Some(CachedModel {
                model_dir,
                registry_dir: Some(registry_dir),
                _staging: None,
            });
        }
        match stage_into_temp_registry(&model_dir) {
            Some((staged_root, guard)) => Some(CachedModel {
                model_dir,
                registry_dir: Some(staged_root),
                _staging: Some(guard),
            }),
            None => Some(CachedModel { model_dir, registry_dir: None, _staging: None }),
        }
    }

    /// Resolves `mlx-community/whisper-tiny-fp16` purely from local caches so
    /// `cargo bench` never triggers a network request.
    fn resolve_cached_tiny_fp16() -> Option<CachedModel> {
        if let Ok(dir) = std::env::var("ADK_AUDIO_MODEL_DIR") {
            let registry = LocalModelRegistry::new(&dir);
            let model_dir = registry.model_path(MODEL_ID);
            return cached_from_local_registry(model_dir, PathBuf::from(dir));
        }

        let default_registry = LocalModelRegistry::default();
        let default_dir = default_registry.model_path(MODEL_ID);
        if let Some(cached) =
            cached_from_local_registry(default_dir, default_registry.cache_dir().clone())
        {
            return Some(cached);
        }

        let hub_dir = hf_hub_cache_dir()?;
        let snap = hf_snapshot_dir(&hub_dir, MODEL_ID)?;
        if !has_weights(&snap) {
            return None;
        }

        match stage_into_temp_registry(&snap) {
            Some((staged_root, guard)) => Some(CachedModel {
                model_dir: snap,
                registry_dir: Some(staged_root),
                _staging: Some(guard),
            }),
            None => Some(CachedModel { model_dir: snap, registry_dir: None, _staging: None }),
        }
    }

    /// Loads `03-james-semver.wav` and tiles its PCM-16 frames to an exact 30 s clip.
    fn load_podcast_30s() -> AudioFrame {
        let wav = fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../docs/podcast/ep2-segments/03-james-semver.wav"
        ))
        .expect("read docs/podcast/ep2-segments/03-james-semver.wav");
        let segment = decode(&wav, AudioFormat::Wav).expect("decode podcast wav");
        let frame_bytes = 2 * segment.channels as usize;
        let usable_len = segment.data.len() - (segment.data.len() % frame_bytes);
        let src = &segment.data[..usable_len];
        assert!(!src.is_empty(), "podcast fixture has no PCM frames");

        let target_bytes = WINDOW_SECS * segment.sample_rate as usize * frame_bytes;
        let mut tiled = Vec::with_capacity(target_bytes);
        while tiled.len() < target_bytes {
            let take = (target_bytes - tiled.len()).min(src.len());
            tiled.extend_from_slice(&src[..take]);
        }
        let frame = AudioFrame::new(tiled, segment.sample_rate, segment.channels);
        assert_eq!(frame.duration_ms, (WINDOW_SECS * 1000) as u32);
        frame
    }

    fn bench_decode_probe(
        group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
        name: &str,
        mut probe: DecodeProbe,
    ) {
        group.bench_function(name, |b| {
            b.iter_custom(|iters| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..iters {
                    if probe.remaining() == 0 {
                        probe.reset().expect("reset decode probe");
                    }
                    let start = Instant::now();
                    let id = probe.step().expect("decode step");
                    elapsed += start.elapsed();
                    black_box(id);
                }
                elapsed
            });
        });
    }

    fn bench_mlx_whisper(c: &mut Criterion) {
        let audio_30s = load_podcast_30s();
        let cached = resolve_cached_tiny_fp16();

        {
            let mel_probe = MelProbe::from_frame(&audio_30s).expect("init MelProbe");
            mel_probe.run().expect("warmup MelProbe");
            let mut group = c.benchmark_group("mlx_whisper/log_mel_30s");
            group.warm_up_time(Duration::from_secs(1));
            group.measurement_time(Duration::from_secs(3));
            group.sample_size(50);
            group.bench_function("gpu_80mel", |b| {
                b.iter(|| mel_probe.run().expect("log_mel_30s"));
            });
            group.finish();
        }

        {
            let mut group = c.benchmark_group("mlx_whisper/decode_step");
            group.warm_up_time(Duration::from_secs(1));
            group.measurement_time(Duration::from_secs(4));
            group.sample_size(30);

            let random_tiny = DecodeProbe::random_whisper_tiny().expect("init random whisper-tiny");
            bench_decode_probe(&mut group, "random_tiny_f32", random_tiny);

            match &cached {
                Some(model) => {
                    let real_tiny = DecodeProbe::from_checkpoint(&model.model_dir)
                        .expect("load whisper-tiny-fp16 checkpoint");
                    bench_decode_probe(&mut group, "whisper_tiny_fp16", real_tiny);
                }
                None => eprintln!(
                    "skipping mlx_whisper/decode_step/whisper_tiny_fp16: {MODEL_ID} not found in \
                     $ADK_AUDIO_MODEL_DIR, ~/.cache/adk-audio/models, or Hugging Face cache"
                ),
            }
            group.finish();
        }

        match &cached {
            Some(model) => {
                let Some(registry_dir) = &model.registry_dir else {
                    eprintln!(
                        "skipping mlx_whisper/transcribe_30s: cached {MODEL_ID} has no offline \
                         tokenizer.json ({FALLBACK_TOKENIZER_REPO} not in Hugging Face cache)"
                    );
                    return;
                };
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                let registry = LocalModelRegistry::new(registry_dir);
                let config = MlxSttConfig { model_id: MODEL_ID.into(), ..Default::default() };
                let stt = rt
                    .block_on(MlxSttProvider::new(config, &registry))
                    .expect("load MlxSttProvider for whisper-tiny-fp16");
                let opts = SttOptions::default().with_language("en");

                let warmup =
                    rt.block_on(stt.transcribe(&audio_30s, &opts)).expect("warmup transcribe_30s");
                assert!(!warmup.text.is_empty(), "expected non-empty transcript on 30 s speech");

                let mut group = c.benchmark_group("mlx_whisper/transcribe_30s");
                group.warm_up_time(Duration::from_secs(1));
                group.measurement_time(Duration::from_secs(5));
                group.sample_size(10);
                group.bench_function("whisper_tiny_fp16", |b| {
                    b.iter(|| {
                        let transcript = rt
                            .block_on(stt.transcribe(black_box(&audio_30s), &opts))
                            .expect("transcribe_30s");
                        black_box(transcript);
                    });
                });
                group.finish();
            }
            None => eprintln!(
                "skipping mlx_whisper/transcribe_30s: {MODEL_ID} not found in \
                 $ADK_AUDIO_MODEL_DIR, ~/.cache/adk-audio/models, or Hugging Face cache"
            ),
        }
    }

    criterion_group!(benches, bench_mlx_whisper);

    pub fn main() {
        benches();
        Criterion::default().configure_from_args().final_summary();
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() {
    apple::main();
}
