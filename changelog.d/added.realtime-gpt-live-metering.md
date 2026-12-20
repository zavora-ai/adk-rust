- **Duration metering for GPT-Live** (`adk-realtime`): `DurationUsage` and `DurationPricing`
  price duration-billed sessions in integer micro-dollars (GPT-Live: $0.05 per active
  minute, $0.02 per standby minute, $0.02 more per minute of shared video on `gpt-live-1.2`;
  `DurationPricing::gpt_live_for` prices by model). `LiveMeter` (`openai-live`) meters the
  session, not a socket: it reserves each next minute in the run's spend ledger and budget
  on its own clock, ten seconds ahead of use, commits Live's running totals once each with
  an `openai-live` receipt, settles on `session.closed`, and commits the decision tokens Live
  asks of OpenAI Decisions with `openai-decisions` receipts (`with_decision_pricing`). A
  refused minute closes the session, every later read returns `SpendRefused`, and a session
  still open ten seconds later is stopped. `OpenAILiveModel` attaches one to every session
  connected inside a metered `ModelCallScope`, as `RealtimeAgent` and `RealtimeRunner` now
  connect; `LiveSideband::with_meter` meters a WebRTC or SIP session across reattaches.
