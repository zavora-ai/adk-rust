- **Durable budget ledgers** (`adk-session`): `SqliteBudgetLedger` (`sqlite`) and
  `PostgresBudgetLedger` (`postgres`) hold an `adk_core::BudgetLedger` across processes. A
  reservation checks every ceiling on its path under the write lock (SQLite) or an advisory
  lock on the path's top node (PostgreSQL); claims are create-only, uncertain charges keep
  counting until `reconcile`, and each charge's request IDs are indexed for reconciliation.
  Both pass `adk_core::budget_ledger_conformance_tests!`, restart cases included.
