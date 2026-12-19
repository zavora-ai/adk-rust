- **Anthropic async tools** (`adk-model`): `AnthropicClient` sends a pending tool result
  (`PendingToolResult`) as a `tool_result` with `status: "running"`, declares the
  `wait_20261101` tool, and keeps the call's later result final. A `wait` call from the model
  ends the turn as an opaque item and is answered in the next message. Async tools follow the
  model's `async_tools` capability row; `with_async_tools(true)` turns them on from the first
  request and for a model whose row is unknown, `with_async_tools(false)` turns them off.
