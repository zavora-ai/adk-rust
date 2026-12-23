- **An OpenAI WebRTC session ends when its connection does** (`adk-realtime`): `next_event`
  waited forever after the peer dropped, the data channel closed, or `close` was called. It now
  delivers what had arrived and returns `None`. A connection that ICE reports as disconnected
  has ten seconds to recover before the session ends with a connection error.
