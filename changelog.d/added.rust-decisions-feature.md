- **`decisions` umbrella feature** (`adk-rust`, in `full`): forwards `adk-model`'s `systemone`
  and `gemini-decisions`, so `GeminiDecisionModel`, `SystemOneDecisionModel` and
  `LogprobDecisionModel` are under `adk_rust::model` and, with the `DecisionModel` trait, in
  `adk_rust::prelude`. `OpenAIDecisionModel` stays with `openai`; Gemini Decisions on Google
  Cloud also needs `gemini-vertex`.
