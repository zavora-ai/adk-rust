- **`ElevenLabsTts` has no built-in voices** (`adk-audio`): the four catalog voices were removed by
  ElevenLabs or expire on December 31, 2026. Set `TtsRequest::voice` to a voice id from your
  account, or call the new `load_voices()`, which fills `voice_catalog()` from the account. A
  request without a voice uses the first loaded voice; when none are loaded it returns an error
  that names both options.
