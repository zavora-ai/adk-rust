- **`CostTracker` prices dated snapshot IDs** (`adk-eval`): `compute_cost` resolves a served
  identifier the table does not list by name, such as `gpt-6.2-sol-2026-11-20`, through
  `PricingCatalog::lookup`, as the model layer does, instead of returning `None`.
