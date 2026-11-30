- **Streamed mistral.rs turns end with a complete response** (`adk-mistralrs`): a streamed turn
  ends with one non-partial response carrying the whole content, the finish reason and the
  token usage of the final chunk. Engine errors end the stream as `Err` items with
  `model.mistralrs.*` codes instead of being dropped, and a stream that closes early ends with
  `model.mistralrs.unfinished_stream`.
