- **The Gemini Live default is `gemini-live-1`** (`adk-model`, `adk-realtime`, `adk-gemini`):
  `catalog::GEMINI_LIVE_DEFAULT` moves from `gemini-3.1-flash-live-preview` to the GA
  `gemini-live-1`, and `gemini::DEFAULT_MODEL` (what `GeminiRealtimeModel::with_default_model`
  connects to) from `models/gemini-3.1-flash-live-preview` to `models/gemini-live-1`; the
  catalog lists the 3.1 preview as Preview. `adk-rust --voice`, `adk-rust serve` and the
  `voice_home` example follow the constant. On Gemini Live, `gemini-live-1` tools that set no
  `ToolBehavior` are declared `BLOCKING` when no thinking level is set and `NON_BLOCKING` when
  one is, the only behavior the model accepts with a level. `GeminiPricing::for_model_id`
  prices `gemini-live-1` from <https://aistudio.google.com/docs/pricing#gemini-live-1>.
