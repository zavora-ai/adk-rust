- **Gemini Interactions never runs a tool with arguments the model did not send**
  (`adk-model`): a streamed call whose arguments were cut off or were not a JSON object ran with
  `{}`. The call is now marked with `adk_core::invalid_tool_arguments`, as on every other
  provider, so the agent answers it with an error and the model can send it again.
