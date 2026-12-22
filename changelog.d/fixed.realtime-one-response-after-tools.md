- **One response after parallel tool results** (`adk-realtime`): `RealtimeAgent` requested a
  response per tool, which OpenAI refuses while one is active and which ended the session. All
  three runners now send every result under its call ID and request one response once all are
  in. No request is made while a response is active or the caller is speaking, and one the
  provider refuses is repeated after the active response. A tool that is running when the
  session ends finishes and is recorded, and `RealtimeRunner::run` reports the disconnect
  instead of the failed send. That wait is bounded by the tool timeout, so a call nobody
  approves does not keep a session open. A call the provider delivers again while its tool
  runs waits for that run, so the action ledger answers it instead of reporting an unknown
  outcome.
- **A failing tool or run leaves no call unanswered** (`adk-realtime`): a tool that panics is
  answered with an error on every runner, and the session goes on. `RealtimeAgent` and
  `RealtimeRunner::run` report a provider error, a guardrail block, a spend refusal or a handler
  error only once the running tools have finished and are recorded, and start no call that was
  still waiting. With session recovery, a result that arrives while the session reconnects is
  delivered to the session that takes over.
- **Tools on the realtime runners take their resource lane** (`adk-realtime`):
  `Tool::resource_lane` was read by `LlmAgent` alone.
