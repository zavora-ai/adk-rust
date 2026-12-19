- **Muse requests follow the Meta Model API contract** (`adk-model`): `MuseClient` on Chat
  Completions refuses stop sequences and frequency and presence penalties with
  `model.unsupported_config` before sending, where Meta answered HTTP 400. A `tool_choice` in
  `extensions["muse"]` other than `"auto"` is refused the same way, on Chat Completions and in
  Responses mode. A `response_schema` with an optional property at any depth is sent with
  `strict: false`, which Meta still constrains the output to; a schema whose every object
  requires all its properties stays strict, and `required` is sent as given.
