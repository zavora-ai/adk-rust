- **Gemini request options** (`adk-model`, feature `gemini`): `GeminiModel` reads
  `RequestOptions`. `effort` becomes the thinking level in place of
  `GenerateContentConfig::effort`, clamped to the model's capability row or refused with
  `model.gemini.effort_unsupported` under `EffortPolicy::Refuse`; `tool_choice` becomes the
  function-calling mode (`Only` as `ANY` with `allowed_function_names`); on the Interactions
  transport, `tool_choice` becomes `generation_config.tool_choice` and `service_tier` the
  interaction's `service_tier` (`standard`, `flex`, `priority`).
