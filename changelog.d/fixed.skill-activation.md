- **Loaded skills stay active together** (`adk-skill`, `adk-agent`): loading a skill keeps the
  tools of the skills loaded before it, in one response or in several. One more than
  `SkillToolsetConfig::max_active_skills` deactivates the oldest, which the result names. A loaded
  skill's tools and resources are available to an agent that a sequential, parallel or loop agent,
  a team or a blackboard runs, and belong to that agent alone.
- **Tool contexts expose session state** (`adk-core`, `adk-agent`, `adk-tool`, `adk-graph`,
  `adk-realtime`): `ReadonlyContext::state` answers inside a tool call, a callback, a workflow, a
  team, a graph node and an agent called as a tool. `ReadonlyContext::acting_agent_name` names
  the agent that runs now, which `agent_name` does not inside a workflow.
