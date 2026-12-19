- **Durable turn journals** (`adk-session`): `SqliteTurnJournal` (`sqlite`) and
  `PostgresTurnJournal` (`postgres`) store `DecisionTurn::with_journal` claims and records in an
  `adk_turn_journal` table with create-only claims, so a model turn is made at most once across
  restarts and processes. Both pass `adk_core::turn_journal_conformance_tests!`, crash cases
  included.
