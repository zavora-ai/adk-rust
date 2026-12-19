- **System One, vLLM and logprob decision backends** (`adk-model`, feature `systemone`):
  `SystemOneDecisionModel` implements `DecisionModel` over System One servers
  (`POST /v1/systemone`: state, positional images, questions keyed by name, `box` questions as
  extensions) and vLLM's text-only `POST /v1/decisions`, where a `refusal` answer is
  `AnswerStatus::Refused` and HTTP 501 leaves every question `Unavailable`; confidences are
  normalised entropy. `LogprobDecisionModel` reads answers from the first token's
  `top_logprobs` over any OpenAI-compatible chat endpoint, one call per question, as a softmax
  over the option labels (`LabelStyle::Letters` or `Names`, `Readout::LogprobReadout`), and
  refuses labels that cannot be told apart by their first character with
  `model.logprob.label_tokens` before sending; its confidence is provider-defined, the top
  label's share times the label mass. All three pass the decision-model conformance
  suite and are metered with receipts.
