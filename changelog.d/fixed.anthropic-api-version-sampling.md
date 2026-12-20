- **Anthropic API version `2026-10-21`** (`adk-model`, `adk-anthropic`): under `2026-10-21` and
  later, `AnthropicClient` (`adk-model`) refuses a request with `temperature`, `top_p` or
  `top_k` with `model.anthropic.sampling_unsupported`, and a document block in an assistant turn
  with `model.anthropic.version_unsupported_content`, before sending; both crates send budget
  thinking without the forced `temperature: 1.0` these versions reject. The default version
  stays `2023-06-01`.
