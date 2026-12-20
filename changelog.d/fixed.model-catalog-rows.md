- **Catalog rows and snapshot resolution** (`adk-model`): a retired Mistral `-YYMM` release
  such as `mistral-large-2411` no longer resolves to the current model's price. Every
  replacement names a model still offered: the retired and deprecated Gemini Live models point
  at `gemini-live-1`, `gemini-3.1-flash-lite-preview` at `gemini-3.5-flash-lite`, and
  `grok-build-0.1` has a catalog row. Capability rows cover `gemini-3.6-flash`,
  `gemini-3.1-pro-preview`, `gemini-live-1`, `gemini-4-live`, `gemini-live-duplex-1`,
  `claude-fable-5-1`, `claude-fable-5`, Mistral 5 Flash and Nano, `mistral-medium-latest`, and
  GLM 5.3 and 5.3 Flash on Mistral (`low`, `high`, `max`), whose request effort is now sent;
  `gpt-6.2-sol` defaults to medium effort, and `gemini-helium` lists Search, code execution and
  computer use. Mistral's `zai-glm-5`, `zai-glm-latest` and `deepseek-v4-flash-1017` are
  priced as the models they name. `PRICING_EFFECTIVE_DATE` is 2026-12-19.
