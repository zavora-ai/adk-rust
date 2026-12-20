- **DeepSeek requests leave out the output cap and the penalties** (`adk-model`):
  - `DeepSeekConfig::v4_pro` and `DeepSeekConfig::reasoner` no longer cap output at 8,192
    tokens. `max_tokens` counts thinking tokens, so long reasoning ended in `MaxTokens`
    before any answer; the server default now applies. `with_max_tokens` sets a cap.
  - `presence_penalty` and `frequency_penalty`, which DeepSeek ignores, are no longer sent.
