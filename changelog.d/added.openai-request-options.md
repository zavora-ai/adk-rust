- **`OpenAIResponsesClient` sends `RequestOptions`** (`adk-model`): the neutral effort (`max`
  included), tool choice (`Only` as `allowed_tools`), service tier, prompt cache key, TTL and
  breakpoints, and end user map to `reasoning.effort`, `tool_choice`, `service_tier`,
  `prompt_cache_key`, `prompt_cache_options`, `prompt_cache_breakpoint` and
  `safety_identifier`. An effort the model's capability row lacks is clamped or refused; a
  tier it is not served at, a tool choice it rejects, an undeclared or hosted tool in `Only`,
  and an over-long cache key or identifier are refused before sending, whether the value comes
  from `RequestOptions` or from `extensions["openai"]`.
