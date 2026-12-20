- **Tool-declared confirmation and the decision source** (`adk-core`, `adk-agent`, `adk-tool`,
  `adk-auth`, `adk-harness`, `adk-kernel`): `Tool::requires_confirmation(&args)` lets a tool
  require a confirmation decision for one call; `LlmAgent` and `CodeActAgent` hold such a call
  through the normal held-call path and resume it with the decision, and every forwarding wrapper
  passes it on. `ToolGateOutcome::Execute` names what let a call run (`ConfirmationSource`:
  `Policy`, `Person`, `Handler`, `StandingApproval`, `StandingGrant`, `Reviewer`), which both
  agents hand to the tool through `ToolContext::confirmation_source()`.
  `ToolConfirmationHandler::asks_a_person` marks a handler whose decisions are a person's. All
  three default to the 3.0 behaviour. Spec 3.8 §7.11, V-I11.
