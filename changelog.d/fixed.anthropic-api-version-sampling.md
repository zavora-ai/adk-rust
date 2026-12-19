- **Anthropic API version `2026-10-21`** (`adk-anthropic`, `adk-model`): under `2026-10-21` and
  later, a request with `temperature`, `top_p` or `top_k` fails with
  `model.anthropic.sampling_unsupported` before sending, and budget thinking is sent without the
  forced `temperature: 1.0` these versions reject. `AnthropicConfig::api_version` now reaches
  the `anthropic-version` header; it was ignored. The default version stays `2023-06-01`.
