- **Gemini Live Interactions** (`adk-realtime`, `gemini-interactions`, Experimental):
  `gemini::interactions::GeminiInteractionsModel` runs `gemini-live-1` as a stateful
  interaction, created with `POST /v1beta/interactions` and attached over the
  `interactions/live` WebSocket, behind `RealtimeModel` and `RealtimeSession`, so
  `RealtimeAgent` and `RealtimeRunner` host it and its tool calls run through the governed
  path. A session in a metered `ModelCallScope` meters its tokens at `gemini-live-1`'s
  published prices (`InteractionsPricing`), refuses to start when the scope cannot cover a
  hold (an unpriced model under a cost cap included), and marks each `ResponseDone` so the
  response meter does not commit its usage twice. Repeated and stale tool results are dropped
  locally, both `interaction.cancelled` spellings end the session, unknown frames are ignored,
  and `interaction.requires_reconnection` arrives as a `SessionUpdated` event. Sanitized
  frames recorded against the service are in `adk-realtime/tests/fixtures/gemini_interactions/`.
