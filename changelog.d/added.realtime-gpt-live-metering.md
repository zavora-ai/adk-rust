- **Duration metering for GPT-Live** (`adk-realtime`): `DurationUsage` and `DurationPricing`
  price duration-billed sessions in integer micro-dollars (GPT-Live: $0.05 per active
  minute, $0.02 per standby minute, $0.02 more per minute of shared video). `LiveMeter`
  (`openai-live`) reserves each next minute in the run's spend ledger and budget, commits the
  time `session.usage.updated` reports about once a minute with an `openai-live` receipt per
  commit, settles on `session.closed`, and closes the session when a minute is refused.
  `OpenAILiveModel` attaches one to every session connected inside a metered
  `ModelCallScope`.
