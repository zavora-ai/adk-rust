- **Hierarchical budgets across processes** (`adk-core`): `BudgetLedger` holds a call's worst
  case (`worst_case_micro_usd`, retries included) against every ceiling on a programme → batch →
  slot `BudgetPath`, with lifetime, day and month windows in an IANA time zone. Claims are
  create-only, so a replayed slot returns its first hold and is never charged twice;
  `Charge::Uncertain` keeps a hold past its time to live until `reconcile` matches the holds to a
  provider `Statement` by request ID or claim and reports unexplained micro-dollars.
  `InMemoryBudgetLedger`, `SpendMirroredBudgetLedger` (every hold also held in a `SpendLedger`)
  and `budget_ledger_conformance_tests!` ship with it.
