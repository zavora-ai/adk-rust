- **`extensions["openai"]` request keys reach the Responses body, checked** (`adk-model`):
  `OpenAIResponsesClient` now sends the extension's `tool_choice`, `prompt_cache_key`,
  `prompt_cache_options`, `safety_identifier`, `parallel_tool_calls` and every documented
  `service_tier` string, which 3.0 ignored (it read four tier strings). Each passes the check its
  `RequestOptions` counterpart does: a tier the model is not served at, `batch` or an unknown
  tier, a `none`, `required` or named choice the capability row rejects, a cache key over 64 or
  an identifier over 128 characters, and a `prompt_cache_options` that is not an object are
  refused before sending. The extension's `prompt_cache_options` keys win one by one over the
  neutral TTL and diagnostics instead of replacing them.
- **A per-request `xhigh` on a client built with `Max` is sent as `xhigh`** (`adk-model`): 3.0
  sent the client's `max`.
