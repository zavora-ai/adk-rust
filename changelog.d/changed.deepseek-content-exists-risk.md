- **DeepSeek input rejections are policy stops** (`adk-model`): the safety check's HTTP 400
  `Content Exists Risk` fails with `AdkError::policy_stop("deepseek", "content_exists_risk", …)`,
  carrying the usage when DeepSeek reports it, instead of an `InvalidInput` API error, so
  `FallbackLlm` no longer sends the rejected input to the next model.
