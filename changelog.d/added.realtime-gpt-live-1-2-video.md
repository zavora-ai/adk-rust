- **GPT-Live 1.2 video** (`adk-realtime`, `openai-live`; `adk-model`; `adk-core`):
  `WebRtcOffer::carries_h264_video` reads the browser's offer, and `create_webrtc` warns when
  a `gpt-live-1.2` offer has no H.264 `m=video` section. `LiveSession::video_sharing_changed`
  sends the silent instructions append for sharing stopped or resumed, repeats a change made
  on standby on `session.resumed`, and runs `LiveMeter`'s video clock; shared video is billed
  at $0.02 a minute on top of session time and recorded in the new
  `ModalityUsage::duration_video_ms`. `DurationRates` gains `video_per_minute_usd`, and the
  `gpt-live-1.2` rate card prices video. `LiveResponsesDriver::with_meter` commits the
  backend's token usage, camera-frame image tokens included, from each nested
  `response.done`.
