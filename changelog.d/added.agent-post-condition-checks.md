- **Post-condition checks on governed actions** (`adk-core`, `adk-agent`): a tool states what a
  call should leave with `CallIntent::expecting`, and `LlmAgentBuilder::post_condition` and
  `CodeActAgentBuilder::post_condition` check it with a `PostCondition` after the call runs.
  `verify_post_condition` reports a `PostConditionCheck` — met, unmet, or not made (the check
  failed, ran past `PostCondition::timeout`, 30 s by default, or the kill switch stopped it) —
  and `PostConditionCheck::unconfirmed` answers a call it does not confirm by whether a repeat is
  safe: a `ReadOnly` or `Idempotent` call is returned unmade (`{"status": "unmade", "note": ...}`,
  `ToolResultStatus::Unmade`); a `NonIdempotent` call is answered `outcome_unknown`, never as not
  done, its action-ledger record is completed as succeeded (unmet) or left begun (not made), and
  a repeat of it in the same run requires confirmation. An unconfirmed call stops its ordered
  batch; `CodeActAgent` raises the answer into the script. `DecisionPostCondition` asks a
  `DecisionModel` about a screenshot from a `ComputerActuator` (`with_timeout` bounds it);
  `perform_checked` performs a batch of computer actions and stops at the first check that is not
  met. Spec 3.8 §7.11.
