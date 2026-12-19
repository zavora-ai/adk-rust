- **OpenAI cache writes and dated snapshots are priced** (`adk-model`, `adk-core`): GPT-6
  cache writes bill at 1.25× input (30 minutes) and 2.5× input (12 hours) instead of the
  input rate, the Responses client reports `cache_write_tokens`, and `ModalityUsage` reads
  the `ttl_12h_tokens` share as `cache_write_long`. `openai::pricing::lookup_pricing` resolves
  dated snapshots such as `gpt-6.3-astra-2026-12-11`, and `deepseek-v4-flash-vision-exp` is
  priced at the Flash rate.
