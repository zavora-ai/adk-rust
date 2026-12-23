- **The deprecated `adk_ui` protocol is served until 4.0** (`adk-server`): its announced sunset
  of 2026-12-31 is withdrawn, because a client that names no UI protocol gets `adk_ui` and
  removing it breaks that client. `GET /api/ui/capabilities` drops `sunsetTargetOn` for it and its
  `note`, like the server's log line, says what to name instead: `ag_ui`, `a2ui` or `mcp_apps`.
