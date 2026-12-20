- **Codestral 25.08 is retired** (`adk-model`): Mistral shuts `codestral-2508` and
  `codestral-latest` down on 2026-12-31 and names no replacement. The catalog marks both
  `Retired` with `mistral-small-latest` as the replacement, so `validate_model_selection` rejects
  them, and their price rows are removed, so a cost cap no longer admits them. A client whose
  provider name is `mistral` refuses any retired ID before sending, with
  `model.catalog.retired_model` naming the replacement; deprecated IDs are still sent.
