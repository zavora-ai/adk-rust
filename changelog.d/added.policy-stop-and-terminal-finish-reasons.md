- **Policy stops are final** (`adk-core`, `adk-model`): `AdkError::policy_stop(provider,
  policy, message)` is the error for a request a provider stopped under its safety policy,
  such as OpenAI's `misalignment_policy_violation` — `Forbidden`, code `model.policy_stop`,
  the provider's reason in `details.metadata["policy"]`. `AdkError::is_policy_stop()`
  identifies it and `is_retryable()` is always false for it; `RetryConfig` never retries it,
  whatever the classifier says, and `FallbackLlm` never sends the request to another model.
- **`FinishReason::Steered` and `FinishReason::DeadlineExceeded`** (`adk-core`): terminal
  states, not errors, for a turn a steering input redirected (OpenAI `steered`) and one whose
  time limit ran out (OpenAI `reasoning_deadline_exceeded`, GPT-Live `expired`).
