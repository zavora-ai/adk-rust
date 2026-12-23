- **An interrupted reply is cut to what the user heard** (`adk-realtime`): the model took a whole
  reply as said, although the user had spoken over most of it. On an interruption the runners now
  tell OpenAI over a WebSocket how much was heard (`conversation.item.truncate`), and
  `interrupt()` over WebRTC or a SIP call also clears the speech OpenAI still has to play
  (`output_audio_buffer.clear`). The position is estimated from when the audio arrived;
  `RealtimeRunner::report_playback(item_id, played)` corrects it from your player.
  `RealtimeSession::truncate_audio` is the provider's side, and does nothing by default.
- **`RealtimeAgent` stores each spoken reply once** (`adk-realtime`): every audio chunk was saved
  in the session, and the whole reply again after them. Chunks are now partial events, which
  reach the client and are not stored. A Gemini Live reply, which was never stored whole, is
  stored when its response ends.
