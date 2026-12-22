- **Gemini Interactions sends tool results in the default stateful mode** (`adk-model`): a
  request that continued an interaction carried only the last turn, so the model never saw the
  results of parallel calls or anything else added since its own turn. It now carries
  everything the server does not hold, and the full transcript when the history was rewritten.
  An expired `previous_interaction_id` falls back to the transcript in streaming mode too, and
  signed `thought` steps are replayed.
