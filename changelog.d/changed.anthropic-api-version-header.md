- **`AnthropicConfig::api_version` reaches the `anthropic-version` header** (`adk-model`):
  3.0 ignored the setting and always sent `2023-06-01`. A configured version is now sent, so
  its API behaviour applies — under `2026-10-21` and later, sampling parameters and documents
  in assistant turns are refused before sending — and a version that is not a valid header
  value fails `AnthropicClient::new`.
