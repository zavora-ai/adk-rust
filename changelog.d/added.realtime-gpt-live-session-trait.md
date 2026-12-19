- **GPT-Live behind `RealtimeModel` and `RealtimeSession`** (`adk-realtime`, `openai-live`):
  `OpenAILiveModel` maps a `RealtimeConfig`'s model, instruction, voice and audio format onto
  a `LiveConfig` and refuses declared tools. `LiveSession` implements `RealtimeSession`: text
  becomes a thinking append, an instruction-only `mutate_context` an instructions append,
  and operations GPT-Live has no equivalent for (`commit_audio`, `clear_audio`,
  `create_response`, `interrupt`, `send_tool_response`, `send_video_frame`) return
  `ProviderError`. `LiveSession::subscribe` carries the Live-only events, such as
  delegations and usage, while the trait drives the session. `OPENAI_LIVE_VOICES` lists the
  48 built-in voices.
