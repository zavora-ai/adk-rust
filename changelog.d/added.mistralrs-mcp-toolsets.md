- **MCP servers as governed toolsets for local models** (`adk-mistralrs`, feature `mcp`):
  `McpClientConfig::connect` connects each enabled stdio or Streamable HTTP server as an
  `adk-tool` `McpToolset` named after the server, with `allowed_tools` and `tool_prefix`, for an
  `LlmAgent`. Every MCP call goes through `adk_core::authorize_tool_call`; mistral.rs's own MCP
  client, which runs tools inside the engine, is not used.
