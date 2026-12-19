- **Model capability rows** (`adk-model`): `catalog::capabilities(provider, model)` returns a
  `ModelCapabilities` row for current OpenAI, Anthropic, Gemini, DeepSeek, Muse and Mistral
  models — the `EffortLevel`s the model accepts and its default, the `RequestParameter`s it
  refuses or ignores, its `ServiceTier`s, `CapabilitySupport` for async tools, persistent
  reasoning, configuration changes and compaction, and its context and output limits from the
  pricing catalog. `catalog::validate_effort` sends the nearest accepted level under
  `EffortPolicy::Clamp` and refuses under `EffortPolicy::Refuse` with
  `model.<provider>.effort_unsupported`. The Mistral Large 4 effort check reads its model IDs
  and levels from the table.
