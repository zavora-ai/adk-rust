- **Mistral requests replay thinking** (`adk-model`): `OpenAICompatible` with provider
  `mistral` sends each earlier `Part::Thinking` back as a `thinking` chunk of the assistant
  `content`, as Mistral asks, so a conversation with reasoning turns sends larger requests and
  more input tokens than in 3.0. `with_reasoning_replay(false)` turns it off.
