- **Rate cards price every current-generation model** (`adk-model`): `pricing::RateCard`
  prices service tiers keyed by the tier the provider reports serving, cache writes by TTL,
  long-context bands, background-window discounts, regional uplifts and per-minute session
  time. The standard catalog adds `gpt-6.3-astra`, `gpt-6.2-astra` and `gpt-6.2-sol`, and
  cards for the GPT-6 family (Fast 2×, Ultrafast 3× then 6× from 2027-03-01, Flex and Batch
  0.5×, background `2h` and `8h`), `gpt-6-luna` on `openai-decisions` and
  `gemini-decision-1`/`-2` (input only), `gpt-live-1.1` and `gpt-live-1` ($0.05 per active
  minute, $0.02 per standby minute), Gemini 4 (priority 1.8×, flex and batch 0.5×, cache
  writes from 2027-01-12) and Claude 5 (fast mode 2×, batches 0.5×), so cost caps admit these
  models. `PricingCatalog::cost_usd_with`, `rate_card` and `receipt_cost_micro_usd` are new.
