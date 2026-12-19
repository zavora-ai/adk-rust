- **Judge questions can be calibrated** (`adk-eval`): `LlmJudge::semantic_match_request`,
  `rubric_request`, `safety_request` and `hallucination_request`, and
  `StructuredJudge::judge_request` and `rubric_request`, return the decision request each
  judgement sends, so `CalibrationRun` tunes thresholds for the judges' own questions. A judge on
  a decision model refuses a rubric level or scale point scored outside 0.0..=1.0 with
  `EvalError::ConfigError` before any call.
- **Calibration runs keep the answers they paid for** (`adk-eval`): `CalibrationRun::run` checks
  every label before the first request, lists an example whose request fails in
  `CalibrationReport::failed` (`FailedExample`) and goes on; a budget, spend-cap or kill-switch
  refusal still ends the run. A boolean label names a boolean choice option.
