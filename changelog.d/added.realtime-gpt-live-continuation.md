- **GPT-Live store, fork and reconnect** (`adk-realtime`, `openai-live`):
  `LiveSessions::fork` starts a session from a stored session on the fork WebSocket with
  `ForkOptions` (`store`, audio format, Responses backend), and takes the inherited audio
  format and delegation type from the `session.started` echo. `LiveSessions::reconnect`
  forks a stored session and falls back to a new session seeded from a `TranscriptBuffer`
  (at most 128 messages and 8,192 estimated tokens, oldest dropped first);
  `SessionContinuation` and `LiveSessions::resume` choose explicitly.
  `LiveSession::append_result` sends a late result of an earlier session's delegation
  session-wide. `LiveSessions::download_recording` fetches a stored session's stereo WAV
  with a five-minute total timeout.
