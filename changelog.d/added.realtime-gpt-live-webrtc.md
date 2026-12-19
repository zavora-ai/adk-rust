- **GPT-Live WebRTC sessions** (`adk-realtime`, `openai-live`): `LiveSessions::create_webrtc`
  creates a browser's session from its SDP offer (`WebRtcOffer`, forwarded unchanged, with an
  optional pre-negotiated `dcid`) and returns the SDP answer. `DataChannelPolicy` sets what
  the browser may send and receive on the `oai-events` data channel; its default allows only
  mute, unmute and close.
