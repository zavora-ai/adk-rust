- **Compaction keeps pending async calls** (`adk-core`, `adk-session`): `held_call_compaction_limit`
  and `held_call_content_limit` treat a call whose latest answer is a `PendingToolResult` as held,
  and `balanced_cut`/`balanced_content_cut` keep a pending answer with its late result, so a
  compaction no longer summarises away a running call whose late result then has nothing to
  answer. A session holding such a call refuses rewinds, edits and forks that would copy it with
  `session.history.held_call` until the result is delivered.
