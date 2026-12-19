- **DeepSeek requests and failures match the current API** (`adk-model`):
  - A request's effort is sent at its own level: `low` is no longer sent as `high`, and
    `none` turns thinking off for the call. The `ReasoningEffort` docs describe the API's
    aliases correctly.
  - `DeepSeekConfig::v4_pro` and `DeepSeekConfig::reasoner` no longer cap output at 8,192
    tokens. `max_tokens` counts thinking tokens, so long reasoning ended in `MaxTokens`
    before any answer; the server default now applies.
  - On `deepseek-flash`, images a tool returns stay in its `tool` message, and images in a
    `system` message are sent as images. `deepseek-v4-pro` still receives them in a user
    message after the tool messages.
  - A generation that fails after HTTP 200 fails the call with the usage DeepSeek billed
    for it: a non-streaming body carrying `error` with `model.deepseek.stream_error`,
    retryable `Unavailable` unless the error names another category, as a stream's final
    error chunk already did; `finish_reason: "insufficient_system_resource"` with the
    retryable `model.deepseek.insufficient_system_resource` instead of an answer finished
    with `Other`. `finish_reason: "aborted"` marks the response interrupted.
  - The reasoning of a config that sets no thinking mode, such as `DeepSeekConfig::v4_flash`,
    streams as it arrives instead of arriving with the final chunk.
  - `presence_penalty` and `frequency_penalty`, which DeepSeek ignores, are no longer sent.
