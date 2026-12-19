- **OpenAI Responses reads every output item and ends settled turns** (`adk-model`):
  - An output item the client does not model no longer fails the turn. A new item type,
    `compaction`, `tool_search_call`, `tool_search_output` and the `*_output` items become
    `adk_core::OpaqueItem` parts, and a replayed model turn sends them back unchanged, on HTTP
    and WebSocket. A hosted tool call the SDK cannot read, such as an MCP call carrying a
    typed error object, is kept the same way. Background polls read items the same way.
  - `incomplete` for `steered`, `reasoning_deadline_exceeded` or `max_messages` finishes with
    `FinishReason::Steered`, `DeadlineExceeded` or `Other` instead of failing; tool calls the
    model finished before the stop stand.
  - `misalignment_policy_violation` and `cyber_policy`, over HTTP, mid-stream or over
    WebSocket, fail with `model.policy_stop` and are never retried.
  - An `x-adk-openai-tool` declaration is sent as declared; one the SDK does not model no
    longer becomes a function tool.
  - Image and document `InlineData` and `FileData` parts map to `input_image` and
    `input_file`. Audio, video, other file types and URIs OpenAI cannot fetch fail with
    `model.openai_responses.unsupported_media`, `unsupported_file_type` or
    `unsupported_file_uri` instead of being dropped.
