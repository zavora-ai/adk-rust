- **One response after parallel tool results** (`adk-realtime`): `RealtimeAgent` requested a
  response per tool, which OpenAI refuses while one is active and which ended the session. All
  three runners now send every result under its call ID and request one response once all are
  in. No request is made while a response is active or the caller is speaking, and one the
  provider refuses is repeated after the active response. A tool that is running when the
  session ends finishes and is recorded, and `RealtimeRunner::run` reports the disconnect
  instead of the failed send. A call the provider delivers again while its tool runs waits for
  that run, so the action ledger answers it instead of reporting an unknown outcome.
