- **`FileWatchTrigger` ignores reads** (`adk-agent`): on Linux, `notify` 9 delivers every
  open and close of a watched path as an `Access` event, which fired file-change triggers and
  woke kernel `Wake::FileChange` processes that nothing had written to.
