- **Anthropic request IDs reach `AdkError` for every status** (`adk-model`): `AnthropicClient`
  turns on `Anthropic::with_detailed_errors`, so 400, 401, 403, 404 and 429 responses carry
  `details.request_id` and the API's `error.type` as `provider_error_code`, as 500 already did.
