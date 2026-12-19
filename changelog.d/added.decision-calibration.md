- **Decision thresholds and calibration runs** (`adk-core`, `adk-eval`): `ThresholdStore` keeps
  the caller's thresholds under a `ThresholdKey` of provider, model version, question
  fingerprint and batch fingerprint (SHA-256 over the ordered question fingerprints), so a
  threshold tuned on one batch shape never applies to another. `ThresholdedDecisionModel` and
  `apply_thresholds` turn answers below their stored threshold into `AnswerStatus::Unsure`; an
  answer with no stored threshold stays answered, and a threshold applies only to the
  confidence kind and readout it was tuned on. `adk_eval::CalibrationRun` sends labelled
  examples to a `DecisionModel`, reports a reliability curve per question and chooses the lowest
  confidence that reaches a target accuracy; `CalibrationReport::write` stores the thresholds.
