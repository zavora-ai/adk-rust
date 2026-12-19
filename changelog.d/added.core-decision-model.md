- **Decision models** (`adk-core`): the `DecisionModel` trait answers named, bounded questions
  about a state — `Binary`, `Choice` and `Score` questions, or a provider's own kind, over
  `Part`s — with one probability vector per question in request order, a `Confidence` that
  names its kind, a `Readout` provenance (`Native`, `LogprobReadout`, `Recalibrated`,
  `Sampled`, `Prompted`) and a `Receipt`. A whole-request block is
  `DecisionOutcome::Blocked`; a single refusal is `AnswerStatus::Refused`, beside `Unsure` and
  `Unavailable`. `DecisionProfile::check` refuses a request before it is sent, with
  `decision.invalid_request` or `decision.profile` naming the first limit it breaks;
  `Answer::choice`, `Answer::score` and `normalize_probabilities` normalise weights to sum to 1
  within `PROBABILITY_TOLERANCE`; `DecisionRequest::input_digest` is the receipt's input
  digest. The `conformance` feature adds `decision_model_conformance_tests!` and
  `DecisionModelHarness`, the suite every backend passes.
