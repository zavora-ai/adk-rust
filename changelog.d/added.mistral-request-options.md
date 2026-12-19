- **Mistral request options** (`adk-model`, feature `openai`): through
  `OpenAICompatibleConfig::mistral`, a request's effort reaches Mistral Small 4 and Medium 3.5
  as well as Large 4, checked against their capability rows under the request's
  `EffortPolicy`; `ServiceTier::Auto`, `Standard` and `Priority` become `service_tier`
  (`auto`, `standard_only`, `priority`) and other tiers fail with
  `model.mistral.service_tier_unsupported`; `CachePolicy::key` becomes `prompt_cache_key`; and
  the tier Mistral reports in `usage.service_tier` is the response's `ProviderEcho`, so the
  receipt and the price follow the tier served.
