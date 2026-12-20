- **GPT-Live Responses delegation driver** (`adk-realtime`, `openai-live`):
  `LiveEvent::ResponseEvent` carries the backend's `response.event` stream, and
  `LiveResponsesDriver` runs the calls the backend leaves to the client — function, custom
  tool, MCP approval, computer, shell, apply-patch and client tool-search calls — as governed
  `Runner` runs of an `LlmAgent` on `LiveResponsesModel`, so `authorize_tool_call` decides
  each one. Results and refusals go back as the matching output items with
  `LiveSession::create_response_item`, followed by `response.create`. A held call is listed
  by `LiveResponsesDriver::held` and reaches the backend through `resume`, which runs the
  runner's held-call path, or is answered as not approved after `with_hold_timeout`. Each
  driver needs its own ADK session, and drivers sharing one model keep their calls apart. A
  rejected output item fails the task loudly, backend spend the cap refuses is still
  recorded, and a hosted `mcp` backend tool asks before every call unless
  `ResponsesBackend::allow_ungoverned_hosted_tools` is set.
