- **`ThinkingLevel` is `#[non_exhaustive]` and adds `XHigh`** (`adk-gemini`, `adk-model`): the
  `xhigh` level runs on `gemini-4-neon` and `gemini-4-hydrogen`. `adk_core::Effort` has no level
  above `High`, so `XHigh` is set through `ThinkingConfig::with_thinking_level`.
