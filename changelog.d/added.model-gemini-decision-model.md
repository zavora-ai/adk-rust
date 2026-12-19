- **Gemini Decisions as a `DecisionModel`** (`adk-model`, feature `gemini-decisions`, which
  implies `gemini`): `GeminiDecisionModel` implements `DecisionModel` over the `adk-gemini`
  Decisions client on AI Studio, or on Google Cloud through `from_google_cloud_client` (an
  Experimental path while the API is in Preview) — up to 1,000 `noul`, `choice` and `score`
  questions about text, images, audio, video and documents, answered with `Readout::Native`
  probabilities in request order; Decision 2 score confidences are `SpreadAware`. Both block
  shapes (AI Studio's HTTP 400 with a string code, Google Cloud's `prompt_feedback`) are
  `DecisionOutcome::Blocked` with every question refused. Request instructions open every
  question; question names that are not valid keys are sent by position. The receipt carries
  usage by modality and the cost from the `gemini-decisions` rate card, with the priority and
  `us`/`eu` regional rates on Google Cloud; calls are metered under the current
  `ModelCallScope`. The backend passes the decision-model conformance suite against recorded
  responses.
