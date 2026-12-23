- **Provider detection says what is missing** (`adk-rust`): `run` and `provider_from_env` name the
  feature to enable when the key of a provider left out of the build is set, and read
  `GEMINI_API_KEY` as `GeminiModel::from_env` does; an empty variable counts as unset.
- **`adk_rust::run` honours the Vertex AI flags** (`adk-rust`): with `gemini-vertex`,
  `GOOGLE_GENAI_USE_ENTERPRISE` or `GOOGLE_GENAI_USE_VERTEXAI` selects Vertex AI before any API key,
  as `provider_from_env` does and the quickstart says.
