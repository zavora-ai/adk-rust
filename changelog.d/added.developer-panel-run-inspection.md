- **The developer panel shows a model call's request and response** (`adk-surface`): the
  inspector reads a model step's request — system prompt, messages, tool calls and results,
  tools offered, settings — and its response with the model's thinking, in full, readable or
  raw, with copy, and a tool step's arguments and result together. It says when a payload was
  not recorded or was cut, and which setting records it.
- **`web::home_with(HomeOptions::new().inspect_only())`** (`adk-surface`): serves the web home
  as the developer panel alone, with the roster's sessions to move between and no control that
  acts, for a server that shows runs it does not steer.
- **Spans name their parent** (`adk-telemetry`): `AdkSpanLayer` records `parent_span_id`, the
  nearest ancestor the sink keeps, so the developer panel nests concurrent agents' spans by
  parent. `SpanSink::keeps` says which spans a sink keeps; it defaults to every span.
- **A failed or refused model call records its error** (`adk-agent`): `call_llm` carries
  `error.type` with the error's code, such as `spend.limit_exceeded`, and `gen_ai.agent.name`.
