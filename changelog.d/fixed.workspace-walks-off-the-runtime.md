- **Workspace walks no longer hold the async runtime** (`adk-devtools`, `adk-harness`): `grep`,
  `glob` and the search for protected paths before each sandboxed command run on the blocking
  pool. That search reads a directory again only when its change time says it changed, and now
  reaches eight levels below the root.
