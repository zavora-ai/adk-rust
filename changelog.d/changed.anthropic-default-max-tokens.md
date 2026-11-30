- **Anthropic requests ask for 64,000 output tokens by default, and 128,000 at `xhigh` or `max`
  effort** (`adk-model`): thinking counts toward `max_tokens`, and a `max`-effort turn on Claude
  Fable 5.2, Opus 5.5 or Sonnet 5.5 spent a whole 64,000-token cap on thinking and stopped with
  `max_tokens` before answering. The defaults apply to Claude 5, Opus 4.6 to 4.8 and Sonnet 4.6;
  earlier Claude 4 models keep 32,000. `AnthropicConfig::with_max_tokens` and a request's
  `max_output_tokens` still set the cap, and a budget's worst-case cost estimate follows the
  larger default. `ANTHROPIC_DEFAULT_MAX_TOKENS` is now 64,000; `ANTHROPIC_CLAUDE_4_MAX_TOKENS`,
  `ANTHROPIC_DEEP_EFFORT_MAX_TOKENS` and `anthropic_deep_effort_max_tokens` are new.
- **`Effort::XHigh` and `Effort::Max` send a task budget** (`adk-model`): `max_tokens` is
  invisible to the model, and a turn at either level thought through a 128,000-token cap, ending
  with no answer or a cut-off one. The client now sends half of `max_tokens` as
  `output_config.task_budget` at those levels on models that accept one; the `max` request
  answered within it in under four minutes.
  `AnthropicConfig::without_automatic_task_budget` turns it off.
- **A turn that runs out of output tokens while thinking says so** (`adk-agent`, `adk-model`):
  `model.empty_response` with finish reason `MaxTokens` names the limit and the two fixes, and
  Anthropic usage reports `thinking_token_count`.
