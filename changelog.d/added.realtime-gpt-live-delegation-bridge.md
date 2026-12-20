- **GPT-Live delegation bridge** (`adk-realtime`, `openai-live`): `DelegationBridge` runs each
  client delegation as a governed `Runner` run on the conversation since the previous
  delegation, optionally as the Live session's acting agent (`with_acting_context`). A held
  call is reported to Live as waiting for approval and listed by `held`, and `resume` runs
  the runner's held-call path with the decision and speaks the result. The caller's next
  utterance is steered into the run (`Runner::steer`), every parallel delegation's result is
  spoken unless `stop` discards it, and the verified result goes back as one commentary
  append of at most 500 estimated tokens. `DelegationHandler` takes a handler of your own.
  `openai-live` now depends on `adk-runner`.
