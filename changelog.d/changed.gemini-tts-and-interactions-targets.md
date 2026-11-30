- **Current Gemini TTS model, Interactions targets and Antigravity agent** (`adk-audio`,
  `adk-model`, `adk-gemini`): `GeminiTts` and `GEMINI_TTS_DEFAULT` use `gemini-3.8-flash-tts`,
  since `gemini-3.1-flash-tts-preview` shuts down on 2026-12-18. The `gemini-interactions`
  allowlist matches Google's supported list: it adds the Gemini 4 models, `gemini-3-flash-preview`,
  the Gemini 2.5 models, the image and TTS models, `gemma-4-31b-it`, `gemma-4-26b-a4b-it`,
  `lyria-3.5` and the `antigravity-preview-09-2026` agent, and drops the shut-down
  `deep-research-pro-preview-12-2025`. `InteractionBuilder::antigravity()` targets
  `antigravity-preview-09-2026`, which runs in the background and takes function tools; its
  local tools take PascalCase parameters.
