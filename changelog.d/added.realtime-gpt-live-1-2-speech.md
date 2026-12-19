- **GPT-Live 1.2 speech eagerness and caller audio** (`adk-realtime`, `openai-live`):
  `LiveConfig::with_speech_eagerness` starts a session with `SpeechEagerness` `Low`, `Medium`
  or `High`, read back as `LiveSessionInfo::speech_eagerness` (`None` from an older
  snapshot). `ResponsesBackend::include_input_audio` sends the backend up to 15 s of the
  caller's latest turn; `LiveSession::update_delegation` and `LiveSessions::fork` refuse it,
  even `false`, since it is fixed at creation and a fork inherits it.
