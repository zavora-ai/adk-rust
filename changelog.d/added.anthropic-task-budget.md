- **Anthropic task budgets** (`adk-anthropic`, `adk-model`): `OutputConfig::with_task_budget` and
  `TaskBudget` carry `output_config.task_budget`, a token ceiling the model sees and paces itself
  against, and add the `task-budgets-2026-03-13` beta. `AnthropicConfig::with_task_budget` sets one
  for every request of a client.
