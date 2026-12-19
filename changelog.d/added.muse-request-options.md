- **Muse request options** (`adk-model`, feature `muse`): `RequestOptions::end_user` is sent as
  `safety_identifier` (at most 64 characters, refused before sending otherwise) and
  `RequestOptions::cache` as `prompt_cache_key` and `prompt_cache_retention`, on Chat
  Completions and Responses. Responses mode (`muse-responses`) forwards `prompt_cache_key`,
  `prompt_cache_retention`, `max_tool_calls`, `parallel_tool_calls` and `safety_identifier`
  from `extensions["muse"]`, and `MuseConfig::ember_1_1` selects `muse-ember-1.1`. A
  `RequestOptions::tool_choice` other than `Auto` fails with `model.unsupported_config` before
  sending.
- **Responses `parallel_tool_calls`** (`adk-model`, feature `openai`): `OpenAIResponsesClient`
  sends `parallel_tool_calls` from `extensions["openai"]`.
