- **Anthropic bearer-token credentials** (`adk-model`): `AnthropicClient::with_auth_token`
  sends `Authorization: Bearer` in place of `x-api-key`; `AnthropicClient::from_env` reads
  `ANTHROPIC_API_KEY`, then `ANTHROPIC_AUTH_TOKEN`; `with_token_provider` asks an
  `AnthropicTokenProvider` for a fresh token before every attempt.
- **Anthropic retry hints** (`adk-anthropic`): an error response's `x-should-retry: false`
  stops a retry and `true` retries any status but a 4xx, and `Anthropic::with_max_retry_after` replaces the fixed
  60-second limit on the `retry-after` a retry waits for.
