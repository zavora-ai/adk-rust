- **Realtime hosts meter duration-billed sessions** (`adk-realtime`): `RealtimeAgent` and
  `RealtimeRunner` connect their model inside the run's `ModelCallScope`, so a GPT-Live
  session they host is metered and stopped at the run's spend cap instead of running
  uncapped.
- **`hang_up_on_freeze` retries a refused hang-up** (`adk-realtime`): four more attempts,
  half a second apart and doubling, before the call is logged as still up.
