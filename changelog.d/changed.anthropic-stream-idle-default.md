- **Anthropic streams wait 10 minutes for data, not 30 seconds** (`adk-anthropic`,
  `adk-model`): a stream that sent nothing for 30 seconds failed with a timeout, which a model
  thinking at high effort reaches before its first token. The default now matches the idle
  bound of the other provider clients; `AnthropicClient::with_timeouts` and
  `Anthropic::with_http_timeouts` still set another.
