- **Rejected OpenRouter responses count their usage** (`adk-model`, `adk-core`): a reply
  that ends in an unfinished or unnamed tool call still fails with
  `model.openrouter.invalid_tool_call`, and now records the tokens and cost OpenRouter
  reported in the run budget and the spend ledger, once, and stores the call's receipt, in
  unary and streamed Responses mode and on streamed Chat Completions. Failed, cancelled and
  incomplete Responses replies record theirs too. The error carries the usage
  (`AdkError::with_usage_metadata`, `AdkError::usage_metadata`, under
  `AdkError::USAGE_METADATA_KEY`), and `ModelCallMeter::observe_error` and
  `ModelSpendHold::observe_error` count it.
