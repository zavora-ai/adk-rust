- **Prompted decision model and `Decider` on any decision backend** (`adk-core`):
  `PromptedDecisionModel` answers `DecisionRequest`s with any `Llm`, one schema-constrained
  call per question, putting all probability on the option the model names, with its stated
  confidence as `ConfidenceKind::Prompted`, `Readout::Prompted`, and a receipt that adds up the
  calls; it passes `decision_model_conformance_tests!`. `Decider` now asks its choice through
  it, sending the same request as before, and `Decider::with_decision_model` sends the choice
  to any `DecisionModel`. `NamedAnswer::rationale` (`with_rationale`) carries a model's reason.
