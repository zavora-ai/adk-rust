- **Configuration changes, opaque provider items and pending tool results in history**
  (`adk-core`): `ConfigChange` records a mid-conversation change to the tools
  (`ToolSetChange`), the effort or the output format; `OpaqueItem` keeps a provider item the
  framework does not model and replays it unchanged; `PendingToolResult` is an async tool
  call's immediate answer, and `complete` builds the late result under the same call ID. Each
  builds its history part with `to_part` and reads it back with `from_part`.
  `history::retain_replayable` leaves an opaque item out of every request to another provider.
