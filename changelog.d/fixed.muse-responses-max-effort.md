- **Muse `max` effort reaches the Responses API** (`adk-model`, feature `muse-responses`): a
  request at `max`, from `extensions["muse"]["reasoning"]["effort"]` or
  `RequestOptions::effort`, is sent as `reasoning.effort: "max"` instead of keeping the previous
  level. A Muse request's effort, on Chat Completions and Responses, is checked against the
  model's capability row under the request's `EffortPolicy`.
