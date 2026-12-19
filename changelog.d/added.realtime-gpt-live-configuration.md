- **Complete GPT-Live session configuration** (`adk-realtime`, `openai-live`): the four
  WebSocket audio formats (`LiveAudioFormat`), named and custom voices (`Voice`), a
  multi-role startup history (`LiveMessage`, at most 128 messages and 8,192 estimated
  tokens, built from `adk_core::Content`), `safety_identifier` from an `EndUser`, an
  instructions length check, `store`, the acknowledgement delay, and Responses delegation
  (`ResponsesBackend`). `LiveSession` mutes and unmutes input, plays fixture clips of up to
  30 s, takes caller-supplied event IDs, updates delegation settings, and refuses a
  delegation ID under Responses delegation before sending.
