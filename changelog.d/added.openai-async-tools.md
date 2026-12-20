- **OpenAI async tools** (`adk-core`, `adk-model`, `adk-agent`, `adk-runner`): on a model whose
  capability row offers async tools (GPT-6 Astra and later), a long-running tool is declared
  `async: true`. A call whose answer says it is still running —
  `PendingToolResult::running_answer(handle)`, `{"status": "pending", "handle": ...}` — is
  recorded as an `adk_core::PendingToolResult` while the turn goes on; any other answer of a
  long-running tool is final, as in 3.0. A run leaves at most
  `LlmAgentBuilder::max_pending_tool_calls` calls pending (`DEFAULT_MAX_PENDING_TOOL_CALLS`, 4).
  `Runner::deliver_tool_result` delivers the late result on the original `call_id`: it claims the
  session in one step (`SessionActivity::try_enter`), so of two concurrent deliveries exactly one
  goes on and none starts while a turn runs (`DELIVER_SESSION_BUSY_CODE`); the issuing agent's
  `Agent::screen_late_tool_result` (`LlmAgent`'s tool guardrails) screens the result; the agent
  that made the call runs on it (`DELIVER_NO_AGENT_CODE` when it is gone); and the result takes
  the pending answer's place in every later turn. Other models receive the tool, its pending
  answer while it runs, and the result afterwards.
