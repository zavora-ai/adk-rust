- **OpenAI Decisions** (`adk-model`, feature `openai`): `OpenAIDecisionModel` implements
  `DecisionModel` over `POST /v1/decisions` on `gpt-6-luna` — up to 400 `predicate`, `choice`
  and `score` questions about text and images, with 255 options and 10 levels, answered with
  `Readout::Native` probabilities in request order. A refused question is
  `AnswerStatus::Refused` and leaves the others answered. `cache_key` and `end_user` map to
  `prompt_cache_key` and `safety_identifier`; `extensions["openai"]` and
  `["openai-decisions"]` merge into the body and win. The receipt carries the served model,
  the `x-request-id`, usage with cache reads and writes, and the cost from the
  `openai-decisions` rate card; calls are metered under the current `ModelCallScope`, and a
  billed response that cannot be read fails with its usage attached. The backend passes the
  decision-model conformance suite against recorded responses.
