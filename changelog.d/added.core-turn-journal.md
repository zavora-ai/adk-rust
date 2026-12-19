- **Exactly-once model turns** (`adk-core`): `TurnJournal` records a model turn under a
  `TurnKey` — scope, turn name and input digest — with create-only claims, so of concurrent runs
  exactly one makes the turn. `DecisionTurn::with_journal` claims before the first call, records
  the value or a final failure (refusal, truncation, rejection, policy stop) after, and answers a
  recorded turn with `replayed: true` and no provider call; other input, a turn in flight and a
  turn with an unknown outcome fail with `decision_turn.digest_mismatch`, `decision_turn.in_flight`
  and `decision_turn.uncertain` instead of being sent again. `InMemoryTurnJournal` and
  `turn_journal_conformance_tests!` ship with it.
