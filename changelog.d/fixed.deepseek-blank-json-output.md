- **A blank DeepSeek JSON Output reply is a retryable error** (`adk-model`, feature
  `deepseek`): DeepSeek sends spaces in place of JSON it cannot complete, so a
  `response_format: json_object` reply with blank content and `finish_reason: "stop"` fails
  with `model.deepseek.blank_json_output`, a retryable `Unavailable` that carries the billed
  usage. The DeepSeek docs name `OpenAIResponsesClient` on `https://api.deepseek.com` as the
  path that enforces a `json_schema`.
