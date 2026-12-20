- **Held calls keep their approval window outside the two agents** (`adk-realtime`,
  `adk-graph`, `adk-server`): `RealtimeAgent` answers a held call with a confirmation-pending
  response, not an error, so the hold stays in the session and a later run resumes it.
  `RealtimeAgent`, `IntegratedRealtimeRunner`, governed graph nodes and the AWP edge record the
  window when a call is first held and pass it on resume (`CallFacts::with_held_window`), so an
  approval after it closed declines the call. Realtime runners honour `Tool::requires_confirmation`.
  Fixes E-CORE-2 (remainder).
