- **Model reviewer and judges on any decision model** (`adk-core`, `adk-eval`):
  `ModelApprover::with_decision_model` asks the review verdict of a `DecisionModel` as a
  `deny`/`escalate`/`approve` score question; an approval or denial needs both the level's
  probability and the answer's confidence at `min_confidence`, and anything else escalates.
  `LlmJudge::with_decision_model` and `StructuredJudge::with_decision_model` ask each judgement
  as a score question, scored as the probability-weighted mean of its levels, with what is
  judged sent as untrusted state; `Evaluator::set_judge` puts such a judge in an evaluator. The
  prompted path stays the default for all three.
