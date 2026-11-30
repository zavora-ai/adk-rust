- **Anthropic streams accept `event:` lines without a space after the colon**
  (`adk-anthropic`): the SSE grammar makes that space optional, and some
  Anthropic-compatible endpoints omit it. Every event of such a stream came out as an
  unknown event, and the stream ended without `message_stop`.
