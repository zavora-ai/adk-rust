- `adk-surface`: a held call answered before its run has recorded it in the session runs once
  the session holds it. The answer used to start a turn that found nothing to resume, and the
  allowed call ran only with the next message. The wait covers calls beside it that are still
  running, does not delay the answer, keeps queued messages behind the resumed call, and ends
  when a person stops the turn.
- `adk-surface`: answering a take over or an MCP server's question no longer starts a turn of
  its own; the call that asked reads the answer.
