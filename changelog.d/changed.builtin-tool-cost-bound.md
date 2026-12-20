- **A built-in tool's cost bound comes from its own fee** (`adk-model`):
  `PricingCatalog::max_cost_micro_usd` prices each declared built-in tool at its recorded fee,
  never another tool's. A server-run tool with no recorded fee — OpenAI `code_interpreter` and
  hosted shell (container-billed), MCP, image generation, Anthropic code execution — leaves the
  call unbounded, so a cost cap refuses it; 3.0 bounded Anthropic code execution with `max_uses`
  at web search's $0.01 per use, Gemini 2.5 code execution or URL context at the grounding
  fees, and a capped server tool off the vendor's own API (Anthropic web search on Bedrock),
  where no fee is recorded, at zero. A per-use tool priced at zero (Anthropic web fetch, Gemini code execution, Meta's
  `code_interpreter` pilot) still needs `max_uses` or `max_tool_calls`, and a fee recorded with
  an end bounds only while it stays in force for the next day. Client-executed tools
  (Anthropic's computer and browser toolsets, bash, text editor and memory, OpenAI
  `apply_patch` and a `local` shell) need neither.
- **A built-in tool fee added later overrides an earlier one** (`adk-model`):
  `PricingCatalog::with_builtin_tool_fee` matches the latest fee for a kind and model first, in
  both the cost and the bound; 3.0 matched the first one added, so an override of a standard fee
  was ignored.
