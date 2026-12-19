- **Persistent reasoning on `OpenAIResponsesClient`** (`adk-model`): `persistent_reasoning: true`
  in the `openai` extension sends `reasoning.experimental.persistent.deadline: "24h"` with the
  `clock` tool and no effort, and `renew_reasoning_deadline: true` appends the renewing
  `configuration_update`. A model without it, a stored conversation and `truncation: auto` are
  refused before sending. Timing items and the reasoning beside them replay in their original
  order, and the latest deadline is in `provider_metadata["openai"]["reasoning_deadline"]`.
