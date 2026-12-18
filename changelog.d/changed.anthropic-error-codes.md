- **Anthropic failures without an HTTP response have their own codes** (`adk-model`): they
  were all `model.anthropic.api_error` with provider code `client_error`. They are now
  `model.anthropic.decode`, `model.anthropic.stream`, `model.anthropic.transport`,
  `model.anthropic.validation`, `model.anthropic.invalid_url`, `model.anthropic.aborted`,
  `model.anthropic.unknown` and `model.anthropic.unimplemented`. For one minor release,
  `details.metadata["previous_code"]` holds `model.anthropic.api_error` on these errors. A
  streamed turn that such a failure ends carries the same code as its `error_code` instead of
  `client_error`.
- **`AnthropicClient::inner()` returns every HTTP error as `adk_anthropic::Error::Api`**
  (`adk-model`): with its status, error type and request ID. The status predicates, such as
  `is_rate_limit()`, answer as before; `inner().clone().with_detailed_errors(false)` restores
  the per-status variants.
