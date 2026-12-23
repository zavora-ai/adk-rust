- **Agents that share a SQLite file with their session no longer fail with `database is locked`**
  (`adk-session`, `adk-memory`, `adk-harness`): a `ParallelAgent`, a plan whose steps run side by
  side, and any other stream that merges agents stop polling the agents while the runner saves an
  event. An agent that was inside a store's transaction kept the write lock, and the run failed
  after the 30-second busy timeout. Session writes, spend and budget ledgers, approvals, the signed
  audit log, run enqueues, SQLite memory, the knowledge graph and harness facts now finish such a
  transaction on their own. On PostgreSQL the same writes in `adk-session` no longer keep a row or
  an advisory lock while nobody polls them. 3.0.0 has the fault. A shared pool still needs more
  connections than agents that run side by side; see
  [Durable Stores](docs/official_docs/security/durable-stores.md#how-each-backend-stays-atomic).
- **A cancelled run leaves no write half done and no spend reservation behind** (`adk-session`): a
  budget charge, an approval decision or an audit record whose caller is dropped is still recorded,
  and a spend reservation whose caller is dropped is released instead of counting until it expires.
