- **OpenAI Responses receipts name the served model and tier** (`adk-model`): every final
  response sets `LlmResponse::model` to the model the API reports and records an
  `adk_core::ProviderEcho` with that model, the served `service_tier` and the response ID, so a
  metered call's `Receipt` carries `served_model`, `tier_served` and `request_id` and is priced
  at the served tier. `CachePolicy::with_diagnostics` sends
  `prompt_cache_options.comparison_response_id` with the request's `previous_response_id`, and
  the response's `prompt_cache_diagnostics` is in `provider_metadata["openai"]` and the
  receipt's `cache_diagnostics`.
