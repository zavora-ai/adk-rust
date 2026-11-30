- **`GeminiModel` applies the Gemini 4 request rules before sending** (`adk-model`,
  `adk-gemini`, `adk-cli`): on `gemini-4-carbon`, `gemini-4-argon`, `gemini-4-neon` and
  `gemini-4-hydrogen` the `minimal` thinking level, `cached_content` and sampling parameters
  fail with `model.gemini.thinking_level_unsupported`, `model.gemini.explicit_cache_unsupported`
  and `model.gemini.sampling_unsupported`; Carbon and Argon also refuse `xhigh` and, on a
  non-streaming `generateContent` call, `max_output_tokens` above 32,768
  (`model.gemini.output_cap_exceeded`). `GeminiModel::supports_explicit_cache` reports whether
  a model takes an explicit cache, `create_cached_content` refuses one on Gemini 4, and the
  harness creates no explicit cache for a Gemini 4 model.
