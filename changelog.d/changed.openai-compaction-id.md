- **`compact_response` returns a compaction ID, not a response ID** (`adk-model`): the ID moved
  from `provider_metadata["openai"]["response_id"]` to `["compaction_id"]`, and
  `["response_id"]` is no longer set. The compaction ID cannot be chained as
  `previous_response_id`; send the returned window as the next request's history, as the
  porting note in the OpenAI Responses guide shows.
