- **DeepSeek discovery and balance** (`adk-model`, feature `deepseek`):
  `DeepSeekClient::list_models` reads `GET /models` into `DeepSeekModelInfo` (limits,
  modalities, effort levels, Anthropic Messages capabilities) and `DeepSeekClient::balance`
  reads `GET /user/balance`. A catalog drift test checks the catalog against a recorded
  `/models` answer, and the context windows of `deepseek-flash` and `deepseek-v4-pro` are
  1,048,576 tokens, as `/models` reports. The DeepSeek documentation adds a computer-use
  recipe over the `dsh_cua` MCP server, and the Ollama guide lists the current DeepSeek tags.
