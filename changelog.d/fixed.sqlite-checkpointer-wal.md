- **SQLite checkpoints append to a write-ahead log** (`adk-graph`): `SqliteCheckpointer::new`
  switches a file database to WAL mode with `synchronous = FULL` and a 30-second busy timeout, as
  `SqliteSessionService` does, instead of rewriting a rollback journal at every super-step. A
  database opened with `mode=ro` can be read. `from_pool` keeps the pool's own settings. The
  mode stays set in the file: back up a file in use with `VACUUM INTO` or `sqlite3`'s `.backup`,
  not by copying it, and keep a file on a network drive out of this mode with `from_pool`.
