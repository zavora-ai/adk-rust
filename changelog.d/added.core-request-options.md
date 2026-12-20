- **Provider-neutral request options** (`adk-core`): `RequestOptions`, carried in
  `GenerateContentConfig::extensions["adk"]`, names the controls current models share once
  for every provider — an `EffortLevel` from `none` to `max` with an `EffortPolicy` that clamps
  or refuses, `ToolChoice`, `ServiceTier`, a `CachePolicy` with `CacheTtl`, breakpoints and
  diagnostics, an `EndUser` (`EndUser::hashed` derives it from a salted SHA-256 of the user
  ID; `EndUserIdentity::hashed_session_user(salt)` fills it from a session's user ID), a
  `CompactionPolicy`, and a per-request `model`. `apply` and `apply_to_request` write
  the options, `from_config` and `from_request` read them back, and an entry that does not
  parse fails with `request_options.invalid`. A client that reads no options (OpenAI Chat
  Completions and the compatible presets other than Mistral, Groq, Ollama, Bedrock, Azure AI
  Inference and OpenRouter) logs the controls a request set, and every provider client the
  `model` override it ignores, at debug level.
