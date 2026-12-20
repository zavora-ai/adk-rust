- **GPT-Live Responses delegation driver** (`adk-realtime`, `openai-live`):
  `LiveEvent::ResponseEvent` carries the backend's `response.event` stream, and
  `LiveResponsesDriver` runs the calls the backend leaves to the client — function, custom
  tool, MCP approval, computer, shell, apply-patch and client tool-search calls — as governed
  `Runner` runs of an `LlmAgent` on `LiveResponsesModel`, so `authorize_tool_call` decides
  each one. Results and refusals go back as the matching output items with
  `LiveSession::create_response_item`, followed by `response.create`; a held call reaches the
  backend when it is resumed.
