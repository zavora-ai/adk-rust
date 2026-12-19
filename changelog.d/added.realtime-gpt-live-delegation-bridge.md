- **GPT-Live delegation bridge** (`adk-realtime`, `openai-live`): `DelegationBridge` runs each
  client delegation as a governed `Runner` run on the conversation so far, reports a held
  call to Live as waiting for approval, steers the caller's next utterance into the run
  (`Runner::steer`), discards the result of a run a newer delegation or `stop` superseded,
  and speaks the verified result as one commentary append of at most 500 estimated tokens.
  `DelegationHandler` takes a handler of your own. `openai-live` now depends on
  `adk-runner`.
