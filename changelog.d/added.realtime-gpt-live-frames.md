- **GPT-Live camera frames for delegated runs** (`adk-realtime`, `openai-live`):
  `LiveEvent::VideoChunk` carries `session.delegation.video.delta`, and `FrameAssembler`
  reassembles chunks in any order into `DelegationFrame`s. `DelegationBridge` waits up to two
  seconds for the frames a client delegation announces and passes them to the run as image
  parts; `DelegationContext::frames` carries them to a handler of your own.
