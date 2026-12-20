- **Spend a refused reservation did not stop is recorded** (`adk-core`, `adk-session`,
  `adk-realtime`): `SpendLedger::commit_unreserved` records spend without a reservation,
  past every limit, and `ModelCallScope::commit_unreserved` records a refused call's cost,
  units and receipt. `InMemorySpendLedger`, `SqliteSpendLedger` and `PostgresSpendLedger`
  override the default, which a ledger already past a cap refuses. A GPT-Live backend
  response refused with the ledger already over its cap, and decision tokens read after the
  session's last commit, are now committed rather than left with only a receipt.
