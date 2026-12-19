- **Decision backends and routing hardened** (`adk-model`, `adk-gemini`):
  - OpenAI Decisions, Gemini Decisions, System One, vLLM and logprob read a choice or score
    answer only when it gives every option or level one probability summing to 1 within
    0.01; a missing, unknown or repeated key, or a one-based score, is `Unavailable` instead
    of renormalised.
  - A successful reply that cannot be read commits the call's spend hold and fails with the
    receipt under `details.metadata["receipts"]`, without a retry; a Gemini block that reports
    no usage costs 0.
  - Every decision attempt has a 60-second total timeout (`with_request_timeout`), and an HTTP
    error coded `misalignment_policy_violation` or `cyber_policy` is a policy stop.
  - OpenAI choice and score confidences are always `ProviderDefined`, and Gemini scores after
    Decision 1 always `SpreadAware`; an answer without one is `Unavailable`. Decision 1 is
    recognised behind `models/`.
  - `GeminiDecisionModel::from_google_cloud_client` takes the wrapped client's location and
    refuses an AI Studio client or another location, so regional prices match the endpoint.
  - System One reads a `refusal` as `Unavailable` unless the profile declares per-question
    refusal, fails a reply without `answers` with `model.systemone.response`, and refuses
    unsupported parts with `decision.profile`.
  - `LogprobDecisionModel` takes 64 questions by default (`with_max_questions`), holds the
    budget for every call, fails the request on an authentication, quota or policy-stop error,
    names its provider `logprob` unless `with_provider` sets one with a rate card, refuses a
    non-ASCII first label character with `LabelStyle::Names`, and matches raw `▁`/`Ġ` pieces.
  - `RoutedLlm` sends a request with no readable answer to the most capable route, reads only a
    normalised choice over every route, counts the decision model toward its data locality
    (`DecisionRouter::with_data_locality`), and matches route names before model names, with
    `model.routed.ambiguous_model` for a model several routes share.
- **Vertex AI calls time out, and locations are normalised** (`adk-gemini`): every Vertex AI
  REST call shares one client with the default connect and read timeouts instead of a client
  without any, `with_google_cloud` trims and lowercases its location, and
  `Gemini::google_cloud_location` reports it. An AI Studio Decisions HTTP 400 with any non-empty
  string `error.code` is a block, an unnamed code as `DecisionBlockReason::Other`.
