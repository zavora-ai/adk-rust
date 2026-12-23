- **A streamed Anthropic turn takes events of up to 8 MiB** (`adk-anthropic`, `adk-model`): one
  event over 64 KiB ended the turn, so web fetch, web search and code execution failed when
  their result, which arrives whole in one event, was long. The bound is
  `Anthropic::with_max_stream_event_bytes` and `AnthropicClient::with_max_stream_event_bytes`,
  and it covers everything a stream holds. Reading an event takes time in proportion to its
  length: the reader searched its buffer from the start for every chunk and moved the rest of
  it after every event.
