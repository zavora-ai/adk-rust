- **Tool calling on local mistral.rs models** (`adk-mistralrs`): `MistralRsModel`,
  `MistralRsVisionModel` and `MistralRsAdapterModel` declare the request's tools to the model,
  send earlier calls and results back as `tool_calls` and `tool` messages with their call IDs,
  and turn tool calls in replies, parallel calls included, into `Part::FunctionCall`s, streamed
  or not. An `LlmAgent` runs them on the governed tool path. Malformed arguments keep the call,
  marked with `adk_core::invalid_tool_arguments`.
- **Generation settings and reasoning on mistral.rs models** (`adk-mistralrs`): the request's
  `temperature`, `top_p`, `top_k`, `max_output_tokens`, `stop_sequences` and penalties apply
  over the `MistralRsConfig` defaults, and `reasoning_content` becomes `Part::Thinking`. `MistralRsConfig::enable_thinking` and
  `max_num_seqs` are new; `seed`, `top_logprobs` and `response_modalities` fail with
  `model.unsupported_config`.
