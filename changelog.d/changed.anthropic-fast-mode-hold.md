- **Anthropic fast mode set on the client is held at the priority tier** (`adk-model`): with
  `AnthropicConfig::with_fast_mode(true)` and no tier on the request, the spend hold is now
  taken at the fast-mode (priority) rate the request is billed at, not the standard rate, so a
  cost cap that admitted such a call at the standard bound may now refuse it. A request that
  asks for `ServiceTier::Standard` turns fast mode off and is held at the standard rate.
