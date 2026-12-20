- **OpenAI Responses requests follow each model's request rules** (`adk-model`):
  `OpenAIResponsesConfig::with_service_tier` and `with_prompt_cache_retention` now reach the
  request; an `openai` extension value still wins. `auto_compaction` and `compact_threshold`
  are sent as `context_management` instead of request metadata. `compact_response` calls
  `POST /responses/compact` with `previous_response_id`, where it posted to a path the API
  does not serve. Requests sent over the WebSocket transport carry the body HTTP sends: the
  `max` reasoning effort, the request adapter's edits and `context_management`.
