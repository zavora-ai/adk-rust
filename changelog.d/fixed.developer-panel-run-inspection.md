- **`AdkSpanExporter` and `SqliteSpanExporter` keep agent and inference spans**
  (`adk-telemetry`): the exporters matched their allowlist against the exported name, so they
  dropped `invoke_agent {agent}` and `chat {model}`, and the debug route returned no agent and
  no token counts.
- **The developer panel reads the spans the runtime exports** (`adk-surface`): one model call's
  `call_llm`, provider and `chat {model}` spans are one step; a team delegation's tool call,
  relationship and member run are one handoff; `team.status` `failed` and `error.type` mark a
  step, its agent and the run as failed; an agent's busy time counts each moment once; the user
  ID and app default to the ones the session's spans name; the A2A card is looked for once,
  when Protocols opens.
