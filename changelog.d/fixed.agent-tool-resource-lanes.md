- **`AgentTool` sub-agents queue on their caller's resource lanes** (`adk-tool`): the
  sub-agent's context forwards `InvocationContext::resource_lanes` from the calling tool's
  `ToolContext::resource_lanes`, so with `Runner::builder().resource_lanes(..)` set its
  lane-scoped calls queue behind the parent session's instead of taking the process registry.
