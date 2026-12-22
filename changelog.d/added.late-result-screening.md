- **Late tool results are screened wherever the calling agent runs** (`adk-core`, `adk-agent`,
  `adk-harness`, `adk-graph`): team members, harness coordinators and members, and governed
  roots apply their agent's tool guardrails to a result `Runner::deliver_tool_result` delivers.
  `Agent::screen_late_tool_result` returns `Result<Value>`, and its default refuses the result
  with `agent.deliver_tool_result.not_screened` (`LATE_RESULT_NOT_SCREENED_CODE`), so an agent
  that wraps another delegates it.
