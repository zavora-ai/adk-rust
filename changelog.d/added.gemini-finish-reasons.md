- **Gemini finish reasons `CONTINUATION`, `MISSING_THOUGHT_SIGNATURE` and
  `MALFORMED_RESPONSE`** (`adk-gemini`, `adk-model`): `FinishReason` adds `Continuation`,
  `MissingThoughtSignature` and `MalformedResponse`; `GeminiModel` reports `Continuation` as
  `FinishReason::MaxTokens` and the other two as `FinishReason::Other`.
