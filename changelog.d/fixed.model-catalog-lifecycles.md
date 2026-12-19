- **Catalog lifecycles follow the December deprecations** (`adk-model`): `gpt-5`,
  `gpt-5-mini`, `gpt-5-nano`, `gpt-5-pro`, `o3` and the new `o3-pro` entry are `Retired` after
  their 2026-12-11 shutdown, so `validate_model_selection` rejects them in favour of
  `gpt-6.2-sol`, `gpt-6.1-terra` or `gpt-6-luna`; `gpt-5.1` and `gpt-5.3-codex` now point to
  `gpt-6.2-sol`. `gpt-live-1` and `gpt-realtime-2` are `Deprecated` to 2027-06-01, and
  `gpt-realtime` and `gpt-realtime-mini` to 2027-01-20. `gemini-4-argon` is `Deprecated` toward
  `gemini-4-carbon`, `gemini-3.8-live` and `-extended-thinking` toward `gemini-live-1`;
  `gemini-3.1-flash-tts-preview`, the two Gemini 2.5 TTS previews and
  `gemini-live-2.5-flash-native-audio` are `Retired` after their shutdown dates.
  `gemini-3.6-flash` and `gemini-3.1-pro-preview` name `gemini-4-hydrogen` and `gemini-4-neon`
  as successors, `gemini-2.5-pro` names `gemini-4-hydrogen`, and `deepseek-v4-flash` and the
  new `deepseek-v4-flash-vision-exp` entry carry their 2026-09-10 retirement date.
- **`adk_eval::pricing::default_pricing` is derived from the pricing catalog** (`adk-eval`):
  the table is `adk_model::pricing::PricingCatalog::standard()` at today's rates, less the
  models the catalog marks retired, so it no longer drifts from the prices the runtime meters
  with and gains every model priced there.
