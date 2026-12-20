- **The Interactions transport refuses `gemini-3.1-flash-tts-preview`** (`adk-model`,
  `gemini-interactions`): the model shut down on 2026-12-18, so `InteractionTarget::parse` and
  `use_interactions_api` return `model.gemini.interactions.unsupported_target` before sending,
  in place of the provider's error. `gemini-3.8-flash-tts` replaces it on the `generateContent`
  path.
