- **Streamed Gemini Interactions turns keep all their content** (`adk-gemini`, `adk-model`,
  `gemini-interactions`): a function call's arguments are read from `arguments_delta` fragments
  and its name and id from its `step.start`; a `model_output` step's first content on
  `step.start` reaches the turn; thought signatures on `step.start` or in a `thought_signature`
  delta, and `thought_summary` text, arrive as `Part::Thinking`. A short reply or a tool call
  no longer ends the turn with `model.empty_response`, and the closing `data: [DONE]` ends the
  `InteractionBuilder::stream` stream instead of failing it.
