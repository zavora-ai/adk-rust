- **`OpenAIResponsesClient` and `OpenAIResponsesConfig` at the crate root** (`adk-model`,
  `adk-rust`): both are re-exported from `adk_model` and from `adk_rust::prelude` beside
  `OpenAIClient` and `OpenAIConfig`, so an agent on the Responses API needs no
  `adk_model::openai::` path.
