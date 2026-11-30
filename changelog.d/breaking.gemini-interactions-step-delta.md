- **`StepDelta` follows the documented stream** (`adk-gemini`, `interactions`): the
  `StepDelta::FunctionCall` variant, a delta shape the Interactions API does not send, is
  removed; `ArgumentsDelta`, `ThoughtSignature`, `ThoughtSummary`, `Image`, `Audio`, `Document`
  and `Video` are added, and the enum is `#[non_exhaustive]`.
  `InteractionSseEvent::InteractionStatusUpdate` gains a `continuation_token` field.
