- **Gemini request options** (`adk-model`, feature `gemini`): `GeminiModel` reads
  `RequestOptions`. `effort` becomes the thinking level in place of
  `GenerateContentConfig::effort`, clamped to the model's capability row or refused with
  `model.gemini.effort_unsupported` under `EffortPolicy::Refuse`; `tool_choice` becomes the
  function-calling mode, with an empty `Only` as `NONE` and `Only` with names refused
  (`model.gemini.tool_choice_unsupported`), since `ANY` would force a call on every turn. On
  the Interactions transport, `tool_choice` becomes `generation_config.tool_choice` and
  `service_tier` the interaction's `service_tier` (`standard`, `flex`, `priority`); the
  `generateContent` transport sends no tier and refuses any but `auto` and `standard`
  (`model.gemini.service_tier_unsupported`).
