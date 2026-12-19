- **Advisory decision gate on the governed path** (`adk-core`, `adk-agent`): `DecisionGate`
  asks about each tool call the policy and the tool guardrails allow, and its `GateAdvice` can
  turn `Allow` into `RequireApproval`, never the reverse. `DecisionModelGate` asks any
  `DecisionModel` its `GateRule`s — a question and the outcomes whose probability, at or above
  the caller's threshold, hold the call; a refused, unsure, unavailable or missing answer, a
  blocked request and a gate error hold it too. `LlmAgentBuilder::decision_gate`,
  `CodeActAgentBuilder::decision_gate` and `ToolGate::with_decision_gate` attach one. A held
  call is audited with `policy_ref` `decision_gate`, is never decided by the run's
  `ToolReviewer`, and resumes on the decision recorded for it.
