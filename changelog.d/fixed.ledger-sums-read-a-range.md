- **Budget and spend checks read a range, not the table** (`adk-session`): the SQLite and
  PostgreSQL budget ledgers sum a node's subtree, and the spend ledgers the current window and
  the live holds, from covering indexes `migrate` adds. A spend database from 3.0 gains its two
  indexes at the next `migrate`, keeps its schema version, and can still be opened by 3.0. On
  PostgreSQL, `migrate` warns about one left invalid by an interrupted `CREATE INDEX CONCURRENTLY`.
