- **Anthropic request options** (`adk-model`, feature `anthropic`): `AnthropicClient` maps
  `RequestOptions` onto the Messages API — `effort` to `output_config.effort` (`xhigh` and
  `max` included, clamped or refused per the capability row), `tool_choice` to `none` or `any`,
  `service_tier` `Priority` to `speed: "fast"` and `Standard` to no `speed`, `cache.ttl` and
  `cache.breakpoints` to `cache_control`, and `end_user` to `metadata.user_id`. A forced tool
  choice on the Claude 5 models that return 400 for it, `ToolChoice::Only` with names, and a
  tier the Messages API does not serve fail before sending; options with no Anthropic field
  are logged at debug level.
