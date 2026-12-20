- **Muse Realtime Voice behind `muse-voice`** (`adk-realtime`, `adk-rust`, Experimental):
  `muse::MuseVoiceSessions` opens `muse-realtime-voice-1.0` sessions on Meta's WebSocket, with
  the key in the handshake frame only. Both delegation types run tools through
  `adk_core::authorize_tool_call`: `MuseDelegationBridge` runs each client delegation as a
  governed `Runner` run and has its answer spoken, and `MuseToolDriver` runs each Responses
  backend function call as a governed tool call; a held call resumes through the runner's
  held-call path. `MuseVoiceMeter` meters session time at $0.02 a minute
  (`DurationPricing::muse_realtime_voice`) and the backend's tokens in the run's spend ledger,
  and refuses a capped session it cannot meter before it connects. `MuseVoiceModel` serves
  Muse as a `RealtimeModel`. The umbrella's `muse-voice` feature forwards it; the wire shapes
  come from sessions recorded live, in `adk-realtime/tests/fixtures/muse_voice/`.
