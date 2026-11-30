- **`InteractionStatus` is `#[non_exhaustive]` and reads unknown statuses** (`adk-gemini`,
  `interactions`): `RequiresContinuation` (a long-decode hop at its output cap, terminal) and
  `Unknown` (a status a later API revision adds) are added. `Interaction` and
  `CreateInteractionRequest` gain a `continuation_token` field, and
  `InteractionBuilder::continuation_token` sets it. The `gemini-interactions` transport ends a
  `requires_continuation` turn with `FinishReason::MaxTokens`.
