- **A durable run has one budget** (`adk-server`, `adk-runner`, `adk-core`, `adk-harness`): a run's
  model-call, token, cost, tool-call, unit and wall-time limits continue across approvals,
  freezes, wakes and crashes. Each of these started the budget again, so a run held to three
  model calls made one more for every approval. The runner records a `RunSpend` on each event of
  a durable run and the worker resumes from it with `BudgetTracker::resume_spend`. Wall time
  counts the time a run executes, not the time it is parked. A `HarnessAgent` built with a budget
  is held to it on a plain `DurableWorker`, and under a caller's tracker that has no budget.
  Stop 3.0 workers before starting 3.1 ones over the same store: a 3.0 worker records no spend,
  so an attempt it runs is not counted. A `TeamBudget` still limits one attempt.
