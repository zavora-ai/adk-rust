- **Anthropic async tools** (`adk-model`): `AnthropicClient` sends a pending tool result
  (`PendingToolResult`) as a `tool_result` with `status: "running"` that keeps the tool's own
  pending answer after the running text, declares the `wait_20261101` tool, and keeps the
  call's later result final. A `wait` call from the model ends the turn as an opaque item and
  is answered in the next message. Async tools follow the model's `async_tools` capability row;
  `with_async_tools(true)` turns them on from the first request and for a model whose row is
  unknown, `with_async_tools(false)` turns them off. A tool of the caller's named `wait` keeps
  them off where they follow the row, and fails the first request under
  `with_async_tools(true)`; on-demand compaction is refused only while an async call has no
  final result.
