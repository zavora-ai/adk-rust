- **Anthropic streams whose `event:` lines have no space after the colon parse** (`adk-anthropic`):
  a compatible endpoint that sends `event:message_stop` had every event read as unknown, and the
  turn failed with `model.anthropic.unfinished_stream`. The space is optional, as the SSE grammar
  has it.
