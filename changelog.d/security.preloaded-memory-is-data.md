- **Preloaded memories are data, not instructions** (`adk-tool`): `PreloadMemoryTool`'s
  before-model callback added stored text to the system instruction, unmarked, so a sentence a
  user or an ingested document planted in one session directed the agent in the next. It now adds
  the memories to the user's message, in an `<untrusted-content source="memory">` block a stored
  text cannot close. `format_memory_results_as_text` returns that block.
