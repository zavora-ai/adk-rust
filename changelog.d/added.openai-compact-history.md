- **Standalone compaction of a conversation** (`adk-model`):
  `OpenAIResponsesClient::compact_history` sends a request's history to
  `POST /responses/compact` and returns a `CompactedHistory` — the window that replaces it, as
  `Content`s the next request sends, with the pass's usage. `ModelCapabilities` gains
  `cached_instructions` and `message_phases`.
