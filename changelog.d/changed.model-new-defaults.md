- **`gemini-4-hydrogen` is the Gemini default** (`adk-model`, `adk-gemini`, `cargo-adk`):
  `catalog::GEMINI_DEFAULT` (and `GEMINI_TRANSCRIPTION_DEFAULT`, which follows it),
  `adk_gemini::Model::default()`, `Gemini::new`, `provider_from_env`, the `cargo adk` templates
  and `cargo adk bench --model` move from `gemini-3.8-flash` to `gemini-4-hydrogen`, which
  Google names as 3.8 Flash's successor. Hydrogen costs $1.50 input, $7.50 output and $0.075
  cached input per million tokens: twice 3.8 Flash's introductory rates until 2026-12-31, and
  from 2027-01-01 the same input and output rates with half the cached-input rate. From
  2027-01-12 Gemini 4 bills cache writes at 1.25× input unless the request opts out.
  `GeminiModel` refuses the `minimal` thinking level, explicit context caching
  (`model.gemini.explicit_cache_unsupported`) and `temperature`, `top_p` and `top_k` on it, as
  it did for 3.8 Flash's sampling parameters; Hydrogen thinks at `high` unless a request sets a
  level, where 3.8 Flash thought at `medium`. `Model::gemini_4_hydrogen()` names it, and
  `Model::gemini_3_8_flash()` and `"gemini-3.8-flash"` keep the previous model, which still
  takes explicit caches.
- **`gpt-6.2-sol` is the OpenAI default** (`adk-model`, `cargo-adk`): `catalog::OPENAI_DEFAULT`,
  `OpenAIConfig::default()`, `provider_from_env` and the `cargo adk` templates move from
  `gpt-6.1-sol` to `gpt-6.2-sol`, at the same $2 input, $10 output and $0.10 cached input per
  million tokens. OpenAI rejects `temperature` and `top_p` on it and offers no Flex tier;
  `gpt-6.1-sol` keeps both.
- **`OpenAICompatibleConfig::gemini` refuses sampling parameters on Gemini 4** (`adk-model`):
  a request to `gemini-4-hydrogen`, `gemini-4-neon`, `gemini-4-carbon` or `gemini-4-argon` that
  sets `temperature`, `top_p` or `top_k` fails with `model.gemini.sampling_unsupported` before
  it is sent, as on `GeminiModel` and as for 3.6–3.8 Flash. Gemini 4 ignored them.
