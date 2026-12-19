- **Gemini Helium in the catalog** (`adk-model`, `adk-gemini`): `gemini-helium` has a catalog
  row, a standard price ($1.50 / $7.50, $0.075 cached), a rate card (priority 1.8×, flex and
  batch 0.5×), a 1,048,576-token context and 65,536 output tokens, and a capability row
  (`minimal` to `xhigh`, `high` by default; no explicit cache; `top_k` refused and in-range
  `temperature` and `top_p` ignored). `gemini-4-hydrogen` stays active, with `gemini-helium` as
  its named successor. `adk_gemini::Model::gemini_helium()` and `GeminiPricing::GEMINI_HELIUM`
  are new, and the Interactions API transport accepts `gemini-helium` as a model target.
