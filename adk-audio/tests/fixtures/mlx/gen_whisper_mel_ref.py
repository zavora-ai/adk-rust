"""One-off generator for `whisper_mel_ref.json` (Whisper log-mel reference values).

Requirements: `numpy` + `librosa` (no torch). Run from the repo root:

    uv run --with numpy --with librosa python adk-audio/tests/fixtures/mlx/gen_whisper_mel_ref.py

Input: 1 s 440 Hz sine at 16 kHz, amplitude 0.5, zero-padded to 30 s (480 000 samples).

The algorithm mirrors openai/whisper `log_mel_spectrogram` in numpy:
torch.stft(n_fft=400, hop=160, hann periodic window, center=True, reflect pad),
drop the last frame, |X|^2, mel filters = librosa.filters.mel(sr=16000, n_fft=400,
n_mels=N) (Slaney scale + Slaney norm), log10(clamp(min=1e-10)),
max(x, x.max() - 8), (x + 4) / 4.

Stored per n_mels in {80, 128}: 4-frame blocks of the [3000, n_mels] log-mel matrix
starting at 0 (left reflect pad), 48 (inside the tone), 98 (tone -> silence edge),
1000 (silence floor) and 2996 (right reflect pad, last kept frames), plus 5
filterbank rows (each [201]).
"""

import json
from pathlib import Path

import librosa
import numpy as np

SAMPLE_RATE = 16000
N_FFT = 400
HOP = 160
N_SAMPLES = 30 * SAMPLE_RATE
FRAME_STARTS = (0, 48, 98, 1000, 2996)
FRAMES_PER_BLOCK = 4
DIGITS = 7


def hann_periodic(n: int) -> np.ndarray:
    k = np.arange(n, dtype=np.float64)
    return 0.5 - 0.5 * np.cos(2.0 * np.pi * k / n)


def log_mel(audio: np.ndarray, filters: np.ndarray) -> np.ndarray:
    padded = np.pad(audio.astype(np.float64), N_FFT // 2, mode="reflect")
    n_frames = 1 + (padded.size - N_FFT) // HOP
    idx = np.arange(N_FFT)[None, :] + HOP * np.arange(n_frames)[:, None]
    frames = padded[idx] * hann_periodic(N_FFT)[None, :]
    power = np.abs(np.fft.rfft(frames, axis=-1)) ** 2  # [3001, 201]
    power = power[:-1]  # drop last frame -> [3000, 201]
    mel = power @ filters.astype(np.float64).T  # [3000, n_mels]
    log_spec = np.log10(np.maximum(mel, 1e-10))
    log_spec = np.maximum(log_spec, log_spec.max() - 8.0)
    return (log_spec + 4.0) / 4.0


def rounded(values) -> list:
    return [round(float(v), DIGITS) for v in values]


def main() -> None:
    t = np.arange(SAMPLE_RATE, dtype=np.float64) / SAMPLE_RATE
    audio = np.zeros(N_SAMPLES, dtype=np.float32)
    audio[:SAMPLE_RATE] = (0.5 * np.sin(2.0 * np.pi * 440.0 * t)).astype(np.float32)

    out = {"sample_rate": SAMPLE_RATE, "n_fft": N_FFT, "hop": HOP, "cases": []}
    for n_mels in (80, 128):
        filters = librosa.filters.mel(sr=SAMPLE_RATE, n_fft=N_FFT, n_mels=n_mels)
        spec = log_mel(audio, filters)
        assert spec.shape == (3000, n_mels), spec.shape
        row_idx = [0, 1, n_mels // 4, n_mels // 2, n_mels - 1]
        out["cases"].append(
            {
                "n_mels": n_mels,
                "frames": [
                    {"start": s, "values": [rounded(spec[s + i]) for i in range(FRAMES_PER_BLOCK)]}
                    for s in FRAME_STARTS
                ],
                "filter_rows": [{"row": r, "values": rounded(filters[r])} for r in row_idx],
            }
        )

    path = Path(__file__).with_name("whisper_mel_ref.json")
    path.write_text(json.dumps(out, separators=(",", ":")) + "\n")
    print(f"wrote {path} ({path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
