- **OpenAI Responses requests take their shape from the capability table** (`adk-model`):
  `temperature` and `top_p` are left out for models that refuse them, in place of an API error;
  system text goes first in `input` as a `developer` message on GPT-6.2 and later, which bill
  `instructions` uncached; and replayed assistant text carries `phase: final_answer` on models
  that take message phases.
