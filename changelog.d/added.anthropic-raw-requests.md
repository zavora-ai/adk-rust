- **Raw Anthropic requests** (`adk-anthropic`, `adk-model`): `Anthropic::send_raw`,
  `stream_raw`, `send_raw_with_headers` and `stream_raw_with_headers` send a
  `serde_json::Value` Messages body and return the typed `Message` and stream events. Through
  `AnthropicClient`, a request adapter that adds a field `MessageCreateParams` does not model
  sends the body through the raw path instead of failing, and an
  `extensions["anthropic"]["built_in_tools"]` entry `ToolUnionParam` cannot hold is sent as
  given instead of failing with `model.anthropic.invalid_tool`.
