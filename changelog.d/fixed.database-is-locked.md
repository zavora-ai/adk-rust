- **Agents that share a SQLite file with their session no longer fail with `database is locked`**
  (`adk-session`, `adk-memory`, `adk-harness`): a `ParallelAgent`, a plan whose steps run side by
  side, and any other stream that merges agents stop polling the agents while the runner saves an
  event. An agent that was inside a store's transaction kept the write lock, and the run failed
  after the 30-second busy timeout. Session writes, spend and budget ledgers, approvals, the signed
  audit log, run enqueues, SQLite memory, the knowledge graph and harness facts now finish such a
  transaction on their own. On PostgreSQL the same writes in `adk-session` no longer keep a row or
  an advisory lock while nobody polls them. 3.0.0 has the fault.
- **More agents side by side than the pool has connections no longer fail with `pool timed out
  while waiting for an open connection`** (`adk-session`, `adk-memory`, `adk-harness`): an agent
  that was not polled while it had a connection, or was next in line for one, kept the runner's
  save out of the pool. The SQLite and PostgreSQL stores now finish each operation of a run on a
  task of its own, single statements and reads included, so a small pool makes such a run slower
  instead of failing it. 3.0.0 has the fault. The tasks add 0.06 to 0.24 ms to a model call that
  has a spend ledger.
- **A cancelled run leaves no write half done and no spend reservation behind** (`adk-session`): a
  budget or spend settlement, a tool's outcome in the action ledger, an approval decision or an
  audit record whose caller is dropped is still recorded, and a spend reservation whose caller is
  dropped is released instead of counting until it expires.
