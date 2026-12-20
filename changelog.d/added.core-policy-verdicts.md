- **Policy verdicts, returned-unmade calls and approval windows** (`adk-core`, `adk-agent`,
  `adk-realtime`, `adk-tool`): `ToolPolicy::evaluate_verdict` returns a `PolicyVerdict` —
  `Allow`, `Deny`, `RequireApproval` with an `expires_at` window and an `anchor`, `ReturnUnmade`
  with a note the model reads as the call's result, and `NotNow`, which the governed path asks
  again after `retry_after` without a model call (`NOT_NOW_RETRIES`, `NOT_NOW_WAIT_LIMIT`). Its
  default converts `evaluate_call`'s decision, so existing policies decide as before.
  `authorize_tool_call_outcome` returns every outcome as a `ToolGateOutcome`;
  `authorize_tool_call` keeps its signature and refuses a call returned unmade or not made now.
  An approval at or after the window's close is a denial, a handler that has not answered when it
  closes declines the call, and `ToolGate::with_clock` reads the time from a `ManualClock`. The
  window is fixed when a call is first held: `LlmAgent` records it in the held response
  (`confirmation_pending_response_until`, read back with `held_call_window`) and `CodeActAgent`
  beside its checkpoint, and `CallFacts::with_held_window` passes it on resume, where a later
  evaluation can close the window earlier but never extend it.
  `LlmAgent`, `CodeActAgent` and the realtime runners pass each call's `CallFacts`: the tool's
  `effect_class` and `Tool::call_intent`, so `PolicyCall` and `GateCall` now carry the effect
  class and the declared effect, and an `IntentTool` call that sets a hidden argument is returned
  unmade before the policy is asked. A call returned unmade is answered with the new
  `ToolResultStatus::Unmade`. Spec 3.8 §7.11.
