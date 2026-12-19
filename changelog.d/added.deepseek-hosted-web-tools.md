- **DeepSeek hosted web tools** (`adk-model`, feature `deepseek`; `adk-tool`; `adk-core`):
  `adk_tool::DeepSeekHostedWebTool::web_search()` and `::read_url()` declare
  `deepseek_web_search` and `deepseek_read_url` to `DeepSeekClient` on `deepseek-flash`. A
  response's `server_tool_calls` is kept as an `OpaqueItem` and sent back unchanged, each
  `signature` included; `url_citation` annotations become `citation_metadata`, and
  `usage.server_tool_use` becomes `builtin_tool_uses`. A hosted tool declared twice, declared
  with an option, named by `tool_choice`, or sent to another model is refused before sending.
  `NativeWebSearchTool::DeepSeekHostedWebSearch` names the hosted search.
