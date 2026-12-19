- **GPT-Live behind `openai-live`** (`adk-realtime`, Experimental): `openai::live::LiveSessions`
  opens `gpt-live-1.2` sessions on the primary WebSocket, on the default or the US and EU
  residency endpoints (`with_base_url`). Context appends are checked against a conservative
  500-token estimate (`estimate_tokens`) before sending; provider errors are
  `LiveEvent::Error` events, and only an error before `session.started` is fatal;
  `session.closed` reports a `CloseReason` and the final active and standby seconds.
