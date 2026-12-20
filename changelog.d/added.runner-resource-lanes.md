- **Exclusive resource lanes** (`adk-core`, `adk-runner`, `adk-agent`): `Tool::resource_lane`
  names a resource only one call may use at a time, such as `desktop`. `LlmAgent` and
  `CodeActAgent` take the lane from `InvocationContext::resource_lanes` after the governed path
  authorizes the call, so an approval wait never holds it, and before the tool's timeout starts,
  so time queued is not counted; a busy lane queues the call first come first served and emits
  `LaneState::Queued`, then `LaneState::Acquired` (`Event::tool_lane`). Lane names are scoped by
  app (`take_resource_lane` takes `"{app}/{lane}"`), so apps in one process never share a lane;
  a call made inside a call that holds a lane — a delegated agent's tool — takes it from the
  holder one nested call at a time (`LanePermit::hold_while`, `carry_held_lanes`) instead of
  deadlocking. `ToolContext::resource_lanes` gives a tool its invocation's lanes.
  `LaneRegistry::shared` is the process-wide default;
  `RunnerConfigBuilder::resource_lanes` and `Runner::with_resource_lanes` give a runner its own
  `ResourceLanes`. Spec 3.8 §7.11.
