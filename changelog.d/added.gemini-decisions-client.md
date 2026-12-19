- **Gemini Decisions client** (`adk-gemini`, `decisions` feature): `Gemini::create_decision` asks
  up to 1,000 keyed `noul`, choice and score questions about one multimodal input on AI Studio
  (`POST /v1beta/decisions`) and, with `vertex`, on Google Cloud in the `global`, `us` and `eu`
  locations, with Priority PayGo, `X-Goog-User-Project` and the API version as
  `DecisionOptions`. `CreateDecisionRequest::builder()` refuses a request outside the documented
  limits before sending it, and a blocked request — AI Studio's HTTP 400 with a string
  `error.code` or Google Cloud's HTTP 200 with `prompt_feedback` — returns a response whose
  `block()` is set. The Google Cloud path is Experimental while the API is in Preview.
