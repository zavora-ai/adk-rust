- **Flex on Gemini Flash and US inference on Claude are priced** (`adk-model`):
  `gemini-3.8-flash`, `gemini-3.6-flash` and `gemini-3.5-flash-lite` have rate cards that
  price flex at 50%; their priority and batch tiers stay unpriced, since Google publishes no
  per-model figure. Claude Opus 5.5, Fable 5.2, Sonnet 5.5 and Haiku 5.5 price
  `inference_geo: "us"` at 1.1× through `PriceContext::with_regional_processing`.
