- **Decision gate and decision models hardened** (`adk-core`, `adk-agent`, `adk-graph`):
  - `CodeActAgent` resumes a call the decision gate held on the decision recorded for it, as
    `LlmAgent` does, so a declined call no longer runs on a fresh gate answer.
  - The governed path waits for a `DecisionGate` at most `DecisionGate::timeout` (60 seconds
    by default, `DecisionModelGate::with_timeout`), ends the wait on a freeze, and records each
    raise as an approval record with the gate's per-rule details and an `info` log.
  - `DecisionTurn` ends on a refusal, a safety stop or a reply cut at the output limit instead
    of repairing it, and every error after a paid call carries its receipts, as do
    `PromptedDecisionModel` errors. The repair message names the parse error without quoting
    the reply.
  - `PromptedDecisionModel` sends its instructions as a system content and escapes `</input`
    in the state.
  - `DecisionProfile::check` refuses choice options that read alike and repeated score labels.
  - `ModelApprover` no longer approves on a confidence that is not a number, or on
    probabilities that are not normalised; the decision gate holds such an answer and the
    `Decider` fails on it (`Answer::is_normalized`).
  - An `Unsure` answer sets `Decision::unsure`; `DecisionNode` and `DecisionAgent` route it to
    the fallback and record `"unsure": true`.
  - The decision-model conformance suite fails on an `Unsure` answer from a bare backend, and
    `DecisionModelHarness::provider_refusal_request` checks a provider-signalled refusal
    against the profile.
  - `Receipted::new`, `ModelApprover::decision_request` and `DECISION_TURN_TRUNCATED_CODE`
    are public.
