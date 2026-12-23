- **OpenAI Realtime sessions send what you configure** (`adk-realtime`): `without_vad()` left the
  server's voice detection on and is now sent as `turn_detection: null`; `interrupt_response:
  false` was sent as `true`; and `input_audio_format` and `output_audio_format` were always sent
  as PCM16 at 24 kHz, G.711 included. The WebRTC transport, which carries Opus, refuses G.711.
  `ClientEvent::ResponseCreate` sends its configuration as `response`, where it is read, instead
  of `config`. The session's configuration, instructions included, is no longer logged.
- **Gemini Live is told the rate of the audio it gets** (`adk-realtime`): `send_audio` declared
  16 kHz whatever the `AudioChunk`'s format said, so 24 kHz speech was heard slowed down. It now
  declares the chunk's own rate, and refuses audio that is not mono PCM16.
