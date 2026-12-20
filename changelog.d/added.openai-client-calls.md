- **Client-executed OpenAI calls on the governed path** (`adk-model`, `adk-agent`): a
  `shell_call`, `apply_patch_call`, `computer_call`, `custom_tool_call`, client
  `tool_search_call` or `mcp_approval_request` becomes a function call to the declared tool that
  runs it, so `LlmAgent` authorizes and runs it like any call; its answer goes back as the
  matching `*_output` item, and an MCP approval request is answered with an
  `mcp_approval_response` written from the authorization outcome. An approval request is never
  approved by default: with no `ToolPolicy` it waits for a confirmation decision, and with one
  only the policy's `Allow` or a decision approves it.
