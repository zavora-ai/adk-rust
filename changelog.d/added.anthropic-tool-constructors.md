- **Anthropic tool versions** (`adk-anthropic`): `tools::web_search_20260318()`,
  `tools::web_fetch_20260318()`, `tools::wait_20261101()`, `tools::code_execution_20260521()`
  and `tools::memory_20250818()` return the JSON definitions of tool versions `ToolUnionParam`
  does not model, for `send_raw`, `stream_raw` and `adk-model`'s raw path.
