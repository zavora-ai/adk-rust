//! Cross-platform Whisper front-end constants: Hann window and mel filterbank.
//!
//! Computed on the CPU once per model load and uploaded to the device by the
//! Apple-only `MelFrontend`.

// Only the Apple-only front end consumes these outside tests.
#![cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]

/// Whisper sample rate in Hz.
pub(crate) const SAMPLE_RATE: usize = 16_000;
/// Whisper STFT size (25 ms at 16 kHz).
pub(crate) const N_FFT: usize = 400;
/// Whisper STFT hop (10 ms at 16 kHz).
pub(crate) const HOP_LENGTH: usize = 160;
/// Number of rfft bins for [`N_FFT`].
pub(crate) const N_FREQS: usize = N_FFT / 2 + 1;

/// Periodic Hann window of length `n` (`torch.hann_window(n)` equivalent).
pub(crate) fn hann_periodic(n: usize) -> Vec<f32> {
    let step = std::f64::consts::TAU / n as f64;
    (0..n).map(|k| (0.5 - 0.5 * (step * k as f64).cos()) as f32).collect()
}

/// Slaney mel scale constants (librosa `htk=False`).
const F_SP: f64 = 200.0 / 3.0;
const MIN_LOG_HZ: f64 = 1000.0;
const MIN_LOG_MEL: f64 = MIN_LOG_HZ / F_SP;

fn log_step() -> f64 {
    6.4f64.ln() / 27.0
}

fn hz_to_mel(hz: f64) -> f64 {
    if hz >= MIN_LOG_HZ { MIN_LOG_MEL + (hz / MIN_LOG_HZ).ln() / log_step() } else { hz / F_SP }
}

fn mel_to_hz(mel: f64) -> f64 {
    if mel >= MIN_LOG_MEL {
        MIN_LOG_HZ * (log_step() * (mel - MIN_LOG_MEL)).exp()
    } else {
        F_SP * mel
    }
}

/// Mel filterbank of shape `[n_mels, N_FREQS]`, row-major.
///
/// Equivalent to `librosa.filters.mel(sr=16000, n_fft=400, n_mels)` (Slaney mel
/// scale, Slaney area normalisation), which is what openai/whisper ships in
/// `mel_filters.npz`. Only `n_mels` ∈ {80, 128} is supported.
pub(crate) fn mel_filterbank(n_mels: usize) -> Vec<f32> {
    debug_assert!(matches!(n_mels, 80 | 128), "unsupported n_mels {n_mels}");

    let nyquist = SAMPLE_RATE as f64 / 2.0;
    let bin_hz = nyquist / (N_FREQS - 1) as f64;
    // n_mels + 2 band edges, evenly spaced on the mel scale from 0 Hz to Nyquist.
    let mel_max = hz_to_mel(nyquist);
    let edges: Vec<f64> =
        (0..n_mels + 2).map(|i| mel_to_hz(mel_max * i as f64 / (n_mels + 1) as f64)).collect();

    let mut bank = vec![0.0f32; n_mels * N_FREQS];
    for (m, row) in bank.chunks_exact_mut(N_FREQS).enumerate() {
        let (lo, center, hi) = (edges[m], edges[m + 1], edges[m + 2]);
        let enorm = 2.0 / (hi - lo);
        for (k, w) in row.iter_mut().enumerate() {
            let f = k as f64 * bin_hz;
            let lower = (f - lo) / (center - lo);
            let upper = (hi - f) / (hi - center);
            *w = (lower.min(upper).max(0.0) * enorm) as f32;
        }
    }
    bank
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Parsed `tests/fixtures/mlx/whisper_mel_ref.json`.
    pub(crate) fn reference_fixture() -> serde_json::Value {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mlx/whisper_mel_ref.json");
        let bytes = std::fs::read(path).expect("read whisper_mel_ref.json");
        serde_json::from_slice(&bytes).expect("parse whisper_mel_ref.json")
    }

    /// The fixture case for `n_mels`.
    pub(crate) fn reference_case(fixture: &serde_json::Value, n_mels: usize) -> &serde_json::Value {
        fixture["cases"]
            .as_array()
            .expect("cases array")
            .iter()
            .find(|c| c["n_mels"].as_u64() == Some(n_mels as u64))
            .unwrap_or_else(|| panic!("no fixture case for n_mels={n_mels}"))
    }

    /// Converts a JSON number array to `f32`s.
    pub(crate) fn f32_values(value: &serde_json::Value) -> Vec<f32> {
        value
            .as_array()
            .expect("number array")
            .iter()
            .map(|v| v.as_f64().expect("number") as f32)
            .collect()
    }

    fn assert_filterbank_matches(n_mels: usize) {
        let fixture = reference_fixture();
        let case = reference_case(&fixture, n_mels);
        let bank = mel_filterbank(n_mels);
        assert_eq!(bank.len(), n_mels * N_FREQS);

        let rows = case["filter_rows"].as_array().expect("filter_rows");
        assert_eq!(rows.len(), 5);
        for row in rows {
            let r = row["row"].as_u64().expect("row index") as usize;
            let expected = f32_values(&row["values"]);
            assert_eq!(expected.len(), N_FREQS);
            let actual = &bank[r * N_FREQS..(r + 1) * N_FREQS];
            for (k, (a, e)) in actual.iter().zip(&expected).enumerate() {
                assert!((a - e).abs() <= 1e-6, "n_mels={n_mels} row={r} bin={k}: {a} vs {e}");
            }
        }
    }

    #[test]
    fn filterbank_matches_librosa_80() {
        assert_filterbank_matches(80);
    }

    #[test]
    fn filterbank_matches_librosa_128() {
        assert_filterbank_matches(128);
    }

    #[test]
    fn hann_periodic_endpoints() {
        let w = hann_periodic(N_FFT);
        assert_eq!(w.len(), N_FFT);
        assert_eq!(w[0], 0.0);
        assert_eq!(w[N_FFT / 2], 1.0);
    }
}
