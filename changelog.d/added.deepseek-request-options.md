- **DeepSeek safety check, end user, tool choice and title** (`adk-model`, feature
  `deepseek`): `DeepSeekClient::with_safety_check(DeepSeekSafety)` sends `safety_check`, and a
  blocked reply finishes with `FinishReason::Safety` and its `refusal` text in
  `LlmResponse::error_message`; `RequestOptions::end_user` becomes `user_id` (1 to 512 ASCII
  bytes); `RequestOptions::tool_choice` becomes `tool_choice`, refused before sending with
  `model.deepseek.tool_choice_in_thinking_mode` when it forces a tool while thinking is on;
  `extensions["deepseek"]["title"]` asks for a conversation title, returned in
  `provider_metadata["deepseek"]["title"]`.
