- **`--output json` no longer stalls on a kernel-hosted harness** (`adk-surface`): the JSON run
  read the session's feed and the roster from one loop, and a feed read left half-way kept its
  place in the run store's lock queue, so the roster read behind it never returned and the run
  never ended. The feed is now read on a task of its own.
