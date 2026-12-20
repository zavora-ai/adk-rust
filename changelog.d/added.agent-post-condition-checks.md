- **Post-condition checks on governed actions** (`adk-core`, `adk-agent`): a tool states what a
  call should leave with `CallIntent::expecting`, and `LlmAgentBuilder::post_condition` and
  `CodeActAgentBuilder::post_condition` check it with a `PostCondition` after the call runs. An
  unmet check, or one that fails to run, returns the step unmade (`{"status": "unmade", "note":
  ...}`, `ToolResultStatus::Unmade`), stops its ordered batch, and completes the action-ledger
  record as failed with the note. `DecisionPostCondition` asks a `DecisionModel` about a
  screenshot from a `ComputerActuator`; `perform_checked` performs a batch of computer actions
  and stops at the first unmet check. Spec 3.8 §7.11.
