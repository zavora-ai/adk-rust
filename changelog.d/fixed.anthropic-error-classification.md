- **Anthropic failures without an HTTP response get their real category** (`adk-model`): a
  decode failure is `Internal`; a stream, I/O or HTTP-client failure is `Unavailable` and
  retried; a validation or URL failure is `InvalidInput`; an abort is `Cancelled`. Each keeps
  its own message, and none records upstream status `0`. They were all `InvalidInput` and never
  retried.
- **Anthropic request IDs reach `AdkError` for every status** (`adk-model`): `AnthropicClient`
  turns on `Anthropic::with_detailed_errors`, so 400, 401, 403, 404 and 429 responses carry
  `details.request_id` and the API's `error.type` as `provider_error_code`, as 500 already did.
