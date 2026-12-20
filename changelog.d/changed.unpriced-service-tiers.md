- **A tier the catalog does not price leaves the cost unset** (`adk-model`): when a provider
  reports serving a tier the model's rate card does not price, or a model without a rate card
  serves a non-standard tier, the response's `usage.cost` is left unset with a warning, where
  it was priced at the standard rate and under-counted a priority call. An unrecognised served
  tier, such as OpenAI's legacy `scale`, is unpriced in `PriceContext::with_served_tier` and
  `PricingCatalog::receipt_cost_micro_usd`. `PricingCatalog::max_cost_micro_usd` no longer
  bounds a request for the `priority` or `ultrafast` tier at the standard rate on a model
  without a rate card, so a cost cap refuses it.
