- **Opt-in recovery of long-lived realtime sessions** (`adk-realtime`, `recovery` feature,
  Experimental; `adk-rust` `realtime-recovery`): `RealtimeRunnerBuilder::recovery` or a
  `RecoverySupervisor` reconnects a session when its transport drops or the provider asks
  for a rotation, through a provider's new `RealtimeRecovery` hook and within a bounded
  `RecoveryPolicy` (attempts, backoff ceiling, timeouts, write queue). Tool calls in flight
  keep their call IDs and run once, held calls stay held, the meter and spend cap carry over,
  a governance freeze stops recovery, and terminal errors surface unchanged. Hooks ship for
  Gemini Live session resumption (`GeminiLiveRecovery`, which also rotates on `goAway`) and
  the GPT-Live sideband (`LiveSidebandRecovery`). Without a policy the runner does not
  reconnect, as before. Gemini Live's `goAway` now reaches callers as a `SessionUpdated`
  event carrying `goAway`, where it was `Unknown`.
