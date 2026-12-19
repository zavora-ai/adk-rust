- **GPT-Live sideband and standby** (`adk-realtime`, `openai-live`): `LiveSideband` attaches a
  server to a session a browser or a call carries (`/attach`). Each attach returns a
  `LiveSession` that skips events an earlier attach delivered, by event ID, refuses to send
  audio, and reads reflected audio as `LiveEvent::ReflectedAudio`. `WebRtcOffer` takes
  `with_idle_timeout` and `with_wake_on_speech`; `LiveEvent::Paused` and `LiveEvent::Resumed`
  report standby.
