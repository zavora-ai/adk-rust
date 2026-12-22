- **Composed toolsets keep their guidance** (`adk-tool`): `FilteredToolset`, `MergedToolset` and
  `PrefixedToolset` add the request guidance of the toolsets they wrap, such as `SkillToolset`'s
  protocol. `PrefixedToolset` tells the model which prefix the names carry, and a prefixed
  built-in tool such as Google Search keeps the declaration its provider reads.
- **Wrapped fallback and routed models are metered per provider call** (`adk-harness`,
  `adk-acp`, `adk-vision`): an effort setting, a web-search fallback, an ACP provider switch or a
  vision preflight around a `FallbackLlm` or `RoutedLlm` no longer merges its calls into one hold
  and one receipt. `OpenCodeClient` reports its model's context window (`adk-model`).
- **An agent in a graph node keeps its caller's limits** (`adk-graph`): delegation depth,
  orchestration lineage and relationship confirmations reach the agent.
- **Wrapped tools keep their declarations** (`adk-tool`, `adk-harness`, `adk-kernel`,
  `adk-server`, `adk-vision`, `adk-website`): delegation, batching, timeout, scope and annotation declarations survive every
  wrapper. A `CodeActAgent`'s tools name the agent's tools, which bound a background sub-agent
  started from one, and a realtime agent's tools see the session, cancellation and delegation
  depth.
