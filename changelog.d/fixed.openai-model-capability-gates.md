- **OpenAI requests follow the capability row and the API's input rules** (`adk-model`): a
  `ConfigChange` becomes a `configuration_update` only on a model whose capability row offers
  configuration updates, so a model with no row (an older model, an Azure deployment name) no
  longer receives an item it rejects. `ToolChoice::Only` refuses a hosted tool, and a request
  that needs a tool ADK adds (`clock`, `video_read`), with
  `model.openai_responses.tool_choice_unsupported`. Documents a tool returns reach the model as
  `input_file` blocks in its output instead of being dropped, and a tool's video is refused with
  `model.openai_responses.unsupported_media`. `compact_history` maps a 4xx carrying a policy
  code (`cyber_policy`, `misalignment_policy_violation`, ...) to a final policy stop that is
  never retried.
- **OpenAI audio is counted as sent** (`adk-model`): the 64 MiB request audio budget counts
  `data:` URLs at their decoded size, and a receipt's `input_audio` no longer counts audio in a
  system content, which sends only its text.
