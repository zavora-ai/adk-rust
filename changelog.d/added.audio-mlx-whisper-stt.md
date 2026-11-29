- **On-device MLX Whisper STT on Apple Silicon** (`adk-audio`, feature `mlx`): `MlxSttProvider`
  now runs Whisper speech-to-text on Metal GPU (`aarch64-apple-darwin`) via `mlx-rs`, with
  automatic mono downmixing and 16 kHz resampling, greedy decoding in 30-second windows up to
  `MlxSttConfig::max_duration_secs`, and a dedicated worker thread. Supports unquantized
  safetensors checkpoints (`weights.safetensors` or `model.safetensors`, including
  `mlx-community/whisper-large-v3-turbo` and `mlx-community/whisper-*-fp16`); `.npz` and
  quantized checkpoints return `AudioError::Stt`, and non-Apple-Silicon targets compile
  load-only and return `AudioError::Stt` from `transcribe`.
