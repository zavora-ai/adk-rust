- **OpenRouter keeps a tool call whose arguments are not valid JSON** (`adk-model`): a
  nonstreaming Chat Completions response dropped such a call and reported a completed turn with
  only its valid siblings. The call now arrives marked as having invalid arguments, as it does on
  the streaming and Responses paths, so the agent answers it with an error and the model can send
  it again.
