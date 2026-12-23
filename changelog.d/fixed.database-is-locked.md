- **Agents that share a SQLite file with their session no longer fail with `database is locked`**
  (`adk-session`, `adk-memory`, `adk-harness`, `adk-kernel`): a `ParallelAgent`, a plan whose steps run side by
  side, and any other stream that merges agents stop polling the agents while the runner saves an
  event. An agent that was inside a store's transaction kept the write lock, and the run failed
  after the 30-second busy timeout. Session writes, spend and budget ledgers, approvals, the signed
  audit log, run enqueues, SQLite memory, the knowledge graph, harness facts and the kernel's
  signals now finish such a transaction on their own. On PostgreSQL the same writes in `adk-session` no longer keep a row or
  an advisory lock while nobody polls them. 3.0.0 has the fault.
- **More agents side by side than the pool has connections no longer fail with `pool timed out
  while waiting for an open connection`** (`adk-session`, `adk-memory`, `adk-harness`): an agent
  that was not polled while it had a connection, or was next in line for one, kept the runner's
  save out of the pool. The SQLite and PostgreSQL stores of these crates now finish each operation
  of a run on a task of its own, single statements and reads included, so a small pool makes such a
  run slower instead of failing it. Most of the kernel's stores and the graph checkpointers still
  need more connections than agents. 3.0.0 has the fault. The tasks of this fix and the one above
  add 0.05 to 0.25 ms to a model call that has a spend ledger.
- **A cancelled run finishes what it was writing and leaves no spend reservation behind**
  (`adk-core`, `adk-session`): a budget or spend settlement, a tool's outcome in the action ledger
  or an approval decision whose caller is dropped is still recorded, and a spend reservation whose
  caller is dropped is released instead of counting until it expires.
- **A cancelled run no longer blocks the signed audit log** (`adk-auth`): an audit append whose
  caller was dropped could be written after the next append had read the log's position. The log
  then refused every record with `audit_log.seq_conflict` until the process restarted, and with
  `AuditFailureMode::Block` every governed call with it. The next append now tries again. 3.0.0 has
  the fault. A record whose caller is dropped is lost when the next append is written first; the
  action it announced does not go ahead.
- **A steering message is no longer saved and also returned to its sender** (`adk-runner`) when its
  run is dropped while the message is being saved. It is reported as delivered.
