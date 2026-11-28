//! Dedicated inference thread that owns the MLX Whisper model.
//!
//! MLX arrays, the KV cache and the host scratch buffers live on one OS thread
//! (`adk-audio-mlx-whisper`); async callers hand it PCM over a bounded channel
//! and await the transcript on a oneshot.

use std::sync::mpsc::{self, SyncSender, TrySendError};

use bytes::Bytes;
use mlx_rs::Array;
use tokenizers::Tokenizer;
use tokio::sync::oneshot;

use super::decode::{DecodeScratch, KvCache, greedy};
use super::mel::{MelFrontend, N_SAMPLES};
use super::model::Whisper;
use super::stt_error;
use crate::error::{AudioError, AudioResult};
use crate::mlx::checkpoint::WhisperDims;
use crate::pcm::{pcm16_to_f32_mono_into, resample_to_16khz_into};
use crate::traits::Transcript;

/// Whisper input sample rate.
const SAMPLE_RATE: u32 = 16_000;
/// Requests that may wait for the worker before `transcribe` reports it busy.
const QUEUE_DEPTH: usize = 32;
/// Language used when the caller gives none. Whisper's own language detection
/// is not run; pass `SttOptions::language` for non-English audio.
const DEFAULT_LANGUAGE: &str = "en";
/// Initial capacity of the joined transcript buffer.
const TEXT_CAPACITY: usize = 1024;

/// One transcription request.
struct Request {
    pcm: Bytes,
    sample_rate: u32,
    channels: u8,
    language: Option<Box<str>>,
    reply: oneshot::Sender<AudioResult<Transcript>>,
}

/// Message to the worker thread.
enum Job {
    Transcribe(Request),
    /// Test hook: kills the worker thread.
    #[cfg(test)]
    Panic,
}

/// Handle to the MLX Whisper inference thread. Dropping it stops the thread
/// once queued requests are done.
pub(crate) struct WhisperWorker {
    tx: SyncSender<Job>,
}

/// Number of 30 s windows covering `len` 16 kHz samples.
fn window_count(len: usize) -> usize {
    len.div_ceil(N_SAMPLES)
}

#[cold]
fn worker_stopped() -> AudioError {
    stt_error("MLX worker stopped")
}

impl WhisperWorker {
    /// Starts the worker thread, runs `load` on it and blocks until the model,
    /// mel front end and buffers are ready (or loading failed). Call from a
    /// blocking context: loading a checkpoint takes seconds.
    pub fn spawn(
        load: impl FnOnce() -> AudioResult<(Whisper, Tokenizer)> + Send + 'static,
        max_duration_secs: u32,
    ) -> AudioResult<Self> {
        let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE_DEPTH);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<AudioResult<()>>(1);
        std::thread::Builder::new()
            .name("adk-audio-mlx-whisper".into())
            .spawn(move || {
                let state = load().and_then(|(model, tokenizer)| {
                    Engine::new(model, tokenizer, max_duration_secs)
                });
                let mut engine = match state {
                    Ok(engine) => engine,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                drop(ready_tx);
                while let Ok(job) = rx.recv() {
                    match job {
                        Job::Transcribe(request) => {
                            // Skip requests whose caller has already gone away.
                            if request.reply.is_closed() {
                                continue;
                            }
                            let result = engine.transcribe(&request);
                            let _ = request.reply.send(result);
                        }
                        #[cfg(test)]
                        Job::Panic => panic!("test hook: MLX worker panic"),
                    }
                }
            })
            .map_err(|e| stt_error(format!("failed to spawn the MLX worker thread: {e}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { tx }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(stt_error("MLX worker panicked while loading the model")),
        }
    }

    /// Transcribes PCM-16 LE `pcm` (`channels` interleaved, `sample_rate` Hz).
    /// `language` is a Whisper language code such as `en`; `None` means `en`.
    ///
    /// Up to [`QUEUE_DEPTH`] requests wait for the worker; beyond that this
    /// returns an error instead of blocking the async runtime.
    pub async fn transcribe(
        &self,
        pcm: Bytes,
        sample_rate: u32,
        channels: u8,
        language: Option<Box<str>>,
    ) -> AudioResult<Transcript> {
        let (reply, rx) = oneshot::channel();
        let request = Request { pcm, sample_rate, channels, language, reply };
        self.tx.try_send(Job::Transcribe(request)).map_err(|e| match e {
            TrySendError::Full(_) => stt_error(format!(
                "MLX worker is busy ({QUEUE_DEPTH} requests queued); retry later"
            )),
            TrySendError::Disconnected(_) => worker_stopped(),
        })?;
        rx.await.map_err(|_| worker_stopped())?
    }
}

/// Worker-owned host buffers, reused across requests.
struct Scratch {
    /// Mono f32 input at the caller's rate (zero-padded in place at 16 kHz).
    pcm: Vec<f32>,
    /// 16 kHz resampled input, zero-padded to whole windows.
    resampled: Vec<f32>,
    /// Joined transcript.
    text: String,
    decode: DecodeScratch,
}

impl Scratch {
    fn new(dims: &WhisperDims, max_duration_secs: u32) -> Self {
        let max_samples = max_duration_secs as usize * SAMPLE_RATE as usize;
        let capacity = window_count(max_samples).max(1) * N_SAMPLES;
        Self {
            pcm: Vec::with_capacity(capacity),
            resampled: Vec::with_capacity(capacity),
            text: String::with_capacity(TEXT_CAPACITY),
            decode: DecodeScratch::new(dims),
        }
    }
}

/// Special token ids, resolved once from the tokenizer.
struct Specials {
    eot: u32,
    sot: u32,
    translate: u32,
    transcribe: u32,
    notimestamps: u32,
    default_language: u32,
}

impl Specials {
    /// Resolves the ids and checks Whisper's vocabulary layout: text tokens,
    /// then `<|endoftext|>`, `<|startoftranscript|>`, languages,
    /// `<|translate|>`, `<|transcribe|>`, …, `<|notimestamps|>`, timestamps.
    fn resolve(tokenizer: &Tokenizer, n_vocab: u32) -> AudioResult<Self> {
        let id = |token: &str| {
            tokenizer.token_to_id(token).ok_or_else(|| {
                stt_error(format!("tokenizer has no {token} token; not a Whisper tokenizer"))
            })
        };
        let s = Self {
            sot: id("<|startoftranscript|>")?,
            eot: id("<|endoftext|>")?,
            translate: id("<|translate|>")?,
            transcribe: id("<|transcribe|>")?,
            notimestamps: id("<|notimestamps|>")?,
            default_language: id(&format!("<|{DEFAULT_LANGUAGE}|>"))?,
        };
        let ordered = s.eot < s.sot
            && s.sot < s.default_language
            && s.default_language < s.translate
            && s.translate < s.transcribe
            && s.transcribe < s.notimestamps
            && s.notimestamps < n_vocab;
        if !ordered {
            return Err(stt_error(format!(
                "unexpected Whisper special token ids (eot {}, sot {}, {DEFAULT_LANGUAGE} {}, \
                 translate {}, transcribe {}, notimestamps {}, n_vocab {n_vocab})",
                s.eot, s.sot, s.default_language, s.translate, s.transcribe, s.notimestamps
            )));
        }
        Ok(s)
    }
}

/// Everything the worker thread owns.
struct Engine {
    model: Whisper,
    tokenizer: Tokenizer,
    mel: MelFrontend,
    cache: KvCache,
    specials: Specials,
    /// `[n_vocab]` f32 logit bias: `-inf` on every id from
    /// `<|startoftranscript|>` up (languages, task, no-speech, timestamps), so
    /// greedy decoding emits only text tokens and `<|endoftext|>`.
    suppress: Array,
    /// Generated-token budget per window (`n_text_ctx` minus the prompt).
    max_new: usize,
    max_duration_secs: u32,
    scratch: Scratch,
}

/// Prompt length: `<|startoftranscript|>`, language, task, `<|notimestamps|>`.
const PROMPT_LEN: usize = 4;

impl Engine {
    fn new(model: Whisper, tokenizer: Tokenizer, max_duration_secs: u32) -> AudioResult<Self> {
        let dims = *model.dims();
        let specials = Specials::resolve(&tokenizer, dims.n_vocab)?;
        let n_vocab = dims.n_vocab as usize;
        let mut bias = vec![0.0f32; n_vocab];
        bias[specials.sot as usize..].fill(f32::NEG_INFINITY);
        let suppress = Array::from_slice(&bias, &[dims.n_vocab as i32]);
        let max_new =
            (dims.n_text_ctx as usize).checked_sub(PROMPT_LEN).filter(|&n| n > 0).ok_or_else(
                || stt_error(format!("n_text_ctx {} leaves no room to decode", dims.n_text_ctx)),
            )?;
        Ok(Self {
            mel: MelFrontend::new(dims.n_mels as usize)?,
            cache: KvCache::new(&model)?,
            scratch: Scratch::new(&dims, max_duration_secs),
            model,
            tokenizer,
            specials,
            suppress,
            max_new,
            max_duration_secs,
        })
    }

    /// Id of the `<|code|>` language token; `code` must name a language.
    fn language_id(&self, code: &str) -> AudioResult<u32> {
        let s = &self.specials;
        self.tokenizer
            .token_to_id(&format!("<|{code}|>"))
            .filter(|&id| id > s.sot && id < s.translate)
            .ok_or_else(|| stt_error(format!("unknown Whisper language {code}")))
    }

    fn transcribe(&mut self, req: &Request) -> AudioResult<Transcript> {
        if req.sample_rate == 0 {
            return Err(stt_error("invalid sample rate 0 Hz"));
        }
        let frames = req.pcm.len().checked_div(2 * req.channels as usize).unwrap_or(0);
        if frames == 0 {
            return Err(stt_error("empty audio input"));
        }
        let secs = frames as f64 / req.sample_rate as f64;
        if secs > self.max_duration_secs as f64 {
            return Err(stt_error(format!(
                "audio is {secs:.1} s, over the {} s limit",
                self.max_duration_secs
            )));
        }
        let (code, language) = match req.language.as_deref() {
            None => (DEFAULT_LANGUAGE, self.specials.default_language),
            Some(code) => (code, self.language_id(code)?),
        };
        let sp = &self.specials;
        let prompt: [u32; PROMPT_LEN] = [sp.sot, language, sp.transcribe, sp.notimestamps];

        let scratch = &mut self.scratch;
        pcm16_to_f32_mono_into(&req.pcm, req.channels, &mut scratch.pcm);
        let samples = if req.sample_rate == SAMPLE_RATE {
            &mut scratch.pcm
        } else {
            resample_to_16khz_into(&scratch.pcm, req.sample_rate, &mut scratch.resampled);
            &mut scratch.resampled
        };
        if samples.is_empty() {
            return Err(stt_error("empty audio input"));
        }
        let windows = window_count(samples.len());
        samples.resize(windows * N_SAMPLES, 0.0);

        scratch.text.clear();
        let mut generated = 0;
        for window in samples.chunks_exact(N_SAMPLES) {
            let pcm = Array::from_slice(window, &[N_SAMPLES as i32]);
            let mel = self.mel.log_mel(&pcm)?;
            let audio = self.model.encode(&mel)?;
            greedy(
                &self.model,
                &audio,
                &prompt,
                sp.eot,
                &self.suppress,
                &mut self.cache,
                &mut scratch.decode,
            )?;
            generated += scratch.decode.tokens.len();
            let text = self
                .tokenizer
                .decode(&scratch.decode.tokens, true)
                .map_err(|e| stt_error(format!("tokenizer decode failed: {e}")))?;
            let text = text.trim();
            if !text.is_empty() {
                if !scratch.text.is_empty() {
                    scratch.text.push(' ');
                }
                scratch.text.push_str(text);
            }
        }

        // Same heuristic as the ONNX Whisper backend: the less of the decode
        // budget used, the more confident (no per-token probabilities yet).
        let confidence = if generated == 0 {
            0.0
        } else {
            (1.0 - generated as f32 / (windows * self.max_new) as f32).max(0.1)
        };
        Ok(Transcript {
            text: scratch.text.clone(),
            confidence,
            language_detected: Some(code.to_owned()),
            ..Default::default()
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    /// Tiny model that still takes real 30 s mel windows (`n_audio_ctx = 1500`).
    pub(crate) fn test_dims() -> WhisperDims {
        WhisperDims {
            n_mels: 80,
            n_audio_ctx: 1500,
            n_audio_state: 32,
            n_audio_head: 2,
            n_audio_layer: 1,
            n_vocab: 64,
            n_text_ctx: 16,
            n_text_state: 32,
            n_text_head: 2,
            n_text_layer: 1,
        }
    }

    /// Word-level tokenizer over 64 ids: `w0`..`w55` plus Whisper's special
    /// tokens in their real relative order at the top of the vocabulary.
    pub(crate) fn test_tokenizer() -> Tokenizer {
        const SPECIALS: [&str; 8] = [
            "<|endoftext|>",
            "<|startoftranscript|>",
            "<|en|>",
            "<|de|>",
            "<|translate|>",
            "<|transcribe|>",
            "<|nospeech|>",
            "<|notimestamps|>",
        ];
        let n_words = 64 - SPECIALS.len();
        let vocab: serde_json::Map<String, serde_json::Value> =
            (0..n_words).map(|i| (format!("w{i}"), serde_json::json!(i))).collect();
        let added: Vec<_> = SPECIALS
            .iter()
            .enumerate()
            .map(|(i, content)| {
                serde_json::json!({
                    "id": n_words + i, "content": content, "single_word": false,
                    "lstrip": false, "rstrip": false, "normalized": false, "special": true
                })
            })
            .collect();
        let json = serde_json::json!({
            "version": "1.0", "truncation": null, "padding": null,
            "added_tokens": added, "normalizer": null,
            "pre_tokenizer": { "type": "Whitespace" },
            "post_processor": null, "decoder": null,
            "model": { "type": "WordLevel", "vocab": vocab, "unk_token": "w0" }
        });
        Tokenizer::from_bytes(json.to_string().as_bytes()).unwrap()
    }

    fn spawn_random(max_duration_secs: u32) -> WhisperWorker {
        WhisperWorker::spawn(
            || Ok((Whisper::random(test_dims(), 11)?, test_tokenizer())),
            max_duration_secs,
        )
        .unwrap()
    }

    /// `secs` of a deterministic chirp at 16 kHz as mono f32.
    fn chirp(secs: f32) -> Vec<f32> {
        let n = (secs * SAMPLE_RATE as f32) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                0.4 * (2.0 * std::f32::consts::PI * (200.0 + 300.0 * t) * t).sin()
            })
            .collect()
    }

    fn pcm16(samples: impl IntoIterator<Item = f32>) -> Bytes {
        samples
            .into_iter()
            .flat_map(|s| ((s * 32767.0) as i16).to_le_bytes())
            .collect::<Vec<u8>>()
            .into()
    }

    fn assert_stt_error(result: AudioResult<Transcript>, expected: &str) {
        match result {
            Err(AudioError::Stt { provider, message }) => {
                assert_eq!(provider, "MLX");
                assert_eq!(message, expected);
            }
            Err(e) => panic!("unexpected error {e}"),
            Ok(t) => panic!("expected error {expected:?}, got {t:?}"),
        }
    }

    #[test]
    fn window_count_exact_30s() {
        assert_eq!(window_count(480_000), 1);
    }

    #[test]
    fn window_count_30s_plus_one() {
        assert_eq!(window_count(480_001), 2);
    }

    #[test]
    fn spawn_reports_load_error() {
        let result = WhisperWorker::spawn(|| Err(stt_error("boom")), 30);
        match result {
            Err(AudioError::Stt { message, .. }) => assert_eq!(message, "boom"),
            Err(e) => panic!("unexpected error {e}"),
            Ok(_) => panic!("load error swallowed"),
        }
    }

    #[test]
    fn spawn_rejects_tokenizer_without_whisper_specials() {
        let result = WhisperWorker::spawn(
            || {
                let tok = Tokenizer::new(tokenizers::models::bpe::BPE::default());
                Ok((Whisper::random(test_dims(), 11)?, tok))
            },
            30,
        );
        match result {
            Err(AudioError::Stt { message, .. }) => {
                assert!(message.contains("<|startoftranscript|>"), "{message}")
            }
            Err(e) => panic!("unexpected error {e}"),
            Ok(_) => panic!("tokenizer without special tokens accepted"),
        }
    }

    #[tokio::test]
    async fn transcribe_over_limit_errors() {
        let worker = spawn_random(1);
        let pcm = pcm16(chirp(1.5));
        let result = worker.transcribe(pcm, SAMPLE_RATE, 1, None).await;
        assert_stt_error(result, "audio is 1.5 s, over the 1 s limit");
    }

    #[tokio::test]
    async fn transcribe_short_clip_ok() {
        let worker = spawn_random(30);
        let transcript = worker.transcribe(pcm16(chirp(0.2)), SAMPLE_RATE, 1, None).await.unwrap();
        assert_eq!(transcript.language_detected.as_deref(), Some("en"));
        assert!(transcript.words.is_empty() && transcript.speakers.is_empty());
        assert!((0.0..=1.0).contains(&transcript.confidence));
        assert!(!transcript.text.contains("<|"), "special tokens leaked: {:?}", transcript.text);
        assert_eq!(transcript.text, transcript.text.trim());

        let de =
            worker.transcribe(pcm16(chirp(0.2)), SAMPLE_RATE, 1, Some("de".into())).await.unwrap();
        assert_eq!(de.language_detected.as_deref(), Some("de"));
    }

    #[tokio::test]
    async fn transcribe_unknown_language_errors() {
        let worker = spawn_random(30);
        let result = worker.transcribe(pcm16(chirp(0.2)), SAMPLE_RATE, 1, Some("xx".into())).await;
        assert_stt_error(result, "unknown Whisper language xx");
        // Special tokens that are not languages are rejected too.
        let result =
            worker.transcribe(pcm16(chirp(0.2)), SAMPLE_RATE, 1, Some("transcribe".into())).await;
        assert_stt_error(result, "unknown Whisper language transcribe");
    }

    #[tokio::test]
    async fn transcribe_empty_errors() {
        let worker = spawn_random(30);
        let result = worker.transcribe(Bytes::new(), SAMPLE_RATE, 1, None).await;
        assert_stt_error(result, "empty audio input");
        let result = worker.transcribe(pcm16(chirp(0.2)), 0, 1, None).await;
        assert_stt_error(result, "invalid sample rate 0 Hz");
    }

    #[tokio::test]
    async fn transcribe_two_windows() {
        let worker = spawn_random(60);
        let mut samples = chirp(30.0);
        samples.push(0.1);
        let transcript = worker.transcribe(pcm16(samples), SAMPLE_RATE, 1, None).await.unwrap();
        assert!(!transcript.text.contains("  "), "double space: {:?}", transcript.text);
    }

    #[tokio::test]
    async fn transcribe_resamples_48k_stereo() {
        let worker = spawn_random(30);
        let mono = chirp(1.0);
        // Every third 48 kHz frame is the 16 kHz sample (L = R), so linear
        // resampling and downmixing reproduce the 16 kHz input exactly.
        let stereo_48k = mono.iter().flat_map(|&s| [s, s, s, s, s, s]);
        let a = worker.transcribe(pcm16(mono.iter().copied()), SAMPLE_RATE, 1, None).await.unwrap();
        let b = worker.transcribe(pcm16(stereo_48k), 48_000, 2, None).await.unwrap();
        assert_eq!(a.text, b.text);
        assert_eq!(a.confidence, b.confidence);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_transcribes_complete() {
        let worker = Arc::new(spawn_random(30));
        let pcm = pcm16(chirp(0.2));
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let worker = Arc::clone(&worker);
                let pcm = pcm.clone();
                tokio::spawn(async move { worker.transcribe(pcm, SAMPLE_RATE, 1, None).await })
            })
            .collect();
        let mut texts = Vec::with_capacity(tasks.len());
        for task in tasks {
            texts.push(task.await.unwrap().unwrap().text);
        }
        assert!(texts.windows(2).all(|w| w[0] == w[1]), "nondeterministic: {texts:?}");
    }

    #[tokio::test]
    async fn worker_gone_returns_error() {
        let worker = spawn_random(30);
        worker.tx.send(Job::Panic).unwrap();
        for _ in 0..2 {
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                worker.transcribe(pcm16(chirp(0.2)), SAMPLE_RATE, 1, None),
            )
            .await
            .expect("transcribe hung after the worker died");
            assert_stt_error(result, "MLX worker stopped");
        }
    }
}
